use super::*;

pub(super) fn build_active_details_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let excerpt_expanded = signal(false);
    let details_expanded = signal(false);
    when(
        move || !tools.browser().browser_tabs().is_empty(),
        move || {
            let inspector_tabs = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                compact_single_line_segmented("浏览器检查器").children((
                    bind_target(
                        segmented_option("页面详情")
                            .selected(move || {
                                let t = tools.browser().browser_inspector_subtab().get();
                                t.is_empty() || t == "details"
                            })
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    TerminalBrowserMsg::BrowserSetInspectorSubtab("details"),
                                ));
                            }),
                        target_ids::BROWSER_INSPECTOR_DETAILS,
                    ),
                    bind_target(
                        segmented_option("控制台")
                            .selected(move || {
                                tools.browser().browser_inspector_subtab().get() == "console"
                            })
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    TerminalBrowserMsg::BrowserSetInspectorSubtab("console"),
                                ));
                            }),
                        target_ids::BROWSER_INSPECTOR_CONSOLE,
                    ),
                    bind_target(
                        segmented_option("网络")
                            .selected(move || {
                                tools.browser().browser_inspector_subtab().get() == "network"
                            })
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    TerminalBrowserMsg::BrowserSetInspectorSubtab("network"),
                                ));
                            }),
                        target_ids::BROWSER_INSPECTOR_NETWORK,
                    ),
                )),
                when(
                    move || {
                        let sub = tools.browser().browser_inspector_subtab().get();
                        sub == "console" || sub == "network"
                    },
                    move || {
                        dynamic(
                            move || {
                                if tools.browser().browser_inspector_subtab().get() == "console" {
                                    format!("{} 条", tools.browser().browser_console_logs().len())
                                } else {
                                    format!("{} 条", tools.browser().browser_network_logs().len())
                                }
                            },
                            |s| tag(s.clone()),
                        )
                    },
                ),
                widget(Stack::spacer()),
                when(
                    move || {
                        let sub = tools.browser().browser_inspector_subtab().get();
                        (sub == "console" || sub == "network")
                            && active_browser_scope(store).is_some()
                    },
                    move || {
                        bind_target(
                            widget(
                                Button::new("清空日志")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                if let Some(scope) = active_browser_scope(store) {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        TerminalBrowserMsg::BrowserClearLogs(scope),
                                    ));
                                }
                            }),
                            target_ids::BROWSER_CLEAR_LOGS,
                        )
                    },
                ),
            ));

            let inspector_body = dynamic(
                move || {
                    let subtab = tools.browser().browser_inspector_subtab().get();
                    if subtab == "console" || subtab == "network" {
                        (subtab, Vec::new(), String::new(), false)
                    } else {
                        let targets = active_browser_tab_row(store)
                            .map(|tab| tab.targets)
                            .unwrap_or_default();
                        let excerpt = tools.browser().browser_page_excerpt().get();
                        let has_snapshot =
                            !tools.browser().browser_viewport_slot().get().is_empty();
                        (subtab, targets, excerpt, has_snapshot)
                    }
                },
                move |(subtab, targets, excerpt, _has_snapshot)| {
                    if subtab == "console" {
                        return build_browser_console_pane(store).into_any();
                    }
                    if subtab == "network" {
                        return build_browser_network_pane(store).into_any();
                    }
                    let trimmed_excerpt = excerpt.trim();
                    let excerpt_block = (!trimmed_excerpt.is_empty()).then(|| {
                        build_collapsible_excerpt_block(
                            trimmed_excerpt.to_owned(),
                            excerpt_expanded,
                        )
                    });

                    let target_chips = (!targets.is_empty()).then(|| {
                        let targets = targets.clone();
                        widget(horizontal_scroll_strip("页面交互目标")).children(
                            widget(
                                Stack::row(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .align(AlignSpec::Center),
                            )
                            .with(move |chip_row| {
                                for target in targets.iter().take(12) {
                                    let chip_target_id = target.id.clone();
                                    let role_label = localize_target_role(&target.role);
                                    let chip_label = if role_label.is_empty() {
                                        target.label.clone()
                                    } else {
                                        format!("{role_label} · {}", target.label)
                                    };
                                    chip_row.add(bind_target(
                                        widget(Stack::row(0.0).shrink(0.0))
                                            .children(tag(chip_label)),
                                        target_ids::browser_target_chip_id(&chip_target_id),
                                    ));
                                }
                            }),
                        )
                    });

                    if target_chips.is_none() && excerpt_block.is_none() {
                        return empty_state("暂无页面结构摘要").compact(true).into_any();
                    }

                    let inner = widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((target_chips, excerpt_block));

                    inline_expansion("页面交互元素与摘录", move || details_expanded.get(), inner)
                        .on_toggle(move |next| details_expanded.set(next))
                        .into_any()
                },
            );

            widget(surface_item_card(SpacingStep::Sm)).children((
                inspector_tabs,
                divider(),
                inspector_body,
            ))
        },
    )
}

fn build_browser_console_pane(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            text_input()
                .label("控制台表达式")
                .placeholder("输入 JS 表达式按 Enter 执行...")
                .model(tools.browser().browser_console_input())
                .on_cx(move |_, _: &TextSubmitted, cx| {
                    let expr = tools.browser().browser_console_input().get_untracked();
                    if !expr.trim().is_empty() {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            TerminalBrowserMsg::BrowserEvaluateConsole(expr),
                        ));
                    }
                })
                .flex_grow(1.0)
                .min_width(LengthSpec::Px(0.0)),
            widget(Button::new("运行").kind(ButtonKind::Subtle))
                .disabled(move || {
                    !tools.browser().browser_available().get()
                        || tools
                            .browser()
                            .browser_console_input()
                            .get()
                            .trim()
                            .is_empty()
                })
                .disabled_reason(move || no_browser(store))
                .on_cx(move |_, _: &Activate, cx| {
                    let expr = tools.browser().browser_console_input().get_untracked();
                    if !expr.trim().is_empty() {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            TerminalBrowserMsg::BrowserEvaluateConsole(expr),
                        ));
                    }
                }),
        )),
        when(
            move || tools.browser().browser_console_logs().is_empty(),
            || empty_state("暂无控制台日志").compact(true),
        ),
        tools
            .browser()
            .browser_console_logs()
            .keyed(|entry| {
                format!(
                    "{}:{}:{}:{}:{}",
                    entry.timestamp_ms,
                    entry.level,
                    entry.url,
                    entry.line.unwrap_or(0),
                    entry.text
                )
            })
            .each(|entry| {
                let level = entry.level().get_untracked();
                let url = entry.url().get_untracked();
                let line = entry.line().get_untracked();
                let tone = match level.as_str() {
                    "error" => StatusTone::Danger,
                    "warning" | "warn" => StatusTone::Warning,
                    _ => StatusTone::Neutral,
                };
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .padding_step(SpacingStep::Xs, SpacingStep::Xxs),
                )
                .children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(Arc::<str>::from(level))
                            .tone(tone)
                            .compact(true),
                        (!url.is_empty()).then(|| {
                            let loc = match line {
                                Some(l) => format!("{url}:{l}"),
                                None => url,
                            };
                            widget(
                                Text::new(loc)
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Muted)
                                    .truncating(),
                            )
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0))
                        }),
                    )),
                    text(entry.text()),
                ))
            })
            .container(widget(Stack::column(0.0).gap_step(SpacingStep::Xs))),
    ))
}

fn build_browser_network_pane(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || tools.browser().browser_network_logs().is_empty(),
            || empty_state("暂无网络请求记录").compact(true),
        ),
        tools
            .browser()
            .browser_network_logs()
            .keyed(|entry| entry.request_id.clone())
            .each(|entry| {
                let method = entry.method().get_untracked();
                let status = entry.status().get_untracked();
                let failed = entry.failed().get_untracked();
                let mime = entry.mime_type().get_untracked();
                let err_txt = entry.error_text().get_untracked();
                let req_headers = entry.request_headers().get_untracked();
                let resp_headers = entry.response_headers().get_untracked();
                let header_summary = format_network_headers_hint(&req_headers, &resp_headers);
                let status_label = if failed {
                    if err_txt.is_empty() {
                        String::from("失败")
                    } else {
                        format!("失败: {err_txt}")
                    }
                } else if let Some(code) = status {
                    code.to_string()
                } else {
                    String::from("等待中")
                };
                let is_err = failed || status.is_some_and(|c| c >= 400);
                let trailing_meta = if mime.is_empty() {
                    format!("{method} · {status_label}")
                } else {
                    format!("{method} · {status_label} · {mime}")
                };
                widget(ListItem::new(entry.url().get_untracked()).size(ControlSize::Small))
                    .content(
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xxs)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("")
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Text)
                                    .truncating(),
                            )
                            .min_width(LengthSpec::Px(0.0))
                            .value(move || entry.url().get()),
                            (!header_summary.is_empty()).then(|| {
                                widget(
                                    Text::new(header_summary)
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted)
                                        .truncating(),
                                )
                                .min_width(LengthSpec::Px(0.0))
                            }),
                        )),
                    )
                    .trailing(if is_err {
                        status_badge(Arc::<str>::from(trailing_meta))
                            .tone(StatusTone::Danger)
                            .compact(true)
                            .into_any()
                    } else {
                        tag(trailing_meta).into_any()
                    })
            })
            .container(widget(Stack::column(0.0).gap_step(SpacingStep::Xs))),
    ))
}

fn format_network_headers_hint(
    req_headers: &[(String, String)],
    resp_headers: &[(String, String)],
) -> String {
    let mut parts = Vec::new();
    if !req_headers.is_empty() {
        let preview = req_headers
            .iter()
            .take(3)
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("Req: {preview}"));
    }
    if !resp_headers.is_empty() {
        let preview = resp_headers
            .iter()
            .take(3)
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("Resp: {preview}"));
    }
    parts.join(" | ")
}

fn build_collapsible_excerpt_block(full_text: String, expanded: Signal<bool>) -> impl IntoView {
    const PREVIEW_CHARS: usize = 220;
    let is_long = full_text.chars().count() > PREVIEW_CHARS || full_text.lines().count() > 3;
    let preview_text: String = if is_long {
        let mut snippet: String = full_text.chars().take(PREVIEW_CHARS).collect();
        snippet.push('…');
        snippet
    } else {
        full_text.clone()
    };

    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("页面文本摘录")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        )
        .flex_shrink(0.0),
        widget(Stack::spacer()),
        is_long.then(|| {
            widget(
                Button::new("展开全文")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small),
            )
            .label(move || {
                if expanded.get() {
                    String::from("收起")
                } else {
                    String::from("展开全文")
                }
            })
            .on_cx(move |_, _: &Activate, _| {
                expanded.update(|v| *v = !*v);
            })
        }),
    ));

    let body = dynamic(
        move || is_long && expanded.get(),
        move |show_full| {
            let mut text_node = Text::new(if *show_full {
                full_text.clone()
            } else {
                preview_text.clone()
            })
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted);
            text_node.style.layout_mut().white_space = WhiteSpaceSpec::PreWrap;
            if *show_full {
                let scroll = ScrollView::new(ScrollAxes::Vertical)
                    .label("页面文本摘录")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.theme.max_height = Some(
                            ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(5.5),
                        );
                    });
                widget(scroll).children(widget(text_node)).into_any()
            } else {
                widget(text_node).into_any()
            }
        },
    );

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .padding_step(SpacingStep::Sm, SpacingStep::Xs)
            .surface(SemanticColorRole::Subtle)
            .border(SemanticColorRole::BorderSoft, HAIRLINE)
            .radius(RadiusTier::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((header, body))
}
