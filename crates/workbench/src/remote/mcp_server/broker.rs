//! Zero-plaintext credential broker MCP tools (`aio_ssh_exec`, `aio_db_query`,
//! `aio_exec_with_secrets`).
//!
//! Security model:
//! - Plaintext SSH passwords, DB passwords, and Vault secrets NEVER enter LLM prompts or
//!   chat histories. `@` mentions only pass non-sensitive metadata + opaque `credential_id`s.
//! - Regular coding/wiki sessions (`McpTokenScope::SessionTodo`) can ONLY invoke broker tools
//!   on credentials explicitly `@`-authorized by the user in that session.
//! - `BotOrchestrator` sessions can invoke broker tools on non-production credentials or on
//!   credentials explicitly `@`-authorized in the Bot dock.
//! - `aio_exec_with_secrets` injects resolved secrets strictly via child process memory
//!   environment variables (`EnvOverlay`), never via `.env` files or CLI arguments, and
//!   rejects loader/execution hijack variables (`LD_PRELOAD`, `PATH`, `NODE_OPTIONS`, etc.).
//! - All tool outputs and error strings pass through [`scrub_secrets`] (raw + URL-encoded +
//!   Base64 standard & URL-safe) before returning to the model.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use aio_db::ide_core::CancellationToken;
use aio_db::{DbKernel, DbSecretStore, SqlWorkbenchStoreState, classify_sql_risk};
use aio_platform::{EnvOverlay, ExecutionEnv};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::policy::{is_production_label, is_vault_entry_prod, shared_db_kernel};
use super::{AuthorizedCredentialRef, McpTokenRegistry, McpTokenScope};
use crate::remote::BOT_PROJECT_ID;
use crate::service::WorkbenchService;
use crate::vault::VaultEntryKind;

const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 60;
const MAX_EXEC_TIMEOUT_SECS: u64 = 300;
const DEFAULT_DB_LIMIT: usize = 100;
const MAX_DB_LIMIT: usize = 500;
const MAX_SQL_STATEMENTS: usize = 10;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_LOCAL_STDOUT_BYTES: usize = 256 * 1024;
const MAX_LOCAL_STDERR_BYTES: usize = 64 * 1024;
const MAX_ENV_BINDINGS: usize = 32;

const BLOCKED_ENV_VARS: &[&str] = &[
    "PATH",
    "PATHEXT",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "LD_DEBUG",
    "LD_CONFIG_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "IFS",
    "BASH_ENV",
    "ENV",
    "CDPATH",
    "SHELLOPTS",
    "BASHOPTS",
    "PS4",
    "PROMPT_COMMAND",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PYTHONHOME",
    "PERL5OPT",
    "RUBYOPT",
    "CLASSPATH",
    "WSLENV",
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "AIO_SSH_ASKPASS_ID",
    "COMSPEC",
    "SYSTEMROOT",
];

pub(super) fn broker_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "aio_ssh_exec",
            "description": "使用 AIO 本地托管的 SSH 凭据在已授权主机上执行远程 Shell 命令（支持多行脚本），密码/私钥口令全程不出本机且输出自动脱敏。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "host_id": {
                        "type": "string",
                        "description": "目标 SSH 主机 UUID（来自 @主机 上下文中的 host_id）"
                    },
                    "command": {
                        "type": "string",
                        "description": "要在远端执行的 Shell 命令或脚本（通过 sh -s 管道执行）"
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "default": 60,
                        "minimum": 1,
                        "maximum": 300,
                        "description": "可选，执行超时秒数（默认 60，最大 300）"
                    }
                },
                "required": ["host_id", "command"]
            }
        }),
        json!({
            "name": "aio_db_query",
            "description": "使用 AIO 本地托管的数据库与跳板机凭据执行 SQL 查询或 Redis 命令，自动遵守数据源只读保护并脱敏返回结果，密码全程不出本机。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "db_id": {
                        "type": "string",
                        "description": "目标数据库连接 ID（来自 @数据库 上下文中的 db_id）"
                    },
                    "query": {
                        "type": "string",
                        "description": "要执行的 SQL 语句或 Redis 命令（例如 SELECT ... 或 GET key）"
                    },
                    "database": {
                        "type": "string",
                        "description": "可选，覆盖默认数据库名（SQL）或逻辑库序号 0..15（Redis）"
                    },
                    "limit": {
                        "type": "integer",
                        "default": 100,
                        "minimum": 1,
                        "maximum": 500,
                        "description": "可选，最大返回行数（仅 SQL，默认 100，最大 500）"
                    }
                },
                "required": ["db_id", "query"]
            }
        }),
        json!({
            "name": "aio_exec_with_secrets",
            "description": "在当前会话工作目录中执行本地命令或脚本（Python/Shell/Node/Go/CLI 等），并由 AIO 在子进程启动时将已授权凭据通过内存环境变量注入（不写 .env、不进命令行参数、输出自动脱敏）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "要执行的本地命令（脚本内直接读取 env_bindings 中声明的环境变量）"
                    },
                    "env_bindings": {
                        "type": "object",
                        "description": "环境变量名到凭据引用的映射，例如 {\"DB_PASS\": \"db:<db_id>\", \"API_KEY\": \"vault:<vault_id>\", \"SK\": \"vault:<vault_id>:SK\", \"SSH_PASS\": \"host:<host_id>\"}",
                        "additionalProperties": { "type": "string" }
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "default": 60,
                        "minimum": 1,
                        "maximum": 300,
                        "description": "可选，执行超时秒数（默认 60，最大 300）"
                    }
                },
                "required": ["command", "env_bindings"]
            }
        }),
    ]
}

pub(super) fn is_broker_tool(name: &str) -> bool {
    matches!(
        name,
        "aio_ssh_exec" | "aio_db_query" | "aio_exec_with_secrets"
    )
}

pub(super) async fn execute_broker_tool(
    service: &Arc<WorkbenchService>,
    registry: &McpTokenRegistry,
    scope: &McpTokenScope,
    tool_name: &str,
    args: &Value,
) -> Result<String> {
    match tool_name {
        "aio_ssh_exec" => execute_ssh_exec(service, registry, scope, args).await,
        "aio_db_query" => execute_db_query(service, registry, scope, args).await,
        "aio_exec_with_secrets" => execute_with_secrets(service, registry, scope, args).await,
        other => bail!("未知的凭据托管 MCP 工具：{other}"),
    }
}

/// Replaces every occurrence of any secret (raw, URL-encoded, Base64 standard, and Base64
/// URL-safe no-pad) with `[REDACTED]`. Secrets shorter than 3 bytes are skipped to avoid
/// mangling normal numbers or short punctuation.
pub(crate) fn scrub_secrets(text: &str, secrets: &[String]) -> String {
    if text.is_empty() || secrets.is_empty() {
        return text.to_owned();
    }
    let mut needles = Vec::new();
    let mut seen = HashSet::new();
    for raw in secrets {
        if raw.len() < 3 {
            continue;
        }
        if seen.insert(raw.clone()) {
            needles.push(raw.clone());
        }
        if raw.len() >= 4 {
            let url_enc = utf8_percent_encode(raw, NON_ALPHANUMERIC).to_string();
            if url_enc != *raw && seen.insert(url_enc.clone()) {
                needles.push(url_enc);
            }
            let b64_std = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
            if seen.insert(b64_std.clone()) {
                needles.push(b64_std);
            }
            let b64_url = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.as_bytes());
            if seen.insert(b64_url.clone()) {
                needles.push(b64_url);
            }
        }
    }
    if needles.is_empty() {
        return text.to_owned();
    }
    // Replace longer representations before shorter substrings.
    needles.sort_by_key(|a| std::cmp::Reverse(a.len()));
    let mut out = text.to_owned();
    for needle in &needles {
        if out.contains(needle.as_str()) {
            out = out.replace(needle.as_str(), "[REDACTED]");
        }
    }
    out
}

pub(crate) fn validate_env_var_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 128,
        "无效的环境变量名：{name}（长度需在 1..=128 之间）"
    );
    let mut bytes = name.bytes();
    let first = bytes.next().unwrap_or_default();
    ensure!(
        first.is_ascii_alphabetic() || first == b'_',
        "无效的环境变量名：{name}（必须以英文字母或下划线开头）"
    );
    ensure!(
        bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "无效的环境变量名：{name}（仅允许 ASCII 字母、数字与下划线）"
    );
    let upper = name.to_ascii_uppercase();
    if BLOCKED_ENV_VARS.contains(&upper.as_str()) {
        bail!("安全策略拦截：禁止将凭据注入受保护的系统/加载器环境变量 `{name}`");
    }
    Ok(())
}

fn ensure_credential_authorized(
    registry: &McpTokenRegistry,
    scope: &McpTokenScope,
    cred: &AuthorizedCredentialRef,
    is_prod: bool,
    display_name: &str,
) -> Result<()> {
    match scope {
        McpTokenScope::SessionTodo { session_id, .. } => {
            if registry.is_credential_authorized(session_id, cred) {
                Ok(())
            } else {
                bail!(
                    "未授权访问凭据「{display_name}」：请先让用户在当前会话输入框中通过 @ 引用挂载该资源后再执行。"
                )
            }
        }
        McpTokenScope::BotOrchestrator => {
            if !is_prod || registry.is_credential_authorized(BOT_PROJECT_ID, cred) {
                Ok(())
            } else {
                bail!(
                    "安全策略拦截：「{display_name}」属于生产环境，请先在桌面端 Bot 输入框中通过 @ 手动挂载确认授权。"
                )
            }
        }
    }
}

fn parse_timeout_secs(args: &Value) -> Result<u64> {
    match args.get("timeout_secs") {
        None | Some(Value::Null) => Ok(DEFAULT_EXEC_TIMEOUT_SECS),
        Some(v) => {
            let secs = v
                .as_u64()
                .context("参数 timeout_secs 必须为正整数")?;
            Ok(secs.clamp(1, MAX_EXEC_TIMEOUT_SECS))
        }
    }
}

fn required_non_empty_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("缺少必填参数：{key}"))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

async fn execute_ssh_exec(
    service: &Arc<WorkbenchService>,
    registry: &McpTokenRegistry,
    scope: &McpTokenScope,
    args: &Value,
) -> Result<String> {
    let host_id_raw = required_non_empty_str(args, "host_id")?;
    let command = required_non_empty_str(args, "command")?;
    let timeout_secs = parse_timeout_secs(args)?;

    let host_uuid =
        Uuid::parse_str(host_id_raw).with_context(|| format!("无效的 host_id：{host_id_raw}"))?;
    let hosts = service.load_hosts()?;
    let host = hosts
        .into_iter()
        .find(|h| h.id == host_uuid)
        .with_context(|| format!("找不到 SSH 主机：{host_id_raw}"))?;

    let is_prod = is_production_label(&host.name, &host.group, &host.tags)
        || is_production_label(&host.address, "", &[]);
    ensure_credential_authorized(
        registry,
        scope,
        &AuthorizedCredentialRef::Host(host.id),
        is_prod,
        &host.name,
    )?;

    let mut secrets_to_scrub = Vec::new();
    if let Ok(Some(sec)) = aio_platform::ssh::read_secret(&host)
        && !sec.as_str().is_empty()
    {
        secrets_to_scrub.push(sec.as_str().to_owned());
    }

    let output = host
        .exec_remote(command, Duration::from_secs(timeout_secs))
        .await
        .map_err(|err| anyhow::anyhow!("{}", scrub_secrets(&format!("{err:#}"), &secrets_to_scrub)))?;

    let stdout = scrub_secrets(&output.stdout, &secrets_to_scrub);
    let stderr = scrub_secrets(&output.stderr, &secrets_to_scrub);

    let mut sections = vec![format!(
        "SSH 执行完成：{} ({}) | exit_code={}",
        host.name,
        host.endpoint(),
        output
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_owned())
    )];
    if !stdout.is_empty() {
        let trunc = if output.stdout_truncated {
            "（已截断）"
        } else {
            ""
        };
        sections.push(format!("### stdout{trunc}\n```\n{stdout}\n```"));
    }
    if !stderr.is_empty() {
        let trunc = if output.stderr_truncated {
            "（已截断）"
        } else {
            ""
        };
        sections.push(format!("### stderr{trunc}\n```\n{stderr}\n```"));
    }
    if stdout.is_empty() && stderr.is_empty() {
        sections.push("（无输出）".to_owned());
    }
    Ok(sections.join("\n\n"))
}

async fn execute_db_query(
    service: &Arc<WorkbenchService>,
    registry: &McpTokenRegistry,
    scope: &McpTokenScope,
    args: &Value,
) -> Result<String> {
    let db_id = required_non_empty_str(args, "db_id")?;
    let query = required_non_empty_str(args, "query")?;
    let database_override = match args.get("database") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed.to_owned())
        }
        Some(_) => bail!("参数 database 必须为字符串"),
    };
    let limit = match args.get("limit") {
        None | Some(Value::Null) => DEFAULT_DB_LIMIT,
        Some(v) => v
            .as_u64()
            .context("参数 limit 必须为正整数")?
            .clamp(1, MAX_DB_LIMIT as u64) as usize,
    };

    let db_store = SqlWorkbenchStoreState::load(service.database());
    let kernel = shared_db_kernel();
    let fresh_secrets = DbSecretStore::new(kernel.data_dir());
    let sql_sources = kernel.manager().sources().unwrap_or_default();

    if let Some(source) = sql_sources.into_iter().find(|s| s.id == db_id) {
        let tags = db_store
            .tags_by_source
            .get(&source.id)
            .cloned()
            .unwrap_or_default();
        let is_prod = is_production_label(&source.name, &source.host, &tags);
        ensure_credential_authorized(
            registry,
            scope,
            &AuthorizedCredentialRef::Database(source.id.clone()),
            is_prod,
            &source.name,
        )?;

        let statements = DbKernel::split_statements(query, source.driver);
        ensure!(!statements.is_empty(), "未解析到可执行的 SQL 语句");
        ensure!(
            statements.len() <= MAX_SQL_STATEMENTS,
            "单次调用最多执行 {MAX_SQL_STATEMENTS} 条 SQL 语句（当前 {} 条）",
            statements.len()
        );
        if source.read_only {
            for stmt in &statements {
                let risk = classify_sql_risk(&stmt.text);
                if risk.is_mutating() {
                    bail!(
                        "数据源「{}」已开启只读保护，拒绝执行：{}",
                        source.name,
                        risk.summary_zh()
                    );
                }
            }
        }

        let mut secrets_to_scrub = Vec::new();
        let db_password = fresh_secrets
            .load(&source.id)
            .ok()
            .flatten()
            .map(|z| z.as_str().to_owned())
            .filter(|s| !s.is_empty());
        if let Some(pw) = &db_password {
            secrets_to_scrub.push(pw.clone());
        }
        let linked_ssh_secret = db_store
            .ssh_host_links
            .get(&source.id)
            .and_then(|hid| {
                service
                    .load_hosts()
                    .ok()?
                    .into_iter()
                    .find(|h| h.id == *hid)
            })
            .and_then(|host| aio_platform::ssh::read_secret(&host).ok().flatten())
            .map(|z| z.as_str().to_owned())
            .filter(|s| !s.is_empty());
        if let Some(sec) = &linked_ssh_secret {
            secrets_to_scrub.push(sec.clone());
        }

        if let Some(pw) = db_password {
            let _ = kernel
                .manager()
                .set_password(&source.id, Some(pw), false)
                .await;
        }
        if let Some(sec) = linked_ssh_secret {
            let _ = kernel
                .manager()
                .set_ssh_secret(&source.id, Some(sec), false)
                .await;
        }

        let target_id = DbKernel::target_id(&source.id, database_override.as_deref());
        let mut rendered = Vec::with_capacity(statements.len());
        for (idx, stmt) in statements.iter().enumerate() {
            let cancel = CancellationToken::new();
            let cancel_on_timeout = cancel.clone();
            let exec_res = tokio::time::timeout(
                Duration::from_secs(DEFAULT_EXEC_TIMEOUT_SECS),
                kernel
                    .manager()
                    .execute(&target_id, &stmt.text, limit, &cancel),
            )
            .await;
            let result = match exec_res {
                Ok(Ok(res)) => res,
                Ok(Err(err)) => {
                    let msg = scrub_secrets(&err.message, &secrets_to_scrub);
                    bail!("SQL #{} 执行失败：{msg}", idx + 1);
                }
                Err(_) => {
                    cancel_on_timeout.cancel();
                    bail!("SQL #{} 执行超时（{DEFAULT_EXEC_TIMEOUT_SECS}s）", idx + 1);
                }
            };
            let header = if statements.len() > 1 {
                format!("### 语句 #{}\n", idx + 1)
            } else {
                String::new()
            };
            if result.columns.is_empty() {
                let affected = result
                    .affected
                    .map(|n| format!("影响 {n} 行"))
                    .unwrap_or_else(|| "执行成功".to_owned());
                rendered.push(format!("{header}{affected}（{:.1} ms）", result.elapsed_ms));
            } else {
                let md = aio_db::export::to_markdown(&result);
                let (md_slice, clipped) = truncate_utf8_bytes(&md, MAX_OUTPUT_BYTES);
                let more_note = if result.has_more {
                    format!("（仅展示前 {limit} 行，结果未完）")
                } else {
                    String::new()
                };
                let clip_note = if clipped { "\n\n（输出已按 64 KiB 上限截断）" } else { "" };
                rendered.push(format!(
                    "{header}返回 {} 行{more_note}（{:.1} ms）：\n\n{md_slice}{clip_note}",
                    result.rows.len(),
                    result.elapsed_ms
                ));
            }
        }
        return Ok(scrub_secrets(&rendered.join("\n\n"), &secrets_to_scrub));
    }

    if let Some(redis_src) = db_store.redis_sources.into_iter().find(|r| r.id == db_id) {
        let is_prod = is_production_label(&redis_src.name, &redis_src.host, &redis_src.tags);
        ensure_credential_authorized(
            registry,
            scope,
            &AuthorizedCredentialRef::Database(redis_src.id.clone()),
            is_prod,
            &redis_src.name,
        )?;
        let db_override = match database_override {
            Some(raw) => {
                let parsed = raw
                    .parse::<u8>()
                    .with_context(|| format!("无效的 Redis DB 序号：{raw}（应为 0..=15）"))?;
                ensure!(parsed <= 15, "无效的 Redis DB 序号：{parsed}（应为 0..=15）");
                Some(parsed)
            }
            None => None,
        };
        let password = fresh_secrets
            .load(&redis_src.id)
            .ok()
            .flatten()
            .map(|z| z.as_str().to_owned())
            .filter(|s| !s.is_empty());
        let secrets_to_scrub: Vec<String> = password.iter().cloned().collect();
        let out = tokio::time::timeout(
            Duration::from_secs(30),
            kernel
                .redis()
                .exec_command(&redis_src, password.as_deref(), db_override, query),
        )
        .await
        .context("Redis 命令执行超时（30s）")?
        .map_err(|err| anyhow::anyhow!("{}", scrub_secrets(&format!("{err:#}"), &secrets_to_scrub)))?;
        let (body_slice, clipped) = truncate_utf8_bytes(&out.output, MAX_OUTPUT_BYTES);
        let clip_note = if clipped { "\n（输出已截断）" } else { "" };
        let text = format!(
            "Redis「{}」命令执行完成（{:.1} ms）：\n```\n{body_slice}\n```{clip_note}",
            redis_src.name, out.elapsed_ms
        );
        return Ok(scrub_secrets(&text, &secrets_to_scrub));
    }

    bail!("找不到数据库连接：{db_id}");
}

async fn execute_with_secrets(
    service: &Arc<WorkbenchService>,
    registry: &McpTokenRegistry,
    scope: &McpTokenScope,
    args: &Value,
) -> Result<String> {
    let command = required_non_empty_str(args, "command")?;
    let timeout_secs = parse_timeout_secs(args)?;
    let bindings_obj = args
        .get("env_bindings")
        .and_then(Value::as_object)
        .context("缺少必填参数或类型无效：env_bindings 必须为 JSON 对象")?;
    ensure!(
        !bindings_obj.is_empty(),
        "env_bindings 不能为空（无需凭据的普通命令请直接用常规终端工具执行）"
    );
    ensure!(
        bindings_obj.len() <= MAX_ENV_BINDINGS,
        "env_bindings 数量超出上限（最多 {MAX_ENV_BINDINGS} 项）"
    );

    let mut overlay = EnvOverlay::default();
    let mut secrets_to_scrub = Vec::new();
    for (env_name, val) in bindings_obj {
        validate_env_var_name(env_name)?;
        let cred_ref = val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .with_context(|| format!("env_bindings.{env_name} 的凭据引用必须为非空字符串"))?;
        let secret_value = resolve_credential_binding(service, registry, scope, cred_ref)?;
        secrets_to_scrub.push(secret_value.clone());
        overlay.set.push((env_name.clone(), secret_value));
    }

    let (env, cwd) = resolve_execution_context(service, scope)?;
    let (program, prog_args): (&str, Vec<&str>) = if matches!(env, ExecutionEnv::Local) && cfg!(windows)
    {
        (
            "powershell.exe",
            vec!["-NoProfile", "-NonInteractive", "-Command", command],
        )
    } else {
        ("sh", vec!["-c", command])
    };

    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        env.exec_with_env(program, &prog_args, Some(&cwd), &overlay),
    )
    .await
    .with_context(|| format!("本地命令执行超时（{timeout_secs}s）"))?
    .map_err(|err| anyhow::anyhow!("{}", scrub_secrets(&format!("{err:#}"), &secrets_to_scrub)))?;

    let (raw_stdout, stdout_truncated) = truncate_utf8_bytes(&output.stdout, MAX_LOCAL_STDOUT_BYTES);
    let (raw_stderr, stderr_truncated) = truncate_utf8_bytes(&output.stderr, MAX_LOCAL_STDERR_BYTES);
    let stdout = scrub_secrets(raw_stdout, &secrets_to_scrub);
    let stderr = scrub_secrets(raw_stderr, &secrets_to_scrub);

    let mut sections = vec![format!(
        "本地受控执行完成（{} · {}） | exit_code={}",
        env.label(),
        cwd,
        output
            .status_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_owned())
    )];
    if !stdout.is_empty() {
        let trunc = if stdout_truncated { "（已截断）" } else { "" };
        sections.push(format!("### stdout{trunc}\n```\n{stdout}\n```"));
    }
    if !stderr.is_empty() {
        let trunc = if stderr_truncated { "（已截断）" } else { "" };
        sections.push(format!("### stderr{trunc}\n```\n{stderr}\n```"));
    }
    if stdout.is_empty() && stderr.is_empty() {
        sections.push("（无输出）".to_owned());
    }
    Ok(sections.join("\n\n"))
}

fn resolve_execution_context(
    service: &Arc<WorkbenchService>,
    scope: &McpTokenScope,
) -> Result<(ExecutionEnv, String)> {
    match scope {
        McpTokenScope::SessionTodo {
            session_id,
            project_id,
        } => {
            let proj = service
                .get_project(project_id)
                .with_context(|| format!("找不到所属项目：{project_id}"))?;
            let cwd = service
                .session_record(session_id)
                .map(|r| r.cwd)
                .filter(|c| !c.trim().is_empty())
                .unwrap_or_else(|| proj.root_path.clone());
            Ok((proj.env, cwd))
        }
        McpTokenScope::BotOrchestrator => {
            let dir = service.ensure_bot_workspace()?;
            Ok((ExecutionEnv::Local, dir.to_string_lossy().into_owned()))
        }
    }
}

fn resolve_credential_binding(
    service: &Arc<WorkbenchService>,
    registry: &McpTokenRegistry,
    scope: &McpTokenScope,
    cred_ref: &str,
) -> Result<String> {
    if let Some(raw_uuid) = cred_ref.strip_prefix("host:") {
        let uuid = Uuid::parse_str(raw_uuid.trim())
            .with_context(|| format!("无效的 SSH 主机凭据引用：{cred_ref}"))?;
        let hosts = service.load_hosts()?;
        let host = hosts
            .into_iter()
            .find(|h| h.id == uuid)
            .with_context(|| format!("找不到 SSH 主机：{raw_uuid}"))?;
        let is_prod = is_production_label(&host.name, &host.group, &host.tags)
            || is_production_label(&host.address, "", &[]);
        ensure_credential_authorized(
            registry,
            scope,
            &AuthorizedCredentialRef::Host(host.id),
            is_prod,
            &host.name,
        )?;
        let secret = aio_platform::ssh::read_secret(&host)?
            .map(|z| z.as_str().to_owned())
            .filter(|s| !s.is_empty())
            .with_context(|| format!("SSH 主机「{}」未保存可用密码或私钥口令", host.name))?;
        return Ok(secret);
    }

    if let Some(db_id) = cred_ref.strip_prefix("db:") {
        let db_id = db_id.trim();
        ensure!(!db_id.is_empty(), "无效的数据库凭据引用：{cred_ref}");
        let db_store = SqlWorkbenchStoreState::load(service.database());
        let kernel = shared_db_kernel();
        let fresh_secrets = DbSecretStore::new(kernel.data_dir());
        let sql_sources = kernel.manager().sources().unwrap_or_default();

        let (name, is_prod) = if let Some(src) = sql_sources.iter().find(|s| s.id == db_id) {
            let tags = db_store
                .tags_by_source
                .get(&src.id)
                .cloned()
                .unwrap_or_default();
            (
                src.name.clone(),
                is_production_label(&src.name, &src.host, &tags),
            )
        } else if let Some(r) = db_store.redis_sources.iter().find(|r| r.id == db_id) {
            (
                r.name.clone(),
                is_production_label(&r.name, &r.host, &r.tags),
            )
        } else {
            bail!("找不到数据库连接：{db_id}");
        };

        ensure_credential_authorized(
            registry,
            scope,
            &AuthorizedCredentialRef::Database(db_id.to_owned()),
            is_prod,
            &name,
        )?;
        let secret = fresh_secrets
            .load(db_id)?
            .map(|z| z.as_str().to_owned())
            .filter(|s| !s.is_empty())
            .with_context(|| format!("数据库「{name}」未保存密码"))?;
        return Ok(secret);
    }

    if let Some(rest) = cred_ref.strip_prefix("vault:") {
        let (vault_id, field_label) = match rest.split_once(':') {
            Some((id, field)) => (id.trim(), Some(field.trim())),
            None => (rest.trim(), None),
        };
        ensure!(!vault_id.is_empty(), "无效的密钥库凭据引用：{cred_ref}");
        let entry = service
            .get_vault_entry(vault_id)
            .with_context(|| format!("找不到密钥库条目：{vault_id}"))?;
        ensure!(
            entry.kind == VaultEntryKind::Secret,
            "条目「{}」不是加密凭据类型，无需通过密文注入",
            entry.title
        );
        ensure_credential_authorized(
            registry,
            scope,
            &AuthorizedCredentialRef::Vault(entry.id.clone()),
            is_vault_entry_prod(&entry),
            &entry.title,
        )?;
        let payload = service
            .load_vault_secret(&entry.id)?
            .with_context(|| format!("未在系统密钥库中找到「{}」的密文", entry.title))?;
        if let Some(label) = field_label.filter(|l| !l.is_empty()) {
            let field = payload
                .extras
                .iter()
                .find(|f| f.label.trim() == label)
                .with_context(|| {
                    format!("凭据「{}」中找不到附加字段：{label}", entry.title)
                })?;
            ensure!(
                !field.value.is_empty(),
                "凭据「{}」的附加字段「{label}」为空",
                entry.title
            );
            return Ok(field.value.clone());
        }
        ensure!(
            !payload.primary.is_empty(),
            "凭据「{}」未保存主密码/Token",
            entry.title
        );
        return Ok(payload.primary);
    }

    bail!(
        "不支持的凭据引用格式：{cred_ref}（仅支持 host:<id>、db:<id>、vault:<id> 或 vault:<id>:<字段名>）"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_secrets_redacts_raw_url_encoded_and_base64_variants() {
        let secret = "P@ss/word#2026!".to_owned();
        let url_encoded = utf8_percent_encode(&secret, NON_ALPHANUMERIC).to_string();
        let b64_std = base64::engine::general_purpose::STANDARD.encode(secret.as_bytes());
        let b64_url = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret.as_bytes());

        let raw_output = format!(
            "raw={secret} url={url_encoded} std={b64_std} url64={b64_url} ok=hello"
        );
        let scrubbed = scrub_secrets(&raw_output, std::slice::from_ref(&secret));
        assert!(!scrubbed.contains(&secret));
        assert!(!scrubbed.contains(&url_encoded));
        assert!(!scrubbed.contains(&b64_std));
        assert!(!scrubbed.contains(&b64_url));
        assert_eq!(
            scrubbed,
            "raw=[REDACTED] url=[REDACTED] std=[REDACTED] url64=[REDACTED] ok=hello"
        );
    }

    #[test]
    fn scrub_secrets_ignores_tiny_tokens_to_avoid_corrupting_output() {
        let scrubbed = scrub_secrets("rows=12 status=ok", &["1".to_owned(), "ok".to_owned()]);
        assert_eq!(scrubbed, "rows=12 status=ok");
    }

    #[test]
    fn env_var_validator_allows_normal_names_and_blocks_loader_hijacks() {
        assert!(validate_env_var_name("DB_PASS").is_ok());
        assert!(validate_env_var_name("_API_TOKEN_2").is_ok());

        for bad in [
            "",
            "1BAD",
            "BAD-NAME",
            "BAD NAME",
            "LD_PRELOAD",
            "ld_preload",
            "PATH",
            "DYLD_INSERT_LIBRARIES",
            "NODE_OPTIONS",
            "PYTHONSTARTUP",
            "SSH_ASKPASS",
            "WSLENV",
        ] {
            assert!(
                validate_env_var_name(bad).is_err(),
                "expected env var `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn session_authorization_requires_explicit_mention_while_bot_allows_non_prod() {
        let registry = McpTokenRegistry::new("bot".to_owned());
        let cred = AuthorizedCredentialRef::Vault("v-1".to_owned());
        let sess_scope = McpTokenScope::SessionTodo {
            session_id: "s-1".to_owned(),
            project_id: "p-1".to_owned(),
        };

        // Regular session is denied before explicit authorization, even for non-prod.
        assert!(ensure_credential_authorized(&registry, &sess_scope, &cred, false, "dev-key").is_err());

        // Authorizing another session does not leak to s-1.
        registry.authorize_session_credentials("s-other", std::slice::from_ref(&cred));
        assert!(ensure_credential_authorized(&registry, &sess_scope, &cred, false, "dev-key").is_err());

        // Authorizing s-1 grants access (including prod if explicitly attached by user).
        registry.authorize_session_credentials("s-1", std::slice::from_ref(&cred));
        assert!(ensure_credential_authorized(&registry, &sess_scope, &cred, true, "prod-key").is_ok());

        // Clearing s-1 revokes access immediately.
        registry.clear_session_credentials("s-1");
        assert!(ensure_credential_authorized(&registry, &sess_scope, &cred, false, "dev-key").is_err());

        // Bot allows non-prod implicitly, blocks prod unless explicitly authorized under BOT_PROJECT_ID.
        let bot_scope = McpTokenScope::BotOrchestrator;
        assert!(ensure_credential_authorized(&registry, &bot_scope, &cred, false, "dev-key").is_ok());
        assert!(ensure_credential_authorized(&registry, &bot_scope, &cred, true, "prod-key").is_err());
        registry.authorize_session_credentials(BOT_PROJECT_ID, std::slice::from_ref(&cred));
        assert!(ensure_credential_authorized(&registry, &bot_scope, &cred, true, "prod-key").is_ok());
    }
}
