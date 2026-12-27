//! Timeline multi-select & Agent-assisted artifact synthesis (`转需求` / `转知识库`).
//!
//! Centralizes the shared MCP preflight, multi-turn transcript extraction, and prompt dispatch
//! pipeline so `app_view` (including `wiki_bridge`) never depends back onto `views::todo_drawer`.

use std::collections::BTreeSet;

use aio_workbench::{
    BOT_PROJECT_ID, PromptDelivery, PromptDispatchOutcome, SessionViewSnapshot, TimelineItem,
};
use gpui::Context;

use super::AioApp;
use crate::ui::truncate_chars_ellipsis;
use crate::views::agent_stage::TimelineSlot;

impl AioApp {
    pub(crate) fn is_timeline_selecting(&self, session_id: &str) -> bool {
        self.timeline_select_session_id.as_deref() == Some(session_id)
    }

    pub(crate) fn enter_timeline_selection(
        &mut self,
        session_id: &str,
        seed_reply_idx: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.timeline_select_session_id = Some(session_id.to_owned());
        self.timeline_selected_indices.clear();
        if let Some(idx) = seed_reply_idx
            && let Some(snap) = self.service.session_snapshot(session_id)
        {
            self.timeline_selected_indices = seed_turn_indices(&snap.timeline, idx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_timeline_message_selected(
        &mut self,
        session_id: &str,
        idx: usize,
        cx: &mut Context<Self>,
    ) {
        if self.timeline_select_session_id.as_deref() != Some(session_id) {
            self.timeline_select_session_id = Some(session_id.to_owned());
            self.timeline_selected_indices.clear();
        }
        if !self.timeline_selected_indices.remove(&idx) {
            self.timeline_selected_indices.insert(idx);
        }
        cx.notify();
    }

    pub(crate) fn select_all_timeline_messages(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(snap) = self.service.session_snapshot(session_id) else {
            return;
        };
        self.timeline_select_session_id = Some(session_id.to_owned());
        self.timeline_selected_indices = collect_selectable_message_indices(&snap.timeline);
        cx.notify();
    }

    pub(crate) fn clear_timeline_selection_items(&mut self, cx: &mut Context<Self>) {
        self.timeline_selected_indices.clear();
        cx.notify();
    }

    pub(crate) fn exit_timeline_selection(&mut self, cx: &mut Context<Self>) {
        if self.timeline_select_session_id.is_some() || !self.timeline_selected_indices.is_empty() {
            self.timeline_select_session_id = None;
            self.timeline_selected_indices.clear();
            cx.notify();
        }
    }

    /// Validates that `session_id` exists, has the required MCP tool enabled, has an enabled
    /// agent backend, and has no in-flight slash command before dispatching a synthesis turn.
    pub(super) fn preflight_mcp_synthesis(
        &mut self,
        session_id: &str,
        mcp_disabled_toast: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<SessionViewSnapshot> {
        let snap = self.service.session_snapshot(session_id)?;
        let is_bot_session = snap.record.project_id == BOT_PROJECT_ID;
        let agent_settings = self.service.agent_settings();
        if !is_bot_session && !agent_settings.todo_mcp_enabled {
            self.show_toast(mcp_disabled_toast, cx);
            return None;
        }
        if !agent_settings.is_enabled(snap.record.agent_kind) {
            self.show_toast("当前 Agent 已停用，请在设置中启用后再使用", cx);
            return None;
        }
        if self.command_busy.contains(session_id) {
            self.show_toast("请等待当前指令完成", cx);
            return None;
        }
        Some(snap)
    }

    /// Dispatches a masked synthesis prompt (To-Do or Wiki) into `session_id` and updates slot
    /// chrome, selection state, toast feedback, and scroll position consistently.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_mcp_synthesis_prompt(
        &mut self,
        slot: TimelineSlot,
        session_id: &str,
        display_text: String,
        wire_text: String,
        sent_toast: &'static str,
        exit_selection: bool,
        cx: &mut Context<Self>,
    ) {
        if slot == TimelineSlot::Main {
            self.banner_message = None;
        }
        let outcome = self.service.spawn_send_prompt_with_sessions(
            session_id.to_owned(),
            display_text,
            wire_text,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            PromptDelivery::QueueIfBusy,
        );
        if slot == TimelineSlot::Bot {
            self.sync_bot_dock_seen();
        }
        if exit_selection {
            self.exit_timeline_selection(cx);
        }
        match outcome {
            PromptDispatchOutcome::Sent => {
                self.show_toast(sent_toast, cx);
            }
            other => {
                self.notify_prompt_dispatch_outcome(other, cx);
            }
        }
        self.scroll_timeline_to_bottom_for(slot, cx);
    }

    pub(crate) fn convert_selected_messages_to_todo_for(
        &mut self,
        slot: TimelineSlot,
        session_id: &str,
        indices: &BTreeSet<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(snap) = self.preflight_mcp_synthesis(
            session_id,
            "需求池 MCP 未开启，请先在「设置 → 智能体」启用后再使用转需求",
            cx,
        ) else {
            return;
        };

        let turns = extract_selected_timeline_turns(&snap.timeline, indices, 8000);
        if turns.is_empty() {
            self.show_toast("请先勾选至少一条有效对话消息", cx);
            return;
        }

        let (display_text, wire_text) = build_convert_messages_to_todo_prompt(&turns);
        self.dispatch_mcp_synthesis_prompt(
            slot,
            session_id,
            display_text,
            wire_text,
            "已交由当前智能体重写整理并写入需求池",
            true,
            cx,
        );
    }

    pub(crate) fn convert_reply_to_todo_for(
        &mut self,
        slot: TimelineSlot,
        session_id: &str,
        reply_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(snap) = self.preflight_mcp_synthesis(
            session_id,
            "需求池 MCP 未开启，请先在「设置 → 智能体」启用后再使用转需求",
            cx,
        ) else {
            return;
        };
        let Some(TimelineItem::AssistantMessage { text, .. }) =
            snap.timeline.get(reply_idx).map(AsRef::as_ref)
        else {
            return;
        };

        let is_latest_reply = snap
            .timeline
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, item)| {
                matches!(item.as_ref(), TimelineItem::AssistantMessage { .. }).then_some(i)
            })
            == Some(reply_idx);

        let (display_text, wire_text) = build_convert_reply_to_todo_prompt(text, is_latest_reply);
        self.dispatch_mcp_synthesis_prompt(
            slot,
            session_id,
            display_text,
            wire_text,
            "已交由智能体总结并写入需求池",
            false,
            cx,
        );
    }
}

pub(crate) fn collect_selectable_message_indices<T: AsRef<TimelineItem>>(
    timeline: &[T],
) -> BTreeSet<usize> {
    timeline
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| match item.as_ref() {
            TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => Some(idx),
            TimelineItem::AssistantMessage { text, .. } if !text.trim().is_empty() => Some(idx),
            _ => None,
        })
        .collect()
}

/// Seeds selection with `reply_idx` plus its immediately preceding user question (if any),
/// so entering multi-select from a reply starts with that complete Q&A turn selected.
pub(crate) fn seed_turn_indices<T: AsRef<TimelineItem>>(
    timeline: &[T],
    reply_idx: usize,
) -> BTreeSet<usize> {
    let mut set = BTreeSet::new();
    if reply_idx < timeline.len() {
        set.insert(reply_idx);
        for i in (0..reply_idx).rev() {
            match timeline[i].as_ref() {
                TimelineItem::UserMessage { text, .. } => {
                    if !text.trim().is_empty() {
                        set.insert(i);
                    }
                    break;
                }
                TimelineItem::AssistantMessage { .. } => break,
                _ => {}
            }
        }
    }
    set
}

pub(crate) fn extract_selected_timeline_turns<T: AsRef<TimelineItem>>(
    timeline: &[T],
    indices: &BTreeSet<usize>,
    max_total_chars: usize,
) -> Vec<(&'static str, String)> {
    let raw_items: Vec<(&'static str, &str)> = indices
        .iter()
        .filter_map(|&idx| {
            let item = timeline.get(idx)?.as_ref();
            match item {
                TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => {
                    Some(("用户", text.trim()))
                }
                TimelineItem::AssistantMessage { text, .. } if !text.trim().is_empty() => {
                    Some(("助手", text.trim()))
                }
                _ => None,
            }
        })
        .collect();
    if raw_items.is_empty() {
        return Vec::new();
    }
    let per_item_budget = (max_total_chars / raw_items.len()).max(400);
    raw_items
        .into_iter()
        .map(|(role, body)| (role, truncate_chars_ellipsis(body, per_item_budget)))
        .collect()
}

pub(super) fn format_selected_turns_transcript(turns: &[(&'static str, String)]) -> String {
    let mut transcript = String::new();
    for (idx, (role, body)) in turns.iter().enumerate() {
        if idx > 0 {
            transcript.push_str("\n\n");
        }
        transcript.push_str(&format!("### [{role} #{n}]\n{body}", n = idx + 1));
    }
    transcript
}

pub(crate) fn build_convert_messages_to_todo_prompt(
    turns: &[(&'static str, String)],
) -> (String, String) {
    let count = turns.len();
    let display_text = if count <= 2 {
        "整理本轮问答并录入需求池".to_owned()
    } else {
        format!("综合 {count} 条对话重写整理并录入需求池")
    };
    let transcript = format_selected_turns_transcript(turns);

    let wire_text = format!(
        "请综合以下选中的 {count} 条问答记录（并结合当前会话上下文），**重新组织语言**提炼为一条独立清晰、可直接落地的结构化待办需求，并直接调用 `aio_todo_add` MCP 工具写入需求池：\n\n\
         <selected_messages>\n{transcript}\n</selected_messages>\n\n\
         字段与重写要求：\n\
         - **重新组织语言**：去除对话寒暄、重复追问与已被推翻的中间试探，只保留最终拍板的明确需求与关键约束；\n\
         - `title`：简洁明确的需求标题（一句话概括核心目标，不要带 Markdown 标记）；\n\
         - `detail`：精炼的需求说明，按「背景/目标、核心要点、验收标准」结构化整理；\n\
         - `priority`：根据重要程度选择 `high` / `medium` / `low`；\n\
         - `tags` / `related_files`：如有明确涉及的模块标签或文件路径可一并填写。\n\n\
         请直接调用 `aio_todo_add` 完成入池，**不要改动项目代码**；写入成功后简要回复已录入的需求标题与优先级即可。"
    );

    (display_text, wire_text)
}

pub(crate) fn build_convert_reply_to_todo_prompt(
    reply_text: &str,
    is_latest_reply: bool,
) -> (String, String) {
    let label = extract_reply_short_label(reply_text);
    let display_text = if is_latest_reply {
        "将上一条回复总结并录入需求池".to_owned()
    } else if label.is_empty() {
        "将选定回复总结并录入需求池".to_owned()
    } else {
        format!("将回复「{label}」总结并录入需求池")
    };

    let target_clause = if is_latest_reply {
        "请结合当前对话上下文，把你上一条回复的核心内容整理为一条结构化待办需求，并直接调用 `aio_todo_add` MCP 工具写入需求池：".to_owned()
    } else {
        let excerpt = truncate_chars_ellipsis(reply_text, 600);
        format!(
            "请结合当前对话上下文，把下面这条历史回复的核心内容整理为一条结构化待办需求，并直接调用 `aio_todo_add` MCP 工具写入需求池：\n\n<target_reply>\n{excerpt}\n</target_reply>\n\n字段要求："
        )
    };

    let wire_text = format!(
        "{target_clause}\n\
         - `title`：简洁明确的需求标题（一句话概括核心目标，不要带 Markdown 标记）；\n\
         - `detail`：精炼的需求说明，按「背景/目标、核心要点、验收标准」整理，去除寒暄与冗余铺垫；\n\
         - `priority`：根据重要程度选择 `high` / `medium` / `low`；\n\
         - `tags` / `related_files`：如有明确涉及的模块标签或文件路径可一并填写。\n\n\
         请直接调用 `aio_todo_add` 完成入池，不要改动项目代码；写入成功后简要回复已录入的需求标题与优先级即可。"
    );

    (display_text, wire_text)
}

fn extract_reply_short_label(markdown: &str) -> String {
    let trimmed = markdown.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some(first_line) = trimmed.lines().find(|line| {
        let l = line.trim();
        !l.is_empty() && !l.chars().all(|ch| matches!(ch, '-' | '*' | '_' | '=' | ' '))
    }) else {
        return String::new();
    };
    let first_trimmed = first_line.trim();
    let hashes = first_trimmed.bytes().take_while(|&b| b == b'#').count();
    let base = if (1..=6).contains(&hashes) && first_trimmed.as_bytes().get(hashes) == Some(&b' ') {
        first_trimmed[hashes + 1..].trim()
    } else {
        strip_leading_list_marker(first_trimmed)
    };
    let cleaned = strip_inline_md_wrappers(base);
    truncate_chars_ellipsis(first_sentence(&cleaned), 24)
}

fn strip_leading_list_marker(line: &str) -> &str {
    let mut s = line.trim_start();
    while let Some(rest) = s.strip_prefix('>') {
        s = rest.trim_start();
    }
    for prefix in ["- ", "* ", "+ ", "• "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Some(after) = s.get(digits..)
        && let Some(rest) = after.strip_prefix(". ").or_else(|| after.strip_prefix("、"))
    {
        return rest.trim_start();
    }
    s
}

fn strip_inline_md_wrappers(s: &str) -> String {
    let mut cur = s.trim();
    loop {
        let next = cur
            .strip_prefix("**")
            .and_then(|v| v.strip_suffix("**"))
            .or_else(|| cur.strip_prefix("__").and_then(|v| v.strip_suffix("__")))
            .or_else(|| cur.strip_prefix('`').and_then(|v| v.strip_suffix('`')))
            .map(str::trim);
        match next {
            Some(inner) if !inner.is_empty() => cur = inner,
            _ => break,
        }
    }
    cur.to_owned()
}

fn first_sentence(s: &str) -> &str {
    for (idx, ch) in s.char_indices() {
        if matches!(ch, '。' | '！' | '？') {
            return s[..idx].trim();
        }
        if matches!(ch, '.' | '!' | '?')
            && s[idx + ch.len_utf8()..].starts_with(char::is_whitespace)
        {
            return s[..idx].trim();
        }
    }
    s.trim()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aio_workbench::TimelineItem;

    use super::{
        build_convert_messages_to_todo_prompt, build_convert_reply_to_todo_prompt,
        seed_turn_indices,
    };

    #[test]
    fn latest_reply_prompt_targets_previous_message_and_aio_todo_add() {
        let (display, wire) = build_convert_reply_to_todo_prompt(
            "# WorkHub 全站自适应布局设计与实现方案\n\n详细内容...",
            true,
        );
        assert_eq!(display, "将上一条回复总结并录入需求池");
        assert!(wire.contains("aio_todo_add"));
        assert!(wire.contains("不要改动项目代码"));
        assert!(!wire.contains("<target_reply>"));
    }

    #[test]
    fn historical_reply_prompt_embeds_excerpt_and_concise_display_label() {
        let (display, wire) = build_convert_reply_to_todo_prompt(
            "# 支持导出 CSV 报表\n\n需要兼容 UTF-8 BOM 并支持筛选列。",
            false,
        );
        assert_eq!(display, "将回复「支持导出 CSV 报表」总结并录入需求池");
        assert!(wire.contains("<target_reply>"));
        assert!(wire.contains("需要兼容 UTF-8 BOM"));
        assert!(wire.contains("aio_todo_add"));
    }

    #[test]
    fn multi_turn_todo_prompt_and_turn_seeding_combine_selected_qa() {
        let timeline = vec![
            Arc::new(TimelineItem::UserMessage {
                id: "u1".into(),
                text: "希望项目支持置顶".into(),
                image_paths: vec![],
                vault_refs: vec![],
            }),
            Arc::new(TimelineItem::AssistantMessage {
                id: "a1".into(),
                text: "可以加 pinned 字段并置顶排序。".into(),
                agent_kind: None,
            }),
        ];
        let seeded = seed_turn_indices(&timeline, 1);
        assert!(seeded.contains(&0));
        assert!(seeded.contains(&1));

        let turns = vec![
            ("用户", "希望项目支持置顶".to_owned()),
            ("助手", "可以加 pinned 字段并置顶排序。".to_owned()),
            ("用户", "右键菜单和更多菜单都要有".to_owned()),
        ];
        let (display, wire) = build_convert_messages_to_todo_prompt(&turns);
        assert_eq!(display, "综合 3 条对话重写整理并录入需求池");
        assert!(wire.contains("重新组织语言"));
        assert!(wire.contains("aio_todo_add"));
        assert!(wire.contains("右键菜单和更多菜单都要有"));
    }
}
