use std::sync::{Arc, Mutex};

use lilia_contracts::{
    TerminalCellColor, TerminalCursorShape as ContractCursorShape, TerminalGridSnapshot,
};
use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, callout, divider, dynamic, empty_state,
    heading_row, heading_tools, node_ref, on_cleanup, on_mount, scroll_foot_fade, segmented,
    segmented_option, signal, status_badge, text, theme_signal, use_context, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, Entity, FileTab,
    FileTabEvent, FindReplaceBar, FindReplaceEvent, IconButton, IconGlyph, LengthSpec, PathText,
    PopoverAlignment, PopoverPlacement, PositionSpec, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SemanticColorRole, StableNodeId, Stack, StatusBar, StatusTone,
    TerminalCell, TerminalCursor, TerminalCursorShape, TerminalEvent, TerminalPalette,
    TerminalPosition, TerminalScreen, TerminalView, Text, TextArea, Toolbar,
};
use nana_ui::theme::{
    CompiledTheme, SpacingStep, TextWeight, ThemeAppearance, ThemeToken, TypeRole, space,
};
use nana_ui::{ButtonKind, KeyInput, KeyState};

use crate::messages::{DesktopMessage, ShellMsg, TerminalBrowserMsg};
use crate::panels::{PANEL_INSET_X, surface_item_card};
use crate::store::{
    PtyDetectedLinkRowStoreFields, PtyTabRowStoreFields, ShellStoreStoreFields,
    TerminalRecordRowStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};
use crate::target_ids::{self, TargetRegistry, bind_target, bind_target_dynamic};
use crate::view::DesktopDispatcher;

pub fn ansi_basic_color(index: u16, bright: bool, is_light: bool) -> [f32; 4] {
    let appearance = if is_light {
        ThemeAppearance::Light
    } else {
        ThemeAppearance::Dark
    };
    let slot = (index as usize & 0x7) + if bright { 8 } else { 0 };
    TerminalPalette::for_appearance(appearance).ansi16[slot]
}

fn ansi_256_color(code: u8, is_light: bool) -> [f32; 4] {
    match code {
        0..=7 => ansi_basic_color(u16::from(code), false, is_light),
        8..=15 => ansi_basic_color(u16::from(code - 8), true, is_light),
        16..=231 => {
            let v = code - 16;
            let r = v / 36;
            let g = (v % 36) / 6;
            let b = v % 6;
            let scale = |c: u8| {
                if c == 0 {
                    0.0
                } else {
                    (55.0 + f32::from(c) * 40.0) / 255.0
                }
            };
            [scale(r), scale(g), scale(b), 1.0]
        }
        232..=255 => {
            let gray = (8.0 + f32::from(code - 232) * 10.0) / 255.0;
            [gray, gray, gray, 1.0]
        }
    }
}

fn resolve_terminal_color(color: TerminalCellColor, is_light: bool) -> Option<[f32; 4]> {
    match color {
        TerminalCellColor::Default => None,
        TerminalCellColor::Indexed(code) => Some(ansi_256_color(code, is_light)),
        TerminalCellColor::Rgb([r, g, b]) => Some([
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            1.0,
        ]),
    }
}

pub fn grid_snapshot_to_terminal_screen(
    snapshot: &TerminalGridSnapshot,
    appearance: ThemeAppearance,
) -> TerminalScreen {
    let columns = snapshot.columns.max(1);
    let rows = snapshot.rows.max(1);
    let total = usize::from(columns) * usize::from(rows);
    let is_light = appearance == ThemeAppearance::Light;

    let mut cells: Vec<TerminalCell> = snapshot
        .cells
        .iter()
        .take(total)
        .map(|cell| {
            let cell_width = cell.width.min(2);
            TerminalCell {
                text: Arc::from(cell.text.as_str()),
                width: cell_width,
                foreground: resolve_terminal_color(cell.foreground, is_light),
                background: resolve_terminal_color(cell.background, is_light),
                bold: cell.bold,
                underline: cell.underline,
                dim: cell.dim,
                italic: cell.italic,
                inverse: cell.inverse,
            }
        })
        .collect();
    if cells.len() < total {
        cells.resize_with(total, TerminalCell::default);
    }

    let cursor = snapshot.cursor.map(|cur| TerminalCursor {
        position: TerminalPosition {
            row: cur.position.row.min(rows.saturating_sub(1)),
            column: cur.position.column.min(columns.saturating_sub(1)),
        },
        shape: match cur.shape {
            ContractCursorShape::Block => TerminalCursorShape::Block,
            ContractCursorShape::Bar => TerminalCursorShape::Bar,
            ContractCursorShape::Underline => TerminalCursorShape::Underline,
        },
        visible: cur.visible,
    });

    TerminalScreen {
        columns,
        rows,
        cells: cells.into(),
        cursor,
        application_cursor: snapshot.application_cursor,
        bracketed_paste: snapshot.bracketed_paste,
    }
}

fn terminal_log_area(role: SemanticColorRole) -> TextArea {
    let mut area = TextArea::new("")
        .read_only(true)
        .bare(true)
        .auto_grow(1, 14)
        .accessible_name("命令输出文本");
    area.style.foreground = Some(role);
    {
        let layout = area.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.text_ext.font_family = Some(String::from("monospace"));
    }
    area
}

fn build_pty_toolbar_actions(
    store: Store<WorkbenchStore>,
    selected_terminal_text: Signal<String>,
) -> impl IntoView {
    let tools = store.tools();
    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .shrink(0.0),
    )
    .children((
        when(
            move || !tools.active_pty_id().get().is_empty(),
            move || {
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((
                    bind_target(
                        widget(
                            IconButton::new(tabler::SEARCH, "搜索终端输出")
                                .size(ControlSize::Small)
                                .with_tooltip("搜索终端输出"),
                        )
                        .bind(move |btn| {
                            btn.kind = if tools.pty_search_open().get() {
                                ButtonKind::Selected
                            } else {
                                ButtonKind::Text
                            };
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                TerminalBrowserMsg::PtyToggleSearch,
                            ));
                        }),
                        target_ids::TERMINAL_CMD_SEARCH_TOGGLE,
                    ),
                    widget(
                        ActionMenu::new()
                            .trigger_icon(tabler::DOTS, "更多终端操作")
                            .bare_trigger(true)
                            .compact_trigger(true)
                            .placement(PopoverPlacement::Bottom)
                            .alignment(PopoverAlignment::End),
                    )
                    .children((
                        bind_target(
                            widget(ActionMenuItem::new("复制选中内容").leading(tabler::COPY))
                                .disabled(move || selected_terminal_text.get().is_empty())
                                .on_cx(move |_, _: &Activate, cx| {
                                    let text = selected_terminal_text.get_untracked();
                                    if !text.is_empty() {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            TerminalBrowserMsg::PtyCopySelection(text),
                                        ));
                                    }
                                }),
                            target_ids::TERMINAL_CMD_COPY,
                        ),
                        bind_target(
                            widget(ActionMenuItem::new("粘贴").leading(tabler::CLIPBOARD)).on_cx(
                                |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        TerminalBrowserMsg::PtyPasteClipboard,
                                    ));
                                },
                            ),
                            target_ids::TERMINAL_CMD_PASTE,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("发送中断 (Ctrl+C)").leading(tabler::BOLT_OFF),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    TerminalBrowserMsg::PtySendInterrupt,
                                ));
                            }),
                            target_ids::TERMINAL_CMD_INTERRUPT,
                        ),
                        bind_target(
                            widget(ActionMenuItem::new("清空屏幕").leading(tabler::CLEAR_ALL))
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        TerminalBrowserMsg::PtyClearScreen,
                                    ));
                                }),
                            target_ids::TERMINAL_CMD_CLEAR,
                        ),
                    )),
                ))
            },
        ),
        when(
            move || !tools.pty_tabs().is_empty(),
            || {
                bind_target(
                    widget(
                        IconButton::new(tabler::PLUS, "新建终端")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small)
                            .with_tooltip("新建终端"),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            TerminalBrowserMsg::PtySpawnTab,
                        ));
                    }),
                    target_ids::TERMINAL_NEW_TAB,
                )
            },
        ),
        bind_target(
            widget(
                ActionMenu::new()
                    .trigger_icon(tabler::CHEVRON_DOWN, "选择 Shell")
                    .bare_trigger(true)
                    .compact_trigger(true)
                    .placement(PopoverPlacement::Bottom)
                    .alignment(PopoverAlignment::End),
            )
            .children((
                widget(ActionMenuItem::new("系统默认 Shell").leading(tabler::TERMINAL_2)).on_cx(
                    |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            TerminalBrowserMsg::PtySpawnTabWithShell(None),
                        ));
                    },
                ),
                dynamic(
                    move || tools.available_shells().get(),
                    move |shells| {
                        shells
                            .iter()
                            .map(|(program, label)| {
                                let program_val = program.clone();
                                let target_id =
                                    format!("{}{}", target_ids::TERMINAL_SHELL_PREFIX, program);
                                bind_target_dynamic(
                                    widget(
                                        ActionMenuItem::new(label.clone())
                                            .leading(tabler::TERMINAL),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                TerminalBrowserMsg::PtySpawnTabWithShell(Some(
                                                    program_val.clone(),
                                                )),
                                            ));
                                        },
                                    ),
                                    target_id,
                                )
                            })
                            .collect::<Vec<_>>()
                    },
                ),
            )),
            target_ids::TERMINAL_SHELL_MENU,
        ),
    ))
}

pub fn build_terminal_dock_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let theme = theme_signal();
    let selected_terminal_text = signal(String::new());
    let dock_header = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(PANEL_INSET_X, SpacingStep::Xs)
            .surface(SemanticColorRole::Header)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(
        heading_row(
            widget(
                Text::new("终端")
                    .role(TypeRole::Meta)
                    .color(SemanticColorRole::Muted),
            ),
            heading_tools((
                build_pty_toolbar_actions(store, selected_terminal_text),
                widget(IconButton::tool(tabler::X, "关闭底部终端")).on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        TerminalBrowserMsg::ToggleRightTerminalDock,
                    ));
                }),
            )),
        )
        .lead(widget(
            IconGlyph::new(tabler::TERMINAL_2)
                .size_role(TypeRole::Hint)
                .role(SemanticColorRole::Muted),
        )),
    );

    widget(
        Stack::fill_column(0.0)
            .surface(SemanticColorRole::Surface)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        dock_header,
        divider(),
        build_interactive_pty_track(store, theme, selected_terminal_text),
    ))
}

pub fn build_terminal_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let theme = theme_signal();
    let selected_terminal_text = signal(String::new());
    let mut top_toolbar = Toolbar::new().label("终端工具栏").chrome(false);
    top_toolbar.style.layout_mut().theme.padding_left =
        Some(ThemeToken::Space(PANEL_INSET_X).into());
    top_toolbar.style.layout_mut().theme.padding_right =
        Some(ThemeToken::Space(PANEL_INSET_X).into());
    let subtab_bar = widget(top_toolbar).children((
        segmented().label("终端视图").children((
            bind_target(
                segmented_option("交互终端")
                    .selected(move || tools.terminal_subtab().get() != "agent")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            TerminalBrowserMsg::SetTerminalSubtab("interactive"),
                        ));
                    }),
                target_ids::TERMINAL_SUBTAB_INTERACTIVE,
            ),
            bind_target(
                segmented_option("代理命令记录")
                    .selected(move || tools.terminal_subtab().get() == "agent")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            TerminalBrowserMsg::SetTerminalSubtab("agent"),
                        ));
                    }),
                target_ids::TERMINAL_SUBTAB_AGENT,
            ),
        )),
        widget(Stack::spacer()),
        when(
            move || tools.terminal_subtab().get() != "agent",
            move || build_pty_toolbar_actions(store, selected_terminal_text),
        ),
        when(
            move || {
                tools.terminal_subtab().get() == "agent" && tools.agent_terminal_running().get()
            },
            move || {
                bind_target(
                    widget(
                        Button::new("停止命令")
                            .kind(ButtonKind::Danger)
                            .size(ControlSize::Small)
                            .icon(tabler::PLAYER_STOP),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            TerminalBrowserMsg::CancelActiveAgentTerminal,
                        ));
                    }),
                    target_ids::TERMINAL_STOP_AGENT,
                )
            },
        ),
    ));

    let body = dynamic(
        move || tools.terminal_subtab().get() == "agent",
        move |is_agent| {
            if *is_agent {
                build_agent_records_track(store).into_any()
            } else {
                build_interactive_pty_track(store, theme, selected_terminal_text).into_any()
            }
        },
    )
    .grow();

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        subtab_bar,
        divider(),
        body,
    ))
}

fn build_interactive_pty_track(
    store: Store<WorkbenchStore>,
    theme: Signal<Arc<CompiledTheme>>,
    selected_terminal_text: Signal<String>,
) -> impl IntoView {
    let tools = store.tools();

    let tab_strip = when(
        move || tools.pty_tabs().len() > 1,
        move || {
            widget(
                Stack::column(0.0)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
                        .wrap(true)
                        .align(AlignSpec::Center)
                        .padding_step(PANEL_INSET_X, SpacingStep::Xs)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    tools
                        .pty_tabs()
                        .keyed(|tab| tab.session_id.clone())
                        .each(move |tab| {
                            let select_id = tab.session_id().get_untracked();
                            let active_check_id = select_id.clone();
                            let close_id = select_id.clone();
                            let target_sid = select_id.clone();
                            bind_target(
                                widget(
                                    FileTab::new(tab.title().get_untracked())
                                        .icon(tabler::TERMINAL)
                                        .close_label("关闭终端"),
                                )
                                .bind(move |ft| {
                                    let title = tab.title().get();
                                    let cwd = tab.cwd().get();
                                    let alive = tab.alive().get();
                                    let cwd_short = short_cwd_basename(&cwd);
                                    let base_label = if cwd_short.is_empty() {
                                        title
                                    } else {
                                        format!("{title} · {cwd_short}")
                                    };
                                    let display_title = if alive {
                                        base_label
                                    } else {
                                        format!("{base_label} (已退出)")
                                    };
                                    ft.label = Arc::from(display_title);
                                    ft.selected = tools.active_pty_id().get() == active_check_id;
                                })
                                .on_cx(
                                    move |_, event: &FileTabEvent, cx| match event {
                                        FileTabEvent::Activate => {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    TerminalBrowserMsg::PtySelectTab(
                                                        select_id.clone(),
                                                    ),
                                                ),
                                            );
                                        }
                                        FileTabEvent::Close => {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    TerminalBrowserMsg::PtyCloseTab(
                                                        close_id.clone(),
                                                    ),
                                                ),
                                            );
                                        }
                                    },
                                ),
                                target_ids::terminal_pty_tab_target_id(&target_sid),
                            )
                        }),
                ),
                divider(),
            ))
        },
    );

    let terminal_stage = dynamic(
        move || tools.active_pty_id().get(),
        move |active_id| {
            selected_terminal_text.set(String::new());
            if active_id.is_empty() {
                return widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Md)
                        .padding_step(PANEL_INSET_X, SpacingStep::Xxxl)
                        .align(AlignSpec::Center)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    empty_state("尚未打开交互终端")
                        .message(Some(Arc::from(
                            "点击“新建终端”在当前工作区启动持久交互式 Shell 会话，支持实时输入与调整尺寸。",
                        )))
                        .compact(true)
                        .action(bind_target(
                            widget(
                                Button::new("新建终端")
                                    .kind(ButtonKind::Primary)
                                    .size(ControlSize::Medium)
                                    .icon(tabler::TERMINAL),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::PtySpawnTab));
                            }),
                            target_ids::TERMINAL_EMPTY_NEW_TAB,
                        )),
                )
                .into_any();
            }

            let dispatcher = use_context::<DesktopDispatcher>();
            let initial_snapshot = tools.pty_screen().get_untracked();
            let initial_appearance = theme.get_untracked().appearance();
            let screen = grid_snapshot_to_terminal_screen(&initial_snapshot, initial_appearance);
            let mut view = TerminalView::new(screen);
            {
                let layout = view.style.layout_mut();
                layout.width = Some(LengthSpec::Fill);
                layout.height = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.min_height = Some(LengthSpec::Px(0.0));
                layout.flex_grow = Some(1.0);
                layout.flex_shrink = Some(1.0);
            }
            let event_session_id = active_id.clone();
            let mut cached_snapshot = initial_snapshot;
            let mut cached_appearance = initial_appearance;
            let term_ref = node_ref();
            let key_dispatcher = dispatcher.clone();
            on_mount(move |cx| {
                let Some(id) = term_ref.get_untracked() else {
                    return;
                };
                let entity = Entity::<TerminalView>::from_stable_id(id);
                let sel_for_copy = selected_terminal_text;
                let _ = cx.on_view_key(entity, move |_, key: &KeyInput| {
                    if key.state == KeyState::Pressed && key.modifiers.shift {
                        let primary = (key.modifiers.control || key.modifiers.meta) && !key.modifiers.alt;
                        if primary {
                            match key.logical.0.to_ascii_lowercase().as_str() {
                                "c" => {
                                    let text = sel_for_copy.get_untracked();
                                    if !text.is_empty()
                                        && let Some(ref d) = key_dispatcher
                                    {
                                        d.dispatch(TerminalBrowserMsg::PtyCopySelection(text).into());
                                        return true;
                                    }
                                }
                                "v" => {
                                    if let Some(ref d) = key_dispatcher {
                                        d.dispatch(TerminalBrowserMsg::PtyPasteClipboard.into());
                                        return true;
                                    }
                                }
                                _ => {}
                            }
                        }
                        match key.logical.0.as_ref() {
                            "PageUp" => {
                                if let Some(ref d) = key_dispatcher {
                                    d.dispatch(TerminalBrowserMsg::PtyScrollbackStep(12).into());
                                    return true;
                                }
                            }
                            "PageDown" => {
                                if let Some(ref d) = key_dispatcher {
                                    d.dispatch(TerminalBrowserMsg::PtyScrollbackStep(-12).into());
                                    return true;
                                }
                            }
                            _ => {}
                        }
                    }
                    false
                });
            });
            let terminal_widget = bind_target(
                widget(view)
                    .node_ref(term_ref)
                    .bind(move |tv| {
                        let snapshot = tools.pty_screen().get();
                        let appearance = theme.get().appearance();
                        if snapshot != cached_snapshot || appearance != cached_appearance {
                            tv.screen = grid_snapshot_to_terminal_screen(&snapshot, appearance);
                            cached_snapshot = snapshot;
                            cached_appearance = appearance;
                        }
                    })
                    .on_cx(move |tv, event: &TerminalEvent, cx| match event {
                        TerminalEvent::Input(bytes) => {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::PtySendInput {
                                    session_id: event_session_id.clone(),
                                    bytes: bytes.clone(),
                                },
                            ));
                        }
                        TerminalEvent::Resize { columns, rows } => {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::PtyResize {
                                    session_id: event_session_id.clone(),
                                    cols: *columns,
                                    rows: *rows,
                                },
                            ));
                        }
                        TerminalEvent::SelectionChanged(sel) => {
                            let text = if sel.is_some() {
                                tv.selected_text()
                            } else {
                                String::new()
                            };
                            selected_terminal_text.set(text);
                        }
                    }),
                target_ids::TERMINAL_PTY_VIEW,
            );

            let status_session_id = active_id.clone();
            let mut status_bar = StatusBar::new().label("终端状态").chrome(false);
            status_bar.style.layout_mut().theme.padding_left =
                Some(ThemeToken::Space(PANEL_INSET_X).into());
            status_bar.style.layout_mut().theme.padding_right =
                Some(ThemeToken::Space(PANEL_INSET_X).into());
            let pty_status_bar = widget(status_bar).children((
                widget(PathText::new(""))
                    .value(move || {
                        let cwd = tools
                            .pty_tabs()
                            .get()
                            .into_iter()
                            .find(|t| t.session_id == status_session_id)
                            .map(|t| t.cwd)
                            .unwrap_or_default();
                        if cwd.trim().is_empty() {
                            Arc::<str>::from("当前目录")
                        } else {
                            Arc::<str>::from(display_path(&cwd, false))
                        }
                    })
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
                widget(Stack::spacer()),
                when(
                    move || tools.pty_scrollback_len().get() > 0,
                    move || {
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xxs)
                                .align(AlignSpec::Center)
                                .shrink(0.0),
                        )
                            .children((
                                bind_target(
                                    widget(
                                        IconButton::new(tabler::CHEVRON_UP, "向上回看")
                                            .kind(ButtonKind::Text)
                                            .size(ControlSize::Small),
                                    )
                                    .disabled(move || {
                                        tools.pty_scrollback_offset().get()
                                            >= tools.pty_scrollback_len().get()
                                    })
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            TerminalBrowserMsg::PtyScrollbackStep(12),
                                        ));
                                    }),
                                    target_ids::TERMINAL_SCROLL_UP,
                                ),
                                bind_target(
                                    widget(
                                        IconButton::new(tabler::CHEVRON_DOWN, "向下滚动")
                                            .kind(ButtonKind::Text)
                                            .size(ControlSize::Small),
                                    )
                                    .disabled(move || tools.pty_scrollback_offset().get() == 0)
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            TerminalBrowserMsg::PtyScrollbackStep(-12),
                                        ));
                                    }),
                                    target_ids::TERMINAL_SCROLL_DOWN,
                                ),
                                when(
                                    move || tools.pty_scrollback_offset().get() > 0,
                                    move || {
                                        bind_target(
                                            widget(
                                                Button::new("回到底部")
                                                    .kind(ButtonKind::Subtle)
                                                    .size(ControlSize::Small),
                                            )
                                            .label(move || {
                                                format!(
                                                    "回到底部 (-{})",
                                                    tools.pty_scrollback_offset().get()
                                                )
                                            })
                                            .on_cx(|_, _: &Activate, cx| {
                                                cx.dispatch_program_all(DesktopMessage::from(
                                                    TerminalBrowserMsg::PtyScrollbackBottom,
                                                ));
                                            }),
                                            target_ids::TERMINAL_SCROLL_BOTTOM,
                                        )
                                    },
                                ),
                            ))
                    },
                ),
                {
                    let shell_sid = active_id.clone();
                    status_badge(move || {
                        let shell = tools
                            .pty_tabs()
                            .get()
                            .into_iter()
                            .find(|t| t.session_id == shell_sid)
                            .map(|t| t.shell)
                            .unwrap_or_default();
                        if shell.trim().is_empty() {
                            Arc::<str>::from("Shell")
                        } else {
                            Arc::<str>::from(short_cwd_basename(&shell))
                        }
                    })
                    .tone(StatusTone::Neutral)
                    .compact(true)
                },
                {
                    let alive_sid = active_id.clone();
                    let alive_sid_tone = active_id.clone();
                    status_badge(move || {
                        let alive = tools
                            .pty_tabs()
                            .get()
                            .into_iter()
                            .find(|t| t.session_id == alive_sid)
                            .is_some_and(|t| t.alive);
                        if alive {
                            Arc::<str>::from("运行中")
                        } else {
                            Arc::<str>::from("已退出")
                        }
                    })
                    .tone(move || {
                        let alive = tools
                            .pty_tabs()
                            .get()
                            .into_iter()
                            .find(|t| t.session_id == alive_sid_tone)
                            .is_some_and(|t| t.alive);
                        if alive {
                            StatusTone::Success
                        } else {
                            StatusTone::Neutral
                        }
                    })
                    .compact(true)
                },
            ));

            let search_bar = when(
                move || tools.pty_search_open().get(),
                move || {
                    let bar_ref = node_ref();
                    let registered: Arc<Mutex<Option<StableNodeId>>> = Arc::new(Mutex::new(None));
                    if let Some(registry) = use_context::<TargetRegistry>() {
                        let mount_reg = registry.clone();
                        let mount_slot = Arc::clone(&registered);
                        on_mount(move |cx| {
                            if let Some(bar_id) = bar_ref.get_untracked()
                                && let Ok(Some(qid)) = cx.read(
                                    Entity::<FindReplaceBar>::from_stable_id(bar_id),
                                    |bar| bar.query_input_id(),
                                )
                            {
                                mount_reg.register(target_ids::TERMINAL_SEARCH_INPUT, qid);
                                if let Ok(mut guard) = mount_slot.lock() {
                                    *guard = Some(qid);
                                }
                            }
                        });
                        on_cleanup(move || {
                            if let Ok(mut guard) = registered.lock()
                                && let Some(qid) = guard.take()
                            {
                                registry.unregister(target_ids::TERMINAL_SEARCH_INPUT, qid);
                            }
                        });
                    }
                    widget(
                        FindReplaceBar::new()
                            .read_only(true)
                            .expanded(false)
                            .query(tools.pty_search_query().get_untracked())
                            .query_placeholder("在终端缓冲区中搜索...")
                            .label("终端搜索"),
                    )
                    .node_ref(bar_ref)
                    .bind(move |bar| {
                        let q = tools.pty_search_query().get();
                        if bar.query != q {
                            bar.query = q.clone();
                        }
                        let total = tools.pty_search_matches().len();
                        let feedback = if total == 0 {
                            if q.trim().is_empty() {
                                String::new()
                            } else {
                                String::from("无匹配")
                            }
                        } else {
                            let cur = tools.pty_search_current().get().min(total - 1) + 1;
                            format!("{cur}/{total}")
                        };
                        bar.feedback = Arc::from(feedback);
                    })
                    .on_cx(|_, ev: &FindReplaceEvent, cx| match ev {
                        FindReplaceEvent::QueryChanged(next) => {
                            cx.dispatch_program_all(DesktopMessage::from(
                                TerminalBrowserMsg::PtySearchQueryChanged(next.clone()),
                            ));
                        }
                        FindReplaceEvent::Previous => {
                            cx.dispatch_program_all(DesktopMessage::from(
                                TerminalBrowserMsg::PtySearchStep(-1),
                            ));
                        }
                        FindReplaceEvent::Next => {
                            cx.dispatch_program_all(DesktopMessage::from(
                                TerminalBrowserMsg::PtySearchStep(1),
                            ));
                        }
                        _ => {}
                    })
                },
            );

            let detected_links_bar = when(
                move || !tools.pty_detected_links().is_empty(),
                move || {
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .padding_step(SpacingStep::Md, SpacingStep::Xxs)
                            .surface(SemanticColorRole::Subtle)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("可跳转链接：")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        ),
                        tools
                            .pty_detected_links()
                            .keyed(|link| link.target.clone())
                            .each(|link| {
                                let target = link.target().get_untracked();
                                let label = link.label().get_untracked();
                                let is_url = link.is_url().get_untracked();
                                let click_target = target.clone();
                                let tid = format!("{}{target}", target_ids::TERMINAL_LINK_PREFIX);
                                bind_target_dynamic(
                                    widget(
                                        Button::new(label)
                                            .kind(ButtonKind::Text)
                                            .size(ControlSize::Small)
                                            .icon(if is_url {
                                                tabler::WORLD
                                            } else {
                                                tabler::FILE_CODE
                                            }),
                                    )
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            TerminalBrowserMsg::PtyOpenDetectedLink(
                                                click_target.clone(),
                                            ),
                                        ));
                                    }),
                                    tid,
                                )
                            })
                            .container(widget(
                                Stack::bar(0.0)
                                    .gap_step(SpacingStep::Xxs)
                                    .wrap(true)
                                    .align(AlignSpec::Center),
                            )),
                    ))
                },
            );

            widget(
                Stack::fill_column(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                search_bar,
                widget(
                    Stack::fill_column(0.0)
                        .grow(1.0)
                        .shrink(1.0)
                        .surface(SemanticColorRole::Background)
                        .padding_step(SpacingStep::Sm, SpacingStep::Xs)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children(terminal_widget),
                detected_links_bar,
                divider(),
                pty_status_bar,
            ))
            .into_any()
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((tab_strip, terminal_stage))
}

fn build_agent_records_track(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let focus_banner = callout(tabler::FILTER, StatusTone::Info, move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            String::new()
        } else {
            let summary = tools
                .terminal_records()
                .get()
                .into_iter()
                .find(|r| r.id == focus)
                .map(|r| localize_command_summary(&r.call_summary))
                .unwrap_or_else(|| String::from("已筛选命令记录"));
            format!("仅看命令：{summary}")
        }
    })
    .trailing(bind_target(
        widget(
            Button::new("查看全部")
                .kind(ButtonKind::Text)
                .size(ControlSize::Small),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ShellMsg::OpenActivityDetail {
                    tab: WorkbenchTab::Terminal,
                    focus_id: None,
                },
            ));
        }),
        target_ids::TERMINAL_FOCUS_CLEAR,
    ));

    let live_stream_card = when(
        move || {
            tools.agent_terminal_running().get()
                || !tools.live_terminal_stdout().get().is_empty()
                || !tools.live_terminal_stderr().get().is_empty()
        },
        move || {
            widget(surface_item_card(SpacingStep::Sm)).children((
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
                        .wrap(true)
                        .align(AlignSpec::Center)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    status_badge(Arc::<str>::from("实时输出"))
                        .tone(StatusTone::Info)
                        .compact(true),
                    widget(
                        Text::new("正在执行代理终端命令")
                            .weight(TextWeight::Medium)
                            .color(SemanticColorRole::Text)
                            .truncating(),
                    ),
                    widget(Stack::spacer()),
                    text(move || {
                        let ms = tools.live_terminal_elapsed_ms().get();
                        if ms == 0 {
                            String::from("运行中")
                        } else if ms < 1000 {
                            format!("{ms} ms")
                        } else {
                            format!("{:.1} s", ms as f64 / 1000.0)
                        }
                    })
                    .foreground(Some(SemanticColorRole::Muted)),
                )),
                when(
                    move || !tools.live_terminal_stdout().get().is_empty(),
                    move || {
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xs)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            divider(),
                            widget(
                                Text::new("标准输出（实时）")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Muted),
                            ),
                            widget(terminal_log_area(SemanticColorRole::Text))
                                .value(tools.live_terminal_stdout()),
                        ))
                    },
                ),
                when(
                    move || !tools.live_terminal_stderr().get().is_empty(),
                    move || {
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xs)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            divider(),
                            widget(
                                Text::new("标准错误（实时）")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Danger),
                            ),
                            widget(terminal_log_area(SemanticColorRole::Danger))
                                .value(tools.live_terminal_stderr()),
                        ))
                    },
                ),
            ))
        },
    );

    let has_visible_records = move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            !tools.terminal_records().is_empty()
        } else {
            tools
                .terminal_records()
                .get()
                .iter()
                .any(|row| row.id == focus)
        }
    };

    let list_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xl)
            .padding_step(PANEL_INSET_X, SpacingStep::Xl)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        live_stream_card,
        when(
            move || {
                !has_visible_records()
                    && !tools.agent_terminal_running().get()
                    && tools.live_terminal_stdout().get().is_empty()
                    && tools.live_terminal_stderr().get().is_empty()
            },
            move || {
                let is_filtered = !shell.activity_focus_id().get().is_empty();
                let base = empty_state(if is_filtered {
                    "未找到聚焦的命令记录"
                } else {
                    "暂无代理命令执行记录"
                })
                .message(Some(Arc::from(if is_filtered {
                    "当前筛选条件未匹配到命令记录，可查看全部记录。"
                } else {
                    "已批准的代理终端命令输出与耗时记录将显示在此处。"
                })))
                .compact(true);
                if is_filtered {
                    base.action(
                        widget(
                            Button::new("查看全部")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::OpenActivityDetail {
                                    tab: WorkbenchTab::Terminal,
                                    focus_id: None,
                                },
                            ));
                        }),
                    )
                    .into_any()
                } else {
                    base.into_any()
                }
            },
        ),
        tools
            .terminal_records()
            .keyed(|row| row.id.clone())
            .each(move |row| {
                let row_id = row.id().get_untracked();
                widget(surface_item_card(SpacingStep::Sm))
                    .visible(move || {
                        let focus = shell.activity_focus_id().get();
                        focus.is_empty() || focus == row_id
                    })
                    .children((
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .wrap(true)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("")
                                    .weight(TextWeight::Medium)
                                    .color(SemanticColorRole::Text)
                                    .truncating(),
                            )
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0))
                            .value(move || localize_command_summary(&row.call_summary().get())),
                            widget(Stack::spacer()),
                            text(move || localize_duration_label(&row.duration_label().get()))
                                .foreground(Some(SemanticColorRole::Muted))
                                .visible(move || !row.duration_label().get().is_empty()),
                            status_badge(move || {
                                Arc::<str>::from(localize_exit_label(&row.exit_label().get()))
                            })
                            .tone(move || {
                                if row.is_error().get() {
                                    StatusTone::Danger
                                } else {
                                    StatusTone::Success
                                }
                            })
                            .compact(true),
                        )),
                        when(
                            move || !row.stdout().get().is_empty(),
                            move || {
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xs)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    divider(),
                                    widget(
                                        Text::new("标准输出")
                                            .role(TypeRole::Hint)
                                            .weight(TextWeight::Semibold)
                                            .color(SemanticColorRole::Muted),
                                    ),
                                    widget(terminal_log_area(SemanticColorRole::Text))
                                        .value(row.stdout()),
                                ))
                            },
                        ),
                        when(
                            move || !row.stderr().get().is_empty(),
                            move || {
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xs)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    divider(),
                                    widget(
                                        Text::new("标准错误")
                                            .role(TypeRole::Hint)
                                            .weight(TextWeight::Semibold)
                                            .color(SemanticColorRole::Danger),
                                    ),
                                    widget(terminal_log_area(SemanticColorRole::Danger))
                                        .value(row.stderr()),
                                ))
                            },
                        ),
                    ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let scroll_gutter = ThemeToken::Space(SpacingStep::Xxxl);
    let scroll_stage = widget(
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.position = PositionSpec::Relative;
            }),
    )
    .children((
        widget(ScrollView::fill_gutter(ScrollAxes::Vertical, scroll_gutter).label("代理终端记录"))
            .children(list_body),
        scroll_foot_fade(space::XXXL, SemanticColorRole::Raised).clear_of_theme(scroll_gutter),
    ));

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0)))
        .children((focus_banner, scroll_stage))
}

fn short_cwd_basename(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or(trimmed)
        .to_owned()
}

fn localize_command_summary(summary: &str) -> String {
    if let Some(rest) = summary.strip_prefix("terminal.exec") {
        format!("终端命令{rest}")
    } else {
        summary.to_owned()
    }
}

fn localize_exit_label(label: &str) -> String {
    match label {
        "Timed out" => String::from("已超时"),
        "recorded" => String::from("已记录"),
        "trajectory" => String::from("轨迹记录"),
        "exit --" => String::from("退出码 --"),
        _ => {
            if let Some(code) = label.strip_prefix("exit ") {
                format!("退出码 {code}")
            } else {
                label.to_owned()
            }
        }
    }
}

fn localize_duration_label(label: &str) -> String {
    if label == "truncated" {
        String::from("输出已截断")
    } else if let Some(prefix) = label.strip_suffix(" · truncated") {
        format!("{prefix} · 已截断")
    } else {
        label.to_owned()
    }
}
