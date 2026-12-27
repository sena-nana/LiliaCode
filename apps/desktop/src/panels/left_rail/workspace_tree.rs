use super::activity::build_activity_section;
use super::conversation_row::build_conversation_row;
use super::*;

use std::collections::{HashMap, HashSet};

use lilia_product::same_label;
use nana_ui::runtime::view::{Computed, SidebarRowSlotsElExt, untrack};

use crate::messages::{DesktopMessage, ProjectPageMsg};
use crate::store::{
    ConversationAttention, ProjectPageStoreStoreFields, conversation_attention, sidebar_is_filtered,
};

/// Sessions a project lists before the rest folds behind "展开其余".
const PROJECT_SESSION_LIMIT: usize = 6;
/// The same for a search or chosen labels, and how many come then.
const FOUND_SESSION_LIMIT: usize = 20;
const MORE_FOUND_SESSIONS: usize = 50;

/// What the sidebar lists of the projects and their conversations, sorted.
#[derive(Clone, Default, PartialEq)]
struct Listed {
    projects: Vec<ProjectRow>,
    conversations: HashMap<String, Arc<Vec<ConversationRow>>>,
}

fn listed(store: Store<WorkbenchStore>) -> Listed {
    let shell = store.shell();
    let query = shell.sidebar_search().get();
    let tags = shell.sidebar_tags().get();
    let hits = shell.sidebar_message_matches().get();
    let is_filtered = !query.trim().is_empty() || !tags.is_empty();
    let archived: HashSet<String> = shell
        .archived_conversation_ids()
        .get()
        .into_iter()
        .collect();
    let archived_projects = shell.archived_project_ids().get();
    let mut projects = shell.projects().get();
    projects.retain(|project| !archived_projects.contains(&project.id));
    let named: HashSet<&str> = projects
        .iter()
        .filter(|project| matches_search(&project.name, &query))
        .map(|project| project.id.as_str())
        .collect();
    let mut conversations: HashMap<String, Vec<ConversationRow>> = HashMap::new();
    shell.conversations().with(|rows| {
        for row in rows {
            let has_tags = || {
                let has = |tag: &String| row.labels.iter().any(|label| same_label(label, tag));
                tags.iter().all(has)
            };
            let is_found = || {
                named.contains(row.project_id.as_str())
                    || matches_search(&row.title, &query)
                    || hits.found.contains_key(&row.id)
            };
            let is_listed = is_filtered || !row.of_workflow_run;
            if is_listed && !archived.contains(&row.id) && has_tags() && is_found() {
                let listed = conversations.entry(row.project_id.clone()).or_default();
                listed.push(row.clone());
            }
        }
    });
    let pinned = shell.pinned_conversation_ids().get();
    let sort_mode = shell.conversation_sort_mode().get();
    for rows in conversations.values_mut() {
        sort_sidebar_conversations(rows, &pinned, &sort_mode);
    }
    // Its name is not enough where tags are asked for.
    let named: HashSet<String> = named.into_iter().map(str::to_owned).collect();
    projects.retain(|project| {
        !is_filtered
            || conversations.contains_key(&project.id)
            || (tags.is_empty() && named.contains(&project.id))
    });
    let pinned_projects = shell.pinned_project_ids().get();
    projects.sort_by_key(|project| !pinned_projects.contains(&project.id));
    let conversations = conversations
        .into_iter()
        .map(|(project, rows)| (project, Arc::new(rows)))
        .collect();
    Listed {
        projects,
        conversations,
    }
}

pub(super) fn build_workspace_body(store: Store<WorkbenchStore>) -> impl IntoView {
    let listed = computed(move || listed(store));
    let projects = computed(move || listed.with(|listed| listed.projects.clone()));

    let projects_section = when(
        move || !sidebar_is_filtered(store) || projects.with(|projects| !projects.is_empty()),
        move || {
            let empty_hint = when(
                move || projects.with(Vec::is_empty),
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
                        .value(String::from("打开项目或新建对话以开始")),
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
                    projects,
                    |project| project.id.clone(),
                    move |project| build_project_branch(store, listed, project),
                ),
                empty_hint,
            ))
        },
    );

    let search_empty = when(
        move || sidebar_is_filtered(store) && projects.with(Vec::is_empty),
        move || {
            dynamic(
                move || {
                    let shell = store.shell();
                    let query = shell.sidebar_search().get();
                    shell
                        .sidebar_message_matches()
                        .with(|hits| hits.query == query.trim())
                },
                |is_answered| {
                    if *is_answered {
                        empty_state("未找到匹配会话")
                            .message(Some(Arc::from("试试其他关键词或标签")))
                            .compact(true)
                    } else {
                        empty_state("正在搜索…").compact(true)
                    }
                },
            )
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

fn build_project_branch(
    store: Store<WorkbenchStore>,
    listed: Computed<Listed>,
    project: ProjectRow,
) -> impl IntoView {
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
                let leading = widget(SidebarRowIcon::new(Icons::Folder));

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
    let found_limit = signal(FOUND_SESSION_LIMIT);
    let _start_over = watch_effect(move || {
        shell.sidebar_search().with(|_| ());
        shell.sidebar_tags().with(|_| ());
        found_limit.set_if_changed(FOUND_SESSION_LIMIT);
    });
    let show_more_target = target_ids::project_show_more_target_id(&conversations_project_id);
    let matching_conversations = computed(move || {
        listed.with(|listed| {
            let rows = listed.conversations.get(&conversations_project_id);
            rows.cloned().unwrap_or_default()
        })
    });
    // Folding never hides the open session, a pinned one, or one that needs attention.
    let child_conversations = computed(move || {
        let rows = matching_conversations.get();
        if sidebar_is_filtered(store) {
            return rows.iter().take(found_limit.get()).cloned().collect();
        }
        if show_all.get() || rows.len() <= PROJECT_SESSION_LIMIT {
            return rows.to_vec();
        }
        let active = shell.active_conversation_id().get();
        let pinned = shell.pinned_conversation_ids().get();
        let is_shown = |(at, row): &(usize, &ConversationRow)| {
            *at < PROJECT_SESSION_LIMIT
                || row.id == active
                || pinned.contains(&row.id)
                || conversation_attention(store, &row.id, row.run_state)
                    <= ConversationAttention::Unread
        };
        let rows = rows.iter().enumerate().filter(is_shown);
        rows.map(|(_, row)| row.clone()).collect::<Vec<_>>()
    });
    let hidden = computed(move || {
        let all = matching_conversations.with(|rows| rows.len());
        all - child_conversations.with(Vec::len).min(all)
    });
    let show_more = when(
        move || {
            hidden.get() > 0
                || (show_all.get()
                    && !sidebar_is_filtered(store)
                    && matching_conversations.with(|rows| rows.len()) > PROJECT_SESSION_LIMIT)
        },
        move || {
            bind_target(
                widget(SidebarRow::new("").depth(1))
                    .bind(move |row| {
                        row.label = match hidden.get() {
                            0 => Arc::from("收起"),
                            hidden => Arc::from(format!("展开其余 {hidden} 个会话")),
                        };
                        row.style.set_foreground(Some(SemanticColorRole::Muted));
                    })
                    .on(move |_: &Activate| {
                        if untrack(|| sidebar_is_filtered(store)) {
                            found_limit.update(|limit| *limit += MORE_FOUND_SESSIONS);
                        } else {
                            show_all.set(!show_all.get_untracked());
                        }
                    }),
                show_more_target.clone(),
            )
        },
    );

    let tasks_row = when(
        move || !sidebar_is_filtered(store),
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
