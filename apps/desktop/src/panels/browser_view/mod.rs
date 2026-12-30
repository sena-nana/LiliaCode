mod input;
mod inspector;
mod tabs_requests;
mod viewport;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lilia_harness::{
    BrowserMouseButton, BrowserPointerEventKind, BrowserScope, ConversationId, ProjectId,
};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, Signal, SplitPaneElExt, Store, StoreList, StorePath, callout, divider,
    dynamic, empty_state, host_surface, inline_expansion, scroll_foot_fade, segmented_option,
    signal, status_badge, tag, text, text_input, when, widget,
};
use nana_ui::runtime::{
    AccessibilityRole, Activate, AlignSpec, Button, Checkbox, ContentFit, ControlSize, FileTab,
    FileTabEvent, HostSurfaceEvent, IconButton, InputModifiers, InteractionRequestCard, LengthSpec,
    ListItem, OverflowSpec, PointerButton, PositionSpec, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SemanticColorRole, SplitPane, SplitPaneModel, Stack, StatusTone, Text,
    TextSubmitted, TextureSlotName, ToggleChanged, WhiteSpaceSpec,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole,
    space,
};
use nana_ui::{ButtonKind, CardKind, SplitAxis};

use crate::messages::{DesktopMessage, ShellMsg, TerminalBrowserMsg};
use crate::panels::{
    PANEL_INSET_X, centered_empty_slot, compact_single_line_segmented, horizontal_scroll_strip,
    panel_toolbar, reason_when, surface_item_card,
};
use crate::pictures::Picture;
use crate::store::{
    BrowserConsoleRowStoreFields, BrowserHostRequestRowStoreFields, BrowserNetworkRowStoreFields,
    BrowserStoreStoreFields, BrowserTabRowStoreFields, ShellStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

pub(crate) use input::map_host_surface_event_to_browser_msg;
#[cfg(test)]
pub(crate) use input::should_forward_browser_surface_key;
use inspector::build_active_details_section;
use tabs_requests::{build_empty_tabs_state, build_host_requests_section, build_tabs_section};
use viewport::build_active_viewport_section;

pub fn build_browser_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let offline_banner = when(
        move || !tools.browser().browser_available().get(),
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
                    move || {
                        !tools
                            .browser()
                            .browser_binary_hint()
                            .get()
                            .trim()
                            .is_empty()
                    },
                    move || {
                        widget(
                            Text::new("")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted)
                                .truncating(),
                        )
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || tools.browser().browser_binary_hint().get())
                    },
                ),
            ))
        },
    );

    let nav_bar = widget(panel_toolbar("浏览器导航栏")).children((
        bind_target(
            widget(
                IconButton::new(tabler::ARROW_LEFT, "后退")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small)
                    .with_tooltip("后退"),
            )
            .disabled(move || active_browser_scope(store).is_none())
            .disabled_reason(move || no_page(store))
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
            .disabled_reason(move || no_page(store))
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
            .disabled_reason(move || no_page(store))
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
                .model(tools.browser().browser_address_input())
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
                !tools.browser().browser_available().get()
                    || tools
                        .browser()
                        .browser_address_input()
                        .get()
                        .trim()
                        .is_empty()
            })
            .disabled_reason(move || no_browser(store))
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
            .disabled_reason(move || no_page(store))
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
            .disabled(move || !tools.browser().browser_available().get())
            .disabled_reason(move || no_browser(store))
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
                .browser()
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
        move || {
            (
                tools.browser().browser_tabs().is_empty(),
                tools.browser().browser_host_requests().is_empty(),
            )
        },
        move |&(tabs_empty, requests_empty)| {
            if tabs_empty && requests_empty {
                widget(centered_empty_slot())
                    .children(build_empty_tabs_state(store))
                    .into_any()
            } else if tabs_empty {
                let empty_body = widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xl)
                        .padding_step(PANEL_INSET_X, SpacingStep::Xl)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    when(
                        move || !tools.browser().browser_host_requests().is_empty(),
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
                        .browser()
                        .browser_tabs()
                        .keyed(|tab| tab.key.clone())
                        .each(move |tab| {
                            let project_id = tab.project_id().get_untracked();
                            let conversation_id = tab.conversation_id().get_untracked();
                            let tab_id = tab.tab_id().get_untracked();
                            let tab_key = tab.key().get_untracked();
                            let select_key = tab_key.clone();
                            let active_check_key = tab_key;
                            let target_tab_id = tab_id.clone();
                            let close_scope = parse_scope(&project_id, &conversation_id, &tab_id);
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
                                    let active = tools.browser().active_browser_tab_key().get();
                                    ft.selected = if active.is_empty() {
                                        tools.browser().browser_tabs().with(|tabs| {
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
                        when(
                            move || !tools.browser().browser_host_requests().is_empty(),
                            move || build_host_requests_section(store),
                        ),
                        build_active_details_section(store),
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
        move || tools.browser().browser_available().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(PANEL_INSET_X, SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.overflow_x = OverflowSpec::Hidden;
                    }),
            )
            .children((
                status_badge(move || {
                    if tools.browser().browser_visible_window().get() {
                        Arc::from("可见窗口模式")
                    } else {
                        Arc::from("后台无头模式")
                    }
                })
                .tone(move || {
                    if tools.browser().browser_visible_window().get() {
                        StatusTone::Info
                    } else {
                        StatusTone::Neutral
                    }
                })
                .compact(true),
                bind_target(
                    widget(Checkbox::new("允许 localhost", false))
                        .checked(move || tools.browser().browser_allow_localhost().get())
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

pub(super) fn no_browser(store: Store<WorkbenchStore>) -> Arc<str> {
    let is_missing = !store.tools().browser().browser_available().get();
    reason_when(is_missing, "没有找到可用的浏览器")
}

fn no_page(store: Store<WorkbenchStore>) -> Arc<str> {
    let missing = no_browser(store);
    if missing.is_empty() {
        reason_when(active_browser_scope(store).is_none(), "先打开一个网页")
    } else {
        missing
    }
}

pub(super) fn active_browser_tab_row(
    store: Store<WorkbenchStore>,
) -> Option<crate::store::BrowserTabRow> {
    let tools = store.tools();
    let tabs = tools.browser().browser_tabs().get();
    let active_key = tools.browser().active_browser_tab_key().get();
    tabs.iter()
        .find(|t| t.key == active_key)
        .or_else(|| tabs.first())
        .cloned()
}

pub(super) fn localize_target_role(role: &str) -> &'static str {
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

pub(super) fn active_browser_scope(store: Store<WorkbenchStore>) -> Option<BrowserScope> {
    let tools = store.tools();
    let tabs = tools.browser().browser_tabs().get();
    let active_key = tools.browser().active_browser_tab_key().get();
    let tab = tabs
        .iter()
        .find(|t| t.key == active_key)
        .or_else(|| tabs.first())?;
    parse_scope(&tab.project_id, &tab.conversation_id, &tab.tab_id)
}

pub(super) fn parse_scope(
    project_id: &str,
    conversation_id: &str,
    tab_id: &str,
) -> Option<BrowserScope> {
    Some(BrowserScope {
        project_id: ProjectId::new(project_id).ok()?,
        conversation_id: ConversationId::new(conversation_id).ok()?,
        tab_id: tab_id.to_owned(),
    })
}
