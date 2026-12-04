use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, divider, dynamic, empty_state, segmented,
    segmented_option, status_badge, text, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, SegmentedOptionChosen,
    SemanticColorRole, Stack, StatusTone, Text, Toolbar,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, TextWeight, TypeRole};

use crate::panels::{outlined_item_card, vertical_fill_scroll};
use crate::store::{
    SubagentRowStoreFields, SubagentTranscriptRowStoreFields, TrajectoryRowStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::view::DesktopMessage;

pub fn build_subagents_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let subtab_bar = widget(Toolbar::new().label("子代理与轨迹工具栏").chrome(false)).children((
        segmented().label("子代理与轨迹视图").children((
            segmented_option("子代理")
                .selected(move || store.subagents_subtab().get() != "trajectory")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(DesktopMessage::SetSubagentsSubtab("subagents"));
                }),
            segmented_option("执行轨迹")
                .selected(move || store.subagents_subtab().get() == "trajectory")
                .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(DesktopMessage::SetSubagentsSubtab("trajectory"));
                }),
        )),
        widget(Stack::spacer()),
        when(
            move || store.subagents_subtab().get() == "trajectory",
            move || {
                widget(
                    Button::new("导出 JSONL")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small),
                )
                .disabled(move || store.active_task_id().get().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::ExportTrajectoryJsonl);
                })
            },
        ),
    ));
    let focus_banner = when(
        move || !store.activity_focus_id().get().is_empty(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(Text::new("").color(SemanticColorRole::Text).truncating())
                    .value(move || format!("聚焦子代理: {}", store.activity_focus_id().get())),
                widget(Stack::spacer()),
                widget(
                    Button::new("显示全部")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                        tab: WorkbenchTab::Subagents,
                        focus_id: None,
                    });
                }),
            ))
        },
    );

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
                    let count = store.subagents().len();
                    Arc::from(format!("{count} 个子代理"))
                })
                .tone(StatusTone::Neutral)
                .compact(true),
            )),
            when(
                move || store.subagents().is_empty(),
                || {
                    empty_state("暂无子代理记录")
                        .message(Some(Arc::from(
                            "当前会话中委派的子代理运行记录将显示在此处。",
                        )))
                        .compact(true)
                },
            ),
            store
                .subagents()
                .keyed(|node| node.subagent_id.clone())
                .each(move |node| {
                    let subagent_id = node.subagent_id().get_untracked();
                    widget(outlined_item_card(SpacingStep::Sm))
                    .visible(move || {
                        let focus = store.activity_focus_id().get();
                        focus.is_empty() || focus == subagent_id
                    })
                    .children((
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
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
                            .value(node.subagent_id()),
                            widget(Stack::spacer()),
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
                            {
                                let detail_id = node.subagent_id().get_untracked();
                                let detail_id_label = detail_id.clone();
                                widget(
                                    Button::new("查看详情")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .label(move || {
                                    if store.expanded_subagent_id().get() == detail_id_label {
                                        String::from("收起详情")
                                    } else {
                                        String::from("查看详情")
                                    }
                                })
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            DesktopMessage::ToggleSubagentTranscript(
                                                detail_id.clone(),
                                            ),
                                        );
                                    },
                                )
                            },
                            {
                                let abort_id = node.subagent_id().get_untracked();
                                when(
                                    move || {
                                        matches!(node.status().get().as_str(), "running" | "queued")
                                    },
                                    move || {
                                        let abort_id = abort_id.clone();
                                        widget(
                                            Button::new("中止")
                                                .kind(ButtonKind::Danger)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                cx.dispatch_program_all(
                                                    DesktopMessage::AbortSubagent(abort_id.clone()),
                                                );
                                            },
                                        )
                                    },
                                )
                            },
                        )),
                        text(node.summary()).foreground(Some(SemanticColorRole::Muted)),
                        {
                            let expanded_match_id = node.subagent_id().get_untracked();
                            when(
                                move || store.expanded_subagent_id().get() == expanded_match_id,
                                move || {
                                    widget(
                                        Stack::column(0.0)
                                            .gap_step(SpacingStep::Xs)
                                            .padding_step(SpacingStep::Lg, SpacingStep::Md)
                                            .surface(SemanticColorRole::Subtle)
                                            .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                            .radius(RadiusTier::Sm)
                                            .min_width(LengthSpec::Px(0.0)),
                                    )
                                    .children((
                                        when(
                                            move || store.active_subagent_transcript().is_empty(),
                                            || {
                                                text("暂无详细对话与执行记录")
                                                    .foreground(Some(SemanticColorRole::Muted))
                                            },
                                        ),
                                        store
                                            .active_subagent_transcript()
                                            .keyed(|row| row.id.clone())
                                            .each(|row| {
                                                widget(
                                                    Stack::column(0.0)
                                                        .gap_step(SpacingStep::Xxs)
                                                        .min_width(LengthSpec::Px(0.0)),
                                                )
                                                .children((
                                                    status_badge(move || {
                                                        Arc::<str>::from(row.role().get())
                                                    })
                                                    .tone(StatusTone::Neutral)
                                                    .compact(true),
                                                    text(row.content())
                                                        .foreground(Some(SemanticColorRole::Text)),
                                                ))
                                            })
                                            .container(widget(
                                                Stack::column(0.0)
                                                    .gap_step(SpacingStep::Sm)
                                                    .min_width(LengthSpec::Px(0.0)),
                                            )),
                                    ))
                                },
                            )
                        },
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
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xl)
                .padding_step(SpacingStep::Xxxl, SpacingStep::Xl)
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
                status_badge(move || {
                    Arc::from(format!("{} 个事件", store.timeline_event_count().get()))
                })
                .tone(StatusTone::Info)
                .compact(true),
                status_badge(move || Arc::from(format!("{} tok", store.total_tokens().get())))
                    .tone(StatusTone::Neutral)
                    .compact(true),
                status_badge(move || Arc::from(format!("缓存 {}", store.cache_hit_label().get())))
                    .tone(StatusTone::Success)
                    .compact(true),
            )),
            when(
                move || store.trajectory().is_empty(),
                || {
                    empty_state("暂无执行轨迹事件")
                        .message(Some(Arc::from(
                            "当前任务执行过程中的模型与工具事件将记录在此处。",
                        )))
                        .compact(true)
                },
            ),
            store
                .trajectory()
                .keyed(|row| row.sequence)
                .each(|row| {
                    let mut traj_card = outlined_item_card(SpacingStep::Xs);
                    traj_card.style = traj_card
                        .style
                        .clone()
                        .padding_step(SpacingStep::Lg, SpacingStep::Xs);
                    widget(traj_card).children(
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .wrap(true)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            status_badge(move || Arc::from(format!("#{}", row.sequence().get())))
                                .tone(StatusTone::Neutral)
                                .compact(true),
                            status_badge(move || Arc::<str>::from(row.source_kind().get()))
                                .tone(StatusTone::Info)
                                .compact(true),
                            text(row.summary()).foreground(Some(SemanticColorRole::Text)),
                        )),
                    )
                })
                .container(widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .min_width(LengthSpec::Px(0.0)),
                )),
        ))
    };

    let content = dynamic(
        move || store.subagents_subtab().get() == "trajectory",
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
