//! Local & WSL workspace directory browser and Add Workspace workflow for `CodeWorkbenchView`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use aio_code::CodeWorkspaceState;
use aio_platform::ExecutionEnv;
use gpui::{Context, Window};

use super::{CodeOverlay, CodeWorkbenchView, detect_env_from_host_path};

impl CodeWorkbenchView {
    pub fn open_add_workspace_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = self
            .active_workspace()
            .and_then(|w| Path::new(&w.root_path).parent().map(Path::to_path_buf))
            .or_else(|| {
                let candidate = dirs::home_dir().map(|h| h.join("project"));
                candidate.filter(|p| p.is_dir())
            })
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        let env = detect_env_from_host_path(&start);
        let display = env.to_env_path(&start);
        let distros = self.wsl_distros.clone();
        self.overlay_error = None;
        self.overlay = Some(CodeOverlay::AddWorkspace);
        self.workspace_browser.update(cx, |b, cx| {
            b.reset(env, display, distros, true, window, cx);
        });
        if self.wsl_distros.is_empty() {
            let runtime = self.runtime.clone();
            cx.spawn(async move |this, cx| {
                let distros = runtime
                    .spawn(async { ExecutionEnv::discover_wsl_distros().await })
                    .await
                    .unwrap_or_default();
                if !distros.is_empty() {
                    let _ = this.update(cx, |view, cx| {
                        view.wsl_distros = distros.clone();
                        view.workspace_browser.update(cx, |b, cx| {
                            b.set_wsl_distros(distros, cx);
                        });
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// Opens an existing directory as a Code workspace tab, or focuses it if already open.
    /// Returns the workspace display name on success.
    pub fn open_or_select_workspace_path(
        &mut self,
        host_path: PathBuf,
        preferred_name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let canonical = match fs::canonicalize(&host_path) {
            Ok(p) if p.is_dir() => p,
            Ok(_) => return Err("该路径不是目录".into()),
            Err(_) => return Err("目录不存在或无访问权限".into()),
        };
        let canonical_str = canonical.to_string_lossy().into_owned();
        if let Some((existing_id, existing_name)) = self
            .store
            .workspaces
            .iter()
            .find(|w| same_workspace_root(&w.root_path, &canonical_str))
            .map(|w| (w.id.clone(), w.name.clone()))
        {
            self.overlay = None;
            self.overlay_error = None;
            self.select_workspace(existing_id, window, cx);
            return Ok(existing_name);
        }

        let mut ws = CodeWorkspaceState::new(&canonical).map_err(|err| err.to_string())?;
        if let Some(name) = preferred_name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
        {
            ws.name = name;
        }
        let id = ws.id.clone();
        let name = ws.name.clone();
        self.persist_state(cx);
        self.store.workspaces.push(ws);
        self.store.active_workspace_id = Some(id.clone());
        self.expanded_dirs.insert(id.clone(), HashSet::new());
        self.overlay = None;
        self.overlay_error = None;
        self.load_workspace_session(&id, window, cx);
        let _ = self.store.save(&self.db);
        cx.notify();
        Ok(name)
    }

    pub fn confirm_add_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (trimmed, expanded_path) = {
            let browser = self.workspace_browser.read(cx);
            (browser.path_value(cx), browser.resolved_host_path(cx))
        };
        if trimmed.is_empty() {
            self.workspace_browser.update(cx, |b, cx| {
                b.set_path_error(Some("请输入工作空间目录路径".into()), cx);
            });
            return;
        }
        match self.open_or_select_workspace_path(expanded_path, None, window, cx) {
            Ok(name) => {
                self.set_transient_notice(format!("已打开工作空间 {name}"), 3, cx);
            }
            Err(err) => {
                self.workspace_browser.update(cx, |b, cx| {
                    b.set_path_error(Some(err), cx);
                });
            }
        }
    }
}

pub(crate) fn same_workspace_root(a: &str, b: &str) -> bool {
    normalize_workspace_root_key(a) == normalize_workspace_root_key(b)
}

fn normalize_workspace_root_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = if let Some(unc) = trimmed
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| trimmed.strip_prefix(r"\\?\unc\"))
    {
        format!(r"\\{unc}")
    } else if let Some(local) = trimmed.strip_prefix(r"\\?\") {
        local.to_owned()
    } else {
        trimmed.to_owned()
    };
    let is_windows_style = stripped.contains('\\')
        || (stripped.len() >= 2 && stripped.as_bytes()[1] == b':');
    let unified = if is_windows_style {
        stripped.replace('/', "\\").to_ascii_lowercase()
    } else {
        stripped
    };
    if unified.len() > 1 {
        unified.trim_end_matches(['/', '\\']).to_owned()
    } else {
        unified
    }
}

#[cfg(test)]
mod tests {
    use super::same_workspace_root;

    #[test]
    fn matches_equivalent_windows_and_wsl_unc_workspace_roots() {
        assert!(same_workspace_root(
            r"\\?\UNC\wsl.localhost\Ubuntu-24.04\home\alice\.aio\worktrees\demo\feat\",
            r"\\wsl.localhost\Ubuntu-24.04\home\alice\.aio\worktrees\demo\feat"
        ));
        assert!(same_workspace_root(
            r"\\?\C:\Users\Dev\Repo\",
            r"c:\users\dev\repo"
        ));
        assert!(same_workspace_root("/home/alice/repo/", "/home/alice/repo"));
        assert!(!same_workspace_root(
            "/home/alice/repo",
            "/home/alice/other"
        ));
    }
}
