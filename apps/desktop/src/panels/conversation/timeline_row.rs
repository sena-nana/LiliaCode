use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, RevealState, Store, StorePath, StyledComponent, dynamic, reveal_within,
    status_badge, use_context, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, Chip, ControlSize, DiffHunk, DiffLayout, DiffReviewActions,
    DiffView, IconGlyph, JustifySpec, LengthSpec, NodeStyle, PositionSpec, ScrollAxes, ScrollView,
    SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingRole, SpacingStep, ThemeToken, TypeRole, space};

use crate::messages::{ConversationMsg, DesktopMessage, SettingsMsg};
use crate::panels::horizontal_scroll_strip;
use crate::panels::settings::scope_label_zh;
use crate::store::{
    ConversationStoreStoreFields, SettingsSection, TimelineStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, active_conversation_capabilities,
};
use crate::target_ids::{self, bind_target};
use crate::timeline::{
    StepKind, TimelineAttachedFile, TimelineEntryRow, TimelineEntryRowStoreFields, TimelineRole,
    attached_files_text, timeline_inspect_target_tab, timeline_role_icon, timeline_tone_icon_role,
};
use crate::view::DesktopDispatcher;

use super::active_live_stream;
use super::timeline_primitives::{
    StepHeaderProps, build_rail_row, build_step_header, render_markdown_content, row_action,
    timeline_body_column, title_weight_for_role,
};
use super::turn_result::build_turn_result;

/// Widest a user bubble grows before it wraps.
pub(crate) const BUBBLE_MAX_WIDTH: f32 = 620.0;

pub fn build_timeline_row<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let wb = use_context::<Store<WorkbenchStore>>();
    let row_id = row.id().get_untracked();
    let role = row.role().get_untracked();
    let inner = match role {
        TimelineRole::User => user_row(row).into_any(),
        TimelineRole::Reply => reply_row(row).into_any(),
        TimelineRole::Step(_) | TimelineRole::Group => step_row(row, wb).into_any(),
    };
    let match_row_id = row_id.clone();
    let excerpt_source = row.markdown();
    let match_badge = when(
        move || {
            wb.is_some_and(|w| {
                let conv = w.conversation();
                conv.timeline().search_open().get()
                    && conv
                        .timeline()
                        .search_match_ids()
                        .get()
                        .iter()
                        .any(|id| id == &match_row_id)
            })
        },
        move || {
            let badge_id = row_id.clone();
            let badge = status_badge(move || {
                let is_active = wb.is_some_and(|w| {
                    let conv = w.conversation();
                    let matches = conv.timeline().search_match_ids().get();
                    let idx = conv.timeline().search_active_index().get();
                    matches.get(idx).is_some_and(|id| id == &badge_id)
                });
                Arc::<str>::from(if is_active {
                    "当前匹配"
                } else {
                    "匹配项"
                })
            })
            .tone(StatusTone::Info)
            .compact(true);
            let excerpt_view = dynamic(
                move || {
                    let query = wb
                        .map(|w| w.conversation().timeline().search_query().get())
                        .unwrap_or_default();
                    let markdown = excerpt_source.get();
                    extract_search_excerpt(&markdown, &query)
                },
                |excerpt| match excerpt {
                    Some((before, matched, after)) => widget(
                        Stack::row(0.0)
                            .gap(0.0)
                            .align(AlignSpec::Center)
                            .shrink(1.0)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new(before.clone())
                                .role(TypeRole::Meta)
                                .color(SemanticColorRole::Muted)
                                .truncating(),
                        ),
                        widget(
                            Stack::row(0.0)
                                .padding_step(SpacingStep::Xxs, SpacingStep::Xxs)
                                .radius(RadiusTier::Xs)
                                .surface(SemanticColorRole::AccentSoft)
                                .border(SemanticColorRole::Accent, HAIRLINE),
                        )
                        .children(widget(
                            Text::new(matched.clone())
                                .role(TypeRole::Meta)
                                .color(SemanticColorRole::Accent),
                        )),
                        widget(
                            Text::new(after.clone())
                                .role(TypeRole::Meta)
                                .color(SemanticColorRole::Muted)
                                .truncating(),
                        ),
                    ))
                    .into_any(),
                    None => widget(Stack::row(0.0)).into_any(),
                },
            );
            widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xs)
                    .padding_step(SpacingStep::Sm, SpacingStep::Xxs)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((badge, excerpt_view))
            .into_any()
        },
    );

    let ring_row_id = row.id().get_untracked();
    let result_row_id = ring_row_id.clone();
    let entry = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .radius(RadiusTier::Sm),
    )
    .bind(move |stack| {
        let mut ring_width = 0.0;
        if let Some(wb) = wb {
            let conv = wb.conversation();
            if conv.timeline().search_open().get() {
                let matches = conv.timeline().search_match_ids().get();
                if let Some(pos) = matches.iter().position(|id| id == &ring_row_id) {
                    let active_idx = conv.timeline().search_active_index().get();
                    ring_width = if pos == active_idx { 2.0 } else { HAIRLINE };
                }
            }
        }
        let style = stack.node_style_mut();
        *style = style.clone().ring(SemanticColorRole::Accent, ring_width);
    })
    .children((match_badge, inner));
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((entry, build_turn_result(wb, result_row_id)))
}

fn extract_search_excerpt(markdown: &str, query: &str) -> Option<(String, String, String)> {
    let trimmed_query = query.trim();
    if trimmed_query.is_empty() {
        return None;
    }
    let query_lower: Vec<char> = trimmed_query.chars().flat_map(char::to_lowercase).collect();
    if query_lower.is_empty() {
        return None;
    }
    for raw_line in markdown.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let char_indices: Vec<(usize, char)> = line.char_indices().collect();
        let mut match_span: Option<(usize, usize)> = None;
        'outer: for start_ci in 0..char_indices.len() {
            let mut q_idx = 0usize;
            let mut cur_ci = start_ci;
            while q_idx < query_lower.len() {
                if cur_ci >= char_indices.len() {
                    continue 'outer;
                }
                let (_, ch) = char_indices[cur_ci];
                for lc in ch.to_lowercase() {
                    if q_idx >= query_lower.len() || lc != query_lower[q_idx] {
                        continue 'outer;
                    }
                    q_idx += 1;
                }
                cur_ci += 1;
            }
            let start_byte = char_indices[start_ci].0;
            let end_byte = char_indices
                .get(cur_ci)
                .map(|(b, _)| *b)
                .unwrap_or(line.len());
            match_span = Some((start_byte, end_byte));
            break;
        }
        if let Some((start_byte, end_byte)) = match_span {
            let prefix_chars: Vec<(usize, char)> = line[..start_byte].char_indices().collect();
            let before = if prefix_chars.len() > 24 {
                let cut = prefix_chars[prefix_chars.len() - 24].0;
                format!("…{}", &line[cut..start_byte])
            } else {
                line[..start_byte].to_owned()
            };
            let matched = line[start_byte..end_byte].to_owned();
            let suffix_chars: Vec<(usize, char)> = line[end_byte..].char_indices().collect();
            let after = if suffix_chars.len() > 32 {
                let cut = suffix_chars[32].0;
                format!("{}…", &line[end_byte..end_byte + cut])
            } else {
                line[end_byte..].to_owned()
            };
            return Some((before, matched, after));
        }
    }
    None
}

fn timeline_markdown_style(role: TimelineRole) -> NodeStyle {
    let mut style = NodeStyle::default();
    {
        let layout = style.layout_mut();
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.width = Some(if role == TimelineRole::User {
            LengthSpec::Shrink
        } else {
            LengthSpec::Fill
        });
    }
    if role.is_step() {
        style.foreground = Some(SemanticColorRole::Muted);
    }
    style
}

fn markdown_view<P>(row: P, role: TimelineRole) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let wb = use_context::<Store<WorkbenchStore>>();
    render_markdown_content(
        move || row.markdown().get(),
        timeline_markdown_style(role),
        wb,
    )
}

fn user_row<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let reveal = RevealState::new();
    let bubble = Stack::column(0.0)
        .padding_step(SpacingStep::Lg, SpacingStep::Md)
        .surface(SemanticColorRole::Raised)
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .width(LengthSpec::Shrink)
        .shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
        .max_width(BUBBLE_MAX_WIDTH);
    let mut style = bubble.node_style();
    style.corner_radii = Some([
        Some(RadiusTier::Lg),
        Some(RadiusTier::Lg),
        Some(RadiusTier::Xs),
        Some(RadiusTier::Lg),
    ]);
    let bubble = bubble.style(style);

    let body = widget(
        Stack::column(0.0)
            .width(LengthSpec::Shrink)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(markdown_view(row, TimelineRole::User));

    let actions = actions_row(row, reveal, true);

    let line = reveal
        .listen(widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .justify(JustifySpec::End)
                .align(AlignSpec::Center)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0))
                .hittable()
                .with_layout(|layout| {
                    layout.position = PositionSpec::Relative;
                    layout.theme.padding_top = Some(ThemeToken::Space(SpacingStep::Sm).into());
                    layout.theme.padding_bottom = Some(ThemeToken::Space(SpacingStep::Sm).into());
                }),
        ))
        .children((actions, widget(bubble).children(body)));
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        line,
        attached_files_note(move || row.attached_files().get()),
    ))
}

/// The line under a message that says which files of the editor went along with it.
pub(super) fn attached_files_note(
    files: impl Fn() -> Vec<TimelineAttachedFile> + Clone + Send + 'static,
) -> impl IntoView {
    let shown = files.clone();
    when(
        move || !shown().is_empty(),
        move || {
            let files = files.clone();
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .justify(JustifySpec::End)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.theme.padding_bottom =
                            Some(ThemeToken::Space(SpacingStep::Sm).into());
                    }),
            )
            .children((
                widget(
                    IconGlyph::new(tabler::FILE_TEXT)
                        .size_role(TypeRole::Hint)
                        .role(SemanticColorRole::Muted)
                        .decorative(),
                )
                .flex_shrink(0.0),
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .truncating(),
                )
                .value(move || attached_files_text(&files()))
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
            ))
        },
    )
}

fn reply_row<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let reveal = RevealState::new();
    let icon = widget(
        IconGlyph::new(timeline_role_icon(TimelineRole::Reply))
            .size_role(TypeRole::Meta)
            .role(SemanticColorRole::Accent)
            .decorative(),
    );

    let body = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(markdown_view(row, TimelineRole::Reply));

    let memory_pills = when(
        move || !row.recalled_memories().get().is_empty(),
        move || {
            let dispatcher = use_context::<DesktopDispatcher>();
            let items = row.recalled_memories().get();
            let pills: Vec<_> = items
                .into_iter()
                .take(4)
                .map(|mem| {
                    let dispatcher = dispatcher.clone();
                    let scope = scope_label_zh(&mem.scope);
                    let label = format!("记忆引用：{} ({scope})", mem.title);
                    let spoken = format!("在记忆设置中查看 {}（{scope}）", mem.title);
                    widget(
                        Chip::new(label)
                            .size(ControlSize::Small)
                            .accessible_name(spoken),
                    )
                    .on_cx(move |_, _: &Activate, _cx| {
                        if let Some(d) = &dispatcher {
                            d.dispatch(SettingsMsg::SetMemoryAutoSubtab("memories").into());
                            d.dispatch(
                                SettingsMsg::SelectSettingsSection(
                                    SettingsSection::MemoryAutomations,
                                )
                                .into(),
                            );
                        }
                    })
                })
                .collect();
            widget(horizontal_scroll_strip("记忆标签"))
                .children(
                    widget(
                        Stack::row(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(SpacingStep::Xxs, SpacingStep::Xxs),
                    )
                    .children(pills),
                )
                .into_any()
        },
    );

    let actions = actions_row(row, reveal, false);
    let reply_body = reveal
        .listen(widget(timeline_body_column(SpacingStep::Xs).hittable()))
        .children((body, memory_pills, actions));

    build_rail_row(
        AlignSpec::Baseline,
        icon,
        || false,
        || false,
        SpacingStep::Sm,
        SpacingStep::Xs,
        reply_body,
    )
}

fn step_row<P>(row: P, wb: Option<Store<WorkbenchStore>>) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let reveal = RevealState::new();
    let dispatcher = use_context::<DesktopDispatcher>();
    let initial_role = row.role().get_untracked();
    let initial_tone = row.tone().get_untracked();
    let expand_id = row.id().get_untracked();
    let top_row_id = expand_id.clone();
    let bottom_row_id = expand_id.clone();
    let inspect_id = expand_id.clone();
    let inspect_target = target_ids::timeline_inspect_target_id(&inspect_id);
    let copy_id = expand_id.clone();
    let copy_target = target_ids::timeline_copy_target_id(&copy_id);
    let retry_id = expand_id.clone();
    let retry_target = target_ids::timeline_retry_target_id(&retry_id);

    let connect_top = move || {
        wb.is_some_and(|w| {
            w.conversation().timeline().timeline_entries().with(|rows| {
                let Some(idx) = rows.iter().position(|r| r.id == top_row_id) else {
                    return false;
                };
                idx > 0 && rows[idx - 1].is_step()
            })
        })
    };

    let connect_bottom = move || {
        wb.is_some_and(|w| {
            let has_next_step = w.conversation().timeline().timeline_entries().with(|rows| {
                let Some(idx) = rows.iter().position(|r| r.id == bottom_row_id) else {
                    return Some(false);
                };
                if idx + 1 < rows.len() {
                    Some(rows[idx + 1].is_step())
                } else {
                    None
                }
            });
            match has_next_step {
                Some(connected) => connected,
                None => {
                    super::is_active_stream_visible(w)
                        && active_live_stream(w).is_some_and(|s| {
                            s.effective_segments()
                                .first()
                                .is_some_and(|seg| seg.kind.is_step())
                        })
                }
            }
        })
    };

    let icon = widget(
        IconGlyph::new(timeline_role_icon(initial_role))
            .size_role(TypeRole::Meta)
            .role(timeline_tone_icon_role(initial_tone))
            .decorative(),
    )
    .icon(move || timeline_role_icon(row.role().get()))
    .bind(move |glyph| {
        let tone = row.tone().get();
        glyph.style.foreground = Some(timeline_tone_icon_role(tone));
    });

    let keep_inspect_visible = matches!(
        initial_role,
        TimelineRole::Step(StepKind::Edit | StepKind::FileChange | StepKind::Read)
    );
    let inspect = bind_target(
        reveal_within(
            reveal,
            widget(row_action(tabler::LAYOUT_SIDEBAR_RIGHT, "在侧栏查看"))
                .visible(move || timeline_inspect_target_tab(row.role().get()).is_some())
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::TimelineInspect(inspect_id.clone()),
                    ));
                }),
            move || keep_inspect_visible,
        ),
        inspect_target,
    );

    let copy = bind_target(
        reveal_within(
            reveal,
            widget(row_action(tabler::COPY, "复制"))
                .visible(move || row.can_copy().get())
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineCopy(
                        copy_id.clone(),
                    )));
                }),
            || false,
        ),
        copy_target,
    );

    let retry = bind_target(
        widget(row_action(tabler::REFRESH, "重试"))
            .visible(move || {
                row.get().can_retry_error()
                    && wb.is_none_or(|w| active_conversation_capabilities(w).can_mutate_timeline)
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineRetry(
                    retry_id.clone(),
                )));
            }),
        retry_target,
    );

    let has_retry_btn =
        initial_role == TimelineRole::Step(StepKind::Error) && row.can_retry().get_untracked();
    let has_inspect_btn = timeline_inspect_target_tab(initial_role).is_some();
    let has_copy_btn = row.can_copy().get_untracked();

    let mut actions: Vec<AnyView> = Vec::new();
    if has_retry_btn {
        actions.push(retry.into_any());
    }
    if has_inspect_btn {
        actions.push(inspect.into_any());
    }
    if has_copy_btn {
        actions.push(copy.into_any());
    }
    let toggle_id = expand_id.clone();
    let toggle_target = target_ids::timeline_expand_target_id(&toggle_id);
    let head = build_step_header(
        StepHeaderProps {
            title_src: move || row.title().get(),
            detail_src: move || row.detail().get(),
            tone_src: move || row.tone().get(),
            weight_src: move || title_weight_for_role(row.role().get()),
            expandable_src: move || row.can_expand().get(),
            expanded_src: move || row.expanded().get(),
            trailing_actions: actions,
            header_target: Some(toggle_target),
        },
        move |_| {
            if row.can_expand().get_untracked()
                && let Some(dispatcher) = dispatcher.as_ref()
            {
                dispatcher
                    .dispatch(ConversationMsg::TimelineToggleExpand(toggle_id.clone()).into());
            }
        },
    );

    let is_edit_step = matches!(
        initial_role,
        TimelineRole::Step(StepKind::Edit | StepKind::FileChange)
    );
    let body_view = if is_edit_step {
        let md_for_diff = row;
        let inline_hunks = move || {
            let md = md_for_diff.markdown().get();
            DiffHunk::parse_unified(&md)
        };
        dynamic(
            move || !inline_hunks().is_empty(),
            move |&has_diff| {
                if has_diff {
                    let hunks = inline_hunks();
                    widget(
                        ScrollView::new(ScrollAxes::Vertical)
                            .label("文件修改预览")
                            .with_layout(|layout| {
                                layout.width = Some(LengthSpec::Fill);
                                layout.min_width = Some(LengthSpec::Px(0.0));
                                layout.min_height = Some(LengthSpec::Px(0.0));
                                layout.max_height = Some(LengthSpec::Px(space::XXXL * 14.0));
                                layout.allow_shrink = true;
                            }),
                    )
                    .children(widget(
                        DiffView::new(hunks)
                            .review_actions(DiffReviewActions::None)
                            .layout(DiffLayout::Unified),
                    ))
                    .into_any()
                } else {
                    markdown_view(row, initial_role).into_any()
                }
            },
        )
        .into_any()
    } else {
        markdown_view(row, initial_role).into_any()
    };

    let detail = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .visible(move || row.get().body_visible())
    .children(body_view);

    let step_body = reveal
        .listen(widget(timeline_body_column(SpacingStep::Xs).hittable()))
        .children((head, detail));

    build_rail_row(
        AlignSpec::Start,
        icon,
        connect_top,
        connect_bottom,
        SpacingStep::Xs,
        SpacingStep::Xs,
        step_body,
    )
}

/// Actions keep their layout space and reveal on hover/focus so text never shifts.
fn actions_row<P>(row: P, reveal: RevealState, trailing: bool) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let quote_id = row.id().get_untracked();
    let copy_id = quote_id.clone();
    let edit_id = quote_id.clone();
    let retry_id = quote_id.clone();
    let regen_id = quote_id.clone();
    let fork_id = quote_id.clone();
    let restore_target = target_ids::timeline_restore_checkpoint_target_id(&quote_id);
    let quote_target = target_ids::timeline_quote_target_id(&quote_id);
    let copy_target = target_ids::timeline_copy_target_id(&copy_id);
    let edit_target = target_ids::timeline_edit_target_id(&edit_id);
    let retry_target = target_ids::timeline_retry_target_id(&retry_id);
    let regen_target = target_ids::timeline_regenerate_target_id(&regen_id);
    let fork_target = target_ids::timeline_fork_target_id(&fork_id);

    let wb = use_context::<Store<WorkbenchStore>>();
    let can_mutate = move || {
        wb.is_none_or(|w| active_conversation_capabilities(w).can_mutate_timeline)
    };

    let can_edit = move || can_mutate() && row.get().can_edit();
    let can_restore_checkpoint = move || can_mutate() && row.get().can_restore_checkpoint();
    let can_retry = move || {
        let entry = row.get();
        can_mutate() && entry.can_retry && !entry.is_step()
    };
    let can_regenerate = move || can_mutate() && row.get().can_regenerate();

    let quote = bind_target(
        widget(row_action(tabler::QUOTE, "引用"))
            .visible(move || can_mutate() && row.can_copy().get())
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineQuote(
                    quote_id.clone(),
                )));
            }),
        quote_target,
    );
    let copy = bind_target(
        widget(row_action(tabler::COPY, "复制"))
            .visible(move || row.can_copy().get())
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineCopy(
                    copy_id.clone(),
                )));
            }),
        copy_target,
    );
    let edit = bind_target(
        widget(row_action(tabler::PENCIL, "编辑并重发"))
            .visible(can_edit)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineStartEdit(
                    edit_id.clone(),
                )));
            }),
        edit_target,
    );
    let retry = bind_target(
        widget(row_action(tabler::REFRESH, "重试"))
            .visible(can_retry)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineRetry(
                    retry_id.clone(),
                )));
            }),
        retry_target,
    );
    let regenerate = bind_target(
        widget(row_action(tabler::REFRESH, "重新生成"))
            .visible(can_regenerate)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineRegenerate(
                    regen_id.clone(),
                )));
            }),
        regen_target,
    );
    let fork = bind_target(
        widget(row_action(tabler::GIT_FORK, "从此处分叉会话"))
            .visible(move || row.can_branch().get())
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(ConversationMsg::TimelineFork(
                    fork_id.clone(),
                )));
            }),
        fork_target,
    );
    let restore_checkpoint = bind_target(
        widget(
            Button::new("恢复代码")
                .kind(ButtonKind::Text)
                .size(ControlSize::Small)
                .icon(tabler::HISTORY),
        )
        .visible(can_restore_checkpoint)
        .on_cx(move |_, _: &Activate, cx| {
            if let Some(turn_id) = row.checkpoint_turn_id().get_untracked()
                && !turn_id.is_empty()
            {
                cx.dispatch_program_all(DesktopMessage::from(
                    ConversationMsg::RequestRestoreCodeCheckpoint(turn_id),
                ));
            }
        }),
        restore_target,
    );

    let id_for_last = row.id().get_untracked();
    let role_for_last = row.role().get_untracked();
    let is_last_reply_row = move || {
        role_for_last == TimelineRole::Reply
            && wb.is_some_and(|w| {
                w.conversation().timeline().timeline_entries().with(|rows| {
                    rows.iter()
                        .rev()
                        .find(|r| r.role == TimelineRole::Reply)
                        .is_some_and(|r| r.id == id_for_last)
                })
            })
    };

    let mut bar = Stack::row(0.0)
        .gap_step(SpacingRole::IconTools)
        .align(AlignSpec::Center)
        .shrink(0.0);
    if trailing {
        bar = bar.justify(JustifySpec::End);
    }
    reveal_within(
        reveal,
        widget(bar)
            .visible(move || {
                let entry = row.get();
                if can_mutate() {
                    entry.has_actions()
                } else {
                    entry.can_copy || entry.can_branch
                }
            })
            .children((
                quote,
                copy,
                edit,
                retry,
                regenerate,
                fork,
                restore_checkpoint,
            )),
        is_last_reply_row,
    )
}
