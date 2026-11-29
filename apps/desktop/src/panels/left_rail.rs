use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, computed, divider, dynamic, each, text, widget,
};
use nana_ui::runtime::{
    ActionId, Activate, AlignSpec, ControlSize, Icon, IconButton, LengthSpec, SemanticColorRole,
    SidebarFrame, SidebarRow, SidebarRowIcon, SidebarRowState, Stack, Text, TextInput,
    WhiteSpaceSpec, sidebar_row_tool_button, sidebar_section_tool_button,
};
use nana_ui::theme::{TextWeight, TypeRole, space};
use nana_ui::{ButtonKind, Icon as BuiltinIcon};

use crate::actions::ACTION_NEW_TASK;
use crate::store::{
    ProjectRow, SettingsSection, TaskRow, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::view::DesktopMessage;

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

    let body = widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children(dynamic(
        move || store.active_tab().get() == WorkbenchTab::Settings,
        move |is_settings| {
            if *is_settings {
                build_settings_body(store).into_any()
            } else {
                build_workspace_body(store).into_any()
            }
        },
    ));

    let footer = build_sidebar_footer(store);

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

fn build_settings_body(store: Store<WorkbenchStore>) -> impl IntoView {
    const SECTIONS: [(SettingsSection, Icon); 4] = [
        (SettingsSection::Appearance, tabler::PALETTE),
        (SettingsSection::Providers, tabler::PLUG),
        (SettingsSection::Remote, tabler::DEVICES),
        (SettingsSection::Telemetry, tabler::ACTIVITY),
    ];

    widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0))).with(|col| {
        for (section, icon) in SECTIONS {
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
    })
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
    let project_row = widget(single_line_sidebar_row(project.name))
        .leading(widget(SidebarRowIcon::new(BuiltinIcon::Folder)))
        .flex_grow(1.0)
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
        .bind(move |row| {
            row.state = if store.active_project_id().get() == active_check_id {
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
    .on_cx(move |_, _: &Activate, cx| {
        cx.dispatch_program_all(DesktopMessage::NewTaskInProject(new_task_id.clone()));
    });

    let header = widget(
        Stack::bar(space::XXS)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((collapse_button, project_row, new_task_button));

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
    let active_id = task.id;
    widget(single_line_sidebar_row(task.title).depth(depth))
        .leading(widget(SidebarRowIcon::new(BuiltinIcon::MessageSquarePlus)))
        .bind(move |row| {
            row.state = if store.active_task_id().get() == active_id {
                SidebarRowState::Active
            } else {
                SidebarRowState::Idle
            };
        })
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::SelectTask(task_id.clone()));
        })
}

fn build_sidebar_footer(store: Store<WorkbenchStore>) -> impl IntoView {
    let plugins_row = widget(single_line_sidebar_row("插件与扩展").size(ControlSize::Medium))
        .leading(widget(SidebarRowIcon::new(tabler::PACKAGE)))
        .bind(move |row| {
            row.state = if store.active_tab().get() == WorkbenchTab::Plugins {
                SidebarRowState::Active
            } else {
                SidebarRowState::Idle
            };
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::SelectTab(WorkbenchTab::Plugins));
        });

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

    widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0))).children((
        divider(),
        plugins_row,
        settings_row,
    ))
}
