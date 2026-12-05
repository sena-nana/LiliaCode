use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, css, divider, dynamic, empty_state,
    expansion_body, heading_row, heading_tools, segmented, segmented_option, status_badge, text,
    when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, NativeMarkdown, NodeStyle, ScrollAxes,
    ScrollView, SegmentedOptionChosen, SemanticColorRole, Stack, StatusTone, Text, Toolbar,
};
use nana_ui::theme::{SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole, space};

use crate::messages::{CodingMsg, ShellMsg};
use crate::panels::{outlined_item_card, vertical_fill_scroll};
use crate::store::{
    ConversationStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields,
    SubagentRowStoreFields, SubagentTranscriptRowStoreFields, ToolsStoreStoreFields,
    TrajectoryRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target};

pub fn build_subagents_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let tools = store.tools();
    let settings = store.settings();
    let subtab_bar = widget(Toolbar::new().label("子代理与轨迹工具栏").chrome(false)).children((
        segmented().label("子代理与轨迹视图").children((
            bind_target(
                segmented_option("子代理")
                    .selected(move || tools.subagents_subtab().get() != "trajectory")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(CodingMsg::SetSubagentsSubtab("subagents")));
                    }),
                target_ids::SUBAGENTS_SUBTAB_LIST,
            ),
            bind_target(
                segmented_option("执行轨迹")
                    .selected(move || tools.subagents_subtab().get() == "trajectory")
                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(CodingMsg::SetSubagentsSubtab("trajectory")));
                    }),
                target_ids::SUBAGENTS_SUBTAB_TRAJECTORY,
            ),
        )),
        widget(Stack::spacer()),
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
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(CodingMsg::ExportTrajectoryJsonl));
                    }),
                    target_ids::SUBAGENTS_EXPORT,
                )
            },
        ),
    ));

    let focus_banner = callout(
        tabler::FILTER,
        StatusTone::Info,
        move || {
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
                    tab: WorkbenchTab::Subagents,
                    focus_id: None,
                }));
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
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::OpenActivityDetail {
                                        tab: WorkbenchTab::Subagents,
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
                .subagents()
                .keyed(|node| node.subagent_id.clone())
                .each(move |node| {
                    let subagent_id = node.subagent_id().get_untracked();
                    let title_id = subagent_id.clone();
                    let detail_id = subagent_id.clone();
                    let detail_id_label = subagent_id.clone();
                    let detail_target_id = subagent_id.clone();
                    let abort_id = subagent_id.clone();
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
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(CodingMsg::ToggleSubagentTranscript(detail_id.clone())));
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
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(CodingMsg::AbortSubagent(abort_id.clone())));
                                    }),
                                    target_ids::subagent_abort_target_id(&abort_target_id),
                                )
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

                    widget(outlined_item_card(SpacingStep::Sm))
                    .visible(move || {
                        let focus = shell.activity_focus_id().get();
                        focus.is_empty() || focus == subagent_id
                    })
                    .children((
                        card_header,
                        text(node.summary()).foreground(Some(SemanticColorRole::Muted)),
                        when(
                            move || tools.expanded_subagent_id().get() == expanded_match_id,
                            move || {
                                expansion_body(
                                    space::MD,
                                    widget(transcript_scroll.clone()).children((
                                        when(
                                            move || tools.active_subagent_transcript().is_empty(),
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
                                                    layout.min_width = Some(LengthSpec::Px(0.0));
                                                }
                                                let md_view = widget(
                                                    NativeMarkdown::parse(&initial).style(md_style),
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
                                                        Arc::<str>::from(localize_transcript_role(
                                                            &row.role().get(),
                                                        ))
                                                    })
                                                    .tone(StatusTone::Neutral)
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
                    Arc::from(format!("{} 个事件", conv.timeline_event_count().get()))
                })
                .tone(StatusTone::Info)
                .compact(true),
                status_badge(move || {
                    Arc::from(format!("{} 词元", settings.total_tokens().get()))
                })
                .tone(StatusTone::Neutral)
                .compact(true),
                status_badge(move || {
                    Arc::from(format!("缓存 {}", settings.cache_hit_label().get()))
                })
                .tone(StatusTone::Success)
                .compact(true),
            )),
            when(
                move || tools.trajectory().is_empty(),
                || {
                    empty_state("暂无执行轨迹事件")
                        .message(Some(Arc::from(
                            "当前任务执行过程中的模型与工具事件将记录在此处。",
                        )))
                        .compact(true)
                },
            ),
            tools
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
                            status_badge(move || {
                                Arc::<str>::from(localize_source_kind(&row.source_kind().get()))
                            })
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
    let idx = store
        .tools()
        .subagents()
        .with(|rows| rows.iter().position(|r| r.subagent_id == subagent_id));
    match idx {
        Some(i) => format!("子代理 #{}", i + 1),
        None => String::from("子代理任务"),
    }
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
