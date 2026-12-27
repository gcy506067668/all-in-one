use aio_platform::ExecutionEnv;
use aio_platform::worktree::RepoKind;
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::ButtonVariants as _;

use super::{
    field_label, field_label_with_error, form_input, inline_error, modal_footer, modal_shell,
};
use crate::app_view::{AioApp, ModalErrorField, ProjectBrowserFsOp};
use crate::theme::{
    ACCENT_AMBER, ACCENT_AMBER_BG, ACCENT_BLUE, ACCENT_BLUE_BG, ACCENT_RED, ACCENT_RED_BG,
    ACCENT_RED_TEXT, BG_CANVAS, BG_CHROME, BG_HOVER, BG_INPUT, BG_PANEL, BORDER_STRONG,
    BORDER_SUBTLE, IconName, ModalSize, RADIUS_LG, RADIUS_MD, RADIUS_SM, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, action_button, c, compact_button, compact_danger_button,
    compact_primary_button, icon, primary_button, text_caption, text_micro, text_ui, tip,
};
use crate::ui::{
    icon_action_trigger, icon_badge_box, path_picker_nav_capsule, segmented_item, segmented_track,
    surface_card, toolbar_group, toolbar_group_divider, toolbar_group_item,
};

impl AioApp {
    pub(super) fn render_add_project_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let subdirs = self.project_browse_entries.clone();
        let name_err = self.field_error(ModalErrorField::ProjectName);
        let path_err = self.field_error(ModalErrorField::ProjectPath);
        let general_err = self.field_error(ModalErrorField::General);
        let subtitle = if self.wsl_distros.is_empty() {
            Some(ExecutionEnv::current_local_label())
        } else {
            Some("选择本地或 WSL 项目目录".to_string())
        };

        modal_shell(ModalSize::Lg.width_px())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                // Unified Vibrancy modal header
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
                            .child(icon_badge_box(
                                28.0,
                                IconName::FolderOpen,
                                14.0,
                                ACCENT_BLUE,
                            ))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(text_ui())
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(c(TEXT_PRIMARY))
                                    .child("添加项目"),
                            )
                            .when_some(subtitle, |row, sub| {
                                row.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(text_caption())
                                        .text_color(c(TEXT_MUTED))
                                        .child(sub),
                                )
                            }),
                    )
                    .child(
                        icon_action_trigger("modal-close-add-proj", false)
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
                            .child(field_label_with_error("项目名称", None, true, name_err.clone()))
                            .child(form_input(&self.project_name_input, name_err.is_some())),
                    )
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
                                            .child(self.env_pill(
                                                ExecutionEnv::Local,
                                                &local_label,
                                                cx,
                                            ))
                                            .children(self.wsl_distros.iter().cloned().map(
                                                |distro| {
                                                    let label = format!("WSL: {distro}");
                                                    self.env_pill(
                                                        ExecutionEnv::Wsl { distro },
                                                        &label,
                                                        cx,
                                                    )
                                                },
                                            )),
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
                                            .child(field_label("项目目录", None, true))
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
                                                    self.project_browse_fs_op,
                                                    Some(ProjectBrowserFsOp::Create {
                                                        is_dir: true
                                                    })
                                                );
                                                let creating_file = matches!(
                                                    self.project_browse_fs_op,
                                                    Some(ProjectBrowserFsOp::Create {
                                                        is_dir: false
                                                    })
                                                );
                                                toolbar_group()
                                                    .h(px(26.0))
                                                    .child(
                                                        toolbar_group_item(
                                                            "browse-new-dir",
                                                            creating_dir,
                                                        )
                                                        .w(px(24.0))
                                                        .h(px(20.0))
                                                        .tooltip(tip("在当前目录新建文件夹"))
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.start_project_browse_create(
                                                                    true, window, cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(icon(IconName::FolderPlus, 13.0)),
                                                    )
                                                    .child(toolbar_group_divider())
                                                    .child(
                                                        toolbar_group_item(
                                                            "browse-new-file",
                                                            creating_file,
                                                        )
                                                        .w(px(24.0))
                                                        .h(px(20.0))
                                                        .tooltip(tip("在当前目录新建文件"))
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.start_project_browse_create(
                                                                    false, window, cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(icon(IconName::FilePlus, 13.0)),
                                                    )
                                            })
                                            .child(path_picker_nav_capsule(
                                                "browse",
                                                cx.listener(|this, _, window, cx| {
                                                    this.browse_parent_dir(window, cx);
                                                }),
                                                cx.listener(|this, _, window, cx| {
                                                    this.browse_home_dir(window, cx);
                                                }),
                                                Some(crate::ui::PathPickerHiddenToggle {
                                                    show_hidden: self.show_hidden_dirs,
                                                    hide_tip: "隐藏 . 开头条目",
                                                    show_tip: "显示隐藏条目",
                                                    on_toggle: Box::new(cx.listener(
                                                        |this, _, _, cx| {
                                                            this.show_hidden_dirs =
                                                                !this.show_hidden_dirs;
                                                            this.refresh_project_browse_entries(cx);
                                                            cx.notify();
                                                        },
                                                    )),
                                                }),
                                            )),
                                    ),
                            )
                            .child(form_input(&self.project_path_input, path_err.is_some())),
                    )
                    .child(
                        // Lifted surface_card directory & file manager with inline create/rename/delete
                        surface_card()
                            .h(px(268.0))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .when_some(self.project_browse_fs_op.clone(), |card, op| {
                                card.child(match op {
                                    ProjectBrowserFsOp::Create { is_dir }
                                    | ProjectBrowserFsOp::Rename { is_dir, .. } => {
                                        let is_create = matches!(
                                            self.project_browse_fs_op,
                                            Some(ProjectBrowserFsOp::Create { .. })
                                        );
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
                                                        gpui_component::input::Input::new(
                                                            &self.project_fs_input,
                                                        )
                                                        .appearance(false)
                                                        .bordered(false)
                                                        .h(px(24.0))
                                                        .px_0()
                                                        .text_size(text_caption()),
                                                    ),
                                            )
                                            .child(
                                                compact_primary_button("browse-fs-confirm")
                                                    .h(px(26.0))
                                                    .px_2p5()
                                                    .label(label)
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.confirm_project_browse_fs_op(
                                                                window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                compact_button("browse-fs-cancel")
                                                    .h(px(26.0))
                                                    .px_2()
                                                    .label("取消")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.cancel_project_browse_fs_op(cx);
                                                    })),
                                            )
                                    }
                                    ProjectBrowserFsOp::ConfirmDelete { name, is_dir, .. } => {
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
                                                    .child(format!(
                                                        "确认永久删除{kind_zh}「{name}」？"
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        compact_button("browse-del-cancel")
                                                            .h(px(26.0))
                                                            .px_2()
                                                            .label("取消")
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.cancel_project_browse_fs_op(
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        compact_danger_button("browse-del-confirm")
                                                            .h(px(26.0))
                                                            .px_2p5()
                                                            .label("确认删除")
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.confirm_project_browse_fs_op(
                                                                        window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                    }
                                })
                            })
                            .child(
                                div()
                                    .id("folder-browser-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .p_1p5()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .when(subdirs.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .flex_1()
                                                .h(px(210.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(text_caption())
                                                .text_color(c(TEXT_MUTED))
                                                .child(if self.project_browse_loading {
                                                    "正在读取目录…"
                                                } else {
                                                    "当前目录为空，可点击右上角新建文件夹或文件"
                                                }),
                                        )
                                    })
                                    .children(subdirs.into_iter().enumerate().map(|(i, entry)| {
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
                                        let row_group = SharedString::from(format!("dir-row-{i}"));
                                        let nav_path = entry.env_path.clone();
                                        let ren_path = entry.env_path.clone();
                                        let ren_name = entry.name.clone();
                                        let del_path = entry.env_path.clone();
                                        let del_name = entry.name.clone();

                                        div()
                                            .id(SharedString::from(format!("dir-entry-{i}")))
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
                                                    this.set_browse_dir(
                                                        nav_path.clone(),
                                                        window,
                                                        cx,
                                                    );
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
                                                // Right-aligned slot: repo badge stays flush-right
                                                // on idle rows and cross-fades in-place with
                                                // rename/delete actions on hover.
                                                div()
                                                    .relative()
                                                    .flex_shrink_0()
                                                    .h(px(22.0))
                                                    .min_w(px(46.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_end()
                                                    .when(
                                                        is_single || multi_count.is_some(),
                                                        |slot| {
                                                            slot.child(
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .group_hover(
                                                                        row_group.clone(),
                                                                        |s| s.opacity(0.0),
                                                                    )
                                                                    .when(is_single, |d| {
                                                                        d.child(
                                                                            div()
                                                                                .h(px(18.0))
                                                                                .px_1p5()
                                                                                .rounded(px(
                                                                                    RADIUS_SM,
                                                                                ))
                                                                                .bg(c(
                                                                                    ACCENT_BLUE_BG,
                                                                                ))
                                                                                .flex()
                                                                                .items_center()
                                                                                .text_size(
                                                                                    text_micro(),
                                                                                )
                                                                                .font_weight(
                                                                                    gpui::FontWeight::MEDIUM,
                                                                                )
                                                                                .text_color(c(
                                                                                    ACCENT_BLUE,
                                                                                ))
                                                                                .child("Git"),
                                                                        )
                                                                    })
                                                                    .when_some(
                                                                        multi_count,
                                                                        |d, count| {
                                                                            d.child(
                                                                                div()
                                                                                    .h(px(18.0))
                                                                                    .px_1p5()
                                                                                    .rounded(px(
                                                                                        RADIUS_SM,
                                                                                    ))
                                                                                    .bg(c(
                                                                                        ACCENT_AMBER_BG,
                                                                                    ))
                                                                                    .flex()
                                                                                    .items_center()
                                                                                    .text_size(
                                                                                        text_micro(),
                                                                                    )
                                                                                    .font_weight(
                                                                                        gpui::FontWeight::MEDIUM,
                                                                                    )
                                                                                    .text_color(c(
                                                                                        ACCENT_AMBER,
                                                                                    ))
                                                                                    .child(format!(
                                                                                        "多仓 · {count}"
                                                                                    )),
                                                                            )
                                                                        },
                                                                    ),
                                                            )
                                                        },
                                                    )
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
                                                            .group_hover(row_group, |s| {
                                                                s.opacity(1.0)
                                                            })
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                |_, _, cx| {
                                                                    cx.stop_propagation();
                                                                },
                                                            )
                                                            .child(
                                                                div()
                                                                    .id(SharedString::from(
                                                                        format!("dir-ren-{i}"),
                                                                    ))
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
                                                                            .text_color(c(
                                                                                TEXT_PRIMARY,
                                                                            ))
                                                                    })
                                                                    .tooltip(tip("重命名"))
                                                                    .on_click(cx.listener(
                                                                        move |this,
                                                                              _,
                                                                              window,
                                                                              cx| {
                                                                            cx.stop_propagation();
                                                                            this.start_project_browse_rename(
                                                                                ren_path.clone(),
                                                                                ren_name.clone(),
                                                                                is_dir,
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    ))
                                                                    .child(icon(
                                                                        IconName::Pencil,
                                                                        12.0,
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .id(SharedString::from(
                                                                        format!("dir-del-{i}"),
                                                                    ))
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
                                                                            .text_color(c(
                                                                                ACCENT_RED,
                                                                            ))
                                                                    })
                                                                    .tooltip(tip("删除"))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            this.start_project_browse_delete(
                                                                                del_path.clone(),
                                                                                del_name.clone(),
                                                                                is_dir,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    ))
                                                                    .child(icon(
                                                                        IconName::Trash,
                                                                        12.0,
                                                                    )),
                                                            ),
                                                    ),
                                            )
                                    })),
                            ),
                    ),
            )
            .child(
                // Unified Vibrancy modal footer
                modal_footer()
                    .h(px(52.0))
                    .justify_between()
                    .gap_3()
                    .child(inline_error(general_err))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                compact_button("modal-cancel-add-proj")
                                    .h(px(30.0))
                                    .px_4()
                                    .label("取消")
                                    .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                            )
                            .child(
                                primary_button("modal-confirm-add-proj")
                                    .h(px(30.0))
                                    .px_4()
                                    .label("添加项目")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_add_project(window, cx);
                                    })),
                            ),
                    ),
            )
    }

    fn env_pill(
        &self,
        env: ExecutionEnv,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = self.new_project_env == env;
        segmented_item(SharedString::from(format!("env-pill-{label}")), active)
            .h(px(26.0))
            .px_3()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_new_project_env(env.clone(), window, cx);
            }))
            .child(label.to_string())
    }


    pub(super) fn render_rename_modal(
        &self,
        title: &'static str,
        field: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let err = self.field_error(ModalErrorField::RenameValue);

        modal_shell(ModalSize::Sm.width_px())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.render_modal_header(title, None, "modal-close-rename", cx))
            .child(
                div()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label_with_error(field, None, true, err.clone()))
                    .child(form_input(&self.rename_input, err.is_some())),
            )
            .child(
                modal_footer()
                    .child(
                        action_button("modal-cancel-rename")
                            .label("取消")
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        action_button("modal-confirm-rename")
                            .primary()
                            .label("保存")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_active_rename(window, cx);
                            })),
                    ),
            )
    }

    pub(super) fn render_confirm_delete_project_modal(
        &self,
        project_id: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let proj = self.service.get_project(project_id);
        let name = proj
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "该项目".to_string());
        let sess_count = self.service.list_sessions(Some(project_id)).len();
        let pid = project_id.to_string();

        modal_shell(ModalSize::Sm.width_px())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.render_modal_header("移除项目", None, "modal-close-del-proj", cx))
            .child(
                div()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(crate::theme::text_caption()).line_height(crate::theme::lh_caption())
                            .text_color(c(TEXT_PRIMARY))
                            .child(format!("确认从工作台移除「{name}」吗？")),
                    )
                    .child(
                        div()
                            .text_size(crate::theme::text_caption())
                            .text_color(c(TEXT_MUTED))
                            .child(format!(
                                "不会删除磁盘上的源码目录，仅移除本工作台中的项目记录及关联的 {sess_count} 条会话记录。"
                            )),
                    ),
            )
            .child(
                modal_footer()
                    .child(
                        action_button("modal-cancel-del-proj")
                            .label("取消")
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        action_button("modal-confirm-del-proj").danger()
                            .label("确认移除")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.active_modal = None;
                                this.delete_project(pid.clone(), cx);
                            })),
                    ),
            )
    }

    pub(super) fn render_confirm_delete_session_modal(
        &self,
        session_id: &str,
        has_worktree: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let snap = self.service.session_snapshot(session_id);
        let title = snap
            .as_ref()
            .map(|s| s.record.title.clone())
            .unwrap_or_else(|| "该会话".to_string());
        let branch = snap.as_ref().and_then(|s| s.record.worktree_branch.clone());
        let shared_wt_count = self.service.worktree_shared_count(session_id);
        let sid = session_id.to_string();
        let cleanup_wt = self.delete_worktree_on_remove && shared_wt_count <= 1;

        modal_shell(ModalSize::Sm.width_px())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.render_modal_header("删除会话", None, "modal-close-del-sess", cx))
            .child(
                div()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_size(crate::theme::text_caption()).line_height(crate::theme::lh_caption())
                            .text_color(c(TEXT_PRIMARY))
                            .child(format!("确认删除会话「{title}」吗？")),
                    )
                    .when(has_worktree && shared_wt_count > 1, |d| {
                        d.child(
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(c(BG_CHROME))
                                .border_1()
                                .border_color(c(BORDER_SUBTLE))
                                .text_size(crate::theme::text_caption()).line_height(crate::theme::lh_caption())
                                .text_color(c(TEXT_SECONDARY))
                                .child(format!(
                                    "当前还有其他 {} 个会话共用此 Worktree，删除本会话将自动保留工作目录与分支。",
                                    shared_wt_count - 1
                                )),
                        )
                    })
                    .when(has_worktree && shared_wt_count <= 1, |d| {
                        d.child(
                            div()
                                .id("toggle-cleanup-worktree")
                                .p_3()
                                .rounded_lg()
                                .bg(c(BG_CHROME))
                                .border_1()
                                .border_color(if cleanup_wt {
                                    c(ACCENT_AMBER)
                                } else {
                                    c(BORDER_SUBTLE)
                                })
                                .cursor_pointer()
                                .flex()
                                .items_start()
                                .gap_2p5()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.delete_worktree_on_remove =
                                        !this.delete_worktree_on_remove;
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .mt_0p5()
                                        .w(px(15.0))
                                        .h(px(15.0))
                                        .rounded_sm()
                                        .bg(if cleanup_wt {
                                            c(ACCENT_AMBER)
                                        } else {
                                            c(BG_PANEL)
                                        })
                                        .border_1()
                                        .border_color(if cleanup_wt {
                                            c(ACCENT_AMBER)
                                        } else {
                                            c(BORDER_STRONG)
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(cleanup_wt, |cbox| {
                                            cbox.child(
                                                icon(IconName::Check, 11.0)
                                                    .text_color(c(BG_CANVAS)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(crate::theme::text_caption()).line_height(crate::theme::lh_caption())
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(c(TEXT_PRIMARY))
                                                .child(format!(
                                                    "同时删除 Git Worktree 目录与分支{}",
                                                    branch
                                                        .as_deref()
                                                        .map(|b| format!(" ({b})"))
                                                        .unwrap_or_default()
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(crate::theme::text_caption())
                                                .text_color(c(TEXT_MUTED))
                                                .child("默认不勾选以防丢失未提交改动；勾选后将强制清理工作目录"),
                                        ),
                                ),
                        )
                    }),
            )
            .child(
                modal_footer()
                    .child(
                        action_button("modal-cancel-del-sess")
                            .label("取消")
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        action_button("modal-confirm-del-sess").danger()
                            .label("确认删除")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let del_wt = has_worktree
                                    && shared_wt_count <= 1
                                    && this.delete_worktree_on_remove;
                                this.active_modal = None;
                                this.delete_session(sid.clone(), del_wt, cx);
                            })),
                    ),
            )
    }
}
