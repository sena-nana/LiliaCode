use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    EntityRef, IntoView, Store, StoreList, StorePath, dynamic, node_ref, on_mount, status_badge,
    when, widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, Breadcrumb, ControlSize, Entity,
    IconButton, IconGlyph, JustifySpec, LengthSpec, ListItem, ListItemRole, MenuItemMark,
    OverflowSpec, PointerEventsSpec, PopoverAlignment, PopoverPlacement, SemanticColorRole, Stack,
    StatusTone, Text,
};
use nana_ui::theme::{
    ControlHeight, HAIRLINE, ShapeRole, SpacingRole, SpacingStep, TextWeight, TypeRole, space,
};
use nana_ui::{ButtonKind, Icon as BuiltinIcon};

use super::{SIDEBAR_MAX_WIDTH_PX, SIDEBAR_MIN_WIDTH_PX};
use crate::actions::ACTION_NEW_TASK;
use crate::messages::{DesktopMessage, ShellMsg};
use crate::store::{
    BrowserStoreStoreFields, GitStoreStoreFields, ShellStoreStoreFields, SubagentsStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    active_conversation_capabilities, is_dock_pane_open,
};
use crate::target_ids;

fn title_leading_origin_x() -> f32 {
    if nana_ui::WindowChrome::platform_default().uses_custom_controls() {
        space::SM
    } else {
        78.0 + space::SM + space::MD
    }
}

fn expanded_left_zone_width(sidebar_width_px: u32) -> f32 {
    let sidebar_width = (sidebar_width_px as f32).clamp(SIDEBAR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX);
    (sidebar_width + HAIRLINE - title_leading_origin_x()).max(0.0)
}

fn configure_title_leading_container(stack: &mut Stack) {
    let layout = stack.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.height = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.allow_shrink = true;
    layout.flex_grow = Some(1.0);
    layout.flex_shrink = Some(1.0);
    layout.overflow_x = OverflowSpec::Hidden;
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(0.0));
    layout.theme.padding_left = None;
    layout.theme.padding_right = None;
}

pub(super) fn build_title_leading(
    store: Store<WorkbenchStore>,
    breadcrumb_ref: EntityRef<Breadcrumb>,
) -> impl IntoView {
    let shell_store = store.shell();

    let sidebar_toggle = widget(
        IconButton::new(BuiltinIcon::Sidebar, "")
            .kind(ButtonKind::Ghost)
            .size(ControlSize::Small),
    )
    .label(move || {
        if shell_store.sidebar_visible().get() {
            Arc::<str>::from("隐藏会话栏")
        } else {
            Arc::<str>::from("显示会话栏")
        }
    })
    .tooltip(move || {
        if shell_store.sidebar_visible().get() {
            Some(Arc::<str>::from("隐藏会话栏"))
        } else {
            Some(Arc::<str>::from("显示会话栏"))
        }
    })
    .on_cx(|_, _: &Activate, cx| {
        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleSidebar));
    });

    let titlebar_new_task = when(
        move || {
            !shell_store.sidebar_visible().get()
                && shell_store.active_tab().get() != WorkbenchTab::Settings
        },
        move || {
            target_ids::bind_target(
                widget(
                    IconButton::new(BuiltinIcon::MessageSquarePlus, "新建会话")
                        .kind(ButtonKind::Ghost)
                        .size(ControlSize::Small)
                        .with_tooltip("新建会话 (Ctrl+N)"),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::DispatchAction(
                        ActionId::new(ACTION_NEW_TASK),
                    )));
                }),
                target_ids::TITLEBAR_NEW_TASK,
            )
        },
    );

    let titlebar_settings = when(
        move || {
            !shell_store.sidebar_visible().get()
                && shell_store.active_tab().get() != WorkbenchTab::Settings
        },
        move || {
            target_ids::bind_target(
                widget(
                    IconButton::new(tabler::SETTINGS, "设置")
                        .kind(ButtonKind::Ghost)
                        .size(ControlSize::Small)
                        .with_tooltip("设置 (Ctrl+,)"),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::SelectTab(
                        WorkbenchTab::Settings,
                    )));
                }),
                target_ids::TITLEBAR_SETTINGS,
            )
        },
    );

    let titlebar_settings_back = when(
        move || {
            !shell_store.sidebar_visible().get()
                && shell_store.active_tab().get() == WorkbenchTab::Settings
        },
        move || {
            target_ids::bind_target(
                widget(
                    IconButton::new(tabler::ARROW_LEFT, "返回对话")
                        .kind(ButtonKind::Ghost)
                        .size(ControlSize::Small)
                        .with_tooltip("返回对话"),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ShellMsg::SelectTab(
                        WorkbenchTab::Conversation,
                    )));
                }),
                target_ids::TITLEBAR_SETTINGS_BACK,
            )
        },
    );

    let left_zone = widget(
        Stack::row(0.0)
            .gap_step(SpacingRole::IconTools)
            .align(AlignSpec::Center)
            .shrink(0.0),
    )
    .bind(move |stack| {
        let sidebar_visible = shell_store.sidebar_visible().get();
        let sidebar_width = shell_store.sidebar_width_px().get();
        let layout = stack.layout_mut();
        if sidebar_visible {
            let width = expanded_left_zone_width(sidebar_width);
            layout.width = Some(LengthSpec::Px(width));
            layout.min_width = Some(LengthSpec::Px(width));
            layout.max_width = Some(LengthSpec::Px(width));
            layout.padding_right = Some(LengthSpec::Px(0.0));
            layout.theme.padding_right = None;
        } else {
            layout.width = Some(LengthSpec::Shrink);
            layout.min_width = None;
            layout.max_width = None;
            layout.padding_right = Some(LengthSpec::Px(space::MD));
            layout.theme.padding_right = None;
        }
    })
    .children((
        sidebar_toggle,
        titlebar_new_task,
        titlebar_settings,
        titlebar_settings_back,
    ));

    let mut breadcrumb_widget = Breadcrumb::new();
    {
        let layout = breadcrumb_widget.style.layout_mut();
        layout.justify_content = JustifySpec::Start;
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.allow_shrink = true;
        layout.flex_grow = Some(1.0);
        layout.flex_shrink = Some(1.0);
        layout.overflow_x = OverflowSpec::Hidden;
    }
    let breadcrumb = widget(breadcrumb_widget).entity_ref(breadcrumb_ref);

    let leading_ref = node_ref();
    on_mount(move |cx| {
        if let Some(id) = leading_ref.get_untracked() {
            let _ = cx.update_component(Entity::<Stack>::from_stable_id(id), |stack, _| {
                configure_title_leading_container(stack);
            });
        }
    });

    let mut leading_stack = Stack::fill_row(0.0).align(AlignSpec::Center);
    configure_title_leading_container(&mut leading_stack);

    widget(leading_stack)
        .node_ref(leading_ref)
        .children((left_zone, breadcrumb))
}

pub(super) fn build_title_trailing(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell_store = store.shell();
    let tools_store = store.tools();

    let archived_badge = when(
        move || {
            shell_store.active_tab().get() != WorkbenchTab::Settings
                && active_conversation_capabilities(store).show_archived_status
        },
        move || {
            target_ids::bind_target(
                widget(Stack::row(0.0).align(AlignSpec::Center).shrink(0.0)).children(
                    status_badge("已归档")
                        .tone(StatusTone::Warning)
                        .compact(true),
                ),
                target_ids::TITLEBAR_ARCHIVED_BADGE,
            )
        },
    );

    let global_pending_badge = when(
        move || !shell_store.global_pending_interactions().is_empty(),
        move || {
            dynamic(
                move || shell_store.global_pending_interactions().get(),
                move |items| {
                    let total: usize = items.iter().map(|row| row.count.max(1)).sum();
                    let rows = items.clone();
                    target_ids::bind_target(
                        widget(
                            ActionMenu::new()
                                .trigger_tool(
                                    tabler::BELL,
                                    format!("待处理 ({total})"),
                                    ButtonKind::Subtle,
                                )
                                .compact_trigger(true)
                                .placement(PopoverPlacement::Bottom)
                                .alignment(PopoverAlignment::End),
                        )
                        .with(move |menu| {
                            for row in rows {
                                let tid = row.task_id.clone();
                                let label = if row.count > 1 {
                                    format!(
                                        "{} · {} ({})",
                                        row.task_title, row.kind_label, row.count
                                    )
                                } else {
                                    format!("{} · {}", row.task_title, row.kind_label)
                                };
                                menu.add(
                                    widget(
                                        ActionMenuItem::new(label).leading(tabler::ALERT_CIRCLE),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                ShellMsg::SelectTask(tid.clone()),
                                            ));
                                        },
                                    ),
                                );
                            }
                        }),
                        target_ids::GLOBAL_PENDING_BADGE,
                    )
                },
            )
        },
    );

    let tool_triggers = when(
        move || shell_store.active_tab().get() != WorkbenchTab::Settings,
        move || {
            let diff_toggle = dynamic(
                move || {
                    let open = is_dock_pane_open(store, WorkbenchTab::Diff);
                    let files = tools_store.git().diff_files().get();
                    let entries = tools_store.git().git_entries().get();
                    let mut add = 0usize;
                    let mut del = 0usize;
                    for file in &files {
                        for hunk in &file.hunks {
                            for line in &hunk.lines {
                                match line.prefix.as_str() {
                                    "+" => add += 1,
                                    "-" => del += 1,
                                    _ => {}
                                }
                            }
                        }
                    }
                    (open, add, del, entries.len())
                },
                move |(open, add, del, entry_count)| {
                    let open = *open;
                    let add = *add;
                    let del = *del;
                    let entry_count = *entry_count;
                    if add == 0 && del == 0 && entry_count == 0 {
                        target_ids::bind_target(
                            widget(
                                IconButton::tool(tabler::FILE_DIFF, "代码变更").kind(if open {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Ghost
                                }),
                            )
                            .bind(move |btn| {
                                let open = is_dock_pane_open(store, WorkbenchTab::Diff);
                                btn.selected = open;
                                btn.kind = if open {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Ghost
                                };
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ShellMsg::ToggleRightPanel(WorkbenchTab::Diff),
                                ));
                            }),
                            target_ids::TAB_DIFF,
                        )
                        .into_any()
                    } else {
                        let mut pill = ListItem::new("代码变更")
                            .role(ListItemRole::Button)
                            .size(ControlSize::Small);
                        pill.selected = open;
                        pill.style.control_height = Some(ControlHeight::Exact(ControlSize::Small));
                        pill.style.shape = Some(ShapeRole::Button);
                        pill.style.interaction.selected.background =
                            Some(SemanticColorRole::AccentSoft);
                        pill.style.interaction.selected_hovered.background =
                            Some(SemanticColorRole::AccentSoftHover);
                        pill.style.interaction.selected_pressed.background =
                            Some(SemanticColorRole::AccentSoftPressed);
                        {
                            let layout = pill.style.layout_mut();
                            layout.width = Some(LengthSpec::Shrink);
                            layout.flex_shrink = Some(0.0);
                        }

                        let row = Stack::row(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .with_layout(|layout| {
                                layout.pointer_events = Some(PointerEventsSpec::None);
                            });

                        let mut icon = IconGlyph::new(tabler::FILE_DIFF)
                            .size(ControlSize::Small.icon_size())
                            .role(if open {
                                SemanticColorRole::AccentOnSoft
                            } else {
                                SemanticColorRole::Muted
                            })
                            .decorative();
                        icon.style.layout_mut().pointer_events = Some(PointerEventsSpec::None);

                        let content_view = if add > 0 || del > 0 {
                            let mut add_text = Text::new(format!("+{add}"))
                                .role(TypeRole::Meta)
                                .weight(TextWeight::Medium)
                                .color(SemanticColorRole::Success)
                                .nowrap(true);
                            add_text.style.layout_mut().pointer_events =
                                Some(PointerEventsSpec::None);
                            let mut del_text = Text::new(format!("-{del}"))
                                .role(TypeRole::Meta)
                                .weight(TextWeight::Medium)
                                .color(SemanticColorRole::Danger)
                                .nowrap(true);
                            del_text.style.layout_mut().pointer_events =
                                Some(PointerEventsSpec::None);
                            widget(row)
                                .children((
                                    widget(icon),
                                    (add > 0).then(|| widget(add_text)),
                                    (del > 0).then(|| widget(del_text)),
                                ))
                                .into_any()
                        } else {
                            let mut count_text = Text::new(format!("{entry_count} 变更"))
                                .role(TypeRole::Meta)
                                .weight(TextWeight::Medium)
                                .color(if open {
                                    SemanticColorRole::AccentOnSoft
                                } else {
                                    SemanticColorRole::Muted
                                })
                                .nowrap(true);
                            count_text.style.layout_mut().pointer_events =
                                Some(PointerEventsSpec::None);
                            widget(row)
                                .children((widget(icon), widget(count_text)))
                                .into_any()
                        };

                        target_ids::bind_target(
                            widget(pill)
                                .content(content_view)
                                .bind(move |item| {
                                    let open = is_dock_pane_open(store, WorkbenchTab::Diff);
                                    item.selected = open;
                                })
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        ShellMsg::ToggleRightPanel(WorkbenchTab::Diff),
                                    ));
                                }),
                            target_ids::TAB_DIFF,
                        )
                        .into_any()
                    }
                },
            );

            let files_toggle = target_ids::bind_target(
                widget(IconButton::tool(tabler::FILES, "工作区文件").kind(ButtonKind::Ghost))
                    .bind(move |btn| {
                        let open = is_dock_pane_open(store, WorkbenchTab::Files);
                        btn.selected = open;
                        btn.kind = if open {
                            ButtonKind::Selected
                        } else {
                            ButtonKind::Ghost
                        };
                    })
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleRightPanel(
                            WorkbenchTab::Files,
                        )));
                    }),
                target_ids::TAB_FILES,
            );

            let terminal_toggle = target_ids::bind_target(
                widget(IconButton::tool(tabler::TERMINAL_2, "终端").kind(ButtonKind::Ghost))
                    .bind(move |btn| {
                        let open = is_dock_pane_open(store, WorkbenchTab::Terminal);
                        btn.selected = open;
                        btn.kind = if open {
                            ButtonKind::Selected
                        } else {
                            ButtonKind::Ghost
                        };
                    })
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleRightPanel(
                            WorkbenchTab::Terminal,
                        )));
                    }),
                target_ids::TAB_TERMINAL,
            );

            let subagents_pill = when(
                move || {
                    is_dock_pane_open(store, WorkbenchTab::Subagents)
                        || tools_store
                            .subagents()
                            .subagents()
                            .get()
                            .iter()
                            .any(|row| matches!(row.status.as_str(), "running" | "queued"))
                },
                move || {
                    target_ids::bind_target(
                        widget(
                            nana_ui::runtime::Button::new("子代理")
                                .icon(tabler::CPU)
                                .size(ControlSize::Small),
                        )
                        .bind(move |btn| {
                            btn.kind = if is_dock_pane_open(store, WorkbenchTab::Subagents) {
                                ButtonKind::Selected
                            } else {
                                ButtonKind::Ghost
                            };
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ShellMsg::ToggleRightPanel(WorkbenchTab::Subagents),
                            ));
                        }),
                        target_ids::TITLEBAR_SUBAGENTS_PILL,
                    )
                },
            );

            let browser_pill = when(
                move || {
                    is_dock_pane_open(store, WorkbenchTab::Browser)
                        || !tools_store.browser().browser_tabs().is_empty()
                },
                move || {
                    target_ids::bind_target(
                        widget(
                            nana_ui::runtime::Button::new("浏览器")
                                .icon(tabler::WORLD)
                                .size(ControlSize::Small),
                        )
                        .bind(move |btn| {
                            btn.kind = if is_dock_pane_open(store, WorkbenchTab::Browser) {
                                ButtonKind::Selected
                            } else {
                                ButtonKind::Ghost
                            };
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ShellMsg::ToggleRightPanel(WorkbenchTab::Browser),
                            ));
                        }),
                        target_ids::TITLEBAR_BROWSER_PILL,
                    )
                },
            );

            let more_panels_menu = target_ids::bind_target(
                widget(
                    ActionMenu::new()
                        .trigger_icon(tabler::PLUS, "更多面板")
                        .trigger_kind(ButtonKind::Ghost)
                        .compact_trigger(true)
                        .placement(PopoverPlacement::Bottom)
                        .alignment(PopoverAlignment::End),
                )
                .children((
                    target_ids::bind_target(
                        widget(ActionMenuItem::new("浏览器").leading(tabler::WORLD))
                            .bind(move |item| {
                                item.mark = MenuItemMark::Check(is_dock_pane_open(
                                    store,
                                    WorkbenchTab::Browser,
                                ));
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ShellMsg::ToggleRightPanel(WorkbenchTab::Browser),
                                ));
                            }),
                        target_ids::TAB_BROWSER,
                    ),
                    target_ids::bind_target(
                        widget(ActionMenuItem::new("子代理与轨迹").leading(tabler::CPU))
                            .bind(move |item| {
                                item.mark = MenuItemMark::Check(is_dock_pane_open(
                                    store,
                                    WorkbenchTab::Subagents,
                                ));
                            })
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ShellMsg::ToggleRightPanel(WorkbenchTab::Subagents),
                                ));
                            }),
                        target_ids::TAB_SUBAGENTS,
                    ),
                    target_ids::bind_target(
                        widget(ActionMenuItem::new("重置面板布局").leading(tabler::LAYOUT)).on_cx(
                            |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ShellMsg::ResetDockLayout,
                                ));
                            },
                        ),
                        target_ids::DOCK_RESET_LAYOUT,
                    ),
                )),
                target_ids::TITLEBAR_MORE_PANELS,
            );

            widget(
                Stack::row(0.0)
                    .gap_step(SpacingRole::IconTools)
                    .align(AlignSpec::Center),
            )
            .children((
                subagents_pill,
                browser_pill,
                diff_toggle,
                files_toggle,
                terminal_toggle,
                more_panels_menu,
            ))
        },
    );

    widget(
        Stack::row(space::XS)
            .align(AlignSpec::Center)
            .with_layout(|layout| {
                layout.padding_right = Some(LengthSpec::Px(space::XS));
            }),
    )
    .children((archived_badge, global_pending_badge, tool_triggers))
}
