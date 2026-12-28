//! Shared Local/WSL directory & file browser GPUI component reused by both
//! "添加项目" (`AioApp`) and "打开工作区" (`CodeWorkbenchView`).
//!
//! Single Source of Truth for:
//! - Local / WSL execution environment segmented switcher
//! - Path input + inline CRUD (`📁+`, `📄+`) & navigation (`↑`, `🏠`, `👁`) toolbar
//! - `surface_card()` directory/file list with `Git` / `多仓 · N` flush-right badges
//!   cross-fading in-place with hover rename/delete actions and inline confirmation bars.

use std::path::PathBuf;

use aio_platform::ExecutionEnv;
use aio_platform::worktree::RepoKind;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};

use crate::theme::{
    ACCENT_AMBER, ACCENT_AMBER_BG, ACCENT_BLUE, ACCENT_BLUE_BG, ACCENT_RED, ACCENT_RED_BG,
    ACCENT_RED_TEXT, BG_HOVER, BG_INPUT, BG_PANEL, BORDER_SUBTLE, IconName, RADIUS_MD, RADIUS_SM,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, c, compact_button, compact_danger_button,
    compact_primary_button, icon, text_caption, text_micro, tip,
};
use crate::ui::{
    PathPickerHiddenToggle, path_picker_nav_capsule, segmented_item, segmented_track, surface_card,
    toolbar_group, toolbar_group_divider, toolbar_group_item, windows_drive_strip,
};
use crate::views::dir_browser::{
    BrowserEntry, create_entry, delete_entry, initial_env_browse_dir, list_directory_entries,
    rename_entry, resolve_input_host_path,
};
use crate::views::modals::{field_label, form_input};

#[derive(Debug, Clone)]
pub struct DirBrowserConfig {
    pub id_prefix: &'static str,
    pub path_label: &'static str,
    pub path_required: bool,
    pub path_placeholder: &'static str,
    pub list_height: f32,
}

#[derive(Debug, Clone)]
pub enum DirBrowserEvent {
    /// Emitted when the user presses Enter in the path input.
    Submit,
    /// Emitted when the path or environment changes so the host modal can clear stale errors.
    Changed,
    /// Emitted after a successful inline create/rename/delete operation.
    Toast(String),
}

#[derive(Debug, Clone)]
enum DirBrowserFsOp {
    Create {
        is_dir: bool,
    },
    Rename {
        env_path: String,
        old_name: String,
        is_dir: bool,
    },
    ConfirmDelete {
        env_path: String,
        name: String,
        is_dir: bool,
    },
}

pub struct DirBrowserView {
    config: DirBrowserConfig,
    runtime: tokio::runtime::Handle,
    env: ExecutionEnv,
    wsl_distros: Vec<String>,
    local_drives: Vec<String>,
    entries: Vec<BrowserEntry>,
    loading: bool,
    show_hidden: bool,
    seq: u64,
    fs_op: Option<DirBrowserFsOp>,
    path_input: Entity<InputState>,
    fs_input: Entity<InputState>,
    path_error: Option<String>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<DirBrowserEvent> for DirBrowserView {}

impl DirBrowserView {
    pub fn new(
        config: DirBrowserConfig,
        runtime: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = config.path_placeholder;
        let path_input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let fs_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入目录或文件名称…"));

        let sub_path = cx.subscribe_in(
            &path_input,
            window,
            |this, _state, ev: &InputEvent, _window, cx| match ev {
                InputEvent::Change => {
                    this.path_error = None;
                    this.refresh_entries(cx);
                    cx.emit(DirBrowserEvent::Changed);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    cx.emit(DirBrowserEvent::Submit);
                }
                _ => {}
            },
        );
        let sub_fs = cx.subscribe_in(
            &fs_input,
            window,
            |this, _state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if this.path_error.is_some() {
                        this.path_error = None;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.confirm_fs_op(window, cx);
                }
                _ => {}
            },
        );

        Self {
            config,
            runtime,
            env: ExecutionEnv::Local,
            wsl_distros: Vec::new(),
            local_drives: Vec::new(),
            entries: Vec::new(),
            loading: false,
            show_hidden: false,
            seq: 0,
            fs_op: None,
            path_input,
            fs_input,
            path_error: None,
            _subs: vec![sub_path, sub_fs],
        }
    }

    /// Initializes the browser for a fresh modal session.
    pub fn reset(
        &mut self,
        env: ExecutionEnv,
        start_dir: String,
        wsl_distros: Vec<String>,
        focus_path: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.env = env;
        self.wsl_distros = wsl_distros;
        self.fs_op = None;
        self.path_error = None;
        self.path_input.update(cx, |st, cx| {
            st.set_value(start_dir, window, cx);
            if focus_path {
                st.focus(window, cx);
            }
        });
        if !self.env.is_wsl() {
            self.refresh_local_drives(cx);
        }
        self.refresh_entries(cx);
        cx.notify();
    }

    fn refresh_local_drives(&mut self, cx: &mut Context<Self>) {
        if !cfg!(windows) {
            return;
        }
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let drives = runtime
                .spawn_blocking(aio_platform::env::list_windows_drives)
                .await
                .unwrap_or_default();
            let _ = this.update(cx, |view, cx| {
                if view.local_drives != drives {
                    view.local_drives = drives;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn set_wsl_distros(&mut self, distros: Vec<String>, cx: &mut Context<Self>) {
        if self.wsl_distros != distros {
            self.wsl_distros = distros;
            cx.notify();
        }
    }

    pub fn env(&self) -> &ExecutionEnv {
        &self.env
    }

    pub fn path_value(&self, cx: &App) -> String {
        self.path_input.read(cx).value().trim().to_owned()
    }

    pub fn resolved_host_path(&self, cx: &App) -> PathBuf {
        let raw = self.path_value(cx);
        resolve_input_host_path(&self.env, &raw)
    }

    pub fn set_path_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.path_error = error;
        cx.notify();
    }

    /// Cancels an active inline create/rename/delete bar if present. Returns `true` when consumed.
    pub fn handle_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.fs_op.take().is_some() {
            self.path_error = None;
            cx.notify();
            true
        } else {
            false
        }
    }

    fn select_env(&mut self, env: ExecutionEnv, window: &mut Window, cx: &mut Context<Self>) {
        if self.env == env {
            return;
        }
        self.env = env.clone();
        self.path_error = None;
        let fallback = initial_env_browse_dir(&env);
        self.set_dir(fallback, window, cx);
        if env.is_wsl() {
            self.browse_home(window, cx);
        } else {
            self.refresh_local_drives(cx);
        }
        cx.emit(DirBrowserEvent::Changed);
    }

    fn set_dir(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.path_error = None;
        self.fs_op = None;
        self.path_input.update(cx, |st, cx| {
            st.set_value(path, window, cx);
        });
        self.refresh_entries(cx);
        cx.emit(DirBrowserEvent::Changed);
        cx.notify();
    }

    fn browse_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let env = self.env.clone();
        if !env.is_wsl() {
            let home = initial_env_browse_dir(&ExecutionEnv::Local);
            self.set_dir(home, window, cx);
            return;
        }
        let runtime = self.runtime.clone();
        let target_env = env.clone();
        cx.spawn_in(window, async move |this, cx| {
            let home = runtime
                .spawn(async move { target_env.home_directory().await })
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_else(|| "/home".to_string());
            let _ = this.update_in(cx, |view, window, cx| {
                if view.env == env {
                    view.set_dir(home, window, cx);
                }
            });
        })
        .detach();
    }

    fn browse_parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cur = self.path_input.read(cx).value().to_string();
        let fallback = if self.env.is_wsl() {
            "/".to_string()
        } else {
            cur.trim().to_string()
        };
        let parent = self
            .env
            .parent_directory(cur.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback);
        self.set_dir(parent, window, cx);
    }

    fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        self.refresh_entries(cx);
        cx.notify();
    }

    fn refresh_entries(&mut self, cx: &mut Context<Self>) {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let env = self.env.clone();
        let dir = self.path_input.read(cx).value().to_string();
        let include_hidden = self.show_hidden;
        self.loading = true;
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let entries = runtime
                .spawn_blocking(move || list_directory_entries(&env, &dir, include_hidden))
                .await
                .unwrap_or_default();
            let _ = this.update(cx, |view, cx| {
                if view.seq == seq {
                    view.entries = entries;
                    view.loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_create(&mut self, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.path_error = None;
        self.fs_op = Some(DirBrowserFsOp::Create { is_dir });
        self.fs_input.update(cx, |st, cx| {
            st.set_value("", window, cx);
            st.focus(window, cx);
        });
        cx.notify();
    }

    fn start_rename(
        &mut self,
        env_path: String,
        old_name: String,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_error = None;
        let prefill = old_name.clone();
        self.fs_op = Some(DirBrowserFsOp::Rename {
            env_path,
            old_name,
            is_dir,
        });
        self.fs_input.update(cx, |st, cx| {
            st.set_value(prefill, window, cx);
            st.focus(window, cx);
        });
        cx.notify();
    }

    fn start_delete(
        &mut self,
        env_path: String,
        name: String,
        is_dir: bool,
        cx: &mut Context<Self>,
    ) {
        self.path_error = None;
        self.fs_op = Some(DirBrowserFsOp::ConfirmDelete {
            env_path,
            name,
            is_dir,
        });
        cx.notify();
    }

    fn cancel_fs_op(&mut self, cx: &mut Context<Self>) {
        let _ = self.handle_escape(cx);
    }

    fn confirm_fs_op(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(op) = self.fs_op.clone() else {
            return;
        };
        let env = self.env.clone();
        let parent_dir = self.path_input.read(cx).value().to_string();
        let input_name = self.fs_input.read(cx).value().to_string();
        let runtime = self.runtime.clone();

        cx.spawn(async move |this, cx| {
            let res: anyhow::Result<String> = runtime
                .spawn_blocking(move || match op {
                    DirBrowserFsOp::Create { is_dir } => {
                        create_entry(&env, &parent_dir, &input_name, is_dir)?;
                        Ok(if is_dir {
                            format!("已创建文件夹「{}」", input_name.trim())
                        } else {
                            format!("已创建文件「{}」", input_name.trim())
                        })
                    }
                    DirBrowserFsOp::Rename {
                        env_path,
                        old_name,
                        ..
                    } => {
                        rename_entry(&env, &env_path, &input_name)?;
                        Ok(format!("已将「{old_name}」重命名为「{}」", input_name.trim()))
                    }
                    DirBrowserFsOp::ConfirmDelete {
                        env_path,
                        name,
                        is_dir,
                    } => {
                        delete_entry(&env, &env_path)?;
                        Ok(if is_dir {
                            format!("已删除文件夹「{name}」")
                        } else {
                            format!("已删除文件「{name}」")
                        })
                    }
                })
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("文件操作任务异常：{e}")));

            let _ = this.update(cx, |view, cx| match res {
                Ok(msg) => {
                    view.fs_op = None;
                    view.path_error = None;
                    view.refresh_entries(cx);
                    cx.emit(DirBrowserEvent::Toast(msg));
                }
                Err(err) => {
                    view.path_error = Some(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_env_pill(
        &self,
        env: ExecutionEnv,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = self.env == env;
        let id = SharedString::from(format!("{}-env-{}", self.config.id_prefix, env.label()));
        segmented_item(id, active)
            .h(px(26.0))
            .px_3()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_env(env.clone(), window, cx);
            }))
            .child(label.to_string())
    }
}

impl Render for DirBrowserView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prefix = self.config.id_prefix;
        let entries = self.entries.clone();
        let path_err = self.path_error.clone();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .when(!self.wsl_distros.is_empty(), |d| {
                let local_label = ExecutionEnv::current_local_label();
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(field_label("执行环境", None, false))
                        .child(
                            div().flex().child(
                                segmented_track()
                                    .child(self.render_env_pill(
                                        ExecutionEnv::Local,
                                        &local_label,
                                        cx,
                                    ))
                                    .children(self.wsl_distros.iter().cloned().map(|distro| {
                                        let label = format!("WSL: {distro}");
                                        self.render_env_pill(
                                            ExecutionEnv::Wsl { distro },
                                            &label,
                                            cx,
                                        )
                                    })),
                            ),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(field_label(
                                        self.config.path_label,
                                        None,
                                        self.config.path_required,
                                    ))
                                    .when_some(path_err.clone(), |d, err| {
                                        d.child(
                                            div()
                                                .text_size(text_caption())
                                                .text_color(c(ACCENT_RED))
                                                .child(err),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child({
                                        let creating_dir = matches!(
                                            self.fs_op,
                                            Some(DirBrowserFsOp::Create { is_dir: true })
                                        );
                                        let creating_file = matches!(
                                            self.fs_op,
                                            Some(DirBrowserFsOp::Create { is_dir: false })
                                        );
                                        toolbar_group()
                                            .h(px(26.0))
                                            .child(
                                                toolbar_group_item(
                                                    SharedString::from(format!(
                                                        "{prefix}-new-dir"
                                                    )),
                                                    creating_dir,
                                                )
                                                .w(px(24.0))
                                                .h(px(20.0))
                                                .tooltip(tip("在当前目录新建文件夹"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.start_create(true, window, cx);
                                                }))
                                                .child(icon(IconName::FolderPlus, 13.0)),
                                            )
                                            .child(toolbar_group_divider())
                                            .child(
                                                toolbar_group_item(
                                                    SharedString::from(format!(
                                                        "{prefix}-new-file"
                                                    )),
                                                    creating_file,
                                                )
                                                .w(px(24.0))
                                                .h(px(20.0))
                                                .tooltip(tip("在当前目录新建文件"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.start_create(false, window, cx);
                                                }))
                                                .child(icon(IconName::FilePlus, 13.0)),
                                            )
                                    })
                                    .child(path_picker_nav_capsule(
                                        prefix,
                                        cx.listener(|this, _, window, cx| {
                                            this.browse_parent(window, cx);
                                        }),
                                        cx.listener(|this, _, window, cx| {
                                            this.browse_home(window, cx);
                                        }),
                                        Some(PathPickerHiddenToggle {
                                            show_hidden: self.show_hidden,
                                            hide_tip: "隐藏 . 开头条目",
                                            show_tip: "显示隐藏条目",
                                            on_toggle: Box::new(cx.listener(|this, _, _, cx| {
                                                this.toggle_hidden(cx);
                                            })),
                                        }),
                                    )),
                            ),
                    )
                    .child(form_input(&self.path_input, path_err.is_some()))
                    .when(!self.env.is_wsl(), |col| {
                        let current_path = self.path_input.read(cx).value().to_string();
                        let weak_self = cx.entity().downgrade();
                        col.when_some(
                            windows_drive_strip(
                                prefix,
                                &self.local_drives,
                                &current_path,
                                move |drive, window, cx| {
                                    if let Some(view) = weak_self.upgrade() {
                                        view.update(cx, |this, cx| {
                                            this.set_dir(drive, window, cx);
                                        });
                                    }
                                },
                            ),
                            |c_inner, strip| c_inner.child(strip),
                        )
                    }),
            )
            .child(
                surface_card()
                    .h(px(self.config.list_height))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .when_some(self.fs_op.clone(), |card, op| {
                        card.child(match op {
                            DirBrowserFsOp::Create { is_dir }
                            | DirBrowserFsOp::Rename { is_dir, .. } => {
                                let is_create =
                                    matches!(self.fs_op, Some(DirBrowserFsOp::Create { .. }));
                                let label = if is_create {
                                    if is_dir { "新建文件夹" } else { "新建文件" }
                                } else {
                                    "重命名"
                                };
                                let op_icon = if is_create {
                                    if is_dir {
                                        IconName::FolderPlus
                                    } else {
                                        IconName::FilePlus
                                    }
                                } else {
                                    IconName::Pencil
                                };
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .bg(c(BG_PANEL))
                                    .border_b_1()
                                    .border_color(c(BORDER_SUBTLE))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        icon(op_icon, 13.5)
                                            .flex_shrink_0()
                                            .text_color(c(ACCENT_BLUE)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .h(px(26.0))
                                            .px_2()
                                            .rounded(px(RADIUS_SM))
                                            .bg(c(BG_INPUT))
                                            .border_1()
                                            .border_color(c(ACCENT_BLUE))
                                            .flex()
                                            .items_center()
                                            .child(
                                                Input::new(&self.fs_input)
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .h(px(24.0))
                                                    .px_0()
                                                    .text_size(text_caption()),
                                            ),
                                    )
                                    .child(
                                        compact_primary_button(SharedString::from(format!(
                                            "{prefix}-fs-confirm"
                                        )))
                                        .h(px(26.0))
                                        .px_2p5()
                                        .label(label)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_fs_op(window, cx);
                                        })),
                                    )
                                    .child(
                                        compact_button(SharedString::from(format!(
                                            "{prefix}-fs-cancel"
                                        )))
                                        .h(px(26.0))
                                        .px_2()
                                        .label("取消")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_fs_op(cx);
                                        })),
                                    )
                            }
                            DirBrowserFsOp::ConfirmDelete { name, is_dir, .. } => {
                                let kind_zh = if is_dir { "文件夹" } else { "文件" };
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .bg(c(ACCENT_RED_BG))
                                    .border_b_1()
                                    .border_color(c(ACCENT_RED))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(text_caption())
                                            .text_color(c(ACCENT_RED_TEXT))
                                            .child(format!("确认永久删除{kind_zh}「{name}」？")),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                compact_button(SharedString::from(format!(
                                                    "{prefix}-del-cancel"
                                                )))
                                                .h(px(26.0))
                                                .px_2()
                                                .label("取消")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cancel_fs_op(cx);
                                                })),
                                            )
                                            .child(
                                                compact_danger_button(SharedString::from(format!(
                                                    "{prefix}-del-confirm"
                                                )))
                                                .h(px(26.0))
                                                .px_2p5()
                                                .label("确认删除")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.confirm_fs_op(window, cx);
                                                })),
                                            ),
                                    )
                            }
                        })
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("{prefix}-scroll")))
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p_1p5()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(entries.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .h(px((self.config.list_height - 56.0).max(160.0)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(text_caption())
                                        .text_color(c(TEXT_MUTED))
                                        .child(if self.loading {
                                            "正在读取目录…"
                                        } else {
                                            "当前目录为空，可点击右上角新建文件夹或文件"
                                        }),
                                )
                            })
                            .children(entries.into_iter().enumerate().map(|(i, entry)| {
                                let is_dir = entry.is_dir;
                                let is_single =
                                    is_dir && matches!(entry.repo_kind, RepoKind::SingleGit);
                                let multi_count = if is_dir {
                                    match &entry.repo_kind {
                                        RepoKind::MultiRepo(list) => Some(list.len()),
                                        _ => None,
                                    }
                                } else {
                                    None
                                };
                                let is_git_like = is_single || multi_count.is_some();
                                let icon_col = if is_single {
                                    ACCENT_BLUE
                                } else if multi_count.is_some() {
                                    ACCENT_AMBER
                                } else {
                                    TEXT_MUTED
                                };
                                let row_group = SharedString::from(format!("{prefix}-row-{i}"));
                                let nav_path = entry.env_path.clone();
                                let ren_path = entry.env_path.clone();
                                let ren_name = entry.name.clone();
                                let del_path = entry.env_path.clone();
                                let del_name = entry.name.clone();

                                div()
                                    .id(SharedString::from(format!("{prefix}-entry-{i}")))
                                    .group(row_group.clone())
                                    .h(px(30.0))
                                    .px_2p5()
                                    .rounded(px(RADIUS_MD))
                                    .when(is_dir, |r| r.cursor_pointer())
                                    .hover(|s| s.bg(c(BG_HOVER)))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .when(is_dir, |r| {
                                        r.on_click(cx.listener(move |this, _, window, cx| {
                                            this.set_dir(nav_path.clone(), window, cx);
                                        }))
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                icon(
                                                    if !is_dir {
                                                        IconName::File
                                                    } else if is_git_like {
                                                        IconName::FolderGit2
                                                    } else {
                                                        IconName::Folder
                                                    },
                                                    13.5,
                                                )
                                                .flex_shrink_0()
                                                .text_color(c(icon_col)),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(text_caption())
                                                    .text_color(c(if is_dir {
                                                        TEXT_PRIMARY
                                                    } else {
                                                        TEXT_SECONDARY
                                                    }))
                                                    .child(entry.name),
                                            ),
                                    )
                                    .child(
                                        // Right-aligned slot: repo badge stays flush-right on idle
                                        // rows and cross-fades in-place with rename/delete actions
                                        // on hover.
                                        div()
                                            .relative()
                                            .flex_shrink_0()
                                            .h(px(22.0))
                                            .min_w(px(46.0))
                                            .flex()
                                            .items_center()
                                            .justify_end()
                                            .when(is_single || multi_count.is_some(), |slot| {
                                                slot.child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .group_hover(row_group.clone(), |s| {
                                                            s.opacity(0.0)
                                                        })
                                                        .when(is_single, |d| {
                                                            d.child(
                                                                div()
                                                                    .h(px(18.0))
                                                                    .px_1p5()
                                                                    .rounded(px(RADIUS_SM))
                                                                    .bg(c(ACCENT_BLUE_BG))
                                                                    .flex()
                                                                    .items_center()
                                                                    .text_size(text_micro())
                                                                    .font_weight(
                                                                        gpui::FontWeight::MEDIUM,
                                                                    )
                                                                    .text_color(c(ACCENT_BLUE))
                                                                    .child("Git"),
                                                            )
                                                        })
                                                        .when_some(multi_count, |d, count| {
                                                            d.child(
                                                                div()
                                                                    .h(px(18.0))
                                                                    .px_1p5()
                                                                    .rounded(px(RADIUS_SM))
                                                                    .bg(c(ACCENT_AMBER_BG))
                                                                    .flex()
                                                                    .items_center()
                                                                    .text_size(text_micro())
                                                                    .font_weight(
                                                                        gpui::FontWeight::MEDIUM,
                                                                    )
                                                                    .text_color(c(ACCENT_AMBER))
                                                                    .child(format!(
                                                                        "多仓 · {count}"
                                                                    )),
                                                            )
                                                        }),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .absolute()
                                                    .right_0()
                                                    .top_0()
                                                    .bottom_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap_0p5()
                                                    .opacity(0.0)
                                                    .group_hover(row_group, |s| s.opacity(1.0))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        |_, _, cx| {
                                                            cx.stop_propagation();
                                                        },
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "{prefix}-ren-{i}"
                                                            )))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(RADIUS_SM))
                                                            .cursor_pointer()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .text_color(c(TEXT_MUTED))
                                                            .hover(|s| {
                                                                s.bg(c(BG_PANEL))
                                                                    .text_color(c(TEXT_PRIMARY))
                                                            })
                                                            .tooltip(tip("重命名"))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    cx.stop_propagation();
                                                                    this.start_rename(
                                                                        ren_path.clone(),
                                                                        ren_name.clone(),
                                                                        is_dir,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(icon(IconName::Pencil, 12.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "{prefix}-del-{i}"
                                                            )))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(RADIUS_SM))
                                                            .cursor_pointer()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .text_color(c(TEXT_MUTED))
                                                            .hover(|s| {
                                                                s.bg(c(ACCENT_RED_BG))
                                                                    .text_color(c(ACCENT_RED))
                                                            })
                                                            .tooltip(tip("删除"))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.start_delete(
                                                                        del_path.clone(),
                                                                        del_name.clone(),
                                                                        is_dir,
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(icon(IconName::Trash, 12.0)),
                                                    ),
                                            ),
                                    )
                            })),
                    ),
            )
    }
}
