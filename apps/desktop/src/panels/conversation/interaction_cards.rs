use std::sync::Arc;

use lilia_harness::{ApprovalChange, ApprovalDescription};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, ChipElExt, IntoView, Store, StoreList, StorePath, dynamic, status_badge, text_input,
    when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, Checkbox, Chip, ControlSize, FormField, IconGlyph,
    InteractionRequestCard, JustifySpec, LengthSpec, NativeMarkdown, NodeStyle, RichTextEvent,
    ScrollAxes, ScrollView, SemanticColorRole, Stack, StatusTone, Text, TextChanged, TextInput,
    TextSubmitted, ToggleChanged, WhiteSpaceSpec,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SemanticColorMix, SpacingStep, TextWeight, TypeRole, space,
};
use nana_ui::{ButtonKind, CardKind};

use crate::messages::{ConversationMsg, DesktopMessage};
use crate::panels::{horizontal_scroll_strip, truncating_text};
use crate::store::{
    ApprovalRow, ApprovalRowStoreFields, AskUserCardRowStoreFields, AskUserOptionRowStoreFields,
    AskUserQuestionRowStoreFields, ConversationStoreStoreFields, InteractionsStoreStoreFields,
    PlanReviewCardRowStoreFields, TaskCard, WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

use super::dispatch_markdown_event;

/// How strongly old and new text are tinted, as in a diff.
const WASH: f32 = 0.14;

pub(super) fn build_approval_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.interactions().approvals().is_empty(),
        move || {
            let is_one_task = move || matches!(&conv.interactions().approvals().get()[..], [row] if row.task.is_some());
            let header = when(
                move || !is_one_task(),
                move || {
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("待确认操作")
                                .role(TypeRole::Hint)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Warning)
                                .nowrap(true),
                        )
                        .flex_shrink(0.0),
                        widget(Stack::spacer()),
                        when(
                            move || {
                                let rows = conv.interactions().approvals().get();
                                let counted =
                                    rows.iter().filter(|row| row.counts_for_approve_all());
                                counted.count() > 1
                            },
                            move || {
                                bind_target(
                                    widget(
                                        Button::new("全部批准")
                                            .kind(ButtonKind::Primary)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                ConversationMsg::ApproveAllPending,
                                            ));
                                        },
                                    ),
                                    target_ids::APPROVAL_APPROVE_ALL,
                                )
                            },
                        ),
                    ))
                },
            );

            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                header,
                conv.interactions()
                    .approvals()
                    .keyed(|item| item.card_key())
                    .each(move |item| {
                        if let Some(task) = item.task().get_untracked() {
                            return task_card(&item.get_untracked(), task).into_any();
                        }
                        let action_id = item.action_id().get_untracked();
                        let initial_tool = item.tool().get_untracked();
                        let can_last = lilia_harness::grant_can_last(&initial_tool);

                        let prompt_view = widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("请确认是否允许执行此工具操作")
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

                        let detail_scroll = widget(
                            ScrollView::new(ScrollAxes::Vertical)
                                .label("审批详情")
                                .with_layout(|layout| {
                                    layout.width = Some(LengthSpec::Fill);
                                    layout.min_width = Some(LengthSpec::Px(0.0));
                                    layout.min_height = Some(LengthSpec::Px(0.0));
                                    layout.max_height = Some(LengthSpec::Px(space::XXXL * 14.0));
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
                            .value(item.summary()),
                        );

                        let reason_action_id = action_id.clone();
                        let reason_input = bind_target(
                            text_input()
                                .label("拒绝原因")
                                .placeholder("可选：填写拒绝原因或给代理的调整建议...")
                                .value(move || {
                                    conv.interactions()
                                        .approval_rejection_reasons()
                                        .get()
                                        .get(&reason_action_id)
                                        .cloned()
                                        .unwrap_or_default()
                                })
                                .on_cx({
                                    let action_id = action_id.clone();
                                    move |_, ev: &TextChanged, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            ConversationMsg::SetApprovalRejectionReason {
                                                action_id: action_id.clone(),
                                                reason: ev.value.to_string(),
                                            },
                                        ));
                                    }
                                }),
                            target_ids::approval_deny_reason_target_id(&action_id),
                        );

                        let detail_body = widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Sm)
                                .width(LengthSpec::Fill)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((detail_scroll, reason_input));

                        let deny_reason_action_id = action_id.clone();
                        let deny_btn = bind_target(
                            widget(
                                Button::new("拒绝")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                let reason = conv
                                    .interactions()
                                    .approval_rejection_reasons()
                                    .get_untracked()
                                    .get(&deny_reason_action_id)
                                    .map(|s| s.trim().to_owned())
                                    .filter(|s| !s.is_empty());
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ConversationMsg::ResolveApprovalWithReason {
                                        session_id: item.session_id().get_untracked(),
                                        turn_id: item.turn_id().get_untracked(),
                                        action_id: item.action_id().get_untracked(),
                                        version: item.version().get_untracked(),
                                        approved: false,
                                        reason,
                                    },
                                ));
                            }),
                            target_ids::approval_deny_target_id(&action_id),
                        );

                        let allow_session_btn = bind_target(
                            widget(
                                Button::new("本会话允许")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ConversationMsg::AllowToolForSession {
                                        session_id: item.session_id().get_untracked(),
                                        turn_id: item.turn_id().get_untracked(),
                                        action_id: item.action_id().get_untracked(),
                                        version: item.version().get_untracked(),
                                        tool: item.tool().get_untracked(),
                                    },
                                ));
                            }),
                            target_ids::approval_allow_session_target_id(&action_id),
                        );

                        let durable_target =
                            target_ids::approval_allow_durable_target_id(&action_id);
                        let allow_durable_btn = move || {
                            bind_target(
                                widget(
                                    Button::new("始终允许此类操作")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .label(move || {
                                    let (cmd_prefix, path_glob) =
                                        crate::app::turn::extract_approval_rule_scope(
                                            &item.tool().get(),
                                            &item.get().rule_subject(),
                                            None,
                                        );
                                    match cmd_prefix.or(path_glob) {
                                        Some(scope) => format!(
                                            "始终允许: {}",
                                            lilia_harness::show_hidden_characters(&scope)
                                        ),
                                        None => String::from("始终允许此类操作"),
                                    }
                                })
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        let tool_name = item.tool().get_untracked();
                                        let subject = item.get_untracked().rule_subject();
                                        let (cmd_prefix, path_glob) =
                                            crate::app::turn::extract_approval_rule_scope(
                                                &tool_name, &subject, None,
                                            );
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            ConversationMsg::AllowToolDurablyAndApprove {
                                                session_id: item.session_id().get_untracked(),
                                                turn_id: item.turn_id().get_untracked(),
                                                action_id: item.action_id().get_untracked(),
                                                version: item.version().get_untracked(),
                                                tool: tool_name,
                                                pattern: cmd_prefix.or(path_glob),
                                            },
                                        ));
                                    },
                                ),
                                durable_target.clone(),
                            )
                        };

                        let approve_btn = bind_target(
                            widget(
                                Button::new("批准")
                                    .kind(ButtonKind::Primary)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ConversationMsg::ResolveApproval {
                                        session_id: item.session_id().get_untracked(),
                                        turn_id: item.turn_id().get_untracked(),
                                        action_id: item.action_id().get_untracked(),
                                        version: item.version().get_untracked(),
                                        approved: true,
                                    },
                                ));
                            }),
                            target_ids::approval_approve_target_id(&action_id),
                        );

                        let actions_bar = widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .justify(JustifySpec::End)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            deny_btn,
                            can_last.then_some(allow_session_btn),
                            when(move || item.get().can_always_allow(), allow_durable_btn),
                            approve_btn,
                        ));

                        widget(
                            InteractionRequestCard::new(format!("需要审批 · {initial_tool}"))
                                .kind(CardKind::Outlined),
                        )
                        .bind(move |card| {
                            let next_title = format!("需要审批 · {}", item.tool().get());
                            if card.title.as_ref() != next_title {
                                card.title = Arc::from(next_title);
                            }
                        })
                        .slot(prompt_view, |card, id| card.prompt(id))
                        .slot(detail_body, |card, id| card.body(id))
                        .slot(actions_bar, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
                        .into_any()
                    })
                    .container(widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Md)
                            .min_width(LengthSpec::Px(0.0)),
                    )),
            ))
        },
    )
}

fn action_button(
    label: &'static str,
    kind: ButtonKind,
    target: String,
    message: impl Fn() -> ConversationMsg + Send + 'static,
) -> AnyView {
    bind_target(
        widget(Button::new(label).kind(kind).size(ControlSize::Small)).on_cx(
            move |_, _: &Activate, cx| cx.dispatch_program_all(DesktopMessage::from(message())),
        ),
        target,
    )
    .into_any()
}

/// An agent wants to change tasks, a design principle or the note of a milestone. The row is built anew when any of it changes.
fn task_card(row: &ApprovalRow, task: TaskCard) -> impl IntoView {
    let line = |text: &str| {
        let mut line = Text::new(text).role(TypeRole::Body);
        let layout = line.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.white_space = WhiteSpaceSpec::PreWrap;
        line
    };
    let muted = |text: &str| line(text).color(SemanticColorRole::Muted);
    let ApprovalDescription {
        title,
        note,
        changes,
        outdated,
    } = task.shown;
    let is_outdated = outdated.is_some();
    let changes: Vec<_> = changes
        .iter()
        .map(|change| match change {
            ApprovalChange::Check(text) => widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    IconGlyph::new(tabler::CHECK)
                        .size_role(TypeRole::Body)
                        .role(SemanticColorRole::Success)
                        .decorative(),
                )
                .flex_shrink(0.0),
                widget(line(text)).flex_shrink(1.0),
            ))
            .into_any(),
            ApprovalChange::Rewrite {
                label,
                before,
                after,
            } => {
                let wash = |text: &Option<String>, role| {
                    let block = Stack::column(0.0)
                        .padding_step(SpacingStep::Md, SpacingStep::Xs)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0))
                        .surface_mix(SemanticColorMix::new(
                            role,
                            SemanticColorRole::Surface,
                            WASH,
                        ))
                        .radius(RadiusTier::Sm);
                    text.as_ref()
                        .map(|text| widget(block).children(widget(line(text))))
                };
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(muted(label)),
                    wash(before, SemanticColorRole::Danger),
                    wash(after, SemanticColorRole::Success),
                ))
                .into_any()
            }
            ApprovalChange::NewTask { title, fields } => {
                let fields: Vec<_> = fields
                    .iter()
                    .map(|field| widget(muted(&field.to_text())))
                    .collect();
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((widget(line(title).weight(TextWeight::Medium)), fields))
                .into_any()
            }
            change => widget(line(&change.to_text())).into_any(),
        })
        .collect();
    let has_changes = !changes.is_empty();

    let answer = |approved: bool, shown: String| {
        let row = row.clone();
        move || ConversationMsg::AnswerTaskApproval {
            session_id: row.session_id.clone(),
            turn_id: row.turn_id.clone(),
            action_id: row.action_id.clone(),
            version: row.version,
            approved,
            shown: shown.clone(),
        }
    };
    let (decline, approve) = if is_outdated {
        ("知道了", None)
    } else if task.finishes {
        ("暂不完成", Some("完成任务"))
    } else {
        ("拒绝", Some("批准"))
    };
    let mut actions = vec![action_button(
        decline,
        ButtonKind::Ghost,
        target_ids::approval_deny_target_id(&row.action_id),
        answer(false, row.shown_digest()),
    )];
    if let Some(shown) = task.criteria_only.filter(|_| !is_outdated) {
        actions.push(action_button(
            "只勾选条件",
            ButtonKind::Subtle,
            target_ids::approval_criteria_only_target_id(&row.action_id),
            answer(true, shown),
        ));
    }
    if let Some(approve) = approve {
        actions.push(action_button(
            approve,
            ButtonKind::Primary,
            target_ids::approval_approve_target_id(&row.action_id),
            answer(true, row.shown_digest()),
        ));
    }

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .padding(space::LG)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .surface(SemanticColorRole::Surface)
            .border(SemanticColorRole::Border, HAIRLINE)
            .radius(RadiusTier::Lg),
    )
    .children((
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xs)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            task.hook_note
                .map(|note| widget(line(&note).color(SemanticColorRole::Warning))),
            widget(line(&title).weight(TextWeight::Semibold)),
            note.map(|note| widget(muted(&note))),
        )),
        has_changes.then(|| {
            widget(
                ScrollView::new(ScrollAxes::Vertical)
                    .label("修改内容")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.min_height = Some(LengthSpec::Px(0.0));
                        layout.max_height = Some(LengthSpec::Px(space::XXXL * 14.0));
                        layout.allow_shrink = true;
                    }),
            )
            .children(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(changes),
            )
        }),
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(actions),
    ))
}

pub(super) fn build_plan_review_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.interactions().pending_plan_reviews().is_empty(),
        move || {
            conv.interactions()
                .pending_plan_reviews()
                .keyed(|plan| plan.interaction_id.clone())
                .each(move |plan| {
                    let interaction_id = plan.interaction_id().get_untracked();
                    let feedback_get_id = interaction_id.clone();
                    let feedback_set_id = interaction_id.clone();
                    let feedback_disabled_id = interaction_id.clone();
                    let cancel_id = interaction_id.clone();
                    let revise_id = interaction_id.clone();
                    let approve_id = interaction_id.clone();
                    let initial_title = plan.title().get_untracked();
                    let initial_card_title = if initial_title.trim().is_empty() {
                        String::from("待确认计划")
                    } else {
                        format!("待确认计划 · {initial_title}")
                    };

                    let steps_view = when(
                        move || !plan.steps().get().is_empty(),
                        move || {
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .padding_step(SpacingStep::Md, SpacingStep::Sm)
                                    .surface(SemanticColorRole::Subtle)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children(dynamic(
                                move || plan.steps().get(),
                                |steps| {
                                    widget(
                                        Stack::column(0.0)
                                            .gap_step(SpacingStep::Xs)
                                            .min_width(LengthSpec::Px(0.0)),
                                    )
                                    .with(|step_col| {
                                        for (idx, step) in steps.iter().enumerate() {
                                            let line = if step.detail.trim().is_empty() {
                                                format!("{}. {}", idx + 1, step.title)
                                            } else {
                                                format!(
                                                    "{}. {} — {}",
                                                    idx + 1,
                                                    step.title,
                                                    step.detail
                                                )
                                            };
                                            step_col.add(widget(
                                                Text::new(line)
                                                    .role(TypeRole::Hint)
                                                    .color(SemanticColorRole::Text),
                                            ));
                                        }
                                    })
                                },
                            ))
                        },
                    );

                    let plan_md_view = when(
                        move || !plan.plan_markdown().get().trim().is_empty(),
                        move || {
                            let mut md_style = NodeStyle::default();
                            {
                                let layout = md_style.layout_mut();
                                layout.width = Some(LengthSpec::Fill);
                                layout.min_width = Some(LengthSpec::Px(0.0));
                            }
                            let initial_md = plan.plan_markdown().get_untracked();
                            let mut last_md = initial_md.clone();
                            widget(
                                Stack::fill_column(0.0)
                                    .grow(0.0)
                                    .shrink(1.0)
                                    .width(LengthSpec::Fill)
                                    .min_width(LengthSpec::Px(0.0))
                                    .with_layout(|layout| {
                                        layout.max_height =
                                            Some(LengthSpec::Px(space::XXXL * 14.0));
                                    }),
                            )
                            .children(
                                widget(ScrollView::fill(ScrollAxes::Vertical).label("计划内容"))
                                    .children(
                                        widget(
                                            NativeMarkdown::parse(&initial_md)
                                                .code_actions(true)
                                                .copy_label("复制")
                                                .preview_label("预览")
                                                .style(md_style),
                                        )
                                        .bind(move |md| {
                                            let next = plan.plan_markdown().get();
                                            if next != last_md {
                                                *md = NativeMarkdown::parse(&next)
                                                    .code_actions(true)
                                                    .copy_label("复制")
                                                    .preview_label("预览")
                                                    .style(md.style.clone());
                                                last_md = next;
                                            }
                                        })
                                        .on_cx(
                                            |_, ev: &RichTextEvent, cx| {
                                                dispatch_markdown_event(ev, cx)
                                            },
                                        ),
                                    ),
                            )
                        },
                    );

                    let risks_view = when(
                        move || !plan.risks().get().is_empty(),
                        move || {
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xxs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    Text::new("注意事项与风险")
                                        .role(TypeRole::Hint)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Warning),
                                ),
                                dynamic(
                                    move || plan.risks().get(),
                                    |risks| {
                                        widget(
                                            Stack::column(0.0)
                                                .gap_step(SpacingStep::Xxs)
                                                .min_width(LengthSpec::Px(0.0)),
                                        )
                                        .with(|risk_col| {
                                            for risk in risks {
                                                risk_col.add(widget(
                                                    Text::new(format!("• {risk}"))
                                                        .role(TypeRole::Hint)
                                                        .color(SemanticColorRole::Muted),
                                                ));
                                            }
                                        })
                                    },
                                ),
                            ))
                        },
                    );

                    let feedback_submit_id = interaction_id.clone();
                    let feedback_input = widget(
                        FormField::new("计划修改意见")
                            .hint("如需调整计划，请输入修改意见后按回车提交"),
                    )
                    .control(bind_target(
                        text_input()
                            .label("计划修改意见")
                            .placeholder("输入修改意见...")
                            .value(move || {
                                conv.interactions()
                                    .plan_revision_feedbacks()
                                    .get()
                                    .get(&feedback_get_id)
                                    .cloned()
                                    .unwrap_or_default()
                            })
                            .on_cx(move |_, ev: &TextChanged, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    ConversationMsg::SetPlanRevisionFeedback {
                                        interaction_id: feedback_set_id.clone(),
                                        value: ev.value.to_string(),
                                    },
                                ));
                            })
                            .on_cx(move |_, _: &TextSubmitted, cx| {
                                let has_feedback = conv
                                    .interactions()
                                    .plan_revision_feedbacks()
                                    .get_untracked()
                                    .get(&feedback_submit_id)
                                    .is_some_and(|value| !value.trim().is_empty());
                                if has_feedback {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        ConversationMsg::RevisePlan {
                                            interaction_id: feedback_submit_id.clone(),
                                        },
                                    ));
                                }
                            }),
                        target_ids::plan_feedback_target_id(&interaction_id),
                    ));

                    let cancel_btn = bind_target(
                        widget(
                            Button::new("取消")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ConversationMsg::CancelInteraction {
                                    interaction_id: cancel_id.clone(),
                                },
                            ));
                        }),
                        target_ids::plan_cancel_target_id(&interaction_id),
                    );

                    let revise_btn = bind_target(
                        widget(
                            Button::new("提交修改意见")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .disabled(move || {
                            conv.interactions()
                                .plan_revision_feedbacks()
                                .get()
                                .get(&feedback_disabled_id)
                                .is_none_or(|value| value.trim().is_empty())
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ConversationMsg::RevisePlan {
                                    interaction_id: revise_id.clone(),
                                },
                            ));
                        }),
                        target_ids::plan_revise_target_id(&interaction_id),
                    );

                    let approve_btn = bind_target(
                        widget(
                            Button::new("批准并执行")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ConversationMsg::ApprovePlan {
                                    interaction_id: approve_id.clone(),
                                },
                            ));
                        }),
                        target_ids::plan_approve_target_id(&interaction_id),
                    );

                    let actions_bar = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .justify(JustifySpec::End)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((cancel_btn, revise_btn, approve_btn));

                    let prompt_view = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            IconGlyph::new(tabler::LIST_NUMBERS)
                                .size_role(TypeRole::Heading)
                                .role(SemanticColorRole::Accent)
                                .decorative(),
                        ),
                        truncating_text(move || {
                            let summary = plan.summary().get();
                            if summary.trim().is_empty() {
                                String::from("请审阅以下执行步骤与风险提示")
                            } else {
                                summary
                            }
                        })
                        .foreground(Some(SemanticColorRole::Muted)),
                        widget(Stack::spacer()),
                        status_badge("待确认计划")
                            .tone(StatusTone::Warning)
                            .compact(true),
                    ));

                    let body_view = widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        steps_view,
                        plan_md_view,
                        risks_view,
                        feedback_input,
                    ));

                    widget(InteractionRequestCard::new(initial_card_title).kind(CardKind::Outlined))
                        .bind(move |card| {
                            let next_title = plan.title().get();
                            let card_title = if next_title.trim().is_empty() {
                                String::from("待确认计划")
                            } else {
                                format!("待确认计划 · {next_title}")
                            };
                            if card.title.as_ref() != card_title {
                                card.title = Arc::from(card_title);
                            }
                        })
                        .slot(prompt_view, |card, id| card.prompt(id))
                        .slot(body_view, |card, id| card.body(id))
                        .slot(actions_bar, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
                })
                .container(widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Md)
                        .min_width(LengthSpec::Px(0.0)),
                ))
        },
    )
}

pub(super) fn build_ask_user_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.interactions().pending_ask_users().is_empty(),
        move || {
            conv.interactions().pending_ask_users()
                .keyed(|form| form.interaction_id.clone())
                .each(move |form| {
                    let interaction_id = form.interaction_id().get_untracked();
                    let submit_id = interaction_id.clone();
                    let submit_disabled_id = interaction_id.clone();
                    let cancel_id = interaction_id.clone();
                    let initial_prompt = form.prompt().get_untracked();
                    let prompt_title = if initial_prompt.trim().is_empty() {
                        String::from("需要你的确认")
                    } else {
                        initial_prompt
                    };

                    let prompt_view = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            IconGlyph::new(tabler::HELP_CIRCLE)
                                .size_role(TypeRole::Heading)
                                .role(SemanticColorRole::Accent)
                                .decorative(),
                        ),
                        widget(
                            Text::new("请回答以下问题后提交")
                                .role(TypeRole::Hint)
                                .color(SemanticColorRole::Muted),
                        ),
                        widget(Stack::spacer()),
                        status_badge("等待回答")
                            .tone(StatusTone::Info)
                            .compact(true),
                    ));

                    let questions_interaction_id = interaction_id.clone();
                    let questions_col = form
                        .questions()
                        .keyed(|q| q.id.clone())
                        .each(move |q| {
                            let q_id = q.id().get_untracked();
                            let q_title = if q.multi_select().get_untracked() {
                                format!("{}（可多选）", q.question().get_untracked())
                            } else {
                                q.question().get_untracked()
                            };
                            let opt_inter_id = questions_interaction_id.clone();
                            let opt_q_id = q_id.clone();

                            let opts_row = when(
                                move || !q.options().get().is_empty(),
                                move || {
                                    let opt_inter_id = opt_inter_id.clone();
                                    let opt_q_id = opt_q_id.clone();
                                    widget(horizontal_scroll_strip("可选项列表")).children(
                                        q.options()
                                            .keyed(|opt| opt.value.clone())
                                            .each(move |opt| {
                                                let opt_val = opt.value().get_untracked();
                                                let key = format!(
                                                    "{opt_inter_id}::{opt_q_id}::{opt_val}"
                                                );
                                                let target =
                                                    target_ids::ask_user_option_target_id(&key);
                                                let opt_label = opt.label().get_untracked();
                                                let opt_desc = opt.description().get_untracked();
                                                let label = if opt_desc.trim().is_empty() {
                                                    opt_label
                                                } else {
                                                    format!("{opt_label} · {opt_desc}")
                                                };
                                                let inter_id = opt_inter_id.clone();
                                                let q_id_msg = opt_q_id.clone();
                                                let multi = q.multi_select().get_untracked();

                                                if multi {
                                                    let key_checked = key.clone();
                                                    bind_target(
                                                        widget(Checkbox::new(label, false))
                                                            .checked(move || {
                                                                conv.interactions()
                                                                    .ask_user_selected()
                                                                    .get()
                                                                    .iter()
                                                                    .any(|s| s == &key_checked)
                                                            })
                                                            .on_cx(
                                                                move |_, _: &ToggleChanged, cx| {
                                                                    cx.dispatch_program_all(
                                                                        DesktopMessage::from(
                                                                            ConversationMsg::ToggleAskUserOption {
                                                                                interaction_id: inter_id.clone(),
                                                                                question_id: q_id_msg.clone(),
                                                                                value: opt_val.clone(),
                                                                                multi_select: true,
                                                                            },
                                                                        ),
                                                                    );
                                                                },
                                                            ),
                                                        target,
                                                    )
                                                    .into_any()
                                                } else {
                                                    let key_selected = key.clone();
                                                    bind_target(
                                                        widget(
                                                            Chip::new(label)
                                                                .size(ControlSize::Small),
                                                        )
                                                        .selected(move || {
                                                            conv.interactions()
                                                                .ask_user_selected()
                                                                .get()
                                                                .iter()
                                                                .any(|s| s == &key_selected)
                                                        })
                                                        .on_cx(move |_, _: &Activate, cx| {
                                                            cx.dispatch_program_all(
                                                                DesktopMessage::from(
                                                                    ConversationMsg::ToggleAskUserOption {
                                                                        interaction_id: inter_id
                                                                            .clone(),
                                                                        question_id: q_id_msg
                                                                            .clone(),
                                                                        value: opt_val.clone(),
                                                                        multi_select: false,
                                                                    },
                                                                ),
                                                            );
                                                        }),
                                                        target,
                                                    )
                                                    .into_any()
                                                }
                                            })
                                            .container(widget(
                                                Stack::row(0.0).gap_step(SpacingStep::Xs),
                                            )),
                                    )
                                },
                            );

                            let free_text_key = format!("{questions_interaction_id}::{q_id}");
                            let free_text_submit_inter_id = questions_interaction_id.clone();
                            let q_free_input = when(
                                move || q.allow_free_text().get(),
                                move || {
                                    let value_key = free_text_key.clone();
                                    let change_key = free_text_key.clone();
                                    let submit_inter_id = free_text_submit_inter_id.clone();
                                    bind_target(
                                        widget(
                                            TextInput::new("")
                                                .accessible_name("补充说明或自定义回答"),
                                        )
                                        .placeholder("输入补充说明或自定义回答（回车提交）...")
                                        .value(move || {
                                            conv.interactions().ask_user_free_texts()
                                                .get()
                                                .get(&value_key)
                                                .cloned()
                                                .unwrap_or_default()
                                        })
                                        .on_cx(move |_, ev: &TextChanged, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                ConversationMsg::SetAskUserFreeText {
                                                    key: change_key.clone(),
                                                    value: ev.value.to_string(),
                                                },
                                            ));
                                        })
                                        .on_cx(move |_, _: &TextSubmitted, cx| {
                                            let questions = form.questions().get_untracked();
                                            let selected = conv.interactions().ask_user_selected().get_untracked();
                                            let free_texts =
                                                conv.interactions().ask_user_free_texts().get_untracked();
                                            let ready = !questions.is_empty()
                                                && questions.iter().all(|qq| {
                                                    let opt_prefix = format!(
                                                        "{submit_inter_id}::{}::",
                                                        qq.id
                                                    );
                                                    let has_opt = selected
                                                        .iter()
                                                        .any(|s| s.starts_with(&opt_prefix));
                                                    let free_key =
                                                        format!("{submit_inter_id}::{}", qq.id);
                                                    let has_free = qq.allow_free_text
                                                        && free_texts
                                                            .get(&free_key)
                                                            .is_some_and(|v| !v.trim().is_empty());
                                                    has_opt || has_free
                                                });
                                            if ready {
                                                cx.dispatch_program_all(DesktopMessage::from(
                                                    ConversationMsg::SubmitAskUser {
                                                        interaction_id: submit_inter_id.clone(),
                                                    },
                                                ));
                                            }
                                        }),
                                        target_ids::ask_user_free_text_target_id(&free_text_key),
                                    )
                                },
                            );

                            let control_stack = widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((opts_row, q_free_input));

                            widget(FormField::new(q_title)).control(control_stack)
                        })
                        .container(widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Md)
                                .min_width(LengthSpec::Px(0.0)),
                        ));

                    let questions_scroll = widget(
                        ScrollView::new(ScrollAxes::Vertical)
                            .label("问题列表")
                            .with_layout(|layout| {
                                layout.width = Some(LengthSpec::Fill);
                                layout.min_width = Some(LengthSpec::Px(0.0));
                                layout.min_height = Some(LengthSpec::Px(0.0));
                                layout.max_height = Some(LengthSpec::Px(space::XXXL * 21.0));
                                layout.allow_shrink = true;
                            }),
                    )
                    .children(questions_col);

                    let cancel_btn = bind_target(
                        widget(
                            Button::new("取消")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ConversationMsg::CancelInteraction {
                                    interaction_id: cancel_id.clone(),
                                },
                            ));
                        }),
                        target_ids::ask_user_cancel_target_id(&interaction_id),
                    );

                    let submit_btn = bind_target(
                        widget(
                            Button::new("提交回答")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small),
                        )
                        .disabled(move || {
                            let questions = form.questions().get();
                            if questions.is_empty() {
                                return true;
                            }
                            let selected = conv.interactions().ask_user_selected().get();
                            let free_texts = conv.interactions().ask_user_free_texts().get();
                            !questions.iter().all(|q| {
                                let opt_prefix = format!("{submit_disabled_id}::{}::", q.id);
                                let has_opt = selected.iter().any(|s| s.starts_with(&opt_prefix));
                                let free_key = format!("{submit_disabled_id}::{}", q.id);
                                let has_free = q.allow_free_text
                                    && free_texts
                                        .get(&free_key)
                                        .is_some_and(|v| !v.trim().is_empty());
                                has_opt || has_free
                            })
                        })
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ConversationMsg::SubmitAskUser {
                                    interaction_id: submit_id.clone(),
                                },
                            ));
                        }),
                        target_ids::ask_user_submit_target_id(&interaction_id),
                    );

                    let actions_bar = widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .justify(JustifySpec::End)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((cancel_btn, submit_btn));

                    widget(InteractionRequestCard::new(prompt_title).kind(CardKind::Outlined))
                        .bind(move |card| {
                            let next_prompt = form.prompt().get();
                            let next_title = if next_prompt.trim().is_empty() {
                                "需要你的确认"
                            } else {
                                next_prompt.as_str()
                            };
                            if card.title.as_ref() != next_title {
                                card.title = Arc::from(next_title);
                            }
                        })
                        .slot(prompt_view, |card, id| card.prompt(id))
                        .slot(questions_scroll, |card, id| card.body(id))
                        .slot(actions_bar, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
                })
                .container(widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Md)
                        .min_width(LengthSpec::Px(0.0)),
                ))
        },
    )
}
