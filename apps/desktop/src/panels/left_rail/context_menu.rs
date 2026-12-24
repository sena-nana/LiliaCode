use std::sync::Arc;

use lilia_contracts::ConversationId;
use lilia_product::TaskChange;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, divider, dynamic, widget,
};
use nana_ui::runtime::{
    ActionMenuItem, Activate, AnchoredActionMenu, AnchoredMenuDismissed, LengthSpec, ScrollAxes,
    ScrollView, Stack,
};
use nana_ui::theme::SpacingStep;

use super::label_menu::build_label_items;
use crate::messages::{DesktopMessage, PendingConfirmAction, ProjectPageMsg, ShellMsg};
use crate::store::{
    ProjectPageStoreStoreFields, ProjectRow, ShellStoreStoreFields, SidebarMenuKind,
    WorkbenchStore, WorkbenchStoreStoreFields, is_open,
};
use crate::target_ids::{self, bind_target};

const LINK_TASK_SUBVIEW: &str = "link-task";
const LABELS_SUBVIEW: &str = "labels";
const TASK_CHOICES_MAX_HEIGHT_PX: f32 = 280.0;

/// Whether a conversation belongs to a task, and to which it could be linked.
#[derive(Clone, PartialEq)]
enum TaskLink {
    To { task_id: String },
    None { choices: Vec<(String, String)> },
}

impl TaskLink {
    fn of(store: Store<WorkbenchStore>, conversation_id: &str, project_id: &str) -> Self {
        let page = store.project_page();
        let linked = page
            .conversation_tasks()
            .with(|links| links.get(conversation_id).cloned());
        if let Some(task_id) = linked {
            return Self::To { task_id };
        }
        let choices = page.tasks().with(|tasks| {
            tasks
                .iter()
                .filter(|task| task.project_id.as_str() == project_id && is_open(task))
                .map(|task| (task.id.as_str().to_owned(), task.title.clone()))
                .collect()
        });
        Self::None { choices }
    }
}

pub(super) fn back_item() -> impl IntoView {
    bind_target(
        widget(
            ActionMenuItem::new("返回")
                .leading(tabler::ARROW_LEFT)
                .keep_open(true),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(
                ShellMsg::SetSidebarContextMenuSubview(String::new()),
            ));
        }),
        target_ids::SIDEBAR_CONTEXT_MENU_BACK,
    )
}

fn build_task_items(conversation_id: &str, link: &TaskLink) -> Vec<AnyView> {
    let id = conversation_id.to_owned();
    match link {
        TaskLink::To { task_id } => {
            let task_id = task_id.clone();
            vec![
                bind_target(
                    widget(ActionMenuItem::new("取消关联任务").leading(tabler::UNLINK)).on_cx(
                        move |_, _: &Activate, cx| {
                            if let Ok(conversation) = ConversationId::new(&id) {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ProjectPageMsg::Change {
                                        task_id: task_id.clone(),
                                        change: TaskChange::UnlinkConversation(conversation),
                                    },
                                ));
                            }
                        },
                    ),
                    target_ids::conversation_unlink_task_target_id(conversation_id),
                )
                .into_any(),
            ]
        }
        TaskLink::None { choices } => {
            let mut items = vec![
                bind_target(
                    widget(ActionMenuItem::new("转为任务").leading(tabler::PLUS)).on_cx(
                        move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ProjectPageMsg::TaskFromConversation(id.clone()),
                            ));
                        },
                    ),
                    target_ids::conversation_to_task_target_id(conversation_id),
                )
                .into_any(),
            ];
            if !choices.is_empty() {
                items.push(
                    bind_target(
                        widget(
                            ActionMenuItem::new("关联到已有任务…")
                                .leading(tabler::LIST)
                                .keep_open(true),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ShellMsg::SetSidebarContextMenuSubview(
                                    LINK_TASK_SUBVIEW.to_owned(),
                                ),
                            ));
                        }),
                        target_ids::conversation_link_task_target_id(conversation_id),
                    )
                    .into_any(),
                );
            }
            items
        }
    }
}

pub fn build_sidebar_context_menu(
    store: Store<WorkbenchStore>,
    menu_ref: EntityRef<AnchoredActionMenu>,
) -> impl IntoView {
    let shell = store.shell();
    let content = dynamic(
        move || {
            let kind = shell.sidebar_menu_kind().get();
            let target_id = shell.sidebar_menu_target_id().get();
            let subview = shell.sidebar_menu_subview().get();
            let projects = shell.projects().get();
            let archived_pids = shell.archived_project_ids().get();
            let current_conversation_project =
                if kind == SidebarMenuKind::Conversation && !target_id.is_empty() {
                    shell
                        .conversations()
                        .get()
                        .into_iter()
                        .find(|t| t.id == target_id)
                        .map(|t| t.project_id)
                        .unwrap_or_default()
                } else {
                    String::new()
                };
            let task_link = (kind == SidebarMenuKind::Conversation)
                .then(|| TaskLink::of(store, &target_id, &current_conversation_project));
            (
                kind,
                target_id,
                subview,
                projects,
                archived_pids,
                current_conversation_project,
                task_link,
            )
        },
        move |(
            kind,
            target_id,
            subview,
            projects,
            archived_pids,
            current_conversation_project,
            task_link,
        )| {
            if *kind == SidebarMenuKind::None || target_id.is_empty() {
                return ().into_any();
            }
            match *kind {
                SidebarMenuKind::None => ().into_any(),
                SidebarMenuKind::Project => {
                    build_project_context_items(store, target_id).into_any()
                }
                SidebarMenuKind::Conversation => build_conversation_context_items(
                    store,
                    target_id,
                    subview,
                    projects,
                    archived_pids,
                    current_conversation_project,
                    task_link.as_ref(),
                )
                .into_any(),
            }
        },
    );

    bind_target(
        widget(AnchoredActionMenu::new(0.0, 0.0).open(false))
            .entity_ref(menu_ref)
            .on_cx(|_, _: &AnchoredMenuDismissed, cx| {
                cx.dispatch_program_all(DesktopMessage::from(
                    ShellMsg::MarkSidebarContextMenuClosed,
                ));
            })
            .children(content),
        target_ids::SIDEBAR_CONTEXT_MENU,
    )
}

pub(super) fn menu_items_column() -> Stack {
    Stack::column(0.0)
        .gap_step(SpacingStep::Xxs)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

fn build_project_context_items(store: Store<WorkbenchStore>, project_id: &str) -> impl IntoView {
    let shell = store.shell();
    let is_default_workspace = lilia_harness::is_default_workspace_project_id(project_id);
    let pid_new_conversation = project_id.to_owned();
    let pid_pin = project_id.to_owned();
    let pid_pin_check = project_id.to_owned();
    let pid_rename = project_id.to_owned();
    let pid_settings = project_id.to_owned();
    let pid_open_dir = project_id.to_owned();
    let pid_archive_all = project_id.to_owned();
    let pid_archive_all_check = project_id.to_owned();
    let pid_delete = project_id.to_owned();

    let new_conversation_item = bind_target(
        widget(ActionMenuItem::new("创建新对话").leading(tabler::MESSAGE_PLUS)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::NewConversationInProject(
                    pid_new_conversation.clone(),
                )));
            },
        ),
        target_ids::project_menu_new_conversation_target_id(project_id),
    );

    let pin_item = bind_target(
        widget(ActionMenuItem::new("置顶工作区").leading(tabler::PIN))
            .bind(move |item| {
                let is_pinned = shell
                    .pinned_project_ids()
                    .get()
                    .iter()
                    .any(|id| id == &pid_pin_check);
                item.label = Arc::from(if is_pinned {
                    "取消置顶工作区"
                } else {
                    "置顶工作区"
                });
                item.leading = Some(if is_pinned {
                    tabler::PINNED_OFF
                } else {
                    tabler::PIN
                });
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::TogglePinProject(
                    pid_pin.clone(),
                )));
            }),
        target_ids::project_pin_target_id(project_id),
    );

    let rename_item = bind_target(
        widget(ActionMenuItem::new("重命名工作区").leading(tabler::PENCIL)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::StartRenameProject(
                    pid_rename.clone(),
                )));
            },
        ),
        target_ids::project_rename_target_id(project_id),
    );

    let settings_item = bind_target(
        widget(ActionMenuItem::new("工作区设置").leading(tabler::SETTINGS)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::OpenWorkspaceSettings(
                    pid_settings.clone(),
                )));
            },
        ),
        target_ids::project_settings_target_id(project_id),
    );

    let open_dir_item = bind_target(
        widget(ActionMenuItem::new("打开工作区目录").leading(tabler::FOLDER_OPEN)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::OpenProjectDirectory(
                    pid_open_dir.clone(),
                )));
            },
        ),
        target_ids::project_open_dir_target_id(project_id),
    );

    let archive_all_item = bind_target(
        widget(ActionMenuItem::new("归档全部对话").leading(tabler::ARCHIVE))
            .bind(move |item| {
                let archived_ids = shell.archived_conversation_ids().get();
                let active_count = shell
                    .conversations()
                    .get()
                    .iter()
                    .filter(|t| {
                        t.project_id == pid_archive_all_check
                            && !archived_ids.iter().any(|aid| aid == &t.id)
                    })
                    .count();
                item.disabled = active_count == 0;
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::RequestConfirm(
                    PendingConfirmAction::ArchiveAllProjectConversations(pid_archive_all.clone()),
                )));
            }),
        target_ids::project_archive_all_conversations_target_id(project_id),
    );

    let delete_target = target_ids::project_delete_target_id(project_id);
    widget(menu_items_column()).with(move |col| {
        col.add(new_conversation_item);
        col.add(pin_item);
        col.add(rename_item);
        col.add(settings_item);
        col.add(open_dir_item);
        col.add(divider());
        col.add(archive_all_item);
        if !is_default_workspace {
            let pid = pid_delete.clone();
            col.add(bind_target(
                widget(
                    ActionMenuItem::new("删除工作区")
                        .leading(tabler::TRASH)
                        .danger(true),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::RequestConfirm(
                        PendingConfirmAction::DeleteProject(pid.clone()),
                    )));
                }),
                delete_target.clone(),
            ));
        }
    })
}

fn build_conversation_context_items(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
    subview: &str,
    projects: &[ProjectRow],
    archived_pids: &[String],
    current_conversation_project: &str,
    task_link: Option<&TaskLink>,
) -> impl IntoView {
    let shell = store.shell();
    let other_projects: Vec<(String, String)> = projects
        .iter()
        .filter(|p| {
            p.id != current_conversation_project && !archived_pids.iter().any(|aid| aid == &p.id)
        })
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();

    if let Some(TaskLink::None { choices }) = task_link
        && subview == LINK_TASK_SUBVIEW
    {
        let (conversation_id, choices) = (conversation_id.to_owned(), choices.clone());
        return widget(menu_items_column()).with(move |col| {
            col.add(back_item());
            col.add(divider());
            let rows = widget(menu_items_column()).with(move |col| {
                for (task_id, title) in choices {
                    let (conversation_id, target) = (
                        conversation_id.clone(),
                        target_ids::link_task_choice_target_id(&task_id),
                    );
                    col.add(bind_target(
                        widget(ActionMenuItem::new(title)).on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ProjectPageMsg::LinkConversation {
                                    conversation_id: conversation_id.clone(),
                                    task_id: task_id.clone(),
                                },
                            ));
                        }),
                        target,
                    ));
                }
            });
            col.add(
                widget(
                    ScrollView::new(ScrollAxes::Vertical)
                        .label("任务")
                        .with_layout(|layout| {
                            layout.width = Some(LengthSpec::Fill);
                            layout.min_width = Some(LengthSpec::Px(0.0));
                            layout.max_height = Some(LengthSpec::Px(TASK_CHOICES_MAX_HEIGHT_PX));
                        }),
                )
                .children(rows),
            );
        });
    }

    if subview == LABELS_SUBVIEW {
        let items = build_label_items(store, conversation_id);
        return widget(menu_items_column()).with(move |col| {
            col.add(items);
        });
    }

    if subview == "continue-workspace" {
        let tid = conversation_id.to_owned();
        return widget(menu_items_column()).with(move |col| {
            col.add(back_item());
            col.add(divider());
            for (target_pid, target_pname) in &other_projects {
                let conversation_id_owned = tid.clone();
                let project_id_owned = target_pid.clone();
                let target_id = target_ids::conversation_move_project_target_id(
                    &conversation_id_owned,
                    &project_id_owned,
                );
                col.add(bind_target(
                    widget(ActionMenuItem::new(target_pname.clone()).leading(tabler::FOLDER))
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ShellMsg::ContinueConversationInProject {
                                    conversation_id: conversation_id_owned.clone(),
                                    project_id: project_id_owned.clone(),
                                },
                            ));
                        }),
                    target_id,
                ));
            }
        });
    }

    let tid_pin = conversation_id.to_owned();
    let tid_pin_check = conversation_id.to_owned();
    let tid_rename = conversation_id.to_owned();
    let tid_fork = conversation_id.to_owned();
    let tid_open_win = conversation_id.to_owned();
    let tid_copy_id = conversation_id.to_owned();
    let tid_archive = conversation_id.to_owned();
    let tid_delete = conversation_id.to_owned();
    let continue_target = target_ids::conversation_continue_workspace_target_id(conversation_id);

    let pin_item = bind_target(
        widget(ActionMenuItem::new("置顶").leading(tabler::PIN))
            .bind(move |item| {
                let is_pinned = shell
                    .pinned_conversation_ids()
                    .get()
                    .iter()
                    .any(|id| id == &tid_pin_check);
                item.label = Arc::from(if is_pinned { "取消置顶" } else { "置顶" });
                item.leading = Some(if is_pinned {
                    tabler::PINNED_OFF
                } else {
                    tabler::PIN
                });
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::TogglePinConversation(
                    tid_pin.clone(),
                )));
            }),
        target_ids::conversation_pin_target_id(conversation_id),
    );

    let rename_item = bind_target(
        widget(ActionMenuItem::new("重命名").leading(tabler::PENCIL)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::StartRenameConversation(
                    tid_rename.clone(),
                )));
            },
        ),
        target_ids::conversation_rename_target_id(conversation_id),
    );

    let labels_item = bind_target(
        widget(
            ActionMenuItem::new("标签")
                .leading(tabler::TAG)
                .keep_open(true),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(
                ShellMsg::SetSidebarContextMenuSubview(LABELS_SUBVIEW.to_owned()),
            ));
        }),
        target_ids::conversation_labels_target_id(conversation_id),
    );

    let fork_item = bind_target(
        widget(ActionMenuItem::new("分叉").leading(tabler::GIT_BRANCH)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ForkConversation(
                    tid_fork.clone(),
                )));
            },
        ),
        target_ids::conversation_fork_target_id(conversation_id),
    );

    let open_window_item = bind_target(
        widget(ActionMenuItem::new("在独立窗口打开").leading(tabler::APP_WINDOW)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(
                    ShellMsg::OpenConversationInNewWindow(tid_open_win.clone()),
                ));
            },
        ),
        target_ids::conversation_open_window_target_id(conversation_id),
    );

    let copy_id_item = bind_target(
        widget(ActionMenuItem::new("复制 ID").leading(tabler::COPY)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CopyConversationId(
                    tid_copy_id.clone(),
                )));
            },
        ),
        target_ids::conversation_copy_id_target_id(conversation_id),
    );

    let archive_item = bind_target(
        widget(ActionMenuItem::new("归档").leading(tabler::ARCHIVE)).on_cx(
            move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleArchiveConversation(
                    tid_archive.clone(),
                )));
            },
        ),
        target_ids::conversation_archive_target_id(conversation_id),
    );

    let delete_item = bind_target(
        widget(
            ActionMenuItem::new("删除")
                .leading(tabler::TRASH)
                .danger(true),
        )
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(ShellMsg::RequestConfirm(
                PendingConfirmAction::DeleteConversation(tid_delete.clone()),
            )));
        }),
        target_ids::conversation_delete_target_id(conversation_id),
    );

    let has_other_projects = !other_projects.is_empty();
    let task_items = task_link.map(|link| build_task_items(conversation_id, link));
    widget(menu_items_column()).with(move |col| {
        if let Some(task_items) = task_items {
            for item in task_items {
                col.add(item);
            }
            col.add(divider());
        }
        col.add(pin_item);
        col.add(rename_item);
        col.add(labels_item);
        col.add(fork_item);
        if has_other_projects {
            col.add(bind_target(
                widget(
                    ActionMenuItem::new("在另一个工作区继续")
                        .leading(tabler::FOLDER_SHARE)
                        .keep_open(true),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ShellMsg::SetSidebarContextMenuSubview(String::from("continue-workspace")),
                    ));
                }),
                continue_target.clone(),
            ));
        }
        col.add(open_window_item);
        col.add(divider());
        col.add(copy_id_item);
        col.add(divider());
        col.add(archive_item);
        col.add(delete_item);
    })
}
