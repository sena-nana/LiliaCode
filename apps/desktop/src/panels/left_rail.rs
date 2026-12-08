use std::sync::{Arc, Mutex};

use nana_ui::Icon as BuiltinIcon;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, computed, divider, dynamic, each, empty_state,
    inline_edit_field, node_ref, on_cleanup, on_mount, search_input, signal, use_context,
    watch_effect, when, widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, ControlSize, Entity, IconButton,
    LengthSpec, PopoverPlacement, RowToolsRest, SemanticColorRole, SettingsBack, SettingsSidebar,
    SettingsTabSelected, SidebarFrame, SidebarRow, SidebarRowIcon, SidebarRowState, SidebarRowTone,
    SidebarSection, SidebarSectionState, Spinner, StableNodeId, Stack, Text,
    sidebar_row_depth_inset, sidebar_row_tool_button, sidebar_section_tool_button,
};
use nana_ui::theme::{
    RadiusTier, SpacingRole, SpacingStep, TextWeight, TypeRole, space, type_scale,
};

use crate::actions::ACTION_NEW_TASK;
use crate::messages::{ConversationMsg, PendingConfirmAction, SettingsMsg, ShellMsg};
use crate::panels::settings::{settings_model, settings_section_from_tab_id, settings_state_for};
use crate::store::{
    ConversationStoreStoreFields, ProjectRow, ProjectRowStoreFields, SettingsStoreStoreFields,
    ShellStoreStoreFields, TaskRow, TaskRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};
use crate::target_ids::{self, TargetRegistry, bind_target};
use crate::view::DesktopDispatcher;

fn matches_search(haystack: &str, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    haystack.to_lowercase().contains(&trimmed.to_lowercase())
}

pub(crate) fn format_relative_time_compact(updated_at_ms: i64, now_ms: i64) -> String {
    if updated_at_ms <= 0 {
        return String::new();
    }
    let elapsed_secs = now_ms.saturating_sub(updated_at_ms).max(0) / 1000;
    if elapsed_secs < 60 {
        String::from("刚刚")
    } else if elapsed_secs < 3600 {
        format!("{}m", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("{}h", elapsed_secs / 3600)
    } else if elapsed_secs < 86_400 * 30 {
        format!("{}d", elapsed_secs / 86_400)
    } else {
        format!("{}mo", elapsed_secs / (86_400 * 30))
    }
}

pub(crate) fn sort_sidebar_tasks(tasks: &mut [TaskRow], pinned_ids: &[String], sort_mode: &str) {
    tasks.sort_by(|a, b| {
        let a_pinned = pinned_ids.iter().any(|id| id == &a.id);
        let b_pinned = pinned_ids.iter().any(|id| id == &b.id);
        b_pinned
            .cmp(&a_pinned)
            .then_with(|| {
                if sort_mode == "title" {
                    a.title
                        .to_lowercase()
                        .cmp(&b.title.to_lowercase())
                        .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                } else {
                    b.updated_at_ms
                        .cmp(&a.updated_at_ms)
                        .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                }
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

pub fn build_left_rail(store: Store<WorkbenchStore>) -> impl IntoView {
    let show_workspace = move || {
        store.shell().sidebar_visible().get()
            && store.shell().active_tab().get() != WorkbenchTab::Settings
    };
    widget(SidebarFrame::new())
        .top(when(show_workspace, move || build_workspace_top(store)))
        .body(dynamic(
            move || {
                (
                    store.shell().active_tab().get() == WorkbenchTab::Settings,
                    store.shell().sidebar_visible().get(),
                )
            },
            move |(is_settings, visible)| {
                if *is_settings {
                    build_settings_sidebar(store).into_any()
                } else if *visible {
                    build_workspace_body(store).into_any()
                } else {
                    widget(Stack::row(0.0)).into_any()
                }
            },
        ))
        .footer(when(show_workspace, move || build_sidebar_footer(store)))
}

pub fn build_settings_sidebar(store: Store<WorkbenchStore>) -> impl IntoView {
    let registry = use_context::<TargetRegistry>();
    let registered = Arc::new(Mutex::new(Vec::<(String, StableNodeId)>::new()));
    let cleanup_registry = registry.clone();
    let cleanup_registered = Arc::clone(&registered);
    on_cleanup(move || {
        if let Some(registry) = cleanup_registry.as_ref()
            && let Ok(mut items) = cleanup_registered.lock()
        {
            for (target_id, node_id) in items.drain(..) {
                registry.unregister(&target_id, node_id);
            }
        }
    });

    let sidebar_ref = node_ref();
    if let Some(reg) = registry.clone() {
        let mount_ref = sidebar_ref;
        let mount_registered = Arc::clone(&registered);
        on_mount(move |cx| {
            let Some(sidebar_id) = mount_ref.get_untracked() else {
                return;
            };
            let Ok(Some(assembly)) = cx.read(
                Entity::<SettingsSidebar>::from_stable_id(sidebar_id),
                |sidebar| sidebar.assembly.clone(),
            ) else {
                return;
            };
            if let Ok(mut items) = mount_registered.lock()
                && items.is_empty()
            {
                if let Some(back_id) = assembly.back_row {
                    let target = String::from(target_ids::SETTINGS_BACK);
                    reg.register(&target, back_id);
                    items.push((target, back_id));
                }
                for (tab_id, &node_id) in &assembly.tab_rows {
                    let target = target_ids::settings_section_target_id(tab_id.as_str());
                    reg.register(&target, node_id);
                    items.push((target, node_id));
                }
            }
        });
    }

    let initial_section = store.settings().active_settings_section().get_untracked();
    widget(SettingsSidebar::new(
        settings_model(),
        settings_state_for(initial_section),
    ))
    .node_ref(sidebar_ref)
    .bind(move |sidebar| {
        sidebar.state = settings_state_for(store.settings().active_settings_section().get());
    })
    .on_cx(|_, _: &SettingsBack, cx| {
        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::SelectTab(
            WorkbenchTab::Conversation,
        )));
    })
    .on_cx(|_, event: &SettingsTabSelected, cx| {
        if let Some(section) = settings_section_from_tab_id(&event.tab) {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                SettingsMsg::SelectSettingsSection(section),
            ));
        }
    })
}

fn build_workspace_top(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let new_chat = bind_target(
        widget(SidebarRow::new("新对话").size(ControlSize::Medium))
            .leading(widget(SidebarRowIcon::new(BuiltinIcon::MessageSquarePlus)))
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::DispatchAction(ActionId::new(ACTION_NEW_TASK)),
                ));
            }),
        target_ids::NEW_TASK,
    );

    let search_toggle = bind_target(
        widget(SidebarRow::new("搜索").size(ControlSize::Medium))
            .leading(widget(SidebarRowIcon::new(tabler::SEARCH)))
            .bind(move |row| {
                row.state = if shell.sidebar_search_open().get()
                    || !shell.sidebar_search().get().is_empty()
                {
                    SidebarRowState::Active
                } else {
                    SidebarRowState::Idle
                };
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::ToggleSidebarSearch,
                ));
            }),
        target_ids::SIDEBAR_SEARCH_TOGGLE,
    );

    let query_sig = signal(shell.sidebar_search().get_untracked());
    let _search_sync = watch_effect(move || {
        let upstream = shell.sidebar_search().get();
        query_sig.set_if_changed(upstream);
    });
    let registry = use_context::<TargetRegistry>();
    let search_dispatcher = use_context::<DesktopDispatcher>();

    let search_and_sort = when(
        move || shell.sidebar_search_open().get() || !shell.sidebar_search().get().is_empty(),
        move || {
            let search_ref = node_ref();
            if let Some(registry) = registry.clone() {
                let mount_reg = registry.clone();
                let mounted: Arc<Mutex<Option<StableNodeId>>> = Arc::new(Mutex::new(None));
                let mount_slot = Arc::clone(&mounted);
                on_mount(move |_| {
                    if let Some(id) = search_ref.get_untracked() {
                        if let Ok(mut guard) = mount_slot.lock() {
                            *guard = Some(id);
                        }
                        mount_reg.register(target_ids::SIDEBAR_SEARCH, id);
                    }
                });
                on_cleanup(move || {
                    let id = mounted.lock().ok().and_then(|mut guard| guard.take());
                    if let Some(id) = id {
                        registry.unregister(target_ids::SIDEBAR_SEARCH, id);
                    }
                });
            }
            let dispatcher_clone = search_dispatcher.clone();
            let search = search_input(query_sig)
                .node_ref(search_ref)
                .placeholder("搜索项目与会话...")
                .accessible_name("搜索项目与会话")
                .clear_label("清空搜索")
                .size(ControlSize::Small)
                .on_change(move |next| {
                    if shell.sidebar_search().get_untracked() != next
                        && let Some(dispatcher) = dispatcher_clone.as_ref()
                    {
                        dispatcher.dispatch(ShellMsg::SetSidebarSearch(next).into());
                    }
                });

            let search_wrap = widget(
                Stack::row(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(search);

            let sort_toggle = bind_target(
                widget(IconButton::tool(
                    tabler::ARROWS_SORT,
                    "切换排序（最近活动 / 按标题）",
                ))
                .bind(move |btn| {
                    let is_title = shell.task_sort_mode().get() == "title";
                    btn.icon = if is_title {
                        tabler::SORT_A_Z
                    } else {
                        tabler::ARROWS_SORT
                    };
                    btn.selected = is_title;
                    let tip = if is_title {
                        "当前按标题排序，点击切换为最近活动"
                    } else {
                        "当前按最近活动排序，点击切换为按标题"
                    };
                    btn.label = Arc::from(tip);
                    if let Some(t) = btn.tooltip.as_mut() {
                        t.label = Arc::from(tip);
                    }
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ShellMsg::ToggleTaskSortMode,
                    ));
                }),
                target_ids::SIDEBAR_SORT_TOGGLE,
            );

            widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((search_wrap, sort_toggle))
        },
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((new_chat, search_toggle, search_and_sort))
}

fn build_workspace_body(store: Store<WorkbenchStore>) -> impl IntoView {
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

fn build_inline_rename(
    current_value: impl Fn() -> Arc<str> + Send + Sync + 'static,
    accessible_name: &'static str,
    placeholder: &'static str,
) -> impl IntoView {
    let dispatcher = use_context::<DesktopDispatcher>();
    let commit_dispatcher = dispatcher.clone();
    let cancel_dispatcher = dispatcher;
    widget(
        Stack::row(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(
        inline_edit_field(current_value())
            .accessible_name(accessible_name)
            .placeholder(placeholder)
            .size(ControlSize::Small)
            .commit_on_blur(true)
            .allow_empty(false)
            .on_commit(move |next_name| {
                if let Some(dispatcher) = commit_dispatcher.as_ref() {
                    dispatcher.dispatch(ShellMsg::CommitRenameWithDraft(next_name).into());
                }
            })
            .on_cancel(move || {
                if let Some(dispatcher) = cancel_dispatcher.as_ref() {
                    dispatcher.dispatch(ShellMsg::CancelRename.into());
                }
            }),
    )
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

fn build_task_row(store: Store<WorkbenchStore>, task: TaskRow, depth: u16) -> impl IntoView {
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

    dynamic(
        move || shell.renaming_task_id().get() == rename_check_id,
        move |is_renaming| {
            if *is_renaming {
                let fallback_title = title.clone();
                build_inline_rename(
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
                )
                .into_any()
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
                            .generating_task_ids()
                            .get()
                            .iter()
                            .any(|id| id == &running_id)
                            || task_item.status().get() == "Running";
                        let elicitations = settings.mcp_elicitations().get();
                        let needs_attention = (shell.active_task_id().get() == attention_id
                            && (!conv.approvals().is_empty()
                                || !conv.pending_ask_users().is_empty()
                                || !conv.pending_plan_reviews().is_empty()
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
                            .generating_task_ids()
                            .get()
                            .iter()
                            .any(|id| id == &unread_running_id)
                            || task_item.status().get() == "Running";
                        !is_running
                            && conv
                                .unread_task_ids()
                                .get()
                                .iter()
                                .any(|id| id == &unread_check_id)
                    }),
                    unread_target,
                );

                let mut time_text = Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Faint);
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
                            conv.generating_task_ids()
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

                let tools = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::IconTools)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((stop_btn, menu));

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
                                        let extra = sidebar_row_depth_inset(depth);
                                        if extra > 0.0 {
                                            layout.padding_left =
                                                Some(LengthSpec::Px(space::XL + extra));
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
                            && (!conv.approvals().is_empty()
                                || !conv.pending_ask_users().is_empty()
                                || !conv.pending_plan_reviews().is_empty()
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

fn build_sidebar_footer(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let settings_row = bind_target(
        widget(SidebarRow::new("设置").size(ControlSize::Medium))
            .leading(widget(SidebarRowIcon::new(tabler::SETTINGS)))
            .bind(move |row| {
                row.state = if shell.active_tab().get() == WorkbenchTab::Settings {
                    SidebarRowState::Active
                } else {
                    SidebarRowState::Idle
                };
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::SelectTab(WorkbenchTab::Settings),
                ));
            }),
        target_ids::TAB_SETTINGS,
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .visible(move || shell.active_tab().get() != WorkbenchTab::Settings)
    .children((divider(), settings_row))
}
