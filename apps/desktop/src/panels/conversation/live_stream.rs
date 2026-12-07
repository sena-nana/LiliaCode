use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, collapse, disclosure_toggle, dynamic, inline_expansion, signal,
    text, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, ControlSize, IconButton, IconGlyph, LengthSpec, NodeStyle, ScrollAxes,
    ScrollView, SemanticColorRole, Spinner, Stack, Text, WhiteSpaceSpec,
};
use nana_ui::theme::{SpacingStep, TextWeight, ThemeToken, TypeRole, space, type_scale};

use crate::messages::{ConversationMsg, DesktopMessage};
use crate::panels::timeline_icon_disc;
use crate::panels::timeline_row::render_markdown_content;
use crate::store::{ConversationStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

use super::{
    active_live_stream, active_live_tools, is_active_stream_visible, is_active_task_generating,
};

pub(super) fn build_live_streaming_row(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || is_active_stream_visible(store),
        move || {
            let reasoning_expanded = signal(false);

            let icon_disc = widget(timeline_icon_disc()).children(widget(
                IconGlyph::new(tabler::SPARKLES)
                    .size_role(TypeRole::Meta)
                    .role(SemanticColorRole::Accent)
                    .decorative(),
            ));

            let rail = widget(
                Stack::column(0.0)
                    .align(AlignSpec::Center)
                    .shrink(0.0)
                    .with_layout(|layout| {
                        layout.theme.width = Some(ThemeToken::Control(ControlSize::Small).into());
                    }),
            )
            .children(icon_disc);

            let status_line = when(
                move || {
                    is_active_task_generating(store)
                        && active_live_stream(store)
                            .is_some_and(|s| !s.status_label.trim().is_empty())
                },
                move || {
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
                        text(move || {
                            active_live_stream(store)
                                .map(|s| s.status_label)
                                .unwrap_or_default()
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                    ))
                },
            );

            let live_tools_section = when(
                move || !active_live_tools(store).is_empty(),
                move || {
                    dynamic(
                        move || {
                            active_live_tools(store)
                                .into_iter()
                                .map(|t| t.call_id)
                                .collect::<Vec<String>>()
                        },
                        move |call_ids| {
                            let col = bind_target_dynamic(
                                widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xxs)
                                        .width(LengthSpec::Fill)
                                        .min_width(LengthSpec::Px(0.0)),
                                ),
                                target_ids::STREAMING_TOOLS_LIST.to_owned(),
                            );
                            col.with(|stack| {
                                for call_id in call_ids {
                                    stack.add(build_live_tool_step(store, call_id));
                                }
                            })
                        },
                    )
                },
            );

            let reasoning_block = when(
                move || {
                    active_live_stream(store).is_some_and(|s| !s.reasoning_text.trim().is_empty())
                },
                move || {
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
                            active_live_stream(store)
                                .map(|s| s.reasoning_text)
                                .unwrap_or_default()
                        }),
                    );

                    inline_expansion(
                        move || {
                            let chars = active_live_stream(store)
                                .map(|s| s.reasoning_text.chars().count())
                                .unwrap_or(0);
                            Arc::<str>::from(format!("思考过程（{chars} 字）"))
                        },
                        move || reasoning_expanded.get(),
                        reasoning_body,
                    )
                    .on_toggle(move |next| {
                        reasoning_expanded.set_if_changed(next);
                    })
                },
            );

            let reply_text = when(
                move || active_live_stream(store).is_some_and(|s| !s.reply_text.is_empty()),
                move || {
                    let mut style = NodeStyle::default();
                    {
                        let layout = style.layout_mut();
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                    }
                    render_markdown_content(
                        move || {
                            active_live_stream(store)
                                .map(|s| s.reply_text)
                                .unwrap_or_default()
                        },
                        style,
                        Some(store),
                        "streaming",
                    )
                },
            );

            let body = widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((status_line, live_tools_section, reasoning_block, reply_text));

            let _ = conv;
            bind_target(
                widget(
                    Stack::row(0.0)
                        .align(AlignSpec::Start)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.theme.padding_top =
                                Some(ThemeToken::Space(SpacingStep::Sm).into());
                            layout.theme.padding_bottom =
                                Some(ThemeToken::Space(SpacingStep::Sm).into());
                        }),
                ),
                target_ids::STREAMING_REPLY_ROW,
            )
            .children((rail, body))
        },
    )
}

fn build_live_tool_step(store: Store<WorkbenchStore>, call_id: &str) -> impl IntoView {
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
    let cid_exp_check = call_id.to_owned();
    let is_expanded_fn = move || {
        conv.expanded_live_tool_ids()
            .get()
            .iter()
            .any(|id| id == &cid_exp_check)
    };
    let toggle_call_id = call_id.to_owned();
    let title_toggle = bind_target_dynamic(
        widget(
            Stack::row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(
            disclosure_toggle(
                move || {
                    let label = active_live_tools(store)
                        .into_iter()
                        .find(|t| t.call_id == cid_title)
                        .map(|t| {
                            if t.summary.trim().is_empty() {
                                t.tool_name
                            } else {
                                t.summary
                            }
                        })
                        .unwrap_or_else(|| fallback_name.clone());
                    Arc::<str>::from(label)
                },
                is_expanded_fn,
            )
            .label_style(|t| t.role(TypeRole::Hint).weight(TextWeight::Medium))
            .on_toggle_cx(move |_, cx| {
                cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::ToggleLiveToolExpand(toggle_call_id.clone()),
                ));
            }),
        ),
        target_ids::streaming_tool_toggle_target_id(call_id),
    );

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

    let header_row = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((leading, title_toggle, jump_btn));

    let cid_detail = call_id.to_owned();
    let cid_vis = call_id.to_owned();
    let cid_vis_exp = call_id.to_owned();
    let detail_open = move || {
        let exp = conv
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

    let indented_detail = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.theme.padding_left = Some(ThemeToken::Space(SpacingStep::Lg).into());
            }),
    )
    .children(detail_scroll);

    bind_target_dynamic(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xxs)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            header_row,
            collapse(detail_open, indented_detail).animate(true),
        )),
        target_ids::streaming_tool_card_target_id(call_id),
    )
}
