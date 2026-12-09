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

    let archived_projects = computed(move || {
        let query = shell.sidebar_search().get();
        let tasks = shell.tasks().get();
        let archived_project_ids = shell.archived_project_ids().get();
        let msg_matches = shell.sidebar_message_matches().get();
        shell
            .projects()
            .get()
            .into_iter()
            .filter(|project| archived_project_ids.iter().any(|id| id == &project.id))
            .filter(|project| {
                matches_search(&project.name, &query)
                    || tasks.iter().any(|task| {
                        task.project_id == project.id
                            && (matches_search(&task.title, &query)
                                || (!query.trim().is_empty() && msg_matches.contains_key(&task.id)))
                    })
            })
            .collect::<Vec<ProjectRow>>()
    });

    let projects_section = when(
        move || {
            let query = shell.sidebar_search().get();
            query.trim().is_empty() || !filtered_projects.get().is_empty()
        },
        move || {
            let header_row = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .padding_step(SpacingStep::Md, SpacingStep::Xxs)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("项目")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Bold)
                        .color(SemanticColorRole::Faint),
                ),
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Faint),
                )
                .value(move || {
                    let count = shell.projects().len();
                    if count == 0 {
                        String::new()
                    } else {
                        count.to_string()
                    }
                }),
                widget(Stack::spacer()),
                bind_target(
                    widget(sidebar_section_tool_button(
                        tabler::FOLDER_PLUS,
                        "打开本地项目目录 (Ctrl+O)",
                    ))
                    .flex_shrink(0.0),
                    target_ids::PROJECT_OPEN,
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::PickProjectFolder,
                    ));
                }),
            ));

            let empty_hint = when(
                move || filtered_projects.get().is_empty(),
                move || {
                    widget(
                        Stack::row(0.0)
                            .padding_step(SpacingStep::Md, SpacingStep::Xs)
                            .width(LengthSpec::Fill),
                    )
                    .children(
                        widget(
                            Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        )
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
                header_row,
                each(
                    filtered_projects,
                    |project| project.id.clone(),
                    move |project| build_project_branch(store, project),
                ),
                empty_hint,
            ))
        },
    );

    let temp_tasks = computed(move || {
        let query = shell.sidebar_search().get();
        let pinned_ids = shell.pinned_task_ids().get();
        let archived_ids = shell.archived_task_ids().get();
        let sort_mode = shell.task_sort_mode().get();
        let msg_matches = shell.sidebar_message_matches().get();
        let mut rows: Vec<TaskRow> = shell
            .tasks()
            .get()
            .into_iter()
            .filter(|task| {
                task.project_id.is_empty()
                    && !archived_ids.iter().any(|id| id == &task.id)
                    && (matches_search(&task.title, &query)
                        || (!query.trim().is_empty() && msg_matches.contains_key(&task.id)))
            })
            .collect();
        sort_sidebar_tasks(&mut rows, &pinned_ids, &sort_mode);
        rows
    });

    let temp_section = when(
        move || !temp_tasks.get().is_empty(),
        move || {
            widget(SidebarSection::new("临时对话")).children(each(
                temp_tasks,
                |task| task.id.clone(),
                move |task| build_task_row(store, task, 0),
            ))
        },
    );

    let archived_tasks = computed(move || {
        let query = shell.sidebar_search().get();
        let pinned_ids = shell.pinned_task_ids().get();
        let archived_ids = shell.archived_task_ids().get();
        let sort_mode = shell.task_sort_mode().get();
        let msg_matches = shell.sidebar_message_matches().get();
        let mut rows: Vec<TaskRow> = shell
            .tasks()
            .get()
            .into_iter()
            .filter(|task| {
                archived_ids.iter().any(|id| id == &task.id)
                    && (matches_search(&task.title, &query)
                        || (!query.trim().is_empty() && msg_matches.contains_key(&task.id)))
            })
            .collect();
        sort_sidebar_tasks(&mut rows, &pinned_ids, &sort_mode);
        rows
    });

    let archived_section = when(
        move || !archived_tasks.get().is_empty(),
        move || {
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                divider(),
                bind_target(
                    widget(
                        SidebarSection::new("已归档")
                            .collapsible(true)
                            .expanded(false),
                    )
                    .bind(move |section| {
                        let force_open = !shell.sidebar_search().get().trim().is_empty()
                            || shell.archived_section_expanded().get();
                        if force_open && !section.state.expanded() {
                            section.state = SidebarSectionState::new(true);
                            section.animation_progress = 1.0;
                        }
                        section.count = Some(archived_tasks.get().len());
                    })
                    .children(each(
                        archived_tasks,
                        |task| task.id.clone(),
                        move |task| build_task_row(store, task, 1),
                    )),
                    target_ids::SIDEBAR_ARCHIVED_TOGGLE,
                ),
            ))
        },
    );

    let archived_projects_section = when(
        move || !archived_projects.get().is_empty(),
        move || {
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                divider(),
                widget(
                    SidebarSection::new("已归档项目")
                        .collapsible(true)
                        .expanded(false),
                )
                .bind(move |section| {
                    let force_open = !shell.sidebar_search().get().trim().is_empty()
                        || shell.archived_projects_expanded().get();
                    if force_open && !section.state.expanded() {
                        section.state = SidebarSectionState::new(true);
                        section.animation_progress = 1.0;
                    }
                    section.count = Some(archived_projects.get().len());
                })
                .children(each(
                    archived_projects,
                    |project| project.id.clone(),
                    move |project| build_project_branch(store, project),
                )),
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
                && archived_projects.get().is_empty()
                && temp_tasks.get().is_empty()
                && archived_tasks.get().is_empty()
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
    .children((
        projects_section,
        temp_section,
        archived_section,
        archived_projects_section,
        search_empty,
    ))
}

fn build_project_branch(store: Store<WorkbenchStore>, project: ProjectRow) -> impl IntoView {
    let shell = store.shell();
    let project_id = project.id.clone();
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
                let collapse_id = project.id.clone();
                let collapse_icon_id = project.id.clone();
                let collapse_label_id = project.id.clone();
                let collapse_tip_id = project.id.clone();
                let collapse_target = target_ids::project_collapse_target_id(&project.id);

                let collapse_button = bind_target(
                    widget(sidebar_row_tool_button(
                        tabler::CHEVRON_DOWN,
                        "折叠项目会话",
                    ))
                    .flex_shrink(0.0)
                    .icon(move || {
                        let collapsed = shell
                            .collapsed_project_ids()
                            .get()
                            .iter()
                            .any(|id| id == &collapse_icon_id);
                        if collapsed {
                            tabler::CHEVRON_RIGHT
                        } else {
                            tabler::CHEVRON_DOWN
                        }
                    })
                    .label(move || {
                        let collapsed = shell
                            .collapsed_project_ids()
                            .get()
                            .iter()
                            .any(|id| id == &collapse_label_id);
                        if collapsed {
                            Arc::from("展开项目会话")
                        } else {
                            Arc::from("折叠项目会话")
                        }
                    })
                    .tooltip(move || {
                        let collapsed = shell
                            .collapsed_project_ids()
                            .get()
                            .iter()
                            .any(|id| id == &collapse_tip_id);
                        if collapsed {
                            Some(Arc::from("展开项目会话"))
                        } else {
                            Some(Arc::from("折叠项目会话"))
                        }
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::ToggleProjectCollapse(collapse_id.clone()),
                        ));
                    }),
                    collapse_target,
                );

                let leading = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((
                    collapse_button,
                    widget(SidebarRowIcon::new(BuiltinIcon::Folder)),
                ));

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
                    .children((
                        bind_target(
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
                            menu_pin_target,
                        ),
                        bind_target(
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
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::ToggleArchiveProject(menu_archive_id.clone()),
                                    ));
                                }),
                            menu_archive_target,
                        ),
                        bind_target(
                            widget(ActionMenuItem::new("重命名").leading(tabler::PENCIL)).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::StartRenameProject(menu_rename_id.clone()),
                                    ));
                                },
                            ),
                            menu_rename_target,
                        ),
                        divider(),
                        bind_target(
                            widget(
                                ActionMenuItem::new("删除项目")
                                    .leading(tabler::TRASH)
                                    .danger(true),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(PendingConfirmAction::DeleteProject(
                                        menu_delete_id.clone(),
                                    )),
                                ));
                            }),
                            menu_delete_target,
                        ),
                    )),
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
                            let task_belongs_to_project = !active_task.is_empty()
                                && shell.tasks().get().iter().any(|task| {
                                    task.id == active_task && task.project_id == active_check_id
                                });
                            row.state = if task_belongs_to_project {
                                SidebarRowState::AncestorActive
                            } else if active_project == active_check_id && active_task.is_empty() {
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
        let searching = !query.trim().is_empty();
        let is_collapsed = shell
            .collapsed_project_ids()
            .get()
            .iter()
            .any(|id| id == &tasks_project_id);
        if is_collapsed && !searching {
            return Vec::new();
        }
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
    .visible(move || {
        !shell.sidebar_search().get().trim().is_empty()
            || !shell
                .collapsed_project_ids()
                .get()
                .iter()
                .any(|id| id == &project_id)
    })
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
