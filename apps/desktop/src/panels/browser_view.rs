use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lilia_harness::{BrowserMouseButton, BrowserPointerEventKind, BrowserScope, ProjectId, TaskId};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, callout, divider, dynamic, empty_state,
    host_surface, inline_expansion, scroll_foot_fade, segmented, segmented_option, signal,
    status_badge, tag, text, text_input, when, widget,
};
use nana_ui::runtime::{
    AccessibilityRole, Activate, AlignSpec, Button, Checkbox, ContentFit, ControlSize, FileTab,
    FileTabEvent, HostSurfaceEvent, IconButton, InputModifiers, InteractionRequestCard, LengthSpec,
    ListItem, OverflowSpec, PointerButton, PositionSpec, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SemanticColorRole, SplitPane, SplitPaneModel, Stack, StatusTone, Text,
    TextSubmitted, TextureSlotName, ToggleChanged, Toolbar, WhiteSpaceSpec,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole,
    space,
};
use nana_ui::{ButtonKind, CardKind, SplitAxis};

use crate::messages::{DesktopMessage, ShellMsg, TerminalBrowserMsg};
use crate::panels::{PANEL_INSET_X, surface_item_card};
use crate::store::{
    BrowserConsoleRowStoreFields, BrowserHostRequestRowStoreFields, BrowserNetworkRowStoreFields,
    BrowserTabRowStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

pub(crate) fn should_forward_browser_surface_key(key: &str, modifiers: InputModifiers) -> bool {
    if key.is_empty()
        || matches!(
            key,
            "Control"
                | "Shift"
                | "Alt"
                | "Meta"
                | "Super"
                | "AltGraph"
                | "CapsLock"
                | "NumLock"
                | "ScrollLock"
        )
    {
        return false;
    }
    if modifiers.control || modifiers.meta || modifiers.alt {
        return true;
    }
    matches!(
        key,
        "Enter"
            | "Return"
            | "Backspace"
            | "Tab"
            | "Escape"
            | "Delete"
            | "ArrowUp"
            | "ArrowDown"
            | "ArrowLeft"
            | "ArrowRight"
            | "Home"
            | "End"
            | "PageUp"
            | "PageDown"
            | "Insert"
            | "F1"
            | "F2"
            | "F3"
            | "F4"
            | "F5"
            | "F6"
            | "F7"
            | "F8"
            | "F9"
            | "F10"
            | "F11"
            | "F12"
    )
}

fn map_pointer_button(button: PointerButton) -> Option<BrowserMouseButton> {
    match button {
        PointerButton::Primary => Some(BrowserMouseButton::Left),
        PointerButton::Middle => Some(BrowserMouseButton::Middle),
        PointerButton::Secondary => Some(BrowserMouseButton::Right),
        PointerButton::Back | PointerButton::Forward | PointerButton::Other(_) => None,
    }
}

pub(crate) fn map_host_surface_event_to_browser_msg(
    event: &HostSurfaceEvent,
) -> Option<TerminalBrowserMsg> {
    match event {
        HostSurfaceEvent::PointerDown {
            uv: Some([u, v]),
            button,
            click_count,
            ..
        } if u.is_finite() && v.is_finite() => {
            let button = map_pointer_button(*button)?;
            Some(TerminalBrowserMsg::BrowserSurfacePointer {
                u: u.clamp(0.0, 1.0),
                v: v.clamp(0.0, 1.0),
                button,
                kind: BrowserPointerEventKind::Down,
                click_count: (*click_count).max(1),
            })
        }
        HostSurfaceEvent::PointerUp {
            uv: Some([u, v]),
            button,
            ..
        } if u.is_finite() && v.is_finite() => {
            let button = map_pointer_button(*button)?;
            Some(TerminalBrowserMsg::BrowserSurfacePointer {
                u: u.clamp(0.0, 1.0),
                v: v.clamp(0.0, 1.0),
                button,
                kind: BrowserPointerEventKind::Up,
                click_count: 1,
            })
        }
        HostSurfaceEvent::PointerMove {
            uv: Some([u, v]), ..
        } if u.is_finite() && v.is_finite() => Some(TerminalBrowserMsg::BrowserSurfacePointer {
            u: u.clamp(0.0, 1.0),
            v: v.clamp(0.0, 1.0),
            button: BrowserMouseButton::Left,
            kind: BrowserPointerEventKind::Move,
            click_count: 0,
        }),
        HostSurfaceEvent::Wheel {
            uv: Some([u, v]),
            delta_x,
            delta_y,
            ..
        } if u.is_finite()
            && v.is_finite()
            && delta_x.is_finite()
            && delta_y.is_finite()
            && (delta_x.abs() > f32::EPSILON || delta_y.abs() > f32::EPSILON) =>
        {
            // NanaUI wheel deltas follow winit orientation (negative Y scrolls down),
            // while CDP mouseWheel follows DOM WheelEvent orientation (positive Y scrolls down).
            let dx = if *delta_x == 0.0 { 0.0 } else { -*delta_x };
            let dy = if *delta_y == 0.0 { 0.0 } else { -*delta_y };
            Some(TerminalBrowserMsg::BrowserSurfaceWheel {
                u: u.clamp(0.0, 1.0),
                v: v.clamp(0.0, 1.0),
                delta_x: dx,
                delta_y: dy,
            })
        }
        HostSurfaceEvent::KeyDown { key, modifiers, .. }
            if should_forward_browser_surface_key(&key.0, *modifiers) =>
        {
            Some(TerminalBrowserMsg::BrowserSurfaceKey {
                key: key.0.to_string(),
                shift: modifiers.shift,
                ctrl: modifiers.control,
                alt: modifiers.alt,
                meta: modifiers.meta,
            })
        }
        HostSurfaceEvent::TextInput { text } if !text.is_empty() => {
            Some(TerminalBrowserMsg::BrowserSurfaceText(text.clone()))
        }
        HostSurfaceEvent::CompositionUpdate { preedit, .. } => {
            Some(TerminalBrowserMsg::BrowserSurfaceComposition {
                preedit: preedit.clone(),
                is_end: false,
            })
        }
        HostSurfaceEvent::CompositionEnd => Some(TerminalBrowserMsg::BrowserSurfaceComposition {
            preedit: String::new(),
            is_end: true,
        }),
        _ => None,
    }
}

pub fn build_browser_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let offline_banner = when(
        move || !tools.browser_available().get(),
        move || {
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                callout(
                    tabler::ALERT_CIRCLE,
                    StatusTone::Warning,
                    "当前未检测到可用的 Chromium/Edge 浏览器引擎",
                ),
                when(
                    move || !tools.browser_binary_hint().get().trim().is_empty(),
                    move || {
                        widget(
                            Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        )
                        .value(move || tools.browser_binary_hint().get())
                    },
                ),
            ))
        },
    );

    let mut nav_toolbar = Toolbar::new().label("浏览器导航栏").chrome(false);
    {
        let layout = nav_toolbar.style.layout_mut();
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.theme.padding_left = Some(ThemeExpr::from(ThemeToken::Space(PANEL_INSET_X)));
        layout.theme.padding_right = Some(ThemeExpr::from(ThemeToken::Space(PANEL_INSET_X)));
    }
    let nav_bar = widget(nav_toolbar).children((
        bind_target(
            widget(
                IconButton::new(tabler::ARROW_LEFT, "后退")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small)
                    .with_tooltip("后退"),
            )
            .disabled(move || active_browser_scope(store).is_none())
            .on_cx(move |_, _: &Activate, cx| {
                if let Some(scope) = active_browser_scope(store) {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostBack(scope),
                    ));
                }
            }),
            target_ids::BROWSER_BACK,
        ),
        bind_target(
            widget(
                IconButton::new(tabler::ARROW_RIGHT, "前进")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small)
                    .with_tooltip("前进"),
            )
            .disabled(move || active_browser_scope(store).is_none())
            .on_cx(move |_, _: &Activate, cx| {
                if let Some(scope) = active_browser_scope(store) {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostForward(scope),
                    ));
                }
            }),
            target_ids::BROWSER_FORWARD,
        ),
        bind_target(
            widget(
                IconButton::new(tabler::REFRESH, "刷新")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small)
                    .with_tooltip("刷新页面"),
            )
            .disabled(move || active_browser_scope(store).is_none())
            .on_cx(move |_, _: &Activate, cx| {
                if let Some(scope) = active_browser_scope(store) {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostReload(scope),
                    ));
                }
            }),
            target_ids::BROWSER_RELOAD,
        ),
        widget(
            Stack::row(0.0)
                .width(LengthSpec::Px(0.0))
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.allow_shrink = true;
                }),
        )
        .children(bind_target(
            text_input()
                .label("网页地址输入框")
                .placeholder("输入网页地址（https://...）按 Enter 访问")
                .model(tools.browser_address_input())
                .on_cx(|_, _: &TextSubmitted, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostNavigate,
                    ));
                }),
            target_ids::BROWSER_ADDRESS_INPUT,
        )),
        bind_target(
            widget(
                Button::new("访问")
                    .kind(ButtonKind::Primary)
                    .size(ControlSize::Small),
            )
            .disabled(move || {
                !tools.browser_available().get()
                    || tools.browser_address_input().get().trim().is_empty()
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    TerminalBrowserMsg::BrowserHostNavigate,
                ));
            }),
            target_ids::BROWSER_NAVIGATE,
        ),
        bind_target(
            widget(
                IconButton::new(tabler::CAMERA, "截取页面快照")
                    .kind(ButtonKind::Ghost)
                    .size(ControlSize::Small)
                    .with_tooltip("截取当前页面快照"),
            )
            .disabled(move || active_browser_scope(store).is_none())
            .on_cx(move |_, _: &Activate, cx| {
                if let Some(scope) = active_browser_scope(store) {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostScreenshot(scope),
                    ));
                }
            }),
            target_ids::BROWSER_SCREENSHOT,
        ),
        bind_target(
            widget(
                IconButton::new(tabler::PLUS, "新建标签页")
                    .kind(ButtonKind::Ghost)
                    .size(ControlSize::Small)
                    .with_tooltip("新建标签页"),
            )
            .disabled(move || !tools.browser_available().get())
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    TerminalBrowserMsg::BrowserNewTab,
                ));
            }),
            target_ids::BROWSER_NEW_TAB,
        ),
    ));

    let focus_banner = callout(tabler::FILTER, StatusTone::Info, move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            String::new()
        } else {
            let label = tools
                .browser_tabs()
                .get()
                .into_iter()
                .find(|t| t.tab_id == focus)
                .map(|t| {
                    if !t.title.trim().is_empty() {
                        t.title
                    } else if !t.safe_url.trim().is_empty() {
                        t.safe_url
                    } else {
                        String::from("网页标签页")
                    }
                })
                .unwrap_or_else(|| String::from("已筛选标签页"));
            format!("仅看标签页：{label}")
        }
    })
    .trailing(bind_target(
        widget(
            Button::new("显示全部")
                .kind(ButtonKind::Text)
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
        target_ids::BROWSER_FOCUS_CLEAR,
    ));

    let content_area = dynamic(
        move || tools.browser_tabs().is_empty(),
        move |is_empty| {
            if *is_empty {
                let empty_body = widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xl)
                        .padding_step(PANEL_INSET_X, SpacingStep::Xl)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    when(
                        move || !tools.browser_host_requests().is_empty(),
                        move || build_host_requests_section(store),
                    ),
                    build_tabs_section(store),
                ));
                widget(ScrollView::fill(ScrollAxes::Vertical).label("浏览器状态"))
                    .children(empty_body)
                    .into_any()
            } else {
                let split_model = SplitPaneModel::new(SplitAxis::Vertical, 220.0, 120.0, 420.0)
                    .with_from_end(true);
                let tab_strip = widget(
                    ScrollView::new(ScrollAxes::Horizontal)
                        .label("浏览器标签栏")
                        .with_layout(|layout| {
                            layout.width = Some(LengthSpec::Fill);
                            layout.min_width = Some(LengthSpec::Px(0.0));
                        }),
                )
                .children(
                    tools
                        .browser_tabs()
                        .keyed(|tab| tab.key.clone())
                        .each(move |tab| {
                            let project_id = tab.project_id().get_untracked();
                            let task_id = tab.task_id().get_untracked();
                            let tab_id = tab.tab_id().get_untracked();
                            let tab_key = tab.key().get_untracked();
                            let select_key = tab_key.clone();
                            let active_check_key = tab_key;
                            let target_tab_id = tab_id.clone();
                            let close_scope = parse_scope(&project_id, &task_id, &tab_id);
                            let init_title = {
                                let t = tab.title().get_untracked();
                                if t.trim().is_empty() {
                                    String::from("网页标签页")
                                } else {
                                    t
                                }
                            };
                            bind_target(
                                widget(
                                    FileTab::new(init_title)
                                        .icon(tabler::WORLD)
                                        .close_label("关闭标签页"),
                                )
                                .bind(move |ft| {
                                    let title = tab.title().get();
                                    ft.label = Arc::from(if title.trim().is_empty() {
                                        String::from("网页标签页")
                                    } else {
                                        title
                                    });
                                    let active = tools.active_browser_tab_key().get();
                                    ft.selected = if active.is_empty() {
                                        tools.browser_tabs().with(|tabs| {
                                            tabs.first().is_some_and(|t| t.key == active_check_key)
                                        })
                                    } else {
                                        active == active_check_key
                                    };
                                })
                                .on_cx(
                                    move |_, ev: &FileTabEvent, cx| match ev {
                                        FileTabEvent::Activate => {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                TerminalBrowserMsg::BrowserSelectTab(
                                                    select_key.clone(),
                                                ),
                                            ));
                                        }
                                        FileTabEvent::Close => {
                                            if let Some(scope) = close_scope.clone() {
                                                cx.dispatch_program_all(DesktopMessage::from(
                                                    TerminalBrowserMsg::BrowserCloseTab(scope),
                                                ));
                                            }
                                        }
                                    },
                                ),
                                target_ids::browser_tab_select_target_id(&target_tab_id),
                            )
                        })
                        .container(widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xxs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )),
                );
                let top_pane = widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(PANEL_INSET_X, SpacingStep::Lg)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((tab_strip, build_active_viewport_section(store)));
                let bottom_gutter = ThemeToken::Space(SpacingStep::Xxxl);
                let bottom_scroll = widget(
                    ScrollView::fill_gutter(ScrollAxes::Vertical, bottom_gutter)
                        .label("浏览器详情与标签页"),
                )
                .children(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Lg)
                            .padding_step(PANEL_INSET_X, SpacingStep::Md)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        build_active_details_section(store),
                        when(
                            move || !tools.browser_host_requests().is_empty(),
                            move || build_host_requests_section(store),
                        ),
                        build_tabs_section(store),
                    )),
                );
                let bottom_pane = widget(
                    Stack::fill_column(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.position = PositionSpec::Relative;
                        }),
                )
                .children((
                    bottom_scroll,
                    scroll_foot_fade(space::XXXL, SemanticColorRole::Raised)
                        .clear_of_theme(bottom_gutter),
                ));
                widget(SplitPane::new(&split_model))
                    .first(top_pane)
                    .second(bottom_pane)
                    .into_any()
            }
        },
    )
    .grow();

    let window_mode_bar = when(
        move || tools.browser_available().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(PANEL_INSET_X, SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                status_badge(move || {
                    if tools.browser_visible_window().get() {
                        Arc::from("可见窗口模式")
                    } else {
                        Arc::from("后台无头模式")
                    }
                })
                .tone(move || {
                    if tools.browser_visible_window().get() {
                        StatusTone::Info
                    } else {
                        StatusTone::Neutral
                    }
                })
                .compact(true),
                bind_target(
                    widget(Checkbox::new("允许 localhost", false))
                        .checked(move || tools.browser_allow_localhost().get())
                        .on_cx(|_, _: &ToggleChanged, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                TerminalBrowserMsg::BrowserToggleAllowLocalhost,
                            ));
                        }),
                    target_ids::BROWSER_ALLOW_LOCALHOST_TOGGLE,
                ),
                widget(Stack::spacer()),
                bind_target_dynamic(
                    widget(
                        Button::new("打开可见窗口")
                            .kind(ButtonKind::Ghost)
                            .size(ControlSize::Small)
                            .icon(tabler::APP_WINDOW),
                    )
                    .label(move || {
                        if tools.browser_visible_window_busy().get() {
                            String::from("切换中...")
                        } else if tools.browser_visible_window().get() {
                            String::from("切回无头模式")
                        } else {
                            String::from("打开可见窗口")
                        }
                    })
                    .disabled(move || {
                        !tools.browser_available().get()
                            || tools.browser_visible_window_busy().get()
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        let next_visible = !tools.browser_visible_window().get_untracked();
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            TerminalBrowserMsg::BrowserSetVisibleWindow(next_visible),
                        ));
                    }),
                    target_ids::BROWSER_VISIBLE_WINDOW_TOGGLE.to_owned(),
                ),
            ))
        },
    );

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        offline_banner,
        nav_bar,
        window_mode_bar,
        focus_banner,
        divider(),
        content_area,
    ))
}

fn active_browser_tab_row(store: Store<WorkbenchStore>) -> Option<crate::store::BrowserTabRow> {
    let tools = store.tools();
    let tabs = tools.browser_tabs().get();
    let active_key = tools.active_browser_tab_key().get();
    tabs.iter()
        .find(|t| t.key == active_key)
        .or_else(|| tabs.first())
        .cloned()
}

fn build_active_viewport_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    when(
        move || !tools.browser_tabs().is_empty(),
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
                    move || !tools.browser_viewport_slot().get().is_empty(),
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
                        tab.is_human_control
                            .then_some((tab.project_id, tab.task_id, tab.tab_id))
                    })
                },
                move |control_target| {
                    let Some((project_id, task_id, tab_id)) = control_target else {
                        return ().into_any();
                    };
                    let resume_scope = parse_scope(project_id, task_id, tab_id);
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
                                    if tools.browser_visible_window_busy().get() {
                                        String::from("切换中...")
                                    } else if tools.browser_visible_window().get() {
                                        String::from("切回无头模式")
                                    } else {
                                        String::from("打开可见窗口")
                                    }
                                })
                                .disabled(move || {
                                    !tools.browser_available().get()
                                        || tools.browser_visible_window_busy().get()
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    let next_visible =
                                        !tools.browser_visible_window().get_untracked();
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
                move || !tools.browser_viewport_slot().get().is_empty(),
                move || {
                    let vp_tracker = Arc::clone(&last_synced_vp);
                    let surface_view = bind_target(
                        host_surface(move || {
                            TextureSlotName::from(tools.browser_viewport_slot().get())
                        })
                        .fit(ContentFit::Contain)
                        .interactive(true)
                        .capture_wheel(true)
                        .accepts_text_input(true)
                        .texture_size(move || tools.browser_viewport_size().get())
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
                        .min_height(LengthSpec::Px(space::XXXL * 10.0))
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

fn build_active_details_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let excerpt_expanded = signal(false);
    let details_expanded = signal(false);
    when(
        move || !tools.browser_tabs().is_empty(),
        move || {
            let inspector_tabs = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                segmented().label("浏览器检查器").children((
                    bind_target(
                        segmented_option("页面详情")
                            .selected(move || {
                                let t = tools.browser_inspector_subtab().get();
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
                            .selected(move || tools.browser_inspector_subtab().get() == "console")
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    TerminalBrowserMsg::BrowserSetInspectorSubtab("console"),
                                ));
                            }),
                        target_ids::BROWSER_INSPECTOR_CONSOLE,
                    ),
                    bind_target(
                        segmented_option("网络")
                            .selected(move || tools.browser_inspector_subtab().get() == "network")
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
                        let sub = tools.browser_inspector_subtab().get();
                        sub == "console" || sub == "network"
                    },
                    move || {
                        dynamic(
                            move || {
                                if tools.browser_inspector_subtab().get() == "console" {
                                    format!("{} 条", tools.browser_console_logs().len())
                                } else {
                                    format!("{} 条", tools.browser_network_logs().len())
                                }
                            },
                            |s| tag(s.clone()),
                        )
                    },
                ),
                widget(Stack::spacer()),
                when(
                    move || {
                        let sub = tools.browser_inspector_subtab().get();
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
                    let subtab = tools.browser_inspector_subtab().get();
                    if subtab == "console" || subtab == "network" {
                        (subtab, Vec::new(), String::new(), false)
                    } else {
                        let targets = active_browser_tab_row(store)
                            .map(|tab| tab.targets)
                            .unwrap_or_default();
                        let excerpt = tools.browser_page_excerpt().get();
                        let has_snapshot = !tools.browser_viewport_slot().get().is_empty();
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
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .wrap(true)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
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
                                    widget(Stack::row(0.0).shrink(0.0)).children(tag(chip_label)),
                                    target_ids::browser_target_chip_id(&chip_target_id),
                                ));
                            }
                        })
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
                .model(tools.browser_console_input())
                .on_cx(move |_, _: &TextSubmitted, cx| {
                    let expr = tools.browser_console_input().get_untracked();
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
                    !tools.browser_available().get()
                        || tools.browser_console_input().get().trim().is_empty()
                })
                .on_cx(move |_, _: &Activate, cx| {
                    let expr = tools.browser_console_input().get_untracked();
                    if !expr.trim().is_empty() {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            TerminalBrowserMsg::BrowserEvaluateConsole(expr),
                        ));
                    }
                }),
        )),
        when(
            move || tools.browser_console_logs().is_empty(),
            || empty_state("暂无控制台日志").compact(true),
        ),
        tools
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
            move || tools.browser_network_logs().is_empty(),
            || empty_state("暂无网络请求记录").compact(true),
        ),
        tools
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

fn host_surface_event_bounds(event: &HostSurfaceEvent) -> Option<(f32, f32)> {
    match event {
        HostSurfaceEvent::PointerDown { bounds, .. }
        | HostSurfaceEvent::PointerUp { bounds, .. }
        | HostSurfaceEvent::PointerMove { bounds, .. }
        | HostSurfaceEvent::Wheel { bounds, .. } => {
            (bounds.width > 0.0 && bounds.height > 0.0).then_some((bounds.width, bounds.height))
        }
        _ => None,
    }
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
                .color(SemanticColorRole::Muted),
        ),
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

fn build_tabs_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let has_visible_tabs = move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            !tools.browser_tabs().is_empty()
        } else {
            tools.browser_tabs().get().iter().any(|t| t.tab_id == focus)
        }
    };

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || !tools.browser_tabs().is_empty(),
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
                            .color(SemanticColorRole::Text),
                    ),
                    widget(Stack::spacer()),
                    dynamic(
                        move || tools.browser_tabs().len(),
                        |count| tag(format!("{count} 个标签页")),
                    ),
                ))
            },
        ),
        when(
            move || !has_visible_tabs(),
            move || {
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
            },
        ),
        tools
            .browser_tabs()
            .keyed(|tab| tab.key.clone())
            .each(move |tab| {
                let project_id = tab.project_id().get_untracked();
                let task_id = tab.task_id().get_untracked();
                let tab_id = tab.tab_id().get_untracked();
                let tab_key = tab.key().get_untracked();
                let active_check_key = tab_key;
                let visible_tab_id = tab_id.clone();
                let target_tab_id = tab_id.clone();
                let scope = parse_scope(&project_id, &task_id, &tab_id);
                let takeover_scope = scope.clone();
                let resume_scope = scope.clone();
                let close_scope = scope;

                let is_active_tab = move || {
                    let active = tools.active_browser_tab_key().get();
                    if active.is_empty() {
                        tools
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
                                .wrap(true)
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
                                .wrap(true)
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

fn build_host_requests_section(store: Store<WorkbenchStore>) -> impl IntoView {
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
                    .color(SemanticColorRole::Text),
            ),
            widget(Stack::spacer()),
            dynamic(
                move || tools.browser_host_requests().len(),
                |count| tag(format!("{count} 个请求")),
            ),
        )),
        tools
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
                        .wrap(true)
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

fn localize_target_role(role: &str) -> &'static str {
    match role.trim().to_ascii_lowercase().as_str() {
        "" => "",
        "button" => "按钮",
        "link" => "链接",
        "textbox" | "input" | "textarea" => "输入框",
        "searchbox" => "搜索框",
        "combobox" | "select" => "选择框",
        "checkbox" => "复选框",
        "radio" => "单选框",
        "switch" => "开关",
        "tab" => "标签",
        "menuitem" => "菜单项",
        "option" => "选项",
        _ => "元素",
    }
}

fn active_browser_scope(store: Store<WorkbenchStore>) -> Option<BrowserScope> {
    let tools = store.tools();
    let tabs = tools.browser_tabs().get();
    let active_key = tools.active_browser_tab_key().get();
    let tab = tabs
        .iter()
        .find(|t| t.key == active_key)
        .or_else(|| tabs.first())?;
    parse_scope(&tab.project_id, &tab.task_id, &tab.tab_id)
}

fn parse_scope(project_id: &str, task_id: &str, tab_id: &str) -> Option<BrowserScope> {
    Some(BrowserScope {
        project_id: ProjectId::new(project_id).ok()?,
        task_id: TaskId::new(task_id).ok()?,
        tab_id: tab_id.to_owned(),
    })
}
