use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    El, IntoView, Signal, Store, StoreList, StorePath, computed, divider, dynamic, each, signal,
    text, widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, ControlSize, FocusWithinChanged,
    Icon, IconButton, LengthSpec, PointerHoverChanged, PopoverPlacement, SemanticColorRole,
    SidebarFrame, SidebarRow, SidebarRowIcon, SidebarRowState, Stack, Text, TextInput,
    TextSubmitted, WhiteSpaceSpec, sidebar_row_tool_button, sidebar_section_tool_button,
};
use nana_ui::theme::{TextWeight, TypeRole, space};
use nana_ui::{ButtonKind, Icon as BuiltinIcon};

use crate::actions::ACTION_NEW_TASK;
use crate::panels::vertical_fill_scroll;
use crate::store::{
    ProjectRow, SettingsSection, TaskRow, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::view::DesktopMessage;

#[derive(Clone, Copy)]
struct RowReveal {
    hovered: Signal<bool>,
    focused: Signal<bool>,
}

impl RowReveal {
    fn new() -> Self {
        Self {
            hovered: signal(false),
            focused: signal(false),
        }
    }

    fn shown(self) -> bool {
        self.hovered.get() || self.focused.get()
    }

    fn listen<C: nana_ui::runtime::ComponentView>(self, row: El<C>) -> El<C> {
        row.on(move |event: &PointerHoverChanged| {
            self.hovered.set_if_changed(event.hovered);
        })
        .on(move |event: &FocusWithinChanged| {
            self.focused.set_if_changed(event.focused);
        })
    }
}

fn single_line_sidebar_row(label: impl Into<Arc<str>>) -> SidebarRow {
    let mut row = SidebarRow::new(label);
    let layout = Arc::make_mut(&mut row.style.layout);
    layout.white_space = WhiteSpaceSpec::Nowrap;
    layout.text_overflow_ellipsis = true;
    row
}

fn matches_search(haystack: &str, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    haystack.to_lowercase().contains(&trimmed.to_lowercase())
}

pub fn build_left_rail(store: Store<WorkbenchStore>) -> impl IntoView {
    let top = widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children(dynamic(
        move || store.active_tab().get() == WorkbenchTab::Settings,
        move |is_settings| {
            if *is_settings {
                build_settings_top().into_any()
            } else {
                build_workspace_top(store).into_any()
            }
        },
    ));

    let body = widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children(dynamic(
        move || store.active_tab().get() == WorkbenchTab::Settings,
        move |is_settings| {
            if *is_settings {
                build_settings_body(store).into_any()
            } else {
                widget(vertical_fill_scroll("项目与会话列表"))
                    .children(build_workspace_body(store))
                    .into_any()
            }
        },
    ));

    let footer = dynamic(
        move || store.active_tab().get() == WorkbenchTab::Settings,
        move |is_settings| {
            if *is_settings {
                widget(Stack::column(0.0)).into_any()
            } else {
                build_sidebar_footer(store).into_any()
            }
        },
    );

    widget(SidebarFrame::new())
        .top(top)
        .body(body)
        .footer(footer)
}

fn build_settings_top() -> impl IntoView {
    widget(single_line_sidebar_row("返回工作区").size(ControlSize::Medium))
        .leading(widget(SidebarRowIcon::new(tabler::ARROW_LEFT)))
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::SelectTab(WorkbenchTab::Conversation));
        })
}

fn build_settings_group(
    store: Store<WorkbenchStore>,
    title: &'static str,
    sections: &[(SettingsSection, Icon)],
) -> impl IntoView {
    let header = widget(
        Stack::column(0.0)
            .padding_xy(space::SM, space::XXS)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(widget(
        Text::new(title)
            .role(TypeRole::Hint)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Muted),
    ));

    let items = widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0))).with(|col| {
        for &(section, icon) in sections {
            col.add(
                widget(single_line_sidebar_row(section.label_zh()).size(ControlSize::Medium))
                    .leading(widget(SidebarRowIcon::new(icon)))
                    .bind(move |row| {
                        row.state = if store.active_settings_section().get() == section {
                            SidebarRowState::Active
                        } else {
                            SidebarRowState::Idle
                        };
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::SelectSettingsSection(section));
                    }),
            );
        }
    });

    widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0))).children((header, items))
}

fn build_settings_body(store: Store<WorkbenchStore>) -> impl IntoView {
    const BASIC: [(SettingsSection, Icon); 3] = [
        (SettingsSection::Providers, tabler::PLUG),
        (SettingsSection::Appearance, tabler::PALETTE),
        (SettingsSection::WebSearch, tabler::WORLD),
    ];
    const HARNESS: [(SettingsSection, Icon); 5] = [
        (SettingsSection::Profiles, tabler::ADJUSTMENTS),
        (SettingsSection::Mcp, tabler::SERVER),
        (SettingsSection::Skills, tabler::BOLT),
        (SettingsSection::Hooks, tabler::ANCHOR),
        (SettingsSection::Extensions, tabler::PACKAGE),
    ];
    const MEMORY_AUTO: [(SettingsSection, Icon); 2] = [
        (SettingsSection::Memories, tabler::BOOKMARK),
        (SettingsSection::Automations, tabler::CLOCK),
    ];
    const SYSTEM: [(SettingsSection, Icon); 3] = [
        (SettingsSection::Remote, tabler::DEVICES),
        (SettingsSection::DataImport, tabler::DATABASE_IMPORT),
        (SettingsSection::Telemetry, tabler::ACTIVITY),
    ];

    let content = widget(Stack::column(space::LG).min_width(LengthSpec::Px(0.0))).children((
        build_settings_group(store, "基础", &BASIC),
        build_settings_group(store, "Harness 能力", &HARNESS),
        build_settings_group(store, "记忆与自动化", &MEMORY_AUTO),
        build_settings_group(store, "系统", &SYSTEM),
    ));

    widget(vertical_fill_scroll("设置导航")).children(content)
}

fn build_workspace_top(store: Store<WorkbenchStore>) -> impl IntoView {
    let new_chat = widget(single_line_sidebar_row("新对话").size(ControlSize::Medium))
        .leading(widget(SidebarRowIcon::new(BuiltinIcon::MessageSquarePlus)))
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::DispatchAction(ActionId::new(
                ACTION_NEW_TASK,
            )));
        });

    let search = widget(TextInput::new("").size(ControlSize::Small))
        .placeholder("搜索项目与会话...")
        .label(Some(Arc::from("搜索项目与会话")))
        .model(store.sidebar_search());

    widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((new_chat, search))
}

fn build_workspace_body(store: Store<WorkbenchStore>) -> impl IntoView {
    let projects_header = widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("项目")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted),
        ),
        text(move || format!("{}", store.projects().len()))
            .foreground(Some(SemanticColorRole::Faint)),
        widget(Stack::spacer()),
        widget(sidebar_section_tool_button(
            tabler::FOLDER_PLUS,
            "打开本地项目目录",
        ))
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::PickProjectFolder);
        }),
    ));

    let filtered_projects = computed(move || {
        let query = store.sidebar_search().get();
        let tasks = store.tasks().get();
        store
            .projects()
            .get()
            .into_iter()
            .filter(|project| {
                matches_search(&project.name, &query)
                    || tasks.iter().any(|task| {
                        task.project_id == project.id && matches_search(&task.title, &query)
                    })
            })
            .collect::<Vec<ProjectRow>>()
    });

    let project_tree =
        widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children(each(
            filtered_projects,
            |project| (project.id.clone(), project.name.clone()),
            move |project| build_project_branch(store, project),
        ));

    let temp_tasks = computed(move || {
        let query = store.sidebar_search().get();
        store
            .tasks()
            .get()
            .into_iter()
            .filter(|task| task.project_id.is_empty() && matches_search(&task.title, &query))
            .collect::<Vec<TaskRow>>()
    });

    let temp_section = dynamic(
        move || {
            let query = store.sidebar_search().get();
            let tasks = store.tasks().get();
            tasks
                .iter()
                .any(|task| task.project_id.is_empty() && matches_search(&task.title, &query))
        },
        move |has_temp| {
            if !*has_temp {
                return widget(Stack::column(0.0)).into_any();
            }
            widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0)))
                .children((
                    widget(
                        Text::new("临时对话")
                            .role(TypeRole::Hint)
                            .weight(TextWeight::Semibold)
                            .color(SemanticColorRole::Muted),
                    ),
                    each(
                        temp_tasks,
                        |task| (task.id.clone(), task.title.clone()),
                        move |task| build_task_row(store, task, 0),
                    ),
                ))
                .into_any()
        },
    );

    let empty_hint = dynamic(
        move || {
            let projects_empty = store.projects().is_empty();
            let tasks_empty = store.tasks().is_empty();
            let query = store.sidebar_search().get();
            if projects_empty && tasks_empty {
                Some("打开项目或新建对话以开始")
            } else if !query.trim().is_empty() {
                let tasks = store.tasks().get();
                let any_project = store.projects().get().iter().any(|project| {
                    matches_search(&project.name, &query)
                        || tasks.iter().any(|task| {
                            task.project_id == project.id && matches_search(&task.title, &query)
                        })
                });
                let any_temp = tasks
                    .iter()
                    .any(|task| task.project_id.is_empty() && matches_search(&task.title, &query));
                if !any_project && !any_temp {
                    Some("未找到匹配的项目或会话")
                } else {
                    None
                }
            } else {
                None
            }
        },
        |hint| match hint {
            Some(msg) => widget(
                Text::new(*msg)
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted),
            )
            .into_any(),
            None => widget(Stack::column(0.0)).into_any(),
        },
    );

    widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
        projects_header,
        project_tree,
        temp_section,
        empty_hint,
    ))
}

fn build_project_branch(store: Store<WorkbenchStore>, project: ProjectRow) -> impl IntoView {
    let project_id = project.id.clone();
    let collapse_id = project.id.clone();
    let collapse_icon_id = project.id.clone();
    let collapse_label_id = project.id.clone();
    let collapse_tip_id = project.id.clone();
    let select_id = project.id.clone();
    let active_check_id = project.id.clone();
    let new_task_id = project.id.clone();
    let tasks_project_id = project.id.clone();

    let collapse_button = widget(sidebar_row_tool_button(
        tabler::CHEVRON_DOWN,
        "折叠项目会话",
    ))
    .flex_shrink(0.0)
    .icon(move || {
        let collapsed = store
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
        let collapsed = store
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
        let collapsed = store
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
        cx.dispatch_program_all(DesktopMessage::ToggleProjectCollapse(collapse_id.clone()));
    });

    let project_name = project.name.clone();
    let project_id_for_rename_check = project.id.clone();
    let project_id_for_menu_rename = project.id.clone();
    let project_id_for_menu_delete = project.id.clone();
    let display_name = project.name.clone();

    let project_header_content = dynamic(
        move || store.renaming_project_id().get() == project_id_for_rename_check,
        move |is_renaming| {
            if *is_renaming {
                let rename_input = widget(TextInput::new("").size(ControlSize::Small))
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .model(store.rename_draft())
                    .on_cx(|_, _: &TextSubmitted, cx| {
                        cx.dispatch_program_all(DesktopMessage::CommitRename);
                    });
                let save_btn = widget(
                    IconButton::new(tabler::CHECK, "确认重命名")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .flex_shrink(0.0)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::CommitRename);
                });
                let cancel_btn = widget(
                    IconButton::new(tabler::X, "取消")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .flex_shrink(0.0)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::CancelRename);
                });
                widget(
                    Stack::bar(space::XXS)
                        .align(AlignSpec::Center)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((rename_input, save_btn, cancel_btn))
                .into_any()
            } else {
                let select_id = select_id.clone();
                let active_check_id = active_check_id.clone();
                let new_task_id = new_task_id.clone();
                let menu_rename_id = project_id_for_menu_rename.clone();
                let menu_delete_id = project_id_for_menu_delete.clone();
                let reveal = RowReveal::new();
                let project_row = widget(single_line_sidebar_row(display_name.clone()))
                    .leading(widget(SidebarRowIcon::new(BuiltinIcon::Folder)))
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .bind(move |row| {
                        let is_project_focus = store.active_project_id().get() == active_check_id
                            && store.active_task_id().get().is_empty();
                        row.state = if is_project_focus {
                            SidebarRowState::Active
                        } else {
                            SidebarRowState::Idle
                        };
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::SelectProject(select_id.clone()));
                    });

                let new_task_button = widget(
                    IconButton::new(tabler::PLUS, "在此项目中新建会话")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small)
                        .with_tooltip("在此项目中新建会话"),
                )
                .flex_shrink(0.0)
                .bind(move |button| {
                    let layout = Arc::make_mut(&mut button.style.layout);
                    layout.opacity = Some(if reveal.shown() { 1.0 } else { 0.0 });
                })
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::NewTaskInProject(new_task_id.clone()));
                });

                let project_menu = widget(Stack::row(0.0).shrink(0.0))
                    .bind(move |box_el| {
                        let opacity = if reveal.shown() { 1.0 } else { 0.0 };
                        *box_el = box_el
                            .clone()
                            .with_layout(|layout| layout.opacity = Some(opacity));
                    })
                    .children(
                        widget(
                            ActionMenu::new()
                                .trigger_icon(tabler::DOTS, "项目操作")
                                .bare_trigger(true)
                                .compact_trigger(true)
                                .placement(PopoverPlacement::Right)
                                .width(150.0),
                        )
                        .children((
                            widget(ActionMenuItem::new("重命名").leading(tabler::PENCIL)).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::StartRenameProject(
                                        menu_rename_id.clone(),
                                    ));
                                },
                            ),
                            widget(ActionMenuItem::new("删除项目").leading(tabler::TRASH)).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::DeleteProject(
                                        menu_delete_id.clone(),
                                    ));
                                },
                            ),
                        )),
                    );

                reveal
                    .listen(widget(
                        Stack::bar(space::XXS)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0))
                            .hittable(),
                    ))
                    .children((project_row, new_task_button, project_menu))
                    .into_any()
            }
        },
    )
    .grow();

    let header = widget(
        Stack::bar(space::XXS)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((collapse_button, project_header_content));

    let child_tasks = computed(move || {
        let query = store.sidebar_search().get();
        let is_collapsed = store
            .collapsed_project_ids()
            .get()
            .iter()
            .any(|id| id == &tasks_project_id);
        if is_collapsed {
            return Vec::new();
        }
        let project_matches = matches_search(&project_name, &query);
        store
            .tasks()
            .get()
            .into_iter()
            .filter(|task| {
                task.project_id == tasks_project_id
                    && (project_matches || matches_search(&task.title, &query))
            })
            .collect::<Vec<TaskRow>>()
    });

    let children_col = widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0)))
        .visible(move || {
            !store
                .collapsed_project_ids()
                .get()
                .iter()
                .any(|id| id == &project_id)
        })
        .children(each(
            child_tasks,
            |task| (task.id.clone(), task.title.clone()),
            move |task| build_task_row(store, task, 1),
        ));

    widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0)))
        .children((header, children_col))
}

fn build_task_row(store: Store<WorkbenchStore>, task: TaskRow, depth: u16) -> impl IntoView {
    let task_id = task.id.clone();
    let rename_check_id = task.id.clone();
    let active_id = task.id.clone();
    let rename_id = task.id.clone();
    let delete_id = task.id;
    let title = task.title;

    dynamic(
        move || store.renaming_task_id().get() == rename_check_id,
        move |is_renaming| {
            if *is_renaming {
                let rename_input = widget(TextInput::new("").size(ControlSize::Small))
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .model(store.rename_draft())
                    .on_cx(|_, _: &TextSubmitted, cx| {
                        cx.dispatch_program_all(DesktopMessage::CommitRename);
                    });
                let save_btn = widget(
                    IconButton::new(tabler::CHECK, "确认重命名")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .flex_shrink(0.0)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::CommitRename);
                });
                let cancel_btn = widget(
                    IconButton::new(tabler::X, "取消")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .flex_shrink(0.0)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::CancelRename);
                });
                widget(
                    Stack::bar(space::XXS)
                        .align(AlignSpec::Center)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((rename_input, save_btn, cancel_btn))
                .into_any()
            } else {
                let select_id = task_id.clone();
                let active_id = active_id.clone();
                let rename_id = rename_id.clone();
                let delete_id = delete_id.clone();
                let reveal = RowReveal::new();
                let row = widget(single_line_sidebar_row(title.clone()).depth(depth))
                    .leading(widget(SidebarRowIcon::new(tabler::MESSAGE)))
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .bind(move |row| {
                        row.state = if store.active_task_id().get() == active_id {
                            SidebarRowState::Active
                        } else {
                            SidebarRowState::Idle
                        };
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::SelectTask(select_id.clone()));
                    });

                let menu =
                    widget(Stack::row(0.0).shrink(0.0))
                        .bind(move |box_el| {
                            let opacity = if reveal.shown() { 1.0 } else { 0.0 };
                            *box_el = box_el
                                .clone()
                                .with_layout(|layout| layout.opacity = Some(opacity));
                        })
                        .children(
                            widget(
                                ActionMenu::new()
                                    .trigger_icon(tabler::DOTS, "会话操作")
                                    .bare_trigger(true)
                                    .compact_trigger(true)
                                    .placement(PopoverPlacement::Right)
                                    .width(150.0),
                            )
                            .children((
                                widget(ActionMenuItem::new("重命名").leading(tabler::PENCIL))
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::StartRenameTask(
                                            rename_id.clone(),
                                        ));
                                    }),
                                widget(ActionMenuItem::new("删除会话").leading(tabler::TRASH))
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::DeleteTask(
                                            delete_id.clone(),
                                        ));
                                    }),
                            )),
                        );

                reveal
                    .listen(widget(
                        Stack::bar(space::XXS)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0))
                            .hittable(),
                    ))
                    .children((row, menu))
                    .into_any()
            }
        },
    )
}

fn build_sidebar_footer(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings_row = widget(single_line_sidebar_row("设置").size(ControlSize::Medium))
        .leading(widget(SidebarRowIcon::new(tabler::SETTINGS)))
        .bind(move |row| {
            row.state = if store.active_tab().get() == WorkbenchTab::Settings {
                SidebarRowState::Active
            } else {
                SidebarRowState::Idle
            };
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::SelectTab(WorkbenchTab::Settings));
        });

    widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0)))
        .children((divider(), settings_row))
}
