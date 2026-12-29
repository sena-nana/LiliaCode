mod trajectory;

use std::collections::HashSet;
use std::sync::Arc;

use lilia_contracts::SubagentEndCause;
use lilia_harness::SubagentStepState;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    AnyView, IntoView, Store, StoreList, StorePath, callout, computed, divider, dynamic,
    empty_state, expansion_body, heading_row, heading_tools, icon, inline_expansion,
    scroll_foot_fade, segmented_option, signal, status_badge, text, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, DiffLayout,
    DiffReviewActions, DiffView, IconButton, JustifySpec, LengthSpec, LevelMeter, NativeMarkdown,
    NodeStyle, PathText, PopoverAlignment, PopoverPlacement, PositionSpec, ScrollAxes, ScrollView,
    SegmentedOptionChosen, SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::{
    RadiusTier, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole, space,
};

use crate::messages::{CodingMsg, DesktopMessage, PendingConfirmAction, ShellMsg};
use crate::panels::diff_view::map_diff_hunks;
use crate::panels::project_command::wrapped;
use crate::panels::settings::{
    danger_small_button, ghost_small_button, primary_small_button, subtle_small_button,
};
use crate::panels::{
    PANEL_INSET_X, centered_empty_slot, needs_project, nowrap_text, panel_toolbar, reason_when,
    scrolled_tabs, single_line_segmented, surface_item_card, truncating_text,
};
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, SettingsStoreStoreFields,
    ShellStoreStoreFields, SubagentRow, SubagentRowStoreFields, SubagentTranscriptRow,
    SubagentTranscriptRowStoreFields, SubagentsStoreStoreFields, TimelineStoreStoreFields,
    ToolsStoreStoreFields, TrajectoryRow, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    format_duration_compact,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

pub(super) const SLOW_STEP_RATIO_BP: u16 = 6_500;

pub fn build_subagents_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let expanded_trajectory_seqs = signal(HashSet::<u64>::new());
    let subtab_bar = widget(panel_toolbar("子代理与轨迹工具栏")).children((
        scrolled_tabs(
            "子代理与轨迹视图",
            move || tools.subagents().subagents_subtab().get(),
            single_line_segmented("子代理与轨迹视图").children((
                bind_target(
                    segmented_option("子代理")
                        .selected(move || {
                            tools.subagents().subagents_subtab().get() != "trajectory"
                        })
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::SetSubagentsSubtab("subagents"),
                            ));
                        }),
                    target_ids::SUBAGENTS_SUBTAB_LIST,
                ),
                bind_target(
                    segmented_option("执行轨迹")
                        .selected(move || {
                            tools.subagents().subagents_subtab().get() == "trajectory"
                        })
                        .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::SetSubagentsSubtab("trajectory"),
                            ));
                        }),
                    target_ids::SUBAGENTS_SUBTAB_TRAJECTORY,
                ),
            )),
        ),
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
                    .disabled_reason(move || {
                        let is_new = shell.active_conversation_id().get().is_empty();
                        reason_when(is_new, "这个对话还没有执行记录")
                    })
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
                .disabled_reason(move || needs_project(store))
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
                    let worktree_id = subagent_id.clone();
                    let expanded_id = subagent_id.clone();
                    let asked_id = subagent_id.clone();

                    let title =
                        heading_row(
                            widget(Text::new("").weight(TextWeight::Medium).truncating())
                                .flex_shrink(1.0)
                                .min_width(LengthSpec::Px(0.0))
                                .value(move || node.name().get()),
                            heading_tools((
                                status_badge(move || Arc::from(status_label(&node.get())))
                                    .tone(move || status_tone(&node.get()))
                                    .compact(true),
                                when(
                                    move || node.overview().with(|overview| overview.has_worktree),
                                    move || {
                                        let diff_id = worktree_id.clone();
                                        let merge_id = worktree_id.clone();
                                        let cleanup_id = worktree_id.clone();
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
                                                .on_cx(move |_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(DesktopMessage::from(
                                                        CodingMsg::InspectSubagentWorktreeDiff(
                                                            diff_id.clone(),
                                                        ),
                                                    ));
                                                }),
                                                diff_target_id,
                                            ),
                                            bind_target_dynamic(
                                                widget(
                                                    ActionMenuItem::new("合并工作树")
                                                        .leading(tabler::GIT_BRANCH),
                                                )
                                                .on_cx(move |_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(DesktopMessage::from(
                                                    ShellMsg::RequestConfirm(
                                                        PendingConfirmAction::MergeSubagentWorktree(
                                                            merge_id.clone(),
                                                        ),
                                                    ),
                                                ));
                                                }),
                                                merge_target_id,
                                            ),
                                            bind_target_dynamic(
                                                widget(
                                                    ActionMenuItem::new("清理工作树")
                                                        .leading(tabler::TRASH),
                                                )
                                                .on_cx(move |_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(DesktopMessage::from(
                                                ShellMsg::RequestConfirm(
                                                    PendingConfirmAction::CleanupSubagentWorktree(
                                                        cleanup_id.clone(),
                                                    ),
                                                ),
                                            ));
                                                }),
                                                cleanup_target_id,
                                            ),
                                        ))
                                    },
                                ),
                            ))
                            .inline(),
                        );
                    let progress = widget(
                        Text::new("")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted),
                    )
                    .value(move || node.with(SubagentRow::progress_line))
                    .visible(move || node.with(|row| !row.progress_line().is_empty()));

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

                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .visible(move || {
                        let focus = shell.activity_focus_id().get();
                        focus.is_empty() || focus == subagent_id
                    })
                    .children((
                        when(
                            move || {
                                let is_filtered = !shell.activity_focus_id().get().is_empty();
                                let id = node.subagent_id().get_untracked();
                                let rows = tools.subagents().subagents();
                                !is_filtered
                                    && rows.with(|rows| {
                                        rows.first().is_some_and(|row| row.subagent_id != id)
                                    })
                            },
                            divider,
                        ),
                        title,
                        progress,
                        row_foot(store, node),
                        when(
                            move || {
                                let asked = tools.subagents().continuing_subagent_id().get();
                                asked == asked_id && node.with(SubagentRow::can_continue)
                            },
                            move || continue_question(store, node.subagent_id().get_untracked()),
                        ),
                        worktree_diff_panel,
                        when(
                            move || tools.subagents().expanded_subagent_id().get() == expanded_id,
                            move || details(store, node),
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
    let rows = store.tools().subagents().subagents();
    let name = rows.with(|rows| {
        let mut rows = rows.iter();
        let row = rows.find(|row| row.subagent_id == subagent_id);
        row.map(|row| row.name.clone())
    });
    name.unwrap_or_else(|| String::from("子代理任务"))
}

fn status_label(row: &SubagentRow) -> String {
    let label = match row.status.as_str() {
        _ if row.end_cause == Some(SubagentEndCause::Interrupted) => "已中断",
        "completed" => "已完成",
        "failed" => "失败",
        "running" => "运行中",
        "queued" => "排队中",
        "cancelled" => "已取消",
        other => other,
    };
    label.to_owned()
}

fn status_tone(row: &SubagentRow) -> StatusTone {
    match row.status.as_str() {
        _ if row.end_cause == Some(SubagentEndCause::Interrupted) => StatusTone::Warning,
        "completed" => StatusTone::Success,
        "failed" => StatusTone::Danger,
        "running" | "queued" => StatusTone::Info,
        "cancelled" => StatusTone::Warning,
        _ => StatusTone::Neutral,
    }
}

/// Why it did not finish, and what can be done with it.
fn row_foot(
    store: Store<WorkbenchStore>,
    node: impl SubagentRowStoreFields<Value = SubagentRow>,
) -> impl IntoView {
    let subagents = store.tools().subagents();
    let id = node.subagent_id().get_untracked();
    let (label_id, toggle_id) = (id.clone(), id.clone());
    let (asked_id, starting_id) = (id.clone(), id.clone());
    let toggle_target = target_ids::subagent_toggle_target_id(&id);
    let is_starting = move |id: String| {
        let starting = subagents.starting_subagent_ids();
        starting.with(|starting| starting.contains(&id))
    };
    let send = |message: CodingMsg, cx: &mut nana_ui::runtime::ViewContext<'_, Button>| {
        cx.dispatch_program_all(DesktopMessage::from(message));
    };
    let reasons = widget(
        Stack::column(0.0)
            .width(LengthSpec::FitContent)
            .min_width(LengthSpec::Px(0.0)),
    )
    .flex_shrink(1.0)
    .children(dynamic(
        move || node.with(SubagentRow::reasons),
        |reasons| {
            let line = |reason| widget(wrapped(reason, TypeRole::Hint, SemanticColorRole::Text));
            reasons.iter().copied().map(line).collect::<Vec<_>>()
        },
    ));
    let buttons = widget(
        Stack::row(0.0)
            .gap_step(SpacingRole::Buttons)
            .align(AlignSpec::Center),
    )
    .flex_shrink(0.0)
    .children((
        bind_target(
            subtle_small_button("查看详情")
                .label(
                    move || match subagents.expanded_subagent_id().get() == label_id {
                        true => String::from("收起详情"),
                        false => String::from("查看详情"),
                    },
                )
                .on_cx(move |_, _: &Activate, cx| {
                    send(CodingMsg::ToggleSubagentTranscript(toggle_id.clone()), cx);
                }),
            toggle_target,
        ),
        when(
            move || node.with(|row| row.is_open() && !row.overview.is_of_other),
            move || {
                let id = node.subagent_id().get_untracked();
                let target = target_ids::subagent_abort_target_id(&id);
                let abort = danger_small_button("中止").on_cx(move |_, _: &Activate, cx| {
                    send(CodingMsg::AbortSubagent(id.clone()), cx);
                });
                bind_target(abort, target)
            },
        ),
        when(
            move || is_starting(starting_id.clone()),
            || subtle_small_button("正在继续…").disabled(true),
        ),
        when(
            move || {
                node.with(SubagentRow::can_continue)
                    && subagents.continuing_subagent_id().get() != asked_id
                    && !is_starting(asked_id.clone())
            },
            move || {
                let id = node.subagent_id().get_untracked();
                let target = target_ids::subagent_continue_target_id(&id);
                let ask = subtle_small_button("继续").on_cx(move |_, _: &Activate, cx| {
                    send(CodingMsg::AskToContinueSubagent(id.clone()), cx);
                });
                bind_target(ask, target)
            },
        ),
    ));
    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::End)
            .justify(JustifySpec::SpaceBetween)
            .wrap(true)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((reasons, buttons))
}

fn continue_question(store: Store<WorkbenchStore>, subagent_id: String) -> impl IntoView {
    let mode = store.conversation().composer().permission_mode();
    widget(surface_item_card(SpacingStep::Md)).children((
        text(move || {
            let asks = match mode.get() == "bypass" {
                true => "",
                false => "需要批准的操作仍会询问。",
            };
            format!("会接着已有的过程继续，已完成的步骤不会从头做。{asks}")
        }),
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .align(AlignSpec::Center),
        )
        .children((
            widget(Stack::spacer()),
            bind_target(
                ghost_small_button("取消").on_cx(|_, _: &Activate, cx| {
                    let none = CodingMsg::AskToContinueSubagent(String::new());
                    cx.dispatch_program_all(DesktopMessage::from(none));
                }),
                target_ids::SUBAGENT_CONTINUE_CANCEL,
            ),
            bind_target(
                primary_small_button("继续").on_cx(move |_, _: &Activate, cx| {
                    let id = subagent_id.clone();
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::ContinueSubagent(id)));
                }),
                target_ids::SUBAGENT_CONTINUE_CONFIRM,
            ),
        )),
    ))
}

/// What the subagent said and did.
fn details(
    store: Store<WorkbenchStore>,
    node: impl SubagentRowStoreFields<Value = SubagentRow>,
) -> impl IntoView {
    let subagents = store.tools().subagents();
    let muted = |message| text(message).foreground(Some(SemanticColorRole::Muted));
    let is_interrupted = move || node.end_cause().get() == Some(SubagentEndCause::Interrupted);
    let scroll = ScrollView::new(ScrollAxes::Vertical)
        .label("子代理的过程")
        .with_layout(|layout| {
            layout.width = Some(LengthSpec::Fill);
            layout.min_width = Some(LengthSpec::Px(0.0));
            layout.theme.max_height =
                Some(ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(6.0));
        });
    let error = move || node.with(|row| row.error_detail().unwrap_or_default().to_owned());
    widget(surface_item_card(SpacingStep::Sm)).children((
        when(
            move || subagents.subagent_transcript_failed().get(),
            move || {
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Sm)
                        .align(AlignSpec::Center)
                        .justify(JustifySpec::SpaceBetween)
                        .wrap(true)
                        .width(LengthSpec::Fill),
                )
                .children((
                    text("过程没有读取成功"),
                    bind_target(
                        subtle_small_button("再试一次").on_cx(|_, _: &Activate, cx| {
                            let reload = CodingMsg::ReloadSubagentTranscript;
                            cx.dispatch_program_all(DesktopMessage::from(reload));
                        }),
                        target_ids::SUBAGENT_DETAILS_RETRY,
                    ),
                ))
            },
        ),
        when(
            move || {
                !subagents.subagent_transcript_failed().get()
                    && subagents.active_subagent_transcript().is_empty()
            },
            move || muted("还没有过程"),
        ),
        when(
            move || is_interrupted() && !subagents.active_subagent_transcript().is_empty(),
            move || muted("应用退出前的过程"),
        ),
        widget(scroll)
            .visible(move || !subagents.active_subagent_transcript().is_empty())
            .children(
                subagents
                    .active_subagent_transcript()
                    .keyed(|row| row.id.clone())
                    .each(transcript_row)
                    .container(widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )),
            ),
        widget(wrapped("", TypeRole::Hint, SemanticColorRole::Danger))
            .value(error)
            .visible(move || !error().is_empty()),
    ))
}

fn transcript_row(
    row: impl SubagentTranscriptRowStoreFields<Value = SubagentTranscriptRow>,
) -> AnyView {
    if row.step().get_untracked().is_none() {
        let initial = row.text().get_untracked();
        let mut last_source = initial.clone();
        let mut style = NodeStyle::default();
        let layout = style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        return widget(NativeMarkdown::parse(&initial).style(style))
            .bind(move |markdown| {
                let next = row.text().get();
                if next != last_source {
                    *markdown = NativeMarkdown::parse(&next).style(markdown.style.clone());
                    last_source = next;
                }
            })
            .into_any();
    }
    let outcome = dynamic(
        move || row.step().get(),
        |step| match step {
            Some(SubagentStepState::Done) => icon(tabler::CHECK)
                .foreground(Some(SemanticColorRole::Muted))
                .into_any(),
            Some(SubagentStepState::Failed) => step_note("失败", SemanticColorRole::Danger),
            Some(SubagentStepState::Unknown) => step_note("结果不明", SemanticColorRole::Warning),
            Some(SubagentStepState::Running) => step_note("进行中", SemanticColorRole::Accent),
            None => ().into_any(),
        },
    );
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        truncating_text(move || row.text().get()).flex_grow(1.0),
        outcome,
    ))
    .into_any()
}

fn step_note(label: &'static str, color: SemanticColorRole) -> AnyView {
    nowrap_text(label).foreground(Some(color)).into_any()
}
