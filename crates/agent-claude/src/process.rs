//! One `claude -p` child per session speaking bidirectional `stream-json` over stdio.
//!
//! Unlike JSON-RPC adapters there is no request id on user turns: the client sends
//! `{"type":"user",...}` lines and consumes `system` / `stream_event` / `assistant` / `user` /
//! `result` lines. Only `control_request` ↔ `control_response` pairs are correlated by id.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aio_agent::McpServerInjection;
use aio_agent::stdio_rpc::StdioProcess;
use aio_agent::{AgentEvent, Target};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::events::{ControlOutcome, Stream};

type Reply = oneshot::Sender<Result<Value>>;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(45);

pub struct ClaudeProcess {
    process: Arc<StdioProcess>,
    pending: Mutex<HashMap<String, Reply>>,
    pub stream: Mutex<Stream>,
    pub events: mpsc::UnboundedSender<AgentEvent>,
    /// Host-side temp file holding injected MCP servers; removed on shutdown.
    mcp_config: Option<PathBuf>,
}

/// Command-line arguments every session process needs for bidirectional streaming with
/// in-band permission prompts and token-level deltas.
pub fn base_args() -> Vec<String> {
    [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
        // Required so `set_permission_mode bypassPermissions` is accepted later on.
        "--allow-dangerously-skip-permissions",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

impl ClaudeProcess {
    pub async fn spawn(
        target: &Target<'_>,
        resume: Option<&str>,
        awaiting_session_id: bool,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<Arc<Self>> {
        let mut owned_args = base_args();
        let mcp_config = if target.mcp_servers.is_empty() {
            None
        } else {
            let path = write_mcp_config(target.mcp_servers).await?;
            owned_args.push("--mcp-config".into());
            owned_args.push(target.env.to_env_path(&path));
            Some(path)
        };
        if let Some(id) = resume.filter(|id| !id.is_empty()) {
            owned_args.push("--resume".into());
            owned_args.push(id.to_owned());
        }
        let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
        let (process, mut lines) = StdioProcess::spawn_with_overlay(
            target.env,
            target.binary,
            &arg_refs,
            target.cwd,
            &target.env_overlay,
        )?;
        let rpc = Arc::new(Self {
            process,
            pending: Mutex::default(),
            stream: Mutex::new(Stream::new(awaiting_session_id)),
            events,
            mcp_config,
        });
        let weak = Arc::downgrade(&rpc);
        let stderr_process = Arc::clone(&rpc.process);
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let Some(rpc) = weak.upgrade() else {
                    return;
                };
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match message["type"].as_str() {
                    Some("control_response") => rpc.resolve_control(&message["response"]),
                    Some("control_request") => {
                        let request_id = message["request_id"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_default();
                        let outcome = rpc.stream.lock().unwrap().on_control_request(&message);
                        match outcome {
                            ControlOutcome::Events(events) => {
                                for event in events {
                                    let _ = rpc.events.send(event);
                                }
                            }
                            ControlOutcome::Unsupported => {
                                if !request_id.is_empty() {
                                    let _ = rpc.control_error(&request_id, "unsupported control request");
                                }
                            }
                        }
                    }
                    _ => {
                        let events = rpc.stream.lock().unwrap().handle(&message);
                        for event in events {
                            let _ = rpc.events.send(event);
                        }
                    }
                }
            }
            let Some(rpc) = weak.upgrade() else {
                return;
            };
            rpc.pending.lock().unwrap().clear();
            let stderr_tail = stderr_process.stderr_tail().await;
            let unexpected = !stderr_process.was_shutdown_requested();
            let _ = rpc.events.send(AgentEvent::ProcessExited {
                code: None,
                stderr_tail,
                unexpected,
            });
        });
        Ok(rpc)
    }

    pub fn send(&self, message: Value) -> Result<()> {
        self.process
            .send_line(message.to_string())
            .map_err(|_| anyhow!("Claude Code stdin 已关闭"))
    }

    /// Sends a `control_request` and awaits the matching `control_response`.
    pub async fn control(&self, request: Value) -> Result<Value> {
        self.control_with_timeout(request, CONTROL_TIMEOUT).await
    }

    pub async fn control_with_timeout(&self, request: Value, timeout: Duration) -> Result<Value> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let (reply, receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(request_id.clone(), reply);
        let label = request["subtype"].as_str().unwrap_or("control").to_owned();
        if let Err(err) = self.send(json!({
            "type": "control_request",
            "request_id": request_id,
            "request": request,
        })) {
            self.pending.lock().unwrap().remove(&request_id);
            return Err(err);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(response) => response.context("Claude Code 进程已关闭")?,
            Err(_) => {
                self.pending.lock().unwrap().remove(&request_id);
                bail!("Claude Code control_request `{label}` 超时")
            }
        }
    }

    /// Answers a client-bound `control_request` with an error so the agent keeps going.
    pub fn control_error(&self, request_id: &str, message: &str) -> Result<()> {
        self.send(json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": request_id,
                "error": message,
            }
        }))
    }

    fn resolve_control(&self, response: &Value) {
        let Some(request_id) = response["request_id"].as_str() else {
            return;
        };
        let Some(reply) = self.pending.lock().unwrap().remove(request_id) else {
            return;
        };
        let answer = if response["subtype"] == "success" {
            Ok(response["response"].clone())
        } else {
            Err(anyhow!(
                "Claude Code: {}",
                response["error"].as_str().unwrap_or("control_request 失败")
            ))
        };
        let _ = reply.send(answer);
    }

    pub async fn shutdown(&self) {
        self.process.shutdown().await;
        if let Some(path) = &self.mcp_config {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

/// Writes injected HTTP MCP servers to a host temp file for `--mcp-config`. User-configured
/// servers keep loading because `--strict-mcp-config` is deliberately not passed.
async fn write_mcp_config(servers: &[McpServerInjection]) -> Result<PathBuf> {
    let mut mcp_servers = serde_json::Map::new();
    for srv in servers {
        let safe_name: String = srv
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
            .collect();
        mcp_servers.insert(
            safe_name,
            json!({
                "type": "http",
                "url": srv.url,
                "headers": { "Authorization": format!("Bearer {}", srv.bearer_token) },
            }),
        );
    }
    let path = std::env::temp_dir().join(format!("aio-claude-mcp-{}.json", uuid::Uuid::new_v4()));
    let mut root = serde_json::Map::new();
    root.insert("mcpServers".into(), Value::Object(mcp_servers));
    tokio::fs::write(&path, serde_json::to_vec(&Value::Object(root))?)
        .await
        .with_context(|| format!("写入 MCP 临时配置失败: {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::FULL_ACCESS;

    #[test]
    fn base_args_enable_bidirectional_streaming_with_stdio_permission_prompts() {
        let args = base_args();
        for required in [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--allow-dangerously-skip-permissions",
        ] {
            assert!(args.iter().any(|a| a == required), "missing {required}");
        }
        assert!(!args.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(!args.iter().any(|a| a == FULL_ACCESS));
    }
}
