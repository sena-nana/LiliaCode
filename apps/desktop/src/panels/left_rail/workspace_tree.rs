use super::activity::build_activity_section;
use super::conversation_row::build_conversation_row;
use super::*;

use crate::messages::{DesktopMessage, ProjectPageMsg};
use crate::store::{ConversationAttention, ProjectPageStoreStoreFields, conversation_attention};

/// Sessions a project lists before the rest folds behind "展开其余".
const PROJECT_SESSION_LIMIT: usize = 6;

pub(super) fn build_workspace_body(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let filtered_projects = computed(move || {
        let query = shell.sidebar_search().get();
        let conversations = shell.conversations().get();
        let archived_conversation_ids = shell.archived_conversation_ids().get();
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
                    || conversations.iter().any(|conversation| {
                        conversation.project_id == project.id
                            && !archived_conversation_ids
                                .iter()
                                .any(|id| id == &conversation.id)
                            && (matches_search(&conversation.title, &query)
                                || (!query.trim().is_empty()
                                    && msg_matches.contains_key(&conversation.id)))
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
    let new_conversation_id = project.id.clone();
    let conversations_project_id = project.id.clone();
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
                let new_conversation_id = new_conversation_id.clone();
                let new_conversation_target =
                    target_ids::project_new_conversation_target_id(&project.id);
                let menu_target = target_ids::project_menu_target_id(&project.id);
                let menu_project_id = project.id.clone();
                let right_click_project_id = project.id.clone();
                let keep_tools_project_id = project.id.clone();
                let row_target = target_ids::project_target_id(&project.id);

                let new_conversation_button = bind_target(
                    widget(sidebar_row_tool_button(tabler::PLUS, "在此项目中新建会话")).on_cx(
                        move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::NewConversationInProject(new_conversation_id.clone()),
                            ));
                        },
                    ),
                    new_conversation_target,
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
                .children((new_conversation_button, project_menu));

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
                            let active_conversation = shell.active_conversation_id().get();
                            row.state = if active_project == active_check_id
                                && active_conversation.is_empty()
                                && shell.active_tab().get() != WorkbenchTab::Tasks
                            {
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
    let show_more_target = target_ids::project_show_more_target_id(&conversations_project_id);
    let matching_conversations = computed(move || {
        let query = shell.sidebar_search().get();
        let pinned_ids = shell.pinned_conversation_ids().get();
        let archived_ids = shell.archived_conversation_ids().get();
        let sort_mode = shell.conversation_sort_mode().get();
        let msg_matches = shell.sidebar_message_matches().get();
        let project_matches = matches_search(&project_item.name().get(), &query);
        let mut rows: Vec<ConversationRow> = shell
            .conversations()
            .get()
            .into_iter()
            .filter(|conversation| {
                conversation.project_id == conversations_project_id
                    && !archived_ids.iter().any(|id| id == &conversation.id)
                    && (project_matches
                        || matches_search(&conversation.title, &query)
                        || (!query.trim().is_empty() && msg_matches.contains_key(&conversation.id)))
            })
            .collect();
        sort_sidebar_conversations(&mut rows, &pinned_ids, &sort_mode);
        rows
    });
    // Folding never hides the open session, a pinned one, or one that needs attention, and a
    // search always shows every match.
    let child_conversations = computed(move || {
        let mut rows = matching_conversations.get();
        if !shell.sidebar_search().get().trim().is_empty() {
            return rows;
        }
        if show_all.get() || rows.len() <= PROJECT_SESSION_LIMIT {
            return rows;
        }
        let active = shell.active_conversation_id().get();
        let pinned = shell.pinned_conversation_ids().get();
        let mut index = 0;
        rows.retain(|conversation| {
            index += 1;
            index <= PROJECT_SESSION_LIMIT
                || conversation.id == active
                || pinned.contains(&conversation.id)
                || conversation_attention(store, &conversation.id, conversation.run_state)
                    <= ConversationAttention::Unread
        });
        rows
    });
    let show_more = when(
        move || {
            shell.sidebar_search().get().trim().is_empty()
                && matching_conversations.get().len() > PROJECT_SESSION_LIMIT
                && (show_all.get()
                    || child_conversations.get().len() < matching_conversations.get().len())
        },
        move || {
            bind_target(
                widget(SidebarRow::new("").depth(1))
                    .bind(move |row| {
                        row.label = if show_all.get() {
                            Arc::from("收起")
                        } else {
                            let hidden = matching_conversations
                                .get()
                                .len()
                                .saturating_sub(child_conversations.get().len());
                            Arc::from(format!("展开其余 {hidden} 个会话"))
                        };
                        row.style.foreground = Some(SemanticColorRole::Muted);
                    })
                    .on(move |_: &Activate| show_all.set(!show_all.get_untracked())),
                show_more_target.clone(),
            )
        },
    );

    let tasks_row = when(
        move || shell.sidebar_search().get().trim().is_empty(),
        move || build_tasks_row(store, &tasks_project_id),
    );

    let children_col = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        tasks_row,
        each(
            child_conversations,
            |conversation| conversation.id.clone(),
            move |conversation| build_conversation_row(store, conversation, 1),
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

fn build_tasks_row(store: Store<WorkbenchStore>, project_id: &str) -> impl IntoView + use<> {
    let page = store.project_page();
    let (counted, shown, opened) = (
        project_id.to_owned(),
        project_id.to_owned(),
        project_id.to_owned(),
    );
    let count = move || {
        page.tasks().with(|tasks| {
            let tasks = tasks
                .iter()
                .filter(|task| task.project_id.as_str() == counted && !task.archived);
            match tasks.count() {
                0 => String::new(),
                count => count.to_string(),
            }
        })
    };
    bind_target(
        widget(SidebarRow::new("任务与里程碑").depth(1))
            .leading(widget(SidebarRowIcon::new(tabler::LIST)))
            .trailing(
                widget(
                    Text::new("")
                        .role(TypeRole::Meta)
                        .color(SemanticColorRole::Muted)
                        .nowrap(true),
                )
                .value(count),
            )
            .bind(move |row| {
                let is_open = store.shell().active_tab().get() == WorkbenchTab::Tasks
                    && page.project_id().get() == shown;
                row.state = if is_open {
                    SidebarRowState::Active
                } else {
                    SidebarRowState::Idle
                };
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ProjectPageMsg::Open(opened.clone())));
            }),
        target_ids::project_tasks_target_id(project_id),
    )
}
