use aio_workbench::TodoPriority;
use gpui::{
    Anchor, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants as _},
    popover::Popover,
};

use super::{
    field_label, field_label_with_error, form_input, form_textarea, inline_error, modal_footer,
    modal_shell,
};
use crate::app_view::{AioApp, ModalErrorField};
use crate::theme::{
    ACCENT_AMBER, ACCENT_BLUE, ACCENT_RED, BG_INPUT, BG_PANEL, BORDER_SUBTLE, IconName, ModalSize,
    RADIUS_LG, RADIUS_MD, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, c, compact_button, icon,
    primary_button, text_caption, text_micro, text_ui, tip,
};
use crate::ui::{
    control_inset_shadow, icon_action_trigger, icon_badge_box, menu_divider, menu_item_row,
    menu_panel,
};

fn modal_priority_visual(priority: TodoPriority) -> (u32, &'static str) {
    match priority {
        TodoPriority::High => (ACCENT_RED, "高优先级"),
        TodoPriority::Medium => (ACCENT_AMBER, "中优先级"),
        TodoPriority::Low => (TEXT_MUTED, "低优先级"),
    }
}

fn modal_dropdown_trigger(id: &'static str) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .w_full()
        .h(px(34.0))
        .px_2p5()
        .rounded(px(RADIUS_MD))
        .bg(c(BG_INPUT))
        .border_1()
        .border_color(c(BORDER_SUBTLE))
        .shadow(control_inset_shadow())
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
            .unwrap_or_else(|| "全局待办（不归属具体项目）".to_owned());
        let selected_priority = self.todo_drawer.editor_priority;
        let (prio_dot, prio_label) = modal_priority_visual(selected_priority);

        let app_for_proj = cx.entity().downgrade();
        let current_proj = selected_project_id.clone();
        let projects_for_menu = projects.clone();
        let project_dropdown = Popover::new("todo-modal-project-popover")
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .trigger(
                modal_dropdown_trigger("todo-modal-project-trigger").child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_size(text_ui())
                        .text_color(c(if selected_project_id.is_some() {
                            TEXT_PRIMARY
                        } else {
                            TEXT_SECONDARY
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    icon(
                                        if selected_project_id.is_some() {
                                            IconName::Folder
                                        } else {
                                            IconName::Globe
                                        },
                                        13.0,
                                    )
                                    .flex_shrink_0()
                                    .text_color(c(TEXT_MUTED)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .child(selected_project_label),
                                ),
                        )
                        .child(
                            icon(IconName::ChevronDown, 12.0)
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
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .child(label),
                        )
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
                    .w(px(300.0))
                    .child(make_row(
                        "todo-modal-proj-global".into(),
                        "全局待办（不归属具体项目）".to_owned(),
                        None,
                    ))
                    .when(!projects_for_menu.is_empty(), |panel| {
                        panel.child(menu_divider()).children(
                            projects_for_menu.iter().enumerate().map(|(i, proj)| {
                                make_row(
                                    SharedString::from(format!("todo-modal-proj-{i}")),
                                    proj.name.clone(),
                                    Some(proj.id.clone()),
                                )
                            }),
                        )
                    })
            });

        let app_for_prio = cx.entity().downgrade();
        let priority_dropdown = Popover::new("todo-modal-priority-popover")
            .anchor(Anchor::TopRight)
            .appearance(false)
            .trigger(
                modal_dropdown_trigger("todo-modal-priority-trigger").child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_size(text_ui())
                        .text_color(c(TEXT_PRIMARY))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().size(px(6.5)).rounded_full().bg(c(prio_dot)))
                                .child(prio_label),
                        )
                        .child(
                            icon(IconName::ChevronDown, 12.0)
                                .flex_shrink_0()
                                .text_color(c(TEXT_MUTED)),
                        ),
                ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                menu_panel().w(px(164.0)).children(
                    TodoPriority::ALL.into_iter().map(|prio| {
                        let selected = prio == selected_priority;
                        let (dot, label) = modal_priority_visual(prio);
                        let p = pop.clone();
                        let app = app_for_prio.clone();
                        menu_item_row(
                            SharedString::from(format!("todo-modal-prio-{prio:?}")),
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
                            p.update(cx, |st, cx| st.dismiss(window, cx));
                            let _ = app.update(cx, |this, cx| {
                                this.todo_drawer.editor_priority = prio;
                                cx.notify();
                            });
                        })
                    }),
                )
            });

        let shortcut_hint = if cfg!(target_os = "macos") {
            "⌘Enter 快速保存"
        } else {
            "Ctrl+Enter 快速保存"
        };

        modal_shell(ModalSize::Md.width_px())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(52.0))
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
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(icon_badge_box(28.0, IconName::Inbox, 14.0, ACCENT_BLUE))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(text_ui())
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(c(TEXT_PRIMARY))
                                    .child(if is_edit { "编辑需求" } else { "新建需求" }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(text_caption())
                                    .text_color(c(TEXT_MUTED))
                                    .child("保存到需求池，可随时一键派发给智能体执行"),
                            ),
                    )
                    .child(
                        icon_action_trigger("modal-close-todo-editor", false)
                            .tooltip(tip("关闭 (Esc)"))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx)))
                            .child(icon(IconName::X, 14.0)),
                    ),
            )
            .child(
                div()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(field_label_with_error(
                                "需求标题",
                                None,
                                true,
                                title_err.clone(),
                            ))
                            .child(form_input(
                                &self.todo_drawer.editor_title_input,
                                title_err.is_some(),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(field_label("需求描述", Some("可选"), false))
                            .child(form_textarea(
                                &self.todo_drawer.editor_detail_input,
                                148.0,
                                false,
                                false,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(field_label("所属项目", None, false))
                                    .child(project_dropdown),
                            )
                            .child(
                                div()
                                    .w(px(164.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(field_label("优先级", None, false))
                                    .child(priority_dropdown),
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
}
