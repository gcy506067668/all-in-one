//! One-click installation & post-install readiness helpers for supported AI Agent CLIs
//! (`agy` and `codex`) across Windows Local, Linux/macOS Local, and WSL environments.

use std::time::Duration;

use aio_agent::AgentKind;
use aio_platform::ExecutionEnv;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

use crate::agents::ResolvedAgentProxy;

/// Maximum number of install log lines retained in memory for UI display.
pub const MAX_INSTALL_LOG_LINES: usize = 80;

/// Maximum wall-clock duration for a single CLI installation attempt before aborting.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

/// Describes the official one-click install command and post-install login command for an Agent CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInstallSpec {
    pub kind: AgentKind,
    /// Concise single-line positioning label shown in onboarding / installer rows.
    pub tagline: &'static str,
    /// Human-readable command shown transparently to the user before/during installation.
    pub display_command: String,
    /// Executable invoked inside the target `ExecutionEnv`.
    pub program: String,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Interactive CLI command used to sign in after installation.
    pub login_command: String,
    /// Official docs/product page URL for manual fallback reference.
    pub docs_url: &'static str,
}

/// Streamed progress events emitted by [`run_agent_install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentInstallEvent {
    /// A single ANSI-stripped output line from stdout/stderr.
    Log(String),
    /// Terminal event indicating installation finished (either resolved binary path or error).
    Finished(AgentInstallOutcome),
}

/// Streamed events emitted by [`run_agent_login`] while completing browser OAuth login
/// in the background without exposing an interactive terminal drawer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentLoginEvent {
    /// Optional `https://` sign-in URL printed by the CLI (useful as a browser/copy fallback).
    AuthUrl(String),
    /// Terminal event indicating the login command exited (`Ok(())` on zero exit status).
    Finished(Result<(), String>),
}

/// Result of a one-click Agent installation attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentInstallOutcome {
    Installed {
        binary_path: String,
        version: Option<String>,
    },
    Failed {
        error: String,
    },
}

/// Lightweight readiness summary probed across environments on initial startup or onboarding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentQuickProbe {
    pub kind: AgentKind,
    pub installed: bool,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub error: Option<String>,
}

/// Builds the official one-click install specification for `kind` in `env`.
pub fn install_spec_for(kind: AgentKind, env: &ExecutionEnv) -> AgentInstallSpec {
    let is_windows_local = matches!(env, ExecutionEnv::Local) && cfg!(windows);
    install_spec_for_platform(kind, is_windows_local)
}

/// Platform-explicit helper so unit tests can verify both Windows and POSIX/WSL commands on any host.
pub fn install_spec_for_platform(kind: AgentKind, is_windows_local: bool) -> AgentInstallSpec {
    match (kind, is_windows_local) {
        (AgentKind::Agy, true) => {
            let ps_cmd = "irm https://antigravity.google/cli/install.ps1 | iex";
            AgentInstallSpec {
                kind,
                tagline: "Google Antigravity CLI · Gemini 系列模型",
                display_command: ps_cmd.to_owned(),
                program: "powershell.exe".to_owned(),
                args: vec![
                    "-NoProfile".to_owned(),
                    "-ExecutionPolicy".to_owned(),
                    "Bypass".to_owned(),
                    "-Command".to_owned(),
                    format!("$ErrorActionPreference = 'Stop'; {ps_cmd}"),
                ],
                login_command: "agy login".to_owned(),
                docs_url: "https://antigravity.google/docs/getting-started",
            }
        }
        (AgentKind::Agy, false) => {
            let sh_cmd = "curl -fsSL https://antigravity.google/cli/install.sh | bash";
            AgentInstallSpec {
                kind,
                tagline: "Google Antigravity CLI · Gemini 系列模型",
                display_command: sh_cmd.to_owned(),
                program: "bash".to_owned(),
                // Enable `pipefail` so a failed `curl` (e.g. exit 28 timeout) never gets masked
                // by `bash`/`sh` reading empty stdin and returning exit code 0.
                args: vec!["-lc".to_owned(), format!("set -o pipefail; {sh_cmd}")],
                login_command: "agy login".to_owned(),
                docs_url: "https://antigravity.google/docs/getting-started",
            }
        }
        (AgentKind::Codex, true) => {
            let ps_cmd = "irm https://chatgpt.com/codex/install.ps1 | iex";
            AgentInstallSpec {
                kind,
                tagline: "OpenAI Codex CLI · GPT / o 系列模型",
                display_command: ps_cmd.to_owned(),
                program: "powershell.exe".to_owned(),
                args: vec![
                    "-NoProfile".to_owned(),
                    "-ExecutionPolicy".to_owned(),
                    "Bypass".to_owned(),
                    "-Command".to_owned(),
                    format!("$ErrorActionPreference = 'Stop'; {ps_cmd}"),
                ],
                login_command: "codex login".to_owned(),
                docs_url: "https://chatgpt.com/codex",
            }
        }
        (AgentKind::Codex, false) => {
            let sh_cmd = "curl -fsSL https://chatgpt.com/codex/install.sh | sh";
            AgentInstallSpec {
                kind,
                tagline: "OpenAI Codex CLI · GPT / o 系列模型",
                display_command: sh_cmd.to_owned(),
                program: "bash".to_owned(),
                args: vec!["-lc".to_owned(), format!("set -o pipefail; {sh_cmd}")],
                login_command: "codex login".to_owned(),
                docs_url: "https://chatgpt.com/codex",
            }
        }
    }
}

/// Builds a shell-safe interactive login command for `kind`, preferring the resolved absolute
/// binary path so login works immediately even before a fresh shell reloads `PATH`.
pub fn format_login_command(
    kind: AgentKind,
    resolved_binary: Option<&str>,
    is_windows_local: bool,
) -> String {
    let Some(bin) = resolved_binary.map(str::trim).filter(|s| !s.is_empty()) else {
        return format!("{} login", kind.id());
    };
    if is_windows_local {
        if bin.contains(' ') {
            format!("& '{}' login", bin.replace('\'', "''"))
        } else {
            format!("{bin} login")
        }
    } else if bin.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '~' | '+')
    }) {
        format!("{bin} login")
    } else {
        format!("'{}' login", bin.replace('\'', "'\\''"))
    }
}

/// Decides whether the first-run onboarding screen should automatically appear.
/// Shown exclusively on a user's first visit (`!onboarding_completed && !has_existing_projects`),
/// regardless of whether an Agent CLI is already installed — when installed, onboarding confirms
/// detected Agents before proceeding into the workbench; when missing, it guides installation.
/// Subsequent CLI installation and management happen in Settings.
pub fn should_auto_show_onboarding(
    onboarding_completed: bool,
    has_existing_projects: bool,
) -> bool {
    !onboarding_completed && !has_existing_projects
}

/// Strips ANSI CSI/OSC escape sequences and trailing carriage returns from installer output
/// so streamed progress renders cleanly in the UI log box.
pub fn sanitize_install_log_line(raw: &str) -> String {
    // Handle carriage-return progress updates (e.g. curl progress bar) by keeping the last segment.
    let segment = raw
        .rsplit('\r')
        .find(|s| !s.trim().is_empty())
        .unwrap_or(raw);
    let mut out = String::with_capacity(segment.len());
    let mut chars = segment.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if !ch.is_control() || ch == '\t' {
            out.push(ch);
        }
    }
    out.trim_end().to_owned()
}

/// Appends a sanitized line to a bounded ring-like log buffer, collapsing empty lines.
pub fn push_install_log_line(logs: &mut Vec<String>, raw: &str) {
    let cleaned = sanitize_install_log_line(raw);
    if cleaned.is_empty() {
        return;
    }
    if logs.len() >= MAX_INSTALL_LOG_LINES {
        let excess = logs.len() + 1 - MAX_INSTALL_LOG_LINES;
        logs.drain(0..excess);
    }
    logs.push(cleaned);
}

/// Probes whether `kind` is installed inside `env` without launching long-lived agent protocols.
pub async fn quick_probe_agent(kind: AgentKind, env: &ExecutionEnv) -> AgentQuickProbe {
    let bin_res = tokio::time::timeout(Duration::from_secs(8), env.resolve_binary(kind.id())).await;
    let binary = match bin_res {
        Ok(Ok(path)) => path,
        Ok(Err(err)) => {
            return AgentQuickProbe {
                kind,
                installed: false,
                binary_path: None,
                version: None,
                error: Some(err.to_string()),
            };
        }
        Err(_) => {
            return AgentQuickProbe {
                kind,
                installed: false,
                binary_path: None,
                version: None,
                error: Some("环境探测超时".to_owned()),
            };
        }
    };

    let version = tokio::time::timeout(
        Duration::from_secs(6),
        env.exec(&binary, &["--version"], None),
    )
    .await
    .ok()
    .and_then(|res| res.ok())
    .filter(|out| out.success())
    .and_then(|out| out.stdout.split_whitespace().last().map(str::to_owned));

    AgentQuickProbe {
        kind,
        installed: true,
        binary_path: Some(binary),
        version,
        error: None,
    }
}

/// Builds a Windows PowerShell snippet configuring `.NET WebRequest.DefaultWebProxy` so
/// Windows PowerShell 5.1 (`irm` / `Invoke-WebRequest` inside downloaded `install.ps1`) honors
/// the user's configured HTTP/HTTPS proxy or Direct override.
pub fn powershell_proxy_prelude(proxy: &ResolvedAgentProxy) -> String {
    match proxy {
        ResolvedAgentProxy::System => String::new(),
        ResolvedAgentProxy::Direct => {
            "[System.Net.WebRequest]::DefaultWebProxy = [System.Net.GlobalProxySelection]::GetEmptyWebProxy(); ".to_owned()
        }
        ResolvedAgentProxy::Custom { url, .. } => {
            let lower = url.to_ascii_lowercase();
            // .NET Framework 4.x WebProxy supports http:// and https:// schemes.
            if lower.starts_with("http://") || lower.starts_with("https://") {
                let escaped = url.replace('\'', "''");
                format!(
                    "[System.Net.WebRequest]::DefaultWebProxy = New-Object System.Net.WebProxy('{escaped}'); "
                )
            } else {
                String::new()
            }
        }
    }
}

/// Executes the official installer for `kind` in `env`, streaming stdout/stderr lines over `tx`
/// and verifying the installed binary path upon exit.
pub async fn run_agent_install(
    kind: AgentKind,
    env: ExecutionEnv,
    proxy: ResolvedAgentProxy,
    tx: mpsc::UnboundedSender<AgentInstallEvent>,
) {
    let mut spec = install_spec_for(kind, &env);
    let _ = tx.send(AgentInstallEvent::Log(format!("$ {}", spec.display_command)));
    if spec.program.eq_ignore_ascii_case("powershell.exe") {
        let prelude = powershell_proxy_prelude(&proxy);
        if !prelude.is_empty()
            && let Some(cmd_arg) = spec.args.last_mut()
        {
            *cmd_arg = format!("{prelude}{cmd_arg}");
        }
    }

    let overlay = proxy.to_env_overlay();
    let arg_refs: Vec<&str> = spec.args.iter().map(String::as_str).collect();
    let mut handle = match env.spawn_piped_with_env(&spec.program, &arg_refs, None, &overlay) {
        Ok(h) => h,
        Err(err) => {
            let _ = tx.send(AgentInstallEvent::Finished(AgentInstallOutcome::Failed {
                error: format!("无法启动安装脚本：{err}"),
            }));
            return;
        }
    };

    let stdout_task = handle.child.stdout.take().map(|stdout| {
        let tx_out = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let cleaned = sanitize_install_log_line(&line);
                if !cleaned.is_empty() {
                    let _ = tx_out.send(AgentInstallEvent::Log(cleaned));
                }
            }
        })
    });

    let stderr_task = handle.child.stderr.take().map(|stderr| {
        let tx_err = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let cleaned = sanitize_install_log_line(&line);
                if !cleaned.is_empty() {
                    let _ = tx_err.send(AgentInstallEvent::Log(cleaned));
                }
            }
        })
    });

    let wait_res = tokio::time::timeout(INSTALL_TIMEOUT, handle.child.wait()).await;

    if let Some(t) = stdout_task {
        let _ = t.await;
    }
    if let Some(t) = stderr_task {
        let _ = t.await;
    }

    let status = match wait_res {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => {
            let _ = tx.send(AgentInstallEvent::Finished(AgentInstallOutcome::Failed {
                error: format!("安装进程异常中断：{err}"),
            }));
            return;
        }
        Err(_) => {
            let _ = handle.child.kill().await;
            let _ = handle.child.wait().await;
            let _ = tx.send(AgentInstallEvent::Finished(AgentInstallOutcome::Failed {
                error: "安装超时（超过 5 分钟），请检查网络连接或代理配置后重试".to_owned(),
            }));
            return;
        }
    };

    if !status.success() {
        let code = status
            .code()
            .map(|c| format!("退出码 {c}"))
            .unwrap_or_else(|| "进程被中止".to_owned());
        let _ = tx.send(AgentInstallEvent::Finished(AgentInstallOutcome::Failed {
            error: format!("安装脚本执行失败（{code}），请查看上方日志或检查网络/代理"),
        }));
        return;
    }

    let _ = tx.send(AgentInstallEvent::Log(format!(
        "安装脚本已完成，正在验证 {} 可执行文件…",
        kind.id()
    )));

    let probe = quick_probe_agent(kind, &env).await;
    if probe.installed
        && let Some(binary_path) = probe.binary_path
    {
        let _ = tx.send(AgentInstallEvent::Finished(
            AgentInstallOutcome::Installed {
                binary_path,
                version: probe.version,
            },
        ));
    } else {
        let _ = tx.send(AgentInstallEvent::Finished(AgentInstallOutcome::Failed {
            error: format!(
                "安装脚本已返回成功，但暂未在 {} 中自动定位到 '{}'；可点击「重新检测」或在「设置 → 智能体」中手动选择路径",
                env.label(),
                kind.id()
            ),
        }));
    }
}

/// Extracts the first `https://` URL from a sanitized CLI output line (stripping trailing
/// punctuation or enclosing quotes/brackets).
pub fn extract_first_https_url(raw: &str) -> Option<String> {
    let cleaned = sanitize_install_log_line(raw);
    let start = cleaned.find("https://")?;
    let rest = &cleaned[start..];
    let token = rest.split_whitespace().next()?;
    let trimmed = token.trim_end_matches(|c: char| {
        matches!(c, '.' | ',' | ';' | ')' | ']' | '>' | '"' | '\'' | '`')
    });
    (trimmed.len() > "https://".len()).then(|| trimmed.to_owned())
}

/// Runs `<binary> login` in the background (triggering the CLI's native browser OAuth flow)
/// without opening a visible terminal drawer. Any `https://` auth URL emitted by the CLI is
/// forwarded over `tx` as a fallback link.
pub async fn run_agent_login(
    kind: AgentKind,
    env: ExecutionEnv,
    resolved_binary: Option<String>,
    proxy: ResolvedAgentProxy,
    tx: mpsc::UnboundedSender<AgentLoginEvent>,
) {
    let binary = match resolved_binary.filter(|s| !s.trim().is_empty()) {
        Some(bin) => bin,
        None => match env.resolve_binary(kind.id()).await {
            Ok(bin) => bin,
            Err(err) => {
                let _ = tx.send(AgentLoginEvent::Finished(Err(format!(
                    "未找到 {} 可执行文件：{err}",
                    kind.name()
                ))));
                return;
            }
        },
    };

    let overlay = proxy.to_env_overlay();
    let mut handle = match env.spawn_piped_with_env(&binary, &["login"], None, &overlay) {
        Ok(h) => h,
        Err(err) => {
            let _ = tx.send(AgentLoginEvent::Finished(Err(format!(
                "无法启动 {} 登录进程：{err}",
                kind.name()
            ))));
            return;
        }
    };

    let stdout_task = handle.child.stdout.take().map(|stdout| {
        let tx_out = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(url) = extract_first_https_url(&line) {
                    let _ = tx_out.send(AgentLoginEvent::AuthUrl(url));
                }
            }
        })
    });

    let stderr_task = handle.child.stderr.take().map(|stderr| {
        let tx_err = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(url) = extract_first_https_url(&line) {
                    let _ = tx_err.send(AgentLoginEvent::AuthUrl(url));
                }
            }
        })
    });

    let wait_res = tokio::time::timeout(INSTALL_TIMEOUT, handle.child.wait()).await;

    if let Some(t) = stdout_task {
        let _ = t.await;
    }
    if let Some(t) = stderr_task {
        let _ = t.await;
    }

    match wait_res {
        Ok(Ok(status)) if status.success() => {
            let _ = tx.send(AgentLoginEvent::Finished(Ok(())));
        }
        Ok(Ok(status)) => {
            let code = status
                .code()
                .map(|c| format!("退出码 {c}"))
                .unwrap_or_else(|| "进程已中断".to_owned());
            let _ = tx.send(AgentLoginEvent::Finished(Err(format!(
                "{} 登录未完成（{code}），请重试或检查网络连接",
                kind.name()
            ))));
        }
        Ok(Err(err)) => {
            let _ = tx.send(AgentLoginEvent::Finished(Err(format!(
                "{} 登录进程异常中断：{err}",
                kind.name()
            ))));
        }
        Err(_) => {
            let _ = handle.child.kill().await;
            let _ = handle.child.wait().await;
            let _ = tx.send(AgentLoginEvent::Finished(Err(format!(
                "{} 登录等待超时，请重试",
                kind.name()
            ))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_specs_match_official_commands_per_platform() {
        let agy_win = install_spec_for_platform(AgentKind::Agy, true);
        assert_eq!(agy_win.program, "powershell.exe");
        assert!(agy_win.display_command.contains("antigravity.google/cli/install.ps1"));
        assert!(agy_win.args.iter().any(|a| a.contains("$ErrorActionPreference = 'Stop'")));
        assert_eq!(agy_win.login_command, "agy login");

        let agy_posix = install_spec_for_platform(AgentKind::Agy, false);
        assert_eq!(agy_posix.program, "bash");
        assert!(agy_posix.display_command.contains("antigravity.google/cli/install.sh"));
        assert!(agy_posix.args.iter().any(|a| a.starts_with("set -o pipefail; ")));

        let codex_win = install_spec_for_platform(AgentKind::Codex, true);
        assert_eq!(codex_win.program, "powershell.exe");
        assert!(codex_win.display_command.contains("chatgpt.com/codex/install.ps1"));
        assert!(codex_win.args.iter().any(|a| a.contains("$ErrorActionPreference = 'Stop'")));
        assert_eq!(codex_win.login_command, "codex login");

        let codex_posix = install_spec_for_platform(AgentKind::Codex, false);
        assert_eq!(codex_posix.program, "bash");
        assert!(codex_posix.display_command.contains("chatgpt.com/codex/install.sh"));
        assert!(codex_posix.args.iter().any(|a| a.starts_with("set -o pipefail; ")));
    }

    #[test]
    fn extract_first_https_url_strips_ansi_and_trailing_punctuation() {
        assert_eq!(
            extract_first_https_url(
                "\x1b[36mOpen https://auth.example.com/login?code=123).\x1b[0m"
            )
            .as_deref(),
            Some("https://auth.example.com/login?code=123")
        );
        assert_eq!(extract_first_https_url("Waiting for browser callback..."), None);
    }

    #[test]
    fn sanitize_install_log_strips_ansi_and_progress_overwrites() {
        assert_eq!(
            sanitize_install_log_line("\x1b[32m✓ Installed agy\x1b[0m\n"),
            "✓ Installed agy"
        );
        assert_eq!(
            sanitize_install_log_line("Downloading 10%\rDownloading 100%"),
            "Downloading 100%"
        );
    }

    #[test]
    fn onboarding_trigger_only_fires_on_first_visit() {
        assert!(should_auto_show_onboarding(false, false));
        assert!(!should_auto_show_onboarding(true, false));
        assert!(!should_auto_show_onboarding(false, true));
        assert!(!should_auto_show_onboarding(true, true));
    }

    #[test]
    fn format_login_command_quotes_paths_with_spaces_safely() {
        assert_eq!(
            format_login_command(
                AgentKind::Agy,
                Some(r"C:\Program Files\agy\agy.exe"),
                true
            ),
            r"& 'C:\Program Files\agy\agy.exe' login"
        );
        assert_eq!(
            format_login_command(AgentKind::Codex, Some("/home/u/.local/bin/codex"), false),
            "/home/u/.local/bin/codex login"
        );
        assert_eq!(
            format_login_command(AgentKind::Agy, None, false),
            "agy login"
        );
    }

    #[test]
    fn powershell_proxy_prelude_covers_system_direct_http_and_socks() {
        assert_eq!(powershell_proxy_prelude(&ResolvedAgentProxy::System), "");
        assert!(
            powershell_proxy_prelude(&ResolvedAgentProxy::Direct)
                .contains("GetEmptyWebProxy()")
        );
        assert!(
            powershell_proxy_prelude(&ResolvedAgentProxy::Custom {
                url: "http://127.0.0.1:7897".into(),
                no_proxy: String::new(),
            })
            .contains("New-Object System.Net.WebProxy('http://127.0.0.1:7897')")
        );
        // .NET WebProxy does not support socks5:// directly; curl/env vars handle SOCKS5.
        assert_eq!(
            powershell_proxy_prelude(&ResolvedAgentProxy::Custom {
                url: "socks5://127.0.0.1:7897".into(),
                no_proxy: String::new(),
            }),
            ""
        );
    }
}
