use std::collections::BTreeMap;

use nana_ui::Icon;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{AnyView, IntoView, Store, StorePath, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, ControlSize, IconButton, IconGlyph, LengthSpec, ListItem, ListItemRole,
    NativeMarkdown, NodeStyle, PointerEventsSpec, PositionSpec, SemanticColorRole, Stack, Text,
    ViewContext,
};
use nana_ui::theme::{
    BorderWidth, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole,
};

use crate::panels::timeline_icon_disc;
use crate::store::{
    ConversationStoreStoreFields, InlineImage, MessageTextSize, ShellStoreStoreFields,
    TimelineStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::timeline::{TimelineRole, TimelineTone, timeline_tone_title_role};

pub(super) const TIMELINE_RAIL_GAP: SpacingStep = SpacingStep::Md;

pub(super) fn timeline_body_column(gap: impl Into<SpacingStep>) -> Stack {
    Stack::column(0.0)
        .gap_step(gap)
        .grow(1.0)
        .shrink(1.0)
        .width(LengthSpec::Px(0.0))
        .min_width(LengthSpec::Px(0.0))
}

pub(crate) fn row_action(icon: Icon, label: &'static str) -> IconButton {
    IconButton::tool(icon, label).with_tooltip(label)
}

pub(super) fn apply_inline_images_to_md(
    md: &mut NativeMarkdown,
    images: &BTreeMap<String, InlineImage>,
) {
    for (source, image) in images {
        if let Some(picture) = &image.picture {
            let [width, height] = picture.size();
            md.resolve_image(source, picture.slot(), width, height);
        }
    }
}

pub(crate) fn message_markdown(
    source: &str,
    size: MessageTextSize,
    style: NodeStyle,
) -> NativeMarkdown {
    NativeMarkdown::parse(source)
        .text_size(size.px())
        .code_actions(true)
        .copy_label("复制")
        .preview_label("预览")
        .style(style)
}

pub(super) fn render_markdown_content<S>(
    source: S,
    style: NodeStyle,
    wb: Option<Store<WorkbenchStore>>,
) -> impl IntoView
where
    S: Fn() -> String + Clone + Send + 'static,
{
    let initial = source();
    let mut last_source = initial.clone();
    let mut last_images = wb
        .map(|w| {
            w.conversation()
                .timeline()
                .inline_markdown_images()
                .get_untracked()
        })
        .unwrap_or_default();
    let text_size = move || {
        wb.map(|w| w.shell().message_text_size().get())
            .unwrap_or_default()
    };
    let mut last_size = wb
        .map(|w| w.shell().message_text_size().get_untracked())
        .unwrap_or_default();
    let mut initial_md = message_markdown(&initial, last_size, style);
    apply_inline_images_to_md(&mut initial_md, &last_images);
    widget(initial_md)
        .bind(move |md| {
            let next = source();
            let imgs = wb
                .map(|w| w.conversation().timeline().inline_markdown_images().get())
                .unwrap_or_default();
            let size = text_size();
            if next != last_source || size != last_size {
                let mut parsed = message_markdown(&next, size, md.style.clone());
                last_size = size;
                apply_inline_images_to_md(&mut parsed, &imgs);
                *md = parsed;
                last_source = next;
                last_images = imgs;
            } else if imgs != last_images {
                apply_inline_images_to_md(md, &imgs);
                last_images = imgs;
            }
        })
        .on_cx(|_, ev, cx| super::dispatch_markdown_event(ev, cx))
}

/// `[rail | body]` with segmented top/bottom 1px rail lines anchored to the
/// disc center so first/last steps never leak stray line stubs. `align`
/// places the disc against the body: `Start` for bodies whose first row is
/// a small-control-high header, `Baseline` for free-flowing text.
pub(super) fn build_rail_row<I, FT, FB, B>(
    align: AlignSpec,
    icon_view: I,
    connect_top: FT,
    connect_bottom: FB,
    pad_top: SpacingStep,
    pad_bottom: SpacingStep,
    body: B,
) -> impl IntoView
where
    I: IntoView,
    FT: Fn() -> bool + Send + 'static,
    FB: Fn() -> bool + Send + 'static,
    B: IntoView,
{
    let line_x = ThemeExpr::token(ThemeToken::Control(ControlSize::Small))
        .scaled(0.5)
        .plus(ThemeExpr::token(ThemeToken::Border(BorderWidth::Hairline)).scaled(-0.5));
    let disc_center_y = ThemeExpr::token(ThemeToken::Space(pad_top))
        .plus(ThemeExpr::token(ThemeToken::Control(ControlSize::Small)).scaled(0.5));

    let top_line_x = line_x.clone();
    let top_line_h = disc_center_y.clone();
    let top_line = widget(
        Stack::column(0.0)
            .surface(SemanticColorRole::BorderSoft)
            .with_layout(move |layout| {
                layout.position = PositionSpec::Absolute;
                layout.offset_top = Some(LengthSpec::Px(0.0));
                layout.theme.height = Some(top_line_h.clone());
                layout.theme.offset_left = Some(top_line_x.clone());
                layout.theme.width = Some(ThemeToken::Border(BorderWidth::Hairline).into());
                layout.pointer_events = Some(PointerEventsSpec::None);
            }),
    )
    .visible(connect_top);

    let bottom_line = widget(
        Stack::column(0.0)
            .surface(SemanticColorRole::BorderSoft)
            .with_layout(move |layout| {
                layout.position = PositionSpec::Absolute;
                layout.theme.offset_top = Some(disc_center_y.clone());
                layout.offset_bottom = Some(LengthSpec::Px(0.0));
                layout.theme.offset_left = Some(line_x.clone());
                layout.theme.width = Some(ThemeToken::Border(BorderWidth::Hairline).into());
                layout.pointer_events = Some(PointerEventsSpec::None);
            }),
    )
    .visible(connect_bottom);

    let node = widget(timeline_icon_disc()).children(icon_view);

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
            .gap_step(TIMELINE_RAIL_GAP)
            .align(align)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(move |layout| {
                layout.position = PositionSpec::Relative;
                layout.theme.padding_top = Some(ThemeToken::Space(pad_top).into());
                layout.theme.padding_bottom = Some(ThemeToken::Space(pad_bottom).into());
            }),
    )
    .children((top_line, bottom_line, rail, body))
}

pub(super) fn title_weight_for_role(role: TimelineRole) -> TextWeight {
    match role {
        TimelineRole::Group => TextWeight::Medium,
        TimelineRole::Step(kind) if kind.is_process() => TextWeight::Medium,
        _ => TextWeight::Semibold,
    }
}

pub(super) struct StepHeaderProps<T, D, TN, W, E, X> {
    pub title_src: T,
    pub detail_src: D,
    pub tone_src: TN,
    pub weight_src: W,
    pub expandable_src: E,
    pub expanded_src: X,
    pub trailing_actions: Vec<AnyView>,
    pub header_target: Option<String>,
}

/// Builds a unified step header where title, summary, expanded detail, and
/// replies share the exact same `x = 0` left baseline inside `body_column`.
pub(super) fn build_step_header<T, D, TN, W, E, X, O>(
    props: StepHeaderProps<T, D, TN, W, E, X>,
    on_toggle: O,
) -> impl IntoView
where
    T: Fn() -> String + Clone + Send + 'static,
    D: Fn() -> String + Clone + Send + 'static,
    TN: Fn() -> TimelineTone + Clone + Send + 'static,
    W: Fn() -> TextWeight + Send + 'static,
    E: Fn() -> bool + Clone + Send + 'static,
    X: Fn() -> bool + Clone + Send + 'static,
    O: FnMut(&mut ViewContext<'_, ListItem>) + Send + 'static,
{
    let StepHeaderProps {
        title_src,
        detail_src,
        tone_src,
        weight_src,
        expandable_src,
        expanded_src,
        trailing_actions,
        header_target,
    } = props;
    let mut title_text = Text::new(title_src())
        .role(TypeRole::Body)
        .weight(weight_src())
        .color(timeline_tone_title_role(tone_src()))
        .truncating();
    {
        let layout = title_text.style.layout_mut();
        layout.flex_shrink = Some(0.0);
        layout.max_width = Some(LengthSpec::Px(220.0));
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    let title_tone_fn = tone_src.clone();
    let title_view = widget(title_text)
        .value(title_src.clone())
        .bind(move |text| {
            let weight = weight_src();
            let role = timeline_tone_title_role(title_tone_fn());
            text.style.set_type_weight(Some(weight));
            text.style.set_foreground(Some(role));
        });

    let mut detail_text = Text::new(detail_src())
        .role(TypeRole::Meta)
        .color(SemanticColorRole::Muted)
        .truncating();
    {
        let layout = detail_text.style.layout_mut();
        layout.flex_grow = Some(1.0);
        layout.flex_shrink = Some(1.0);
        layout.width = Some(LengthSpec::Px(0.0));
        layout.min_width = Some(LengthSpec::Px(0.0));
    }
    let detail_vis_src = detail_src.clone();
    let detail_view = widget(detail_text)
        .value(detail_src)
        .visible(move || !detail_vis_src().trim().is_empty());

    let content_row = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.pointer_events = Some(PointerEventsSpec::None);
            }),
    )
    .children((title_view, detail_view));

    let expandable_ro = expandable_src.clone();
    let expanded_label = expanded_src.clone();
    let title_for_a11y = title_src;

    let mut item = ListItem::new("")
        .role(ListItemRole::Button)
        .size(ControlSize::Small);
    item.style.set_control_padding_x(None);
    {
        let layout = item.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.flex_grow = Some(1.0);
        layout.flex_shrink = Some(1.0);
        layout.padding_left = Some(LengthSpec::Px(0.0));
        layout.theme.padding_right = Some(ThemeToken::Space(SpacingStep::Xs).into());
    }

    let toggle_item = widget(item)
        .content(content_row)
        .bind(move |row| {
            let can_expand = expandable_ro();
            row.read_only = !can_expand;
            let title = title_for_a11y();
            row.label = if can_expand {
                let state = if expanded_label() {
                    "已展开"
                } else {
                    "已折叠"
                };
                format!("{title}（{state}）")
            } else {
                title
            };
        })
        .on_cx({
            let expandable_click = expandable_src.clone();
            let mut on_toggle = on_toggle;
            move |_, _: &Activate, cx| {
                if expandable_click() {
                    on_toggle(cx);
                }
            }
        });

    let toggle_wrap = widget(
        Stack::row(0.0)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(toggle_item);

    let toggle_view = if let Some(target_id) = header_target {
        crate::target_ids::bind_target_dynamic(toggle_wrap, target_id).into_any()
    } else {
        toggle_wrap.into_any()
    };

    let has_trailing = !trailing_actions.is_empty();
    let chevron = widget(
        IconGlyph::new(tabler::CHEVRON_RIGHT)
            .size_role(TypeRole::Meta)
            .role(SemanticColorRole::Muted)
            .decorative(),
    )
    .icon(move || {
        if expanded_src() {
            tabler::CHEVRON_DOWN
        } else {
            tabler::CHEVRON_RIGHT
        }
    })
    .visible(expandable_src);

    let chevron_slot = widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .justify(nana_ui::runtime::JustifySpec::Center)
            .shrink(0.0)
            .with_layout(|layout| {
                layout.pointer_events = Some(PointerEventsSpec::None);
                layout.theme.width = Some(ThemeToken::Space(SpacingStep::Md).into());
            }),
    )
    .children(chevron);

    let trailing_group = if has_trailing {
        widget(
            Stack::row(0.0)
                .gap_step(SpacingRole::IconTools)
                .align(AlignSpec::Center)
                .shrink(0.0),
        )
        .with(move |row| {
            for child in trailing_actions {
                row.add(child);
            }
            row.add(chevron_slot);
        })
        .into_any()
    } else {
        chevron_slot.into_any()
    };

    widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.theme.min_height = Some(ThemeToken::Control(ControlSize::Small).into());
            }),
    )
    .children((toggle_view, trailing_group))
}
