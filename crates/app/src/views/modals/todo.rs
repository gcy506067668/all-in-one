use aio_workbench::{TodoPatch, TodoPriority, TodoStatus};
use gpui::{
    Anchor, ClipboardItem, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants as _},
    input::{Input, Textarea},
    popover::Popover,
    text::TextView,
};

use super::{inline_error, modal_footer, modal_shell};
use crate::app_view::{AioApp, ModalErrorField};
use crate::theme::{
    ACCENT_AMBER, ACCENT_BLUE, ACCENT_GREEN, ACCENT_RED, ACCENT_RED_BG, BG_ACTIVE, BG_CARD,
    BG_HOVER, BG_INPUT, BG_PANEL, BORDER_STRONG, BORDER_SUBTLE, CTA_BG, CTA_FG, IconName,
    ModalSize, RADIUS_LG, RADIUS_MD, RADIUS_SM, TEXT_MUTED, TEXT_PRIMARY, TEXT_PROSE,
    TEXT_SECONDARY, TypographyExt as _, apply_prose_text_view, c, compact_button, icon,
    primary_button, text_caption, text_micro, text_ui, tip,
};
use crate::ui::{
    control_inset_shadow, icon_action_trigger, menu_divider, menu_item_row, menu_panel,
};
use crate::views::markdown_editor::MarkdownEditorMode;

/// Shared fixed dimensions for both `TodoDetail` and `TodoEditor` so toggling between
/// preview and edit stays pixel-locked with zero vertical/horizontal jump.
const TODO_MODAL_HEIGHT: f32 = 600.0;
const TODO_MODAL_HEADER_MIN_H: f32 = 53.0;

const ALL_TODO_STATUSES: [TodoStatus; 4] = [
    TodoStatus::Backlog,
    TodoStatus::InProgress,
    TodoStatus::Done,
    TodoStatus::Archived,
];

fn status_dot_color(status: TodoStatus) -> u32 {
    match status {
        TodoStatus::Backlog => TEXT_MUTED,
        TodoStatus::InProgress => ACCENT_BLUE,
        TodoStatus::Done => ACCENT_GREEN,
        TodoStatus::Archived => TEXT_MUTED,
    }
}

fn split_display_file_path(path: &str) -> (String, String) {
    let normalized = path.replace('\\', "/");
    match normalized.rsplit_once('/') {
        Some((dir, name)) if !name.is_empty() => (format!("{dir}/"), name.to_owned()),
        _ => (String::new(), normalized),
    }
}

fn detail_pill_trigger(id: &'static str) -> Button {
    Button::new(id)
        .xsmall()
        .ghost()
        .h(px(26.0))
        .px_2()
        .rounded(px(RADIUS_MD))
        .bg(c(BG_INPUT))
        .border_1()
        .border_color(c(BORDER_SUBTLE))
        .shadow(control_inset_shadow())
}

fn modal_priority_visual(priority: TodoPriority) -> (u32, &'static str) {
    match priority {
        TodoPriority::High => (ACCENT_RED, "高优先级"),
        TodoPriority::Medium => (ACCENT_AMBER, "中优先级"),
        TodoPriority::Low => (TEXT_MUTED, "低优先级"),
    }
}

impl AioApp {
    pub(super) fn render_todo_editor_modal(
        &self,
        editing_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_edit = editing_id.is_some();
        let title_err = self.field_error(ModalErrorField::TodoTitle);
        let general_err = self.field_error(ModalErrorField::General);
        let projects = self.service.list_projects();
        let selected_project_id = self.todo_drawer.editor_project_id.clone();
        let selected_project_label = selected_project_id
            .as_deref()
            .and_then(|pid| projects.iter().find(|p| p.id == pid))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "全局待办".to_owned());
        let current_status = self.todo_drawer.editor_status;
        let is_done = current_status == TodoStatus::Done;
        let is_in_progress = current_status == TodoStatus::InProgress;
        let selected_priority = self.todo_drawer.editor_priority;
        let (prio_dot, prio_label) = modal_priority_visual(selected_priority);
        let editor_mode = self.todo_drawer.editor_mode;

        // Status pill dropdown (aligned with TodoDetail's property bar)
        let app_for_status = cx.entity().downgrade();
        let status_dropdown = Popover::new("todo-editor-status-popover")
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .trigger(
                detail_pill_trigger("todo-editor-status-trigger")
                    .tooltip("切换需求状态")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(c(TEXT_PRIMARY))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(c(status_dot_color(current_status))),
                            )
                            .child(current_status.label())
                            .child(icon(IconName::ChevronDown, 10.5).text_color(c(TEXT_MUTED))),
                    ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                menu_panel().w(px(140.0)).children(
                    ALL_TODO_STATUSES.into_iter().map(|st| {
                        let selected = st == current_status;
                        let p = pop.clone();
                        let app = app_for_status.clone();
                        menu_item_row(
                            SharedString::from(format!("todo-editor-st-{st:?}")),
                            selected,
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(c(status_dot_color(st))),
                                )
                                .child(st.label()),
                        )
                        .when(selected, |row| {
                            row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                        })
                        .on_click(move |_, window, cx| {
                            p.update(cx, |s, cx| s.dismiss(window, cx));
                            let _ = app.update(cx, |this, cx| {
                                this.todo_drawer.editor_status = st;
                                cx.notify();
                            });
                        })
                    }),
                )
            });

        // Priority pill dropdown (aligned with TodoDetail's property bar)
        let app_for_prio = cx.entity().downgrade();
        let priority_dropdown = Popover::new("todo-editor-priority-popover")
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .trigger(
                detail_pill_trigger("todo-editor-priority-trigger")
                    .tooltip("修改优先级")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .text_color(c(TEXT_SECONDARY))
                            .child(div().size(px(6.0)).rounded_full().bg(c(prio_dot)))
                            .child(prio_label)
                            .child(icon(IconName::ChevronDown, 10.5).text_color(c(TEXT_MUTED))),
                    ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                menu_panel().w(px(148.0)).children(
                    TodoPriority::ALL.into_iter().map(|prio| {
                        let selected = prio == selected_priority;
                        let (dot, label) = modal_priority_visual(prio);
                        let p = pop.clone();
                        let app = app_for_prio.clone();
                        menu_item_row(
                            SharedString::from(format!("todo-editor-prio-{prio:?}")),
                            selected,
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().size(px(6.5)).rounded_full().bg(c(dot)))
                                .child(label),
                        )
                        .when(selected, |row| {
                            row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                        })
                        .on_click(move |_, window, cx| {
                            p.update(cx, |s, cx| s.dismiss(window, cx));
                            let _ = app.update(cx, |this, cx| {
                                this.todo_drawer.editor_priority = prio;
                                cx.notify();
                            });
                        })
                    }),
                )
            });

        // Project pill dropdown (aligned with TodoDetail's project pill)
        let app_for_proj = cx.entity().downgrade();
        let current_proj = selected_project_id.clone();
        let projects_for_menu = projects.clone();
        let project_dropdown = Popover::new("todo-editor-project-popover")
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .trigger(
                detail_pill_trigger("todo-editor-project-trigger")
                    .tooltip("切换所属项目")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .text_color(c(if selected_project_id.is_some() {
                                TEXT_SECONDARY
                            } else {
                                TEXT_MUTED
                            }))
                            .child(
                                icon(
                                    if selected_project_id.is_some() {
                                        IconName::Folder
                                    } else {
                                        IconName::Globe
                                    },
                                    11.5,
                                )
                                .flex_shrink_0()
                                .text_color(c(TEXT_MUTED)),
                            )
                            .child(
                                div()
                                    .max_w(px(180.0))
                                    .truncate()
                                    .child(selected_project_label),
                            )
                            .child(
                                icon(IconName::ChevronDown, 10.5)
                                    .flex_shrink_0()
                                    .text_color(c(TEXT_MUTED)),
                            ),
                    ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                let make_row = |id: SharedString, label: String, target: Option<String>| {
                    let selected = current_proj == target;
                    let p = pop.clone();
                    let app = app_for_proj.clone();
                    menu_item_row(id, selected)
                        .child(div().min_w_0().flex_1().truncate().child(label))
                        .when(selected, |row| {
                            row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                        })
                        .on_click(move |_, window, cx| {
                            p.update(cx, |st, cx| st.dismiss(window, cx));
                            let next = target.clone();
                            let _ = app.update(cx, |this, cx| {
                                this.todo_drawer.editor_project_id = next;
                                cx.notify();
                            });
                        })
                };

                menu_panel()
                    .w(px(260.0))
                    .child(make_row(
                        "todo-editor-proj-global".into(),
                        "全局待办（不归属具体项目）".to_owned(),
                        None,
                    ))
                    .when(!projects_for_menu.is_empty(), |panel| {
                        panel.child(menu_divider()).children(
                            projects_for_menu.iter().enumerate().map(|(i, proj)| {
                                make_row(
                                    SharedString::from(format!("todo-editor-proj-{i}")),
                                    proj.name.clone(),
                                    Some(proj.id.clone()),
                                )
                            }),
                        )
                    })
            });

        let mode_btn = |id: &'static str,
                        ic: IconName,
                        label: &'static str,
                        target: MarkdownEditorMode,
                        cx: &mut Context<Self>| {
            let active = editor_mode == target;
            div()
                .id(id)
                .h(px(20.0))
                .px_2()
                .rounded(px(RADIUS_SM))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap_1()
                .text_size(text_micro())
                .when(active, |d| {
                    d.bg(c(BG_ACTIVE))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(c(TEXT_PRIMARY))
                })
                .when(!active, |d| {
                    d.text_color(c(TEXT_MUTED))
                        .hover(|s| s.bg(c(BG_HOVER)).text_color(c(TEXT_PRIMARY)))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.todo_drawer.editor_mode != target {
                        this.todo_drawer.editor_mode = target;
                        cx.notify();
                    }
                }))
                .child(icon(ic, 11.0).text_color(c(if active {
                    TEXT_PRIMARY
                } else {
                    TEXT_MUTED
                })))
                .child(label)
        };

        let mode_switcher = div()
            .h(px(26.0))
            .p(px(2.0))
            .rounded(px(RADIUS_MD))
            .bg(c(BG_INPUT))
            .border_1()
            .border_color(c(BORDER_SUBTLE))
            .shadow(control_inset_shadow())
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(mode_btn(
                "todo-editor-mode-edit",
                IconName::Pencil,
                "编辑",
                MarkdownEditorMode::Edit,
                cx,
            ))
            .child(mode_btn(
                "todo-editor-mode-split",
                IconName::Columns2,
                "分屏",
                MarkdownEditorMode::Split,
                cx,
            ))
            .child(mode_btn(
                "todo-editor-mode-preview",
                IconName::Eye,
                "预览",
                MarkdownEditorMode::Preview,
                cx,
            ));

        let preview_view = if editor_mode != MarkdownEditorMode::Edit {
            let draft_md = self.todo_drawer.editor_detail_input.read(cx).value();
            (!draft_md.trim().is_empty()).then(|| {
                self.todo_drawer
                    .detail_md_cache
                    .get_or_update("todo-editor-preview", &draft_md, cx)
            })
        } else {
            None
        };

        let shortcut_hint = if cfg!(target_os = "macos") {
            "⌘Enter 快速保存 · 支持 Markdown"
        } else {
            "Ctrl+Enter 快速保存 · 支持 Markdown"
        };

        modal_shell(ModalSize::Lg.width_px())
            .h(px(TODO_MODAL_HEIGHT))
            .max_h_full()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                // Header: status toggle circle + direct frameless title input + close button
                // (mirrors TodoDetail's title-first header layout)
                div()
                    .min_h(px(TODO_MODAL_HEADER_MIN_H))
                    .px_5()
                    .py_3()
                    .rounded_t(px(RADIUS_LG - 1.0))
                    .bg(c(BG_PANEL))
                    .border_b_1()
                    .border_color(c(if title_err.is_some() {
                        ACCENT_RED
                    } else {
                        BORDER_SUBTLE
                    }))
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
                            .child(
                                div()
                                    .id("todo-editor-status-circle")
                                    .size(px(17.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(c(if is_done {
                                        ACCENT_GREEN
                                    } else if is_in_progress {
                                        ACCENT_BLUE
                                    } else {
                                        BORDER_STRONG
                                    }))
                                    .bg(c(if is_done { ACCENT_GREEN } else { BG_INPUT }))
                                    .cursor_pointer()
                                    .when(!is_done, |d| {
                                        d.hover(|s| s.border_color(c(ACCENT_GREEN)))
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .tooltip(tip(if is_done {
                                        "重新打开"
                                    } else {
                                        "标记已完成"
                                    }))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.todo_drawer.editor_status =
                                            this.todo_drawer.editor_status.toggle_done();
                                        cx.notify();
                                    }))
                                    .when(is_done, |d| {
                                        d.child(icon(IconName::Check, 11.5).text_color(c(CTA_FG)))
                                    })
                                    .when(is_in_progress, |d| {
                                        d.child(
                                            div()
                                                .size(px(6.5))
                                                .rounded_full()
                                                .bg(c(ACCENT_BLUE)),
                                        )
                                    }),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.todo_drawer.editor_title_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .h(px(28.0))
                                        .px_0()
                                        .text_size(text_ui())
                                        .font_weight(gpui::FontWeight::SEMIBOLD),
                                ),
                            )
                            .when_some(title_err.clone(), |row, err| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .h(px(22.0))
                                        .px_2()
                                        .rounded(px(RADIUS_SM))
                                        .bg(c(ACCENT_RED_BG))
                                        .flex()
                                        .items_center()
                                        .text_size(text_micro())
                                        .text_color(c(ACCENT_RED))
                                        .child(err),
                                )
                            }),
                    )
                    .child(
                        icon_action_trigger("modal-close-todo-editor", false)
                            .flex_shrink_0()
                            .tooltip(tip("关闭 (Esc)"))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx)))
                            .child(icon(IconName::X, 14.0)),
                    ),
            )
            .child(
                // Property bar: uniform 26px pills on the left, Edit/Split/Preview switcher on the right
                div()
                    .px_5()
                    .py_2p5()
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
                            .gap_2()
                            .child(status_dropdown)
                            .child(priority_dropdown)
                            .child(project_dropdown),
                    )
                    .child(mode_switcher),
            )
            .child(
                // Spacious borderless Markdown canvas (Edit / Split / Preview)
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .when(editor_mode != MarkdownEditorMode::Preview, |canvas| {
                        canvas.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .px_5()
                                .py_4()
                                .overflow_hidden()
                                .when(editor_mode == MarkdownEditorMode::Split, |left| {
                                    left.border_r_1().border_color(c(BORDER_SUBTLE))
                                })
                                .child(
                                    Textarea::new(&self.todo_drawer.editor_detail_input)
                                        .h(gpui::relative(1.0))
                                        .w_full()
                                        .text_size(text_ui())
                                        .appearance(false)
                                        .bordered(false),
                                ),
                        )
                    })
                    .when(editor_mode != MarkdownEditorMode::Edit, |canvas| {
                        canvas.child(
                            div()
                                .id("todo-editor-preview-scroll")
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .overflow_y_scroll()
                                .child(
                                    div()
                                        .w_full()
                                        .flex_shrink_0()
                                        .px_5()
                                        .py_4()
                                        .child(match preview_view {
                                            Some(tv_state) => div()
                                                .w_full()
                                                .min_w_0()
                                                .flex_shrink_0()
                                                .typo_body()
                                                .text_color(c(TEXT_PROSE))
                                                .child(
                                                    apply_prose_text_view(TextView::new(&tv_state))
                                                        .selectable(true),
                                                )
                                                .into_any_element(),
                                            None => div()
                                                .w_full()
                                                .flex_shrink_0()
                                                .px_4()
                                                .py_5()
                                                .rounded(px(RADIUS_MD))
                                                .bg(c(BG_INPUT))
                                                .border_1()
                                                .border_color(c(BORDER_SUBTLE))
                                                .text_size(text_caption())
                                                .text_color(c(TEXT_MUTED))
                                                .child("暂无详细描述，切回「编辑」或「分屏」即可输入 Markdown 内容。")
                                                .into_any_element(),
                                        }),
                                ),
                        )
                    }),
            )
            .child(
                // Compact inline tags bar (mirrors TodoDetail's tags strip)
                div()
                    .px_5()
                    .py_2()
                    .border_t_1()
                    .border_color(c(BORDER_SUBTLE))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(text_micro())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(c(TEXT_MUTED))
                            .child(icon(IconName::Hash, 11.5).text_color(c(TEXT_MUTED)))
                            .child("标签"),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.todo_drawer.editor_tags_input)
                                .appearance(false)
                                .bordered(false)
                                .h(px(24.0))
                                .px_0()
                                .text_size(text_caption()),
                        ),
                    ),
            )
            .child(
                modal_footer()
                    .justify_between()
                    .gap_3()
                    .child(if general_err.is_some() {
                        inline_error(general_err).into_any_element()
                    } else {
                        div()
                            .text_size(text_micro())
                            .text_color(c(TEXT_MUTED))
                            .child(shortcut_hint)
                            .into_any_element()
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                compact_button("todo-modal-cancel")
                                    .h(px(32.0))
                                    .px_3()
                                    .label("取消")
                                    .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                            )
                            .child(
                                primary_button("todo-modal-submit")
                                    .h(px(32.0))
                                    .px_3p5()
                                    .label(if is_edit { "保存修改" } else { "创建需求" })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_todo_editor(window, cx);
                                    })),
                            ),
                    ),
            )
    }

    pub(super) fn render_todo_detail_modal(
        &self,
        todo_id: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(item) = self.service.get_todo(todo_id) else {
            return modal_shell(ModalSize::Sm.width_px())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(self.render_modal_header("需求详情", None, "modal-close-todo-missing", cx))
                .child(
                    div()
                        .p_5()
                        .text_size(text_caption())
                        .text_color(c(TEXT_MUTED))
                        .child("该需求记录已不存在。"),
                )
                .into_any_element();
        };

        let is_done = item.status == TodoStatus::Done;
        let is_in_progress = item.status == TodoStatus::InProgress;
        let linked_sid = item
            .linked_session_id
            .clone()
            .filter(|sid| self.service.session_record(sid).is_some());
        let (prio_dot, prio_label) = modal_priority_visual(item.priority);
        let proj_name = item
            .project_id
            .as_deref()
            .and_then(|pid| self.service.get_project(pid))
            .map(|p| p.name);

        let id_toggle = item.id.clone();
        let next_status = item.status.toggle_done();
        let id_delete = item.id.clone();
        let id_dispatch = item.id.clone();
        let item_project_id = item.project_id.clone();
        let id_reopen = item.id.clone();
        let item_for_edit = item.clone();

        // Status switcher popover
        let current_status = item.status;
        let id_for_status = item.id.clone();
        let app_for_status = cx.entity().downgrade();
        let status_dropdown = Popover::new("todo-detail-status-popover")
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .trigger(
                detail_pill_trigger("todo-detail-status-trigger")
                    .tooltip("切换需求状态")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(c(TEXT_PRIMARY))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(c(status_dot_color(current_status))),
                            )
                            .child(current_status.label())
                            .child(icon(IconName::ChevronDown, 10.5).text_color(c(TEXT_MUTED))),
                    ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                menu_panel().w(px(140.0)).children(
                    ALL_TODO_STATUSES.into_iter().map(|st| {
                        let selected = st == current_status;
                        let p = pop.clone();
                        let app = app_for_status.clone();
                        let tid = id_for_status.clone();
                        menu_item_row(
                            SharedString::from(format!("todo-detail-st-{st:?}")),
                            selected,
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(c(status_dot_color(st))),
                                )
                                .child(st.label()),
                        )
                        .when(selected, |row| {
                            row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                        })
                        .on_click(move |_, window, cx| {
                            p.update(cx, |s, cx| s.dismiss(window, cx));
                            let _ = app.update(cx, |this, cx| {
                                let _ = this.service.update_todo(
                                    &tid,
                                    TodoPatch {
                                        status: Some(st),
                                        ..Default::default()
                                    },
                                );
                                cx.notify();
                            });
                        })
                    }),
                )
            });

        // Priority switcher popover
        let current_prio = item.priority;
        let id_for_prio = item.id.clone();
        let app_for_prio = cx.entity().downgrade();
        let prio_dropdown = Popover::new("todo-detail-priority-popover")
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .trigger(
                detail_pill_trigger("todo-detail-priority-trigger")
                    .tooltip("修改优先级")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .text_color(c(TEXT_SECONDARY))
                            .child(div().size(px(6.0)).rounded_full().bg(c(prio_dot)))
                            .child(prio_label)
                            .child(icon(IconName::ChevronDown, 10.5).text_color(c(TEXT_MUTED))),
                    ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                menu_panel().w(px(148.0)).children(
                    TodoPriority::ALL.into_iter().map(|prio| {
                        let selected = prio == current_prio;
                        let (dot, label) = modal_priority_visual(prio);
                        let p = pop.clone();
                        let app = app_for_prio.clone();
                        let tid = id_for_prio.clone();
                        menu_item_row(
                            SharedString::from(format!("todo-detail-prio-{prio:?}")),
                            selected,
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().size(px(6.5)).rounded_full().bg(c(dot)))
                                .child(label),
                        )
                        .when(selected, |row| {
                            row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                        })
                        .on_click(move |_, window, cx| {
                            p.update(cx, |s, cx| s.dismiss(window, cx));
                            let _ = app.update(cx, |this, cx| {
                                let _ = this.service.update_todo(
                                    &tid,
                                    TodoPatch {
                                        priority: Some(prio),
                                        ..Default::default()
                                    },
                                );
                                cx.notify();
                            });
                        })
                    }),
                )
            });

        let detail_view = (!item.detail.trim().is_empty()).then(|| {
            self.todo_drawer.detail_md_cache.get_or_update(
                &format!("todo-detail-{}", item.id),
                &item.detail,
                cx,
            )
        });

        let split_dispatch_popover = (!is_done && linked_sid.is_some()).then(|| {
            let trigger = primary_button("todo-detail-dispatch-trigger")
                .h(px(32.0))
                .w(px(28.0))
                .px_0()
                .rounded_none()
                .rounded_r(px(RADIUS_MD))
                .tooltip("改派到其他现存或新建会话")
                .child(icon(IconName::ChevronDown, 12.0).text_color(c(CTA_FG)));
            self.render_todo_dispatch_popover(
                "todo-detail-dispatch-popover",
                Anchor::BottomRight,
                trigger,
                vec![id_dispatch.clone()],
                item_project_id.clone(),
                cx,
            )
        });
        let standalone_dispatch_popover = (!is_done && linked_sid.is_none()).then(|| {
            let trigger = primary_button("todo-detail-dispatch-trigger")
                .h(px(32.0))
                .px_3p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(icon(IconName::Play, 12.0))
                        .child("派发到会话")
                        .child(icon(IconName::ChevronDown, 11.5)),
                );
            self.render_todo_dispatch_popover(
                "todo-detail-dispatch-popover",
                Anchor::BottomRight,
                trigger,
                vec![id_dispatch],
                item_project_id,
                cx,
            )
        });

        let updated_hint = chrono::DateTime::parse_from_rfc3339(&item.updated_at)
            .ok()
            .map(|dt| {
                dt.with_timezone(&chrono::Local)
                    .format("更新于 %Y-%m-%d %H:%M")
                    .to_string()
            });

        modal_shell(ModalSize::Lg.width_px())
            .h(px(TODO_MODAL_HEIGHT))
            .max_h_full()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                // Header: completion checkbox + full title + delete/close triggers
                div()
                    .min_h(px(TODO_MODAL_HEADER_MIN_H))
                    .px_5()
                    .py_3()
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
                            .child(
                                div()
                                    .id("todo-detail-check")
                                    .size(px(17.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(c(if is_done {
                                        ACCENT_GREEN
                                    } else if is_in_progress {
                                        ACCENT_BLUE
                                    } else {
                                        BORDER_STRONG
                                    }))
                                    .bg(c(if is_done { ACCENT_GREEN } else { BG_INPUT }))
                                    .cursor_pointer()
                                    .when(!is_done, |d| {
                                        d.hover(|s| s.border_color(c(ACCENT_GREEN)))
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .tooltip(tip(if is_done {
                                        "重新打开"
                                    } else {
                                        "标记已完成"
                                    }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let _ = this.service.update_todo(
                                            &id_toggle,
                                            TodoPatch {
                                                status: Some(next_status),
                                                ..Default::default()
                                            },
                                        );
                                        cx.notify();
                                    }))
                                    .when(is_done, |d| {
                                        d.child(icon(IconName::Check, 11.5).text_color(c(CTA_FG)))
                                    })
                                    .when(is_in_progress, |d| {
                                        d.child(
                                            div()
                                                .size(px(6.5))
                                                .rounded_full()
                                                .bg(c(ACCENT_BLUE)),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(text_ui())
                                    .line_height(px(22.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(c(if is_done {
                                        TEXT_MUTED
                                    } else {
                                        TEXT_PRIMARY
                                    }))
                                    .when(is_done, |d| d.line_through())
                                    .child(item.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                icon_action_trigger("todo-detail-edit", false)
                                    .tooltip(tip("编辑需求"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_edit_todo_modal(&item_for_edit, window, cx);
                                    }))
                                    .child(icon(IconName::Pencil, 13.5)),
                            )
                            .child(
                                icon_action_trigger("todo-detail-delete", false)
                                    .tooltip(tip("删除需求"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let _ = this.service.delete_todo(&id_delete);
                                        this.close_modal(cx);
                                        this.show_toast("已删除需求", cx);
                                    }))
                                    .child(icon(IconName::Trash, 13.5)),
                            )
                            .child(
                                icon_action_trigger("modal-close-todo-detail", false)
                                    .tooltip(tip("关闭 (Esc)"))
                                    .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx)))
                                    .child(icon(IconName::X, 14.0)),
                            ),
                    ),
            )
            .child(
                // Property bar: uniform-height controls on the left, project context on the right
                div()
                    .px_5()
                    .py_2p5()
                    .border_b_1()
                    .border_color(c(BORDER_SUBTLE))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(status_dropdown)
                            .child(prio_dropdown),
                    )
                    .child(
                        div()
                            .h(px(26.0))
                            .px_2p5()
                            .rounded(px(RADIUS_MD))
                            .bg(c(BG_INPUT))
                            .border_1()
                            .border_color(c(BORDER_SUBTLE))
                            .shadow(control_inset_shadow())
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .text_color(c(TEXT_SECONDARY))
                            .child(
                                icon(
                                    if proj_name.is_some() {
                                        IconName::Folder
                                    } else {
                                        IconName::Globe
                                    },
                                    11.5,
                                )
                                .text_color(c(TEXT_MUTED)),
                            )
                            .child(proj_name.unwrap_or_else(|| "全局待办".to_owned())),
                    ),
            )
            .child(
                // Scrollable reading body: inner flex_shrink_0 wrapper prevents GPUI/Taffy
                // from compressing the Markdown prose card when tags/files are also present.
                div()
                    .id("todo-detail-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .px_5()
                            .py_4()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(match detail_view {
                                Some(tv_state) => div()
                                    .w_full()
                                    .min_w_0()
                                    .flex_shrink_0()
                                    .typo_body()
                                    .text_color(c(TEXT_PROSE))
                                    .child(
                                        apply_prose_text_view(TextView::new(&tv_state))
                                            .selectable(true),
                                    )
                                    .into_any_element(),
                                None => div()
                                    .w_full()
                                    .flex_shrink_0()
                                    .px_4()
                                    .py_5()
                                    .rounded(px(RADIUS_MD))
                                    .bg(c(BG_INPUT))
                                    .border_1()
                                    .border_color(c(BORDER_SUBTLE))
                                    .text_size(text_caption())
                                    .text_color(c(TEXT_MUTED))
                                    .child("暂无详细描述，点击右上角「编辑」可补充背景说明或验收标准。")
                                    .into_any_element(),
                            })
                            .when(!item.tags.is_empty(), |body| {
                                body.child(
                                    div()
                                        .flex_shrink_0()
                                        .pt_3()
                                        .border_t_1()
                                        .border_color(c(BORDER_SUBTLE))
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(text_micro())
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(c(TEXT_MUTED))
                                                .child("标签"),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_wrap()
                                                .gap_1p5()
                                                .children(item.tags.iter().map(|tag| {
                                                    div()
                                                        .h(px(22.0))
                                                        .px_2()
                                                        .rounded(px(RADIUS_SM))
                                                        .bg(c(BG_INPUT))
                                                        .border_1()
                                                        .border_color(c(BORDER_SUBTLE))
                                                        .flex()
                                                        .items_center()
                                                        .text_size(text_micro())
                                                        .text_color(c(TEXT_SECONDARY))
                                                        .child(format!("#{tag}"))
                                                })),
                                        ),
                                )
                            })
                            .when(!item.related_files.is_empty(), |body| {
                                let count = item.related_files.len();
                                let last_idx = count.saturating_sub(1);
                                body.child(
                                    div()
                                        .flex_shrink_0()
                                        .pt_3()
                                        .border_t_1()
                                        .border_color(c(BORDER_SUBTLE))
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .text_size(text_micro())
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(c(TEXT_MUTED))
                                                .child(
                                                    icon(IconName::FileText, 12.0)
                                                        .text_color(c(TEXT_MUTED)),
                                                )
                                                .child(format!("关联文件 ({count})")),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .rounded(px(RADIUS_MD))
                                                .bg(c(BG_CARD))
                                                .border_1()
                                                .border_color(c(BORDER_SUBTLE))
                                                .overflow_hidden()
                                                .flex()
                                                .flex_col()
                                                .children(item.related_files.iter().enumerate().map(
                                                    |(i, path)| {
                                                        let copy_path = path.clone();
                                                        let (dir_part, file_name) =
                                                            split_display_file_path(path);
                                                        let row_group = SharedString::from(format!(
                                                            "todo-detail-file-grp-{i}"
                                                        ));
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "todo-detail-file-{i}"
                                                            )))
                                                            .group(row_group.clone())
                                                            .w_full()
                                                            .h(px(30.0))
                                                            .px_3()
                                                            .when(i < last_idx, |r| {
                                                                r.border_b_1()
                                                                    .border_color(c(BORDER_SUBTLE))
                                                            })
                                                            .cursor_pointer()
                                                            .hover(|s| s.bg(c(BG_HOVER)))
                                                            .tooltip(tip("点击复制完整文件路径"))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    cx.write_to_clipboard(
                                                                        ClipboardItem::new_string(
                                                                            copy_path.clone(),
                                                                        ),
                                                                    );
                                                                    this.show_toast(
                                                                        "已复制文件路径",
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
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
                                                                    .gap_2()
                                                                    .child(
                                                                        icon(
                                                                            IconName::FileText,
                                                                            12.0,
                                                                        )
                                                                        .flex_shrink_0()
                                                                        .text_color(c(TEXT_MUTED)),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .flex_shrink_0()
                                                                            .font_family(
                                                                                "JetBrains Mono",
                                                                            )
                                                                            .text_size(text_micro())
                                                                            .font_weight(
                                                                                gpui::FontWeight::MEDIUM,
                                                                            )
                                                                            .text_color(c(
                                                                                TEXT_PRIMARY,
                                                                            ))
                                                                            .child(file_name),
                                                                    )
                                                                    .when(!dir_part.is_empty(), |r| {
                                                                        r.child(
                                                                            div()
                                                                                .min_w_0()
                                                                                .truncate()
                                                                                .font_family(
                                                                                    "JetBrains Mono",
                                                                                )
                                                                                .text_size(
                                                                                    text_micro(),
                                                                                )
                                                                                .text_color(c(
                                                                                    TEXT_MUTED,
                                                                                ))
                                                                                .child(dir_part),
                                                                        )
                                                                    }),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .opacity(0.0)
                                                                    .group_hover(row_group, |s| {
                                                                        s.opacity(1.0)
                                                                    })
                                                                    .child(
                                                                        icon(IconName::Copy, 12.0)
                                                                            .text_color(c(
                                                                                TEXT_MUTED,
                                                                            )),
                                                                    ),
                                                            )
                                                    },
                                                )),
                                        ),
                                )
                            }),
                    ),
            )
            .child(
                modal_footer()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(text_micro())
                            .text_color(c(TEXT_MUTED))
                            .when_some(updated_hint, |row, hint| row.child(hint))
                            .when_some(item.source_session_id.clone(), |row, src_sid| {
                                row.child(div().child("·")).child(
                                    div()
                                        .id("todo-detail-source-session")
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_color(c(TEXT_SECONDARY))
                                        .hover(|s| s.text_color(c(TEXT_PRIMARY)))
                                        .tooltip(tip("跳转到该需求来源对话"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.close_modal(cx);
                                            this.jump_to_todo_session(src_sid.clone(), window, cx);
                                        }))
                                        .child("查看原对话")
                                        .child(icon(IconName::ArrowUpRight, 11.5)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(linked_sid, |row, sid| {
                                row.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .rounded(px(RADIUS_MD))
                                        .overflow_hidden()
                                        .child(
                                            primary_button("todo-detail-enter-linked")
                                                .h(px(32.0))
                                                .pl_3p5()
                                                .pr_2p5()
                                                .rounded_none()
                                                .rounded_l(px(RADIUS_MD))
                                                .when(is_done, |b| b.rounded_r(px(RADIUS_MD)))
                                                .icon(IconName::ArrowUpRight)
                                                .label("进入实现会话")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.close_modal(cx);
                                                    this.jump_to_todo_session(
                                                        sid.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .when_some(split_dispatch_popover, |split, pop| {
                                            split
                                                .child(
                                                    div()
                                                        .h(px(32.0))
                                                        .bg(c(CTA_BG))
                                                        .flex()
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .w(px(1.0))
                                                                .h(px(16.0))
                                                                .bg(c(CTA_FG))
                                                                .opacity(0.22),
                                                        ),
                                                )
                                                .child(pop)
                                        }),
                                )
                            })
                            .when_some(standalone_dispatch_popover, |row, pop| row.child(pop))
                            .when(is_done, |row| {
                                row.child(
                                    compact_button("todo-detail-reopen")
                                        .h(px(32.0))
                                        .px_3()
                                        .label("重新打开")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let _ = this.service.update_todo(
                                                &id_reopen,
                                                TodoPatch {
                                                    status: Some(TodoStatus::Backlog),
                                                    ..Default::default()
                                                },
                                            );
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}
