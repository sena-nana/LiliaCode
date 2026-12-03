use std::sync::Arc;

use lilia_harness::{BrowserScope, ProjectId, TaskId};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, callout, chip, divider, dynamic, empty_state,
    status_badge, text, text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, Card, ControlSize, IconButton, ImageFit, LayoutBox, LengthSpec,
    NodePainter, NodeStyle, PaintContext, Painter, SemanticColorRole, Stack, StatusTone, Text,
    TextSubmitted, Toolbar, WhiteSpaceSpec,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};
use nana_ui::{ButtonKind, CardKind};

use crate::panels::vertical_fill_scroll;
use crate::store::{
    BrowserHostRequestRowStoreFields, BrowserTabRowStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::view::DesktopMessage;

struct SnapshotImagePainter {
    data_uri: Arc<str>,
    paint_key: u64,
}

impl Painter for SnapshotImagePainter {
    fn paint(&self, cx: &mut PaintContext<'_>) {
        cx.draw_default();
        let rect = cx.bounds();
        if rect.width > 2.0 && rect.height > 2.0 {
            let inset = LayoutBox {
                x: 1.0,
                y: 1.0,
                width: rect.width - 2.0,
                height: rect.height - 2.0,
            };
            cx.image(
                inset,
                Arc::clone(&self.data_uri),
                ImageFit::Contain,
                RadiusTier::Sm,
            );
        }
    }

    fn paint_key(&self) -> u64 {
        self.paint_key
    }
}

pub fn build_browser_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let offline_banner = when(
        move || !store.browser_available().get(),
        move || {
            callout(
                tabler::ALERT_CIRCLE,
                StatusTone::Warning,
                "当前未检测到可用的 Chromium/Edge 浏览器引擎",
            )
        },
    );

    let nav_bar = widget(Toolbar::new().label("浏览器导航栏").chrome(false)).children((
        widget(
            IconButton::new(tabler::ARROW_LEFT, "后退")
                .kind(ButtonKind::Ghost)
                .size(ControlSize::Small)
                .with_tooltip("后退"),
        )
        .disabled(move || active_browser_scope(store).is_none())
        .on_cx(move |_, _: &Activate, cx| {
            if let Some(scope) = active_browser_scope(store) {
                cx.dispatch_program_all(DesktopMessage::BrowserHostBack(scope));
            }
        }),
        widget(
            IconButton::new(tabler::ARROW_RIGHT, "前进")
                .kind(ButtonKind::Ghost)
                .size(ControlSize::Small)
                .with_tooltip("前进"),
        )
        .disabled(move || active_browser_scope(store).is_none())
        .on_cx(move |_, _: &Activate, cx| {
            if let Some(scope) = active_browser_scope(store) {
                cx.dispatch_program_all(DesktopMessage::BrowserHostForward(scope));
            }
        }),
        widget(
            IconButton::new(tabler::REFRESH, "刷新")
                .kind(ButtonKind::Ghost)
                .size(ControlSize::Small)
                .with_tooltip("刷新页面"),
        )
        .disabled(move || active_browser_scope(store).is_none())
        .on_cx(move |_, _: &Activate, cx| {
            if let Some(scope) = active_browser_scope(store) {
                cx.dispatch_program_all(DesktopMessage::BrowserHostReload(scope));
            }
        }),
        widget(
            Stack::fill_row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(
            text_input()
                .label("网页地址输入框")
                .placeholder("输入网页地址（https://...）按 Enter 访问")
                .model(store.browser_address_input())
                .on_cx(|_, _: &TextSubmitted, cx| {
                    cx.dispatch_program_all(DesktopMessage::BrowserHostNavigate);
                }),
        ),
        widget(
            Button::new("访问")
                .kind(ButtonKind::Primary)
                .size(ControlSize::Small),
        )
        .disabled(move || {
            !store.browser_available().get()
                || store.browser_address_input().get().trim().is_empty()
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::BrowserHostNavigate);
        }),
        widget(
            IconButton::new(tabler::CAMERA, "截取页面快照")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .with_tooltip("截取当前页面快照"),
        )
        .disabled(move || active_browser_scope(store).is_none())
        .on_cx(move |_, _: &Activate, cx| {
            if let Some(scope) = active_browser_scope(store) {
                cx.dispatch_program_all(DesktopMessage::BrowserHostScreenshot(scope));
            }
        }),
        widget(
            IconButton::new(tabler::PLUS, "新建标签页")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .with_tooltip("新建标签页"),
        )
        .disabled(move || !store.browser_available().get())
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::BrowserNewTab);
        }),
    ));

    let action_bar = widget(Toolbar::new().label("浏览器页面操作栏").chrome(false))
        .visible(move || store.browser_available().get() && active_browser_scope(store).is_some())
        .children((
        widget(
            Stack::fill_row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(120.0)),
        )
        .children(
            text_input()
                .label("点击目标选择器")
                .placeholder("点击目标选择器 / 文本")
                .model(store.browser_click_target()),
        ),
        button("点击")
            .kind(ButtonKind::Subtle)
            .disabled(move || store.browser_click_target().get().trim().is_empty())
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::BrowserHostClick);
            }),
        widget(
            Stack::fill_row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(110.0)),
        )
        .children(
            text_input()
                .label("输入目标选择器")
                .placeholder("输入框选择器")
                .model(store.browser_type_target()),
        ),
        widget(
            Stack::fill_row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(110.0)),
        )
        .children(
            text_input()
                .label("浏览器输入文本")
                .placeholder("输入文本")
                .model(store.browser_type_text()),
        ),
        button("输入")
            .kind(ButtonKind::Subtle)
            .disabled(move || store.browser_type_target().get().trim().is_empty())
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::BrowserHostType);
            }),
        button("上滚")
            .kind(ButtonKind::Ghost)
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::BrowserHostScroll(0, -400));
            }),
        button("下滚")
            .kind(ButtonKind::Ghost)
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::BrowserHostScroll(0, 400));
            }),
    ));

    let focus_banner = when(
        move || !store.activity_focus_id().get().is_empty(),
        move || {
            widget(
                Stack::bar(space::XS)
                    .align(AlignSpec::Center)
                    .padding_xy(space::XXXL, space::SM)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(Text::new("").color(SemanticColorRole::Text).truncating())
                    .value(move || format!("聚焦标签页: {}", store.activity_focus_id().get())),
                widget(Stack::spacer()),
                widget(
                    Button::new("显示全部")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                        tab: WorkbenchTab::Browser,
                        focus_id: None,
                    });
                }),
            ))
        },
    );

    let body = widget(
        Stack::column(space::XL)
            .padding_xy(space::XXL, space::XL)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_active_viewport_section(store),
        when(
            move || !store.browser_host_requests().is_empty(),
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
    when(
        move || !store.browser_tabs().is_empty(),
        move || {
            dynamic(
                move || {
                    (
                        store.active_browser_tab_key().get(),
                        store.browser_tabs().get(),
                        store.browser_page_excerpt().get(),
                        store.browser_viewport_data_uri().get(),
                        store.browser_viewport_paint_key().get(),
                    )
                },
                move |(active_key, tabs, excerpt, data_uri, paint_key)| {
                    let active = tabs
                        .iter()
                        .find(|t| t.key == *active_key)
                        .or_else(|| tabs.first());
                    let Some(tab) = active else {
                        return when(|| false, || widget(Stack::column(0.0))).into_any();
                    };

                    let snapshot_image = (!data_uri.is_empty() && *paint_key != 0)
                        .then(|| (Arc::<str>::from(data_uri.as_str()), *paint_key));
                    let has_snapshot = snapshot_image.is_some();

                    let display_url = if tab.safe_url.trim().is_empty() {
                        String::from("about:blank")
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
                        let layout = Arc::make_mut(&mut excerpt_text.style.layout);
                        layout.white_space = WhiteSpaceSpec::PreWrap;
                    }

                    let snapshot_frame = snapshot_image.map(|(data_uri, paint_key)| {
                        let mut frame_style = NodeStyle::default()
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::BorderSoft, 1.0)
                            .radius(RadiusTier::Sm);
                        {
                            let layout = frame_style.layout_mut();
                            layout.width = Some(LengthSpec::Fill);
                            layout.height = Some(LengthSpec::Px(220.0));
                            layout.min_width = Some(LengthSpec::Px(0.0));
                        }
                        let frame = Card::new()
                            .kind(CardKind::Outlined)
                            .padding(0.0)
                            .style(frame_style)
                            .painter(NodePainter::new(SnapshotImagePainter {
                                data_uri,
                                paint_key,
                            }));
                        widget(frame)
                    });

                    let excerpt_block = if has_snapshot {
                        (!excerpt.trim().is_empty()).then(|| widget(excerpt_text))
                    } else {
                        Some(widget(excerpt_text))
                    };

                    let target_chips = (!tab.targets.is_empty()).then(|| {
                        let targets = tab.targets.clone();
                        widget(
                            Stack::row(space::XS)
                                .wrap(true)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .with(move |chip_row| {
                            for target in targets.iter().take(12) {
                                let target_id = target.id.clone();
                                let role_prefix = if target.role.trim().is_empty() {
                                    String::new()
                                } else {
                                    format!("{} · ", target.role.trim())
                                };
                                let chip_label = format!("{role_prefix}{}", target.label);
                                chip_row.add(
                                    chip(Arc::<str>::from(chip_label))
                                        .on_cx(move |_, _: &Activate, _| {
                                            store.browser_click_target().set(target_id.clone());
                                        }),
                                );
                            }
                        })
                    });

                    widget(
                        Stack::column(space::SM)
                            .padding_xy(space::XXL, space::LG)
                            .surface(SemanticColorRole::Surface)
                            .border(SemanticColorRole::BorderSoft, 1.0)
                            .radius(RadiusTier::Md)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::bar(space::XS)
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
                                status_badge(Arc::<str>::from("实时快照"))
                                    .tone(StatusTone::Success)
                                    .compact(true)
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
    widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
        widget(
            Stack::bar(space::SM)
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
                let count = store.browser_tabs().len();
                Arc::from(format!("{count} 个标签页"))
            })
            .tone(StatusTone::Neutral)
            .compact(true),
        )),
        when(
            move || store.browser_tabs().is_empty(),
            || {
                empty_state("暂无已打开页面")
                    .message(Some(Arc::from(
                        "在上方地址栏输入网址访问，或等待代理打开网页标签页。",
                    )))
                    .compact(true)
            },
        ),
        store
            .browser_tabs()
            .keyed(|tab| tab.key.clone())
            .each(move |tab| {
                let project_id = tab.project_id().get_untracked();
                let task_id = tab.task_id().get_untracked();
                let tab_id = tab.tab_id().get_untracked();
                let tab_key = tab.key().get_untracked();
                let select_key = tab_key.clone();
                let visible_tab_id = tab_id.clone();
                let scope = parse_scope(&project_id, &task_id, &tab_id);
                let takeover_scope = scope.clone();
                let resume_scope = scope.clone();
                let close_scope = scope;

                widget(
                    Stack::column(space::SM)
                        .padding_xy(space::XXL, space::XL)
                        .surface(SemanticColorRole::Surface)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .visible(move || {
                    let focus = store.activity_focus_id().get();
                    focus.is_empty() || focus == visible_tab_id
                })
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Button::new(tab.title().get_untracked())
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .label(tab.title())
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::BrowserSelectTab(
                                select_key.clone(),
                            ));
                        }),
                        widget(Stack::spacer()),
                        text(move || {
                            format!("v{}.{}", tab.lifecycle().get(), tab.page_version().get())
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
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
                                String::from("about:blank")
                            } else {
                                url
                            }
                        },
                    ),
                    widget(
                        Stack::row(space::SM)
                            .wrap(true)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        button("接管控制")
                            .kind(ButtonKind::Primary)
                            .disabled(move || tab.is_human_control().get())
                            .on_cx(move |_, _: &Activate, cx| {
                                if let Some(scope) = takeover_scope.clone() {
                                    cx.dispatch_program_all(DesktopMessage::BrowserTakeOver(scope));
                                }
                            }),
                        button("恢复代理")
                            .kind(ButtonKind::Subtle)
                            .disabled(move || !tab.is_human_control().get())
                            .on_cx(move |_, _: &Activate, cx| {
                                if let Some(scope) = resume_scope.clone() {
                                    cx.dispatch_program_all(DesktopMessage::BrowserResumeAgent(
                                        scope,
                                    ));
                                }
                            }),
                        button("关闭标签页").kind(ButtonKind::Subtle).on_cx(
                            move |_, _: &Activate, cx| {
                                if let Some(scope) = close_scope.clone() {
                                    cx.dispatch_program_all(DesktopMessage::BrowserCloseTab(scope));
                                }
                            },
                        ),
                    )),
                ))
            })
            .gap(space::MD),
    ))
}

fn build_host_requests_section(store: Store<WorkbenchStore>) -> impl IntoView {
    widget(Stack::column(space::XS).min_width(LengthSpec::Px(0.0))).children((
        widget(
            Stack::bar(space::SM)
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
                let count = store.browser_host_requests().len();
                Arc::from(format!("{count} 个请求"))
            })
            .tone(move || {
                if store.browser_host_requests().is_empty() {
                    StatusTone::Neutral
                } else {
                    StatusTone::Warning
                }
            })
            .compact(true),
        )),
        when(
            move || store.browser_host_requests().is_empty(),
            || {
                empty_state("暂无待处理网页请求")
                    .message(Some(Arc::from(
                        "等待处理的下载、上传或新窗口请求将显示在此处，可批准或拒绝。",
                    )))
                    .compact(true)
            },
        ),
        store
            .browser_host_requests()
            .keyed(|req| req.id)
            .each(|req| {
                let req_id = req.id().get_untracked();
                widget(
                    Stack::column(space::SM)
                        .padding_xy(space::XXL, space::XL)
                        .surface(SemanticColorRole::Surface)
                        .border(SemanticColorRole::Warning, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || Arc::<str>::from(req.kind_label().get()))
                            .tone(StatusTone::Warning)
                            .compact(true),
                        widget(Text::new("").color(SemanticColorRole::Text).truncating())
                            .value(req.scope_label()),
                        widget(Stack::spacer()),
                        text(move || {
                            format!(
                                "#{} · v{}.{}",
                                req.id().get(),
                                req.lifecycle().get(),
                                req.page_version().get()
                            )
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                    )),
                    text(req.detail()).foreground(Some(SemanticColorRole::Muted)),
                    widget(Stack::row(space::SM).min_width(LengthSpec::Px(0.0))).children((
                        button("批准").kind(ButtonKind::Primary).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::BrowserApproveHostRequest(
                                    req_id,
                                ));
                            },
                        ),
                        button("拒绝").kind(ButtonKind::Subtle).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::BrowserRejectHostRequest(
                                    req_id,
                                ));
                            },
                        ),
                    )),
                ))
            }),
    ))
}

fn active_browser_scope(store: Store<WorkbenchStore>) -> Option<BrowserScope> {
    let tabs = store.browser_tabs().get();
    let active_key = store.active_browser_tab_key().get();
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
