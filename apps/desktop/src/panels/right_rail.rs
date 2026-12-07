use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, computed, divider, dynamic, heading_hang,
    heading_row, heading_tools, tag, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, Icon, IconButton,
    IconGlyph, JustifySpec, LengthSpec, PopoverPlacement, SemanticColorRole, SplitPane,
    SplitPaneModel, Stack, StatusBadge, StatusTone,
};
use nana_ui::theme::{SpacingRole, SpacingStep, TypeRole};
use nana_ui::{ButtonKind, SplitAxis, icons_tabler as tabler};

const PANEL_CONTENT_INSET: SpacingStep = SpacingStep::Xxxl;

use crate::messages::{CodingMsg, DesktopMessage, ShellMsg, TerminalBrowserMsg};
use crate::panels::{
    build_browser_view, build_diff_view, build_files_view, build_subagents_view,
    build_terminal_dock_view, build_terminal_view,
};
use crate::store::{
    ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};
use crate::target_ids::{self, bind_target};

fn build_tab_body(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> impl IntoView {
    match tab {
        WorkbenchTab::Diff => build_diff_view(store).into_any(),
        WorkbenchTab::Files => build_files_view(store).into_any(),
        WorkbenchTab::Terminal => build_terminal_view(store).into_any(),
        WorkbenchTab::Subagents => build_subagents_view(store).into_any(),
        WorkbenchTab::Browser => build_browser_view(store).into_any(),
        _ => build_diff_view(store).into_any(),
    }
}

pub fn build_right_rail(store: Store<WorkbenchStore>) -> impl IntoView {
    let content = dynamic(
        move || {
            let tab = store.shell().active_right_panel().get();
            let docked =
                tab != WorkbenchTab::Terminal && store.tools().right_terminal_dock_open().get();
            (tab, docked)
        },
        move |(tab, docked)| {
            let body = if *docked {
                let dock_pane = build_terminal_dock_view(store);

                let top_pane = widget(
                    Stack::fill_column(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children(build_tab_body(store, *tab));

                let dock_height = (store
                    .tools()
                    .right_terminal_dock_height_px()
                    .get_untracked() as f32)
                    .clamp(140.0, 520.0);
                let split_model =
                    SplitPaneModel::new(SplitAxis::Vertical, dock_height, 140.0, 520.0);
                let mut split = SplitPane::new(&split_model);
                split.style.layout_mut().width = Some(LengthSpec::Fill);
                split.style.layout_mut().height = Some(LengthSpec::Fill);
                split.style.layout_mut().min_width = Some(LengthSpec::Px(0.0));
                split.style.layout_mut().min_height = Some(LengthSpec::Px(0.0));
                split.style.layout_mut().flex_grow = Some(1.0);

                bind_target(
                    widget(split).first(top_pane).second(dock_pane),
                    target_ids::INSPECTOR_TERMINAL_DOCK_SPLIT,
                )
                .into_any()
            } else {
                widget(
                    Stack::fill_column(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children(build_tab_body(store, *tab))
                .into_any()
            };

            let close_guard_banner = when(
                move || store.tools().pending_close_panel_confirm().get(),
                move || {
                    let dirty_count = store
                        .tools()
                        .open_files()
                        .get()
                        .iter()
                        .filter(|t| t.dirty)
                        .count()
                        .max(1);
                    let actions = widget(
                        Stack::row(0.0)
                            .gap_step(SpacingRole::Buttons)
                            .justify(JustifySpec::End)
                            .align(AlignSpec::Center)
                            .width(LengthSpec::Fill),
                    )
                    .children((
                        bind_target(
                            widget(
                                Button::new("取消")
                                    .kind(ButtonKind::Ghost)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::CancelClosePanelConfirm,
                                ));
                            }),
                            target_ids::INSPECTOR_CLOSE_CANCEL,
                        ),
                        bind_target(
                            widget(
                                Button::new("不保存关闭")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::ConfirmClosePanelDiscard,
                                ));
                            }),
                            target_ids::INSPECTOR_CLOSE_KEEP_DRAFT,
                        ),
                        bind_target(
                            widget(
                                Button::new("全部保存并关闭")
                                    .kind(ButtonKind::Primary)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::SaveAllDirtyWorkspaceFiles {
                                        close_panel_after: true,
                                    },
                                ));
                            }),
                            target_ids::INSPECTOR_CLOSE_SAVE_ALL,
                        ),
                    ));
                    widget(
                        Stack::row(0.0)
                            .padding_step(PANEL_CONTENT_INSET, SpacingStep::Sm)
                            .width(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children(
                        callout(
                            tabler::ALERT_TRIANGLE,
                            StatusTone::Warning,
                            format!("当前有 {dirty_count} 个未保存的文件，关闭前如何处理？"),
                        )
                        .actions(actions),
                    )
                },
            );

            widget(
                Stack::fill_column(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                build_panel_header(store, *tab),
                divider(),
                close_guard_banner,
                body,
            ))
        },
    )
    .grow();

    bind_target(
        widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((content,)),
        target_ids::INSPECTOR,
    )
}

fn tab_title_and_icon(tab: WorkbenchTab) -> (&'static str, Icon) {
    match tab {
        WorkbenchTab::Diff => ("代码变更", tabler::FILE_DIFF),
        WorkbenchTab::Files => ("工作区文件", tabler::FILES),
        WorkbenchTab::Terminal => ("终端", tabler::TERMINAL_2),
        WorkbenchTab::Subagents => ("子代理与轨迹", tabler::CPU),
        WorkbenchTab::Browser => ("浏览器", tabler::WORLD),
        _ => ("代码变更", tabler::FILE_DIFF),
    }
}

#[derive(Clone, PartialEq)]
enum HeaderIndicator {
    Count(String),
    Warning(String),
}

fn header_indicator(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> Option<HeaderIndicator> {
    let tools = store.tools();
    match tab {
        WorkbenchTab::Diff => {
            let count = tools.git_entries().len().max(tools.diff_files().len());
            (count > 0).then(|| HeaderIndicator::Count(format!("{count} 项")))
        }
        WorkbenchTab::Files => {
            let count = tools.workspace_files().len();
            (count > 0).then(|| HeaderIndicator::Count(format!("{count} 项")))
        }
        WorkbenchTab::Terminal => {
            let count = tools.pty_tabs().len().max(tools.terminal_records().len());
            (count > 0).then(|| HeaderIndicator::Count(format!("{count} 会话")))
        }
        WorkbenchTab::Subagents => {
            let count = tools.subagents().len();
            (count > 0).then(|| HeaderIndicator::Count(format!("{count} 个")))
        }
        WorkbenchTab::Browser => {
            let pending = tools.browser_host_requests().len();
            if pending > 0 {
                Some(HeaderIndicator::Warning(format!("{pending} 待审批")))
            } else {
                let count = tools.browser_tabs().len();
                (count > 0).then(|| HeaderIndicator::Count(format!("{count} 页")))
            }
        }
        _ => None,
    }
}

fn build_panel_header(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> impl IntoView {
    let shell = store.shell();
    let (title, icon) = tab_title_and_icon(tab);
    let icon_view = widget(
        IconGlyph::new(icon)
            .size_role(TypeRole::Body)
            .role(SemanticColorRole::Muted),
    );

    const PANEL_CHOICES: [WorkbenchTab; 5] = [
        WorkbenchTab::Diff,
        WorkbenchTab::Files,
        WorkbenchTab::Terminal,
        WorkbenchTab::Browser,
        WorkbenchTab::Subagents,
    ];

    let mut switcher_menu = ActionMenu::new()
        .dropdown_trigger(title)
        .bare_trigger(true)
        .placement(PopoverPlacement::Bottom);
    switcher_menu.popover.accessible_name = std::sync::Arc::from("切换工具面板");
    let switcher = bind_target(
        widget(switcher_menu).children((
            {
                let (label, item_icon) = tab_title_and_icon(PANEL_CHOICES[0]);
                widget(
                    ActionMenuItem::new(label)
                        .leading(item_icon)
                        .active(tab == PANEL_CHOICES[0]),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    if tab != PANEL_CHOICES[0] {
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleRightPanel(
                            PANEL_CHOICES[0],
                        )));
                    }
                })
            },
            {
                let (label, item_icon) = tab_title_and_icon(PANEL_CHOICES[1]);
                widget(
                    ActionMenuItem::new(label)
                        .leading(item_icon)
                        .active(tab == PANEL_CHOICES[1]),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    if tab != PANEL_CHOICES[1] {
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleRightPanel(
                            PANEL_CHOICES[1],
                        )));
                    }
                })
            },
            {
                let (label, item_icon) = tab_title_and_icon(PANEL_CHOICES[2]);
                widget(
                    ActionMenuItem::new(label)
                        .leading(item_icon)
                        .active(tab == PANEL_CHOICES[2]),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    if tab != PANEL_CHOICES[2] {
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleRightPanel(
                            PANEL_CHOICES[2],
                        )));
                    }
                })
            },
            {
                let (label, item_icon) = tab_title_and_icon(PANEL_CHOICES[3]);
                widget(
                    ActionMenuItem::new(label)
                        .leading(item_icon)
                        .active(tab == PANEL_CHOICES[3]),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    if tab != PANEL_CHOICES[3] {
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleRightPanel(
                            PANEL_CHOICES[3],
                        )));
                    }
                })
            },
            {
                let (label, item_icon) = tab_title_and_icon(PANEL_CHOICES[4]);
                widget(
                    ActionMenuItem::new(label)
                        .leading(item_icon)
                        .active(tab == PANEL_CHOICES[4]),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    if tab != PANEL_CHOICES[4] {
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleRightPanel(
                            PANEL_CHOICES[4],
                        )));
                    }
                })
            },
        )),
        target_ids::INSPECTOR_SWITCHER,
    );

    let indicator_state = computed(move || header_indicator(store, tab));
    let indicator = when(
        move || indicator_state.get().is_some(),
        move || {
            heading_hang(dynamic(
                move || match indicator_state.get() {
                    Some(HeaderIndicator::Warning(text)) => (true, text),
                    Some(HeaderIndicator::Count(text)) => (false, text),
                    None => (false, String::new()),
                },
                move |(is_warning, text)| {
                    if *is_warning {
                        widget(StatusBadge::new(text.clone(), StatusTone::Warning)).into_any()
                    } else {
                        tag(text.clone())
                    }
                },
            ))
        },
    );

    let heading_title = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((switcher, indicator));

    let pin_btn = bind_target(
        widget(IconButton::tool(tabler::PIN, "固定到右侧栏"))
            .bind(move |btn| {
                let pinned = shell.inspector_pinned().get();
                btn.icon = if pinned {
                    tabler::PINNED_OFF
                } else {
                    tabler::PIN
                };
                btn.selected = pinned;
                btn.kind = if pinned {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Text
                };
                let tip = if pinned {
                    "取消固定（切换为浮动面板）"
                } else {
                    "固定到右侧栏"
                };
                btn.label = std::sync::Arc::from(tip);
                if let Some(t) = btn.tooltip.as_mut() {
                    t.label = std::sync::Arc::from(tip);
                }
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleInspectorPin));
            }),
        target_ids::INSPECTOR_PIN_TOGGLE,
    );

    let refresh_target = match tab {
        WorkbenchTab::Files => Some(("刷新文件", target_ids::FILES_REFRESH)),
        WorkbenchTab::Diff => Some(("刷新变更", target_ids::DIFF_REFRESH)),
        WorkbenchTab::Subagents => Some(("刷新列表", target_ids::SUBAGENTS_REFRESH)),
        _ => None,
    };

    let refresh_btn = refresh_target.map(|(tooltip, target_id)| {
        bind_target(
            widget(IconButton::tool(tabler::REFRESH, tooltip))
                .disabled(move || shell.active_project_id().get().is_empty())
                .on_cx(move |_, _: &Activate, cx| {
                    let msg = match tab {
                        WorkbenchTab::Files => {
                            DesktopMessage::from(CodingMsg::RefreshWorkspaceFiles)
                        }
                        WorkbenchTab::Subagents => {
                            DesktopMessage::from(CodingMsg::RefreshSubagents)
                        }
                        _ => DesktopMessage::from(CodingMsg::RefreshDiff),
                    };
                    cx.dispatch_program_all(msg);
                }),
            target_id,
        )
    });

    let terminal_dock_btn = (tab != WorkbenchTab::Terminal).then(|| {
        let docked = store.tools().right_terminal_dock_open();
        bind_target(
            widget(IconButton::tool(tabler::LAYOUT_BOTTOMBAR, "底部终端分栏"))
                .bind(move |btn| {
                    let is_docked = docked.get();
                    btn.selected = is_docked;
                    btn.kind = if is_docked {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Text
                    };
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        TerminalBrowserMsg::ToggleRightTerminalDock,
                    ));
                }),
            target_ids::INSPECTOR_TERMINAL_DOCK_TOGGLE,
        )
    });

    let close_btn = bind_target(
        widget(IconButton::tool(tabler::X, "关闭面板")).on_cx(move |_, _: &Activate, cx| {
            if tab == WorkbenchTab::Files {
                cx.dispatch_program_all(DesktopMessage::from(CodingMsg::RequestCloseFilesPanel));
            } else {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CloseRightPanel));
            }
        }),
        target_ids::INSPECTOR_CLOSE,
    );

    let tools = heading_tools((pin_btn, terminal_dock_btn, refresh_btn, close_btn));

    widget(
        Stack::row(0.0)
            .width(LengthSpec::Fill)
            .padding_step(PANEL_CONTENT_INSET, SpacingStep::Md)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(heading_row(heading_title, tools).lead(icon_view))
}
