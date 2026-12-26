mod trajectory;

use std::collections::HashSet;
use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, computed, css, divider, dynamic, empty_state,
    expansion_body, heading_row, heading_tools, inline_expansion, scroll_foot_fade,
    segmented_option, signal, status_badge, text, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, DiffLayout,
    DiffReviewActions, DiffView, IconButton, LengthSpec, LevelMeter, NativeMarkdown, NodeStyle,
    PathText, PopoverAlignment, PopoverPlacement, PositionSpec, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::{RadiusTier, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole, space};

use crate::messages::{CodingMsg, DesktopMessage, PendingConfirmAction, ShellMsg};
use crate::panels::diff_view::map_diff_hunks;
use crate::panels::{
    PANEL_INSET_X, centered_empty_slot, nowrap_text, panel_toolbar, single_line_segmented,
    surface_item_card,
};
use crate::store::{
    ConversationStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields,
    SubagentRowStoreFields, SubagentTranscriptRowStoreFields, SubagentsStoreStoreFields,
    TimelineStoreStoreFields, ToolsStoreStoreFields, TrajectoryRow, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, extract_subagent_role_from_summary,
    format_duration_compact,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

pub(super) const SLOW_STEP_RATIO_BP: u16 = 6_500;

pub fn build_subagents_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let expanded_trajectory_seqs = signal(HashSet::<u64>::new());
    let subtab_bar = widget(panel_toolbar("子代理与轨迹工具栏")).children((
        single_line_segmented("子代理与轨迹视图").children((
            bind_target(
                segmented_option("子代理")
                    .selected(move || tools.subagents().subagents_subtab().get() != "trajectory")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SetSubagentsSubtab("subagents"),
                        ));
                    }),
                target_ids::SUBAGENTS_SUBTAB_LIST,
            ),
            bind_target(
                segmented_option("执行轨迹")
                    .selected(move || tools.subagents().subagents_subtab().get() == "trajectory")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SetSubagentsSubtab("trajectory"),
                        ));
                    }),
                target_ids::SUBAGENTS_SUBTAB_TRAJECTORY,
            ),
        )),
        widget(Stack::spacer()),
        when(
            move || tools.subagents().subagents_subtab().get() == "trajectory",
            move || {
                bind_target(
                    widget(
                        Button::new("导出执行记录")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || shell.active_conversation_id().get().is_empty())
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::ExportTrajectoryJsonl,
                        ));
                    }),
                    target_ids::SUBAGENTS_EXPORT,
                )
            },
        ),
        bind_target(
            widget(IconButton::tool(tabler::REFRESH, "刷新"))
                .disabled(move || shell.active_project_id().get().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::RefreshSubagents));
                }),
            target_ids::SUBAGENTS_REFRESH,
        ),
    ));

    let focus_banner = callout(tabler::FILTER, StatusTone::Info, move || {
        if tools.subagents().subagents_subtab().get() == "trajectory" {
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
            !tools.subagents().subagents().is_empty()
        } else {
            tools
                .subagents()
                .subagents()
                .get()
                .iter()
                .any(|node| node.subagent_id == focus)
        }
    };

    let build_empty_subagents_state = move || {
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
    };

    let subagents_body = move || {
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xl)
                .padding_step(PANEL_INSET_X, SpacingStep::Xl)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            when(has_visible_subagents, move || {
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
                            .color(SemanticColorRole::Text)
                            .nowrap(true),
                    )
                    .flex_shrink(0.0),
                    widget(Stack::spacer()),
                    status_badge(move || {
                        let count = tools.subagents().subagents().len();
                        Arc::from(format!("{count} 个子代理"))
                    })
                    .tone(StatusTone::Neutral)
                    .compact(true),
                ))
            }),
            when(
                move || !has_visible_subagents(),
                build_empty_subagents_state,
            ),
            tools
                .subagents()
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
                        nowrap_text(move || format!("{} 个事件", node.event_count().get()))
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
                                if tools.subagents().expanded_subagent_id().get() == detail_id_label
                                {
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
                                    .subagents()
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
                                widget(
                                    ActionMenu::new()
                                        .trigger_icon(tabler::DOTS, "工作树操作")
                                        .bare_trigger(true)
                                        .compact_trigger(true)
                                        .placement(PopoverPlacement::Bottom)
                                        .alignment(PopoverAlignment::End),
                                )
                                .children((
                                    bind_target_dynamic(
                                        widget(
                                            ActionMenuItem::new("查看工作区变更")
                                                .leading(tabler::FILE_DIFF),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(DesktopMessage::from(
                                                    CodingMsg::InspectSubagentWorktreeDiff(
                                                        diff_id.clone(),
                                                    ),
                                                ));
                                            },
                                        ),
                                        diff_target_id,
                                    ),
                                    bind_target_dynamic(
                                        widget(
                                            ActionMenuItem::new("合并工作树")
                                                .leading(tabler::GIT_BRANCH),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(DesktopMessage::from(
                                                    ShellMsg::RequestConfirm(
                                                        PendingConfirmAction::MergeSubagentWorktree(
                                                            merge_id.clone(),
                                                        ),
                                                    ),
                                                ));
                                            },
                                        ),
                                        merge_target_id,
                                    ),
                                    bind_target_dynamic(
                                        widget(
                                            ActionMenuItem::new("清理工作树")
                                                .leading(tabler::TRASH),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(DesktopMessage::from(
                                                ShellMsg::RequestConfirm(
                                                    PendingConfirmAction::CleanupSubagentWorktree(
                                                        cleanup_id.clone(),
                                                    ),
                                                ),
                                            ));
                                            },
                                        ),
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
                        move || {
                            tools.subagents().subagent_worktree_diff_id().get() == wt_diff_sub_id
                        },
                        move || {
                            let files = tools.subagents().subagent_worktree_diff_files().get();
                            let title = tools.subagents().subagent_worktree_diff_title().get();
                            let truncated =
                                tools.subagents().subagent_worktree_diff_truncated().get();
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
                                                IconButton::tool(tabler::X, "关闭工作区变更预览")
                                                    .kind(ButtonKind::Text),
                                            )
                                            .on_cx(
                                                |_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(DesktopMessage::from(
                                                        CodingMsg::CloseSubagentWorktreeDiff,
                                                    ));
                                                },
                                            ),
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
                                                    widget(
                                                        Stack::column(0.0)
                                                            .gap_step(SpacingStep::Xxs),
                                                    )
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

                    widget(surface_item_card(SpacingStep::Sm))
                        .visible(move || {
                            let focus = shell.activity_focus_id().get();
                            focus.is_empty() || focus == subagent_id
                        })
                        .children((
                            card_header,
                            text(node.summary()).foreground(Some(SemanticColorRole::Muted)),
                            worktree_diff_panel,
                            when(
                                move || {
                                    tools.subagents().expanded_subagent_id().get()
                                        == expanded_match_id
                                },
                                move || {
                                    expansion_body(
                                        space::MD,
                                        widget(transcript_scroll.clone()).children((
                                            when(
                                                move || {
                                                    tools
                                                        .subagents()
                                                        .active_subagent_transcript()
                                                        .is_empty()
                                                },
                                                || {
                                                    text("暂无详细对话与执行记录")
                                                        .foreground(Some(SemanticColorRole::Muted))
                                                },
                                            ),
                                            tools
                                                .subagents()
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

    let scroll_gutter = ThemeToken::Space(SpacingStep::Xxxl);
    let content = dynamic(
        move || {
            (
                tools.subagents().subagents_subtab().get() == "trajectory",
                has_visible_subagents(),
            )
        },
        move |&(is_trajectory, has_subagents)| {
            if !is_trajectory && !has_subagents {
                return widget(centered_empty_slot())
                    .children(build_empty_subagents_state())
                    .into_any();
            }
            let (label, inner): (&'static str, _) = if is_trajectory {
                (
                    "执行轨迹",
                    trajectory::build_trajectory_track(store, expanded_trajectory_seqs).into_any(),
                )
            } else {
                ("子代理列表", subagents_body().into_any())
            };
            widget(
                Stack::fill_column(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.position = PositionSpec::Relative;
                    }),
            )
            .children((
                widget(ScrollView::fill_gutter(ScrollAxes::Vertical, scroll_gutter).label(label))
                    .children(inner),
                scroll_foot_fade(space::XXXL, SemanticColorRole::Raised)
                    .clear_of_theme(scroll_gutter),
            ))
            .into_any()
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

pub(super) fn subagent_display_label(store: Store<WorkbenchStore>, subagent_id: &str) -> String {
    let labels = store.tools().subagents().subagent_labels();
    let label_of = |role: String| {
        let label = labels.with(|labels| labels.get(&role.to_ascii_lowercase()).cloned());
        label.unwrap_or(role)
    };
    if let Some(role) = store
        .tools()
        .subagents()
        .subagent_roles()
        .with(|roles| roles.get(subagent_id).cloned())
        && !role.trim().is_empty()
    {
        return label_of(role);
    }
    let found = store.tools().subagents().subagents().with(|rows| {
        rows.iter()
            .position(|r| r.subagent_id == subagent_id)
            .map(|i| {
                extract_subagent_role_from_summary(&rows[i].summary)
                    .map(label_of)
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
