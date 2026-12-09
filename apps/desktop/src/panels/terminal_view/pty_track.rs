use super::*;

pub(super) fn build_interactive_pty_track(
    store: Store<WorkbenchStore>,
    theme: Signal<Arc<CompiledTheme>>,
    selected_terminal_text: Signal<String>,
) -> impl IntoView {
    let tools = store.tools();

    let tab_strip = when(
        move || tools.terminal().pty_tabs().len() > 1,
        move || {
            widget(
                Stack::column(0.0)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(horizontal_scroll_strip("终端标签栏")).children(
                    tools
                        .terminal()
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
                                    ft.selected =
                                        tools.terminal().active_pty_id().get() == active_check_id;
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
                        })
                        .container(widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .padding_step(PANEL_INSET_X, SpacingStep::Xs),
                        )),
                ),
                divider(),
            ))
        },
    );

    let terminal_stage = dynamic(
        move || tools.terminal().active_pty_id().get(),
        move |active_id| {
            selected_terminal_text.set(String::new());
            if active_id.is_empty() {
                return widget(centered_empty_slot())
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
            let initial_snapshot = tools.terminal().pty_screen().get_untracked();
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
                        let snapshot = tools.terminal().pty_screen().get();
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
                            .terminal()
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
                    move || tools.terminal().pty_scrollback_len().get() > 0,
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
                                        tools.terminal().pty_scrollback_offset().get()
                                            >= tools.terminal().pty_scrollback_len().get()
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
                                    .disabled(move || tools.terminal().pty_scrollback_offset().get() == 0)
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            TerminalBrowserMsg::PtyScrollbackStep(-12),
                                        ));
                                    }),
                                    target_ids::TERMINAL_SCROLL_DOWN,
                                ),
                                when(
                                    move || tools.terminal().pty_scrollback_offset().get() > 0,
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
                                                    tools.terminal().pty_scrollback_offset().get()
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
                            .terminal()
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
                            .terminal()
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
                            .terminal()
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
                move || tools.terminal().pty_search_open().get(),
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
                    let mut find_bar = FindReplaceBar::new()
                        .read_only(true)
                        .expanded(false)
                        .query(tools.terminal().pty_search_query().get_untracked())
                        .query_placeholder("在终端缓冲区中搜索...")
                        .label("终端搜索");
                    {
                        let layout = find_bar.style.layout_mut();
                        layout.display = Some(DisplaySpec::Flex);
                        layout.align_items = AlignSpec::Start;
                    }
                    widget(find_bar)
                    .node_ref(bar_ref)
                    .bind(move |bar| {
                        let q = tools.terminal().pty_search_query().get();
                        if bar.query != q {
                            bar.query = q.clone();
                        }
                        let total = tools.terminal().pty_search_matches().len();
                        let feedback = if total == 0 {
                            if q.trim().is_empty() {
                                String::new()
                            } else {
                                String::from("无匹配")
                            }
                        } else {
                            let cur = tools.terminal().pty_search_current().get().min(total - 1) + 1;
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
                move || !tools.terminal().pty_detected_links().is_empty(),
                move || {
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(SpacingStep::Md, SpacingStep::Xxs)
                            .surface(SemanticColorRole::Subtle)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("可跳转链接：")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted)
                                .nowrap(true),
                        )
                        .flex_shrink(0.0),
                        widget(horizontal_scroll_strip("终端可跳转链接").with_layout(|layout| {
                            layout.width = Some(LengthSpec::Px(0.0));
                            layout.flex_grow = Some(1.0);
                            layout.flex_shrink = Some(1.0);
                            layout.min_width = Some(LengthSpec::Px(0.0));
                        }))
                        .children(
                            tools
                                .terminal()
                                .pty_detected_links()
                                .keyed(|link| link.target.clone())
                                .each(|link| {
                                    let target = link.target().get_untracked();
                                    let label = link.label().get_untracked();
                                    let is_url = link.is_url().get_untracked();
                                    let click_target = target.clone();
                                    let tid =
                                        format!("{}{target}", target_ids::TERMINAL_LINK_PREFIX);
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
                                    Stack::row(0.0)
                                        .gap_step(SpacingStep::Xxs)
                                        .align(AlignSpec::Center),
                                )),
                        ),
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
