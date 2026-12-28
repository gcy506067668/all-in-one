//! Non-interactive remote command execution over SSH reusing AIO's host profiles and
//! OS-keyring-backed `SSH_ASKPASS` boundary (passwords never appear in argv or prompts).

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::time::timeout;

use super::{ASKPASS_ID, Host};
use crate::ExecutionEnv;

const MAX_REMOTE_STDOUT_BYTES: u64 = 256 * 1024;
const MAX_REMOTE_STDERR_BYTES: u64 = 64 * 1024;

/// Bounded output returned by [`Host::exec_remote`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteExecOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl RemoteExecOutput {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

impl Host {
    /// Executes a shell command or multi-line script on this SSH host via `sh -s` over stdin.
    ///
    /// Authentication reuses the host's saved OS keyring credential via `SSH_ASKPASS` (or
    /// passwordless key / SSH Agent in `BatchMode=yes`). Output streams are strictly bounded
    /// and the child process is terminated on drop/timeout.
    pub async fn exec_remote(
        &self,
        command: &str,
        exec_timeout: Duration,
    ) -> Result<RemoteExecOutput> {
        self.validate()?;
        ensure!(!command.trim().is_empty(), "远程执行命令不能为空");
        if !self.can_collect_metrics_silently() {
            bail!("未保存 SSH 登录密码，请先在主机配置中保存密码或改用私钥/SSH Agent");
        }

        let invocation = self.connection_options(None)?;
        let mut cmd = match &self.env {
            ExecutionEnv::Local => Command::new("ssh"),
            ExecutionEnv::Wsl { distro } => {
                let mut cmd = Command::new("wsl.exe");
                cmd.args(["-d", distro, "--exec", "ssh"]);
                cmd
            }
        };
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        cmd.env_remove(ASKPASS_ID)
            .env_remove("SSH_ASKPASS")
            .env("SSH_ASKPASS_REQUIRE", "never");
        cmd.args(invocation.args);
        if let Some(reference) = invocation.askpass_id {
            let exe = std::env::current_exe().context("无法获取当前程序路径")?;
            cmd.env(ASKPASS_ID, reference)
                .env("SSH_ASKPASS", exe)
                .env("SSH_ASKPASS_REQUIRE", "force");
        } else {
            cmd.arg("-oBatchMode=yes");
        }
        cmd.args([
            "-oConnectTimeout=10",
            "-oStrictHostKeyChecking=yes",
            "-T",
            "--",
            &self.address,
            "sh -s",
        ]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().context("无法启动 SSH 远程执行进程")?;
        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take().context("缺少 SSH 标准输出通道")?;
        let stderr_pipe = child.stderr.take().context("缺少 SSH 错误输出通道")?;

        let mut script = command.to_owned();
        if !script.ends_with('\n') {
            script.push('\n');
        }

        // Drive stdin write + bounded stdout/stderr drain + child wait together inside `timeout`
        // so cancellation drops all four futures and kills the child cleanly via `kill_on_drop`.
        let run = async move {
            let write_stdin = async move {
                if let Some(mut stdin) = stdin_pipe {
                    let _ = stdin.write_all(script.as_bytes()).await;
                    let _ = stdin.shutdown().await;
                    drop(stdin);
                }
            };
            let read_stdout = async move {
                let mut buf = Vec::new();
                let _ = stdout_pipe
                    .take(MAX_REMOTE_STDOUT_BYTES + 1)
                    .read_to_end(&mut buf)
                    .await;
                let truncated = (buf.len() as u64) > MAX_REMOTE_STDOUT_BYTES;
                if truncated {
                    buf.truncate(MAX_REMOTE_STDOUT_BYTES as usize);
                }
                (String::from_utf8_lossy(&buf).into_owned(), truncated)
            };
            let read_stderr = async move {
                let mut buf = Vec::new();
                let _ = stderr_pipe
                    .take(MAX_REMOTE_STDERR_BYTES + 1)
                    .read_to_end(&mut buf)
                    .await;
                let truncated = (buf.len() as u64) > MAX_REMOTE_STDERR_BYTES;
                if truncated {
                    buf.truncate(MAX_REMOTE_STDERR_BYTES as usize);
                }
                (String::from_utf8_lossy(&buf).into_owned(), truncated)
            };
            let wait_child = async move { child.wait().await.context("等待 SSH 远程执行进程失败") };
            let ((), (stdout, stdout_truncated), (stderr, stderr_truncated), status_res) =
                tokio::join!(write_stdin, read_stdout, read_stderr, wait_child);
            let status = status_res?;
            Ok::<_, anyhow::Error>(RemoteExecOutput {
                exit_code: status.code(),
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
            })
        };

        timeout(exec_timeout, run)
            .await
            .with_context(|| format!("SSH 远程命令执行超时（{}s）", exec_timeout.as_secs()))?
    }
}
