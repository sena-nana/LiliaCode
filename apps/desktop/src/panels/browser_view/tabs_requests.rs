use super::*;

pub(super) fn build_empty_tabs_state(store: Store<WorkbenchStore>) -> AnyView {
    let shell = store.shell();
    let is_filtered = !shell.activity_focus_id().get().is_empty();
    let base = empty_state(if is_filtered {
        "未找到聚焦的网页标签页"
    } else {
        "暂无已打开页面"
    })
    .message(Some(Arc::from(if is_filtered {
        "当前筛选条件未匹配到标签页，可点击下方按钮显示全部标签页。"
    } else {
        "在上方地址栏输入网址访问，或等待代理打开网页标签页。"
    })))
    .compact(true);
    if is_filtered {
        base.action(
            widget(
                Button::new("显示全部")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small),
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ShellMsg::OpenActivityDetail {
                        tab: WorkbenchTab::Browser,
                        focus_id: None,
                    },
                ));
            }),
        )
        .into_any()
    } else {
        base.into_any()
    }
}

pub(super) fn build_tabs_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let has_visible_tabs = move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            !tools.browser().browser_tabs().is_empty()
        } else {
            tools
                .browser()
                .browser_tabs()
                .get()
                .iter()
                .any(|t| t.tab_id == focus)
        }
    };

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || !tools.browser().browser_tabs().is_empty(),
            move || {
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Sm)
                        .align(AlignSpec::Center)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Text::new("已打开页面")
                            .role(TypeRole::Hint)
                            .weight(TextWeight::Semibold)
                            .color(SemanticColorRole::Text)
                            .nowrap(true),
                    )
                    .flex_shrink(0.0),
                    widget(Stack::spacer()),
                    dynamic(
                        move || tools.browser().browser_tabs().len(),
                        |count| tag(format!("{count} 个标签页")),
                    ),
                ))
            },
        ),
        when(
            move || !has_visible_tabs(),
            move || build_empty_tabs_state(store),
        ),
        tools
            .browser()
            .browser_tabs()
            .keyed(|tab| tab.key.clone())
            .each(move |tab| {
                let project_id = tab.project_id().get_untracked();
                let conversation_id = tab.conversation_id().get_untracked();
                let tab_id = tab.tab_id().get_untracked();
                let tab_key = tab.key().get_untracked();
                let active_check_key = tab_key;
                let visible_tab_id = tab_id.clone();
                let target_tab_id = tab_id.clone();
                let scope = parse_scope(&project_id, &conversation_id, &tab_id);
                let takeover_scope = scope.clone();
                let resume_scope = scope.clone();
                let close_scope = scope;

                let is_active_tab = move || {
                    let active = tools.browser().active_browser_tab_key().get();
                    if active.is_empty() {
                        tools
                            .browser()
                            .browser_tabs()
                            .with(|tabs| tabs.first().is_some_and(|t| t.key == active_check_key))
                    } else {
                        active == active_check_key
                    }
                };

                let is_active_tab_card = is_active_tab.clone();
                widget(surface_item_card(SpacingStep::Sm))
                    .bind(move |card| {
                        card.kind = if is_active_tab_card() {
                            CardKind::Selected
                        } else {
                            CardKind::Surface
                        };
                    })
                    .visible(move || {
                        let focus = shell.activity_focus_id().get();
                        focus.is_empty() || focus == visible_tab_id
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
                                    .role(TypeRole::Body)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Text)
                                    .truncating(),
                            )
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0))
                            .value(move || {
                                let title = tab.title().get();
                                if title.trim().is_empty() {
                                    String::from("网页标签页")
                                } else {
                                    title
                                }
                            }),
                            widget(Stack::spacer()),
                            when(is_active_tab, || tag("当前")),
                            status_badge(move || {
                                if tab.is_human_control().get() {
                                    Arc::from("人工接管")
                                } else {
                                    Arc::from("代理控制")
                                }
                            })
                            .tone(move || {
                                if tab.is_human_control().get() {
                                    StatusTone::Warning
                                } else {
                                    StatusTone::Info
                                }
                            })
                            .compact(true),
                        )),
                        widget(Text::new("").color(SemanticColorRole::Muted).truncating()).value(
                            move || {
                                let url = tab.safe_url().get();
                                if url.is_empty() {
                                    String::from("空白页")
                                } else {
                                    url
                                }
                            },
                        ),
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingRole::Buttons)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            when(move || !tab.is_human_control().get(), {
                                let target_tab_id = target_tab_id.clone();
                                let takeover_scope = takeover_scope.clone();
                                move || {
                                    bind_target(
                                        widget(
                                            Button::new("接管控制")
                                                .kind(ButtonKind::Primary)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx({
                                            let takeover_scope = takeover_scope.clone();
                                            move |_, _: &Activate, cx| {
                                                if let Some(scope) = takeover_scope.clone() {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            TerminalBrowserMsg::BrowserTakeOver(
                                                                scope,
                                                            ),
                                                        ),
                                                    );
                                                }
                                            }
                                        }),
                                        target_ids::browser_takeover_target_id(&target_tab_id),
                                    )
                                }
                            }),
                            when(move || tab.is_human_control().get(), {
                                let target_tab_id = target_tab_id.clone();
                                let resume_scope = resume_scope.clone();
                                move || {
                                    bind_target(
                                        widget(
                                            Button::new("恢复代理")
                                                .kind(ButtonKind::Subtle)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx({
                                            let resume_scope = resume_scope.clone();
                                            move |_, _: &Activate, cx| {
                                                if let Some(scope) = resume_scope.clone() {
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            TerminalBrowserMsg::BrowserResumeAgent(
                                                                scope,
                                                            ),
                                                        ),
                                                    );
                                                }
                                            }
                                        }),
                                        target_ids::browser_resume_target_id(&target_tab_id),
                                    )
                                }
                            }),
                            bind_target(
                                widget(
                                    Button::new("关闭标签页")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        if let Some(scope) = close_scope.clone() {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    TerminalBrowserMsg::BrowserCloseTab(scope),
                                                ),
                                            );
                                        }
                                    },
                                ),
                                target_ids::browser_close_target_id(&target_tab_id),
                            ),
                        )),
                    ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ))
}

pub(super) fn build_host_requests_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Text::new("待处理网页请求")
                    .role(TypeRole::Hint)
                    .weight(TextWeight::Semibold)
                    .color(SemanticColorRole::Text)
                    .nowrap(true),
            )
            .flex_shrink(0.0),
            widget(Stack::spacer()),
            dynamic(
                move || tools.browser().browser_host_requests().len(),
                |count| tag(format!("{count} 个请求")),
            ),
        )),
        tools
            .browser()
            .browser_host_requests()
            .keyed(|req| req.id)
            .each(move |req| {
                let req_id = req.id().get_untracked();
                let init_kind = req.kind_label().get_untracked();
                let prompt_view =
                    widget(Text::new("").color(SemanticColorRole::Muted).truncating())
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || {
                            let scope_key = req.scope_label().get();
                            tools
                                .browser()
                                .browser_tabs()
                                .get()
                                .into_iter()
                                .find(|t| t.key == scope_key)
                                .map(|t| {
                                    if !t.title.trim().is_empty() {
                                        t.title
                                    } else if !t.safe_url.trim().is_empty() {
                                        t.safe_url
                                    } else {
                                        String::from("网页标签页")
                                    }
                                })
                                .unwrap_or_else(|| String::from("当前网页会话"))
                        });
                let detail_view = widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    text(req.detail()).foreground(Some(SemanticColorRole::Text)),
                    when(
                        move || {
                            let k = req.kind_label().get();
                            k == "下载" || k == "新窗口"
                        },
                        move || {
                            widget(
                                Text::new("")
                                    .role(TypeRole::Hint)
                                    .color(SemanticColorRole::Muted),
                            )
                            .value(move || {
                                if req.kind_label().get() == "下载" {
                                    String::from("批准后将安全保存至工作区产物 downloads 目录")
                                } else {
                                    String::from("批准后将在工作台自动打开并切换到新弹窗标签页")
                                }
                            })
                        },
                    ),
                ));
                let actions_bar = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    bind_target(
                        widget(
                            Button::new("批准")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::BrowserApproveHostRequest(req_id),
                            ));
                        }),
                        target_ids::browser_host_approve_target_id(&req_id.to_string()),
                    ),
                    bind_target(
                        widget(
                            Button::new("拒绝")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::BrowserRejectHostRequest(req_id),
                            ));
                        }),
                        target_ids::browser_host_reject_target_id(&req_id.to_string()),
                    ),
                ));

                widget(
                    InteractionRequestCard::new(format!("待确认 · {init_kind}"))
                        .kind(CardKind::Outlined),
                )
                .bind(move |card| {
                    let next_title = format!("待确认 · {}", req.kind_label().get());
                    if card.title.as_ref() != next_title {
                        card.title = Arc::from(next_title);
                    }
                })
                .slot(prompt_view, |card, id| card.prompt(id))
                .slot(detail_view, |card, id| card.body(id))
                .slot(actions_bar, |mut card, id| {
                    card.actions.push(id);
                    card
                })
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ))
}
