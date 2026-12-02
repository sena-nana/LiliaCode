use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{El, IntoView, Signal, signal, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, FocusWithinChanged, IconButton, IconGlyph,
    JustifySpec, LengthSpec, NativeMarkdown, NodeStyle, PointerHoverChanged, PositionSpec,
    SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{RadiusTier, type_scale};
use nana_ui::{ButtonKind, Icon};

use crate::timeline::{TimelineEntryRow, TimelineRole, TimelineTone};
use crate::view::DesktopMessage;

/// Column holding the step icons on the left of the timeline.
pub(crate) const TIMELINE_RAIL: f32 = 28.0;
/// Step icon disc on the rail.
pub(crate) const TIMELINE_NODE: f32 = 22.0;
/// Vertical breathing room above and below one timeline entry.
pub(crate) const TIMELINE_ENTRY_PADDING: f32 = 7.0;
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

pub fn build_timeline_row(row: TimelineEntryRow) -> impl IntoView {
    let role = row.role();
    match role {
        TimelineRole::User => user_row(&row).into_any(),
        TimelineRole::Reply => rail_row(&row, false, reply_body(&row)).into_any(),
        TimelineRole::Step(_) | TimelineRole::Group => {
            rail_row(&row, true, step_body(&row)).into_any()
        }
    }
}

fn entry_frame(gap: f32) -> Stack {
    Stack::column(gap)
        .width(LengthSpec::Fill)
        .padding_xy(0.0, TIMELINE_ENTRY_PADDING)
        .min_width(LengthSpec::Px(0.0))
        .with_layout(|layout| layout.position = PositionSpec::Relative)
}

fn body_column(gap: f32) -> Stack {
    Stack::column(gap)
        .grow(1.0)
        .shrink(1.0)
        .width(LengthSpec::Px(0.0))
        .min_width(LengthSpec::Px(0.0))
}

fn timeline_markdown_style(role: TimelineRole) -> NodeStyle {
    let mut style = NodeStyle::default();
    let layout = Arc::make_mut(&mut style.layout);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.width = Some(if role == TimelineRole::User {
        LengthSpec::Shrink
    } else {
        LengthSpec::Fill
    });
    if matches!(role, TimelineRole::Step(_) | TimelineRole::Group) {
        style.foreground = Some(SemanticColorRole::Muted);
    }
    style
}

fn markdown_view(source: &str, role: TimelineRole) -> impl IntoView {
    widget(NativeMarkdown::parse(source).style(timeline_markdown_style(role)))
}

fn user_row(row: &TimelineEntryRow) -> impl IntoView {
    let reveal = Reveal::new();
    let bubble = Stack::column(0.0)
        .padding_xy(14.0, 10.0)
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
    .children(markdown_view(&row.markdown, TimelineRole::User));

    let actions = actions_row(row, reveal, true);

    reveal
        .listen(widget(entry_frame(4.0).align(AlignSpec::End).hittable()))
        .children((
            widget(Stack::bar(0.0).justify(JustifySpec::End))
                .children(widget(bubble).children(body)),
            actions,
        ))
}

fn reply_body(row: &TimelineEntryRow) -> impl IntoView {
    let reveal = Reveal::new();
    let body = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(markdown_view(&row.markdown, TimelineRole::Reply));

    let actions = actions_row(row, reveal, false);

    reveal
        .listen(widget(body_column(6.0).hittable()))
        .children((body, actions))
}

/// `[rail | body]`, with the 1px rail line behind process steps so
/// consecutive steps read as one thread.
fn rail_row<B: IntoView>(row: &TimelineEntryRow, line: bool, body: B) -> impl IntoView {
    let role = row.role();
    let tone = row.tone();
    let icon_color = match role {
        TimelineRole::Reply => SemanticColorRole::Accent,
        _ => tone.icon_role(),
    };

    let rail_line = widget(
        Stack::column(0.0)
            .surface(SemanticColorRole::Border)
            .with_layout(|layout| {
                layout.position = PositionSpec::Absolute;
                layout.offset_left = Some(LengthSpec::Px(TIMELINE_RAIL / 2.0 - 0.5));
                layout.offset_top = Some(LengthSpec::Px(0.0));
                layout.width = Some(LengthSpec::Px(1.0));
                // Percent heights resolve against the content box; the entry's
                // vertical padding is added so neighbouring steps join cleanly.
                layout.height = Some(LengthSpec::percent_offset(
                    100.0,
                    TIMELINE_ENTRY_PADDING * 2.0,
                ));
            }),
    )
    .visible(line);

    let node = widget(
        Stack::row(0.0)
            .align(AlignSpec::Center)
            .justify(JustifySpec::Center)
            .width(LengthSpec::Px(TIMELINE_NODE))
            .height(LengthSpec::Px(TIMELINE_NODE))
            .shrink(0.0)
            .surface(SemanticColorRole::Background)
            .radius_px(TIMELINE_NODE / 2.0),
    )
    .children(widget(
        IconGlyph::new(role.icon()).size(14.0).role(icon_color),
    ));

    let rail = widget(
        Stack::column(0.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Px(TIMELINE_RAIL))
            .min_height(LengthSpec::Px(TIMELINE_NODE))
            .shrink(0.0),
    )
    .children(node);

    widget(
        Stack::row(0.0)
            .align(AlignSpec::Start)
            .width(LengthSpec::Fill)
            .padding_xy(0.0, TIMELINE_ENTRY_PADDING)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| layout.position = PositionSpec::Relative),
    )
    .children((rail_line, rail, body))
}

fn step_body(row: &TimelineEntryRow) -> impl IntoView {
    let reveal = Reveal::new();
    let role = row.role();
    let tone = row.tone();
    let can_expand = row.can_expand;
    let expand_id = row.id.clone();

    let title = widget(title_button(row, role, tone)).on_cx(move |_, _: &Activate, cx| {
        if can_expand {
            cx.dispatch_program_all(DesktopMessage::TimelineToggleExpand(expand_id.clone()));
        }
    });

    let show_preview = !row.detail.is_empty() && !row.expanded;
    let preview = widget(
        Text::new(row.detail.clone())
            .font_size(type_scale::META)
            .color(SemanticColorRole::Muted)
            .truncating(),
    )
    .visible(show_preview);

    let inspect_id = row.id.clone();
    let can_inspect = row.inspect_target_tab().is_some();
    let inspect = widget(row_action(tabler::LAYOUT_SIDEBAR_RIGHT, "在侧栏查看"))
        .visible(can_inspect)
        .bind(move |button| {
            let opacity = if reveal.shown() { 1.0 } else { 0.0 };
            let layout = Arc::make_mut(&mut button.style.layout);
            layout.opacity = Some(opacity);
        })
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineInspect(inspect_id.clone()));
        });

    let copy_id = row.id.clone();
    let copy = widget(row_action(tabler::COPY, "复制"))
        .visible(row.can_copy)
        .bind(move |button| {
            let opacity = if reveal.shown() { 1.0 } else { 0.0 };
            let layout = Arc::make_mut(&mut button.style.layout);
            layout.opacity = Some(opacity);
        })
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineCopy(copy_id.clone()));
        });

    let head = widget(
        Stack::row(10.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_height(LengthSpec::Px(TIMELINE_NODE))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        title,
        widget(
            Stack::row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(preview),
        inspect,
        copy,
    ));

    let body_visible = row.body_visible();
    let detail = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .visible(body_visible)
    .children(markdown_view(&row.markdown, role));

    reveal
        .listen(widget(body_column(6.0).hittable()))
        .children((head, detail))
}

fn title_button(row: &TimelineEntryRow, role: TimelineRole, tone: TimelineTone) -> Button {
    let mut button = Button::new(row.title.clone())
        .kind(ButtonKind::Text)
        .size(ControlSize::Small)
        .icon_size(12.0)
        .icon_gap(4.0)
        .disabled(!row.can_expand);
    if row.can_expand {
        button = button.trailing_icon(if row.expanded {
            tabler::CHEVRON_DOWN
        } else {
            tabler::CHEVRON_RIGHT
        });
    }
    let mut style = button.style.clone();
    let rest = tone.title_role();
    style.background = None;
    style.border = None;
    style.foreground = Some(rest);
    style.interaction = Default::default();
    style.interaction.hovered.foreground = Some(SemanticColorRole::Text);
    style.interaction.disabled.foreground = Some(rest);
    let layout = Arc::make_mut(&mut style.layout);
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(2.0));
    layout.min_height = Some(LengthSpec::Px(TIMELINE_NODE));
    layout.height = Some(LengthSpec::Px(TIMELINE_NODE));
    layout.border_width = Some(0.0);
    layout.font_size = Some(type_scale::BODY);
    layout.font_weight = Some(match role {
        TimelineRole::Group => 500,
        TimelineRole::Step(kind) if kind.is_process() => 500,
        _ => 600,
    });
    layout.flex_shrink = Some(0.0);
    button.style(style)
}

pub(crate) fn row_action(icon: Icon, label: &'static str) -> IconButton {
    let mut button = IconButton::new(icon, label)
        .kind(ButtonKind::Text)
        .size(ControlSize::Small)
        .with_tooltip(label);
    let edge = LengthSpec::Px(24.0);
    let layout = Arc::make_mut(&mut button.style.layout);
    layout.width = Some(edge);
    layout.height = Some(edge);
    layout.min_width = Some(edge);
    layout.min_height = Some(edge);
    layout.padding_left = Some(LengthSpec::Px(0.0));
    layout.padding_right = Some(LengthSpec::Px(0.0));
    button.style.foreground = Some(SemanticColorRole::Muted);
    button
}

/// Actions keep their layout space and reveal on hover/focus so text never shifts.
fn actions_row(row: &TimelineEntryRow, reveal: Reveal, trailing: bool) -> impl IntoView {
    let quote_id = row.id.clone();
    let copy_id = row.id.clone();
    let edit_id = row.id.clone();
    let retry_id = row.id.clone();
    let regen_id = row.id.clone();
    let fork_id = row.id.clone();

    let quote = widget(row_action(tabler::QUOTE, "引用"))
        .visible(row.can_copy)
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineQuote(quote_id.clone()));
        });
    let copy = widget(row_action(tabler::COPY, "复制"))
        .visible(row.can_copy)
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineCopy(copy_id.clone()));
        });
    let edit = widget(row_action(tabler::PENCIL, "编辑并重发"))
        .visible(row.can_edit())
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineStartEdit(edit_id.clone()));
        });
    let retry = widget(row_action(tabler::REFRESH, "重试"))
        .visible(row.can_retry)
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineRetry(retry_id.clone()));
        });
    let regenerate = widget(row_action(tabler::REFRESH, "重新生成"))
        .visible(row.can_regenerate())
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineRegenerate(regen_id.clone()));
        });
    let fork = widget(row_action(tabler::GIT_FORK, "从此处分叉会话"))
        .visible(row.can_branch)
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineFork(fork_id.clone()));
        });

    let mut bar = Stack::row(2.0).align(AlignSpec::Center);
    if trailing {
        bar = bar.justify(JustifySpec::End);
    }
    widget(bar)
        .visible(row.has_actions())
        .bind(move |bar| {
            let opacity = if reveal.shown() { 1.0 } else { 0.0 };
            *bar = bar
                .clone()
                .with_layout(|layout| layout.opacity = Some(opacity));
        })
        .children((quote, copy, edit, retry, regenerate, fork))
}
