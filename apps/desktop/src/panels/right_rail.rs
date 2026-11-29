use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, computed, divider, each, labeled_value, status_badge,
    text, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, ElevationRole, Icon, IconButton, IconGlyph,
    LengthSpec, OverflowSpec, SemanticColorRole, Stack, StatusTone, Text, TextHorizontalAlignment,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};

use crate::panels::{
    build_browser_view, build_diff_view, build_files_view, build_subagents_view,
    build_terminal_view, inset_grouped_card, vertical_fill_scroll,
};
use crate::store::{
    BrowserHostRequestRowStoreFields, BrowserTabRowStoreFields, DiffFileRowStoreFields,
    DomainItemRowStoreFields, GitStatusEntryRowStoreFields, SubagentRowStoreFields,
    TerminalRecordRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    effective_open_right_cards, mode_label_zh,
};
use crate::view::DesktopMessage;

const FLOATING_CARD_MARGIN_PX: f32 = space::XXXL;

pub fn build_right_rail(store: Store<WorkbenchStore>) -> impl IntoView {
    let cards = computed(move || effective_open_right_cards(store));

    widget(
        Stack::fill_column(FLOATING_CARD_MARGIN_PX)
            .grow(0.0)
            .shrink(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.padding_top = Some(LengthSpec::Px(FLOATING_CARD_MARGIN_PX));
                layout.padding_right = Some(LengthSpec::Px(FLOATING_CARD_MARGIN_PX));
                layout.padding_bottom = Some(LengthSpec::Px(FLOATING_CARD_MARGIN_PX));
                layout.padding_left = Some(LengthSpec::Px(0.0));
            }),
    )
    .width(move || {
        Some(LengthSpec::Px(
            store.inspector_width_px().get() as f32 + FLOATING_CARD_MARGIN_PX,
        ))
    })
    .children(each(
        cards,
        |tab| *tab,
        move |tab| build_floating_card(store, tab),
    ))
}

fn build_floating_card(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> impl IntoView {
    let body_content = match tab {
        WorkbenchTab::Diff => build_diff_view(store).into_any(),
        WorkbenchTab::Files => build_files_view(store).into_any(),
        WorkbenchTab::Terminal => build_terminal_view(store).into_any(),
        WorkbenchTab::Subagents => build_subagents_view(store).into_any(),
        WorkbenchTab::Browser => build_browser_view(store).into_any(),
        WorkbenchTab::Conversation | WorkbenchTab::Plugins | WorkbenchTab::Settings => {
            build_activity_overview(store).into_any()
        }
    };

    let body = widget(
        Stack::fill_column(0.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children(body_content);

    widget(
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .surface(SemanticColorRole::Surface)
            .border(SemanticColorRole::BorderSoft, 1.0)
            .radius(RadiusTier::Lg)
            .elevation(ElevationRole::Overlay)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.overflow_x = OverflowSpec::Hidden;
                layout.overflow_y = OverflowSpec::Hidden;
            }),
    )
    .children((build_card_header(store, tab), divider(), body))
}

fn tab_title_and_icon(tab: WorkbenchTab) -> (&'static str, Icon) {
    match tab {
        WorkbenchTab::Diff => ("代码变更", tabler::FILE_DIFF),
        WorkbenchTab::Files => ("工作区文件", tabler::FILES),
        WorkbenchTab::Terminal => ("终端记录", tabler::TERMINAL_2),
        WorkbenchTab::Subagents => ("子代理", tabler::CPU),
        WorkbenchTab::Browser => ("浏览器", tabler::WORLD),
        WorkbenchTab::Conversation | WorkbenchTab::Plugins | WorkbenchTab::Settings => {
            ("活动概览", tabler::ACTIVITY)
        }
    }
}

fn card_badge_text_and_tone(
    store: Store<WorkbenchStore>,
    tab: WorkbenchTab,
) -> Option<(String, StatusTone)> {
    match tab {
        WorkbenchTab::Diff => {
            let count = store.git_entries().len().max(store.diff_files().len());
            if count > 0 {
                Some((format!("{count} 项"), StatusTone::Info))
            } else {
                None
            }
        }
        WorkbenchTab::Files => {
            let count = store.workspace_files().len();
            if count > 0 {
                Some((format!("{count} 项"), StatusTone::Neutral))
            } else {
                None
            }
        }
        WorkbenchTab::Terminal => {
            let count = store.terminal_records().len();
            if count > 0 {
                Some((format!("{count} 条"), StatusTone::Neutral))
            } else {
                None
            }
        }
        WorkbenchTab::Subagents => {
            let count = store.subagents().len();
            if count > 0 {
                Some((format!("{count} 个"), StatusTone::Info))
            } else {
                None
            }
        }
        WorkbenchTab::Browser => {
            let pending = store.browser_host_requests().len();
            if pending > 0 {
                Some((format!("{pending} 待确认"), StatusTone::Warning))
            } else {
                let count = store.browser_tabs().len();
                if count > 0 {
                    Some((format!("{count} 标签"), StatusTone::Neutral))
                } else {
                    None
                }
            }
        }
        WorkbenchTab::Conversation | WorkbenchTab::Plugins | WorkbenchTab::Settings => {
            let pending =
                store.pending_approval_count().get() + store.browser_host_requests().len();
            if pending > 0 {
                Some((format!("{pending} 待处理"), StatusTone::Warning))
            } else {
                let count = activity_item_count(store);
                if count > 0 {
                    Some((format!("{count} 项"), StatusTone::Neutral))
                } else {
                    None
                }
            }
        }
    }
}

fn build_card_header(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> impl IntoView {
    let (title, icon) = tab_title_and_icon(tab);
    let icon_view = widget(
        IconGlyph::new(icon)
            .size(15.0)
            .role(SemanticColorRole::Accent),
    );

    let title_view = widget(
        Text::new(title)
            .role(TypeRole::Body)
            .weight(TextWeight::Semibold)
            .color(SemanticColorRole::Text),
    );

    let badge = when(
        move || card_badge_text_and_tone(store, tab).is_some(),
        move || {
            status_badge(move || {
                Arc::from(
                    card_badge_text_and_tone(store, tab)
                        .map(|(label, _)| label)
                        .unwrap_or_default(),
                )
            })
            .tone(move || {
                card_badge_text_and_tone(store, tab)
                    .map(|(_, tone)| tone)
                    .unwrap_or(StatusTone::Neutral)
            })
            .compact(true)
        },
    );

    let refresh_btn = if matches!(
        tab,
        WorkbenchTab::Conversation | WorkbenchTab::Diff | WorkbenchTab::Files
    ) {
        let tooltip = if tab == WorkbenchTab::Files {
            "刷新文件"
        } else {
            "刷新变更"
        };
        Some(
            widget(
                IconButton::new(tabler::REFRESH, tooltip)
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small)
                    .with_tooltip(tooltip),
            )
            .disabled(move || store.active_project_id().get().is_empty())
            .on_cx(move |_, _: &Activate, cx| {
                let msg = if tab == WorkbenchTab::Files {
                    DesktopMessage::RefreshWorkspaceFiles
                } else {
                    DesktopMessage::RefreshDiff
                };
                cx.dispatch_program_all(msg);
            }),
        )
    } else {
        None
    };

    let close_btn = widget(
        IconButton::new(tabler::X, "关闭卡片")
            .kind(ButtonKind::Text)
            .size(ControlSize::Small)
            .with_tooltip("关闭卡片"),
    )
    .on_cx(move |_, _: &Activate, cx| {
        cx.dispatch_program_all(DesktopMessage::CloseRightCard(tab));
    });

    widget(
        Stack::bar(space::SM)
            .align(AlignSpec::Center)
            .padding_xy(space::XXXL, space::LG)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        icon_view,
        title_view,
        badge,
        widget(Stack::spacer()),
        refresh_btn,
        close_btn,
    ))
}

fn activity_item_count(store: Store<WorkbenchStore>) -> usize {
    let changes = store.git_entries().len().max(store.diff_files().len());
    let live = store.terminal_records().len()
        + store.subagents().len()
        + store.browser_tabs().len()
        + store.browser_host_requests().len();
    let outputs = store.domain_items().len();
    changes + live + outputs
}

fn build_activity_overview(store: Store<WorkbenchStore>) -> impl IntoView {
    let body = widget(
        Stack::column(space::XL)
            .padding_xy(space::XXXL, space::XL)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_changes_section(store),
        build_live_section(store),
        build_outputs_section(store),
        build_context_section(store),
    ));

    widget(vertical_fill_scroll("会话活动概览")).children(body)
}

fn section_toggle_button(title: &'static str, expanded: bool) -> Button {
    let button = Button::new(title)
        .kind(ButtonKind::Text)
        .size(ControlSize::Small)
        .icon(if expanded {
            tabler::CHEVRON_DOWN
        } else {
            tabler::CHEVRON_RIGHT
        })
        .icon_size(14.0)
        .icon_gap(4.0);
    let mut style = button.style.clone();
    style.background = None;
    style.border = None;
    style.foreground = Some(SemanticColorRole::Text);
    let layout = Arc::make_mut(&mut style.layout);
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(4.0));
    layout.border_width = Some(0.0);
    layout.font_weight = Some(600);
    button.style(style)
}

fn activity_row_button(label: impl Into<String>) -> Button {
    let button = Button::new(label)
        .kind(ButtonKind::Text)
        .size(ControlSize::Small)
        .content_align(TextHorizontalAlignment::Start);
    let mut style = button.style.clone();
    style.background = None;
    style.border = None;
    style.foreground = Some(SemanticColorRole::Text);
    let layout = Arc::make_mut(&mut style.layout);
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.flex_grow = Some(1.0);
    layout.flex_shrink = Some(1.0);
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(0.0));
    layout.border_width = Some(0.0);
    button.style(style)
}

fn flat_activity_row(
    icon: Icon,
    icon_role: SemanticColorRole,
    title: impl Into<String>,
    badge_label: impl Into<Arc<str>>,
    badge_tone: StatusTone,
    make_msg: impl Fn() -> DesktopMessage + Send + 'static,
) -> impl IntoView {
    let badge_arc: Arc<str> = badge_label.into();
    widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .padding_xy(space::XS, 2.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(IconGlyph::new(icon).size(14.0).role(icon_role)),
        widget(activity_row_button(title)).on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(make_msg());
        }),
        status_badge(badge_arc).tone(badge_tone).compact(true),
    ))
}

fn build_changes_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let header = widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(section_toggle_button("工作区变更", false))
            .bind(move |button| {
                button.icon = Some(if store.overview_changes_expanded().get() {
                    tabler::CHEVRON_DOWN
                } else {
                    tabler::CHEVRON_RIGHT
                });
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::ToggleOverviewSection("changes"));
            }),
        text(move || {
            let branch = store.git_branch().get();
            if store.git_is_repo().get() && !branch.is_empty() {
                branch
            } else {
                String::new()
            }
        })
        .foreground(Some(SemanticColorRole::Muted))
        .visible(move || store.git_is_repo().get() && !store.git_branch().get().is_empty()),
        widget(Stack::spacer()),
        status_badge(move || {
            let count = store.git_entries().len().max(store.diff_files().len());
            if count == 0 {
                Arc::from("无改动")
            } else {
                Arc::from(format!("{count} 项"))
            }
        })
        .tone(move || {
            let count = store.git_entries().len().max(store.diff_files().len());
            if count > 0 {
                StatusTone::Info
            } else {
                StatusTone::Neutral
            }
        })
        .compact(true),
        widget(
            IconButton::new(tabler::REFRESH, "刷新变更")
                .kind(ButtonKind::Text)
                .size(ControlSize::Small)
                .with_tooltip("刷新变更"),
        )
        .disabled(move || store.active_project_id().get().is_empty())
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::RefreshDiff);
        }),
    ));

    let body = when(
        move || store.overview_changes_expanded().get(),
        move || {
            widget(
                Stack::column(space::SM)
                    .padding_xy(0.0, space::SM)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                divider(),
                when(
                    move || store.git_entries().is_empty() && store.diff_files().is_empty(),
                    move || {
                        text(move || {
                            if store.active_project_id().get().is_empty() {
                                String::from("绑定工作区项目后可实时跟踪代码改动")
                            } else if store.git_is_repo().get() {
                                String::from("当前工作区干净，暂无未提交改动")
                            } else {
                                store.git_status_summary().get()
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted))
                    },
                ),
                store
                    .git_entries()
                    .keyed(|entry| entry.id.clone())
                    .each(|entry| {
                        let path = entry.path().get_untracked();
                        let bucket = entry.bucket().get_untracked();
                        let (badge_text, tone) = match bucket.as_str() {
                            "Staged" => ("已暂存", StatusTone::Success),
                            "Unstaged" => ("未暂存", StatusTone::Warning),
                            "Untracked" => ("未跟踪", StatusTone::Neutral),
                            _ => ("变更", StatusTone::Info),
                        };
                        let focus_path = path.clone();
                        flat_activity_row(
                            tabler::FILE_DIFF,
                            SemanticColorRole::Muted,
                            path,
                            badge_text,
                            tone,
                            move || DesktopMessage::OpenActivityDetail {
                                tab: WorkbenchTab::Diff,
                                focus_id: Some(focus_path.clone()),
                            },
                        )
                    }),
                when(
                    move || store.git_entries().is_empty() && !store.diff_files().is_empty(),
                    move || {
                        store
                            .diff_files()
                            .keyed(|file| file.path.clone())
                            .each(|file| {
                                let path = file.path().get_untracked();
                                let hunks = file.hunk_count().get_untracked();
                                let focus_path = path.clone();
                                flat_activity_row(
                                    tabler::FILE_DIFF,
                                    SemanticColorRole::Muted,
                                    path,
                                    format!("{hunks} 处"),
                                    StatusTone::Info,
                                    move || DesktopMessage::OpenActivityDetail {
                                        tab: WorkbenchTab::Diff,
                                        focus_id: Some(focus_path.clone()),
                                    },
                                )
                            })
                    },
                ),
                when(
                    move || {
                        !store.active_project_id().get().is_empty()
                            || !store.git_entries().is_empty()
                            || !store.diff_files().is_empty()
                    },
                    move || {
                        widget(
                            Stack::bar(space::XS)
                                .wrap(true)
                                .align(AlignSpec::Center)
                                .padding_xy(space::XS, 2.0)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            when(
                                move || !store.active_project_id().get().is_empty(),
                                || {
                                    widget(
                                        Button::new("浏览项目文件 →")
                                            .kind(ButtonKind::Text)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                DesktopMessage::OpenActivityDetail {
                                                    tab: WorkbenchTab::Files,
                                                    focus_id: None,
                                                },
                                            );
                                        },
                                    )
                                },
                            ),
                            widget(Stack::spacer()),
                            when(
                                move || {
                                    !store.git_entries().is_empty()
                                        || !store.diff_files().is_empty()
                                },
                                || {
                                    widget(
                                        Button::new("查看全部变更 →")
                                            .kind(ButtonKind::Text)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                DesktopMessage::OpenActivityDetail {
                                                    tab: WorkbenchTab::Diff,
                                                    focus_id: None,
                                                },
                                            );
                                        },
                                    )
                                },
                            ),
                        ))
                    },
                ),
            ))
        },
    );

    widget(inset_grouped_card(space::XXL, space::XL)).children((header, body))
}

fn build_live_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let header = widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(section_toggle_button("运行活动", false))
            .bind(move |button| {
                button.icon = Some(if store.overview_live_expanded().get() {
                    tabler::CHEVRON_DOWN
                } else {
                    tabler::CHEVRON_RIGHT
                });
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::ToggleOverviewSection("live"));
            }),
        widget(Stack::spacer()),
        status_badge(move || {
            let pending = store.browser_host_requests().len();
            if pending > 0 {
                Arc::from(format!("{pending} 待确认"))
            } else {
                let total = store.terminal_records().len()
                    + store.subagents().len()
                    + store.browser_tabs().len();
                if total == 0 {
                    Arc::from("空闲")
                } else {
                    Arc::from(format!("{total} 项"))
                }
            }
        })
        .tone(move || {
            if !store.browser_host_requests().is_empty() {
                StatusTone::Warning
            } else if !store.terminal_records().is_empty()
                || !store.subagents().is_empty()
                || !store.browser_tabs().is_empty()
            {
                StatusTone::Info
            } else {
                StatusTone::Neutral
            }
        })
        .compact(true),
    ));

    let body = when(
        move || store.overview_live_expanded().get(),
        move || {
            let no_live = move || {
                store.browser_host_requests().is_empty()
                    && store.browser_tabs().is_empty()
                    && store.subagents().is_empty()
                    && store.terminal_records().is_empty()
            };
            widget(
                Stack::column(space::SM)
                    .padding_xy(0.0, space::SM)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                divider(),
                when(no_live, || {
                    widget(Stack::column(space::XXS).min_width(LengthSpec::Px(0.0))).children((
                        text("暂无运行中的终端、子代理或浏览器活动")
                            .foreground(Some(SemanticColorRole::Muted)),
                        widget(Stack::row(space::SM)).children((
                            widget(
                                Button::new("打开终端")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                                    tab: WorkbenchTab::Terminal,
                                    focus_id: None,
                                });
                            }),
                            widget(
                                Button::new("浏览器状态")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                                    tab: WorkbenchTab::Browser,
                                    focus_id: None,
                                });
                            }),
                        )),
                    ))
                }),
                store
                    .browser_host_requests()
                    .keyed(|req| req.id)
                    .each(|req| {
                        let title = format!(
                            "{} · {}",
                            req.kind_label().get_untracked(),
                            req.detail().get_untracked()
                        );
                        flat_activity_row(
                            tabler::ALERT_TRIANGLE,
                            SemanticColorRole::Warning,
                            title,
                            "待处理",
                            StatusTone::Warning,
                            || DesktopMessage::OpenActivityDetail {
                                tab: WorkbenchTab::Browser,
                                focus_id: None,
                            },
                        )
                    }),
                store
                    .browser_tabs()
                    .keyed(|tab| tab.key.clone())
                    .each(|tab| {
                        let tab_id = tab.tab_id().get_untracked();
                        let title = tab.title().get_untracked();
                        let is_human = tab.is_human_control().get_untracked();
                        flat_activity_row(
                            tabler::WORLD,
                            if is_human {
                                SemanticColorRole::Warning
                            } else {
                                SemanticColorRole::Accent
                            },
                            title,
                            if is_human {
                                "人工接管"
                            } else {
                                "代理控制"
                            },
                            if is_human {
                                StatusTone::Warning
                            } else {
                                StatusTone::Info
                            },
                            move || DesktopMessage::OpenActivityDetail {
                                tab: WorkbenchTab::Browser,
                                focus_id: Some(tab_id.clone()),
                            },
                        )
                    }),
                store
                    .subagents()
                    .keyed(|node| node.subagent_id.clone())
                    .each(|node| {
                        let subagent_id = node.subagent_id().get_untracked();
                        let status = node.status().get_untracked();
                        let (status_zh, tone) = match status.as_str() {
                            "completed" => ("已完成", StatusTone::Success),
                            "failed" => ("失败", StatusTone::Danger),
                            "running" => ("运行中", StatusTone::Info),
                            "cancelled" => ("已取消", StatusTone::Warning),
                            _ => ("运行", StatusTone::Neutral),
                        };
                        let focus = subagent_id.clone();
                        flat_activity_row(
                            tabler::CPU,
                            SemanticColorRole::Accent,
                            subagent_id,
                            status_zh,
                            tone,
                            move || DesktopMessage::OpenActivityDetail {
                                tab: WorkbenchTab::Subagents,
                                focus_id: Some(focus.clone()),
                            },
                        )
                    }),
                store
                    .terminal_records()
                    .keyed(|row| row.id.clone())
                    .each(|row| {
                        let rec_id = row.id().get_untracked();
                        let summary = row.call_summary().get_untracked();
                        let title = summary
                            .strip_prefix("terminal.exec")
                            .map(|rest| format!("终端{rest}"))
                            .unwrap_or(summary);
                        let exit = row.exit_label().get_untracked();
                        let is_error = row.is_error().get_untracked();
                        let focus = rec_id.clone();
                        flat_activity_row(
                            tabler::TERMINAL_2,
                            if is_error {
                                SemanticColorRole::Danger
                            } else {
                                SemanticColorRole::Muted
                            },
                            title,
                            exit,
                            if is_error {
                                StatusTone::Danger
                            } else {
                                StatusTone::Success
                            },
                            move || DesktopMessage::OpenActivityDetail {
                                tab: WorkbenchTab::Terminal,
                                focus_id: Some(focus.clone()),
                            },
                        )
                    }),
            ))
        },
    );

    widget(inset_grouped_card(space::XXL, space::XL)).children((header, body))
}

fn build_outputs_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let header = widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(section_toggle_button("任务产出", false))
            .bind(move |button| {
                button.icon = Some(if store.overview_outputs_expanded().get() {
                    tabler::CHEVRON_DOWN
                } else {
                    tabler::CHEVRON_RIGHT
                });
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::ToggleOverviewSection("outputs"));
            }),
        widget(Stack::spacer()),
        status_badge(move || {
            let count = store.domain_items().len();
            if count == 0 {
                Arc::from("0")
            } else {
                Arc::from(format!("{count} 项"))
            }
        })
        .tone(move || {
            if store.domain_items().is_empty() {
                StatusTone::Neutral
            } else {
                StatusTone::Info
            }
        })
        .compact(true),
    ));

    let body = when(
        move || store.overview_outputs_expanded().get(),
        move || {
            widget(
                Stack::column(space::SM)
                    .padding_xy(0.0, space::SM)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                divider(),
                when(
                    move || store.domain_items().is_empty(),
                    || {
                        text("暂无已记录的里程碑、工作流或记忆产出")
                            .foreground(Some(SemanticColorRole::Muted))
                    },
                ),
                store
                    .domain_items()
                    .keyed(|item| item.id.clone())
                    .each(|item| {
                        let kind = item.kind().get_untracked();
                        let title = item.title().get_untracked();
                        let status = item.status().get_untracked();
                        let kind_zh = match kind.as_str() {
                            "Memory" => "记忆",
                            "Milestone" => "里程碑",
                            "Workflow" => "工作流",
                            _ => "产出",
                        };
                        let label = format!("{kind_zh} · {title}");
                        flat_activity_row(
                            tabler::BOOKMARK,
                            SemanticColorRole::Muted,
                            label,
                            status,
                            StatusTone::Neutral,
                            || DesktopMessage::OpenActivityDetail {
                                tab: WorkbenchTab::Subagents,
                                focus_id: None,
                            },
                        )
                    }),
            ))
        },
    );

    widget(inset_grouped_card(space::XXL, space::XL)).children((header, body))
}

fn build_context_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let header = widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(section_toggle_button("上下文与缓存", true))
            .bind(move |button| {
                button.icon = Some(if store.overview_context_expanded().get() {
                    tabler::CHEVRON_DOWN
                } else {
                    tabler::CHEVRON_RIGHT
                });
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::ToggleOverviewSection("context"));
            }),
        widget(Stack::spacer()),
        status_badge(move || Arc::<str>::from(store.cache_hit_label().get()))
            .tone(move || {
                if store.cache_hit_label().get() == "--" {
                    StatusTone::Neutral
                } else {
                    StatusTone::Info
                }
            })
            .compact(true),
    ));

    let body = when(
        move || store.overview_context_expanded().get(),
        move || {
            widget(
                Stack::column(space::SM)
                    .padding_xy(0.0, space::SM)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                divider(),
                labeled_value("当前模式")
                    .value(move || Arc::<str>::from(mode_label_zh(&store.active_mode().get())))
                    .compact(true),
                labeled_value("缓存读取")
                    .value(move || {
                        Arc::<str>::from(format!("{} tok", store.cache_read_tokens().get()))
                    })
                    .compact(true),
                labeled_value("缓存写入")
                    .value(move || {
                        Arc::<str>::from(format!("{} tok", store.cache_creation_tokens().get()))
                    })
                    .compact(true),
                labeled_value("累计 Token")
                    .value(move || Arc::<str>::from(format!("{} tok", store.total_tokens().get())))
                    .compact(true),
                labeled_value("已挂载工具")
                    .value(move || Arc::<str>::from(format!("{} 个", store.runtime_tools().len())))
                    .compact(true),
            ))
        },
    );

    widget(inset_grouped_card(space::XXL, space::XL)).children((header, body))
}
