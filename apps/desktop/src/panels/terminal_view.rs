use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, button, divider, dynamic, empty_state,
    segmented, segmented_option, status_badge, text, text_input, theme_signal, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, FileTab, FileTabEvent, LengthSpec,
    SegmentedOptionChosen, SemanticColorRole, Stack, StatusTone, TerminalEvent, TerminalView, Text,
    TextSubmitted, Toolbar, WhiteSpaceSpec,
};
use nana_ui::theme::{
    CompiledTheme, HAIRLINE, RadiusTier, SpacingStep, TextWeight, TypeRole,
};

use crate::panels::{outlined_item_card, vertical_fill_scroll};
use crate::store::{
    PtyTabRowStoreFields, TerminalRecordRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};
use crate::terminal_screen::parse_ansi_to_terminal_screen_for_theme;
use crate::view::DesktopMessage;

const TERMINAL_PANE_MIN_HEIGHT_PX: f32 = 220.0;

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
    let theme = theme_signal();
    let subtab_bar = widget(Toolbar::new().label("终端工具栏").chrome(false)).children((
        segmented().label("终端视图").children((
            segmented_option("交互终端")
                .selected(move || store.terminal_subtab().get() != "agent")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(DesktopMessage::SetTerminalSubtab("interactive"));
                }),
            segmented_option("代理命令记录")
                .selected(move || store.terminal_subtab().get() == "agent")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(DesktopMessage::SetTerminalSubtab("agent"));
                }),
        )),
        widget(Stack::spacer()),
        when(
            move || store.terminal_subtab().get() != "agent" && !store.pty_tabs().is_empty(),
            || {
                widget(
                    Button::new("新建终端")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small)
                        .icon(tabler::PLUS),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::PtySpawnTab);
                })
            },
        ),
        when(
            move || store.terminal_subtab().get() == "agent",
            move || {
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xs)
                        .align(AlignSpec::Center)
                        .shrink(0.0),
                )
                .children((
                    when(
                        move || store.agent_terminal_running().get() || store.is_generating().get(),
                        || {
                            widget(
                                Button::new("停止命令")
                                    .kind(ButtonKind::Danger)
                                    .size(ControlSize::Small)
                                    .icon(tabler::PLAYER_STOP),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::CancelActiveAgentTerminal);
                            })
                        },
                    ),
                    status_badge(move || {
                        let count = store.terminal_records().len();
                        Arc::from(format!("{count} 条记录"))
                    })
                    .tone(StatusTone::Neutral)
                    .compact(true),
                ))
            },
        ),
    ));

    let body = dynamic(
        move || store.terminal_subtab().get() == "agent",
        move |is_agent| {
            if *is_agent {
                build_agent_records_track(store).into_any()
            } else {
                build_interactive_pty_track(store, theme).into_any()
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
) -> impl IntoView {
    let tab_strip = when(
        move || !store.pty_tabs().is_empty(),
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
            .children(store.pty_tabs().keyed(|tab| tab.session_id.clone()).each(
                move |tab| {
                    let select_id = tab.session_id().get_untracked();
                    let active_check_id = select_id.clone();
                    let close_id = select_id.clone();
                    let title = tab.title().get_untracked();
                    widget(
                        FileTab::new(title)
                            .icon(tabler::TERMINAL)
                            .close_label("关闭终端"),
                    )
                    .bind(move |ft| {
                        ft.selected = store.active_pty_id().get() == active_check_id;
                    })
                    .on_cx(move |_, event: &FileTabEvent, cx| match event {
                        FileTabEvent::Activate => {
                            cx.dispatch_program_all(DesktopMessage::PtySelectTab(
                                select_id.clone(),
                            ));
                        }
                        FileTabEvent::Close => {
                            cx.dispatch_program_all(DesktopMessage::PtyCloseTab(
                                close_id.clone(),
                            ));
                        }
                    })
                },
            ))
        },
    );

    let terminal_stage = dynamic(
        move || store.active_pty_id().get(),
        move |active_id| {
            if active_id.is_empty() {
                return widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Md)
                        .padding_step(SpacingStep::Xxxl, SpacingStep::Xxxl)
                        .align(AlignSpec::Center)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    empty_state("尚未打开交互终端")
                        .message(Some(Arc::from(
                            "点击“新建终端”在当前工作区启动持久交互式 Shell 会话，支持实时输入与调整尺寸。",
                        )))
                        .compact(true),
                    widget(
                        Button::new("新建终端")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Medium)
                            .icon(tabler::TERMINAL),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::PtySpawnTab);
                    }),
                ))
                .into_any();
            }

            let initial_output = store.pty_output_text().get_untracked();
            let initial_cols = store.pty_cols().get_untracked();
            let initial_rows = store.pty_rows().get_untracked();
            let initial_appearance = theme.get_untracked().appearance();
            let screen = parse_ansi_to_terminal_screen_for_theme(
                &initial_output,
                initial_cols,
                initial_rows,
                initial_appearance,
            );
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
            let mut cached_key = (
                initial_output,
                initial_cols,
                initial_rows,
                initial_appearance,
            );
            let terminal_widget = widget(view)
                .bind(move |tv| {
                    let output = store.pty_output_text().get();
                    let cols = store.pty_cols().get();
                    let rows = store.pty_rows().get();
                    let appearance = theme.get().appearance();
                    if output != cached_key.0
                        || cols != cached_key.1
                        || rows != cached_key.2
                        || appearance != cached_key.3
                    {
                        tv.screen = parse_ansi_to_terminal_screen_for_theme(
                            &output, cols, rows, appearance,
                        );
                        cached_key = (output, cols, rows, appearance);
                    }
                })
                .on_cx(move |_, event: &TerminalEvent, cx| match event {
                TerminalEvent::Input(bytes) => {
                    cx.dispatch_program_all(DesktopMessage::PtySendInput {
                        session_id: event_session_id.clone(),
                        bytes: bytes.clone(),
                    });
                }
                TerminalEvent::Resize { columns, rows } => {
                    cx.dispatch_program_all(DesktopMessage::PtyResize {
                        session_id: event_session_id.clone(),
                        cols: *columns,
                        rows: *rows,
                    });
                }
                TerminalEvent::SelectionChanged(_) => {}
            });

            let cmd_bar = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xl, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Stack::fill_row(0.0)
                        .grow(1.0)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    text_input()
                        .label("终端命令输入框")
                        .placeholder("输入命令按 Enter 发送到当前终端...")
                        .model(store.draft_pty_command())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(DesktopMessage::PtySendCommandLine);
                        }),
                ),
                button("发送")
                    .kind(ButtonKind::Primary)
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::PtySendCommandLine);
                    }),
                button("Ctrl+C")
                    .kind(ButtonKind::Subtle)
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::PtySendInterrupt);
                    }),
            ));

            widget(
                Stack::fill_column(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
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
                    .children(terminal_widget),
                ),
                divider(),
                cmd_bar,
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
    let focus_banner = when(
        move || !store.activity_focus_id().get().is_empty(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(Text::new("").color(SemanticColorRole::Text).truncating())
                    .value(move || format!("仅看命令 #{}", store.activity_focus_id().get())),
                widget(Stack::spacer()),
                widget(
                    Button::new("查看全部")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                        tab: WorkbenchTab::Terminal,
                        focus_id: None,
                    });
                }),
            ))
        },
    );

    let live_stream_card = when(
        move || {
            store.agent_terminal_running().get()
                || !store.live_terminal_stdout().get().is_empty()
                || !store.live_terminal_stderr().get().is_empty()
        },
        move || {
            widget(outlined_item_card(SpacingStep::Sm))
            .children((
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
                        let ms = store.live_terminal_elapsed_ms().get();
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
                    move || !store.live_terminal_stdout().get().is_empty(),
                    move || {
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xs)
                                .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                                .surface(SemanticColorRole::Subtle)
                                .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                .radius(RadiusTier::Sm)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("标准输出（实时）")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Muted),
                            ),
                            widget(terminal_output_text(SemanticColorRole::Text))
                                .value(store.live_terminal_stdout()),
                        ))
                    },
                ),
                when(
                    move || !store.live_terminal_stderr().get().is_empty(),
                    move || {
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xs)
                                .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                                .surface(SemanticColorRole::Subtle)
                                .border(SemanticColorRole::Danger, HAIRLINE)
                                .radius(RadiusTier::Sm)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("标准错误（实时）")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Danger),
                            ),
                            widget(terminal_output_text(SemanticColorRole::Danger))
                                .value(store.live_terminal_stderr()),
                        ))
                    },
                ),
            ))
        },
    );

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
                store.terminal_records().is_empty()
                    && !store.agent_terminal_running().get()
                    && store.live_terminal_stdout().get().is_empty()
                    && store.live_terminal_stderr().get().is_empty()
            },
            || {
                empty_state("暂无代理命令执行记录")
                    .message(Some(Arc::from(
                        "已批准的代理终端命令输出与耗时记录将显示在此处。",
                    )))
                    .compact(true)
            },
        ),
        store
            .terminal_records()
            .keyed(|row| row.id.clone())
            .each(move |row| {
                let row_id = row.id().get_untracked();
                widget(outlined_item_card(SpacingStep::Sm))
                .visible(move || {
                    let focus = store.activity_focus_id().get();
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
                        .value(move || {
                            let summary = row.call_summary().get();
                            if let Some(rest) = summary.strip_prefix("terminal.exec") {
                                format!("终端命令{rest}")
                            } else {
                                summary
                            }
                        }),
                        widget(Stack::spacer()),
                        text(row.duration_label())
                            .foreground(Some(SemanticColorRole::Muted))
                            .visible(move || !row.duration_label().get().is_empty()),
                        status_badge(move || Arc::<str>::from(row.exit_label().get()))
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
                                    .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                    .radius(RadiusTier::Sm)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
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
                                    .padding_step(SpacingStep::Xl, SpacingStep::Lg)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::Danger, HAIRLINE)
                                    .radius(RadiusTier::Sm)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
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
