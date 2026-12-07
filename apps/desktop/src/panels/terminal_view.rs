use std::sync::Arc;

use lilia_contracts::{
    TerminalCellColor, TerminalCursorShape as ContractCursorShape, TerminalGridSnapshot,
};
use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, callout, divider, dynamic, empty_state,
    node_ref, on_mount, segmented, segmented_option, signal, status_badge, text, text_input,
    theme_signal, use_context, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, Entity, FileTab,
    FileTabEvent, IconButton, LengthSpec, PathText, PopoverPlacement, SegmentedOptionChosen,
    SemanticColorRole, Stack, StatusTone, TerminalCell, TerminalCursor, TerminalCursorShape,
    TerminalEvent, TerminalPosition, TerminalScreen, TerminalView, Text, TextChanged,
    TextSubmitted, Toolbar, WhiteSpaceSpec,
};
use nana_ui::theme::{
    CompiledTheme, HAIRLINE, RadiusTier, SpacingStep, TextWeight, ThemeAppearance, TypeRole,
};
use nana_ui::{ButtonKind, KeyInput, KeyState};

use crate::messages::{DesktopMessage, ShellMsg, TerminalBrowserMsg};
use crate::panels::{outlined_item_card, vertical_fill_scroll};
use crate::store::{
    PtyDetectedLinkRowStoreFields, PtyTabRowStoreFields, ShellStoreStoreFields,
    TerminalRecordRowStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};
use crate::view::DesktopDispatcher;

const TERMINAL_PANE_MIN_HEIGHT_PX: f32 = 220.0;

pub fn ansi_basic_color(index: u16, bright: bool, is_light: bool) -> [f32; 4] {
    if is_light {
        return match (index, bright) {
            (0, false) => [0.10, 0.11, 0.14, 1.0],
            (1, false) => [0.76, 0.16, 0.14, 1.0],
            (2, false) => [0.08, 0.46, 0.22, 1.0],
            (3, false) => [0.56, 0.36, 0.02, 1.0],
            (4, false) => [0.05, 0.39, 0.78, 1.0],
            (5, false) => [0.54, 0.19, 0.68, 1.0],
            (6, false) => [0.04, 0.44, 0.54, 1.0],
            (7, false) => [0.32, 0.35, 0.41, 1.0],
            (0, true) => [0.38, 0.42, 0.48, 1.0],
            (1, true) => [0.69, 0.12, 0.12, 1.0],
            (2, true) => [0.06, 0.40, 0.18, 1.0],
            (3, true) => [0.48, 0.30, 0.00, 1.0],
            (4, true) => [0.03, 0.31, 0.67, 1.0],
            (5, true) => [0.44, 0.15, 0.58, 1.0],
            (6, true) => [0.02, 0.36, 0.46, 1.0],
            _ => [0.12, 0.14, 0.18, 1.0],
        };
    }
    match (index, bright) {
        (0, false) => [0.15, 0.16, 0.19, 1.0],
        (1, false) => [0.88, 0.35, 0.35, 1.0],
        (2, false) => [0.34, 0.78, 0.48, 1.0],
        (3, false) => [0.89, 0.72, 0.30, 1.0],
        (4, false) => [0.35, 0.62, 0.94, 1.0],
        (5, false) => [0.76, 0.46, 0.88, 1.0],
        (6, false) => [0.30, 0.78, 0.82, 1.0],
        (7, false) => [0.84, 0.86, 0.90, 1.0],
        (0, true) => [0.46, 0.49, 0.54, 1.0],
        (1, true) => [0.96, 0.48, 0.48, 1.0],
        (2, true) => [0.48, 0.88, 0.59, 1.0],
        (3, true) => [0.96, 0.84, 0.44, 1.0],
        (4, true) => [0.52, 0.75, 0.98, 1.0],
        (5, true) => [0.87, 0.62, 0.96, 1.0],
        (6, true) => [0.48, 0.89, 0.92, 1.0],
        _ => [0.97, 0.98, 0.99, 1.0],
    }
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

fn terminal_output_text(role: SemanticColorRole) -> Text {
    let mut output = Text::new("").role(TypeRole::Meta).color(role);
    {
        let layout = output.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.white_space = WhiteSpaceSpec::PreWrap;
        layout.text_ext.font_family = Some(String::from("monospace"));
    }
    output
}

pub fn build_terminal_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let theme = theme_signal();
    let selected_terminal_text = signal(String::new());
    let subtab_bar = widget(Toolbar::new().label("终端工具栏").chrome(false)).children((
        segmented().label("终端视图").children((
            bind_target(
                segmented_option("交互终端")
                    .selected(move || tools.terminal_subtab().get() != "agent")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            TerminalBrowserMsg::SetTerminalSubtab("interactive"),
                        ));
                    }),
                target_ids::TERMINAL_SUBTAB_INTERACTIVE,
            ),
            bind_target(
                segmented_option("代理命令记录")
                    .selected(move || tools.terminal_subtab().get() == "agent")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            TerminalBrowserMsg::SetTerminalSubtab("agent"),
                        ));
                    }),
                target_ids::TERMINAL_SUBTAB_AGENT,
            ),
        )),
        widget(Stack::spacer()),
        when(
            move || {
                tools.terminal_subtab().get() != "agent" && !tools.active_pty_id().get().is_empty()
            },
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
                            IconButton::new(tabler::COPY, "复制选中内容")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small)
                                .with_tooltip("复制 (Ctrl+Shift+C)"),
                        )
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
                        widget(
                            IconButton::new(tabler::CLIPBOARD, "粘贴")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small)
                                .with_tooltip("粘贴 (Ctrl+Shift+V)"),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::PtyPasteClipboard,
                            ));
                        }),
                        target_ids::TERMINAL_CMD_PASTE,
                    ),
                    bind_target(
                        widget(
                            IconButton::new(tabler::BOLT_OFF, "发送中断 (Ctrl+C)")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small)
                                .with_tooltip("发送中断信号 (Ctrl+C)"),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::PtySendInterrupt,
                            ));
                        }),
                        target_ids::TERMINAL_CMD_INTERRUPT,
                    ),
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
                    bind_target(
                        widget(
                            IconButton::new(tabler::CLEAR_ALL, "清空屏幕")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small)
                                .with_tooltip("清空屏幕"),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                TerminalBrowserMsg::PtyClearScreen,
                            ));
                        }),
                        target_ids::TERMINAL_CMD_CLEAR,
                    ),
                ))
            },
        ),
        when(
            move || tools.terminal_subtab().get() != "agent",
            move || {
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((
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
                                    cx.dispatch_program_all(
                                        crate::messages::DesktopMessage::from(
                                            TerminalBrowserMsg::PtySpawnTab,
                                        ),
                                    );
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
                                .placement(PopoverPlacement::Bottom),
                        )
                        .children((
                            widget(
                                ActionMenuItem::new("系统默认 Shell").leading(tabler::TERMINAL_2),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    TerminalBrowserMsg::PtySpawnTabWithShell(None),
                                ));
                            }),
                            dynamic(
                                move || tools.available_shells().get(),
                                move |shells| {
                                    shells
                                        .iter()
                                        .map(|(program, label)| {
                                            let program_val = program.clone();
                                            let target_id = format!(
                                                "{}{}",
                                                target_ids::TERMINAL_SHELL_PREFIX,
                                                program
                                            );
                                            bind_target_dynamic(
                                                widget(
                                                    ActionMenuItem::new(label.clone())
                                                        .leading(tabler::TERMINAL),
                                                )
                                                .on_cx(move |_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            TerminalBrowserMsg::PtySpawnTabWithShell(
                                                                Some(program_val.clone()),
                                                            ),
                                                        ),
                                                    );
                                                }),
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
            },
        ),
        when(
            move || tools.terminal_subtab().get() == "agent",
            move || {
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((
                    when(
                        move || tools.agent_terminal_running().get(),
                        || {
                            bind_target(
                                widget(
                                    Button::new("停止命令")
                                        .kind(ButtonKind::Danger)
                                        .size(ControlSize::Small)
                                        .icon(tabler::PLAYER_STOP),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        TerminalBrowserMsg::CancelActiveAgentTerminal,
                                    ));
                                }),
                                target_ids::TERMINAL_STOP_AGENT,
                            )
                        },
                    ),
                    status_badge(move || {
                        let count = tools.terminal_records().len();
                        Arc::from(format!("{count} 条记录"))
                    })
                    .tone(StatusTone::Neutral)
                    .compact(true),
                ))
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
        move || !tools.pty_tabs().is_empty(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(tools.pty_tabs().keyed(|tab| tab.session_id.clone()).each(
                move |tab| {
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
                        .on_cx(move |_, event: &FileTabEvent, cx| match event {
                            FileTabEvent::Activate => {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    TerminalBrowserMsg::PtySelectTab(select_id.clone()),
                                ));
                            }
                            FileTabEvent::Close => {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    TerminalBrowserMsg::PtyCloseTab(close_id.clone()),
                                ));
                            }
                        }),
                        target_ids::terminal_pty_tab_target_id(&target_sid),
                    )
                },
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
                        .padding_step(SpacingStep::Xxxl, SpacingStep::Xxxl)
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
                layout.min_height = Some(LengthSpec::Px(TERMINAL_PANE_MIN_HEIGHT_PX));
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
            let pty_status_bar = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Md, SpacingStep::Xs)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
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
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(SpacingStep::Md, SpacingStep::Xs)
                            .surface(SemanticColorRole::Subtle)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::fill_row(0.0)
                                .min_width(LengthSpec::Px(0.0))
                                .with_layout(|layout| {
                                    layout.allow_shrink = true;
                                }),
                        )
                        .children(
                            bind_target(
                                text_input()
                                    .label("终端搜索")
                                    .placeholder("在终端缓冲区中搜索...")
                                    .model(tools.pty_search_query())
                                    .on_cx(|_, ev: &TextChanged, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            TerminalBrowserMsg::PtySearchQueryChanged(
                                                ev.value.to_string(),
                                            ),
                                        ));
                                    })
                                    .on_cx(|_, _: &TextSubmitted, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            TerminalBrowserMsg::PtySearchStep(-1),
                                        ));
                                    }),
                                target_ids::TERMINAL_SEARCH_INPUT,
                            ),
                        ),
                        widget(
                            Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        )
                        .value(move || {
                            let total = tools.pty_search_matches().len();
                            if total == 0 {
                                if tools.pty_search_query().get().trim().is_empty() {
                                    String::new()
                                } else {
                                    String::from("无匹配")
                                }
                            } else {
                                let cur = tools.pty_search_current().get().min(total - 1) + 1;
                                format!("{cur}/{total}")
                            }
                        }),
                        bind_target(
                            widget(
                                IconButton::new(tabler::CHEVRON_UP, "上一个匹配")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .disabled(move || tools.pty_search_matches().is_empty())
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    TerminalBrowserMsg::PtySearchStep(-1),
                                ));
                            }),
                            target_ids::TERMINAL_SEARCH_PREV,
                        ),
                        bind_target(
                            widget(
                                IconButton::new(tabler::CHEVRON_DOWN, "下一个匹配")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .disabled(move || tools.pty_search_matches().is_empty())
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    TerminalBrowserMsg::PtySearchStep(1),
                                ));
                            }),
                            target_ids::TERMINAL_SEARCH_NEXT,
                        ),
                    ))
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
                    .padding_step(SpacingStep::Md, SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children(
                widget(
                    Stack::fill_column(0.0)
                        .surface(SemanticColorRole::Surface)
                        .border(SemanticColorRole::BorderSoft, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((
                    pty_status_bar,
                    search_bar,
                    divider(),
                    terminal_widget,
                    detected_links_bar,
                )),
            )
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
            widget(outlined_item_card(SpacingStep::Sm)).children((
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
                            widget(terminal_output_text(SemanticColorRole::Text))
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
                            widget(terminal_output_text(SemanticColorRole::Danger))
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
            .padding_step(SpacingStep::Xxxl, SpacingStep::Xl)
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
                widget(outlined_item_card(SpacingStep::Sm))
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
                                    widget(terminal_output_text(SemanticColorRole::Text))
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
                                    widget(terminal_output_text(SemanticColorRole::Danger))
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

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        focus_banner,
        widget(vertical_fill_scroll("代理终端记录")).children(list_body),
    ))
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
