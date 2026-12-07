use std::collections::BTreeMap;
use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::Icon;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, El, IntoView, Signal, Store, StorePath, disclosure_toggle, dynamic, signal,
    status_badge, use_context, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, DiffLayout, DiffReviewActions, DiffView,
    FocusWithinChanged, IconButton, IconGlyph, JustifySpec, LengthSpec, MarkdownBlock,
    NativeMarkdown, NodeStyle, PointerHoverChanged, PositionSpec, RichTextEvent, ScrollAxes,
    ScrollView, SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::{
    BorderWidth, HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken,
    TypeRole,
};

use crate::messages::{ConversationMsg, SettingsMsg};
use crate::panels::timeline_icon_disc;
use crate::store::{
    ConversationStoreStoreFields, SettingsSection, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};
use crate::timeline::{
    StepKind, TimelineEntryRow, TimelineEntryRowStoreFields, TimelineRole, TimelineTone,
};
use crate::view::DesktopDispatcher;

/// Widest a user bubble grows before it wraps.
pub(crate) const BUBBLE_MAX_WIDTH: f32 = 620.0;

#[derive(Clone, Copy)]
struct Reveal {
    hovered: Signal<bool>,
    focused: Signal<bool>,
}

impl Reveal {
    fn new() -> Self {
        Self {
            hovered: signal(false),
            focused: signal(false),
        }
    }

    fn shown(self) -> bool {
        self.hovered.get() || self.focused.get()
    }

    fn listen<C: nana_ui::runtime::ComponentView>(self, row: El<C>) -> El<C> {
        row.on(move |event: &PointerHoverChanged| {
            self.hovered.set_if_changed(event.hovered);
        })
        .on(move |event: &FocusWithinChanged| {
            self.focused.set_if_changed(event.focused);
        })
    }
}

pub fn build_timeline_row<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let wb = use_context::<Store<WorkbenchStore>>();
    let row_id = row.id().get_untracked();
    let role = TimelineRole::from_parts(
        &row.role_kind().get_untracked(),
        &row.step_kind().get_untracked(),
    );
    let inner = match role {
        TimelineRole::User => user_row(row).into_any(),
        TimelineRole::Reply => rail_row(row, false, reply_body(row)).into_any(),
        TimelineRole::Step(_) | TimelineRole::Group => {
            rail_row(row, true, step_body(row)).into_any()
        }
    };
    let match_row_id = row_id.clone();
    let excerpt_source = row.markdown();
    let match_badge = when(
        move || {
            wb.is_some_and(|w| {
                let conv = w.conversation();
                conv.search_open().get()
                    && conv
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
                    let matches = conv.search_match_ids().get();
                    let idx = conv.search_active_index().get();
                    matches.get(idx).is_some_and(|id| id == &badge_id)
                });
                Arc::<str>::from(if is_active { "当前匹配" } else { "匹配项" })
            })
            .tone(StatusTone::Info)
            .compact(true);
            let excerpt_view = dynamic(
                move || {
                    let query = wb
                        .map(|w| w.conversation().search_query().get())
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
    widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .radius(RadiusTier::Sm),
    )
    .bind(move |stack| {
        let mut ring_width = 0.0;
        if let Some(wb) = wb {
            let conv = wb.conversation();
            if conv.search_open().get() {
                let matches = conv.search_match_ids().get();
                if let Some(pos) = matches.iter().position(|id| id == &ring_row_id) {
                    let active_idx = conv.search_active_index().get();
                    ring_width = if pos == active_idx { 2.0 } else { HAIRLINE };
                }
            }
        }
        let base = Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .radius(RadiusTier::Sm)
            .ring(SemanticColorRole::Accent, ring_width);
        *stack = base;
    })
    .children((match_badge, inner))
}

fn extract_search_excerpt(markdown: &str, query: &str) -> Option<(String, String, String)> {
    let trimmed_query = query.trim();
    if trimmed_query.is_empty() {
        return None;
    }
    let query_lower: Vec<char> = trimmed_query
        .chars()
        .flat_map(char::to_lowercase)
        .collect();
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

fn entry_frame(gap: impl Into<SpacingStep>) -> Stack {
    Stack::column(0.0)
        .gap_step(gap)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
        .with_layout(|layout| {
            layout.position = PositionSpec::Relative;
            layout.theme.padding_top = Some(ThemeToken::Space(SpacingStep::Sm).into());
            layout.theme.padding_bottom = Some(ThemeToken::Space(SpacingStep::Sm).into());
        })
}

fn body_column(gap: impl Into<SpacingStep>) -> Stack {
    Stack::column(0.0)
        .gap_step(gap)
        .grow(1.0)
        .shrink(1.0)
        .width(LengthSpec::Px(0.0))
        .min_width(LengthSpec::Px(0.0))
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
    if matches!(role, TimelineRole::Step(_) | TimelineRole::Group) {
        style.foreground = Some(SemanticColorRole::Muted);
    }
    style
}

fn apply_inline_images_to_md(
    md: &mut NativeMarkdown,
    images: &BTreeMap<String, (String, u32, u32)>,
) {
    for (src, (slot, width, height)) in images {
        let _ = md.resolve_image(src, slot.as_str(), *width, *height);
    }
}

fn attach_markdown_events(view: El<NativeMarkdown>) -> El<NativeMarkdown> {
    view.on_cx(|_, ev: &RichTextEvent, cx| match ev {
        RichTextEvent::LinkActivated(url) => {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::ActivateMarkdownLink(url.to_string()),
            ));
        }
        RichTextEvent::ImageActivated(image) => {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::OpenMarkdownImage {
                    source: image.source.clone(),
                    alt: image.alt.clone(),
                },
            ));
        }
        RichTextEvent::DiagramActivated(diagram) => {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::OpenMarkdownDiagram {
                    source: diagram.source.to_string(),
                },
            ));
        }
        RichTextEvent::SelectionChanged(_) => {}
    })
}

fn artifact_kind_for_language(lang_label: &str) -> Option<&'static str> {
    match lang_label.trim().to_ascii_lowercase().as_str() {
        "html" | "htm" => Some("html"),
        "svg" => Some("svg"),
        "mermaid" => Some("mermaid"),
        _ => None,
    }
}

fn render_code_block_header_actions<F>(
    lang_label: String,
    source_fn: F,
    copy_target_id: String,
    preview_target_id: String,
) -> AnyView
where
    F: Fn() -> String + Clone + Send + 'static,
{
    let copy_source_fn = source_fn.clone();
    let copy_btn = bind_target_dynamic(
        widget(row_action(tabler::COPY, "复制代码")).on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                ConversationMsg::CopyMarkdownCode(copy_source_fn()),
            ));
        }),
        copy_target_id,
    );
    let preview_kind = artifact_kind_for_language(&lang_label);
    let preview_btn = preview_kind.map(|kind| {
        let preview_source_fn = source_fn.clone();
        if kind == "mermaid" {
            let title = format!("{} 产物预览", lang_label.to_uppercase());
            bind_target_dynamic(
                widget(row_action(tabler::EYE, "预览产物")).on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        ConversationMsg::OpenArtifactPreview {
                            title: title.clone(),
                            kind: kind.to_owned(),
                            source: preview_source_fn(),
                        },
                    ));
                }),
                preview_target_id,
            )
        } else {
            bind_target_dynamic(
                widget(row_action(tabler::WORLD, "在浏览器中预览")).on_cx(
                    move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ConversationMsg::OpenArtifactInBrowser {
                                kind: kind.to_owned(),
                                source: preview_source_fn(),
                            },
                        ));
                    },
                ),
                preview_target_id,
            )
        }
    });

    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    );
    if let Some(preview_btn) = preview_btn {
        header
            .children((
                widget(
                    Text::new(lang_label)
                        .role(TypeRole::Meta)
                        .color(SemanticColorRole::Muted),
                ),
                widget(Stack::spacer()),
                preview_btn,
                copy_btn,
            ))
            .into_any()
    } else {
        header
            .children((
                widget(
                    Text::new(lang_label)
                        .role(TypeRole::Meta)
                        .color(SemanticColorRole::Muted),
                ),
                widget(Stack::spacer()),
                copy_btn,
            ))
            .into_any()
    }
}

fn render_code_block_card(
    language: Option<String>,
    source: String,
    code_style: NodeStyle,
    scope_key: &str,
) -> AnyView {
    let lang_label = language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("code")
        .to_owned();
    let copy_target_id = target_ids::markdown_code_copy_target_id(scope_key);
    let preview_target_id = target_ids::markdown_artifact_preview_target_id(scope_key);
    let header_source = source.clone();
    let header = render_code_block_header_actions(
        lang_label,
        move || header_source.clone(),
        copy_target_id,
        preview_target_id,
    );

    let code_md = attach_markdown_events(widget(
        NativeMarkdown::from_blocks([MarkdownBlock::Code { language, source }]).style(code_style),
    ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((header, code_md))
    .into_any()
}

fn render_markdown_block_list(
    blocks: &[MarkdownBlock],
    block_style: &NodeStyle,
    imgs: &BTreeMap<String, (String, u32, u32)>,
    scope_prefix: &str,
) -> Vec<AnyView> {
    let mut children: Vec<AnyView> = Vec::new();
    let mut prose_blocks: Vec<MarkdownBlock> = Vec::new();
    let mut code_block_idx = 0usize;

    let flush_prose = |prose: &mut Vec<MarkdownBlock>, out: &mut Vec<AnyView>| {
        if prose.is_empty() {
            return;
        }
        let mut md = NativeMarkdown::from_blocks(std::mem::take(prose)).style(block_style.clone());
        apply_inline_images_to_md(&mut md, imgs);
        out.push(attach_markdown_events(widget(md)).into_any());
    };

    for block in blocks {
        match block {
            MarkdownBlock::Code { language, source } => {
                flush_prose(&mut prose_blocks, &mut children);
                let mut code_style = block_style.clone();
                code_style.layout_mut().width = Some(LengthSpec::Fill);
                let scope_key = format!("{scope_prefix}.{code_block_idx}");
                code_block_idx += 1;
                children.push(render_code_block_card(
                    language.clone(),
                    source.clone(),
                    code_style,
                    &scope_key,
                ));
            }
            other => prose_blocks.push(other.clone()),
        }
    }
    flush_prose(&mut prose_blocks, &mut children);
    children
}

pub(crate) fn render_markdown_content<S>(
    source: S,
    style: NodeStyle,
    wb: Option<Store<WorkbenchStore>>,
    scope_id: impl Into<String>,
) -> impl IntoView
where
    S: Fn() -> String + Clone + Send + 'static,
{
    let parse_cache: Arc<std::sync::Mutex<(String, Arc<Vec<MarkdownBlock>>)>> =
        Arc::new(std::sync::Mutex::new((String::new(), Arc::new(Vec::new()))));
    let cached_blocks = move |src: &str| -> Arc<Vec<MarkdownBlock>> {
        let mut guard = parse_cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0 != src {
            let parsed = NativeMarkdown::parse(src);
            guard.0 = src.to_owned();
            guard.1 = Arc::new(parsed.blocks().to_vec());
        }
        Arc::clone(&guard.1)
    };
    let cached_has_code = cached_blocks.clone();
    let cached_settled = cached_blocks.clone();
    let cached_tail_key = cached_blocks.clone();
    let cached_tail_header = cached_blocks.clone();
    let cached_tail_init = cached_blocks.clone();
    let cached_tail_bind = cached_blocks.clone();
    let cached_tail_prose_init = cached_blocks.clone();
    let cached_tail_prose_bind = cached_blocks;

    let has_code_source = source.clone();
    let source_no_code = source.clone();
    let source_with_code = source;
    let style_no_code = style.clone();
    let style_with_code = style;
    let scope_prefix: String = scope_id.into();

    dynamic(
        move || {
            let src = has_code_source();
            cached_has_code(&src)
                .iter()
                .any(|block| matches!(block, MarkdownBlock::Code { .. }))
        },
        move |has_code| {
            if !*has_code {
                let source_fn = source_no_code.clone();
                let initial = source_fn();
                let mut last_source = initial.clone();
                let mut last_images = wb
                    .map(|w| w.conversation().inline_markdown_images().get_untracked())
                    .unwrap_or_default();
                let mut initial_md = NativeMarkdown::parse(&initial).style(style_no_code.clone());
                apply_inline_images_to_md(&mut initial_md, &last_images);
                attach_markdown_events(widget(initial_md).bind(move |md| {
                    let next = source_fn();
                    let imgs = wb
                        .map(|w| w.conversation().inline_markdown_images().get())
                        .unwrap_or_default();
                    if next != last_source {
                        let mut parsed = NativeMarkdown::parse(&next).style(md.style.clone());
                        apply_inline_images_to_md(&mut parsed, &imgs);
                        *md = parsed;
                        last_source = next;
                        last_images = imgs;
                    } else if imgs != last_images {
                        apply_inline_images_to_md(md, &imgs);
                        last_images = imgs;
                    }
                }))
                .into_any()
            } else {
                // Split settled prefix blocks from the trailing streaming block so
                // appended tokens never destroy/rebuild already-settled blocks/code cards.
                let source_settled = source_with_code.clone();
                let source_tail = source_with_code.clone();
                let settled_style = style_with_code.clone();
                let tail_style = style_with_code.clone();
                let settled_scope = scope_prefix.clone();
                let tail_scope = scope_prefix.clone();
                let settled_blocks_fn = cached_settled.clone();
                let tail_key_blocks_fn = cached_tail_key.clone();
                let tail_header_blocks_fn = cached_tail_header.clone();
                let tail_init_blocks_fn = cached_tail_init.clone();
                let tail_bind_blocks_fn = cached_tail_bind.clone();
                let tail_prose_init_fn = cached_tail_prose_init.clone();
                let tail_prose_bind_fn = cached_tail_prose_bind.clone();

                let settled_view = dynamic(
                    move || {
                        let src = source_settled();
                        let blocks = settled_blocks_fn(&src);
                        let prefix_len = blocks.len().saturating_sub(1);
                        let imgs = wb
                            .map(|w| w.conversation().inline_markdown_images().get())
                            .unwrap_or_default();
                        (prefix_len, imgs)
                    },
                    {
                        let settled_blocks_render = cached_settled.clone();
                        let source_settled_render = source_with_code.clone();
                        move |(prefix_len, imgs): &(usize, std::collections::BTreeMap<String, (String, u32, u32)>)| {
                            let prefix_len: usize = *prefix_len;
                            if prefix_len == 0 {
                                return widget(Stack::column(0.0)).into_any();
                            }
                            let src = source_settled_render();
                            let blocks = settled_blocks_render(&src);
                            let safe_len = prefix_len.min(blocks.len());
                            let prefix_blocks = &blocks[..safe_len];
                            let children = render_markdown_block_list(
                                prefix_blocks,
                                &settled_style,
                                imgs,
                                &settled_scope,
                            );
                            let is_shrink = settled_style.layout.width == Some(LengthSpec::Shrink);
                            let col = if is_shrink {
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Sm)
                                    .width(LengthSpec::Shrink)
                                    .min_width(LengthSpec::Px(0.0))
                            } else {
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Sm)
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0))
                            };
                            widget(col).children(children).into_any()
                        }
                    },
                );

                let tail_source_key = source_tail.clone();
                let tail_view = dynamic(
                    move || {
                        let src = tail_source_key();
                        let blocks = tail_key_blocks_fn(&src);
                        let tail_idx = blocks.len().saturating_sub(1);
                        match blocks.last() {
                            Some(MarkdownBlock::Code { language, .. }) => {
                                (true, language.clone(), tail_idx)
                            }
                            Some(_) => (false, None, tail_idx),
                            None => (false, None, 0),
                        }
                    },
                    move |(is_code, code_lang, tail_idx)| {
                        let src_for_bind = source_tail.clone();
                        let src_for_header = source_tail.clone();
                        let block_style = tail_style.clone();
                        if *is_code {
                            let lang_opt = code_lang.clone();
                            let lang_label = lang_opt
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("code")
                                .to_owned();
                            let scope_key = format!("{tail_scope}.tail-{tail_idx}");
                            let copy_target_id = target_ids::markdown_code_copy_target_id(&scope_key);
                            let preview_target_id =
                                target_ids::markdown_artifact_preview_target_id(&scope_key);
                            let header_blocks = tail_header_blocks_fn.clone();
                            let header = render_code_block_header_actions(
                                lang_label,
                                move || {
                                    let blocks = header_blocks(&src_for_header());
                                    match blocks.last() {
                                        Some(MarkdownBlock::Code { source, .. }) => source.clone(),
                                        _ => String::new(),
                                    }
                                },
                                copy_target_id,
                                preview_target_id,
                            );
                            let mut code_style = block_style.clone();
                            code_style.layout_mut().width = Some(LengthSpec::Fill);
                            let initial_tail = tail_init_blocks_fn(&src_for_bind())
                                .last()
                                .cloned()
                                .into_iter()
                                .collect::<Vec<_>>();
                            let bind_blocks = tail_bind_blocks_fn.clone();
                            let code_md = attach_markdown_events(
                                widget(
                                    NativeMarkdown::from_blocks(initial_tail)
                                        .style(code_style.clone()),
                                )
                                .bind(move |md| {
                                    let blocks = bind_blocks(&src_for_bind());
                                    if let Some(last) = blocks.last() {
                                        *md = NativeMarkdown::from_blocks([last.clone()])
                                            .style(code_style.clone());
                                    }
                                }),
                            );
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xxs)
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((header, code_md))
                            .into_any()
                        } else {
                            let initial_src = src_for_bind();
                            let initial_last = tail_prose_init_fn(&initial_src)
                                .last()
                                .cloned()
                                .into_iter()
                                .collect::<Vec<_>>();
                            let mut initial_md =
                                NativeMarkdown::from_blocks(initial_last).style(block_style.clone());
                            if let Some(wb_store) = wb {
                                let imgs = wb_store.conversation().inline_markdown_images().get_untracked();
                                apply_inline_images_to_md(&mut initial_md, &imgs);
                            }
                            let bind_prose = tail_prose_bind_fn.clone();
                            attach_markdown_events(widget(initial_md).bind(move |md| {
                                let blocks = bind_prose(&src_for_bind());
                                let last_block =
                                    blocks.last().cloned().into_iter().collect::<Vec<_>>();
                                let mut next =
                                    NativeMarkdown::from_blocks(last_block).style(block_style.clone());
                                if let Some(wb_store) = wb {
                                    let imgs = wb_store.conversation().inline_markdown_images().get();
                                    apply_inline_images_to_md(&mut next, &imgs);
                                }
                                *md = next;
                            }))
                            .into_any()
                        }
                    },
                );

                let is_shrink = style_with_code.layout.width == Some(LengthSpec::Shrink);
                let col = if is_shrink {
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .width(LengthSpec::Shrink)
                        .min_width(LengthSpec::Px(0.0))
                } else {
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0))
                };
                widget(col).children((settled_view, tail_view)).into_any()
            }
        },
    )
}

fn markdown_view<P>(row: P, role: TimelineRole) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let wb = use_context::<Store<WorkbenchStore>>();
    let row_id = row.id().get_untracked();
    render_markdown_content(
        move || row.markdown().get(),
        timeline_markdown_style(role),
        wb,
        row_id,
    )
}

fn inspect_target_tab(role: TimelineRole) -> Option<WorkbenchTab> {
    match role {
        TimelineRole::Step(StepKind::Edit | StepKind::FileChange) => Some(WorkbenchTab::Diff),
        TimelineRole::Step(StepKind::Read | StepKind::Search) => Some(WorkbenchTab::Files),
        TimelineRole::Step(StepKind::Run) => Some(WorkbenchTab::Terminal),
        TimelineRole::Step(StepKind::Agent) => Some(WorkbenchTab::Subagents),
        TimelineRole::Step(StepKind::Web) => Some(WorkbenchTab::Browser),
        _ => None,
    }
}

fn user_row<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let reveal = Reveal::new();
    let bubble = Stack::column(0.0)
        .padding_step(SpacingStep::Xl, SpacingStep::Md)
        .surface(SemanticColorRole::AccentSoft)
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

    reveal
        .listen(widget(
            entry_frame(SpacingStep::Xs)
                .align(AlignSpec::End)
                .hittable(),
        ))
        .children((
            widget(Stack::bar(0.0).justify(JustifySpec::End))
                .children(widget(bubble).children(body)),
            actions,
        ))
}

fn reply_body<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let reveal = Reveal::new();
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
            let pills: Vec<AnyView> = items
                .into_iter()
                .take(4)
                .map(|mem| {
                    let dispatcher = dispatcher.clone();
                    let label = format!("记忆引用：{} ({})", mem.title, mem.scope);
                    widget(
                        Button::new(label)
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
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
                    .into_any()
                })
                .collect();
            widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xs)
                    .padding_step(SpacingStep::Xxs, SpacingStep::Xxs)
                    .wrap(true),
            )
            .children(pills)
            .into_any()
        },
    );

    let actions = actions_row(row, reveal, false);

    reveal
        .listen(widget(body_column(SpacingStep::Xs).hittable()))
        .children((body, memory_pills, actions))
}

/// `[rail | body]`, with the 1px rail line behind process steps so
/// consecutive steps read as one thread.
fn rail_row<P, B: IntoView>(row: P, line: bool, body: B) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let initial_role = TimelineRole::from_parts(
        &row.role_kind().get_untracked(),
        &row.step_kind().get_untracked(),
    );
    let initial_tone = TimelineTone::from_key(&row.tone().get_untracked());
    let initial_icon_color = match initial_role {
        TimelineRole::Reply => SemanticColorRole::Accent,
        _ => initial_tone.icon_role(),
    };

    let rail_line = widget(
        Stack::column(0.0)
            .surface(SemanticColorRole::Border)
            .with_layout(|layout| {
                layout.position = PositionSpec::Absolute;
                layout.offset_top = Some(LengthSpec::Px(0.0));
                layout.offset_bottom = Some(LengthSpec::Px(0.0));
                layout.theme.offset_left = Some(
                    ThemeExpr::token(ThemeToken::Control(ControlSize::Small))
                        .scaled(0.5)
                        .plus(
                            ThemeExpr::token(ThemeToken::Border(BorderWidth::Hairline))
                                .scaled(-0.5),
                        ),
                );
                layout.theme.width = Some(ThemeToken::Border(BorderWidth::Hairline).into());
            }),
    )
    .visible(line);

    let node = widget(timeline_icon_disc()).children(
        widget(
            IconGlyph::new(initial_role.icon())
                .size_role(TypeRole::Meta)
                .role(initial_icon_color)
                .decorative(),
        )
        .icon(move || {
            TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get()).icon()
        })
        .bind(move |glyph| {
            let role = TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get());
            let tone = TimelineTone::from_key(&row.tone().get());
            glyph.style.foreground = Some(match role {
                TimelineRole::Reply => SemanticColorRole::Accent,
                _ => tone.icon_role(),
            });
        }),
    );

    let rail = widget(
        Stack::column(0.0)
            .align(AlignSpec::Center)
            .shrink(0.0)
            .with_layout(|layout| {
                layout.theme.width = Some(ThemeToken::Control(ControlSize::Small).into());
                layout.theme.min_height = Some(ThemeToken::Control(ControlSize::Small).into());
            }),
    )
    .children(node);

    widget(
        Stack::row(0.0)
            .align(AlignSpec::Start)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.position = PositionSpec::Relative;
                layout.theme.padding_top = Some(ThemeToken::Space(SpacingStep::Sm).into());
                layout.theme.padding_bottom = Some(ThemeToken::Space(SpacingStep::Sm).into());
            }),
    )
    .children((rail_line, rail, body))
}

fn step_body<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let reveal = Reveal::new();
    let dispatcher = use_context::<DesktopDispatcher>();
    let initial_role = TimelineRole::from_parts(
        &row.role_kind().get_untracked(),
        &row.step_kind().get_untracked(),
    );
    let expand_id = row.id().get_untracked();
    let inspect_id = expand_id.clone();
    let inspect_target = target_ids::timeline_inspect_target_id(&inspect_id);
    let copy_id = expand_id.clone();
    let copy_target = target_ids::timeline_copy_target_id(&copy_id);
    let retry_id = expand_id.clone();
    let retry_target = target_ids::timeline_retry_target_id(&retry_id);

    let make_preview = move || {
        let mut preview_text = Text::new("")
            .role(TypeRole::Meta)
            .color(SemanticColorRole::Muted)
            .truncating();
        {
            let layout = preview_text.style.layout_mut();
            layout.flex_shrink = Some(1.0);
            layout.min_width = Some(LengthSpec::Px(0.0));
        }
        widget(preview_text)
            .value(move || row.detail().get())
            .visible(move || !row.detail().get().is_empty() && !row.expanded().get())
    };

    let local_expanded = signal(false);
    let title_and_preview = dynamic(
        move || row.can_expand().get() || !row.detail().get().trim().is_empty(),
        move |expandable| {
            if *expandable {
                let toggle_id = expand_id.clone();
                let toggle_target = target_ids::timeline_expand_target_id(&toggle_id);
                let toggle_dispatcher = dispatcher.clone();
                let toggle = disclosure_toggle(
                    move || Arc::<str>::from(row.title().get()),
                    move || {
                        if row.can_expand().get() {
                            row.expanded().get()
                        } else {
                            local_expanded.get()
                        }
                    },
                )
                .trailing(
                    widget(Stack::row(0.0).shrink(1.0).min_width(LengthSpec::Px(0.0)))
                        .children(make_preview()),
                )
                .on_toggle(move |_| {
                    if row.can_expand().get_untracked() {
                        if let Some(dispatcher) = toggle_dispatcher.as_ref() {
                            dispatcher.dispatch(
                                ConversationMsg::TimelineToggleExpand(toggle_id.clone()).into(),
                            );
                        }
                    } else {
                        local_expanded.set(!local_expanded.get_untracked());
                    }
                });
                bind_target(
                    widget(
                        Stack::row(0.0)
                            .grow(1.0)
                            .shrink(1.0)
                            .width(LengthSpec::Px(0.0))
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children(toggle),
                    toggle_target,
                )
                .into_any()
            } else {
                let mut title_text = Text::new("").role(TypeRole::Body).truncating();
                {
                    let layout = title_text.style.layout_mut();
                    layout.flex_shrink = Some(1.0);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                }
                let title_view =
                    widget(title_text)
                        .value(move || row.title().get())
                        .bind(move |text| {
                            let role = TimelineRole::from_parts(
                                &row.role_kind().get(),
                                &row.step_kind().get(),
                            );
                            let tone = TimelineTone::from_key(&row.tone().get());
                            text.style = text.style.clone().type_weight(title_weight(role));
                            text.style.foreground = Some(tone.title_role());
                        });
                widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Md)
                        .align(AlignSpec::Center)
                        .grow(1.0)
                        .shrink(1.0)
                        .width(LengthSpec::Px(0.0))
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    title_view,
                    widget(
                        Stack::row(0.0)
                            .grow(1.0)
                            .shrink(1.0)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children(make_preview()),
                ))
                .into_any()
            }
        },
    );

    let inspect = bind_target(
        widget(row_action(tabler::LAYOUT_SIDEBAR_RIGHT, "在侧栏查看"))
            .visible(move || {
                let role = TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get());
                inspect_target_tab(role).is_some()
            })
            .bind(move |button| {
                let role = TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get());
                let keep_visible = matches!(
                    role,
                    TimelineRole::Step(StepKind::Edit | StepKind::FileChange | StepKind::Read)
                );
                let opacity = if keep_visible || reveal.shown() {
                    1.0
                } else {
                    0.0
                };
                button.style.layout_mut().opacity = Some(opacity);
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineInspect(inspect_id.clone()),
                ));
            }),
        inspect_target,
    );

    let copy = bind_target(
        widget(row_action(tabler::COPY, "复制"))
            .visible(move || row.can_copy().get())
            .bind(move |button| {
                let opacity = if reveal.shown() { 1.0 } else { 0.0 };
                button.style.layout_mut().opacity = Some(opacity);
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineCopy(copy_id.clone()),
                ));
            }),
        copy_target,
    );

    let retry = bind_target(
        widget(row_action(tabler::REFRESH, "重试"))
            .visible(move || {
                let role = TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get());
                role == TimelineRole::Step(StepKind::Error) && row.can_retry().get()
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineRetry(retry_id.clone()),
                ));
            }),
        retry_target,
    );

    let head = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Md)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.theme.min_height = Some(ThemeToken::Control(ControlSize::Small).into());
            }),
    )
    .children((title_and_preview, retry, inspect, copy));

    let is_edit_step = matches!(
        initial_role,
        TimelineRole::Step(StepKind::Edit | StepKind::FileChange)
    );
    let body_view = if is_edit_step {
        let md_for_diff = row;
        let inline_hunks = move || {
            let md = md_for_diff.markdown().get();
            crate::app::turn::parse_unified_diff_to_hunks(&md)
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
                                layout.max_height = Some(LengthSpec::Px(220.0));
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
    .visible(move || {
        let has_md = !row.markdown().get().trim().is_empty();
        let has_detail = !row.detail().get().trim().is_empty();
        let expanded = if row.can_expand().get() {
            row.expanded().get()
        } else {
            local_expanded.get()
        };
        (has_md && (expanded || !row.can_expand().get())) || (!has_md && has_detail && expanded)
    })
    .children((
        when(
            move || row.markdown().get().trim().is_empty() && !row.detail().get().trim().is_empty(),
            move || {
                widget(
                    Text::new("")
                        .role(TypeRole::Meta)
                        .color(SemanticColorRole::Muted),
                )
                .value(move || row.detail().get())
                .into_any()
            },
        ),
        body_view,
    ));

    reveal
        .listen(widget(body_column(SpacingStep::Xs).hittable()))
        .children((head, detail))
}

fn title_weight(role: TimelineRole) -> TextWeight {
    match role {
        TimelineRole::Group => TextWeight::Medium,
        TimelineRole::Step(kind) if kind.is_process() => TextWeight::Medium,
        _ => TextWeight::Semibold,
    }
}

pub(crate) fn row_action(icon: Icon, label: &'static str) -> IconButton {
    IconButton::tool(icon, label).with_tooltip(label)
}

/// Actions keep their layout space and reveal on hover/focus so text never shifts.
fn actions_row<P>(row: P, reveal: Reveal, trailing: bool) -> impl IntoView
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

    let can_edit = move || row.role_kind().get() == "user" && row.user_turn_index().get().is_some();
    let can_restore_checkpoint = move || {
        row.checkpoint_turn_id()
            .get()
            .as_deref()
            .is_some_and(|id| !id.is_empty())
            && row.checkpoint_file_count().get() > 0
    };
    let can_retry = move || {
        let role = TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get());
        row.role_kind().get() != "user"
            && row.can_retry().get()
            && !matches!(role, TimelineRole::Step(_) | TimelineRole::Group)
    };
    let can_regenerate = move || {
        row.role_kind().get() == "reply"
            && !row.markdown().get().trim().is_empty()
            && row.user_turn_index().get().is_some()
    };

    let quote = bind_target(
        widget(row_action(tabler::QUOTE, "引用"))
            .visible(move || row.can_copy().get())
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineQuote(quote_id.clone()),
                ));
            }),
        quote_target,
    );
    let copy = bind_target(
        widget(row_action(tabler::COPY, "复制"))
            .visible(move || row.can_copy().get())
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineCopy(copy_id.clone()),
                ));
            }),
        copy_target,
    );
    let edit = bind_target(
        widget(row_action(tabler::PENCIL, "编辑并重发"))
            .visible(can_edit)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineStartEdit(edit_id.clone()),
                ));
            }),
        edit_target,
    );
    let retry = bind_target(
        widget(row_action(tabler::REFRESH, "重试"))
            .visible(can_retry)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineRetry(retry_id.clone()),
                ));
            }),
        retry_target,
    );
    let regenerate = bind_target(
        widget(row_action(tabler::REFRESH, "重新生成"))
            .visible(can_regenerate)
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineRegenerate(regen_id.clone()),
                ));
            }),
        regen_target,
    );
    let fork = bind_target(
        widget(row_action(tabler::GIT_FORK, "从此处分叉会话"))
            .visible(move || row.can_branch().get())
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::TimelineFork(fork_id.clone()),
                ));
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
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    ConversationMsg::RequestRestoreCodeCheckpoint(turn_id),
                ));
            }
        }),
        restore_target,
    );

    let wb = use_context::<Store<WorkbenchStore>>();
    let id_for_last = row.id().get_untracked();
    let role_for_last = row.role_kind().get_untracked();
    let is_last_reply_row = move || {
        role_for_last == "reply"
            && wb.is_some_and(|w| {
                w.conversation().timeline_entries().with(|rows| {
                    rows.iter()
                        .rev()
                        .find(|r| r.role_kind == "reply")
                        .is_some_and(|r| r.id == id_for_last)
                })
            })
    };

    let mut bar = Stack::row(0.0)
        .gap_step(SpacingRole::IconTools)
        .align(AlignSpec::Center);
    if trailing {
        bar = bar.justify(JustifySpec::End);
    }
    widget(bar)
        .visible(move || {
            row.can_copy().get()
                || row.can_branch().get()
                || can_retry()
                || can_regenerate()
                || can_edit()
                || can_restore_checkpoint()
        })
        .bind(move |bar| {
            let opacity = if is_last_reply_row() || reveal.shown() {
                1.0
            } else {
                0.0
            };
            bar.layout_mut().opacity = Some(opacity);
        })
        .children((
            quote,
            copy,
            edit,
            retry,
            regenerate,
            fork,
            restore_checkpoint,
        ))
}
