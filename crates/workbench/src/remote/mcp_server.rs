//! In-process, scoped Streamable HTTP MCP Server (`aio_orchestrator` & `aio_todo`).
//!
//! Security & isolation invariants:
//! - Never written to global CLI configs (`mcp_config.json`, `config.toml`) or project `.mcp.json`.
//! - `BOT_PROJECT_ID` sessions receive the `BotOrchestrator` token (full workspace, wiki, todo,
//!   and non-prod vault tools).
//! - Regular sessions (when `AgentSettings::todo_mcp_enabled` is true) receive a per-session
//!   `SessionTodo` token restricted strictly to `aio_todo_*` tools scoped to `(session_id, project_id)`.
//! - For `ExecutionEnv::Local`, serves directly on `127.0.0.1:<ephemeral_port>/mcp`.
//! - For `ExecutionEnv::Wsl`, runs a lightweight WSL-local loopback HTTP relay over `wsl.exe`
//!   stdin/stdout so WSL2 NAT & Windows Firewall never block MCP calls.
//! - Credential lookups strictly block production-tagged/named targets (`VaultEnv::Prod`,
//!   `prod`, `production`, `生产`, `线上`).

mod broker;
mod policy;
mod protocol;
mod tools;
mod transport;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use aio_agent::McpServerInjection;
use aio_platform::ExecutionEnv;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Child;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::service::WorkbenchService;

pub const BOT_MCP_SERVER_NAME: &str = "aio_orchestrator";
pub const SESSION_TODO_MCP_SERVER_NAME: &str = "aio_todo";

/// Authorization scope attached to a Bearer token accepted by the in-process MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum McpTokenScope {
    /// Exclusive to `BOT_PROJECT_ID`: full workspace orchestration, wiki, todo, and non-prod vault.
    BotOrchestrator,
    /// Attached to a regular coding/wiki session: strictly limited to `aio_todo_*` tools bound to
    /// the originating session and project.
    SessionTodo {
        session_id: String,
        project_id: String,
    },
}

impl McpTokenScope {
    pub fn server_name(&self) -> &'static str {
        match self {
            Self::BotOrchestrator => BOT_MCP_SERVER_NAME,
            Self::SessionTodo { .. } => SESSION_TODO_MCP_SERVER_NAME,
        }
    }
}

/// Explicitly user-authorized credential target granted to a specific session when the user
/// attaches `@主机`, `@数据库`, or `@密钥库` in the composer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AuthorizedCredentialRef {
    Host(Uuid),
    Database(String),
    Vault(String),
}

/// Thread-safe registry mapping active Bearer tokens to their [`McpTokenScope`] and tracking
/// per-session explicitly authorized credential IDs.
pub(crate) struct McpTokenRegistry {
    bot_token: String,
    session_tokens: std::sync::RwLock<HashMap<String, McpTokenScope>>,
    session_credentials: std::sync::RwLock<HashMap<String, HashSet<AuthorizedCredentialRef>>>,
}

impl McpTokenRegistry {
    pub fn new(bot_token: String) -> Self {
        Self {
            bot_token,
            session_tokens: std::sync::RwLock::new(HashMap::new()),
            session_credentials: std::sync::RwLock::new(HashMap::new()),
        }
    }

    pub fn authorize_session_credentials(
        &self,
        session_id: &str,
        creds: &[AuthorizedCredentialRef],
    ) {
        if creds.is_empty() {
            return;
        }
        let mut guard = self
            .session_credentials
            .write()
            .expect("mcp session_credentials lock");
        let entry = guard.entry(session_id.to_owned()).or_default();
        for cred in creds {
            entry.insert(cred.clone());
        }
    }

    pub fn is_credential_authorized(
        &self,
        session_id: &str,
        cred: &AuthorizedCredentialRef,
    ) -> bool {
        self.session_credentials
            .read()
            .expect("mcp session_credentials lock")
            .get(session_id)
            .is_some_and(|set| set.contains(cred))
    }

    pub fn clear_session_credentials(&self, session_id: &str) {
        self.session_credentials
            .write()
            .expect("mcp session_credentials lock")
            .remove(session_id);
    }

    pub fn resolve(&self, token: &str) -> Option<McpTokenScope> {
        if token.is_empty() {
            return None;
        }
        if token == self.bot_token {
            return Some(McpTokenScope::BotOrchestrator);
        }
        self.session_tokens
            .read()
            .expect("mcp session_tokens lock")
            .get(token)
            .cloned()
    }

    /// Issues a fresh per-session Bearer token for `aio_todo_*` tools, replacing any prior token
    /// issued for the same `session_id` so reconnects never accumulate stale tokens.
    pub fn issue_session_todo(&self, session_id: &str, project_id: &str) -> String {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut guard = self
            .session_tokens
            .write()
            .expect("mcp session_tokens lock");
        guard.retain(|_, scope| match scope {
            McpTokenScope::SessionTodo { session_id: sid, .. } => sid != session_id,
            McpTokenScope::BotOrchestrator => true,
        });
        guard.insert(
            token.clone(),
            McpTokenScope::SessionTodo {
                session_id: session_id.to_owned(),
                project_id: project_id.to_owned(),
            },
        );
        token
    }

    pub fn revoke_session(&self, session_id: &str) {
        self.session_tokens
            .write()
            .expect("mcp session_tokens lock")
            .retain(|_, scope| match scope {
                McpTokenScope::SessionTodo { session_id: sid, .. } => sid != session_id,
                McpTokenScope::BotOrchestrator => true,
            });
    }
}

struct LocalHttpServer {
    port: u16,
    task: JoinHandle<()>,
}

struct WslRelayHandle {
    port: u16,
    task: JoinHandle<()>,
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
}

/// Manages the lifecycle of the in-process MCP server and any WSL loopback relays,
/// serving both Bot-exclusive orchestration and per-session scoped `aio_todo` tools.
pub(crate) struct BotMcpHub {
    bot_token: String,
    registry: Arc<McpTokenRegistry>,
    local: tokio::sync::Mutex<Option<LocalHttpServer>>,
    wsl_relays: tokio::sync::Mutex<HashMap<String, WslRelayHandle>>,
}

impl BotMcpHub {
    pub fn new() -> Self {
        let bot_token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let registry = Arc::new(McpTokenRegistry::new(bot_token.clone()));
        Self {
            bot_token,
            registry,
            local: tokio::sync::Mutex::new(None),
            wsl_relays: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    pub async fn injection_for_env(
        &self,
        env: &ExecutionEnv,
        service: &Arc<WorkbenchService>,
    ) -> Result<McpServerInjection> {
        let port = self.ensure_endpoint_port(env, service).await?;
        Ok(McpServerInjection::bearer_http(
            BOT_MCP_SERVER_NAME,
            format!("http://127.0.0.1:{port}/mcp"),
            self.bot_token.clone(),
        ))
    }

    pub async fn injection_for_session_todo(
        &self,
        env: &ExecutionEnv,
        service: &Arc<WorkbenchService>,
        session_id: &str,
        project_id: &str,
    ) -> Result<McpServerInjection> {
        let port = self.ensure_endpoint_port(env, service).await?;
        let token = self.registry.issue_session_todo(session_id, project_id);
        Ok(McpServerInjection::bearer_http(
            SESSION_TODO_MCP_SERVER_NAME,
            format!("http://127.0.0.1:{port}/mcp"),
            token,
        ))
    }

    pub fn revoke_session(&self, session_id: &str) {
        self.registry.revoke_session(session_id);
    }

    pub fn authorize_session_credentials(
        &self,
        session_id: &str,
        creds: &[AuthorizedCredentialRef],
    ) {
        self.registry
            .authorize_session_credentials(session_id, creds);
    }

    pub fn clear_session_credentials(&self, session_id: &str) {
        self.registry.clear_session_credentials(session_id);
    }

    async fn ensure_endpoint_port(
        &self,
        env: &ExecutionEnv,
        service: &Arc<WorkbenchService>,
    ) -> Result<u16> {
        match env {
            ExecutionEnv::Local => self.ensure_local_server(service).await,
            ExecutionEnv::Wsl { distro } => self.ensure_wsl_relay(distro, service).await,
        }
    }

    async fn ensure_local_server(&self, service: &Arc<WorkbenchService>) -> Result<u16> {
        let mut guard = self.local.lock().await;
        if let Some(existing) = guard.as_ref()
            && !existing.task.is_finished()
        {
            return Ok(existing.port);
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context("绑定本地 MCP 端口失败")?;
        let port = listener.local_addr()?.port();
        let registry = Arc::clone(&self.registry);
        let weak_svc = Arc::downgrade(service);

        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let reg = Arc::clone(&registry);
                let svc = weak_svc.clone();
                tokio::spawn(async move {
                    let _ = transport::handle_http_connection(stream, reg, svc).await;
                });
            }
        });
        *guard = Some(LocalHttpServer { port, task });
        Ok(port)
    }

    async fn ensure_wsl_relay(
        &self,
        distro: &str,
        service: &Arc<WorkbenchService>,
    ) -> Result<u16> {
        let mut guard = self.wsl_relays.lock().await;
        if let Some(existing) = guard.get(distro)
            && !existing.task.is_finished()
        {
            return Ok(existing.port);
        }

        let env = ExecutionEnv::Wsl {
            distro: distro.to_owned(),
        };
        let mut child = env
            .spawn_stdio("python3", &["-u", "-c", transport::WSL_MCP_RELAY_PY], "/tmp")
            .with_context(|| format!("在 WSL ({distro}) 中启动 MCP 本地桥接失败（需要 python3）"))?
            .child;
        let mut stdin = child.stdin.take().context("WSL MCP relay missing stdin")?;
        let stdout = child.stdout.take().context("WSL MCP relay missing stdout")?;
        let mut lines = BufReader::new(stdout).lines();

        let first_line = tokio::time::timeout(Duration::from_secs(8), lines.next_line())
            .await
            .context("等待 WSL MCP 桥接端口超时")?
            .context("读取 WSL MCP 桥接端口失败")?
            .context("WSL MCP 桥接进程提前退出")?;
        let port: u16 = first_line
            .trim()
            .strip_prefix("PORT=")
            .and_then(|s| s.parse().ok())
            .with_context(|| format!("WSL MCP 桥接返回了无效端口：{first_line}"))?;

        let registry = Arc::clone(&self.registry);
        let weak_svc = Arc::downgrade(service);
        let child_arc = Arc::new(tokio::sync::Mutex::new(Some(child)));
        let task = tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let auth = frame["auth"].as_str().unwrap_or_default();
                let body = frame["body"].as_str().unwrap_or_default();
                let (status, resp_body) =
                    protocol::dispatch_mcp_http_payload(auth, body, &registry, &weak_svc).await;
                let out = json!({
                    "id": frame["id"],
                    "status": status,
                    "body": resp_body,
                });
                if let Ok(serialized) = serde_json::to_string(&out)
                    && (stdin.write_all(serialized.as_bytes()).await.is_err()
                        || stdin.write_all(b"\n").await.is_err()
                        || stdin.flush().await.is_err())
                {
                    break;
                }
            }
        });

        guard.insert(
            distro.to_owned(),
            WslRelayHandle {
                port,
                task,
                child: child_arc,
            },
        );
        Ok(port)
    }

    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.local.try_lock()
            && let Some(srv) = guard.take()
        {
            srv.task.abort();
        }
        if let Ok(mut guard) = self.wsl_relays.try_lock() {
            for (_, relay) in guard.drain() {
                relay.task.abort();
                if let Ok(mut ch) = relay.child.try_lock()
                    && let Some(mut child) = ch.take()
                {
                    let _ = child.start_kill();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use serde_json::Value;

    use super::{BOT_MCP_SERVER_NAME, McpTokenRegistry, SESSION_TODO_MCP_SERVER_NAME};
    use super::policy::is_production_label;
    use super::protocol::dispatch_mcp_http_payload;
    use crate::service::WorkbenchService;

    #[test]
    fn production_label_detector_catches_chinese_and_english_tokens() {
        assert!(is_production_label("生产订单库", "", &[]));
        assert!(is_production_label("payment-prod-01", "", &[]));
        assert!(is_production_label("redis-main", "线上环境", &[]));
        assert!(is_production_label("db-a", "", &["PRD".to_owned()]));
        assert!(!is_production_label("dev-mysql", "测试组", &["staging".to_owned()]));
        assert!(!is_production_label("product-catalog-dev", "研发", &[]));
    }

    #[tokio::test]
    async fn mcp_http_dispatcher_enforces_bearer_token_and_scopes_tools() {
        let registry = McpTokenRegistry::new("secret-token".to_owned());
        let session_tok = registry.issue_session_todo("sess-1", "proj-1");
        let weak: Weak<WorkbenchService> = Weak::new();

        let (status, _) = dispatch_mcp_http_payload(
            "Bearer wrong-token",
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 401);

        // Bot token gets full orchestrator server + all tools including todo tools.
        let (status, body) = dispatch_mcp_http_payload(
            "Bearer secret-token",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["serverInfo"]["name"], BOT_MCP_SERVER_NAME);

        let (status, body) = dispatch_mcp_http_payload(
            "Bearer secret-token",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        let tools = v["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 22);
        assert!(tools.iter().any(|t| t["name"] == "aio_list_workspaces"));
        assert!(tools.iter().any(|t| t["name"] == "aio_send_weixin_image"));
        assert!(tools.iter().any(|t| t["name"] == "aio_wiki_search"));
        assert!(tools.iter().any(|t| t["name"] == "aio_get_secret"));
        assert!(tools.iter().any(|t| t["name"] == "aio_todo_add"));
        assert!(tools.iter().any(|t| t["name"] == "aio_ssh_exec"));
        assert!(tools.iter().any(|t| t["name"] == "aio_db_query"));
        assert!(tools.iter().any(|t| t["name"] == "aio_exec_with_secrets"));

        // Session token gets todo tools, wiki save raw, and the 3 zero-plaintext broker tools.
        let auth_sess = format!("Bearer {session_tok}");
        let (status, body) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["serverInfo"]["name"], SESSION_TODO_MCP_SERVER_NAME);

        let (status, body) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        let sess_tools = v["result"]["tools"].as_array().unwrap();
        assert_eq!(sess_tools.len(), 7);
        assert!(sess_tools.iter().all(|t| {
            let name = t["name"].as_str().unwrap();
            name.starts_with("aio_todo_")
                || matches!(
                    name,
                    "aio_wiki_save_raw"
                        | "aio_ssh_exec"
                        | "aio_db_query"
                        | "aio_exec_with_secrets"
                )
        }));

        // Revoking the session invalidates its Bearer token immediately.
        registry.revoke_session("sess-1");
        let (status, _) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/list"}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn session_todo_mcp_binds_project_and_blocks_bot_only_tools() {
        let db = aio_platform::Database::open_in_memory().unwrap();
        let registry_agents = crate::AgentRegistry::new([
            std::sync::Arc::new(aio_agent_agy::Agy) as std::sync::Arc<dyn aio_agent::AgentProvider>,
            std::sync::Arc::new(aio_agent_codex::Codex),
        ])
        .unwrap();
        let svc = WorkbenchService::new(
            db,
            tokio::runtime::Handle::current(),
            registry_agents,
        )
        .unwrap();
        let proj = svc
            .add_project(
                "demo".into(),
                "/tmp/demo".into(),
                aio_platform::ExecutionEnv::Local,
            )
            .unwrap();
        let registry = McpTokenRegistry::new("bot-secret".to_owned());
        let sess_tok = registry.issue_session_todo("sess-nonexistent", &proj.id);
        let auth_sess = format!("Bearer {sess_tok}");
        let weak = std::sync::Arc::downgrade(&svc);

        // Session token cannot call Bot-only tools (workspace or wiki read).
        let (status, body) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"aio_list_workspaces","arguments":{}}}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["isError"], true);

        // Session token lists todo tools plus curated wiki capture (`aio_wiki_save_raw`).
        let (status, list_body) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/list","params":{}}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let listed: Value = serde_json::from_str(&list_body).unwrap();
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"aio_todo_add"));
        assert!(names.contains(&"aio_wiki_save_raw"));
        assert!(!names.contains(&"aio_list_workspaces"));
        assert!(!names.contains(&"aio_get_secret"));

        // Session token can add, list, and update todos scoped to its project.
        let (status, body) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"aio_todo_add","arguments":{"title":"补齐日志脱敏","detail":"检查 stderr 输出","priority":"high","tags":["security"]}}}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["isError"], false);

        let todos = svc.list_todos(Some(&proj.id));
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].title, "补齐日志脱敏");
        assert_eq!(todos[0].priority, crate::TodoPriority::High);

        let prefix = &todos[0].id[..8];
        let update_req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "aio_todo_update",
                "arguments": { "id": prefix, "status": "done" }
            }
        })
        .to_string();
        let (status, body) =
            dispatch_mcp_http_payload(&auth_sess, &update_req, &registry, &weak).await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["isError"], false);
        assert_eq!(svc.open_todo_count(), 0);

        // Strict closed-enum validation rejects unknown scope/detail_level/section/kind/agent.
        let auth_bot = "Bearer bot-secret";
        for (tool, arguments) in [
            ("aio_todo_list", serde_json::json!({ "scope": "invalid_scope" })),
            ("aio_todo_list", serde_json::json!({ "scope": 123 })),
            (
                "aio_inspect_session",
                serde_json::json!({ "session_id": "s1", "detail_level": "everything" }),
            ),
            (
                "aio_create_session",
                serde_json::json!({ "project_id": proj.id, "agent": "unknown_cli" }),
            ),
            ("aio_wiki_list", serde_json::json!({ "section": "secret_dir" })),
            ("aio_vault_search", serde_json::json!({ "kind": "password" })),
        ] {
            let req = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": { "name": tool, "arguments": arguments }
            })
            .to_string();
            let (status, body) =
                dispatch_mcp_http_payload(auth_bot, &req, &registry, &weak).await;
            assert_eq!(status, 200, "tool={tool}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                v["result"]["isError"], true,
                "expected strict rejection for tool={tool}, body={body}"
            );
        }

        // Disabling todo_mcp_enabled hides aio_todo_* from SessionTodo while keeping broker & wiki tools.
        let mut settings = svc.agent_settings();
        settings.todo_mcp_enabled = false;
        svc.save_agent_settings(settings).unwrap();

        let (status, list_body) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":101,"method":"tools/list","params":{}}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let listed: Value = serde_json::from_str(&list_body).unwrap();
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(!names.contains(&"aio_todo_add"));
        assert!(names.contains(&"aio_wiki_save_raw"));
        assert!(names.contains(&"aio_ssh_exec"));
        assert!(names.contains(&"aio_db_query"));
        assert!(names.contains(&"aio_exec_with_secrets"));

        let (status, call_body) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":102,"method":"tools/call","params":{"name":"aio_todo_add","arguments":{"title":"should fail"}}}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&call_body).unwrap();
        assert_eq!(v["result"]["isError"], true);

        // Unauthorized session broker call is rejected cleanly.
        let (status, broker_body) = dispatch_mcp_http_payload(
            &auth_sess,
            r#"{"jsonrpc":"2.0","id":103,"method":"tools/call","params":{"name":"aio_exec_with_secrets","arguments":{"command":"echo hi","env_bindings":{"MY_KEY":"vault:nonexistent"}}}}"#,
            &registry,
            &weak,
        )
        .await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&broker_body).unwrap();
        assert_eq!(v["result"]["isError"], true);
    }
}
