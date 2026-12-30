use super::input::host_surface_event_bounds;
use super::*;

pub(super) fn build_active_viewport_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    when(
        move || !tools.browser().browser_tabs().is_empty(),
        move || {
            let header_bar = widget(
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
                    active_browser_tab_row(store)
                        .map(|tab| {
                            if tab.title.trim().is_empty() {
                                String::from("当前页面")
                            } else {
                                tab.title
                            }
                        })
                        .unwrap_or_else(|| String::from("当前页面"))
                }),
                widget(Stack::spacer()),
                when(
                    move || tools.browser().browser_viewport().get().is_some(),
                    move || {
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .shrink(0.0),
                        )
                        .children((
                            status_badge(Arc::<str>::from("实时视口"))
                                .tone(StatusTone::Success)
                                .compact(true),
                            bind_target(
                                widget(
                                    IconButton::new(tabler::ZOOM_IN, "放大预览")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small)
                                        .with_tooltip("放大预览"),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        TerminalBrowserMsg::OpenBrowserImagePreview,
                                    ));
                                }),
                                target_ids::BROWSER_IMAGE_ZOOM,
                            ),
                        ))
                    },
                ),
                dynamic(
                    move || {
                        active_browser_tab_row(store)
                            .map(|tab| tab.target_count)
                            .unwrap_or(0)
                    },
                    |count| tag(format!("{count} 个交互元素")),
                ),
            ));

            let url_line = widget(
                Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted)
                    .truncating(),
            )
            .value(move || {
                active_browser_tab_row(store)
                    .map(|tab| {
                        if tab.safe_url.trim().is_empty() {
                            String::from("空白页")
                        } else {
                            tab.safe_url
                        }
                    })
                    .unwrap_or_else(|| String::from("空白页"))
            });

            let takeover_banner = dynamic(
                move || {
                    active_browser_tab_row(store).and_then(|tab| {
                        tab.is_human_control.then_some((
                            tab.project_id,
                            tab.conversation_id,
                            tab.tab_id,
                        ))
                    })
                },
                move |control_target| {
                    let Some((project_id, conversation_id, tab_id)) = control_target else {
                        return ().into_any();
                    };
                    let resume_scope = parse_scope(project_id, conversation_id, tab_id);
                    callout(
                        tabler::HAND_STOP,
                        StatusTone::Info,
                        "当前处于人工接管模式：代理操作已暂停，可直接在下方视口交互或打开可见窗口，完成后点击“恢复代理”。",
                    )
                    .quiet()
                    .trailing(
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingRole::Buttons)
                                .align(AlignSpec::Center)
                                .shrink(0.0),
                        )
                        .children((
                            bind_target_dynamic(
                                widget(
                                    Button::new("打开可见窗口")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .label(move || {
                                    if tools.browser().browser_visible_window_busy().get() {
                                        String::from("切换中...")
                                    } else if tools.browser().browser_visible_window().get() {
                                        String::from("切回无头模式")
                                    } else {
                                        String::from("打开可见窗口")
                                    }
                                })
                                .disabled(move || {
                                    !tools.browser().browser_available().get()
                                        || tools.browser().browser_visible_window_busy().get()
                                })
                                .disabled_reason(move || no_browser(store))
                                .on_cx(move |_, _: &Activate, cx| {
                                    let next_visible =
                                        !tools.browser().browser_visible_window().get_untracked();
                                    cx.dispatch_program_all(
                                        crate::messages::DesktopMessage::from(
                                            TerminalBrowserMsg::BrowserSetVisibleWindow(
                                                next_visible,
                                            ),
                                        ),
                                    );
                                }),
                                target_ids::BROWSER_TAKEOVER_VISIBLE_WINDOW.to_owned(),
                            ),
                            widget(
                                Button::new("恢复代理")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                if let Some(scope) = resume_scope.clone() {
                                    cx.dispatch_program_all(
                                        crate::messages::DesktopMessage::from(
                                            TerminalBrowserMsg::BrowserResumeAgent(scope),
                                        ),
                                    );
                                }
                            }),
                        )),
                    )
                    .into_any()
                },
            );

            let last_synced_vp = Arc::new(AtomicU64::new(0));
            let interactive_surface_block = when(
                move || tools.browser().browser_viewport().get().is_some(),
                move || {
                    let vp_tracker = Arc::clone(&last_synced_vp);
                    let picture = move || {
                        let shown = tools.browser().browser_viewport().get();
                        shown.map(|shown| shown.picture)
                    };
                    let surface_view = bind_target(
                        host_surface(move || {
                            TextureSlotName::from(picture().as_ref().map_or("", Picture::slot))
                        })
                        .fit(ContentFit::Contain)
                        .interactive(true)
                        .capture_wheel(true)
                        .accepts_text_input(true)
                        .texture_size(move || picture().map(|picture| picture.size()))
                        .accessibility_role(AccessibilityRole::Region)
                        .label(Some(Arc::from("交互式网页视口")))
                        .width(LengthSpec::Fill)
                        .height(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0))
                        .on_event_cx(
                            move |_, ev: &HostSurfaceEvent, cx| {
                                if let Some((bw, bh)) = host_surface_event_bounds(ev) {
                                    let w = (bw.round() as u32).clamp(320, 2560);
                                    let h = (bh.round() as u32).clamp(240, 1600);
                                    let prev = vp_tracker.load(Ordering::Relaxed);
                                    let prev_w = (prev >> 32) as u32;
                                    let prev_h = prev as u32;
                                    if prev_w.abs_diff(w) >= 24 || prev_h.abs_diff(h) >= 24 {
                                        vp_tracker.store(
                                            ((w as u64) << 32) | (h as u64),
                                            Ordering::Relaxed,
                                        );
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            TerminalBrowserMsg::BrowserSyncViewportSize {
                                                width: w,
                                                height: h,
                                            },
                                        ));
                                    }
                                }
                                if let Some(msg) = map_host_surface_event_to_browser_msg(ev) {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        msg,
                                    ));
                                }
                            },
                        ),
                        target_ids::BROWSER_VIEWPORT_SURFACE,
                    );

                    let frame = Stack::fill_column(0.0)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::Border, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(space::XXXL * 5.0))
                        .with_layout(|layout| {
                            layout.overflow_x = OverflowSpec::Hidden;
                            layout.overflow_y = OverflowSpec::Hidden;
                        });

                    widget(frame).children(surface_view)
                },
            );

            widget(
                Stack::fill_column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                header_bar,
                url_line,
                takeover_banner,
                interactive_surface_block,
            ))
        },
    )
}
