//! Standard MCP OAuth 2.1 (RFC 9728 Protected Resource Metadata + RFC 8414 Authorization Server
//! Metadata + RFC 7591 Dynamic Client Registration + PKCE S256) and HTTP MCP connectivity probing.
//!
//! A single OAuth login in AIO authenticates the remote HTTP MCP server for **both** Agy and Codex:
//! tokens are stored in [`OsSecretStore`] (never written to SQLite or `.codex`/`.gemini` config
//! files), refreshed transparently on expiry, and injected as Bearer headers / memory-only env
//! vars when Agent sessions connect.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use aio_platform::{
    Database, ExecutionEnv, OsSecretStore, no_proxy_matches_host, normalize_no_proxy_list,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use url::Url;

use crate::agents::ResolvedAgentProxy;

const OAUTH_INDEX_KV_KEY: &str = "workbench.mcp_oauth_index.v1";
const HTTP_TIMEOUT: Duration = Duration::from_secs(12);
const OAUTH_CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
const REFRESH_SKEW_SECS: i64 = 60;
const MAX_CALLBACK_REQUEST_BYTES: usize = 16 * 1024;

/// Non-secret OAuth session metadata cached in SQLite `app_kv` for instant UI rendering.
/// Actual secrets (`access_token`, `refresh_token`, `client_secret`) live solely in [`OsSecretStore`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpOAuthMeta {
    pub canonical_url: String,
    pub server_url: String,
    pub resource: String,
    pub token_endpoint: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix: Option<i64>,
    #[serde(default)]
    pub has_refresh_token: bool,
    pub updated_at: String,
}

impl McpOAuthMeta {
    pub fn is_expired(&self) -> bool {
        self.expires_at_unix
            .is_some_and(|exp| chrono::Utc::now().timestamp() >= exp)
    }

    fn needs_refresh(&self) -> bool {
        self.expires_at_unix
            .is_some_and(|exp| chrono::Utc::now().timestamp().saturating_add(REFRESH_SKEW_SECS) >= exp)
    }
}

/// Result of probing a remote HTTP/Streamable-HTTP MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpHttpProbeStatus {
    Connected {
        tool_count: Option<usize>,
        uses_oauth: bool,
    },
    AuthRequired {
        scope: Option<String>,
        has_saved_oauth: bool,
    },
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpHttpProbeResult {
    pub url: String,
    pub status: McpHttpProbeStatus,
}

/// Manages MCP OAuth credentials, token refresh serialization, browser OAuth login, and HTTP MCP
/// connectivity probing.
pub struct McpOAuthManager {
    db: Database,
    secrets: Arc<OsSecretStore>,
    index: RwLock<HashMap<String, McpOAuthMeta>>,
    refresh_locks: RwLock<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl McpOAuthManager {
    pub fn new(db: Database, secrets: Arc<OsSecretStore>) -> Self {
        let index: HashMap<String, McpOAuthMeta> = db
            .get_kv(OAUTH_INDEX_KV_KEY)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            db,
            secrets,
            index: RwLock::new(index),
            refresh_locks: RwLock::new(HashMap::new()),
        }
    }

    pub fn meta_for_url(&self, server_url: &str) -> Option<McpOAuthMeta> {
        let key = canonical_mcp_url(server_url)?;
        self.index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    }

    pub fn has_any_tokens(&self) -> bool {
        !self
            .index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Removes stored OAuth tokens and metadata for `server_url`.
    pub fn logout(&self, server_url: &str) -> Result<()> {
        let Some(canonical) = canonical_mcp_url(server_url) else {
            return Ok(());
        };
        let hash = keyring_prefix(&canonical);
        let _ = self.secrets.forget(&format!("{hash}-at"));
        let _ = self.secrets.forget(&format!("{hash}-rt"));
        let _ = self.secrets.forget(&format!("{hash}-cs"));
        let mut guard = self.index.write().unwrap_or_else(|e| e.into_inner());
        if guard.remove(&canonical).is_some() {
            let serialized = serde_json::to_string(&*guard)?;
            self.db.set_kv(OAUTH_INDEX_KV_KEY, &serialized)?;
        }
        Ok(())
    }

    /// Returns a valid OAuth access token for `server_url` if one has been stored via AIO OAuth,
    /// transparently refreshing it via `refresh_token` when expired or near expiry.
    pub async fn resolve_bearer_token(
        &self,
        env: &ExecutionEnv,
        proxy: &ResolvedAgentProxy,
        server_url: &str,
        force_refresh: bool,
    ) -> Result<Option<String>> {
        let Some(canonical) = canonical_mcp_url(server_url) else {
            return Ok(None);
        };
        let lock = self.refresh_lock_for(&canonical);
        let _guard = lock.lock().await;

        let Some(meta) = self.meta_for_url(server_url) else {
            return Ok(None);
        };
        let hash = keyring_prefix(&canonical);
        let access_token = self.secrets.load(&format!("{hash}-at"))?;
        if !force_refresh
            && !meta.needs_refresh()
            && let Some(token) = access_token.as_ref().filter(|t| !t.trim().is_empty())
        {
            return Ok(Some(token.as_str().to_owned()));
        }

        let refresh_token = self.secrets.load(&format!("{hash}-rt"))?;
        let Some(refresh_token) = refresh_token.filter(|t| !t.trim().is_empty()) else {
            if !force_refresh
                && !meta.is_expired()
                && let Some(token) = access_token.filter(|t| !t.trim().is_empty())
            {
                return Ok(Some(token.as_str().to_owned()));
            }
            bail!("MCP OAuth 凭据已过期且无刷新令牌，请重新进行 OAuth 登录");
        };

        let client_secret = self.secrets.load(&format!("{hash}-cs"))?;
        let http = build_mcp_http_client(env, proxy).await?;
        let refreshed = refresh_oauth_token(
            &http,
            &meta,
            refresh_token.as_str(),
            client_secret.as_deref().map(|s| s.as_str()),
        )
        .await?;

        self.persist_tokens(
            &canonical,
            McpOAuthMeta {
                canonical_url: canonical.clone(),
                server_url: meta.server_url,
                resource: meta.resource,
                token_endpoint: meta.token_endpoint,
                client_id: meta.client_id,
                scope: refreshed.scope.or(meta.scope),
                expires_at_unix: refreshed.expires_at_unix,
                has_refresh_token: refreshed.refresh_token.is_some() || meta.has_refresh_token,
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
            &refreshed.access_token,
            refreshed.refresh_token.as_deref(),
            None,
        )?;
        Ok(Some(refreshed.access_token))
    }

    /// Probes an HTTP MCP server (`initialize` + optional `tools/list`), respecting explicit
    /// static `headers` or AIO-managed OAuth tokens and normalized `NO_PROXY` rules.
    pub async fn probe_http_mcp(
        &self,
        env: &ExecutionEnv,
        proxy: &ResolvedAgentProxy,
        server_url: &str,
        static_headers: &[(String, String)],
    ) -> McpHttpProbeResult {
        let http = match build_mcp_http_client(env, proxy).await {
            Ok(c) => c,
            Err(err) => {
                return McpHttpProbeResult {
                    url: server_url.to_owned(),
                    status: McpHttpProbeStatus::Error(format!("构建 HTTP 客户端失败：{err}")),
                };
            }
        };

        let has_static_auth = static_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        let has_saved_oauth = self.meta_for_url(server_url).is_some();

        let mut oauth_token: Option<String> = None;
        if !has_static_auth && has_saved_oauth {
            match self.resolve_bearer_token(env, proxy, server_url, false).await {
                Ok(tok) => oauth_token = tok,
                Err(_) => {
                    return McpHttpProbeResult {
                        url: server_url.to_owned(),
                        status: McpHttpProbeStatus::AuthRequired {
                            scope: self
                                .meta_for_url(server_url)
                                .and_then(|m| m.scope),
                            has_saved_oauth: true,
                        },
                    };
                }
            }
        }

        let attempt = probe_initialize_once(
            &http,
            server_url,
            static_headers,
            oauth_token.as_deref(),
        )
        .await;

        match attempt {
            ProbeOnceOutcome::Connected { tool_count } => McpHttpProbeResult {
                url: server_url.to_owned(),
                status: McpHttpProbeStatus::Connected {
                    tool_count,
                    uses_oauth: oauth_token.is_some(),
                },
            },
            ProbeOnceOutcome::Unauthorized { scope } => {
                // Retry once with a forced refresh if we had a saved OAuth token.
                if !has_static_auth && oauth_token.is_some()
                    && let Ok(Some(refreshed)) = self
                        .resolve_bearer_token(env, proxy, server_url, true)
                        .await
                    && let ProbeOnceOutcome::Connected { tool_count } =
                        probe_initialize_once(&http, server_url, static_headers, Some(&refreshed))
                            .await
                {
                    return McpHttpProbeResult {
                        url: server_url.to_owned(),
                        status: McpHttpProbeStatus::Connected {
                            tool_count,
                            uses_oauth: true,
                        },
                    };
                }
                McpHttpProbeResult {
                    url: server_url.to_owned(),
                    status: McpHttpProbeStatus::AuthRequired {
                        scope,
                        has_saved_oauth,
                    },
                }
            }
            ProbeOnceOutcome::Error(msg) => McpHttpProbeResult {
                url: server_url.to_owned(),
                status: McpHttpProbeStatus::Error(msg),
            },
        }
    }

    /// Runs the full MCP OAuth 2.1 + PKCE + Dynamic Client Registration browser login flow.
    /// Sends the browser authorization URL through `auth_url_tx` as soon as the local callback
    /// listener is ready, then waits for the browser redirect and exchanges the code for tokens.
    pub async fn start_oauth_login(
        &self,
        env: &ExecutionEnv,
        proxy: &ResolvedAgentProxy,
        server_url: &str,
        auth_url_tx: oneshot::Sender<String>,
    ) -> Result<McpOAuthMeta> {
        let canonical =
            canonical_mcp_url(server_url).ok_or_else(|| anyhow!("无效的 MCP 服务地址"))?;
        let http = build_mcp_http_client(env, proxy).await?;

        // 1. Trigger a lightweight unauthenticated probe to read `WWW-Authenticate` metadata.
        let challenge = fetch_www_authenticate_challenge(&http, server_url).await;

        // 2. Discover Protected Resource Metadata (RFC 9728) & Authorization Server Metadata (RFC 8414).
        let discovered = discover_oauth_metadata(&http, server_url, challenge.as_ref()).await?;

        // 3. Bind local ephemeral loopback callback listener on the host machine (same machine as browser).
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("无法绑定本地 OAuth 回调端口")?;
        let port = listener
            .local_addr()
            .context("无法读取 OAuth 回调端口")?
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");

        // 4. Register dynamic public client (RFC 7591).
        let registration = register_dynamic_client(
            &http,
            &discovered.registration_endpoint,
            &redirect_uri,
        )
        .await?;

        // 5. Generate PKCE S256 verifier/challenge and CSRF state.
        let code_verifier = generate_random_urlsafe_token();
        let code_challenge = pkce_s256_challenge(&code_verifier);
        let state = generate_random_urlsafe_token();

        let requested_scope = challenge
            .as_ref()
            .and_then(|c| c.scope.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                (!discovered.scopes_supported.is_empty())
                    .then(|| discovered.scopes_supported.join(" "))
            });

        let mut auth_url = Url::parse(&discovered.authorization_endpoint)
            .context("授权地址 (authorization_endpoint) 格式无效")?;
        {
            let mut pairs = auth_url.query_pairs_mut();
            pairs.append_pair("response_type", "code");
            pairs.append_pair("client_id", &registration.client_id);
            pairs.append_pair("redirect_uri", &redirect_uri);
            pairs.append_pair("state", &state);
            pairs.append_pair("code_challenge", &code_challenge);
            pairs.append_pair("code_challenge_method", "S256");
            if !discovered.resource.is_empty() {
                pairs.append_pair("resource", &discovered.resource);
            }
            if let Some(scope) = &requested_scope {
                pairs.append_pair("scope", scope);
            }
        }
        let _ = auth_url_tx.send(auth_url.to_string());

        // 6. Wait for browser redirect callback on 127.0.0.1:<port>/callback.
        let code = wait_for_oauth_callback(&listener, &state).await?;

        // 7. Exchange authorization code for access_token (+ optional refresh_token).
        let token_res = exchange_authorization_code(
            &http,
            &discovered.token_endpoint,
            &registration.client_id,
            registration.client_secret.as_deref(),
            &code,
            &redirect_uri,
            &code_verifier,
            &discovered.resource,
        )
        .await?;

        let meta = McpOAuthMeta {
            canonical_url: canonical.clone(),
            server_url: server_url.trim().to_owned(),
            resource: discovered.resource,
            token_endpoint: discovered.token_endpoint,
            client_id: registration.client_id,
            scope: token_res.scope.or(requested_scope),
            expires_at_unix: token_res.expires_at_unix,
            has_refresh_token: token_res.refresh_token.is_some(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        self.persist_tokens(
            &canonical,
            meta.clone(),
            &token_res.access_token,
            token_res.refresh_token.as_deref(),
            registration.client_secret.as_deref(),
        )?;
        Ok(meta)
    }

    fn persist_tokens(
        &self,
        canonical: &str,
        meta: McpOAuthMeta,
        access_token: &str,
        refresh_token: Option<&str>,
        client_secret: Option<&str>,
    ) -> Result<()> {
        let hash = keyring_prefix(canonical);
        self.secrets.save(&format!("{hash}-at"), access_token)?;
        if let Some(rt) = refresh_token.filter(|s| !s.trim().is_empty()) {
            self.secrets.save(&format!("{hash}-rt"), rt)?;
        }
        if let Some(cs) = client_secret.filter(|s| !s.trim().is_empty()) {
            self.secrets.save(&format!("{hash}-cs"), cs)?;
        }
        let mut guard = self.index.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(canonical.to_owned(), meta);
        let serialized = serde_json::to_string(&*guard)?;
        self.db.set_kv(OAUTH_INDEX_KV_KEY, &serialized)?;
        Ok(())
    }

    fn refresh_lock_for(&self, canonical: &str) -> Arc<AsyncMutex<()>> {
        if let Some(existing) = self
            .refresh_locks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(canonical)
        {
            return Arc::clone(existing);
        }
        let mut guard = self
            .refresh_locks
            .write()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            guard
                .entry(canonical.to_owned())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }
}

/// Canonicalizes an HTTP(S) MCP URL into a stable cache/keyring key (lowercase scheme+host,
/// default port stripped, fragment stripped, trailing slash normalized).
pub fn canonical_mcp_url(raw: &str) -> Option<String> {
    let mut parsed = Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return None;
    }
    parsed.set_fragment(None);
    let mut out = parsed.to_string();
    while out.len() > parsed.origin().ascii_serialization().len() + 1 && out.ends_with('/') {
        out.pop();
    }
    Some(out)
}

fn keyring_prefix(canonical_url: &str) -> String {
    let digest = sha256_hex(canonical_url.as_bytes());
    format!("mcp-{}", &digest[..32])
}

async fn build_mcp_http_client(
    env: &ExecutionEnv,
    proxy: &ResolvedAgentProxy,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .no_proxy();

    let (proxy_url, no_proxy_rules) = match proxy {
        ResolvedAgentProxy::Direct => (None, String::new()),
        ResolvedAgentProxy::Custom { url, no_proxy } => {
            (Some(url.clone()), normalize_no_proxy_list(no_proxy))
        }
        ResolvedAgentProxy::System => {
            let detected_proxy = env.detect_system_proxy().await;
            let detected_no_proxy = env
                .detect_system_no_proxy()
                .await
                .map(|raw| normalize_no_proxy_list(&raw))
                .unwrap_or_else(|| normalize_no_proxy_list(""));
            (detected_proxy, detected_no_proxy)
        }
    };

    if let Some(proxy_url) = proxy_url
        && let Ok(parsed_proxy) = Url::parse(&proxy_url)
    {
        let rules = Arc::new(no_proxy_rules);
        builder = builder.proxy(reqwest::Proxy::custom(move |target_url| {
            let host = target_url.host_str().unwrap_or("");
            if no_proxy_matches_host(&rules, host) {
                None
            } else {
                Some(parsed_proxy.clone())
            }
        }));
    }

    builder.build().context("初始化 HTTP 客户端失败")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WwwAuthChallenge {
    resource_metadata: Option<String>,
    scope: Option<String>,
}

fn parse_www_authenticate_bearer(header: &str) -> Option<WwwAuthChallenge> {
    let trimmed = header.trim();
    let lower = trimmed.to_ascii_lowercase();
    let bearer_pos = lower.find("bearer")?;
    let mut rest = trimmed[bearer_pos + "bearer".len()..].trim_start();
    let mut resource_metadata = None;
    let mut scope = None;

    while !rest.is_empty() {
        rest = rest.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        if rest.is_empty() {
            break;
        }
        let Some(eq_idx) = rest.find('=') else {
            break;
        };
        let key = rest[..eq_idx].trim().to_ascii_lowercase();
        let after_eq = rest[eq_idx + 1..].trim_start();
        let (val, consumed) = if let Some(quoted) = after_eq.strip_prefix('"') {
            let mut value = String::new();
            let mut chars = quoted.char_indices();
            let mut end_idx = quoted.len();
            let mut escaped = false;
            for (idx, ch) in &mut chars {
                if escaped {
                    value.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    end_idx = idx + 1;
                    break;
                } else {
                    value.push(ch);
                }
            }
            (value, 1 + end_idx)
        } else {
            let end_idx = after_eq
                .find(|c: char| c == ',' || c.is_whitespace())
                .unwrap_or(after_eq.len());
            (after_eq[..end_idx].to_owned(), end_idx)
        };
        if key == "resource_metadata" && !val.trim().is_empty() {
            resource_metadata = Some(val);
        } else if key == "scope" && !val.trim().is_empty() {
            scope = Some(val);
        }
        rest = &after_eq[consumed.min(after_eq.len())..];
    }

    Some(WwwAuthChallenge {
        resource_metadata,
        scope,
    })
}

enum ProbeOnceOutcome {
    Connected { tool_count: Option<usize> },
    Unauthorized { scope: Option<String> },
    Error(String),
}

async fn probe_initialize_once(
    http: &reqwest::Client,
    server_url: &str,
    static_headers: &[(String, String)],
    oauth_bearer: Option<&str>,
) -> ProbeOnceOutcome {
    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": "all-in-one",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });

    let mut req = http
        .post(server_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json");
    for (k, v) in static_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(tok) = oauth_bearer {
        req = req.bearer_auth(tok);
    }

    let resp = match req.json(&init_body).send().await {
        Ok(r) => r,
        Err(err) => return ProbeOnceOutcome::Error(classify_reqwest_error(&err)),
    };

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        let scope = resp
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_www_authenticate_bearer)
            .and_then(|c| c.scope);
        return ProbeOnceOutcome::Unauthorized { scope };
    }
    if !status.is_success() {
        let code = status.as_u16();
        let hint = if code == 502 || code == 503 {
            format!("HTTP {code}（可能是代理无法访问内网域名，或远端服务不可用）")
        } else {
            format!("HTTP {code}")
        };
        return ProbeOnceOutcome::Error(hint);
    }

    let session_id = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp.text().await.unwrap_or_default();
    if let Some(rpc_err) = extract_jsonrpc_error(&body) {
        return ProbeOnceOutcome::Error(rpc_err);
    }

    // Best-effort `notifications/initialized` + `tools/list` so UI can show exact tool count.
    let tool_count =
        fetch_tool_count(http, server_url, static_headers, oauth_bearer, session_id.as_deref())
            .await;
    ProbeOnceOutcome::Connected { tool_count }
}

async fn fetch_tool_count(
    http: &reqwest::Client,
    server_url: &str,
    static_headers: &[(String, String)],
    oauth_bearer: Option<&str>,
    session_id: Option<&str>,
) -> Option<usize> {
    let apply_headers = |mut req: reqwest::RequestBuilder| {
        req = req
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        for (k, v) in static_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(tok) = oauth_bearer {
            req = req.bearer_auth(tok);
        }
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        req
    };

    let _ = apply_headers(http.post(server_url))
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await;

    let resp = apply_headers(http.post(server_url))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.ok()?;
    let payload = parse_jsonrpc_or_sse_payload(&body)?;
    payload
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .map(Vec::len)
}

fn parse_jsonrpc_or_sse_payload(body: &str) -> Option<Value> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Some(val);
    }
    // Streamable HTTP may reply with `text/event-stream` (`data: {...}\n\n`).
    for line in trimmed.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            let payload = data.trim();
            if let Ok(val) = serde_json::from_str::<Value>(payload) {
                return Some(val);
            }
        }
    }
    None
}

fn extract_jsonrpc_error(body: &str) -> Option<String> {
    let val = parse_jsonrpc_or_sse_payload(body)?;
    let err = val.get("error").filter(|v| !v.is_null())?;
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("MCP 返回 JSON-RPC 错误");
    Some(msg.to_owned())
}

fn classify_reqwest_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "连接超时".to_owned()
    } else if err.is_connect() {
        "无法连接到 MCP 服务地址".to_owned()
    } else {
        format!("请求失败：{err}")
    }
}

async fn fetch_www_authenticate_challenge(
    http: &reqwest::Client,
    server_url: &str,
) -> Option<WwwAuthChallenge> {
    let resp = http
        .post(server_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "all-in-one", "version": env!("CARGO_PKG_VERSION") }
            }
        }))
        .send()
        .await
        .ok()?;
    resp.headers()
        .get(reqwest::header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_www_authenticate_bearer)
}

struct DiscoveredOAuthMetadata {
    resource: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: String,
    scopes_supported: Vec<String>,
}

async fn discover_oauth_metadata(
    http: &reqwest::Client,
    server_url: &str,
    challenge: Option<&WwwAuthChallenge>,
) -> Result<DiscoveredOAuthMetadata> {
    let parsed = Url::parse(server_url.trim()).context("MCP 服务地址格式无效")?;
    let origin = parsed.origin().ascii_serialization();
    let path = parsed.path().trim_end_matches('/');

    let mut prm_candidates: Vec<String> = Vec::new();
    if let Some(rm) = challenge.and_then(|c| c.resource_metadata.as_deref()) {
        prm_candidates.push(rm.to_owned());
    }
    if !path.is_empty() && path != "/" {
        prm_candidates.push(format!("{origin}/.well-known/oauth-protected-resource{path}"));
    }
    prm_candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));

    let mut prm_json: Option<Value> = None;
    for candidate in &prm_candidates {
        if let Ok(resp) = http.get(candidate).send().await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<Value>().await
        {
            prm_json = Some(val);
            break;
        }
    }

    let resource = prm_json
        .as_ref()
        .and_then(|v| v.get("resource").and_then(Value::as_str))
        .unwrap_or(server_url.trim())
        .to_owned();
    let scopes_supported: Vec<String> = prm_json
        .as_ref()
        .and_then(|v| v.get("scopes_supported").and_then(Value::as_array))
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let auth_server = prm_json
        .as_ref()
        .and_then(|v| v.get("authorization_servers").and_then(Value::as_array))
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or(&origin)
        .trim_end_matches('/')
        .to_owned();

    let auth_parsed = Url::parse(&auth_server).context("授权服务器地址格式无效")?;
    let auth_origin = auth_parsed.origin().ascii_serialization();
    let auth_path = auth_parsed.path().trim_end_matches('/');

    let mut as_candidates = Vec::new();
    if !auth_path.is_empty() && auth_path != "/" {
        as_candidates.push(format!(
            "{auth_origin}/.well-known/oauth-authorization-server{auth_path}"
        ));
        as_candidates.push(format!(
            "{auth_origin}/.well-known/openid-configuration{auth_path}"
        ));
    }
    as_candidates.push(format!("{auth_origin}/.well-known/oauth-authorization-server"));
    as_candidates.push(format!("{auth_server}/.well-known/openid-configuration"));

    let mut as_json: Option<Value> = None;
    for candidate in &as_candidates {
        if let Ok(resp) = http.get(candidate).send().await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<Value>().await
            && val.get("authorization_endpoint").is_some()
            && val.get("token_endpoint").is_some()
        {
            as_json = Some(val);
            break;
        }
    }
    let as_meta = as_json.ok_or_else(|| {
        anyhow!("未能发现该 MCP 的 OAuth 元数据（/.well-known/oauth-authorization-server）")
    })?;

    let authorization_endpoint = as_meta["authorization_endpoint"]
        .as_str()
        .context("OAuth 元数据缺少 authorization_endpoint")?
        .to_owned();
    let token_endpoint = as_meta["token_endpoint"]
        .as_str()
        .context("OAuth 元数据缺少 token_endpoint")?
        .to_owned();
    let registration_endpoint = as_meta["registration_endpoint"]
        .as_str()
        .ok_or_else(|| anyhow!("该 OAuth 服务未开启动态客户端注册（registration_endpoint），请改用静态 Bearer Token 请求头"))?
        .to_owned();

    Ok(DiscoveredOAuthMetadata {
        resource,
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        scopes_supported,
    })
}

struct DynamicClientRegistration {
    client_id: String,
    client_secret: Option<String>,
}

async fn register_dynamic_client(
    http: &reqwest::Client,
    registration_endpoint: &str,
    redirect_uri: &str,
) -> Result<DynamicClientRegistration> {
    let resp = http
        .post(registration_endpoint)
        .json(&json!({
            "client_name": "All-in-One",
            "redirect_uris": [redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        }))
        .send()
        .await
        .context("动态注册 OAuth 客户端请求失败")?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    ensure!(
        status.is_success(),
        "动态注册 OAuth 客户端失败（HTTP {}）：{}",
        status.as_u16(),
        body.chars().take(240).collect::<String>()
    );
    let val: Value = serde_json::from_str(&body).context("解析 OAuth 客户端注册响应失败")?;
    let client_id = val["client_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .context("OAuth 客户端注册响应缺少 client_id")?
        .to_owned();
    let client_secret = val["client_secret"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    Ok(DynamicClientRegistration {
        client_id,
        client_secret,
    })
}

async fn wait_for_oauth_callback(listener: &TcpListener, expected_state: &str) -> Result<String> {
    let run = async {
        loop {
            let (mut stream, _) = listener.accept().await.context("等待 OAuth 回调失败")?;
            let mut buf = vec![0u8; MAX_CALLBACK_REQUEST_BYTES];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req_text = String::from_utf8_lossy(&buf[..n]);
            let Some(request_line) = req_text.lines().next() else {
                continue;
            };
            let target = request_line.split_whitespace().nth(1).unwrap_or("/");
            let parsed = match Url::parse(&format!("http://127.0.0.1{target}")) {
                Ok(u) => u,
                Err(_) => continue,
            };
            if parsed.path() != "/callback" {
                let _ = write_http_response(
                    &mut stream,
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    "Not Found",
                )
                .await;
                continue;
            }
            let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
            if let Some(err_code) = params.get("error") {
                let desc = params
                    .get("error_description")
                    .map(String::as_str)
                    .unwrap_or(err_code.as_str());
                let _ = write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    &render_callback_html(false, desc),
                )
                .await;
                bail!("OAuth 授权被拒绝或失败：{desc}");
            }
            let state = params.get("state").map(String::as_str).unwrap_or("");
            if state != expected_state {
                let _ = write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    &render_callback_html(false, "state 校验失败，请返回 All-in-One 重试"),
                )
                .await;
                bail!("OAuth 回调 state 校验失败");
            }
            let Some(code) = params.get("code").filter(|c| !c.trim().is_empty()) else {
                let _ = write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    &render_callback_html(false, "回调缺少授权码 (code)"),
                )
                .await;
                bail!("OAuth 回调缺少授权码 (code)");
            };
            let _ = write_http_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                &render_callback_html(true, "授权已完成，可关闭此标签页返回 All-in-One。"),
            )
            .await;
            return Ok(code.clone());
        }
    };

    tokio::time::timeout(OAUTH_CALLBACK_TIMEOUT, run)
        .await
        .map_err(|_| anyhow!("等待浏览器 OAuth 回调超时（5 分钟），请重试"))?
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) -> Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

fn render_callback_html(ok: bool, detail: &str) -> String {
    let escaped = detail
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let (title, accent) = if ok {
        ("MCP OAuth 授权成功", "#22c55e")
    } else {
        ("MCP OAuth 授权失败", "#ef4444")
    };
    format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
         background:#0f1117;color:#e5e7eb;font-family:system-ui,-apple-system,sans-serif;}}\
         .card{{max-width:420px;padding:28px 32px;border-radius:14px;background:#171a22;\
         border:1px solid #262b36;text-align:center;box-shadow:0 16px 40px rgba(0,0,0,.45);}}\
         h1{{margin:0 0 10px;font-size:18px;color:{accent};}}p{{margin:0;font-size:14px;color:#9ca3af;line-height:1.6;}}</style>\
         </head><body><div class=\"card\"><h1>{title}</h1><p>{escaped}</p></div></body></html>"
    )
}

struct TokenExchangeResponse {
    access_token: String,
    refresh_token: Option<String>,
    scope: Option<String>,
    expires_at_unix: Option<i64>,
}

#[allow(clippy::too_many_arguments)]
async fn exchange_authorization_code(
    http: &reqwest::Client,
    token_endpoint: &str,
    client_id: &str,
    client_secret: Option<&str>,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    resource: &str,
) -> Result<TokenExchangeResponse> {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id),
        ("code_verifier", code_verifier),
    ];
    if !resource.is_empty() {
        form.push(("resource", resource));
    }
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }
    post_token_endpoint(http, token_endpoint, &form).await
}

async fn refresh_oauth_token(
    http: &reqwest::Client,
    meta: &McpOAuthMeta,
    refresh_token: &str,
    client_secret: Option<&str>,
) -> Result<TokenExchangeResponse> {
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", meta.client_id.as_str()),
    ];
    if !meta.resource.is_empty() {
        form.push(("resource", meta.resource.as_str()));
    }
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }
    post_token_endpoint(http, &meta.token_endpoint, &form).await
}

async fn post_token_endpoint(
    http: &reqwest::Client,
    token_endpoint: &str,
    form: &[(&str, &str)],
) -> Result<TokenExchangeResponse> {
    let resp = http
        .post(token_endpoint)
        .header("Accept", "application/json")
        .form(form)
        .send()
        .await
        .context("请求 OAuth token_endpoint 失败")?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    ensure!(
        status.is_success(),
        "获取 OAuth 令牌失败（HTTP {}）：{}",
        status.as_u16(),
        body.chars().take(240).collect::<String>()
    );
    let val: Value = serde_json::from_str(&body).context("解析 OAuth 令牌响应失败")?;
    let access_token = val["access_token"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .context("OAuth 令牌响应缺少 access_token")?
        .to_owned();
    let refresh_token = val["refresh_token"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let scope = val["scope"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let expires_at_unix = val["expires_in"]
        .as_i64()
        .filter(|&secs| secs > 0)
        .map(|secs| chrono::Utc::now().timestamp().saturating_add(secs));

    Ok(TokenExchangeResponse {
        access_token,
        refresh_token,
        scope,
        expires_at_unix,
    })
}

fn generate_random_urlsafe_token() -> String {
    let mut bytes = [0u8; 48];
    for chunk in bytes.as_chunks_mut::<16>().0 {
        chunk.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = sha256_bytes(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn sha256_hex(input: &[u8]) -> String {
    let digest = sha256_bytes(input);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Pure-Rust RFC 6234 SHA-256 implementation (used for PKCE `S256` and keyring account hashing
/// without adding extra Cargo dependencies).
fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_pkce_s256_match_rfc_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // RFC 7636 Appendix B test vector
        assert_eq!(
            pkce_s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn parses_www_authenticate_bearer_header_with_metadata_and_scope() {
        let header = r#"Bearer resource_metadata="http://workhub-mcp-http.cloud-domain-prod.workhub.ruijianai-inc.com/.well-known/oauth-protected-resource/mcp", scope="workhub:app:read""#;
        let parsed = parse_www_authenticate_bearer(header).expect("parsed");
        assert_eq!(
            parsed.resource_metadata.as_deref(),
            Some("http://workhub-mcp-http.cloud-domain-prod.workhub.ruijianai-inc.com/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(parsed.scope.as_deref(), Some("workhub:app:read"));
    }

    #[test]
    fn canonicalizes_mcp_urls_consistently() {
        assert_eq!(
            canonical_mcp_url("HTTP://Example.COM:80/mcp/"),
            Some("http://example.com/mcp".to_owned())
        );
        assert_eq!(
            canonical_mcp_url("https://example.com:443/mcp#frag"),
            Some("https://example.com/mcp".to_owned())
        );
        assert_eq!(canonical_mcp_url("ftp://example.com/mcp"), None);
    }

    #[test]
    fn sse_and_json_rpc_payload_parser_extracts_tool_lists() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"a\"},{\"name\":\"b\"}]}}\n\n";
        let val = parse_jsonrpc_or_sse_payload(sse).expect("sse");
        assert_eq!(val.pointer("/result/tools").unwrap().as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn oauth_manager_persists_secrets_outside_sqlite_and_cleans_up_on_logout() {
        let db = Database::open_in_memory().expect("db");
        let secrets = Arc::new(OsSecretStore::in_memory());
        let mgr = McpOAuthManager::new(db.clone(), secrets.clone());
        let url = "http://workhub.internal/mcp";
        let canonical = canonical_mcp_url(url).unwrap();
        let meta = McpOAuthMeta {
            canonical_url: canonical.clone(),
            server_url: url.to_owned(),
            resource: url.to_owned(),
            token_endpoint: "http://workhub.internal/oauth2/token".to_owned(),
            client_id: "cid-1".to_owned(),
            scope: Some("workhub:app:read".to_owned()),
            expires_at_unix: Some(chrono::Utc::now().timestamp() + 3600),
            has_refresh_token: true,
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        mgr.persist_tokens(&canonical, meta, "secret-access-tok", Some("secret-refresh-tok"), None)
            .expect("persist");

        // SQLite KV stores metadata only, never access or refresh tokens.
        let kv_raw = db.get_kv(OAUTH_INDEX_KV_KEY).unwrap().unwrap();
        assert!(!kv_raw.contains("secret-access-tok"));
        assert!(!kv_raw.contains("secret-refresh-tok"));

        let resolved = mgr
            .resolve_bearer_token(&ExecutionEnv::Local, &ResolvedAgentProxy::Direct, url, false)
            .await
            .expect("resolve");
        assert_eq!(resolved.as_deref(), Some("secret-access-tok"));

        mgr.logout(url).expect("logout");
        assert!(mgr.meta_for_url(url).is_none());
        assert_eq!(
            mgr.resolve_bearer_token(&ExecutionEnv::Local, &ResolvedAgentProxy::Direct, url, false)
                .await
                .unwrap(),
            None
        );
    }
}
