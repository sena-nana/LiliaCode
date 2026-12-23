mod agent_track;
mod palette;
mod pty_track;

use std::sync::{Arc, Mutex};

use lilia_contracts::{
    TerminalCellColor, TerminalCursorShape as ContractCursorShape, TerminalGridSnapshot,
};
use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, callout, divider, dynamic, empty_state,
    heading_row, heading_tools, node_ref, on_cleanup, on_mount, scroll_foot_fade, segmented_option,
    signal, status_badge, theme_signal, use_context, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, DisplaySpec, Entity,
    FileTab, FileTabEvent, FindReplaceBar, FindReplaceEvent, IconButton, IconGlyph, LengthSpec,
    PathText, PopoverAlignment, PopoverPlacement, PositionSpec, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SemanticColorRole, StableNodeId, Stack, StatusBar, StatusTone,
    TerminalCell, TerminalCursor, TerminalCursorShape, TerminalEvent, TerminalPalette,
    TerminalPosition, TerminalScreen, TerminalView, Text, TextArea,
};
use nana_ui::theme::{
    CompiledTheme, SpacingStep, TextWeight, ThemeAppearance, ThemeToken, TypeRole, space,
};
use nana_ui::{ButtonKind, KeyInput, KeyState};

use crate::messages::{ConversationMsg, DesktopMessage, ShellMsg, TerminalBrowserMsg};
use crate::panels::{
    PANEL_INSET_X, centered_empty_slot, compact_single_line_segmented, horizontal_scroll_strip,
    nowrap_text, panel_toolbar, surface_item_card,
};
use crate::store::{
    AgentProcessRowStoreFields, ConversationStoreStoreFields, PtyDetectedLinkRowStoreFields,
    PtyTabRowStoreFields, SessionStoreStoreFields, ShellStoreStoreFields,
    TerminalRecordRowStoreFields, TerminalStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, TargetRegistry, bind_target, bind_target_dynamic};
use crate::view::DesktopDispatcher;

use agent_track::build_agent_records_track;
pub use palette::{ansi_basic_color, grid_snapshot_to_terminal_screen};
use pty_track::build_interactive_pty_track;

pub(super) fn terminal_log_area(role: SemanticColorRole) -> TextArea {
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

pub(super) fn build_pty_toolbar_actions(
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
            move || !tools.terminal().active_pty_id().get().is_empty(),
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
                            btn.kind = if tools.terminal().pty_search_open().get() {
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
            move || !tools.terminal().pty_tabs().is_empty(),
            move || {
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .align(AlignSpec::Center),
                )
                .children((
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
                            widget(
                                ActionMenuItem::new("系统默认 Shell").leading(tabler::TERMINAL_2),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    TerminalBrowserMsg::PtySpawnTabWithShell(None),
                                ));
                            }),
                            dynamic(
                                move || tools.terminal().available_shells().get(),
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
                                                    cx.dispatch_program_all(DesktopMessage::from(
                                                        TerminalBrowserMsg::PtySpawnTabWithShell(
                                                            Some(program_val.clone()),
                                                        ),
                                                    ));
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
                    .color(SemanticColorRole::Muted)
                    .nowrap(true),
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
    let subtab_bar = widget(panel_toolbar("终端工具栏")).children((
        compact_single_line_segmented("终端视图").children((
            bind_target(
                segmented_option("交互终端")
                    .selected(move || tools.terminal().terminal_subtab().get() != "agent")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            TerminalBrowserMsg::SetTerminalSubtab("interactive"),
                        ));
                    }),
                target_ids::TERMINAL_SUBTAB_INTERACTIVE,
            ),
            bind_target(
                segmented_option("代理命令记录")
                    .selected(move || tools.terminal().terminal_subtab().get() == "agent")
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
            move || tools.terminal().terminal_subtab().get() != "agent",
            move || build_pty_toolbar_actions(store, selected_terminal_text),
        ),
        when(
            move || {
                tools.terminal().terminal_subtab().get() == "agent"
                    && tools.terminal().agent_terminal_running().get()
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
        move || tools.terminal().terminal_subtab().get() == "agent",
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
