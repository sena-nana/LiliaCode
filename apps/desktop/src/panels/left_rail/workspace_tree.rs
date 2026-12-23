use super::activity::build_activity_section;
use super::task_row::build_task_row;
use super::*;

use crate::store::{TaskAttention, task_attention};

/// Sessions a project lists before the rest folds behind "展开其余".
const PROJECT_SESSION_LIMIT: usize = 6;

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
    .children((
        build_activity_section(store),
        projects_section,
        search_empty,
    ))
}

fn build_project_branch(store: Store<WorkbenchStore>, project: ProjectRow) -> impl IntoView {
    let shell = store.shell();
    let select_id = project.id.clone();
    let active_check_id = project.id.clone();
    let new_task_id = project.id.clone();
    let tasks_project_id = project.id.clone();

    let project_item = shell.projects().keyed(|p| p.id.clone()).at(&project.id);
    let project_id_for_rename_check = project.id.clone();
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
                let menu_project_id = project.id.clone();
                let right_click_project_id = project.id.clone();
                let keep_tools_project_id = project.id.clone();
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

                let project_menu = bind_target(
                    widget(sidebar_row_tool_button(tabler::DOTS, "工作区操作")).on_cx(
                        move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::OpenSidebarContextMenu {
                                    kind: SidebarMenuKind::Project,
                                    target_id: menu_project_id.clone(),
                                    anchor: None,
                                },
                            ));
                        },
                    ),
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
                            row.keep_tools = shell.sidebar_menu_kind().get()
                                == SidebarMenuKind::Project
                                && shell.sidebar_menu_target_id().get() == keep_tools_project_id;
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::SelectProject(select_id.clone()),
                            ));
                        })
                        .on_cx(move |_, press: &SecondaryPress, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::OpenSidebarContextMenu {
                                    kind: SidebarMenuKind::Project,
                                    target_id: right_click_project_id.clone(),
                                    anchor: Some((press.x, press.y)),
                                },
                            ));
                        }),
                    row_target,
                )
                .into_any()
            }
        },
    );

    let show_all = signal(false);
    let show_more_target = target_ids::project_show_more_target_id(&tasks_project_id);
    let matching_tasks = computed(move || {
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
    // Folding never hides the open session, a pinned one, or one that needs attention, and a
    // search always shows every match.
    let child_tasks = computed(move || {
        let mut rows = matching_tasks.get();
        if !shell.sidebar_search().get().trim().is_empty() {
            return rows;
        }
        if show_all.get() || rows.len() <= PROJECT_SESSION_LIMIT {
            return rows;
        }
        let active = shell.active_task_id().get();
        let pinned = shell.pinned_task_ids().get();
        let mut index = 0;
        rows.retain(|task| {
            index += 1;
            index <= PROJECT_SESSION_LIMIT
                || task.id == active
                || pinned.contains(&task.id)
                || task_attention(store, &task.id, task.run_state) <= TaskAttention::Unread
        });
        rows
    });
    let show_more = when(
        move || {
            shell.sidebar_search().get().trim().is_empty()
                && matching_tasks.get().len() > PROJECT_SESSION_LIMIT
                && (show_all.get() || child_tasks.get().len() < matching_tasks.get().len())
        },
        move || {
            bind_target(
                widget(SidebarRow::new("").depth(1))
                    .bind(move |row| {
                        row.label = if show_all.get() {
                            Arc::from("收起")
                        } else {
                            let hidden = matching_tasks
                                .get()
                                .len()
                                .saturating_sub(child_tasks.get().len());
                            Arc::from(format!("展开其余 {hidden} 个会话"))
                        };
                        row.style.foreground = Some(SemanticColorRole::Muted);
                    })
                    .on(move |_: &Activate| show_all.set(!show_all.get_untracked())),
                show_more_target.clone(),
            )
        },
    );

    let children_col = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        each(
            child_tasks,
            |task| task.id.clone(),
            move |task| build_task_row(store, task, 1),
        ),
        show_more,
    ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((header, children_col))
}
