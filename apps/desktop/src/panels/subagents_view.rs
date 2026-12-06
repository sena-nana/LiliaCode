use std::collections::HashSet;
use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, css, divider, dynamic, empty_state,
    expansion_body, heading_row, heading_tools, segmented, segmented_option, signal, status_badge,
    text, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, DiffLayout, DiffReviewActions, DiffView, IconButton,
    LengthSpec, LevelMeter, NativeMarkdown, NodeStyle, PathText, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SemanticColorRole, Stack, StatusTone, Text, Toolbar,
};
use nana_ui::theme::{RadiusTier, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole, space};

use crate::messages::{CodingMsg, DesktopMessage, PendingConfirmAction, ShellMsg};
use crate::panels::diff_view::map_diff_hunks;
use crate::panels::{outlined_item_card, vertical_fill_scroll};
use crate::store::{
    ConversationStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields,
    SubagentRowStoreFields, SubagentTranscriptRowStoreFields, ToolsStoreStoreFields, TrajectoryRow,
    WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab, extract_subagent_role_from_summary,
    format_duration_compact,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

const SLOW_STEP_RATIO_BP: u16 = 6_500;

pub fn build_subagents_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let tools = store.tools();
    let settings = store.settings();
    let expanded_trajectory_seqs = signal(HashSet::<u64>::new());
    let subtab_bar = widget(Toolbar::new().label("子代理与轨迹工具栏").chrome(false)).children((
        segmented().label("子代理与轨迹视图").children((
            bind_target(
                segmented_option("子代理")
                    .selected(move || tools.subagents_subtab().get() != "trajectory")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SetSubagentsSubtab("subagents"),
                        ));
                    }),
                target_ids::SUBAGENTS_SUBTAB_LIST,
            ),
            bind_target(
                segmented_option("执行轨迹")
                    .selected(move || tools.subagents_subtab().get() == "trajectory")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SetSubagentsSubtab("trajectory"),
                        ));
                    }),
                target_ids::SUBAGENTS_SUBTAB_TRAJECTORY,
            ),
        )),
        widget(Stack::spacer()),
        bind_target(
            widget(IconButton::tool(tabler::REFRESH, "刷新子代理与轨迹").kind(ButtonKind::Text))
                .disabled(move || shell.active_task_id().get().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::RefreshSubagents));
                }),
            target_ids::SUBAGENTS_REFRESH,
        ),
        when(
            move || tools.subagents_subtab().get() == "trajectory",
            move || {
                bind_target(
                    widget(
                        Button::new("导出执行记录")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || shell.active_task_id().get().is_empty())
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::ExportTrajectoryJsonl,
                        ));
                    }),
                    target_ids::SUBAGENTS_EXPORT,
                )
            },
        ),
    ));

    let focus_banner = callout(tabler::FILTER, StatusTone::Info, move || {
        if tools.subagents_subtab().get() == "trajectory" {
            return String::new();
        }
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            String::new()
        } else {
            let label = subagent_display_label(store, &focus);
            format!("仅看{label}")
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
                    tab: WorkbenchTab::Subagents,
                    focus_id: None,
                },
            ));
        }),
        target_ids::SUBAGENTS_FOCUS_CLEAR,
    ));

    let has_visible_subagents = move || {
        let focus = shell.activity_focus_id().get();
        if focus.is_empty() {
            !tools.subagents().is_empty()
        } else {
            tools
                .subagents()
                .get()
                .iter()
                .any(|node| node.subagent_id == focus)
        }
    };

    let subagents_body = move || {
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xl)
                .padding_step(SpacingStep::Xxxl, SpacingStep::Xl)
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
                    Text::new("子代理")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .color(SemanticColorRole::Text),
                ),
                widget(Stack::spacer()),
                status_badge(move || {
                    let count = tools.subagents().len();
                    Arc::from(format!("{count} 个子代理"))
                })
                .tone(StatusTone::Neutral)
                .compact(true),
            )),
            when(
                move || !has_visible_subagents(),
                move || {
                    let is_filtered = !shell.activity_focus_id().get().is_empty();
                    let base = empty_state(if is_filtered {
                        "未找到聚焦的子代理"
                    } else {
                        "暂无子代理记录"
                    })
                    .message(Some(Arc::from(if is_filtered {
                        "当前筛选条件未匹配到子代理，可点击下方按钮显示全部子代理。"
                    } else {
                        "当前会话中委派的子代理运行记录将显示在此处。"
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
                                        tab: WorkbenchTab::Subagents,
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
                .subagents()
                .keyed(|node| node.subagent_id.clone())
                .each(move |node| {
                    let subagent_id = node.subagent_id().get_untracked();
                    let title_id = subagent_id.clone();
                    let detail_id = subagent_id.clone();
                    let detail_id_label = subagent_id.clone();
                    let detail_target_id = subagent_id.clone();
                    let abort_id = subagent_id.clone();
                    let worktree_check_id = subagent_id.clone();
                    let worktree_btn_id = subagent_id.clone();
                    let expanded_match_id = subagent_id.clone();

                    let header_title = widget(
                        Text::new("")
                            .weight(TextWeight::Medium)
                            .color(SemanticColorRole::Text)
                            .truncating(),
                    )
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .value(move || subagent_display_label(store, &title_id));

                    let header_tools = heading_tools((
                        text(move || format!("{} 个事件", node.event_count().get()))
                            .foreground(Some(SemanticColorRole::Muted)),
                        status_badge(move || {
                            let status = node.status().get();
                            match status.as_str() {
                                "completed" => Arc::from("已完成"),
                                "failed" => Arc::from("失败"),
                                "running" => Arc::from("运行中"),
                                "queued" => Arc::from("排队中"),
                                "cancelled" => Arc::from("已取消"),
                                _ => Arc::from(status),
                            }
                        })
                        .tone(move || match node.status().get().as_str() {
                            "completed" => StatusTone::Success,
                            "failed" => StatusTone::Danger,
                            "running" | "queued" => StatusTone::Info,
                            "cancelled" => StatusTone::Warning,
                            _ => StatusTone::Neutral,
                        })
                        .compact(true),
                        bind_target(
                            widget(
                                Button::new("查看详情")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .label(move || {
                                if tools.expanded_subagent_id().get() == detail_id_label {
                                    String::from("收起详情")
                                } else {
                                    String::from("查看详情")
                                }
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::ToggleSubagentTranscript(detail_id.clone()),
                                ));
                            }),
                            target_ids::subagent_toggle_target_id(&detail_target_id),
                        ),
                        when(
                            move || matches!(node.status().get().as_str(), "running" | "queued"),
                            move || {
                                let abort_id = abort_id.clone();
                                let abort_target_id = abort_id.clone();
                                bind_target(
                                    widget(
                                        Button::new("中止")
                                            .kind(ButtonKind::Danger)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    CodingMsg::AbortSubagent(abort_id.clone()),
                                                ),
                                            );
                                        },
                                    ),
                                    target_ids::subagent_abort_target_id(&abort_target_id),
                                )
                            },
                        ),
                        when(
                            move || {
                                tools
                                    .subagent_worktree_ids()
                                    .get()
                                    .contains(&worktree_check_id)
                            },
                            move || {
                                let diff_id = worktree_btn_id.clone();
                                let merge_id = worktree_btn_id.clone();
                                let cleanup_id = worktree_btn_id.clone();
                                let diff_target_id = format!(
                                    "{}{}",
                                    target_ids::SUBAGENT_WORKTREE_DIFF_PREFIX,
                                    diff_id
                                );
                                let merge_target_id = format!(
                                    "{}{}",
                                    target_ids::SUBAGENT_WORKTREE_MERGE_PREFIX,
                                    merge_id
                                );
                                let cleanup_target_id = format!(
                                    "{}{}",
                                    target_ids::SUBAGENT_WORKTREE_CLEANUP_PREFIX,
                                    cleanup_id
                                );
                                widget(Stack::row(0.0).gap_step(SpacingStep::Xxs).wrap(true)).children((
                                    bind_target_dynamic(
                                        widget(
                                            Button::new("工作区变更")
                                                .kind(ButtonKind::Subtle)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    CodingMsg::InspectSubagentWorktreeDiff(
                                                        diff_id.clone(),
                                                    ),
                                                ),
                                            );
                                        }),
                                        diff_target_id,
                                    ),
                                    bind_target_dynamic(
                                        widget(
                                            Button::new("合并工作树")
                                                .kind(ButtonKind::Subtle)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::RequestConfirm(
                                                        PendingConfirmAction::MergeSubagentWorktree(
                                                            merge_id.clone(),
                                                        ),
                                                    ),
                                                ),
                                            );
                                        }),
                                        merge_target_id,
                                    ),
                                    bind_target_dynamic(
                                        widget(
                                            Button::new("清理工作树")
                                                .kind(ButtonKind::Subtle)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    ShellMsg::RequestConfirm(
                                                        PendingConfirmAction::CleanupSubagentWorktree(
                                                            cleanup_id.clone(),
                                                        ),
                                                    ),
                                                ),
                                            );
                                        }),
                                        cleanup_target_id,
                                    ),
                                ))
                            },
                        ),
                    ))
                    .inline()
                    .css(css! {
                        flex-wrap: wrap;
                    });

                    let card_header = heading_row(header_title, header_tools).css(css! {
                        flex-wrap: wrap;
                    });

                    let transcript_scroll = ScrollView::new(ScrollAxes::Vertical)
                        .label("子代理对话与执行记录")
                        .with_layout(|layout| {
                            layout.width = Some(LengthSpec::Fill);
                            layout.min_width = Some(LengthSpec::Px(0.0));
                            layout.theme.max_height = Some(
                                ThemeExpr::from(ThemeToken::Control(ControlSize::Large))
                                    .scaled(6.0),
                            );
                        });

                    let wt_diff_sub_id = subagent_id.clone();
                    let worktree_diff_panel = when(
                        move || tools.subagent_worktree_diff_id().get() == wt_diff_sub_id,
                        move || {
                            let files = tools.subagent_worktree_diff_files().get();
                            let title = tools.subagent_worktree_diff_title().get();
                            let truncated = tools.subagent_worktree_diff_truncated().get();
                            let is_split = shell.diff_split_layout().get();
                            let layout = if is_split {
                                DiffLayout::Split
                            } else {
                                DiffLayout::Unified
                            };
                            expansion_body(
                                space::MD,
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Sm)
                                        .min_width(LengthSpec::Px(0.0)),
                                )
                                .children((
                                    widget(
                                        Stack::bar(0.0)
                                            .gap_step(SpacingStep::Xs)
                                            .align(AlignSpec::Center),
                                    )
                                        .children((
                                            widget(
                                                Text::new(title)
                                                    .role(TypeRole::Hint)
                                                    .color(SemanticColorRole::Muted)
                                                    .truncating(),
                                            )
                                            .flex_grow(1.0)
                                            .flex_shrink(1.0),
                                            truncated.then(|| {
                                                status_badge("已截断")
                                                    .tone(StatusTone::Warning)
                                                    .compact(true)
                                            }),
                                            bind_target(
                                                widget(
                                                    IconButton::tool(
                                                        tabler::X,
                                                        "关闭工作区变更预览",
                                                    )
                                                    .kind(ButtonKind::Text),
                                                )
                                                .on_cx(|_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(DesktopMessage::from(
                                                        CodingMsg::CloseSubagentWorktreeDiff,
                                                    ));
                                                }),
                                                target_ids::SUBAGENT_WORKTREE_DIFF_CLOSE,
                                            ),
                                        )),
                                    if files.is_empty() {
                                        empty_state("暂无文本差异").compact(true).into_any()
                                    } else {
                                        widget(
                                            Stack::column(0.0)
                                                .gap_step(SpacingStep::Sm)
                                                .min_width(LengthSpec::Px(0.0)),
                                        )
                                        .children(
                                            files
                                                .into_iter()
                                                .map(|file| {
                                                    let hunks = map_diff_hunks(&file.hunks);
                                                    widget(Stack::column(0.0).gap_step(SpacingStep::Xxs))
                                                        .children((
                                                            widget(PathText::new(display_path(
                                                                &file.path, false,
                                                            ))),
                                                            widget(
                                                                DiffView::new(hunks)
                                                                    .review_actions(
                                                                        DiffReviewActions::None,
                                                                    )
                                                                    .layout(layout),
                                                            ),
                                                        ))
                                                })
                                                .collect::<Vec<_>>(),
                                        )
                                        .into_any()
                                    },
                                )),
                            )
                        },
                    );

                    widget(outlined_item_card(SpacingStep::Sm))
                        .visible(move || {
                            let focus = shell.activity_focus_id().get();
                            focus.is_empty() || focus == subagent_id
                        })
                        .children((
                            card_header,
                            text(node.summary()).foreground(Some(SemanticColorRole::Muted)),
                            worktree_diff_panel,
                            when(
                                move || tools.expanded_subagent_id().get() == expanded_match_id,
                                move || {
                                    expansion_body(
                                        space::MD,
                                        widget(transcript_scroll.clone()).children((
                                            when(
                                                move || {
                                                    tools.active_subagent_transcript().is_empty()
                                                },
                                                || {
                                                    text("暂无详细对话与执行记录")
                                                        .foreground(Some(SemanticColorRole::Muted))
                                                },
                                            ),
                                            tools
                                                .active_subagent_transcript()
                                                .keyed(|row| row.id.clone())
                                                .each(|row| {
                                                    let initial = row.content().get_untracked();
                                                    let mut last_source = initial.clone();
                                                    let mut md_style = NodeStyle::default();
                                                    {
                                                        let layout = md_style.layout_mut();
                                                        layout.width = Some(LengthSpec::Fill);
                                                        layout.min_width =
                                                            Some(LengthSpec::Px(0.0));
                                                    }
                                                    let md_view = widget(
                                                        NativeMarkdown::parse(&initial)
                                                            .style(md_style),
                                                    )
                                                    .bind(move |md| {
                                                        let next = row.content().get();
                                                        if next != last_source {
                                                            *md = NativeMarkdown::parse(&next)
                                                                .style(md.style.clone());
                                                            last_source = next;
                                                        }
                                                    });

                                                    widget(
                                                        Stack::column(0.0)
                                                            .gap_step(SpacingStep::Xxs)
                                                            .min_width(LengthSpec::Px(0.0)),
                                                    )
                                                    .children((
                                                        status_badge(move || {
                                                            Arc::<str>::from(
                                                                localize_transcript_role(
                                                                    &row.role().get(),
                                                                ),
                                                            )
                                                        })
                                                        .tone(
                                                            move || match localize_transcript_role(
                                                                &row.role().get(),
                                                            ) {
                                                                "用户" => StatusTone::Info,
                                                                "助手" => StatusTone::Success,
                                                                "系统" => StatusTone::Warning,
                                                                _ => StatusTone::Neutral,
                                                            },
                                                        )
                                                        .compact(true),
                                                        md_view,
                                                    ))
                                                })
                                                .container(widget(
                                                    Stack::column(0.0)
                                                        .gap_step(SpacingStep::Sm)
                                                        .min_width(LengthSpec::Px(0.0)),
                                                )),
                                        )),
                                    )
                                },
                            ),
                        ))
                })
                .container(widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )),
        ))
    };

    let trajectory_track = move || {
        let token_summary_card = widget(outlined_item_card(SpacingStep::Sm)).children((
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("词元与缓存分析")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .color(SemanticColorRole::Text),
                ),
                widget(Stack::spacer()),
                status_badge(move || {
                    Arc::from(format!("{} 个事件", conv.timeline_event_count().get()))
                })
                .tone(StatusTone::Info)
                .compact(true),
                status_badge(move || {
                    let rows = tools.trajectory().get();
                    let summary = compute_trajectory_token_summary(
                        &rows,
                        settings.total_tokens().get(),
                        settings.cache_read_tokens().get(),
                        settings.cache_creation_tokens().get(),
                    );
                    Arc::from(format!("{} 词元", summary.total_tokens))
                })
                .tone(StatusTone::Neutral)
                .compact(true),
                status_badge(move || {
                    Arc::from(format!("缓存 {}", settings.cache_hit_label().get()))
                })
                .tone(StatusTone::Success)
                .compact(true),
            )),
            widget(
                Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted),
            )
            .value(move || {
                let rows = tools.trajectory().get();
                let summary = compute_trajectory_token_summary(
                    &rows,
                    settings.total_tokens().get(),
                    settings.cache_read_tokens().get(),
                    settings.cache_creation_tokens().get(),
                );
                format_token_summary_line(&summary)
            }),
            when(
                move || {
                    let rows = tools.trajectory().get();
                    let summary = compute_trajectory_token_summary(
                        &rows,
                        settings.total_tokens().get(),
                        settings.cache_read_tokens().get(),
                        settings.cache_creation_tokens().get(),
                    );
                    summary.total_tokens > 0 || summary.cache_read_tokens > 0
                },
                move || {
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xxs)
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
                                widget(
                                    Text::new("缓存命中占比")
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted),
                                ),
                                widget(Stack::spacer()),
                                widget(
                                    Text::new("")
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Success),
                                )
                                .value(move || settings.cache_hit_label().get()),
                            )),
                            widget(LevelMeter::new(0.0).tone(StatusTone::Success)).bind(
                                move |meter| {
                                    let rows = tools.trajectory().get();
                                    let summary = compute_trajectory_token_summary(
                                        &rows,
                                        settings.total_tokens().get(),
                                        settings.cache_read_tokens().get(),
                                        settings.cache_creation_tokens().get(),
                                    );
                                    meter.value = summary.cache_hit_ratio;
                                },
                            ),
                        )),
                        when(
                            move || {
                                let rows = tools.trajectory().get();
                                let summary = compute_trajectory_token_summary(
                                    &rows,
                                    settings.total_tokens().get(),
                                    settings.cache_read_tokens().get(),
                                    settings.cache_creation_tokens().get(),
                                );
                                summary.input_tokens > 0 || summary.output_tokens > 0
                            },
                            move || {
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xxs)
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
                                        widget(
                                            Text::new("输入 / 输出占比")
                                                .role(TypeRole::Hint)
                                                .color(SemanticColorRole::Muted),
                                        ),
                                        widget(Stack::spacer()),
                                        widget(
                                            Text::new("")
                                                .role(TypeRole::Hint)
                                                .color(SemanticColorRole::Muted),
                                        )
                                        .value(move || {
                                            let rows = tools.trajectory().get();
                                            let summary = compute_trajectory_token_summary(
                                                &rows,
                                                settings.total_tokens().get(),
                                                settings.cache_read_tokens().get(),
                                                settings.cache_creation_tokens().get(),
                                            );
                                            let in_pct =
                                                (summary.input_share_ratio * 100.0).round() as u32;
                                            let out_pct = 100u32.saturating_sub(in_pct);
                                            format!("{in_pct}% / {out_pct}%")
                                        }),
                                    )),
                                    widget(LevelMeter::new(0.0).tone(StatusTone::Info)).bind(
                                        move |meter| {
                                            let rows = tools.trajectory().get();
                                            let summary = compute_trajectory_token_summary(
                                                &rows,
                                                settings.total_tokens().get(),
                                                settings.cache_read_tokens().get(),
                                                settings.cache_creation_tokens().get(),
                                            );
                                            meter.value = summary.input_share_ratio;
                                        },
                                    ),
                                ))
                            },
                        ),
                    ))
                },
            ),
        ));

        let grouped_list = dynamic(
            move || tools.trajectory().get(),
            move |rows| {
                if rows.is_empty() {
                    return empty_state("暂无执行轨迹事件")
                        .message(Some(Arc::from(
                            "当前任务执行过程中的模型与工具事件将记录在此处。",
                        )))
                        .compact(true)
                        .into_any();
                }

                let groups = group_trajectory_by_turn(rows);
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Lg)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .with(move |groups_col| {
                    for group in groups {
                        let group_duration_label = format_duration_compact(group.duration_ms);
                        let group_header = widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .wrap(true)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new(group.label)
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Text),
                            ),
                            widget(Stack::spacer()),
                            status_badge(Arc::<str>::from(format!("{} 步", group.event_count)))
                                .tone(StatusTone::Neutral)
                                .compact(true),
                            (!group_duration_label.is_empty()).then(|| {
                                status_badge(Arc::<str>::from(group_duration_label))
                                    .tone(StatusTone::Info)
                                    .compact(true)
                            }),
                            (group.total_tokens > 0).then(|| {
                                status_badge(Arc::<str>::from(format!(
                                    "{} 词元",
                                    group.total_tokens
                                )))
                                .tone(StatusTone::Neutral)
                                .compact(true)
                            }),
                        ));

                        let group_steps = widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xs)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .with(move |steps_col| {
                            for row in group.rows {
                                let seq = row.sequence;
                                let source_kind = row.source_kind.clone();
                                let summary_text = row.summary.clone();
                                let detail_summary = row.summary.clone();
                                let timestamp_label = row.timestamp_label.clone();
                                let step_duration_label = row.step_duration_label.clone();
                                let duration_ratio_bp = row.duration_ratio_bp;
                                let start_offset_bp = row.start_offset_bp;
                                let span_width_bp = row.span_width_bp;
                                let total_span_ms = row.total_span_ms;
                                let prov_provider = row.provenance_provider_id.clone();
                                let prov_kind = row.provenance_source_kind.clone();
                                let prov_id = row.provenance_source_id.clone();
                                let prov_version = row.provenance_source_version.clone();
                                let usage_label = row.usage_label.clone();
                                let call_id = row.call_id.clone();
                                let subagent_id = row.subagent_id.clone();
                                let turn_id = row.turn_id.clone();
                                let event_id = row.event_id.clone();
                                let detail_timing = format_step_timing_detail(
                                    &timestamp_label,
                                    &step_duration_label,
                                );
                                let provenance_detail = format_provenance_detail(
                                    &prov_provider,
                                    &prov_kind,
                                    &prov_id,
                                    &prov_version,
                                );

                                let mut traj_card = outlined_item_card(SpacingStep::Xs);
                                traj_card.style = traj_card
                                    .style
                                    .clone()
                                    .padding_step(SpacingStep::Lg, SpacingStep::Xs);

                                let step_tone = if duration_ratio_bp >= SLOW_STEP_RATIO_BP {
                                    StatusTone::Warning
                                } else {
                                    StatusTone::Info
                                };
                                let span_color_role = if duration_ratio_bp >= SLOW_STEP_RATIO_BP {
                                    SemanticColorRole::Warning
                                } else {
                                    SemanticColorRole::Accent
                                };
                                let gantt_bar = (span_width_bp > 0 || duration_ratio_bp > 0).then(|| {
                                    let active_bp = if span_width_bp > 0 {
                                        span_width_bp
                                    } else {
                                        duration_ratio_bp
                                    };
                                    let lead_bp = if span_width_bp > 0 {
                                        start_offset_bp
                                    } else {
                                        0
                                    };
                                    let tail_bp = 10_000_u16
                                        .saturating_sub(lead_bp)
                                        .saturating_sub(active_bp);
                                    let total_label = if total_span_ms > 0 {
                                        format!(
                                            "{} / {}",
                                            if timestamp_label.is_empty() {
                                                "+0ms"
                                            } else {
                                                timestamp_label.as_str()
                                            },
                                            format_duration_compact(total_span_ms)
                                        )
                                    } else {
                                        timestamp_label.clone()
                                    };
                                    let track = Stack::row(0.0)
                                        .width(LengthSpec::Fill)
                                        .surface(SemanticColorRole::Subtle)
                                        .radius(RadiusTier::Sm)
                                        .with_layout(|layout| {
                                            layout.theme.min_height = Some(ThemeExpr::from(
                                                ThemeToken::Space(SpacingStep::Sm),
                                            ));
                                        });
                                    let fill = Stack::row(0.0)
                                        .surface(span_color_role)
                                        .radius(RadiusTier::Sm)
                                        .grow(active_bp as f32)
                                        .with_layout(|layout| {
                                            layout.theme.min_height = Some(ThemeExpr::from(
                                                ThemeToken::Space(SpacingStep::Sm),
                                            ));
                                        });
                                    widget(
                                        Stack::bar(0.0)
                                            .gap_step(SpacingStep::Xs)
                                            .align(AlignSpec::Center),
                                    )
                                    .children((
                                        widget(track).flex_grow(1.0).flex_shrink(1.0).children((
                                            (lead_bp > 0).then(|| {
                                                widget(Stack::row(0.0).grow(lead_bp as f32))
                                            }),
                                            widget(fill),
                                            (tail_bp > 0).then(|| {
                                                widget(Stack::row(0.0).grow(tail_bp as f32))
                                            }),
                                        )),
                                        (!total_label.is_empty()).then(|| {
                                            widget(
                                                Text::new(total_label)
                                                    .role(TypeRole::Hint)
                                                    .color(SemanticColorRole::Muted),
                                            )
                                        }),
                                    ))
                                });

                                steps_col.add(
                                    widget(traj_card).children((
                                        widget(
                                            Stack::bar(0.0)
                                                .gap_step(SpacingStep::Xs)
                                                .wrap(true)
                                                .align(AlignSpec::Center)
                                                .min_width(LengthSpec::Px(0.0)),
                                        )
                                        .children((
                                            status_badge(Arc::<str>::from(format!("#{seq}")))
                                                .tone(StatusTone::Neutral)
                                                .compact(true),
                                            status_badge(Arc::<str>::from(localize_source_kind(
                                                &source_kind,
                                            )))
                                            .tone(trajectory_kind_tone(&source_kind))
                                            .compact(true),
                                            (!prov_kind.is_empty()).then(|| {
                                                status_badge(Arc::<str>::from(format!(
                                                    "上下文：{prov_kind}"
                                                )))
                                                .tone(StatusTone::Info)
                                                .compact(true)
                                            }),
                                            (!timestamp_label.is_empty()).then(|| {
                                                status_badge(Arc::<str>::from(timestamp_label))
                                                    .tone(StatusTone::Neutral)
                                                    .compact(true)
                                            }),
                                            (!step_duration_label.is_empty()).then(|| {
                                                status_badge(Arc::<str>::from(step_duration_label))
                                                    .tone(step_tone)
                                                    .compact(true)
                                            }),
                                            widget(
                                                Text::new(summary_text)
                                                    .color(SemanticColorRole::Text)
                                                    .truncating(),
                                            )
                                            .flex_shrink(1.0)
                                            .min_width(LengthSpec::Px(0.0)),
                                            widget(Stack::spacer()),
                                            widget(
                                                Button::new("详情")
                                                    .kind(ButtonKind::Text)
                                                    .size(ControlSize::Small),
                                            )
                                            .label(move || {
                                                if expanded_trajectory_seqs.get().contains(&seq) {
                                                    String::from("收起")
                                                } else {
                                                    String::from("详情")
                                                }
                                            })
                                            .on_cx(
                                                move |_, _: &Activate, _| {
                                                    expanded_trajectory_seqs.update(|set| {
                                                        if !set.remove(&seq) {
                                                            set.insert(seq);
                                                        }
                                                    });
                                                },
                                            ),
                                        )),
                                        gantt_bar,
                                        when(
                                            move || expanded_trajectory_seqs.get().contains(&seq),
                                            move || {
                                                let detail_summary = detail_summary.clone();
                                                let detail_timing = detail_timing.clone();
                                                let provenance_detail = provenance_detail.clone();
                                                let usage_label = usage_label.clone();
                                                let call_id = call_id.clone();
                                                let subagent_id = subagent_id.clone();
                                                let turn_id = turn_id.clone();
                                                let event_id = event_id.clone();
                                                expansion_body(
                                                    space::SM,
                                                    widget(
                                                        Stack::column(0.0)
                                                            .gap_step(SpacingStep::Xxs)
                                                            .min_width(LengthSpec::Px(0.0)),
                                                    )
                                                    .children((
                                                        text(detail_summary).foreground(Some(
                                                            SemanticColorRole::Text,
                                                        )),
                                                        (!detail_timing.is_empty()).then(|| {
                                                            text(detail_timing).foreground(Some(
                                                                SemanticColorRole::Muted,
                                                            ))
                                                        }),
                                                        (!provenance_detail.is_empty()).then(|| {
                                                            text(provenance_detail).foreground(Some(
                                                                SemanticColorRole::Accent,
                                                            ))
                                                        }),
                                                        (!usage_label.is_empty()).then(|| {
                                                            text(format!("词元用量：{usage_label}"))
                                                                .foreground(Some(
                                                                    SemanticColorRole::Muted,
                                                                ))
                                                        }),
                                                        (!call_id.is_empty()).then(|| {
                                                            text(format!("调用标识：{call_id}"))
                                                                .foreground(Some(
                                                                    SemanticColorRole::Muted,
                                                                ))
                                                        }),
                                                        (!subagent_id.is_empty()).then(|| {
                                                            text(format!("子代理：{subagent_id}"))
                                                                .foreground(Some(
                                                                    SemanticColorRole::Muted,
                                                                ))
                                                        }),
                                                        (!turn_id.is_empty()).then(|| {
                                                            text(format!("回合标识：{turn_id}"))
                                                                .foreground(Some(
                                                                    SemanticColorRole::Muted,
                                                                ))
                                                        }),
                                                        (!event_id.is_empty()).then(|| {
                                                            text(format!("事件标识：{event_id}"))
                                                                .foreground(Some(
                                                                    SemanticColorRole::Muted,
                                                                ))
                                                        }),
                                                    )),
                                                )
                                            },
                                        ),
                                    )),
                                );
                            }
                        });

                        groups_col.add(
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((group_header, group_steps)),
                        );
                    }
                })
                .into_any()
            },
        );

        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xl)
                .padding_step(SpacingStep::Xxxl, SpacingStep::Xl)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((token_summary_card, grouped_list))
    };

    let content = dynamic(
        move || tools.subagents_subtab().get() == "trajectory",
        move |is_trajectory| {
            if *is_trajectory {
                widget(vertical_fill_scroll("执行轨迹"))
                    .children(trajectory_track())
                    .into_any()
            } else {
                widget(vertical_fill_scroll("子代理列表"))
                    .children(subagents_body())
                    .into_any()
            }
        },
    )
    .grow();

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        subtab_bar,
        divider(),
        focus_banner,
        content,
    ))
}

fn subagent_display_label(store: Store<WorkbenchStore>, subagent_id: &str) -> String {
    if let Some(role) = store
        .tools()
        .subagent_roles()
        .with(|roles| roles.get(subagent_id).cloned())
        && !role.trim().is_empty()
    {
        return role;
    }
    let found = store.tools().subagents().with(|rows| {
        rows.iter()
            .position(|r| r.subagent_id == subagent_id)
            .map(|i| {
                extract_subagent_role_from_summary(&rows[i].summary)
                    .unwrap_or_else(|| format!("子代理 #{}", i + 1))
            })
    });
    found.unwrap_or_else(|| String::from("子代理任务"))
}

fn localize_transcript_role(role: &str) -> &'static str {
    match role.trim().to_ascii_lowercase().as_str() {
        "user" | "用户" => "用户",
        "assistant" | "model" | "助手" => "助手",
        "tool" | "工具" => "工具",
        "system" | "系统" => "系统",
        "reasoning" | "thinking" | "思考" => "思考",
        _ => "消息",
    }
}

fn trajectory_kind_tone(kind: &str) -> StatusTone {
    match kind.trim().to_ascii_lowercase().as_str() {
        "error" | "failed" => StatusTone::Danger,
        "permission" | "approval" => StatusTone::Warning,
        "model" | "llm" | "assistant" => StatusTone::Success,
        "tool" | "tool_call" | "tool_result" | "subagent" => StatusTone::Info,
        _ => StatusTone::Neutral,
    }
}

fn localize_source_kind(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "model" | "llm" | "assistant" => "模型",
        "tool" | "tool_call" | "tool_result" => "工具",
        "user" => "用户",
        "system" => "系统",
        "subagent" => "子代理",
        "permission" | "approval" => "审批",
        "turn" => "回合",
        "session" => "会话",
        "error" => "错误",
        _ => "事件",
    }
}

#[derive(Clone, Debug, PartialEq)]
struct TrajectoryTokenSummary {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    total_tokens: u64,
    total_span_ms: u64,
    cache_hit_ratio: f32,
    input_share_ratio: f32,
}

fn compute_trajectory_token_summary(
    rows: &[TrajectoryRow],
    settings_total: u64,
    settings_cache_read: u64,
    settings_cache_creation: u64,
) -> TrajectoryTokenSummary {
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut row_cache_read = 0u64;
    let mut row_total = 0u64;
    let mut total_span_ms = 0u64;
    let mut backend_cache_bp: Option<u16> = None;

    for row in rows {
        input_tokens = input_tokens.saturating_add(row.input_tokens);
        output_tokens = output_tokens.saturating_add(row.output_tokens);
        row_cache_read = row_cache_read.saturating_add(row.cache_read_tokens);
        row_total = row_total.saturating_add(row.total_tokens);
        total_span_ms = total_span_ms.max(row.offset_ms).max(row.total_span_ms);
        if backend_cache_bp.is_none() {
            backend_cache_bp = row.backend_cache_hit_bp;
        }
    }

    let cache_read_tokens = settings_cache_read.max(row_cache_read);
    let total_tokens = settings_total.max(row_total);
    let cache_denom = input_tokens
        .saturating_add(cache_read_tokens)
        .max(total_tokens);
    let cache_hit_ratio = if let Some(bp) = backend_cache_bp {
        (bp as f32 / 10_000.0).clamp(0.0, 1.0)
    } else if cache_denom > 0 {
        (cache_read_tokens as f32 / cache_denom as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let io_denom = input_tokens.saturating_add(output_tokens);
    let input_share_ratio = if io_denom > 0 {
        (input_tokens as f32 / io_denom as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    TrajectoryTokenSummary {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens: settings_cache_creation,
        total_tokens,
        total_span_ms,
        cache_hit_ratio,
        input_share_ratio,
    }
}

fn format_token_summary_line(summary: &TrajectoryTokenSummary) -> String {
    let mut parts = Vec::new();
    if summary.input_tokens > 0 || summary.output_tokens > 0 {
        parts.push(format!("输入 {}", summary.input_tokens));
        parts.push(format!("输出 {}", summary.output_tokens));
    }
    if summary.cache_read_tokens > 0 {
        parts.push(format!("缓存读取 {}", summary.cache_read_tokens));
    }
    if summary.cache_creation_tokens > 0 {
        parts.push(format!("缓存写入 {}", summary.cache_creation_tokens));
    }
    if summary.total_span_ms > 0 {
        parts.push(format!(
            "总耗时 {}",
            format_duration_compact(summary.total_span_ms)
        ));
    }
    if parts.is_empty() {
        String::from("暂无词元与耗时统计，执行任务后将自动汇总。")
    } else {
        parts.join(" · ")
    }
}

fn format_step_timing_detail(offset_label: &str, duration_label: &str) -> String {
    match (offset_label.is_empty(), duration_label.is_empty()) {
        (false, false) => format!("时间线偏移：{offset_label} · 步骤耗时：{duration_label}"),
        (false, true) => format!("时间线偏移：{offset_label}"),
        (true, false) => format!("步骤耗时：{duration_label}"),
        (true, true) => String::new(),
    }
}

fn format_provenance_detail(
    provider_id: &str,
    source_kind: &str,
    source_id: &str,
    source_version: &str,
) -> String {
    let mut parts = Vec::new();
    if !provider_id.is_empty() {
        parts.push(provider_id.to_owned());
    }
    if !source_kind.is_empty() {
        parts.push(source_kind.to_owned());
    }
    if !source_id.is_empty() {
        parts.push(source_id.to_owned());
    }
    if !source_version.is_empty() {
        parts.push(format!("v{source_version}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("上下文来源：{}", parts.join(" · "))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrajectoryTurnGroup {
    label: String,
    event_count: usize,
    duration_ms: u64,
    total_tokens: u64,
    rows: Vec<TrajectoryRow>,
}

fn group_trajectory_by_turn(rows: &[TrajectoryRow]) -> Vec<TrajectoryTurnGroup> {
    let mut groups: Vec<(String, Vec<TrajectoryRow>)> = Vec::new();
    for row in rows {
        let key = row.turn_id.trim().to_owned();
        if let Some((_, list)) = groups.iter_mut().find(|(existing, _)| *existing == key) {
            list.push(row.clone());
        } else {
            groups.push((key, vec![row.clone()]));
        }
    }

    let mut turn_counter = 0usize;
    groups
        .into_iter()
        .map(|(turn_id, group_rows)| {
            let label = if turn_id.is_empty() {
                if turn_counter == 0 {
                    String::from("会话初始化")
                } else {
                    String::from("会话事件")
                }
            } else {
                turn_counter += 1;
                format!("回合 #{turn_counter}")
            };
            let event_count = group_rows.len();
            let duration_ms = group_rows
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.step_duration_ms));
            let total_tokens = group_rows
                .iter()
                .fold(0u64, |acc, r| acc.saturating_add(r.total_tokens));
            TrajectoryTurnGroup {
                label,
                event_count,
                duration_ms,
                total_tokens,
                rows: group_rows,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row(
        seq: u64,
        turn_id: &str,
        step_ms: u64,
        offset_ms: u64,
        tokens: u64,
    ) -> TrajectoryRow {
        TrajectoryRow {
            sequence: seq,
            source_kind: String::from("tool"),
            summary: format!("step {seq}"),
            timestamp_label: format!("+{offset_ms}ms"),
            offset_ms,
            step_duration_ms: step_ms,
            step_duration_label: format_duration_compact(step_ms),
            duration_ratio_bp: if step_ms > 0 { 5_000 } else { 0 },
            start_offset_bp: 0,
            span_width_bp: if step_ms > 0 { 2_500 } else { 0 },
            total_span_ms: 2250,
            provenance_provider_id: String::new(),
            provenance_source_kind: String::new(),
            provenance_source_id: String::new(),
            provenance_source_version: String::new(),
            backend_cache_hit_bp: None,
            turn_id: turn_id.to_owned(),
            call_id: String::new(),
            subagent_id: String::new(),
            event_id: String::new(),
            usage_label: String::new(),
            input_tokens: tokens / 2,
            output_tokens: tokens - tokens / 2,
            cache_read_tokens: 0,
            total_tokens: tokens,
        }
    }

    #[test]
    fn trajectory_groups_by_turn_and_aggregates_duration_and_tokens() {
        let rows = vec![
            sample_row(1, "", 0, 0, 0),
            sample_row(2, "turn-a", 400, 400, 120),
            sample_row(3, "turn-a", 1600, 2000, 80),
            sample_row(4, "turn-b", 250, 2250, 300),
        ];
        let groups = group_trajectory_by_turn(&rows);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].label, "会话初始化");
        assert_eq!(groups[0].event_count, 1);
        assert_eq!(groups[1].label, "回合 #1");
        assert_eq!(groups[1].event_count, 2);
        assert_eq!(groups[1].duration_ms, 2000);
        assert_eq!(groups[1].total_tokens, 200);
        assert_eq!(groups[2].label, "回合 #2");
        assert_eq!(groups[2].duration_ms, 250);
        assert_eq!(groups[2].total_tokens, 300);

        let summary = compute_trajectory_token_summary(&rows, 500, 100, 50);
        assert_eq!(summary.input_tokens, 250);
        assert_eq!(summary.output_tokens, 250);
        assert_eq!(summary.total_tokens, 500);
        assert_eq!(summary.total_span_ms, 2250);
        assert!(summary.cache_hit_ratio > 0.0);
        assert!((summary.input_share_ratio - 0.5).abs() < 0.01);
    }
}
