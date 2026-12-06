use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::Icon;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    El, IntoView, Signal, StorePath, disclosure_toggle, dynamic, signal, use_context, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, FocusWithinChanged, IconButton, IconGlyph,
    JustifySpec, LengthSpec, NativeMarkdown, NodeStyle, PointerHoverChanged, PositionSpec,
    RichTextEvent, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{
    BorderWidth, RadiusTier, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole,
};

use crate::messages::ConversationMsg;
use crate::panels::timeline_icon_disc;
use crate::store::WorkbenchTab;
use crate::target_ids::{self, bind_target};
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

fn markdown_view<P>(row: P, role: TimelineRole) -> impl IntoView
where
    P: StorePath<Value = TimelineEntryRow> + TimelineEntryRowStoreFields,
{
    let initial = row.markdown().get_untracked();
    let mut last_source = initial.clone();
    widget(NativeMarkdown::parse(&initial).style(timeline_markdown_style(role)))
        .bind(move |md| {
            let next = row.markdown().get();
            if next != last_source {
                *md = NativeMarkdown::parse(&next).style(md.style.clone());
                last_source = next;
            }
        })
        .on_cx(|_, ev: &RichTextEvent, cx| match ev {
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

    let title_and_preview = dynamic(
        move || row.can_expand().get(),
        move |can_expand| {
            if *can_expand {
                let toggle_id = expand_id.clone();
                let toggle_target = target_ids::timeline_expand_target_id(&toggle_id);
                let toggle_dispatcher = dispatcher.clone();
                let toggle = disclosure_toggle(
                    move || Arc::<str>::from(row.title().get()),
                    move || row.expanded().get(),
                )
                .trailing(
                    widget(Stack::row(0.0).shrink(1.0).min_width(LengthSpec::Px(0.0)))
                        .children(make_preview()),
                )
                .on_toggle(move |_| {
                    if let Some(dispatcher) = toggle_dispatcher.as_ref() {
                        dispatcher.dispatch(
                            ConversationMsg::TimelineToggleExpand(toggle_id.clone()).into(),
                        );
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
                let opacity = if reveal.shown() { 1.0 } else { 0.0 };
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
        row.can_retry().get() && !matches!(role, TimelineRole::Step(_) | TimelineRole::Group)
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
            let opacity = if reveal.shown() { 1.0 } else { 0.0 };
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
