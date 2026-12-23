use super::*;

pub(super) fn build_agent_records_track(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let focus_banner = callout(tabler::FILTER, StatusTone::Info, move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            String::new()
        } else {
            let summary = tools
                .terminal()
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
            tools.terminal().agent_terminal_running().get()
                || !tools.terminal().live_terminal_stdout().get().is_empty()
                || !tools.terminal().live_terminal_stderr().get().is_empty()
        },
        move || {
            widget(surface_item_card(SpacingStep::Sm)).children((
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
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
                    )
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
                    widget(Stack::spacer()),
                    nowrap_text(move || {
                        let ms = tools.terminal().live_terminal_elapsed_ms().get();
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
                    move || !tools.terminal().live_terminal_stdout().get().is_empty(),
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
                                    .color(SemanticColorRole::Muted)
                                    .nowrap(true),
                            ),
                            widget(terminal_log_area(SemanticColorRole::Text))
                                .value(tools.terminal().live_terminal_stdout()),
                        ))
                    },
                ),
                when(
                    move || !tools.terminal().live_terminal_stderr().get().is_empty(),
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
                                    .color(SemanticColorRole::Danger)
                                    .nowrap(true),
                            ),
                            widget(terminal_log_area(SemanticColorRole::Danger))
                                .value(tools.terminal().live_terminal_stderr()),
                        ))
                    },
                ),
            ))
        },
    );

    let has_visible_records = move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            !tools.terminal().terminal_records().is_empty()
        } else {
            tools
                .terminal()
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
        build_agent_processes(store),
        live_stream_card,
        when(
            move || {
                !has_visible_records()
                    && store.conversation().session().processes().is_empty()
                    && !tools.terminal().agent_terminal_running().get()
                    && tools.terminal().live_terminal_stdout().get().is_empty()
                    && tools.terminal().live_terminal_stderr().get().is_empty()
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
            .terminal()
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
                            nowrap_text(move || {
                                localize_duration_label(&row.duration_label().get())
                            })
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
                                            .color(SemanticColorRole::Muted)
                                            .nowrap(true),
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
                                            .color(SemanticColorRole::Danger)
                                            .nowrap(true),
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

/// Processes the agent left running in the open session, such as a dev server.
fn build_agent_processes(store: Store<WorkbenchStore>) -> impl IntoView {
    store
        .conversation()
        .session()
        .processes()
        .keyed(|row| row.process_id.clone())
        .each(|row| {
            let process_id = row.process_id().get_untracked();
            let stop_id = process_id.clone();
            widget(surface_item_card(SpacingStep::Sm)).children((
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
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
                    .value(row.title()),
                    widget(Stack::spacer()),
                    status_badge(move || {
                        Arc::<str>::from(if row.running().get() {
                            String::from("后台运行中")
                        } else if row.stopped().get() {
                            String::from("已停止")
                        } else {
                            match row.exit_code().get() {
                                Some(code) => format!("退出码 {code}"),
                                None => String::from("已结束"),
                            }
                        })
                    })
                    .tone(move || {
                        if row.running().get() {
                            StatusTone::Info
                        } else if row.stopped().get() || row.exit_code().get() == Some(0) {
                            StatusTone::Neutral
                        } else {
                            StatusTone::Danger
                        }
                    })
                    .compact(true),
                    when(
                        move || row.running().get(),
                        move || {
                            let stop_id = stop_id.clone();
                            bind_target(
                                widget(
                                    Button::new("停止")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ConversationMsg::StopAgentProcess(stop_id.clone()),
                                            ),
                                        );
                                    },
                                ),
                                target_ids::agent_process_stop_target_id(&process_id),
                            )
                        },
                    ),
                )),
                when(
                    move || !row.output().get().is_empty(),
                    move || widget(terminal_log_area(SemanticColorRole::Text)).value(row.output()),
                ),
            ))
        })
        .container(widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Md)
                .min_width(LengthSpec::Px(0.0)),
        ))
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
