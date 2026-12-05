use std::sync::Arc;

use lilia_harness::{BrowserScope, ProjectId, TaskId};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, chip, divider, dynamic, empty_state,
    status_badge, text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ContentFit, ControlSize, IconButton, LengthSpec, SemanticColorRole,
    Stack, StatusTone, Text, TextSubmitted, Thumbnail, ThumbnailPick, Toolbar, WhiteSpaceSpec,
};
use nana_ui::theme::{SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole};
use nana_ui::{ButtonKind, CardKind};

use crate::messages::{ShellMsg, TerminalBrowserMsg};
use crate::panels::{outlined_item_card, vertical_fill_scroll};
use crate::store::{
    BrowserHostRequestRowStoreFields, BrowserTabRowStoreFields, ShellStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target};

const SNAPSHOT_FRAME_HEIGHT_PX: f32 = 220.0;

pub fn build_browser_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let offline_banner = when(
        move || !tools.browser_available().get(),
        move || {
            widget(
                Stack::column(0.0)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(callout(
                tabler::ALERT_CIRCLE,
                StatusTone::Warning,
                "当前未检测到可用的 Chromium/Edge 浏览器引擎",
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostBack(scope)));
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostForward(scope)));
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostReload(scope)));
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostNavigate));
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
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostNavigate));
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostScreenshot(scope)));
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
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserNewTab));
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
                        if !tools.browser_click_target().get_untracked().trim().is_empty() {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostClick));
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostClick));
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostScroll(0, -400)));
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostScroll(0, 400)));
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
                        if !tools.browser_type_target().get_untracked().trim().is_empty() {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostType));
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
                        if !tools.browser_type_target().get_untracked().trim().is_empty() {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostType));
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
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserHostType));
                }),
                target_ids::BROWSER_TYPE_BTN,
            ),
        )),
    ));

    let focus_banner = callout(
        tabler::FILTER,
        StatusTone::Info,
        move || {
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
        },
    )
    .trailing(bind_target(
        widget(
            Button::new("显示全部")
                .kind(ButtonKind::Text)
                .size(ControlSize::Small),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::OpenActivityDetail {
                    tab: WorkbenchTab::Browser,
                    focus_id: None,
                }));
        }),
        target_ids::BROWSER_FOCUS_CLEAR,
    ));

    let body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xl)
            .padding_step(SpacingStep::Xxxl, SpacingStep::Xl)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_active_viewport_section(store),
        when(
            move || !tools.browser_host_requests().is_empty(),
            move || build_host_requests_section(store),
        ),
        build_tabs_section(store),
    ));

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        offline_banner,
        nav_bar,
        action_bar,
        focus_banner,
        divider(),
        widget(vertical_fill_scroll("浏览器状态")).children(body),
    ))
}

fn build_active_viewport_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    when(
        move || !tools.browser_tabs().is_empty(),
        move || {
            dynamic(
                move || {
                    (
                        tools.active_browser_tab_key().get(),
                        tools.browser_tabs().get(),
                        tools.browser_page_excerpt().get(),
                        tools.browser_viewport_slot().get(),
                        tools.browser_viewport_size().get(),
                    )
                },
                move |(active_key, tabs, excerpt, viewport_slot, viewport_size)| {
                    let active = tabs
                        .iter()
                        .find(|t| t.key == *active_key)
                        .or_else(|| tabs.first());
                    let Some(tab) = active else {
                        return ().into_any();
                    };

                    let has_snapshot = !viewport_slot.is_empty();

                    let display_url = if tab.safe_url.trim().is_empty() {
                        String::from("空白页")
                    } else {
                        tab.safe_url.clone()
                    };

                    let mut excerpt_text = Text::new(if excerpt.trim().is_empty() {
                        String::from("页面已就绪，可通过上方地址栏导航、刷新或点击截屏查看页面预览。")
                    } else {
                        excerpt.clone()
                    })
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted);
                    {
                        excerpt_text.style.layout_mut().white_space = WhiteSpaceSpec::PreWrap;
                    }

                    let snapshot_frame = has_snapshot.then(|| {
                        let mut thumb = Thumbnail::new(viewport_slot.as_str())
                            .fit(ContentFit::Contain)
                            .label("网页截图预览，点击放大查看")
                            .pickable();
                        if let Some((w, h)) = viewport_size {
                            thumb = thumb.intrinsic_size(*w, *h);
                        }
                        {
                            let layout = thumb.style.layout_mut();
                            layout.width = Some(LengthSpec::Fill);
                            layout.height = Some(LengthSpec::Px(SNAPSHOT_FRAME_HEIGHT_PX));
                            layout.min_width = Some(LengthSpec::Px(0.0));
                        }
                        let thumb_view = bind_target(
                            widget(thumb).on_cx(|_, pick: &ThumbnailPick, cx| {
                                if matches!(pick, ThumbnailPick::Press { .. }) {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        TerminalBrowserMsg::OpenBrowserImagePreview,
                                    ));
                                }
                            }),
                            target_ids::BROWSER_SNAPSHOT_THUMB,
                        );
                        let mut frame = outlined_item_card(SpacingStep::Xxs).padding(0.0);
                        {
                            let layout = frame.style.layout_mut();
                            layout.width = Some(LengthSpec::Fill);
                            layout.height = Some(LengthSpec::Px(SNAPSHOT_FRAME_HEIGHT_PX));
                            layout.min_width = Some(LengthSpec::Px(0.0));
                        }
                        widget(frame).children(thumb_view)
                    });

                    let excerpt_block = if has_snapshot {
                        (!excerpt.trim().is_empty()).then(|| widget(excerpt_text))
                    } else {
                        Some(widget(excerpt_text))
                    };

                    let target_chips = (!tab.targets.is_empty()).then(|| {
                        let targets = tab.targets.clone();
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
                                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::SetBrowserTypeTarget(
                                                        target_id.clone(),
                                                    )));
                                            } else {
                                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::SetBrowserClickTarget(
                                                        target_id.clone(),
                                                    )));
                                            }
                                        }),
                                    target_ids::browser_target_chip_id(&chip_target_id),
                                ));
                            }
                        })
                    });

                    widget(outlined_item_card(SpacingStep::Sm))
                    .children((
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new(if tab.title.trim().is_empty() {
                                    String::from("当前页面")
                                } else {
                                    tab.title.clone()
                                })
                                .role(TypeRole::Body)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                            ),
                            widget(Stack::spacer()),
                            has_snapshot.then(|| {
                                widget(
                                    Stack::row(0.0)
                                        .gap_step(SpacingStep::Xs)
                                        .align(AlignSpec::Center)
                                        .shrink(0.0),
                                )
                                .children((
                                    status_badge(Arc::<str>::from("实时快照"))
                                        .tone(StatusTone::Success)
                                        .compact(true),
                                    bind_target(
                                        widget(
                                            IconButton::new(tabler::ZOOM_IN, "放大查看")
                                                .kind(ButtonKind::Text)
                                                .size(ControlSize::Small)
                                                .with_tooltip("放大查看"),
                                        )
                                        .on_cx(|_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    TerminalBrowserMsg::OpenBrowserImagePreview,
                                                ),
                                            );
                                        }),
                                        target_ids::BROWSER_IMAGE_ZOOM,
                                    ),
                                ))
                            }),
                            status_badge(Arc::<str>::from(format!(
                                "{} 个交互元素",
                                tab.target_count
                            )))
                            .tone(StatusTone::Info)
                            .compact(true),
                        )),
                        widget(
                            Text::new(display_url)
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted)
                                .truncating(),
                        ),
                        snapshot_frame,
                        target_chips,
                        excerpt_block,
                    ))
                    .into_any()
                },
            )
        },
    )
}

fn build_tabs_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let has_visible_tabs = move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            !tools.browser_tabs().is_empty()
        } else {
            tools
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
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::OpenActivityDetail {
                                    tab: WorkbenchTab::Browser,
                                    focus_id: None,
                                }));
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
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserSelectTab(select_key.clone())));
                            }),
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
                            .on_cx(move |_, _: &Activate, cx| {
                                if let Some(scope) = takeover_scope.clone() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserTakeOver(scope)));
                                }
                            }),
                            target_ids::browser_takeover_target_id(&target_tab_id),
                        ),
                        bind_target(
                            widget(
                                Button::new("恢复代理")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .disabled(move || !tab.is_human_control().get())
                            .on_cx(move |_, _: &Activate, cx| {
                                if let Some(scope) = resume_scope.clone() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserResumeAgent(scope)));
                                }
                            }),
                            target_ids::browser_resume_target_id(&target_tab_id),
                        ),
                        bind_target(
                            widget(
                                Button::new("关闭标签页")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                if let Some(scope) = close_scope.clone() {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserCloseTab(scope)));
                                }
                            }),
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
        tools
            .browser_host_requests()
            .keyed(|req| req.id)
            .each(move |req| {
                let req_id = req.id().get_untracked();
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
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserApproveHostRequest(req_id)));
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
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(TerminalBrowserMsg::BrowserRejectHostRequest(req_id)));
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
