use std::collections::HashSet;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, Signal, Store, StorePath, collapse, dynamic, signal, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, IconButton, IconGlyph, JustifySpec, LengthSpec, NodeStyle, PositionSpec,
    ScrollAxes, ScrollView, SemanticColorRole, Spinner, Stack, Text, WhiteSpaceSpec,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, ThemeToken, TypeRole, space, type_scale};

use crate::messages::{ConversationMsg, DesktopMessage};
use crate::panels::truncating_text;
use crate::store::{
    ConversationStoreStoreFields, LiveStreamSegment, LiveStreamSegmentKind,
    LiveStreamStoreStoreFields, TimelineStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};
use crate::timeline::{
    StepKind, TimelineRole, TimelineTone, timeline_step_icon, timeline_tone_icon_role,
};

use super::timeline_primitives::{
    StepHeaderProps, build_rail_row, build_step_header, render_markdown_content,
    timeline_body_column, title_weight_for_role,
};
use super::timeline_row::{BUBBLE_MAX_WIDTH, attached_files_note};
use super::{
    active_live_stream, active_live_tools, is_active_conversation_generating,
    is_active_stream_visible,
};

fn lookup_segment(store: Store<WorkbenchStore>, seg_id: &str) -> Option<LiveStreamSegment> {
    active_live_stream(store).and_then(|s| {
        s.effective_segments()
            .into_iter()
            .find(|seg| seg.id == seg_id)
    })
}

fn segment_connect_top(store: Store<WorkbenchStore>, seg_id: &str) -> bool {
    let segs = active_live_stream(store)
        .map(|s| s.effective_segments())
        .unwrap_or_default();
    match segs.iter().position(|s| s.id == seg_id) {
        Some(pos) if pos > 0 => segs[pos - 1].kind.is_step(),
        Some(0) => store
            .conversation()
            .timeline()
            .timeline_entries()
            .with(|rows| rows.last().is_some_and(|r| r.is_on_rail())),
        _ => false,
    }
}

fn segment_connect_bottom(store: Store<WorkbenchStore>, seg_id: &str) -> bool {
    let segs = active_live_stream(store)
        .map(|s| s.effective_segments())
        .unwrap_or_default();
    segs.iter()
        .position(|s| s.id == seg_id)
        .is_some_and(|pos| pos + 1 < segs.len() && segs[pos + 1].kind.is_step())
}

fn build_live_status_line(store: Store<WorkbenchStore>) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Spinner::new("正在执行")
                .label_visible(false)
                .size(type_scale::HINT),
        ),
        truncating_text(move || {
            active_live_stream(store)
                .map(|s| s.status_label)
                .unwrap_or_default()
        })
        .foreground(Some(SemanticColorRole::Muted)),
    ))
}

pub(super) fn build_live_streaming_row(store: Store<WorkbenchStore>) -> impl IntoView {
    when(
        move || is_active_stream_visible(store),
        move || {
            let expanded_thinking_ids = signal(HashSet::<String>::new());

            let segments_view = dynamic(
                move || {
                    active_live_stream(store)
                        .map(|s| s.effective_segments())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|seg| (seg.id, seg.kind, seg.call_id))
                        .collect::<Vec<(String, LiveStreamSegmentKind, String)>>()
                },
                move |segment_keys| {
                    let col = bind_target_dynamic(
                        widget(
                            Stack::column(0.0)
                                .gap(0.0)
                                .width(LengthSpec::Fill)
                                .min_width(LengthSpec::Px(0.0)),
                        ),
                        target_ids::STREAMING_TOOLS_LIST.to_owned(),
                    );
                    col.with(|stack| {
                        for (seg_id, kind, call_id) in segment_keys {
                            match kind {
                                LiveStreamSegmentKind::User => {
                                    stack.add(build_live_user_bubble(store, seg_id));
                                }
                                LiveStreamSegmentKind::Thinking => {
                                    stack.add(build_live_thinking_step(
                                        store,
                                        seg_id,
                                        expanded_thinking_ids,
                                    ));
                                }
                                LiveStreamSegmentKind::Tool => {
                                    stack.add(build_live_tool_step(store, seg_id, call_id));
                                }
                                LiveStreamSegmentKind::Reply => {
                                    stack.add(build_live_reply_segment(store, seg_id));
                                }
                            }
                        }
                    })
                },
            );

            let standalone_status_row = when(
                move || {
                    is_active_conversation_generating(store)
                        && active_live_stream(store).is_some_and(|s| {
                            !s.status_label.trim().is_empty()
                                && s.effective_segments()
                                    .last()
                                    .is_none_or(|seg| seg.kind != LiveStreamSegmentKind::Reply)
                        })
                },
                move || {
                    let icon = widget(
                        IconGlyph::new(tabler::SPARKLES)
                            .size_role(TypeRole::Meta)
                            .role(SemanticColorRole::Accent)
                            .decorative(),
                    );
                    build_rail_row(
                        AlignSpec::Baseline,
                        icon,
                        || false,
                        || false,
                        SpacingStep::Sm,
                        SpacingStep::Xs,
                        build_live_status_line(store),
                    )
                },
            );

            bind_target(
                widget(
                    Stack::column(0.0)
                        .gap(0.0)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                ),
                target_ids::STREAMING_REPLY_ROW,
            )
            .children((segments_view, standalone_status_row))
        },
    )
}

fn build_live_user_bubble(store: Store<WorkbenchStore>, seg_id: &str) -> impl IntoView {
    let bubble = Stack::column(0.0)
        .padding_step(SpacingStep::Lg, SpacingStep::Md)
        .surface(SemanticColorRole::Raised)
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .width(LengthSpec::Shrink)
        .shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
        .max_width(BUBBLE_MAX_WIDTH);
    let mut bubble_style = bubble.node_style();
    bubble_style.set_corner_radii(Some([
        Some(RadiusTier::Lg),
        Some(RadiusTier::Lg),
        Some(RadiusTier::Xs),
        Some(RadiusTier::Lg),
    ]));
    let bubble = bubble.style(bubble_style);

    let mut md_style = NodeStyle::default();
    {
        let layout = md_style.layout_mut();
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.width = Some(LengthSpec::Shrink);
    }
    let seg_id_md = seg_id.to_owned();
    let body = widget(
        Stack::column(0.0)
            .width(LengthSpec::Shrink)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(render_markdown_content(
        move || {
            lookup_segment(store, &seg_id_md)
                .map(|s| s.text)
                .unwrap_or_default()
        },
        md_style,
        Some(store),
    ));

    let line = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .justify(JustifySpec::End)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.position = PositionSpec::Relative;
                layout.theme.padding_top = Some(ThemeToken::Space(SpacingStep::Sm).into());
                layout.theme.padding_bottom = Some(ThemeToken::Space(SpacingStep::Sm).into());
            }),
    )
    .children(widget(bubble).children(body));
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        line,
        attached_files_note(move || {
            active_live_stream(store)
                .map(|stream| stream.pending_attached_files)
                .unwrap_or_default()
        }),
    ))
}

fn build_live_thinking_step(
    store: Store<WorkbenchStore>,
    seg_id: &str,
    expanded_thinking_ids: Signal<HashSet<String>>,
) -> impl IntoView {
    let seg_id_top = seg_id.to_owned();
    let seg_id_bottom = seg_id.to_owned();
    let seg_id_tone = seg_id.to_owned();
    let seg_id_detail = seg_id.to_owned();
    let seg_id_exp = seg_id.to_owned();
    let seg_id_toggle = seg_id.to_owned();
    let seg_id_collapse = seg_id.to_owned();
    let seg_id_body = seg_id.to_owned();

    let tone_fn = move || {
        let settled = lookup_segment(store, &seg_id_tone).is_some_and(|s| s.settled);
        if !settled && is_active_conversation_generating(store) {
            TimelineTone::Running
        } else {
            TimelineTone::Settled
        }
    };
    let tone_for_icon = tone_fn.clone();

    let icon = widget(
        IconGlyph::new(timeline_step_icon(StepKind::Thinking))
            .size_role(TypeRole::Meta)
            .role(timeline_tone_icon_role(tone_fn()))
            .decorative(),
    )
    .bind(move |glyph| {
        let tone = tone_for_icon();
        glyph.style.set_foreground(Some(timeline_tone_icon_role(tone)));
    });

    let head = build_step_header(
        StepHeaderProps {
            title_src: move || String::from("思考"),
            detail_src: move || {
                let chars = lookup_segment(store, &seg_id_detail)
                    .map(|s| s.text.chars().count())
                    .unwrap_or(0);
                format!("{chars} 字")
            },
            tone_src: tone_fn,
            weight_src: move || title_weight_for_role(TimelineRole::Step(StepKind::Thinking)),
            expandable_src: move || true,
            expanded_src: move || expanded_thinking_ids.get().contains(&seg_id_exp),
            trailing_actions: Vec::new(),
            header_target: None,
        },
        move |_| {
            expanded_thinking_ids.update(|set| {
                if !set.remove(&seg_id_toggle) {
                    set.insert(seg_id_toggle.clone());
                }
            });
        },
    );

    let reasoning_body = widget(
        ScrollView::new(ScrollAxes::Vertical)
            .label("实时思考过程")
            .follow_end(true)
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.min_height = Some(LengthSpec::Px(0.0));
                layout.max_height = Some(LengthSpec::Px(space::XXXL * 9.0));
                layout.allow_shrink = true;
            }),
    )
    .children(
        widget({
            let mut t = Text::new("")
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted);
            {
                let layout = t.style.layout_mut();
                layout.width = Some(LengthSpec::Fill);
                layout.white_space = WhiteSpaceSpec::Normal;
            }
            t
        })
        .value(move || {
            lookup_segment(store, &seg_id_body)
                .map(|s| s.text)
                .unwrap_or_default()
        }),
    );

    let body = widget(timeline_body_column(SpacingStep::Xs)).children((
        head,
        collapse(
            move || expanded_thinking_ids.get().contains(&seg_id_collapse),
            reasoning_body,
        )
        .animate(true),
    ));

    build_rail_row(
        AlignSpec::Start,
        icon,
        move || segment_connect_top(store, &seg_id_top),
        move || segment_connect_bottom(store, &seg_id_bottom),
        SpacingStep::Xs,
        SpacingStep::Xs,
        body,
    )
}

fn build_live_reply_segment(store: Store<WorkbenchStore>, seg_id: &str) -> impl IntoView {
    let icon = widget(
        IconGlyph::new(tabler::SPARKLES)
            .size_role(TypeRole::Meta)
            .role(SemanticColorRole::Accent)
            .decorative(),
    );

    let seg_id_status = seg_id.to_owned();
    let status_line = when(
        move || {
            is_active_conversation_generating(store)
                && active_live_stream(store).is_some_and(|s| {
                    !s.status_label.trim().is_empty()
                        && s.effective_segments()
                            .last()
                            .is_some_and(|seg| seg.id == seg_id_status)
                })
        },
        move || build_live_status_line(store),
    );

    let seg_id_vis = seg_id.to_owned();
    let seg_id_md = seg_id.to_owned();
    let reply_text = when(
        move || lookup_segment(store, &seg_id_vis).is_some_and(|s| !s.text.is_empty()),
        move || {
            let mut style = NodeStyle::default();
            {
                let layout = style.layout_mut();
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
            }
            let seg_id_src = seg_id_md.clone();
            render_markdown_content(
                move || {
                    lookup_segment(store, &seg_id_src)
                        .map(|s| s.text)
                        .unwrap_or_default()
                },
                style,
                Some(store),
            )
        },
    );

    let body = widget(timeline_body_column(SpacingStep::Xs)).children((status_line, reply_text));

    build_rail_row(
        AlignSpec::Baseline,
        icon,
        || false,
        || false,
        SpacingStep::Sm,
        SpacingStep::Xs,
        body,
    )
}

fn build_live_tool_step(store: Store<WorkbenchStore>, seg_id: &str, call_id: &str) -> impl IntoView {
    let conv = store.conversation();
    let initial_tool = active_live_tools(store)
        .into_iter()
        .find(|t| t.call_id == call_id);
    let tool_name = initial_tool
        .as_ref()
        .map(|t| t.tool_name.clone())
        .unwrap_or_default();
    let is_terminal_tool = {
        let lower = tool_name.to_ascii_lowercase();
        lower.contains("terminal")
            || lower.contains("exec")
            || lower.contains("shell")
            || lower.contains("run")
    };
    let step_kind = StepKind::from_tool(&tool_name);

    let seg_id_top = seg_id.to_owned();
    let connect_top = move || segment_connect_top(store, &seg_id_top);

    let seg_id_bottom = seg_id.to_owned();
    let connect_bottom = move || segment_connect_bottom(store, &seg_id_bottom);

    let cid_status = call_id.to_owned();
    let leading = dynamic(
        move || {
            active_live_tools(store)
                .into_iter()
                .find(|t| t.call_id == cid_status)
                .map(|t| t.status)
                .unwrap_or_default()
        },
        move |status| {
            if status == "running" {
                widget(
                    Spinner::new("正在执行工具")
                        .label_visible(false)
                        .size(type_scale::META),
                )
                .into_any()
            } else if status == "failed" {
                widget(
                    IconGlyph::new(tabler::ALERT_CIRCLE)
                        .size_role(TypeRole::Meta)
                        .role(SemanticColorRole::Danger)
                        .decorative(),
                )
                .into_any()
            } else {
                widget(
                    IconGlyph::new(tabler::CHECK)
                        .size_role(TypeRole::Meta)
                        .role(SemanticColorRole::Success)
                        .decorative(),
                )
                .into_any()
            }
        },
    );

    let cid_title = call_id.to_owned();
    let fallback_name = tool_name.clone();
    let cid_detail_head = call_id.to_owned();
    let cid_tone = call_id.to_owned();
    let cid_exp_check = call_id.to_owned();
    let is_expanded_fn = move || {
        conv.live()
            .expanded_live_tool_ids()
            .get()
            .iter()
            .any(|id| id == &cid_exp_check)
    };
    let toggle_call_id = call_id.to_owned();

    let cid_jump = call_id.to_owned();
    let jump_btn = bind_target_dynamic(
        widget(IconButton::tool(tabler::LAYOUT_SIDEBAR_RIGHT, "在侧栏查看")).on_cx(
            move |_, _: &Activate, cx| {
                if let Some(t) = active_live_tools(store)
                    .into_iter()
                    .find(|row| row.call_id == cid_jump)
                {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::InspectLiveTool {
                            tool_name: t.tool_name,
                            summary: t.summary,
                            detail: t.detail,
                        },
                    ));
                }
            },
        ),
        target_ids::streaming_tool_jump_target_id(call_id),
    );
    let actions: Vec<AnyView> = vec![jump_btn.into_any()];

    let header_row = build_step_header(
        StepHeaderProps {
            title_src: move || {
                let current = active_live_tools(store)
                    .into_iter()
                    .find(|t| t.call_id == cid_title);
                let name = current
                    .as_ref()
                    .map(|t| t.tool_name.as_str())
                    .unwrap_or(fallback_name.as_str());
                if name.trim().is_empty() {
                    String::from(step_kind.label())
                } else {
                    String::from(StepKind::from_tool(name).label())
                }
            },
            detail_src: move || {
                active_live_tools(store)
                    .into_iter()
                    .find(|t| t.call_id == cid_detail_head)
                    .map(|t| {
                        if t.summary.trim().is_empty() {
                            t.tool_name
                        } else {
                            t.summary
                        }
                    })
                    .unwrap_or_default()
            },
            tone_src: move || {
                let status = active_live_tools(store)
                    .into_iter()
                    .find(|t| t.call_id == cid_tone)
                    .map(|t| t.status)
                    .unwrap_or_default();
                TimelineTone::from_status(&status)
            },
            weight_src: move || title_weight_for_role(TimelineRole::Step(step_kind)),
            expandable_src: move || true,
            expanded_src: is_expanded_fn,
            trailing_actions: actions,
            header_target: Some(target_ids::streaming_tool_toggle_target_id(call_id)),
        },
        move |cx| {
            cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::ToggleLiveToolExpand(
                toggle_call_id.clone(),
            )));
        },
    );

    let cid_detail = call_id.to_owned();
    let cid_vis = call_id.to_owned();
    let cid_vis_exp = call_id.to_owned();
    let detail_open = move || {
        let exp = conv
            .live()
            .expanded_live_tool_ids()
            .get()
            .iter()
            .any(|id| id == &cid_vis_exp);
        let detail = active_live_tools(store)
            .into_iter()
            .find(|t| t.call_id == cid_vis)
            .map(|t| t.detail)
            .unwrap_or_default();
        exp || (is_terminal_tool && !detail.trim().is_empty())
    };
    let mut detail_txt = Text::new("")
        .role(TypeRole::Meta)
        .color(SemanticColorRole::Muted);
    {
        let layout = detail_txt.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.white_space = WhiteSpaceSpec::Normal;
    }
    let detail_scroll = widget(
        ScrollView::new(ScrollAxes::Vertical)
            .label("工具实时输出")
            .follow_end(true)
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.min_height = Some(LengthSpec::Px(0.0));
                layout.max_height = Some(LengthSpec::Px(space::XXXL * 7.0));
                layout.allow_shrink = true;
            }),
    )
    .children(widget(detail_txt).value(move || {
        let exp = conv
            .live()
            .expanded_live_tool_ids()
            .get()
            .iter()
            .any(|id| id == &cid_detail);
        let t = active_live_tools(store)
            .into_iter()
            .find(|row| row.call_id == cid_detail);
        let Some(t) = t else {
            return String::new();
        };
        if t.detail.trim().is_empty() {
            format!("工具：{}\n摘要：{}", t.tool_name, t.summary)
        } else if !exp && is_terminal_tool {
            let lines: Vec<&str> = t.detail.lines().filter(|l| !l.trim().is_empty()).collect();
            let start = lines.len().saturating_sub(6);
            lines[start..].join("\n")
        } else {
            t.detail
        }
    }));

    let body = bind_target_dynamic(
        widget(timeline_body_column(SpacingStep::Xxs)).children((
            header_row,
            collapse(detail_open, detail_scroll).animate(true),
        )),
        target_ids::streaming_tool_card_target_id(call_id),
    );

    build_rail_row(
        AlignSpec::Start,
        leading,
        connect_top,
        connect_bottom,
        SpacingStep::Xs,
        SpacingStep::Xs,
        body,
    )
}
