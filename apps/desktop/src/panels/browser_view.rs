use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lilia_harness::{BrowserMouseButton, BrowserPointerEventKind, BrowserScope, ProjectId, TaskId};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Signal, Store, StoreList, StorePath, callout, chip, divider, dynamic, empty_state,
    host_surface, segmented, segmented_option, signal, status_badge, text, text_input, when, widget,
};
use nana_ui::runtime::{
    AccessibilityRole, Activate, AlignSpec, Button, Checkbox, ContentFit, ControlSize,
    HostSurfaceEvent, IconButton, InputModifiers, LengthSpec, OverflowSpec, PointerButton,
    ScrollAxes, ScrollView, SegmentedOptionChosen, SemanticColorRole, SplitPane, SplitPaneModel,
    Stack, StatusTone, Text, TextSubmitted, TextureSlotName, ToggleChanged, Toolbar,
    WhiteSpaceSpec,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole,
};
use nana_ui::{ButtonKind, CardKind, SplitAxis};

use crate::messages::{DesktopMessage, ShellMsg, TerminalBrowserMsg};
use crate::panels::{outlined_item_card, vertical_fill_scroll};
use crate::store::{
    BrowserConsoleRowStoreFields, BrowserHostRequestRowStoreFields, BrowserNetworkRowStoreFields,
    BrowserTabRowStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

const BROWSER_VIEWPORT_MIN_HEIGHT_PX: f32 = 160.0;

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
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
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
        layout.theme.padding_left = Some(ThemeExpr::from(ThemeToken::Space(SpacingStep::Xxxl)));
        layout.theme.padding_right = Some(ThemeExpr::from(ThemeToken::Space(SpacingStep::Xxxl)));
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
                    .kind(ButtonKind::Subtle)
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
                    .kind(ButtonKind::Subtle)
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

    let action_bar = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .visible(move || tools.browser_available().get() && active_browser_scope(store).is_some())
    .children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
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
                    .label("点击目标")
                    .placeholder("输入要点击的按钮文字或页面目标")
                    .model(tools.browser_click_target())
                    .on_cx(move |_, _: &TextSubmitted, cx| {
                        if !tools
                            .browser_click_target()
                            .get_untracked()
                            .trim()
                            .is_empty()
                        {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::BrowserHostClick,
                            ));
                        }
                    }),
                target_ids::BROWSER_CLICK_INPUT,
            )),
            bind_target(
                widget(
                    Button::new("点击")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small),
                )
                .disabled(move || tools.browser_click_target().get().trim().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostClick,
                    ));
                }),
                target_ids::BROWSER_CLICK_BTN,
            ),
            bind_target(
                widget(
                    Button::new("上滚")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostScroll(0, -400),
                    ));
                }),
                target_ids::BROWSER_SCROLL_UP,
            ),
            bind_target(
                widget(
                    Button::new("下滚")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostScroll(0, 400),
                    ));
                }),
                target_ids::BROWSER_SCROLL_DOWN,
            ),
        )),
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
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
                    .label("输入目标")
                    .placeholder("输入要填写的输入框名称或目标")
                    .model(tools.browser_type_target())
                    .on_cx(move |_, _: &TextSubmitted, cx| {
                        if !tools
                            .browser_type_target()
                            .get_untracked()
                            .trim()
                            .is_empty()
                        {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::BrowserHostType,
                            ));
                        }
                    }),
                target_ids::BROWSER_TYPE_TARGET_INPUT,
            )),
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
                    .label("输入内容")
                    .placeholder("输入要填入的内容")
                    .model(tools.browser_type_text())
                    .on_cx(move |_, _: &TextSubmitted, cx| {
                        if !tools
                            .browser_type_target()
                            .get_untracked()
                            .trim()
                            .is_empty()
                        {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                TerminalBrowserMsg::BrowserHostType,
                            ));
                        }
                    }),
                target_ids::BROWSER_TYPE_TEXT_INPUT,
            )),
            bind_target(
                widget(
                    Button::new("输入")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small),
                )
                .disabled(move || tools.browser_type_target().get().trim().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        TerminalBrowserMsg::BrowserHostType,
                    ));
                }),
                target_ids::BROWSER_TYPE_BTN,
            ),
        )),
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
                        .padding_step(SpacingStep::Xxxl, SpacingStep::Xl)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    when(
                        move || !tools.browser_host_requests().is_empty(),
                        move || build_host_requests_section(store),
                    ),
                    build_tabs_section(store),
                ));
                widget(vertical_fill_scroll("浏览器状态"))
                    .children(empty_body)
                    .into_any()
            } else {
                let split_model = SplitPaneModel::new(SplitAxis::Vertical, 220.0, 120.0, 420.0)
                    .with_from_end(true);
                let top_pane = widget(
                    Stack::fill_column(0.0)
                        .padding_step(SpacingStep::Xxxl, SpacingStep::Lg)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children(build_active_viewport_section(store));
                let bottom_pane = widget(vertical_fill_scroll("浏览器详情与标签页")).children(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Lg)
                            .padding_step(SpacingStep::Xxxl, SpacingStep::Md)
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
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Xs)
                    .surface(SemanticColorRole::Subtle)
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
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .truncating(),
                )
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .value(move || {
                    if tools.browser_visible_window().get() {
                        String::from("可在可见浏览器窗口中完成登录或人机验证，当前标签与会话状态将持续保留")
                    } else {
                        String::from("需人工登录或验证时可无损切换为可见窗口，状态自动保留")
                    }
                }),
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
                            .kind(ButtonKind::Subtle)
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
        action_bar,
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
                status_badge(move || {
                    let count = active_browser_tab_row(store)
                        .map(|tab| tab.target_count)
                        .unwrap_or(0);
                    Arc::<str>::from(format!("{count} 个交互元素"))
                })
                .tone(StatusTone::Info)
                .compact(true),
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
                        .on_event_cx(move |_, ev: &HostSurfaceEvent, cx| {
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
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(msg));
                            }
                        }),
                        target_ids::BROWSER_VIEWPORT_SURFACE,
                    );

                    let frame = Stack::fill_column(0.0)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::Border, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(BROWSER_VIEWPORT_MIN_HEIGHT_PX))
                        .with_layout(|layout| {
                            layout.overflow_x = OverflowSpec::Hidden;
                            layout.overflow_y = OverflowSpec::Hidden;
                        });

                    widget(
                        Stack::fill_column(0.0)
                            .gap_step(SpacingStep::Xxs)
                            .min_width(LengthSpec::Px(0.0))
                            .min_height(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(frame).children(surface_view),
                        widget(
                            Text::new("直接点击、滚轮滚动或输入即可交互")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        )
                        .flex_shrink(0.0),
                    ))
                },
            );

            let mut card = outlined_item_card(SpacingStep::Sm);
            {
                let layout = card.style.layout_mut();
                layout.height = Some(LengthSpec::Fill);
                layout.flex_grow = Some(1.0);
                layout.flex_shrink = Some(1.0);
                layout.min_height = Some(LengthSpec::Px(0.0));
            }
            widget(card).children((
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
                        status_badge(move || {
                            if tools.browser_inspector_subtab().get() == "console" {
                                Arc::<str>::from(format!("{} 条", tools.browser_console_logs().len()))
                            } else {
                                Arc::<str>::from(format!("{} 条", tools.browser_network_logs().len()))
                            }
                        })
                        .tone(StatusTone::Neutral)
                        .compact(true)
                    },
                ),
                widget(Stack::spacer()),
                when(
                    move || {
                        let sub = tools.browser_inspector_subtab().get();
                        (sub == "console" || sub == "network") && active_browser_scope(store).is_some()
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
                move |(subtab, targets, excerpt, has_snapshot)| {
                    if subtab == "console" {
                        return build_browser_console_pane(store).into_any();
                    }
                    if subtab == "network" {
                        return build_browser_network_pane(store).into_any();
                    }
                    let trimmed_excerpt = excerpt.trim();
                    let excerpt_block = if trimmed_excerpt.is_empty() {
                        (!*has_snapshot).then(|| {
                            widget(
                                Text::new(
                                    "页面已就绪，可通过上方地址栏导航、刷新或点击截屏查看页面预览。",
                                )
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                            )
                            .into_any()
                        })
                    } else {
                        Some(
                            build_collapsible_excerpt_block(
                                trimmed_excerpt.to_owned(),
                                excerpt_expanded,
                            )
                            .into_any(),
                        )
                    };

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
                                let target_id = target.id.clone();
                                let selected_id = target.id.clone();
                                let chip_target_id = target.id.clone();
                                let is_input = is_input_target_role(&target.role);
                                let role_label = localize_target_role(&target.role);
                                let chip_label = if role_label.is_empty() {
                                    target.label.clone()
                                } else {
                                    format!("{role_label} · {}", target.label)
                                };
                                chip_row.add(bind_target(
                                    chip(Arc::<str>::from(chip_label))
                                        .selected(move || {
                                            if is_input {
                                                tools.browser_type_target().get() == selected_id
                                            } else {
                                                tools.browser_click_target().get() == selected_id
                                            }
                                        })
                                        .on_cx(move |_, _: &Activate, cx| {
                                            if is_input {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        TerminalBrowserMsg::SetBrowserTypeTarget(
                                                            target_id.clone(),
                                                        ),
                                                    ),
                                                );
                                            } else {
                                                cx.dispatch_program_all(
                                                    crate::messages::DesktopMessage::from(
                                                        TerminalBrowserMsg::SetBrowserClickTarget(
                                                            target_id.clone(),
                                                        ),
                                                    ),
                                                );
                                            }
                                        }),
                                    target_ids::browser_target_chip_id(&chip_target_id),
                                ));
                            }
                        })
                    });

                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((target_chips, excerpt_block))
                    .into_any()
                },
            );

            widget(outlined_item_card(SpacingStep::Sm)).children((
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
            widget(
                Button::new("运行")
                    .kind(ButtonKind::Subtle),
            )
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
                        status_badge(Arc::<str>::from(level)).tone(tone).compact(true),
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
                let tone = if failed || status.is_some_and(|c| c >= 400) {
                    StatusTone::Danger
                } else if status.is_some_and(|c| (200..300).contains(&c)) {
                    StatusTone::Success
                } else {
                    StatusTone::Neutral
                };
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(Arc::<str>::from(method))
                            .tone(StatusTone::Info)
                            .compact(true),
                        status_badge(Arc::<str>::from(status_label))
                            .tone(tone)
                            .compact(true),
                        widget(
                            Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .flex_grow(1.0)
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || entry.url().get()),
                        (!mime.is_empty()).then(|| {
                            status_badge(Arc::<str>::from(mime))
                                .tone(StatusTone::Neutral)
                                .compact(true)
                        }),
                    )),
                    (!header_summary.is_empty()).then(|| {
                        widget(
                            Text::new(header_summary)
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted)
                                .truncating(),
                        )
                        .min_width(LengthSpec::Px(0.0))
                    }),
                ))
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
            status_badge(move || {
                let count = tools.browser_tabs().len();
                Arc::from(format!("{count} 个标签页"))
            })
            .tone(StatusTone::Neutral)
            .compact(true),
        )),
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
                let select_key = tab_key.clone();
                let active_check_key = tab_key.clone();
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
                widget(outlined_item_card(SpacingStep::Sm))
                    .bind(move |card| {
                        card.kind = if is_active_tab_card() {
                            CardKind::Selected
                        } else {
                            CardKind::Outlined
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
                            bind_target(
                                widget(
                                    Button::new(tab.title().get_untracked())
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .label(tab.title())
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                TerminalBrowserMsg::BrowserSelectTab(
                                                    select_key.clone(),
                                                ),
                                            ),
                                        );
                                    },
                                ),
                                target_ids::browser_tab_select_target_id(&target_tab_id),
                            ),
                            widget(Stack::spacer()),
                            when(is_active_tab, || {
                                status_badge(Arc::<str>::from("当前"))
                                    .tone(StatusTone::Info)
                                    .compact(true)
                            }),
                            when(
                                move || !tab.screenshot_artifact().get().is_empty(),
                                || {
                                    status_badge(Arc::<str>::from("已捕获快照"))
                                        .tone(StatusTone::Success)
                                        .compact(true)
                                },
                            ),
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
                            bind_target(
                                widget(
                                    Button::new("接管控制")
                                        .kind(ButtonKind::Primary)
                                        .size(ControlSize::Small),
                                )
                                .disabled(move || tab.is_human_control().get())
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        if let Some(scope) = takeover_scope.clone() {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    TerminalBrowserMsg::BrowserTakeOver(scope),
                                                ),
                                            );
                                        }
                                    },
                                ),
                                target_ids::browser_takeover_target_id(&target_tab_id),
                            ),
                            bind_target(
                                widget(
                                    Button::new("恢复代理")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .disabled(move || !tab.is_human_control().get())
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        if let Some(scope) = resume_scope.clone() {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    TerminalBrowserMsg::BrowserResumeAgent(scope),
                                                ),
                                            );
                                        }
                                    },
                                ),
                                target_ids::browser_resume_target_id(&target_tab_id),
                            ),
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
            status_badge(move || {
                let count = tools.browser_host_requests().len();
                Arc::from(format!("{count} 个请求"))
            })
            .tone(StatusTone::Warning)
            .compact(true),
        )),
        widget(
            Text::new("代理操作触发了以下需要宿主确认的请求，请核对后批准或拒绝。")
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted),
        ),
        tools
            .browser_host_requests()
            .keyed(|req| req.id)
            .each(move |req| {
                let req_id = req.id().get_untracked();
                widget(outlined_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || Arc::<str>::from(req.kind_label().get()))
                            .tone(StatusTone::Warning)
                            .compact(true),
                        widget(Text::new("").color(SemanticColorRole::Text).truncating())
                            .flex_shrink(1.0)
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
                            }),
                    )),
                    text(req.detail()).foreground(Some(SemanticColorRole::Muted)),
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
                    widget(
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

fn is_input_target_role(role: &str) -> bool {
    matches!(
        role.trim().to_ascii_lowercase().as_str(),
        "textbox" | "searchbox" | "combobox" | "input" | "textarea" | "spinbutton"
    )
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
