use std::sync::Arc;

use lilia_harness::{TodoItem, TodoStatus};
use nana_ui::ButtonKind;
use nana_ui::CardKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, dynamic, status_badge, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, IconGlyph, InteractionRequestCard, JustifySpec,
    LengthSpec, ScrollAxes, ScrollView, SemanticColorRole, Stack, StatusTone, Text, WhiteSpaceSpec,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, TypeRole, space};

use crate::messages::{ConversationMsg, DesktopMessage, SubagentApprovalChoice};
use crate::store::{
    ConversationStoreStoreFields, SessionStoreStoreFields, ShellStoreStoreFields,
    SubagentApprovalRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, todo_progress,
};
use crate::target_ids::{self, bind_target};

/// The agent's checklist, shown while something on it is still open.
pub(super) fn build_todo_strip(store: Store<WorkbenchStore>) -> impl IntoView {
    let session = store.conversation().session();
    when(
        move || {
            let (done, total) = todo_progress(&session.todos().get());
            done < total
        },
        move || {
            let header = bind_target(
                widget(
                    Button::new("")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small)
                        .icon(tabler::CHEVRON_RIGHT),
                )
                .label(move || {
                    let todos = session.todos().get();
                    let (done, total) = todo_progress(&todos);
                    let current = todos
                        .iter()
                        .find(|item| item.status == TodoStatus::InProgress);
                    match current {
                        Some(item) if !session.todos_expanded().get() => {
                            format!("待办 {done}/{total} · {}", item.content)
                        }
                        _ => format!("待办 {done}/{total}"),
                    }
                })
                .bind(move |button| {
                    button.icon = Some(if session.todos_expanded().get() {
                        tabler::CHEVRON_DOWN
                    } else {
                        tabler::CHEVRON_RIGHT
                    });
                })
                .on_cx(move |_, _: &Activate, _| {
                    session
                        .todos_expanded()
                        .set(!session.todos_expanded().get_untracked());
                }),
                target_ids::COMPOSER_TODO_TOGGLE,
            );
            let items = when(
                move || session.todos_expanded().get(),
                move || {
                    widget(
                        ScrollView::new(ScrollAxes::Vertical)
                            .label("待办清单")
                            .with_layout(|layout| {
                                layout.width = Some(LengthSpec::Fill);
                                layout.min_width = Some(LengthSpec::Px(0.0));
                                layout.min_height = Some(LengthSpec::Px(0.0));
                                layout.max_height = Some(LengthSpec::Px(space::XXXL * 6.0));
                                layout.allow_shrink = true;
                            }),
                    )
                    .children(dynamic(
                        move || session.todos().get(),
                        |todos| {
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xxs)
                                    .padding_step(SpacingStep::Sm, SpacingStep::Xs)
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .with(|list| {
                                for item in todos {
                                    list.add(todo_row(item));
                                }
                            })
                        },
                    ))
                },
            );
            bind_target(
                widget(
                    Stack::column(0.0)
                        .padding_step(SpacingStep::Xs, SpacingStep::Xxs)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .width(LengthSpec::Percent(100.0))
                        .min_width(LengthSpec::Px(0.0)),
                ),
                target_ids::COMPOSER_TODO_STRIP,
            )
            .children((widget(Stack::row(0.0)).children(header), items))
        },
    )
}

fn todo_row(item: &TodoItem) -> impl IntoView + use<> {
    let (icon, icon_role, text_role) = match item.status {
        TodoStatus::Completed => (
            tabler::CIRCLE_CHECK,
            SemanticColorRole::Success,
            SemanticColorRole::Muted,
        ),
        TodoStatus::InProgress => (
            tabler::PLAYER_PLAY,
            SemanticColorRole::Accent,
            SemanticColorRole::Text,
        ),
        TodoStatus::Pending => (
            tabler::CLOCK,
            SemanticColorRole::Muted,
            SemanticColorRole::Text,
        ),
    };
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            IconGlyph::new(icon)
                .size_role(TypeRole::Hint)
                .role(icon_role)
                .decorative(),
        ),
        widget(
            Text::new(item.content.clone())
                .role(TypeRole::Hint)
                .color(text_role)
                .truncating(),
        )
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0)),
    ))
}

/// Tool calls from subagents of the open session that wait for a decision.
pub(super) fn build_subagent_approvals(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    store
        .conversation()
        .session()
        .subagent_approvals()
        .keyed(|row| row.id)
        .each(move |row| {
            let id = row.id().get_untracked();
            let tool = row.tool().get_untracked();
            let decision_button =
                move |label: &'static str, kind, choice: SubagentApprovalChoice, target: String| {
                    bind_target(
                        widget(Button::new(label).kind(kind).size(ControlSize::Small)).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ConversationMsg::DecideSubagentApproval { id, choice },
                                ));
                            },
                        ),
                        target,
                    )
                };
            let prompt = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("子代理需要你的许可才能继续")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .truncating(),
                )
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
                widget(Stack::spacer()),
                status_badge("等待批准")
                    .tone(StatusTone::Warning)
                    .compact(true),
            ));
            let detail = widget(
                ScrollView::new(ScrollAxes::Vertical)
                    .label("子代理操作详情")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.min_height = Some(LengthSpec::Px(0.0));
                        layout.max_height = Some(LengthSpec::Px(space::XXXL * 8.0));
                        layout.allow_shrink = true;
                    }),
            )
            .children(
                widget({
                    let mut text = Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Text);
                    let layout = text.style.layout_mut();
                    layout.width = Some(LengthSpec::Fill);
                    layout.white_space = WhiteSpaceSpec::PreWrap;
                    text
                })
                .value(row.detail()),
            );
            let actions = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .justify(JustifySpec::End)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                decision_button(
                    "拒绝",
                    ButtonKind::Subtle,
                    SubagentApprovalChoice::Deny,
                    target_ids::subagent_approval_target_id(id, "deny"),
                ),
                decision_button(
                    "本会话允许",
                    ButtonKind::Subtle,
                    SubagentApprovalChoice::AllowForSession,
                    target_ids::subagent_approval_target_id(id, "session"),
                ),
                decision_button(
                    "批准",
                    ButtonKind::Primary,
                    SubagentApprovalChoice::AllowOnce,
                    target_ids::subagent_approval_target_id(id, "approve"),
                ),
            ));
            let card = widget(
                InteractionRequestCard::new(Arc::<str>::from(format!("子代理 · {tool}")))
                    .kind(CardKind::Outlined),
            )
            .slot(prompt, |card, id| card.prompt(id))
            .slot(detail, |card, id| card.body(id))
            .slot(actions, |mut card, id| {
                card.actions.push(id);
                card
            });
            widget(Stack::column(0.0).min_width(LengthSpec::Px(0.0)))
                .visible(move || {
                    row.conversation_id().get() == shell.active_conversation_id().get()
                })
                .children(card)
        })
        .container(widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Md)
                .min_width(LengthSpec::Px(0.0)),
        ))
}
