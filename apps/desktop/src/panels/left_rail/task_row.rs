use super::*;

pub(super) fn build_task_row(
    store: Store<WorkbenchStore>,
    task: TaskRow,
    depth: u16,
) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let settings = store.settings();
    let task_item = shell.tasks().keyed(|t| t.id.clone()).at(&task.id);
    let task_id = task.id.clone();
    let rename_check_id = task.id.clone();
    let active_id = task.id.clone();
    let title = task.title;
    let outer_indent = (sidebar_row_depth_inset(depth) - space::MD).max(0.0);

    dynamic(
        move || shell.renaming_task_id().get() == rename_check_id,
        move |is_renaming| {
            if *is_renaming {
                let fallback_title = title.clone();
                let rename_field = build_inline_rename(
                    move || {
                        let next_title = task_item.title().get();
                        if next_title.is_empty() {
                            Arc::from(fallback_title.clone())
                        } else {
                            Arc::from(next_title)
                        }
                    },
                    "重命名会话",
                    "输入会话名称",
                );
                if outer_indent > 0.0 {
                    widget(
                        Stack::row(0.0)
                            .width(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0))
                            .with_layout(move |layout| {
                                layout.padding_left = Some(LengthSpec::Px(outer_indent));
                            }),
                    )
                    .children(rename_field)
                    .into_any()
                } else {
                    rename_field.into_any()
                }
            } else {
                let select_id = task_id.clone();
                let active_id = active_id.clone();
                let running_id = task_id.clone();
                let tone_attention_id = task_id.clone();
                let stop_id = task_id.clone();
                let stop_check_id = task_id.clone();
                let unread_running_id = task_id.clone();
                let unread_check_id = task_id.clone();

                let row_target = target_ids::task_target_id(&task_id);
                let stop_target = target_ids::task_stop_target_id(&task_id);
                let quick_archive_target = target_ids::task_quick_archive_target_id(&task_id);
                let quick_archive_id = task_id.clone();
                let quick_archive_check_id = task_id.clone();
                let archive_confirming = signal(false);
                let unread_target = target_ids::task_unread_dot_target_id(&task_id);
                let menu_target = target_ids::task_menu_target_id(&task_id);
                let menu_task_id = task_id.clone();
                let right_click_task_id = task_id.clone();
                let keep_tools_task_id = task_id.clone();

                let menu = bind_target(
                    widget(sidebar_row_tool_button(tabler::DOTS, "会话操作")).on_cx(
                        move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::OpenSidebarContextMenu {
                                    kind: SidebarMenuKind::Task,
                                    target_id: menu_task_id.clone(),
                                    anchor: None,
                                },
                            ));
                        },
                    ),
                    menu_target,
                );

                let running_spinner = when(
                    move || {
                        conv.live()
                            .generating_task_ids()
                            .get()
                            .iter()
                            .any(|id| id == &running_id)
                            || task_item.status().get() == "Running"
                    },
                    || {
                        widget(
                            Spinner::new("正在运行")
                                .label_visible(false)
                                .size(type_scale::META),
                        )
                    },
                );

                let dot_base = Stack::row(0.0)
                    .shrink(0.0)
                    .surface(SemanticColorRole::Accent)
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Px(space::SM));
                        layout.height = Some(LengthSpec::Px(space::SM));
                    });
                let dot_style = dot_base.node_style().radius(RadiusTier::Full);
                let unread_dot = bind_target(
                    widget(dot_base.style(dot_style)).visible(move || {
                        let is_running = conv
                            .live()
                            .generating_task_ids()
                            .get()
                            .iter()
                            .any(|id| id == &unread_running_id)
                            || task_item.status().get() == "Running";
                        !is_running
                            && conv
                                .live()
                                .unread_task_ids()
                                .get()
                                .iter()
                                .any(|id| id == &unread_check_id)
                    }),
                    unread_target,
                );

                let mut time_text = Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Faint)
                    .nowrap(true);
                time_text.style.layout_mut().flex_shrink = Some(0.0);
                let trailing_time = widget(time_text)
                    .visible(move || task_item.updated_at_ms().get() > 0)
                    .value(move || {
                        format_relative_time_compact(
                            task_item.updated_at_ms().get(),
                            shell.now_unix_ms().get(),
                        )
                    });

                let trailing = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((running_spinner, unread_dot, trailing_time));

                let stop_btn = bind_target(
                    widget(sidebar_row_tool_button(tabler::PLAYER_STOP, "停止该会话"))
                        .visible(move || {
                            conv.live()
                                .generating_task_ids()
                                .get()
                                .iter()
                                .any(|id| id == &stop_check_id)
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ConversationMsg::StopTaskGeneration(stop_id.clone()),
                            ));
                        }),
                    stop_target,
                );

                let quick_archive_btn = bind_target(
                    widget(sidebar_row_tool_button(tabler::ARCHIVE, "归档会话"))
                        .visible(move || {
                            !shell
                                .archived_task_ids()
                                .get()
                                .iter()
                                .any(|id| id == &quick_archive_check_id)
                        })
                        .bind(move |button| {
                            let confirming = archive_confirming.get();
                            let (icon, label, kind) = if confirming {
                                (tabler::CHECK, "确认归档", ButtonKind::Danger)
                            } else {
                                (tabler::ARCHIVE, "归档会话", ButtonKind::Text)
                            };
                            button.icon = icon;
                            button.kind = kind;
                            if button.label.as_ref() != label {
                                button.label = Arc::from(label);
                                if let Some(tooltip) = button.tooltip.as_mut() {
                                    tooltip.label = Arc::from(label);
                                }
                            }
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            if archive_confirming.get_untracked() {
                                archive_confirming.set(false);
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::ToggleArchiveTask(quick_archive_id.clone()),
                                ));
                            } else {
                                archive_confirming.set(true);
                            }
                        }),
                    quick_archive_target,
                );

                let tools = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::IconTools)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((stop_btn, quick_archive_btn, menu));

                let snippet_task_id = select_id.clone();
                let snippet_view = when(
                    move || {
                        !shell.sidebar_search().get().trim().is_empty()
                            && shell
                                .sidebar_message_matches()
                                .get()
                                .contains_key(&snippet_task_id)
                    },
                    {
                        let snippet_task_id = select_id.clone();
                        move || {
                            let tid = snippet_task_id.clone();
                            widget(
                                Stack::row(0.0)
                                    .padding_step(SpacingStep::Md, SpacingStep::Xxs)
                                    .with_layout(move |layout| {
                                        if outer_indent > 0.0 {
                                            layout.padding_left =
                                                Some(LengthSpec::Px(space::MD + outer_indent));
                                        }
                                    })
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children(
                                widget(
                                    Text::new("")
                                        .role(TypeRole::Meta)
                                        .color(SemanticColorRole::Muted)
                                        .truncating(),
                                )
                                .flex_shrink(1.0)
                                .min_width(LengthSpec::Px(0.0))
                                .value(move || {
                                    shell
                                        .sidebar_message_matches()
                                        .get()
                                        .get(&tid)
                                        .cloned()
                                        .unwrap_or_default()
                                }),
                            )
                        }
                    },
                );

                let row_view = bind_target(
                    widget(
                        SidebarRow::new(title.clone())
                            .depth(depth)
                            .tools_rest(RowToolsRest::Yield),
                    )
                    .trailing(trailing)
                    .tools(tools)
                    .bind(move |row| {
                        let next_title = task_item.title().get();
                        if !next_title.is_empty() && row.label.as_ref() != next_title {
                            row.label = Arc::from(next_title);
                        }
                        let elicitations = settings.mcp_elicitations().get();
                        let needs_attention = (shell.active_task_id().get() == tone_attention_id
                            && (!conv.interactions().approvals().is_empty()
                                || !conv.interactions().pending_ask_users().is_empty()
                                || !conv.interactions().pending_plan_reviews().is_empty()
                                || elicitations.iter().any(|row| {
                                    row.target_task_id.is_empty()
                                        || row.target_task_id == tone_attention_id
                                })))
                            || elicitations.iter().any(|row| {
                                !row.target_task_id.is_empty()
                                    && row.target_task_id == tone_attention_id
                            })
                            || shell
                                .global_pending_interactions()
                                .get()
                                .iter()
                                .any(|row| row.task_id == tone_attention_id)
                            || matches!(task_item.status().get().as_str(), "Waiting" | "Blocked");
                        row.tone = if needs_attention {
                            SidebarRowTone::Warning
                        } else {
                            SidebarRowTone::Default
                        };
                        row.state = if shell.active_task_id().get() == active_id {
                            SidebarRowState::Active
                        } else {
                            SidebarRowState::Idle
                        };
                        row.keep_tools = shell.sidebar_menu_kind().get() == SidebarMenuKind::Task
                            && shell.sidebar_menu_target_id().get() == keep_tools_task_id;
                    })
                    .on(move |ev: &PointerHoverChanged| {
                        if !ev.hovered {
                            archive_confirming.set_if_changed(false);
                        }
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::SelectTask(select_id.clone()),
                        ));
                    })
                    .on_cx(move |_, press: &SecondaryPress, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::OpenSidebarContextMenu {
                                kind: SidebarMenuKind::Task,
                                target_id: right_click_task_id.clone(),
                                anchor: Some((press.x, press.y)),
                            },
                        ));
                    }),
                    row_target,
                );
                widget(
                    Stack::column(0.0)
                        .gap(0.0)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((row_view, snippet_view))
                .into_any()
            }
        },
    )
}
