use aio_workbench::{TimelineItem, VaultEntryKind};
use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder as _, px,
};
use super::{modal_footer, modal_shell};
use crate::app_view::{ActiveModal, AioApp, ContextRefPreviewKind};
use crate::theme::{
    ACCENT_AMBER, ACCENT_AMBER_BG, ACCENT_AMBER_BORDER, ACCENT_BLUE, ACCENT_GREEN, ACCENT_PURPLE,
    BG_CARD, BG_INPUT, BG_PANEL, BORDER_SUBTLE, IconName, ModalSize, RADIUS_LG, RADIUS_MD,
    RADIUS_SM, TEXT_MUTED, TEXT_PRIMARY, c, compact_button, icon, primary_button, text_caption,
    text_micro, text_ui, tip,
};
use crate::ui::{control_inset_shadow, icon_action_trigger, icon_badge_box};

fn kv_row(label: &'static str, value: impl Into<SharedString>, mono: bool) -> AnyElement {
    let val: SharedString = value.into();
    div()
        .w_full()
        .flex_shrink_0()
        .py_1p5()
        .border_b_1()
        .border_color(c(BORDER_SUBTLE))
        .flex()
        .items_start()
        .gap_3()
        .child(
            div()
                .w(px(88.0))
                .flex_shrink_0()
                .text_size(text_caption())
                .text_color(c(TEXT_MUTED))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(mono, |d| d.font_family("JetBrains Mono"))
                .text_size(text_caption())
                .text_color(c(TEXT_PRIMARY))
                .child(val),
        )
        .into_any_element()
}

fn secret_mask_notice(message: &'static str) -> AnyElement {
    div()
        .w_full()
        .flex_shrink_0()
        .px_3p5()
        .py_2p5()
        .rounded(px(RADIUS_MD))
        .bg(c(ACCENT_AMBER_BG))
        .border_1()
        .border_color(c(ACCENT_AMBER_BORDER))
        .flex()
        .items_center()
        .gap_2()
        .child(icon(IconName::Lock, 13.0).flex_shrink_0().text_color(c(ACCENT_AMBER)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(text_caption())
                .text_color(c(ACCENT_AMBER))
                .child(message),
        )
        .into_any_element()
}

fn render_code_preview_box(content: &str, start_line: Option<u32>) -> AnyElement {
    let lines: Vec<&str> = content.lines().collect();
    div()
        .w_full()
        .flex_shrink_0()
        .rounded(px(RADIUS_MD))
        .bg(c(BG_CARD))
        .border_1()
        .border_color(c(BORDER_SUBTLE))
        .p_3()
        .flex()
        .flex_col()
        .gap_0p5()
        .children(lines.into_iter().enumerate().map(|(i, line)| {
            let line_text = if line.is_empty() {
                " ".to_owned()
            } else {
                line.to_owned()
            };
            div()
                .w_full()
                .flex()
                .items_start()
                .gap_3()
                .when_some(start_line, |row, base| {
                    row.child(
                        div()
                            .w(px(36.0))
                            .flex_shrink_0()
                            .text_right()
                            .font_family("JetBrains Mono")
                            .text_size(text_micro())
                            .line_height(px(18.0))
                            .text_color(c(TEXT_MUTED))
                            .child((base + i as u32).to_string()),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family("JetBrains Mono")
                        .text_size(text_micro())
                        .line_height(px(18.0))
                        .text_color(c(TEXT_PRIMARY))
                        .child(line_text),
                )
        }))
        .into_any_element()
}

fn truncate_turn_preview(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

impl AioApp {
    pub fn open_context_ref_preview_modal(
        &mut self,
        kind: ContextRefPreviewKind,
        cx: &mut Context<Self>,
    ) {
        self.modal_error = None;
        self.active_modal = Some(ActiveModal::ContextRefPreview(Box::new(kind)));
        cx.notify();
    }

    /// Resolves a sent timeline context badge (`需求: ...`, `会话: ...`, `主机: ...`,
    /// `数据库: ...`, or Vault secret/snippet badge) back to its live item and opens
    /// the corresponding preview modal.
    pub(crate) fn preview_sent_context_badge(&mut self, badge: &str, cx: &mut Context<Self>) {
        use crate::views::agent_stage::{ContextBadgeKind, parse_context_badge};

        let (kind, needle) = parse_context_badge(badge);
        match kind {
            ContextBadgeKind::Todo => {
                let stripped_title = needle.split_once("] ").map(|(_, t)| t).unwrap_or(needle);
                let matched = self.service.list_todos(None).into_iter().find(|t| {
                    format!("[{}] {}", t.priority.label(), t.title) == needle
                        || t.title == stripped_title
                });
                if let Some(todo) = matched {
                    self.open_todo_detail_modal(todo.id, cx);
                } else {
                    self.show_toast("该需求已不存在于需求池", cx);
                }
            }
            ContextBadgeKind::Session => {
                let matched = self
                    .service
                    .list_mentionable_sessions(None)
                    .into_iter()
                    .find(|s| {
                        let full = if s.project_name.is_empty() {
                            format!("{} ({}轮)", s.title, s.turn_count)
                        } else {
                            format!("{} [{} · {}轮]", s.title, s.project_name, s.turn_count)
                        };
                        full == needle
                            || needle
                                .strip_prefix(s.title.as_str())
                                .is_some_and(|rest| rest.starts_with(" [") || rest.starts_with(" ("))
                    });
                if let Some(sess) = matched {
                    self.open_context_ref_preview_modal(ContextRefPreviewKind::Session(sess), cx);
                } else {
                    self.show_toast("该关联会话已不存在或已归档", cx);
                }
            }
            ContextBadgeKind::Host => {
                let matched = self
                    .hosts
                    .read(cx)
                    .list_hosts()
                    .iter()
                    .find(|h| format!("{} ({})", h.name, h.endpoint()) == needle)
                    .cloned();
                if let Some(host) = matched {
                    self.open_context_ref_preview_modal(ContextRefPreviewKind::Host(host), cx);
                } else {
                    self.show_toast("该主机配置已不存在", cx);
                }
            }
            ContextBadgeKind::Database => {
                let matched = self
                    .sql
                    .read(cx)
                    .list_mention_targets()
                    .into_iter()
                    .find(|d| {
                        let expected = if d.endpoint.is_empty() {
                            format!("[{}] {}", d.engine_label, d.name)
                        } else {
                            format!("[{}] {} ({})", d.engine_label, d.name, d.endpoint)
                        };
                        expected == needle
                    });
                if let Some(db) = matched {
                    self.open_context_ref_preview_modal(ContextRefPreviewKind::Database(db), cx);
                } else {
                    self.show_toast("该数据源配置已不存在", cx);
                }
            }
            ContextBadgeKind::Terminal => {}
            ContextBadgeKind::Vault => {
                let matched_vault = self
                    .service
                    .list_vault_entries()
                    .into_iter()
                    .find(|e| aio_workbench::format_vault_ref_badge(e) == needle || e.title == needle);
                if let Some(entry) = matched_vault {
                    self.open_context_ref_preview_modal(ContextRefPreviewKind::Vault(entry), cx);
                } else {
                    self.show_toast("该引用条目已不存在", cx);
                }
            }
        }
    }

    pub(super) fn render_context_ref_preview_modal(
        &self,
        kind: &ContextRefPreviewKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (badge_icon, badge_color, title, subtitle, width_px) = match kind {
            ContextRefPreviewKind::Session(sess) => {
                let mut parts = Vec::new();
                if !sess.project_name.is_empty() {
                    parts.push(sess.project_name.clone());
                }
                parts.push(sess.agent_kind.name().to_owned());
                parts.push(format!("{} 轮对话", sess.turn_count));
                if let Some(branch) = &sess.worktree_branch {
                    parts.push(branch.clone());
                }
                (
                    IconName::MessagesSquare,
                    ACCENT_PURPLE,
                    sess.title.clone(),
                    Some(parts.join(" · ")),
                    ModalSize::Lg.width_px(),
                )
            }
            ContextRefPreviewKind::Host(host) => (
                IconName::Server,
                ACCENT_GREEN,
                host.name.clone(),
                Some(host.endpoint()),
                ModalSize::Md.width_px(),
            ),
            ContextRefPreviewKind::Database(db) => (
                IconName::Database,
                ACCENT_BLUE,
                db.name.clone(),
                Some(if db.endpoint.is_empty() {
                    db.engine_label.clone()
                } else {
                    format!("{} · {}", db.engine_label, db.endpoint)
                }),
                ModalSize::Md.width_px(),
            ),
            ContextRefPreviewKind::Terminal(payload) => {
                let mut sub = format!("{} · {} 行", payload.environment, payload.line_count());
                if let Some(cwd) = payload.cwd.as_deref().filter(|s| !s.trim().is_empty()) {
                    sub.push_str(&format!(" · {cwd}"));
                }
                (
                    IconName::Terminal,
                    ACCENT_BLUE,
                    "终端输出片段".to_owned(),
                    Some(sub),
                    ModalSize::Lg.width_px(),
                )
            }
            ContextRefPreviewKind::Vault(entry) => {
                let is_secret = entry.kind == VaultEntryKind::Secret;
                let mut parts = vec![entry.kind.label_zh().to_owned()];
                if let Some(env) = entry.env {
                    parts.push(env.label_zh().to_owned());
                }
                (
                    if is_secret {
                        IconName::Lock
                    } else {
                        IconName::Terminal
                    },
                    if is_secret { ACCENT_AMBER } else { ACCENT_BLUE },
                    entry.title.clone(),
                    Some(parts.join(" · ")),
                    ModalSize::Md.width_px(),
                )
            }
            ContextRefPreviewKind::Code(snippet) => {
                let range = if snippet.start_line == snippet.end_line {
                    format!("L{}", snippet.start_line)
                } else {
                    format!("L{}–L{}", snippet.start_line, snippet.end_line)
                };
                (
                    IconName::FileCode,
                    ACCENT_BLUE,
                    snippet.file_name.clone(),
                    Some(format!("{} · {range}", snippet.file_path)),
                    ModalSize::Lg.width_px(),
                )
            }
        };

        let body_content: AnyElement = match kind {
            ContextRefPreviewKind::Session(sess) => {
                let turns: Vec<(bool, String)> = self
                    .service
                    .session_snapshot(&sess.id)
                    .map(|snap| {
                        let visible: Vec<(bool, String)> = snap
                            .timeline
                            .iter()
                            .filter_map(|item| match item.as_ref() {
                                TimelineItem::UserMessage { text, .. }
                                    if !text.trim().is_empty() =>
                                {
                                    Some((true, truncate_turn_preview(text, 360)))
                                }
                                TimelineItem::AssistantMessage { text, .. }
                                    if !text.trim().is_empty() =>
                                {
                                    Some((false, truncate_turn_preview(text, 420)))
                                }
                                _ => None,
                            })
                            .collect();
                        let skip = visible.len().saturating_sub(8);
                        visible.into_iter().skip(skip).collect()
                    })
                    .unwrap_or_default();

                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .when(turns.is_empty(), |col| {
                        col.child(
                            div()
                                .px_4()
                                .py_5()
                                .rounded(px(RADIUS_MD))
                                .bg(c(BG_INPUT))
                                .border_1()
                                .border_color(c(BORDER_SUBTLE))
                                .text_size(text_caption())
                                .text_color(c(TEXT_MUTED))
                                .child("该会话暂无可预览的对话记录，发送时仍会自动尝试加载上下文。"),
                        )
                    })
                    .children(turns.into_iter().map(|(is_user, text)| {
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .px_3p5()
                            .py_2p5()
                            .rounded(px(RADIUS_MD))
                            .bg(c(if is_user { BG_INPUT } else { BG_CARD }))
                            .border_1()
                            .border_color(c(BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(text_micro())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(if is_user { ACCENT_BLUE } else { ACCENT_PURPLE }))
                                    .child(if is_user { "我" } else { "智能体" }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .text_size(text_caption())
                                    .line_height(px(19.0))
                                    .text_color(c(TEXT_PRIMARY))
                                    .child(text),
                            )
                    }))
                    .into_any_element()
            }
            ContextRefPreviewKind::Host(host) => {
                let mut rows = vec![
                    kv_row("主机名称", host.name.clone(), false),
                    kv_row("主机地址", host.address.clone(), true),
                    kv_row("端口", host.port.to_string(), true),
                ];
                if !host.user.trim().is_empty() {
                    rows.push(kv_row("用户名", host.user.clone(), true));
                }
                rows.push(kv_row("认证方式", host.auth.label().to_owned(), false));
                if !host.group.trim().is_empty() {
                    rows.push(kv_row("所属分组", host.group.clone(), false));
                }
                if !host.tags.is_empty() {
                    rows.push(kv_row("标签", host.tags.join(" · "), false));
                }
                if !host.notes.trim().is_empty() {
                    rows.push(kv_row("备注", host.notes.clone(), false));
                }
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .w_full()
                            .px_4()
                            .py_2()
                            .rounded(px(RADIUS_MD))
                            .bg(c(BG_CARD))
                            .border_1()
                            .border_color(c(BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .children(rows),
                    )
                    .child(secret_mask_notice(
                        "认证密码与私钥口令由系统密钥链加密托管，预览不展示明文；发送给智能体时内存注入，聊天记录自动脱敏。",
                    ))
                    .into_any_element()
            }
            ContextRefPreviewKind::Database(db) => {
                let mut rows = vec![kv_row("引擎类型", db.engine_label.clone(), false)];
                if !db.endpoint.is_empty() {
                    rows.push(kv_row("连接端点", db.endpoint.clone(), true));
                } else if !db.host.is_empty() {
                    let ep = match db.port {
                        Some(p) => format!("{}:{p}", db.host),
                        None => db.host.clone(),
                    };
                    rows.push(kv_row("主机地址", ep, true));
                }
                if !db.database.is_empty() {
                    rows.push(kv_row("默认数据库", db.database.clone(), true));
                }
                if !db.username.is_empty() {
                    rows.push(kv_row("用户名", db.username.clone(), true));
                }
                if !db.file_path.is_empty() {
                    rows.push(kv_row("文件路径", db.file_path.clone(), true));
                }
                let mut flags = Vec::new();
                if db.read_only {
                    flags.push("只读");
                }
                if db.tls {
                    flags.push("TLS");
                }
                if db.redis_cluster {
                    flags.push("Redis Cluster");
                }
                if !flags.is_empty() {
                    rows.push(kv_row("连接选项", flags.join(" · "), false));
                }
                if let Some(ssh) = db.custom_ssh_endpoint.as_deref().filter(|s| !s.is_empty()) {
                    rows.push(kv_row("SSH 隧道", ssh.to_owned(), true));
                }
                if !db.tags.is_empty() {
                    rows.push(kv_row("标签", db.tags.join(" · "), false));
                }
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .w_full()
                            .px_4()
                            .py_2()
                            .rounded(px(RADIUS_MD))
                            .bg(c(BG_CARD))
                            .border_1()
                            .border_color(c(BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .children(rows),
                    )
                    .child(secret_mask_notice(
                        "数据库密码由系统密钥链加密托管，预览不展示明文；发送给智能体时内存注入，聊天记录自动脱敏。",
                    ))
                    .into_any_element()
            }
            ContextRefPreviewKind::Terminal(payload) => div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_3()
                .when_some(payload.ssh_host.as_ref(), |col, host| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .text_color(c(TEXT_MUTED))
                            .child(icon(IconName::Server, 12.0).text_color(c(ACCENT_GREEN)))
                            .child(format!("远程主机：{} ({})", host.name, host.endpoint())),
                    )
                })
                .child(render_code_preview_box(&payload.text, None))
                .into_any_element(),
            ContextRefPreviewKind::Vault(entry) => {
                let is_secret = entry.kind == VaultEntryKind::Secret;
                let mut rows = vec![kv_row("条目类型", entry.kind.label_zh().to_owned(), false)];
                if let Some(env) = entry.env {
                    rows.push(kv_row("适用环境", env.label_zh().to_owned(), false));
                }
                if !entry.target.trim().is_empty() {
                    rows.push(kv_row("目标地址", entry.target.clone(), true));
                }
                if !entry.username.trim().is_empty() {
                    rows.push(kv_row("账号 / 用户名", entry.username.clone(), true));
                }
                if !entry.tags.is_empty() {
                    rows.push(kv_row("标签", entry.tags.join(" · "), false));
                }
                if !entry.notes.trim().is_empty() {
                    rows.push(kv_row("备注", entry.notes.clone(), false));
                }
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .w_full()
                            .px_4()
                            .py_2()
                            .rounded(px(RADIUS_MD))
                            .bg(c(BG_CARD))
                            .border_1()
                            .border_color(c(BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .children(rows),
                    )
                    .when(is_secret, |col| {
                        col.child(secret_mask_notice(
                            "密钥内容由系统密钥链加密托管，预览不展示明文；发送给智能体时内存注入，聊天记录自动脱敏。",
                        ))
                    })
                    .when(!is_secret && !entry.content.trim().is_empty(), |col| {
                        col.child(render_code_preview_box(&entry.content, None))
                    })
                    .into_any_element()
            }
            ContextRefPreviewKind::Code(snippet) => div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2p5()
                .child(render_code_preview_box(
                    &snippet.content,
                    Some(snippet.start_line),
                ))
                .when(snippet.truncated, |col| {
                    col.child(
                        div()
                            .text_size(text_micro())
                            .text_color(c(TEXT_MUTED))
                            .child("内容超出单段预览上限，已自动截断尾部。"),
                    )
                })
                .into_any_element(),
        };

        let footer_actions: AnyElement = match kind {
            ContextRefPreviewKind::Session(sess) => {
                let sid = sess.id.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        compact_button("ctx-preview-close")
                            .h(px(32.0))
                            .px_3()
                            .label("关闭")
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        primary_button("ctx-preview-jump-session")
                            .h(px(32.0))
                            .px_3p5()
                            .icon(IconName::ArrowUpRight)
                            .label("跳转到该会话")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_modal(cx);
                                this.jump_to_todo_session(sid.clone(), window, cx);
                            })),
                    )
                    .into_any_element()
            }
            ContextRefPreviewKind::Host(host) => {
                let ep = host.endpoint();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        compact_button("ctx-preview-copy-host")
                            .h(px(32.0))
                            .px_3()
                            .icon(IconName::Copy)
                            .label("复制地址")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(ep.clone()));
                                this.show_toast("已复制主机地址", cx);
                            })),
                    )
                    .child(
                        compact_button("ctx-preview-close")
                            .h(px(32.0))
                            .px_3()
                            .label("关闭")
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .into_any_element()
            }
            ContextRefPreviewKind::Database(db) => {
                let copy_ep = (!db.endpoint.is_empty()).then(|| db.endpoint.clone());
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when_some(copy_ep, |row, ep| {
                        row.child(
                            compact_button("ctx-preview-copy-db")
                                .h(px(32.0))
                                .px_3()
                                .icon(IconName::Copy)
                                .label("复制端点")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(ep.clone()));
                                    this.show_toast("已复制连接端点", cx);
                                })),
                        )
                    })
                    .child(
                        compact_button("ctx-preview-close")
                            .h(px(32.0))
                            .px_3()
                            .label("关闭")
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .into_any_element()
            }
            ContextRefPreviewKind::Terminal(payload) => {
                let text = payload.text.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        compact_button("ctx-preview-close")
                            .h(px(32.0))
                            .px_3()
                            .label("关闭")
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        primary_button("ctx-preview-copy-term")
                            .h(px(32.0))
                            .px_3p5()
                            .icon(IconName::Copy)
                            .label("复制输出")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                this.show_toast("已复制终端片段", cx);
                            })),
                    )
                    .into_any_element()
            }
            ContextRefPreviewKind::Vault(entry) => {
                let copyable = (entry.kind != VaultEntryKind::Secret
                    && !entry.content.trim().is_empty())
                .then(|| entry.content.clone());
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when_some(copyable, |row, content| {
                        row.child(
                            compact_button("ctx-preview-copy-vault")
                                .h(px(32.0))
                                .px_3()
                                .icon(IconName::Copy)
                                .label("复制内容")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        content.clone(),
                                    ));
                                    this.show_toast("已复制片段内容", cx);
                                })),
                        )
                    })
                    .child(
                        compact_button("ctx-preview-close")
                            .h(px(32.0))
                            .px_3()
                            .label("关闭")
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .into_any_element()
            }
            ContextRefPreviewKind::Code(snippet) => {
                let path = snippet.file_path.clone();
                let code = snippet.content.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        compact_button("ctx-preview-copy-path")
                            .h(px(32.0))
                            .px_3()
                            .label("复制路径")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                                this.show_toast("已复制文件路径", cx);
                            })),
                    )
                    .child(
                        primary_button("ctx-preview-copy-code")
                            .h(px(32.0))
                            .px_3p5()
                            .icon(IconName::Copy)
                            .label("复制代码")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                                this.show_toast("已复制代码片段", cx);
                            })),
                    )
                    .into_any_element()
            }
        };

        modal_shell(width_px)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(54.0))
                    .px_5()
                    .rounded_t(px(RADIUS_LG - 1.0))
                    .bg(c(BG_PANEL))
                    .border_b_1()
                    .border_color(c(BORDER_SUBTLE))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(icon_badge_box(28.0, badge_icon, 14.0, badge_color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(text_ui())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c(TEXT_PRIMARY))
                                            .child(title),
                                    )
                                    .when_some(subtitle, |col, sub| {
                                        col.child(
                                            div()
                                                .truncate()
                                                .text_size(text_micro())
                                                .text_color(c(TEXT_MUTED))
                                                .child(sub),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        icon_action_trigger("modal-close-ctx-preview", false)
                            .tooltip(tip("关闭 (Esc)"))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx)))
                            .child(icon(IconName::X, 14.0)),
                    ),
            )
            .child(
                div()
                    .id("ctx-preview-scroll")
                    .max_h(px(520.0))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .p_5()
                            .child(body_content),
                    ),
            )
            .child(
                modal_footer()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded(px(RADIUS_SM))
                            .bg(c(BG_INPUT))
                            .border_1()
                            .border_color(c(BORDER_SUBTLE))
                            .shadow(control_inset_shadow())
                            .text_size(text_micro())
                            .text_color(c(TEXT_MUTED))
                            .child("引用预览 · 发送时自动注入上下文"),
                    )
                    .child(footer_actions),
            )
    }
}
