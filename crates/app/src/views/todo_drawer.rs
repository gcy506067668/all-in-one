//! Global right-side docked To-Do / backlog pool drawer (`需求池`).
//!
//! Shares the right-side floating island slot with the Bot drawer so users can capture,
//! inspect, edit, or kick off implementation sessions from any domain without cluttering
//! the top navigation bar. Automatically reflects items created by Agents via the scoped
//! `aio_todo_*` MCP tools.

use std::sync::Arc;

use aio_workbench::{
    NewTodoInput, SessionWorkdirSpec, TodoItem, TodoPatch, TodoPriority, TodoStatus,
    build_todo_session_prompt, is_internal_project_id,
};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Sizable,
    input::{Input, InputState, Textarea, TextareaState},
};

use crate::app_view::{AioApp, DomainTab, ResizeTarget};
use crate::theme::*;
use crate::ui::{
    BadgeTone, badge, control_inset_shadow, icon_action_trigger, segmented_item, segmented_track,
    subtle_chip, surface_shadow,
};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum TodoDrawerScope {
    #[default]
    CurrentProject,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum TodoStatusFilter {
    #[default]
    Open,
    All,
    Done,
    Archived,
}

impl TodoStatusFilter {
    const ALL: [Self; 4] = [Self::Open, Self::All, Self::Done, Self::Archived];

    fn label(self) -> &'static str {
        match self {
            Self::Open => "未完成",
            Self::All => "全部",
            Self::Done => "已完成",
            Self::Archived => "已搁置",
        }
    }

    fn matches(self, status: TodoStatus) -> bool {
        match self {
            Self::Open => status.is_open(),
            Self::All => true,
            Self::Done => status == TodoStatus::Done,
            Self::Archived => status == TodoStatus::Archived,
        }
    }
}

pub struct TodoDrawerState {
    pub open: bool,
    pub scope: TodoDrawerScope,
    pub filter: TodoStatusFilter,
    pub draft_priority: TodoPriority,
    pub expanded_id: Option<String>,
    pub editing_id: Option<String>,
    pub edit_priority: TodoPriority,
    pub quick_input: Entity<InputState>,
    pub edit_title_input: Entity<InputState>,
    pub edit_detail_input: Entity<TextareaState>,
}

impl TodoDrawerState {
    pub fn new(window: &mut Window, cx: &mut Context<AioApp>) -> Self {
        let quick_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入需求或待办标题，Enter 快速添加…")
        });
        let edit_title_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("待办标题"));
        let edit_detail_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 6)
                .placeholder("背景说明、方案要点或验收标准（可选）")
        });
        Self {
            open: false,
            scope: TodoDrawerScope::CurrentProject,
            filter: TodoStatusFilter::Open,
            draft_priority: TodoPriority::Medium,
            expanded_id: None,
            editing_id: None,
            edit_priority: TodoPriority::Medium,
            quick_input,
            edit_title_input,
            edit_detail_input,
        }
    }
}

impl AioApp {
    fn active_non_internal_project_id(&self) -> Option<String> {
        self.selected_project_id
            .as_deref()
            .filter(|pid| !is_internal_project_id(pid))
            .map(ToOwned::to_owned)
    }

    pub fn toggle_todo_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.todo_drawer.open = !self.todo_drawer.open;
        if self.todo_drawer.open {
            if self.bot_dock_open {
                self.close_bot_dock(cx);
            }
            if self.active_non_internal_project_id().is_none() {
                self.todo_drawer.scope = TodoDrawerScope::All;
            }
            self.todo_drawer.quick_input.update(cx, |st, cx| {
                st.focus(window, cx);
            });
        } else {
            self.todo_drawer.editing_id = None;
        }
        cx.notify();
    }

    pub fn close_todo_drawer(&mut self, cx: &mut Context<Self>) {
        if self.todo_drawer.open {
            self.todo_drawer.open = false;
            self.todo_drawer.editing_id = None;
            cx.notify();
        }
    }

    pub fn submit_quick_todo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self
            .todo_drawer
            .quick_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if title.is_empty() {
            return;
        }
        let project_id = match self.todo_drawer.scope {
            TodoDrawerScope::CurrentProject => self.active_non_internal_project_id(),
            TodoDrawerScope::All => None,
        };
        let source_session_id = self.selected_session_id.clone();
        let priority = self.todo_drawer.draft_priority;
        match self.service.create_todo(NewTodoInput {
            project_id,
            title,
            detail: String::new(),
            priority,
            tags: Vec::new(),
            source_session_id,
            related_files: Vec::new(),
        }) {
            Ok(_) => {
                self.todo_drawer.quick_input.update(cx, |st, cx| {
                    st.set_value("", window, cx);
                });
                if !self.todo_drawer.filter.matches(TodoStatus::Backlog) {
                    self.todo_drawer.filter = TodoStatusFilter::Open;
                }
                cx.notify();
            }
            Err(err) => {
                self.show_toast(format!("添加待办失败：{err}"), cx);
            }
        }
    }

    fn begin_edit_todo(&mut self, item: &TodoItem, window: &mut Window, cx: &mut Context<Self>) {
        self.todo_drawer.editing_id = Some(item.id.clone());
        self.todo_drawer.expanded_id = Some(item.id.clone());
        self.todo_drawer.edit_priority = item.priority;
        let title = item.title.clone();
        let detail = item.detail.clone();
        self.todo_drawer.edit_title_input.update(cx, |st, cx| {
            st.set_value(title, window, cx);
            st.focus(window, cx);
        });
        self.todo_drawer.edit_detail_input.update(cx, |st, cx| {
            st.set_value(detail, window, cx);
        });
        cx.notify();
    }

    pub fn save_edit_todo(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.todo_drawer.editing_id.clone() else {
            return;
        };
        let title = self
            .todo_drawer
            .edit_title_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if title.is_empty() {
            self.show_toast("待办标题不能为空", cx);
            return;
        }
        let detail = self
            .todo_drawer
            .edit_detail_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let priority = self.todo_drawer.edit_priority;
        match self.service.update_todo(
            &id,
            TodoPatch {
                title: Some(title),
                detail: Some(detail),
                priority: Some(priority),
                ..Default::default()
            },
        ) {
            Ok(_) => {
                self.todo_drawer.editing_id = None;
                self.show_toast("已更新待办", cx);
                cx.notify();
            }
            Err(err) => {
                self.show_toast(format!("保存待办失败：{err}"), cx);
            }
        }
    }

    fn jump_to_todo_session(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rec) = self.service.session_record(&session_id) else {
            self.show_toast("关联会话已不存在", cx);
            return;
        };
        self.select_domain(DomainTab::Agent, window, cx);
        if !is_internal_project_id(&rec.project_id) {
            self.selected_project_id = Some(rec.project_id.clone());
            self.expanded_projects.insert(rec.project_id);
        }
        self.select_session(rec.id, cx);
        cx.notify();
    }

    /// Creates a new Agent session pre-filled with the To-Do item's structured context,
    /// links `linked_session_id`, and transitions the item to `InProgress`.
    fn start_todo_in_session(
        &mut self,
        todo_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.service.get_todo(&todo_id) else {
            self.show_toast("待办已不存在", cx);
            return;
        };
        if let Some(linked_sid) = item.linked_session_id.clone()
            && self.service.session_record(&linked_sid).is_some()
        {
            self.jump_to_todo_session(linked_sid, window, cx);
            return;
        }
        let project_id = item
            .project_id
            .clone()
            .filter(|pid| self.service.get_project(pid).is_some())
            .or_else(|| self.active_non_internal_project_id())
            .or_else(|| self.service.list_projects().into_iter().next().map(|p| p.id));
        let Some(project_id) = project_id else {
            self.show_toast("请先添加一个项目目录再开始实现", cx);
            self.open_add_project_modal(window, cx);
            return;
        };
        if self.creating_session {
            return;
        }
        self.creating_session = true;
        cx.notify();

        let svc = Arc::clone(&self.service);
        let kind = self.session_agent;
        let title = Some(item.title.clone());
        let prefill_prompt = build_todo_session_prompt(&item);
        cx.spawn_in(window, async move |this, cx| {
            let rt = svc.runtime().clone();
            let pid_inner = project_id.clone();
            let handle = rt.spawn(async move {
                let rec = svc
                    .create_session_in_workdir(
                        &pid_inner,
                        kind,
                        title,
                        SessionWorkdirSpec::ProjectRoot,
                    )
                    .await?;
                let sid = rec.id.clone();
                let svc_conn = Arc::clone(&svc);
                svc.runtime().spawn(async move {
                    let _ = svc_conn.ensure_connected(&sid).await;
                });
                Ok::<_, anyhow::Error>(rec)
            });
            let outcome = handle.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.creating_session = false;
                match outcome {
                    Ok(Ok(rec)) => {
                        let _ = app.service.update_todo(
                            &todo_id,
                            TodoPatch {
                                status: Some(TodoStatus::InProgress),
                                linked_session_id: Some(Some(rec.id.clone())),
                                project_id: Some(Some(project_id.clone())),
                                ..Default::default()
                            },
                        );
                        if app.domain == DomainTab::Ssh {
                            app.hosts.update(cx, |v, _| v.on_leave_domain());
                        }
                        app.domain = DomainTab::Agent;
                        app.selected_project_id = Some(project_id.clone());
                        app.expanded_projects.insert(project_id);
                        app.close_terminal_dock(cx);
                        app.set_selected_session_id(Some(rec.id), cx);
                        app.main_slot.input.update(cx, |st, cx| {
                            st.set_value(prefill_prompt, window, cx);
                            st.focus(window, cx);
                        });
                        app.refresh_current_agent(false);
                        app.save_ui_prefs();
                        app.refresh_changed_files(cx);
                        app.show_toast("已创建实现会话并预填待办上下文，按 Enter 即可发送", cx);
                    }
                    Ok(Err(err)) => {
                        app.show_toast(format!("创建实现会话失败：{err}"), cx);
                    }
                    Err(err) => {
                        app.show_toast(format!("创建实现会话异常：{err}"), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn render_todo_drawer(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let active_project_id = self.active_non_internal_project_id();
        let active_project_name = active_project_id
            .as_deref()
            .and_then(|pid| self.service.get_project(pid))
            .map(|p| p.name);
        let project_filter = match self.todo_drawer.scope {
            TodoDrawerScope::CurrentProject => active_project_id.as_deref(),
            TodoDrawerScope::All => None,
        };
        let all_in_scope = self.service.list_todos(project_filter);
        let open_in_scope = all_in_scope.iter().filter(|i| i.status.is_open()).count();
        let items: Vec<TodoItem> = all_in_scope
            .into_iter()
            .filter(|i| self.todo_drawer.filter.matches(i.status))
            .collect();

        let mcp_enabled = self.service.agent_settings().todo_mcp_enabled;
        let resizing_this = self.resizing == Some(ResizeTarget::BotDock);

        let header = div()
            .h(px(SUBBAR_HEIGHT))
            .px_3p5()
            .flex_shrink_0()
            .border_b_1()
            .border_color(c(BORDER_SUBTLE))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(icon(IconName::Inbox, 14.0).text_color(c(ACCENT_BLUE)))
                    .child(
                        div()
                            .text_size(text_caption())
                            .line_height(lh_caption())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(TEXT_PRIMARY))
                            .whitespace_nowrap()
                            .child("需求池"),
                    )
                    .child(
                        subtle_chip()
                            .h(px(20.0))
                            .px_1p5()
                            .text_size(text_micro())
                            .child(format!("{open_in_scope} 待办")),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .when(active_project_id.is_some(), |row| {
                        row.child(
                            segmented_track()
                                .child(
                                    segmented_item(
                                        "todo-scope-project",
                                        self.todo_drawer.scope == TodoDrawerScope::CurrentProject,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.todo_drawer.scope = TodoDrawerScope::CurrentProject;
                                        cx.notify();
                                    }))
                                    .child(
                                        active_project_name
                                            .clone()
                                            .unwrap_or_else(|| "当前项目".to_owned()),
                                    ),
                                )
                                .child(
                                    segmented_item(
                                        "todo-scope-all",
                                        self.todo_drawer.scope == TodoDrawerScope::All,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.todo_drawer.scope = TodoDrawerScope::All;
                                        cx.notify();
                                    }))
                                    .child("全部"),
                                ),
                        )
                    })
                    .child(
                        icon_action_trigger("todo-drawer-close", false)
                            .tooltip(tip("收起需求池"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_todo_drawer(cx);
                            }))
                            .child(icon(IconName::X, 14.0)),
                    ),
            );

        let draft_prio = self.todo_drawer.draft_priority;
        let (prio_dot, prio_label) = priority_visual(draft_prio);
        let quick_add = div()
            .px_3p5()
            .py_2p5()
            .flex_shrink_0()
            .border_b_1()
            .border_color(c(BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.todo_drawer.quick_input).small()),
                    )
                    .child(
                        div()
                            .id("todo-draft-priority")
                            .h(px(28.0))
                            .px_2()
                            .rounded(px(RADIUS_MD))
                            .bg(c(BG_INPUT))
                            .border_1()
                            .border_color(c(BORDER_SUBTLE))
                            .shadow(control_inset_shadow())
                            .cursor_pointer()
                            .hover(|s| s.border_color(c(BORDER_STRONG)))
                            .flex()
                            .items_center()
                            .gap_1()
                            .tooltip(tip("点击切换新待办优先级"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.todo_drawer.draft_priority =
                                    this.todo_drawer.draft_priority.cycle_next();
                                cx.notify();
                            }))
                            .child(div().size(px(6.0)).rounded_full().bg(c(prio_dot)))
                            .child(
                                div()
                                    .text_size(text_micro())
                                    .text_color(c(TEXT_SECONDARY))
                                    .child(prio_label),
                            ),
                    )
                    .child(
                        compact_primary_button("todo-quick-submit")
                            .px_2p5()
                            .icon(IconName::Plus)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_quick_todo(window, cx);
                            })),
                    ),
            )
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
                            .gap_1()
                            .children(TodoStatusFilter::ALL.into_iter().map(|f| {
                                let active = self.todo_drawer.filter == f;
                                div()
                                    .id(SharedString::from(format!("todo-filter-{f:?}")))
                                    .h(px(22.0))
                                    .px_2()
                                    .rounded(px(RADIUS_SM))
                                    .cursor_pointer()
                                    .bg(if active {
                                        c(BG_ACTIVE)
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .when(!active, |d| d.hover(|s| s.bg(c(BG_HOVER))))
                                    .flex()
                                    .items_center()
                                    .text_size(text_micro())
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(c(if active {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_MUTED
                                    }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.todo_drawer.filter = f;
                                        cx.notify();
                                    }))
                                    .child(f.label())
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(text_micro())
                            .text_color(c(TEXT_MUTED))
                            .child(
                                div()
                                    .size(px(5.5))
                                    .rounded_full()
                                    .bg(c(if mcp_enabled {
                                        ACCENT_GREEN
                                    } else {
                                        TEXT_MUTED
                                    })),
                            )
                            .child(if mcp_enabled {
                                "对话 MCP 已启用"
                            } else {
                                "对话 MCP 已关"
                            }),
                    ),
            );

        let body = if items.is_empty() {
            div()
                .flex_1()
                .min_h_0()
                .px_5()
                .py_10()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .size(px(36.0))
                        .rounded(px(RADIUS_LG))
                        .bg(c(BG_CARD))
                        .border_1()
                        .border_color(c(BORDER_SUBTLE))
                        .shadow(control_inset_shadow())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(IconName::Inbox, 17.0).text_color(c(TEXT_MUTED))),
                )
                .child(
                    div()
                        .text_size(text_caption())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c(TEXT_SECONDARY))
                        .child("暂无匹配的待办事项"),
                )
                .child(
                    div()
                        .text_center()
                        .text_size(text_micro())
                        .text_color(c(TEXT_MUTED))
                        .child(if mcp_enabled {
                            "可在上方直接输入，或在对话中让智能体帮你记录到需求池"
                        } else {
                            "可在上方直接输入，或在「设置 → 智能体」开启对话 MCP 自动录入"
                        }),
                )
                .into_any_element()
        } else {
            let show_project_badge = self.todo_drawer.scope == TodoDrawerScope::All;
            div()
                .id("todo-drawer-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .children(items.into_iter().map(|item| {
                    self.render_todo_card(item, show_project_badge, cx)
                }))
                .into_any_element()
        };

        div()
            .id("global-todo-drawer-panel")
            .relative()
            .w(px(width + 12.0))
            .h_full()
            .pr_3()
            .pb_3()
            .flex_shrink_0()
            .child(
                crate::ui::island_frame(BG_CANVAS)
                    .size_full()
                    .when(resizing_this, |d| d.border_color(c(BORDER_STRONG)))
                    .child(header)
                    .child(quick_add)
                    .child(body),
            )
            .child(
                div()
                    .id("todo-drawer-resize-handle")
                    .group("todo-drawer-seam")
                    .absolute()
                    .left(px(-10.0))
                    .top_0()
                    .bottom(px(12.0))
                    .w(px(8.0))
                    .cursor_col_resize()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.resizing = Some(ResizeTarget::BotDock);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(3.0))
                            .h(px(40.0))
                            .rounded_full()
                            .bg(c(if resizing_this {
                                ACCENT_BLUE
                            } else {
                                BORDER_STRONG
                            }))
                            .when(!resizing_this, |d| {
                                d.opacity(0.0).group_hover("todo-drawer-seam", |s| s.opacity(0.85))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_todo_card(
        &self,
        item: TodoItem,
        show_project_badge: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_done = item.status == TodoStatus::Done;
        let is_expanded = self.todo_drawer.expanded_id.as_deref() == Some(item.id.as_str());
        let is_editing = self.todo_drawer.editing_id.as_deref() == Some(item.id.as_str());
        let (prio_col, prio_label) = priority_visual(item.priority);
        let proj_name = if show_project_badge {
            item.project_id
                .as_deref()
                .and_then(|pid| self.service.get_project(pid))
                .map(|p| p.name)
        } else {
            None
        };
        let status_tone = match item.status {
            TodoStatus::Backlog => BadgeTone::Neutral,
            TodoStatus::InProgress => BadgeTone::Blue,
            TodoStatus::Done => BadgeTone::Green,
            TodoStatus::Archived => BadgeTone::Neutral,
        };

        let id_toggle = item.id.clone();
        let next_status = item.status.toggle_done();
        let id_expand = item.id.clone();
        let id_start = item.id.clone();
        let id_delete = item.id.clone();
        let item_for_edit = item.clone();

        if is_editing {
            let (ep_col, ep_label) = priority_visual(self.todo_drawer.edit_priority);
            return div()
                .id(SharedString::from(format!("todo-edit-{}", item.id)))
                .w_full()
                .p_3()
                .rounded(px(RADIUS_LG))
                .bg(c(BG_CARD))
                .border_1()
                .border_color(c(BORDER_STRONG))
                .shadow(surface_shadow())
                .flex()
                .flex_col()
                .gap_2()
                .child(Input::new(&self.todo_drawer.edit_title_input).small())
                .child(Textarea::new(&self.todo_drawer.edit_detail_input).small())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .id("todo-edit-priority")
                                .h(px(24.0))
                                .px_2()
                                .rounded(px(RADIUS_SM))
                                .bg(c(BG_INPUT))
                                .border_1()
                                .border_color(c(BORDER_SUBTLE))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap_1()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.todo_drawer.edit_priority =
                                        this.todo_drawer.edit_priority.cycle_next();
                                    cx.notify();
                                }))
                                .child(div().size(px(6.0)).rounded_full().bg(c(ep_col)))
                                .child(
                                    div()
                                        .text_size(text_micro())
                                        .text_color(c(TEXT_SECONDARY))
                                        .child(format!("优先级：{ep_label}")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    compact_ghost_button("todo-edit-cancel")
                                        .label("取消")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.todo_drawer.editing_id = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    compact_primary_button("todo-edit-save")
                                        .px_2p5()
                                        .label("保存")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_edit_todo(cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element();
        }

        let has_extra = !item.detail.is_empty()
            || !item.related_files.is_empty()
            || item.source_session_id.is_some()
            || item.linked_session_id.is_some();

        div()
            .id(SharedString::from(format!("todo-card-{}", item.id)))
            .w_full()
            .px_3()
            .py_2p5()
            .rounded(px(RADIUS_LG))
            .bg(c(BG_CARD))
            .border_1()
            .border_color(c(if is_expanded {
                BORDER_STRONG
            } else {
                BORDER_SUBTLE
            }))
            .shadow(surface_shadow())
            .hover(|s| s.border_color(c(BORDER_STRONG)))
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .id(SharedString::from(format!("todo-check-{}", item.id)))
                            .mt(px(2.0))
                            .size(px(16.0))
                            .flex_shrink_0()
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(c(if is_done {
                                ACCENT_GREEN
                            } else {
                                BORDER_STRONG
                            }))
                            .bg(c(if is_done { ACCENT_GREEN } else { BG_INPUT }))
                            .cursor_pointer()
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
                                d.child(icon(IconName::Check, 11.0).text_color(c(CTA_FG)))
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("todo-body-{}", item.id)))
                            .flex_1()
                            .min_w_0()
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.todo_drawer.expanded_id.as_deref()
                                    == Some(id_expand.as_str())
                                {
                                    this.todo_drawer.expanded_id = None;
                                } else {
                                    this.todo_drawer.expanded_id = Some(id_expand.clone());
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(text_caption())
                                    .line_height(lh_caption())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(if is_done {
                                        TEXT_MUTED
                                    } else {
                                        TEXT_PRIMARY
                                    }))
                                    .when(is_done, |d| d.line_through())
                                    .child(item.title.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(badge(item.status.label(), status_tone))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .text_size(text_micro())
                                            .text_color(c(TEXT_MUTED))
                                            .child(
                                                div().size(px(5.5)).rounded_full().bg(c(prio_col)),
                                            )
                                            .child(prio_label),
                                    )
                                    .when_some(proj_name, |row, pname| {
                                        row.child(
                                            subtle_chip()
                                                .h(px(18.0))
                                                .px_1p5()
                                                .text_size(text_micro())
                                                .child(pname),
                                        )
                                    })
                                    .children(item.tags.iter().take(3).map(|tag| {
                                        subtle_chip()
                                            .h(px(18.0))
                                            .px_1p5()
                                            .text_size(text_micro())
                                            .child(format!("#{tag}"))
                                    })),
                            ),
                    ),
            )
            .when(is_expanded, |card| {
                card.when(!item.detail.is_empty(), |c_div| {
                    c_div.child(
                        div()
                            .pl(px(24.0))
                            .text_size(text_micro())
                            .line_height(px(17.0))
                            .text_color(c(TEXT_SECONDARY))
                            .child(item.detail.clone()),
                    )
                })
                .when(!item.related_files.is_empty(), |c_div| {
                    c_div.child(
                        div()
                            .pl(px(24.0))
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(item.related_files.iter().map(|f| {
                                subtle_chip()
                                    .h(px(18.0))
                                    .px_1p5()
                                    .text_size(text_micro())
                                    .child(f.clone())
                            })),
                    )
                })
                .child(
                    div()
                        .pl(px(24.0))
                        .pt_1()
                        .border_t_1()
                        .border_color(c(BORDER_SUBTLE))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(!is_done, |row| {
                                    let has_linked = item.linked_session_id.is_some();
                                    row.child(
                                        compact_button(SharedString::from(format!(
                                            "todo-start-{}",
                                            item.id
                                        )))
                                        .icon(if has_linked {
                                            IconName::ArrowUpRight
                                        } else {
                                            IconName::Play
                                        })
                                        .label(if has_linked {
                                            "进入会话"
                                        } else {
                                            "开始实现"
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.start_todo_in_session(
                                                id_start.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                    )
                                })
                                .when_some(item.source_session_id.clone(), |row, src_sid| {
                                    row.child(
                                        compact_ghost_button(SharedString::from(format!(
                                            "todo-src-{}",
                                            item.id
                                        )))
                                        .label("原对话")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.jump_to_todo_session(src_sid.clone(), window, cx);
                                        })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    icon_action_trigger(
                                        SharedString::from(format!("todo-edit-btn-{}", item.id)),
                                        false,
                                    )
                                    .tooltip(tip("编辑待办"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.begin_edit_todo(&item_for_edit, window, cx);
                                    }))
                                    .child(icon(IconName::Pencil, 12.5)),
                                )
                                .child(
                                    icon_action_trigger(
                                        SharedString::from(format!("todo-del-btn-{}", item.id)),
                                        false,
                                    )
                                    .tooltip(tip("删除待办"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let _ = this.service.delete_todo(&id_delete);
                                        cx.notify();
                                    }))
                                    .child(icon(IconName::Trash, 12.5)),
                                ),
                        ),
                )
            })
            .when(!is_expanded && !has_extra && !is_done, |card| {
                // Keep collapsed items ultra-clean; expanding reveals actions & details.
                card
            })
            .into_any_element()
    }
}

fn priority_visual(priority: TodoPriority) -> (u32, &'static str) {
    match priority {
        TodoPriority::High => (ACCENT_RED, "高"),
        TodoPriority::Medium => (ACCENT_AMBER, "中"),
        TodoPriority::Low => (TEXT_MUTED, "低"),
    }
}
