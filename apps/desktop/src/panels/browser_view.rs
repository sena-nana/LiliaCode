use std::sync::Arc;

use lilia_harness::{BrowserScope, ProjectId, TaskId};
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, divider, empty_state, status_badge, text, when,
    widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, SemanticColorRole, Stack, StatusTone,
    Text,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};
use nana_ui::{
    BrowserPolicy, ButtonKind, WebFrameSink, WebSurfaceCommand, WebSurfaceDesc, WebSurfaceRequest,
};

use crate::panels::vertical_fill_scroll;
use crate::store::{
    BrowserHostRequestRowStoreFields, BrowserTabRow, BrowserTabRowStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::view::DesktopMessage;

/// Builds a pure NanaUI `WebSurfaceRequest` for an open browser tab when a host `WebFrameSink`
/// is attached, preserving single-device ownership in the NanaUI host.
pub fn web_surface_request_for_scope(
    tab: &BrowserTabRow,
    revision: u64,
    command: Option<WebSurfaceCommand>,
    frames: WebFrameSink,
) -> WebSurfaceRequest {
    let restore_url = if tab.safe_url.trim().is_empty() {
        String::from("about:blank")
    } else {
        tab.safe_url.clone()
    };
    WebSurfaceRequest {
        id: tab.key.clone(),
        policy: BrowserPolicy { allow_web: true },
        desc: WebSurfaceDesc {
            size: [1280, 720],
            scale: 1.0,
            transparent: false,
            max_fps: 30,
        }
        .clamped(),
        restore_url,
        revision,
        command,
        frames,
    }
}

pub fn build_browser_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let toolbar = widget(
        Stack::bar(space::SM)
            .wrap(true)
            .align(AlignSpec::Center)
            .padding_xy(space::XXXL, space::LG)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        status_badge(move || {
            if store.browser_available().get() {
                Arc::from("引擎就绪")
            } else {
                Arc::from("未连接")
            }
        })
        .tone(move || {
            if store.browser_available().get() {
                StatusTone::Success
            } else {
                StatusTone::Warning
            }
        })
        .compact(true),
        widget(Text::new("").color(SemanticColorRole::Muted).truncating()).value(move || {
            if store.browser_available().get() {
                String::from("原生网页视图已就绪")
            } else {
                String::from("当前未挂载原生网页渲染能力")
            }
        }),
        widget(Stack::spacer()),
        status_badge(move || {
            let tabs = store.browser_tabs().len();
            let reqs = store.browser_host_requests().len();
            Arc::from(format!("{tabs} 个标签页 · {reqs} 个请求"))
        })
        .tone(StatusTone::Neutral)
        .compact(true),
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
            .padding_xy(space::XXXL, space::XL)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || !store.browser_available().get(),
            move || {
                text("当前未挂载原生网页渲染能力，浏览器操作将保持离线待命状态。")
                    .foreground(Some(SemanticColorRole::Warning))
            },
        ),
        build_tabs_section(store),
        divider(),
        build_host_requests_section(store),
    ));

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
        focus_banner,
        divider(),
        widget(vertical_fill_scroll("浏览器状态")).children(body),
    ))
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
                        "代理打开的网页标签页或恢复的会话页面将显示在此处。",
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
                            Text::new("")
                                .weight(TextWeight::Medium)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .value(tab.title()),
                        widget(Stack::spacer()),
                        text(move || {
                            format!("v{}.{}", tab.lifecycle().get(), tab.page_version().get())
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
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
                    widget(Text::new("").color(SemanticColorRole::Muted).truncating()).value(
                        move || {
                            format!(
                                "作用域: {}:{} ({}) · {} 个目标",
                                tab.project_id().get(),
                                tab.task_id().get(),
                                tab.tab_id().get(),
                                tab.target_count().get()
                            )
                        },
                    ),
                    widget(Text::new("").color(SemanticColorRole::Muted).truncating())
                        .value(move || format!("截图产物: {}", tab.screenshot_artifact().get()))
                        .visible(move || !tab.screenshot_artifact().get().is_empty()),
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
                        button("关闭标签页").kind(ButtonKind::Danger).on_cx(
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
                        "等待处理的下载、上传或弹窗请求将显示在此处。",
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
                    widget(Stack::row(space::SM).min_width(LengthSpec::Px(0.0))).children(
                        button("拒绝").kind(ButtonKind::Danger).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::BrowserRejectHostRequest(
                                    req_id,
                                ));
                            },
                        ),
                    ),
                ))
            }),
    ))
}

fn parse_scope(project_id: &str, task_id: &str, tab_id: &str) -> Option<BrowserScope> {
    Some(BrowserScope {
        project_id: ProjectId::new(project_id).ok()?,
        task_id: TaskId::new(task_id).ok()?,
        tab_id: tab_id.to_owned(),
    })
}
