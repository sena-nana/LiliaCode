use super::task_row::build_task_row;
use super::*;

pub(super) fn build_workspace_body(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let filtered_projects = computed(move || {
        let query = shell.sidebar_search().get();
        let tasks = shell.tasks().get();
        let archived_task_ids = shell.archived_task_ids().get();
        let pinned_project_ids = shell.pinned_project_ids().get();
        let archived_project_ids = shell.archived_project_ids().get();
        let msg_matches = shell.sidebar_message_matches().get();
        let mut rows: Vec<ProjectRow> = shell
            .projects()
            .get()
            .into_iter()
            .filter(|project| !archived_project_ids.iter().any(|id| id == &project.id))
            .filter(|project| {
                matches_search(&project.name, &query)
                    || tasks.iter().any(|task| {
                        task.project_id == project.id
                            && !archived_task_ids.iter().any(|id| id == &task.id)
                            && (matches_search(&task.title, &query)
                                || (!query.trim().is_empty() && msg_matches.contains_key(&task.id)))
                    })
            })
            .collect();
        rows.sort_by_key(|project| {
            if pinned_project_ids.iter().any(|id| id == &project.id) {
                0usize
            } else {
                1usize
            }
        });
        rows
    });

    let projects_section = when(
        move || {
            let query = shell.sidebar_search().get();
            query.trim().is_empty() || !filtered_projects.get().is_empty()
        },
        move || {
            let empty_hint = when(
                move || filtered_projects.get().is_empty(),
                move || {
                    widget(
                        Stack::row(0.0)
                            .padding_step(SpacingStep::Md, SpacingStep::Xs)
                            .width(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children(
                        widget(
                            Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted)
                                .truncating(),
                        )
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || {
                            if shell.sidebar_search().get().trim().is_empty() {
                                String::from("打开项目或新建对话以开始")
                            } else {
                                String::from("未找到匹配的项目")
                            }
                        }),
                    )
                },
            );

            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                each(
                    filtered_projects,
                    |project| project.id.clone(),
                    move |project| build_project_branch(store, project),
                ),
                empty_hint,
            ))
        },
    );

    let search_empty = when(
        move || {
            let query = shell.sidebar_search().get();
            if query.trim().is_empty() {
                return false;
            }
            filtered_projects.get().is_empty()
        },
        || {
            empty_state("未找到匹配会话")
                .message(Some(Arc::from("试试其他关键词或清空搜索")))
                .compact(true)
        },
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((projects_section, search_empty))
}

fn build_project_branch(store: Store<WorkbenchStore>, project: ProjectRow) -> impl IntoView {
    let shell = store.shell();
    let select_id = project.id.clone();
    let active_check_id = project.id.clone();
    let new_task_id = project.id.clone();
    let tasks_project_id = project.id.clone();

    let project_item = shell.projects().keyed(|p| p.id.clone()).at(&project.id);
    let project_id_for_rename_check = project.id.clone();
    let project_id_for_menu_rename = project.id.clone();
    let project_id_for_menu_delete = project.id.clone();
    let display_name = project.name.clone();

    let header = dynamic(
        move || shell.renaming_project_id().get() == project_id_for_rename_check,
        move |is_renaming| {
            if *is_renaming {
                let fallback_name = display_name.clone();
                build_inline_rename(
                    move || {
                        let name = project_item.name().get();
                        if name.is_empty() {
                            Arc::from(fallback_name.clone())
                        } else {
                            Arc::from(name)
                        }
                    },
                    "重命名项目",
                    "输入项目名称",
                )
                .into_any()
            } else {
                let leading = widget(SidebarRowIcon::new(BuiltinIcon::Folder));

                let select_id = select_id.clone();
                let active_check_id = active_check_id.clone();
                let new_task_id = new_task_id.clone();
                let new_task_target = target_ids::project_new_task_target_id(&project.id);
                let menu_target = target_ids::project_menu_target_id(&project.id);
                let menu_rename_id = project_id_for_menu_rename.clone();
                let menu_rename_target = target_ids::project_rename_target_id(&project.id);
                let menu_delete_id = project_id_for_menu_delete.clone();
                let menu_delete_target = target_ids::project_delete_target_id(&project.id);
                let row_target = target_ids::project_target_id(&project.id);

                let new_task_button = bind_target(
                    widget(sidebar_row_tool_button(tabler::PLUS, "在此项目中新建会话")).on_cx(
                        move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::NewTaskInProject(new_task_id.clone()),
                            ));
                        },
                    ),
                    new_task_target,
                );

                let is_default_workspace =
                    lilia_harness::is_default_workspace_project_id(&project.id);
                let menu_pin_id = project.id.clone();
                let menu_pin_check_id = project.id.clone();
                let menu_pin_target = target_ids::project_pin_target_id(&project.id);
                let menu_archive_id = project.id.clone();
                let menu_archive_check_id = project.id.clone();
                let menu_archive_target = target_ids::project_archive_target_id(&project.id);
                let project_menu = bind_target(
                    widget(
                        ActionMenu::new()
                            .trigger_icon(tabler::DOTS, "项目操作")
                            .bare_trigger(true)
                            .compact_trigger(true)
                            .placement(PopoverPlacement::Right),
                    )
                    .with(move |menu| {
                        menu.add(bind_target(
                            widget(ActionMenuItem::new("置顶项目").leading(tabler::PIN))
                                .bind(move |item| {
                                    let is_pinned = shell
                                        .pinned_project_ids()
                                        .get()
                                        .iter()
                                        .any(|id| id == &menu_pin_check_id);
                                    item.label = Arc::from(if is_pinned {
                                        "取消置顶项目"
                                    } else {
                                        "置顶项目"
                                    });
                                    item.leading = Some(if is_pinned {
                                        tabler::PINNED_OFF
                                    } else {
                                        tabler::PIN
                                    });
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::TogglePinProject(menu_pin_id.clone()),
                                    ));
                                }),
                            menu_pin_target.clone(),
                        ));
                        if !is_default_workspace {
                            menu.add(bind_target(
                                widget(ActionMenuItem::new("归档项目").leading(tabler::ARCHIVE))
                                    .bind(move |item| {
                                        let is_archived = shell
                                            .archived_project_ids()
                                            .get()
                                            .iter()
                                            .any(|id| id == &menu_archive_check_id);
                                        item.label = Arc::from(if is_archived {
                                            "取消归档项目"
                                        } else {
                                            "归档项目"
                                        });
                                        item.leading = Some(if is_archived {
                                            tabler::ARCHIVE_OFF
                                        } else {
                                            tabler::ARCHIVE
                                        });
                                    })
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ShellMsg::ToggleArchiveProject(
                                                    menu_archive_id.clone(),
                                                ),
                                            ),
                                        );
                                    }),
                                menu_archive_target.clone(),
                            ));
                        }
                        menu.add(bind_target(
                            widget(ActionMenuItem::new("重命名").leading(tabler::PENCIL)).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::StartRenameProject(menu_rename_id.clone()),
                                    ));
                                },
                            ),
                            menu_rename_target.clone(),
                        ));
                        if !is_default_workspace {
                            menu.add(divider());
                            menu.add(bind_target(
                                widget(
                                    ActionMenuItem::new("删除项目")
                                        .leading(tabler::TRASH)
                                        .danger(true),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ShellMsg::RequestConfirm(
                                                    PendingConfirmAction::DeleteProject(
                                                        menu_delete_id.clone(),
                                                    ),
                                                ),
                                            ),
                                        );
                                    },
                                ),
                                menu_delete_target.clone(),
                            ));
                        }
                    }),
                    menu_target,
                );

                let tools = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::IconTools)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((new_task_button, project_menu));

                bind_target(
                    widget(SidebarRow::new(display_name.clone()).tools_rest(RowToolsRest::Reserve))
                        .leading(leading)
                        .tools(tools)
                        .bind(move |row| {
                            let next_name = project_item.name().get();
                            if !next_name.is_empty() && row.label.as_ref() != next_name {
                                row.label = Arc::from(next_name);
                            }
                            let active_project = shell.active_project_id().get();
                            let active_task = shell.active_task_id().get();
                            row.state =
                                if active_project == active_check_id && active_task.is_empty() {
                                    SidebarRowState::Active
                                } else {
                                    SidebarRowState::Idle
                                };
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::SelectProject(select_id.clone()),
                            ));
                        }),
                    row_target,
                )
                .into_any()
            }
        },
    );

    let child_tasks = computed(move || {
        let query = shell.sidebar_search().get();
        let pinned_ids = shell.pinned_task_ids().get();
        let archived_ids = shell.archived_task_ids().get();
        let sort_mode = shell.task_sort_mode().get();
        let msg_matches = shell.sidebar_message_matches().get();
        let project_matches = matches_search(&project_item.name().get(), &query);
        let mut rows: Vec<TaskRow> = shell
            .tasks()
            .get()
            .into_iter()
            .filter(|task| {
                task.project_id == tasks_project_id
                    && !archived_ids.iter().any(|id| id == &task.id)
                    && (project_matches
                        || matches_search(&task.title, &query)
                        || (!query.trim().is_empty() && msg_matches.contains_key(&task.id)))
            })
            .collect();
        sort_sidebar_tasks(&mut rows, &pinned_ids, &sort_mode);
        rows
    });

    let children_col = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(each(
        child_tasks,
        |task| task.id.clone(),
        move |task| build_task_row(store, task, 1),
    ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((header, children_col))
}
