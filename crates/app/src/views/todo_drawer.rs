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
    Anchor, AnyElement, AppContext, Context, Entity, Focusable, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputState, Textarea, TextareaState},
    popover::Popover,
};

use crate::app_view::{AioApp, DomainTab, ResizeTarget};
use crate::theme::*;
use crate::ui::{
    BadgeTone, badge, control_inset_shadow, icon_action_trigger, menu_divider, menu_item_row,
    menu_panel, subtle_chip, surface_shadow,
};

#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub enum TodoDrawerScope {
    #[default]
    All,
    GlobalOnly,
    Project(String),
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
    pub priority_filter: Option<TodoPriority>,
    pub draft_priority: TodoPriority,
    pub expanded_id: Option<String>,
    pub editing_id: Option<String>,
    pub edit_priority: TodoPriority,
    pub quick_input: Entity<InputState>,
    pub edit_title_input: Entity<InputState>,
    pub edit_detail_input: Entity<TextareaState>,
}

impl TodoDrawerState {
    pub fn has_input_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        self.quick_input.read(cx).focus_handle(cx).is_focused(window)
            || self
                .edit_title_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .edit_detail_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }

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
            scope: TodoDrawerScope::All,
            filter: TodoStatusFilter::Open,
            priority_filter: None,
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
            if let TodoDrawerScope::Project(pid) = &self.todo_drawer.scope
                && self.service.get_project(pid).is_none()
            {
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
        let project_id = match &self.todo_drawer.scope {
            TodoDrawerScope::Project(pid) => Some(pid.clone()),
            TodoDrawerScope::GlobalOnly => None,
            TodoDrawerScope::All => self.active_non_internal_project_id(),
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
                    st.focus(window, cx);
                });
                if !self.todo_drawer.filter.matches(TodoStatus::Backlog) {
                    self.todo_drawer.filter = TodoStatusFilter::Open;
                }
                if self.todo_drawer.priority_filter.is_some_and(|p| p != priority) {
                    self.todo_drawer.priority_filter = None;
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

    pub fn render_todo_drawer(
        &self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let projects = self.service.list_projects();
        let all_in_scope: Vec<TodoItem> = match &self.todo_drawer.scope {
            TodoDrawerScope::All => self.service.list_todos(None),
            TodoDrawerScope::GlobalOnly => self
                .service
                .list_todos(None)
                .into_iter()
                .filter(|item| item.project_id.is_none())
                .collect(),
            TodoDrawerScope::Project(pid) => self.service.list_todos(Some(pid)),
        };
        let open_in_scope = all_in_scope.iter().filter(|i| i.status.is_open()).count();
        let items: Vec<TodoItem> = all_in_scope
            .into_iter()
            .filter(|i| self.todo_drawer.filter.matches(i.status))
            .filter(|i| {
                self.todo_drawer
                    .priority_filter
                    .is_none_or(|p| i.priority == p)
            })
            .collect();

        let mcp_enabled = self.service.agent_settings().todo_mcp_enabled;
        let resizing_this = self.resizing == Some(ResizeTarget::BotDock);

        // Project scope dropdown in header (replaces ambiguous segmented tab).
        let scope_label = match &self.todo_drawer.scope {
            TodoDrawerScope::All => "全部项目".to_owned(),
            TodoDrawerScope::GlobalOnly => "全局待办".to_owned(),
            TodoDrawerScope::Project(pid) => projects
                .iter()
                .find(|p| &p.id == pid)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "全部项目".to_owned()),
        };
        let app_for_scope = cx.entity().downgrade();
        let current_scope = self.todo_drawer.scope.clone();
        let projects_for_menu = projects.clone();
        let scope_dropdown = Popover::new("todo-scope-popover")
            .anchor(Anchor::TopRight)
            .appearance(false)
            .trigger(
                todo_dropdown_trigger("todo-scope-trigger", 26.0, false)
                    .tooltip("按项目筛选需求池")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .text_color(c(TEXT_SECONDARY))
                            .child(icon(IconName::FolderOpen, 12.0).text_color(c(TEXT_MUTED)))
                            .child(div().max_w(px(108.0)).truncate().child(scope_label))
                            .child(icon(IconName::ChevronDown, 11.0).text_color(c(TEXT_MUTED))),
                    ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                let make_scope_row =
                    |id: SharedString, label: String, target: TodoDrawerScope| {
                        let selected = current_scope == target;
                        let p = pop.clone();
                        let app = app_for_scope.clone();
                        menu_item_row(id, selected)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(14.0))
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when(selected, |d| {
                                                d.child(
                                                    icon(IconName::Check, 12.5)
                                                        .text_color(c(ACCENT_BLUE)),
                                                )
                                            }),
                                    )
                                    .child(div().min_w_0().truncate().child(label)),
                            )
                            .on_click(move |_, window, cx| {
                                p.update(cx, |st, cx| st.dismiss(window, cx));
                                let _ = app.update(cx, |this, cx| {
                                    this.todo_drawer.scope = target.clone();
                                    cx.notify();
                                });
                            })
                    };

                menu_panel()
                    .w(px(188.0))
                    .child(make_scope_row(
                        "todo-scope-opt-all".into(),
                        "全部项目".to_owned(),
                        TodoDrawerScope::All,
                    ))
                    .child(make_scope_row(
                        "todo-scope-opt-global".into(),
                        "仅全局待办".to_owned(),
                        TodoDrawerScope::GlobalOnly,
                    ))
                    .when(!projects_for_menu.is_empty(), |panel| {
                        panel.child(menu_divider()).children(
                            projects_for_menu.iter().enumerate().map(|(i, proj)| {
                                make_scope_row(
                                    SharedString::from(format!("todo-scope-opt-proj-{i}")),
                                    proj.name.clone(),
                                    TodoDrawerScope::Project(proj.id.clone()),
                                )
                            }),
                        )
                    })
            });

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
                            .id("todo-mcp-status-chip")
                            .h(px(20.0))
                            .px_1p5()
                            .gap_1()
                            .text_size(text_micro())
                            .tooltip(tip(if mcp_enabled {
                                "对话 MCP 已启用 · 对话中可直接让智能体记录或更新需求池"
                            } else {
                                "对话 MCP 已关闭 · 可在「设置 → 智能体」中开启"
                            }))
                            .child(
                                div()
                                    .size(px(5.0))
                                    .rounded_full()
                                    .bg(c(if mcp_enabled {
                                        ACCENT_GREEN
                                    } else {
                                        TEXT_MUTED
                                    })),
                            )
                            .child(format!("{open_in_scope} 待办")),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(scope_dropdown)
                    .child(
                        icon_action_trigger("todo-drawer-close", false)
                            .tooltip(tip("收起需求池"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_todo_drawer(cx);
                            }))
                            .child(icon(IconName::X, 14.0)),
                    ),
            );

        // Quick-add Vibrancy recessed input + priority dropdown + explicit tactile submit button.
        let quick_focused = self
            .todo_drawer
            .quick_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let quick_has_text = !self
            .todo_drawer
            .quick_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
        let quick_focus_ent = self.todo_drawer.quick_input.clone();
        let quick_blur_ent = self.todo_drawer.quick_input.clone();

        let draft_prio = self.todo_drawer.draft_priority;
        let (draft_dot, draft_label) = priority_visual(draft_prio);
        let app_for_draft_prio = cx.entity().downgrade();
        let draft_priority_dropdown = Popover::new("todo-draft-priority-popover")
            .anchor(Anchor::TopRight)
            .appearance(false)
            .trigger(
                todo_dropdown_trigger("todo-draft-priority-trigger", 32.0, false)
                    .px_2p5()
                    .tooltip("选择新待办优先级")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_caption())
                            .text_color(c(TEXT_SECONDARY))
                            .child(div().size(px(6.0)).rounded_full().bg(c(draft_dot)))
                            .child(draft_label)
                            .child(icon(IconName::ChevronDown, 11.0).text_color(c(TEXT_MUTED))),
                    ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                menu_panel().w(px(140.0)).children(
                    TodoPriority::ALL.into_iter().map(|prio| {
                        let selected = prio == draft_prio;
                        let (dot, label) = priority_visual(prio);
                        let p = pop.clone();
                        let app = app_for_draft_prio.clone();
                        menu_item_row(SharedString::from(format!("todo-draft-prio-{prio:?}")), selected)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().size(px(6.5)).rounded_full().bg(c(dot)))
                                    .child(format!("{label}优先级")),
                            )
                            .when(selected, |row| {
                                row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                            })
                            .on_click(move |_, window, cx| {
                                p.update(cx, |st, cx| st.dismiss(window, cx));
                                let _ = app.update(cx, |this, cx| {
                                    this.todo_drawer.draft_priority = prio;
                                    this.todo_drawer.quick_input.update(cx, |st, cx| {
                                        st.focus(window, cx);
                                    });
                                    cx.notify();
                                });
                            })
                    }),
                )
            });

        // Priority filter dropdown on the filter bar (`全部优先级` / `高` / `中` / `低`).
        let prio_filter = self.todo_drawer.priority_filter;
        let app_for_prio_filter = cx.entity().downgrade();
        let prio_filter_dropdown = Popover::new("todo-priority-filter-popover")
            .anchor(Anchor::TopRight)
            .appearance(false)
            .trigger(
                todo_dropdown_trigger("todo-priority-filter-trigger", 24.0, prio_filter.is_some())
                    .rounded(px(RADIUS_SM))
                    .tooltip("按优先级筛选")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(text_micro())
                            .text_color(c(if prio_filter.is_some() {
                                TEXT_PRIMARY
                            } else {
                                TEXT_SECONDARY
                            }))
                            .when_some(prio_filter, |d, p| {
                                let (dot, _) = priority_visual(p);
                                d.child(div().size(px(5.5)).rounded_full().bg(c(dot)))
                            })
                            .child(match prio_filter {
                                Some(p) => format!("{}优先级", p.label()),
                                None => "全部优先级".to_owned(),
                            })
                            .child(icon(IconName::ChevronDown, 10.5).text_color(c(TEXT_MUTED))),
                    ),
            )
            .content(move |_, _, cx| {
                let pop = cx.entity();
                let all_selected = prio_filter.is_none();
                let pop_all = pop.clone();
                let app_all = app_for_prio_filter.clone();
                menu_panel()
                    .w(px(148.0))
                    .child(
                        menu_item_row("todo-prio-filter-all", all_selected)
                            .child("全部优先级")
                            .when(all_selected, |row| {
                                row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                            })
                            .on_click(move |_, window, cx| {
                                pop_all.update(cx, |st, cx| st.dismiss(window, cx));
                                let _ = app_all.update(cx, |this, cx| {
                                    this.todo_drawer.priority_filter = None;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(menu_divider())
                    .children(TodoPriority::ALL.into_iter().map(|prio| {
                        let selected = prio_filter == Some(prio);
                        let (dot, label) = priority_visual(prio);
                        let p = pop.clone();
                        let app = app_for_prio_filter.clone();
                        menu_item_row(
                            SharedString::from(format!("todo-prio-filter-{prio:?}")),
                            selected,
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().size(px(6.5)).rounded_full().bg(c(dot)))
                                .child(format!("{label}优先级")),
                        )
                        .when(selected, |row| {
                            row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                        })
                        .on_click(move |_, window, cx| {
                            p.update(cx, |st, cx| st.dismiss(window, cx));
                            let _ = app.update(cx, |this, cx| {
                                this.todo_drawer.priority_filter = Some(prio);
                                cx.notify();
                            });
                        })
                    }))
            });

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
                    .gap_2()
                    .child(
                        div()
                            .id("todo-quick-input-box")
                            .flex_1()
                            .min_w_0()
                            .h(px(32.0))
                            .px_2p5()
                            .rounded(px(RADIUS_MD))
                            .bg(if quick_focused {
                                c(BG_CARD)
                            } else {
                                c(BG_INPUT)
                            })
                            .border_1()
                            .border_color(if quick_focused {
                                c(BORDER_STRONG)
                            } else {
                                c(BORDER_SUBTLE)
                            })
                            .shadow(control_inset_shadow())
                            .cursor_text()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                if !quick_focus_ent.read(cx).focus_handle(cx).is_focused(window) {
                                    quick_focus_ent.update(cx, |st, cx| st.focus(window, cx));
                                }
                            })
                            .on_mouse_down_out(move |_, window, cx| {
                                if quick_blur_ent.read(cx).focus_handle(cx).is_focused(window) {
                                    window.blur(cx);
                                }
                            })
                            .child(
                                icon(IconName::Plus, 13.0)
                                    .flex_shrink_0()
                                    .text_color(c(TEXT_MUTED)),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.todo_drawer.quick_input)
                                        .h(px(28.0))
                                        .px_0()
                                        .text_size(text_caption())
                                        .appearance(false),
                                ),
                            ),
                    )
                    .child(draft_priority_dropdown)
                    .child(
                        div()
                            .id("todo-quick-submit")
                            .flex_shrink_0()
                            .h(px(32.0))
                            .px_2p5()
                            .rounded(px(RADIUS_MD))
                            .bg(c(if quick_has_text { BG_ACTIVE } else { BG_INPUT }))
                            .border_1()
                            .border_color(c(if quick_has_text {
                                BORDER_STRONG
                            } else {
                                BORDER_SUBTLE
                            }))
                            .shadow(control_inset_shadow())
                            .cursor_pointer()
                            .hover(|s| {
                                s.bg(c(BG_HOVER))
                                    .border_color(c(BORDER_STRONG))
                                    .text_color(c(TEXT_PRIMARY))
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .text_size(text_caption())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(if quick_has_text {
                                TEXT_PRIMARY
                            } else {
                                TEXT_SECONDARY
                            }))
                            .tooltip(tip("添加到需求池 (Enter)"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let empty = this
                                    .todo_drawer
                                    .quick_input
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .is_empty();
                                if empty {
                                    this.todo_drawer.quick_input.update(cx, |st, cx| {
                                        st.focus(window, cx);
                                    });
                                    cx.notify();
                                } else {
                                    this.submit_quick_todo(window, cx);
                                }
                            }))
                            .child("添加"),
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
                                    .h(px(24.0))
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
                    .child(prio_filter_dropdown),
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
                            "可在上方输入后按 Enter 或点「添加」，或在对话中让智能体帮你记录"
                        } else {
                            "可在上方输入后按 Enter 或点「添加」，或在「设置 → 智能体」开启 MCP 自动录入"
                        }),
                )
                .into_any_element()
        } else {
            let show_project_badge = matches!(self.todo_drawer.scope, TodoDrawerScope::All);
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
            let edit_prio = self.todo_drawer.edit_priority;
            let (ep_col, ep_label) = priority_visual(edit_prio);
            let app_for_edit_prio = cx.entity().downgrade();
            let edit_prio_dropdown = Popover::new("todo-edit-priority-popover")
                .anchor(Anchor::TopLeft)
                .appearance(false)
                .trigger(
                    todo_dropdown_trigger("todo-edit-priority", 26.0, false)
                        .rounded(px(RADIUS_SM))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .text_size(text_micro())
                                .text_color(c(TEXT_SECONDARY))
                                .child(div().size(px(6.0)).rounded_full().bg(c(ep_col)))
                                .child(format!("{ep_label}优先级"))
                                .child(icon(IconName::ChevronDown, 10.5).text_color(c(TEXT_MUTED))),
                        ),
                )
                .content(move |_, _, cx| {
                    let pop = cx.entity();
                    menu_panel().w(px(140.0)).children(
                        TodoPriority::ALL.into_iter().map(|prio| {
                            let selected = prio == edit_prio;
                            let (dot, label) = priority_visual(prio);
                            let p = pop.clone();
                            let app = app_for_edit_prio.clone();
                            menu_item_row(
                                SharedString::from(format!("todo-edit-prio-{prio:?}")),
                                selected,
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().size(px(6.5)).rounded_full().bg(c(dot)))
                                    .child(format!("{label}优先级")),
                            )
                            .when(selected, |row| {
                                row.child(icon(IconName::Check, 12.5).text_color(c(ACCENT_BLUE)))
                            })
                            .on_click(move |_, window, cx| {
                                p.update(cx, |st, cx| st.dismiss(window, cx));
                                let _ = app.update(cx, |this, cx| {
                                    this.todo_drawer.edit_priority = prio;
                                    cx.notify();
                                });
                            })
                        }),
                    )
                });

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
                .child(
                    div()
                        .h(px(30.0))
                        .px_2p5()
                        .rounded(px(RADIUS_MD))
                        .bg(c(BG_INPUT))
                        .border_1()
                        .border_color(c(BORDER_SUBTLE))
                        .shadow(control_inset_shadow())
                        .flex()
                        .items_center()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.todo_drawer.edit_title_input)
                                    .h(px(26.0))
                                    .px_0()
                                    .text_size(text_caption())
                                    .appearance(false),
                            ),
                        ),
                )
                .child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(RADIUS_MD))
                        .bg(c(BG_INPUT))
                        .border_1()
                        .border_color(c(BORDER_SUBTLE))
                        .shadow(control_inset_shadow())
                        .child(
                            Textarea::new(&self.todo_drawer.edit_detail_input)
                                .small()
                                .appearance(false),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(edit_prio_dropdown)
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
            .into_any_element()
    }
}

fn todo_dropdown_trigger(id: &'static str, height: f32, active: bool) -> Button {
    Button::new(id)
        .xsmall()
        .ghost()
        .h(px(height))
        .px_2()
        .rounded(px(RADIUS_MD))
        .bg(c(if active { BG_ACTIVE } else { BG_INPUT }))
        .border_1()
        .border_color(c(if active {
            BORDER_STRONG
        } else {
            BORDER_SUBTLE
        }))
        .shadow(control_inset_shadow())
}

fn priority_visual(priority: TodoPriority) -> (u32, &'static str) {
    match priority {
        TodoPriority::High => (ACCENT_RED, "高"),
        TodoPriority::Medium => (ACCENT_AMBER, "中"),
        TodoPriority::Low => (TEXT_MUTED, "低"),
    }
}
