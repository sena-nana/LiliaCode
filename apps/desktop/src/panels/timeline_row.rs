use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{El, IntoView, Signal, StorePath, signal, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, FocusWithinChanged, IconButton, IconGlyph,
    JustifySpec, LengthSpec, NativeMarkdown, NodeStyle, PointerHoverChanged, PositionSpec,
    SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TextWeight, TypeRole, space, type_scale,
};
use nana_ui::{ButtonKind, Icon};

use crate::panels::{TIMELINE_RAIL, timeline_icon_disc};
use crate::store::WorkbenchTab;
use crate::timeline::{
    StepKind, TimelineEntryRow, TimelineEntryRowStoreFields, TimelineRole, TimelineTone,
};
use crate::view::DesktopMessage;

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
    let role = TimelineRole::from_parts(
        &row.role_kind().get_untracked(),
        &row.step_kind().get_untracked(),
    );
    match role {
        TimelineRole::User => user_row(row).into_any(),
        TimelineRole::Reply => rail_row(row, false, reply_body(row)).into_any(),
        TimelineRole::Step(_) | TimelineRole::Group => {
            rail_row(row, true, step_body(row)).into_any()
        }
    }
}

fn entry_frame(gap: impl Into<SpacingStep>) -> Stack {
    Stack::column(0.0)
        .gap_step(gap)
        .width(LengthSpec::Fill)
        .padding_xy(0.0, space::SM)
        .min_width(LengthSpec::Px(0.0))
        .with_layout(|layout| layout.position = PositionSpec::Relative)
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

fn markdown_view<P>(row: P, role: TimelineRole) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let initial = row.markdown().get_untracked();
    let mut last_source = initial.clone();
    widget(NativeMarkdown::parse(&initial).style(timeline_markdown_style(role))).bind(move |md| {
        let next = row.markdown().get();
        if next != last_source {
            *md = NativeMarkdown::parse(&next).style(md.style.clone());
            last_source = next;
        }
    })
}

fn inspect_target_tab(role: TimelineRole) -> Option<WorkbenchTab> {
    match role {
        TimelineRole::Step(StepKind::Edit | StepKind::FileChange) => Some(WorkbenchTab::Diff),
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
        .listen(widget(entry_frame(SpacingStep::Xs).align(AlignSpec::End).hittable()))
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

    let actions = actions_row(row, reveal, false);

    reveal
        .listen(widget(body_column(SpacingStep::Xs).hittable()))
        .children((body, actions))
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
                layout.offset_left = Some(LengthSpec::Px(TIMELINE_RAIL / 2.0 - 0.5));
                layout.offset_top = Some(LengthSpec::Px(0.0));
                layout.width = Some(LengthSpec::Px(HAIRLINE));
                // Percent heights resolve against the content box; the entry's
                // vertical padding is added so neighbouring steps join cleanly.
                layout.height = Some(LengthSpec::percent_offset(
                    100.0,
                    space::SM * 2.0,
                ));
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
            .width(LengthSpec::Px(TIMELINE_RAIL))
            .min_height(LengthSpec::Px(TIMELINE_RAIL))
            .shrink(0.0),
    )
    .children(node);

    widget(
        Stack::row(0.0)
            .align(AlignSpec::Start)
            .width(LengthSpec::Fill)
            .padding_xy(0.0, space::SM)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| layout.position = PositionSpec::Relative),
    )
    .children((rail_line, rail, body))
}

fn step_body<P>(row: P) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let reveal = Reveal::new();
    let initial_role = TimelineRole::from_parts(
        &row.role_kind().get_untracked(),
        &row.step_kind().get_untracked(),
    );
    let initial_tone = TimelineTone::from_key(&row.tone().get_untracked());
    let initial_title = row.title().get_untracked();
    let initial_can_expand = row.can_expand().get_untracked();
    let initial_expanded = row.expanded().get_untracked();
    let expand_id = row.id().get_untracked();

    let title = widget(title_button(
        &initial_title,
        initial_can_expand,
        initial_expanded,
        initial_role,
        initial_tone,
    ))
    .label(move || row.title().get())
    .disabled(move || !row.can_expand().get())
    .bind(move |button| {
        let can_expand = row.can_expand().get();
        let expanded = row.expanded().get();
        button.trailing_icon = if can_expand {
            Some(if expanded {
                tabler::CHEVRON_DOWN
            } else {
                tabler::CHEVRON_RIGHT
            })
        } else {
            None
        };
        let role = TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get());
        let tone = TimelineTone::from_key(&row.tone().get());
        let rest = tone.title_role();
        let weight = title_weight(role);
        button.style = button.style.clone().type_weight(weight);
        button.style.foreground = Some(rest);
        button.style.interaction.disabled.foreground = Some(rest);
    })
    .on_cx(move |_, _: &Activate, cx| {
        if row.can_expand().get_untracked() {
            cx.dispatch_program_all(DesktopMessage::TimelineToggleExpand(expand_id.clone()));
        }
    });

    let preview = widget(
        Text::new("")
            .role(TypeRole::Meta)
            .color(SemanticColorRole::Muted)
            .truncating(),
    )
    .value(move || row.detail().get())
    .visible(move || !row.detail().get().is_empty() && !row.expanded().get());

    let inspect_id = row.id().get_untracked();
    let inspect = widget(row_action(tabler::LAYOUT_SIDEBAR_RIGHT, "在侧栏查看"))
        .visible(move || {
            let role = TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get());
            inspect_target_tab(role).is_some()
        })
        .bind(move |button| {
            let opacity = if reveal.shown() { 1.0 } else { 0.0 };
            button.style.layout_mut().opacity = Some(opacity);
        })
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineInspect(inspect_id.clone()));
        });

    let copy_id = row.id().get_untracked();
    let copy = widget(row_action(tabler::COPY, "复制"))
        .visible(move || row.can_copy().get())
        .bind(move |button| {
            let opacity = if reveal.shown() { 1.0 } else { 0.0 };
            button.style.layout_mut().opacity = Some(opacity);
        })
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineCopy(copy_id.clone()));
        });

    let head = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Md)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_height(LengthSpec::Px(TIMELINE_RAIL))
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

    let detail = widget(
        Stack::column(0.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .visible(move || {
        let md = row.markdown().get();
        !md.trim().is_empty() && (row.expanded().get() || !row.can_expand().get())
    })
    .children(markdown_view(row, initial_role));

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

fn title_button(
    title: &str,
    can_expand: bool,
    expanded: bool,
    role: TimelineRole,
    tone: TimelineTone,
) -> Button {
    let mut button = Button::new(title)
        .kind(ButtonKind::Text)
        .size(ControlSize::Small)
        .icon_size(type_scale::META)
        .icon_gap(space::XS)
        .disabled(!can_expand);
    if can_expand {
        button = button.trailing_icon(if expanded {
            tabler::CHEVRON_DOWN
        } else {
            tabler::CHEVRON_RIGHT
        });
    }
    let weight = title_weight(role);
    let rest = tone.title_role();
    let mut style = button
        .style
        .clone()
        .type_role(TypeRole::Body)
        .type_weight(weight);
    style.background = None;
    style.border = None;
    style.foreground = Some(rest);
    style.interaction.hovered.foreground = Some(SemanticColorRole::Text);
    style.interaction.disabled.foreground = Some(rest);
    {
        let layout = style.layout_mut();
        layout.padding_left = Some(LengthSpec::Px(0.0));
        layout.padding_right = Some(LengthSpec::Px(space::XXS));
        layout.border_width = None;
        layout.flex_shrink = Some(0.0);
    }
    button.style(style)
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

    let can_edit = move || row.role_kind().get() == "user" && row.user_turn_index().get().is_some();
    let can_retry = move || {
        let role = TimelineRole::from_parts(&row.role_kind().get(), &row.step_kind().get());
        row.can_retry().get() && !matches!(role, TimelineRole::Step(_) | TimelineRole::Group)
    };
    let can_regenerate = move || {
        row.role_kind().get() == "reply"
            && !row.markdown().get().trim().is_empty()
            && row.user_turn_index().get().is_some()
    };

    let quote = widget(row_action(tabler::QUOTE, "引用"))
        .visible(move || row.can_copy().get())
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineQuote(quote_id.clone()));
        });
    let copy = widget(row_action(tabler::COPY, "复制"))
        .visible(move || row.can_copy().get())
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineCopy(copy_id.clone()));
        });
    let edit = widget(row_action(tabler::PENCIL, "编辑并重发"))
        .visible(can_edit)
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineStartEdit(edit_id.clone()));
        });
    let retry = widget(row_action(tabler::REFRESH, "重试"))
        .visible(can_retry)
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineRetry(retry_id.clone()));
        });
    let regenerate = widget(row_action(tabler::REFRESH, "重新生成"))
        .visible(can_regenerate)
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineRegenerate(regen_id.clone()));
        });
    let fork = widget(row_action(tabler::GIT_FORK, "从此处分叉会话"))
        .visible(move || row.can_branch().get())
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::TimelineFork(fork_id.clone()));
        });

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
        })
        .bind(move |bar| {
            let opacity = if reveal.shown() { 1.0 } else { 0.0 };
            bar.layout_mut().opacity = Some(opacity);
        })
        .children((quote, copy, edit, retry, regenerate, fork))
}
