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
    let rename_id = task.id.clone();
    let delete_id = task.id.clone();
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
                let attention_id = task_id.clone();
                let pinned_leading_id = task_id.clone();
                let tone_attention_id = task_id.clone();
                let stop_id = task_id.clone();
                let stop_check_id = task_id.clone();
                let unread_running_id = task_id.clone();
                let unread_check_id = task_id.clone();
                let pin_id = task_id.clone();
                let pin_check_id = task_id.clone();
                let archive_id = task_id.clone();
                let archive_check_id = task_id.clone();
                let rename_id = rename_id.clone();
                let delete_id = delete_id.clone();

                let row_target = target_ids::task_target_id(&task_id);
                let stop_target = target_ids::task_stop_target_id(&task_id);
                let quick_archive_target = target_ids::task_quick_archive_target_id(&task_id);
                let quick_archive_id = task_id.clone();
                let quick_archive_check_id = task_id.clone();
                let archive_confirming = signal(false);
                let unread_target = target_ids::task_unread_dot_target_id(&task_id);
                let menu_target = target_ids::task_menu_target_id(&task_id);
                let pin_target = target_ids::task_pin_target_id(&task_id);
                let archive_target = target_ids::task_archive_target_id(&task_id);
                let rename_target = target_ids::task_rename_target_id(&task_id);
                let delete_target = target_ids::task_delete_target_id(&task_id);

                let move_task_id = task_id.clone();
                let current_task_project = task.project_id.clone();
                let menu = dynamic(
                    move || (shell.projects().get(), shell.archived_project_ids().get()),
                    move |(projects, archived_pids)| {
                        let pin_check_id = pin_check_id.clone();
                        let pin_id = pin_id.clone();
                        let pin_target = pin_target.clone();
                        let archive_check_id = archive_check_id.clone();
                        let archive_id = archive_id.clone();
                        let archive_target = archive_target.clone();
                        let rename_id = rename_id.clone();
                        let rename_target = rename_target.clone();
                        let delete_id = delete_id.clone();
                        let delete_target = delete_target.clone();
                        let menu_target = menu_target.clone();
                        let move_task_id = move_task_id.clone();
                        let current_task_project = current_task_project.clone();
                        let target_projects: Vec<(String, String)> = projects
                            .iter()
                            .filter(|p| {
                                p.id != current_task_project
                                    && !archived_pids.iter().any(|aid| aid == &p.id)
                            })
                            .map(|p| (p.id.clone(), p.name.clone()))
                            .collect();

                        bind_target(
                            widget(
                                ActionMenu::new()
                                    .trigger_icon(tabler::DOTS, "会话操作")
                                    .bare_trigger(true)
                                    .compact_trigger(true)
                                    .placement(PopoverPlacement::Right),
                            )
                            .with(move |menu| {
                                menu.add(bind_target(
                                    widget(ActionMenuItem::new("置顶会话").leading(tabler::PIN))
                                        .bind(move |item| {
                                            let is_pinned = shell
                                                .pinned_task_ids()
                                                .get()
                                                .iter()
                                                .any(|id| id == &pin_check_id);
                                            item.label = Arc::from(if is_pinned {
                                                "取消置顶"
                                            } else {
                                                "置顶会话"
                                            });
                                            item.leading = Some(if is_pinned {
                                                tabler::PINNED_OFF
                                            } else {
                                                tabler::PIN
                                            });
                                        })
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::TogglePinTask(pin_id.clone()),
                                                ),
                                            );
                                        }),
                                    pin_target.clone(),
                                ));
                                menu.add(bind_target(
                                    widget(
                                        ActionMenuItem::new("归档会话").leading(tabler::ARCHIVE),
                                    )
                                    .bind(move |item| {
                                        let is_archived = shell
                                            .archived_task_ids()
                                            .get()
                                            .iter()
                                            .any(|id| id == &archive_check_id);
                                        item.label = Arc::from(if is_archived {
                                            "取消归档"
                                        } else {
                                            "归档会话"
                                        });
                                        item.leading = Some(if is_archived {
                                            tabler::ARCHIVE_OFF
                                        } else {
                                            tabler::ARCHIVE
                                        });
                                    })
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::ToggleArchiveTask(archive_id.clone()),
                                                ),
                                            );
                                        },
                                    ),
                                    archive_target.clone(),
                                ));
                                for (target_pid, target_pname) in target_projects {
                                    let tid = move_task_id.clone();
                                    let pid = target_pid.clone();
                                    let move_target =
                                        target_ids::task_move_project_target_id(&tid, &pid);
                                    menu.add(bind_target(
                                        widget(
                                            ActionMenuItem::new(format!("移至 · {target_pname}"))
                                                .leading(tabler::FOLDER_SHARE),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        ShellMsg::MoveTaskToProject {
                                                            task_id: tid.clone(),
                                                            project_id: Some(pid.clone()),
                                                        },
                                                    ),
                                                );
                                            },
                                        ),
                                        move_target,
                                    ));
                                }
                                if !current_task_project.is_empty() {
                                    let tid = move_task_id.clone();
                                    let move_target =
                                        target_ids::task_move_project_target_id(&tid, "unscoped");
                                    menu.add(bind_target(
                                        widget(
                                            ActionMenuItem::new("移至临时对话")
                                                .leading(tabler::FOLDER_OFF),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        ShellMsg::MoveTaskToProject {
                                                            task_id: tid.clone(),
                                                            project_id: None,
                                                        },
                                                    ),
                                                );
                                            },
                                        ),
                                        move_target,
                                    ));
                                }
                                menu.add(bind_target(
                                    widget(ActionMenuItem::new("重命名").leading(tabler::PENCIL))
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::StartRenameTask(rename_id.clone()),
                                                ),
                                            );
                                        }),
                                    rename_target.clone(),
                                ));
                                menu.add(divider());
                                menu.add(bind_target(
                                    widget(
                                        ActionMenuItem::new("删除会话")
                                            .leading(tabler::TRASH)
                                            .danger(true),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::RequestConfirm(
                                                        PendingConfirmAction::DeleteTask(
                                                            delete_id.clone(),
                                                        ),
                                                    ),
                                                ),
                                            );
                                        },
                                    ),
                                    delete_target.clone(),
                                ));
                            }),
                            menu_target,
                        )
                    },
                );

                let leading = dynamic(
                    move || {
                        let is_running = conv
                            .live()
                            .generating_task_ids()
                            .get()
                            .iter()
                            .any(|id| id == &running_id)
                            || task_item.status().get() == "Running";
                        let elicitations = settings.mcp_elicitations().get();
                        let needs_attention = (shell.active_task_id().get() == attention_id
                            && (!conv.interactions().approvals().is_empty()
                                || !conv.interactions().pending_ask_users().is_empty()
                                || !conv.interactions().pending_plan_reviews().is_empty()
                                || elicitations.iter().any(|row| {
                                    row.target_task_id.is_empty()
                                        || row.target_task_id == attention_id
                                })))
                            || elicitations.iter().any(|row| {
                                !row.target_task_id.is_empty() && row.target_task_id == attention_id
                            })
                            || shell
                                .global_pending_interactions()
                                .get()
                                .iter()
                                .any(|row| row.task_id == attention_id)
                            || matches!(task_item.status().get().as_str(), "Waiting" | "Blocked");
                        let is_pinned = shell
                            .pinned_task_ids()
                            .get()
                            .iter()
                            .any(|id| id == &pinned_leading_id);
                        if needs_attention {
                            2u8
                        } else if is_running {
                            1u8
                        } else if is_pinned {
                            3u8
                        } else {
                            0u8
                        }
                    },
                    |state| match state {
                        1 => widget(
                            Spinner::new("正在运行")
                                .label_visible(false)
                                .size(type_scale::META),
                        )
                        .into_any(),
                        2 => widget(SidebarRowIcon::new(tabler::ALERT_CIRCLE)).into_any(),
                        3 => widget(SidebarRowIcon::new(tabler::PIN)).into_any(),
                        _ => widget(SidebarRowIcon::new(tabler::MESSAGE)).into_any(),
                    },
                );

                let leading_slot =
                    widget(Stack::row(0.0).align(AlignSpec::Center).shrink(0.0)).children(leading);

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
                .children((unread_dot, trailing_time));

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
                                    .padding_step(SpacingStep::Xl, SpacingStep::Xxs)
                                    .with_layout(move |layout| {
                                        if outer_indent > 0.0 {
                                            layout.padding_left =
                                                Some(LengthSpec::Px(space::XL + outer_indent));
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
                    .leading(leading_slot)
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
