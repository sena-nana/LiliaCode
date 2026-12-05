use std::sync::Arc;

use lilia_harness::LiliaMode;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, button, callout, dynamic, empty_state, status_badge,
    text, text_input, when, widget,
};
use nana_ui::runtime::{
    ActionId, ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, Checkbox, Chip,
    ChipDismissed, ControlSize, FormField, Icon, IconGlyph, InteractionRequestCard, JustifySpec,
    LengthSpec, MenuItemMark, NativeMarkdown, NodeStyle, PopoverPlacement, ScrollAxes, ScrollView,
    SemanticColorRole, Stack, StatusTone, Text, TextArea, TextChanged, TextCompletion,
    TextCompletionAccepted, TextCompletionEdit, TextInput, TextSelection, TextSubmitted,
    ToggleChanged, WhiteSpaceSpec,
};
use nana_ui::theme::{
    HAIRLINE, RadiusTier, SpacingStep, TextWeight, ThemeToken, TypeRole,
};
use nana_ui::{ButtonKind, CardKind};

use crate::actions::action_id_for_mode;
use crate::composer::{
    active_mention_query, format_attachment_size, match_workspace_mentions,
    matching_slash_commands,
};
use crate::messages::{ConversationMsg, SettingsMsg, ShellMsg};
use crate::panels::{
    CHAT_CONTENT_MAX_WIDTH, build_composer_status_bar, build_settings_view, build_timeline_row,
    composer_card, composer_send_button, flatten_composer_textarea, timeline_icon_disc,
    vertical_fill_scroll, vertical_fill_scroll_gutter,
};
use crate::store::{
    ApprovalRowStoreFields, AskUserCardRowStoreFields, AskUserOptionRowStoreFields,
    AskUserQuestionRowStoreFields, ComposerAttachmentRowStoreFields, ComposerSkillRow,
    ConversationStoreStoreFields, PlanReviewCardRowStoreFields, SettingsSection,
    SettingsStoreStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, WorkspaceFileEntryRow, has_blocking_interaction,
    mode_label_zh,
};
use crate::target_ids::{self, bind_target};

const STREAMING_REPLY_MAX_HEIGHT_PX: f32 = 340.0;
const PLAN_PREVIEW_MAX_HEIGHT_PX: f32 = 220.0;

pub fn build_center_stage(store: Store<WorkbenchStore>) -> impl IntoView {
    dynamic(
        move || store.shell().active_tab().get() == WorkbenchTab::Settings,
        move |is_settings| {
            if *is_settings {
                build_settings_view(store).into_any()
            } else {
                build_conversation_canvas(store).into_any()
            }
        },
    )
    .grow()
}

fn build_conversation_canvas(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let top_stage = dynamic(
        move || {
            let active_generating = conv.is_generating().get()
                && conv.generating_task_id().get() == shell.active_task_id().get();
            conv.timeline_entries().is_empty() && !active_generating
        },
        move |is_empty| {
            if *is_empty {
                widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Xl)
                        .align(AlignSpec::Center)
                        .justify(JustifySpec::Center)
                        .width(LengthSpec::Percent(100.0))
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(build_welcome_header(store))
                .into_any()
            } else {
                widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Xl)
                        .width(LengthSpec::Percent(100.0))
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    build_message_timeline(store),
                    build_live_streaming_row(store),
                ))
                .into_any()
            }
        },
    )
    .grow();

    let body = widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Xl)
            .width(LengthSpec::Percent(100.0))
            .max_width(CHAT_CONTENT_MAX_WIDTH)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.margin_left = Some(LengthSpec::Auto);
                layout.margin_right = Some(LengthSpec::Auto);
            }),
    )
    .children((
        top_stage,
        build_approval_section(store),
        build_plan_review_section(store),
        build_ask_user_section(store),
        build_composer_block(store),
    ));

    widget(
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .padding_step(SpacingStep::PageTight, SpacingStep::Xxxl)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(body)
}

fn build_welcome_header(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    let welcome_state = empty_state(move || {
        if let Some(project) = active_project_name(store) {
            Arc::<str>::from(format!("在 {project} 中开始新任务"))
        } else {
            Arc::<str>::from("今天想推进什么任务？")
        }
    })
    .message(move || {
        let active_profile = conv.active_profile_name().get();
        let mode = if active_profile.is_empty() {
            format!("{}模式", mode_label_zh(&conv.active_mode().get()))
        } else {
            format!("配置 {active_profile}")
        };
        Some(format!("{mode} · 输入 @ 引用文件，输入 / 使用命令").into())
    });

    bind_target(
        widget(
            Stack::column(0.0)
                .align(AlignSpec::Center)
                .width(LengthSpec::Percent(100.0))
                .min_width(LengthSpec::Px(0.0)),
        ),
        target_ids::TIMELINE,
    )
    .children(welcome_state)
}

fn build_live_streaming_row(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    when(
        move || {
            conv.is_generating().get()
                && conv.generating_task_id().get() == shell.active_task_id().get()
        },
        move || {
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
                    conv.streaming_reply_text().get().trim().is_empty()
                        && !conv.streaming_status_label().get().trim().is_empty()
                },
                move || {
                    text(move || conv.streaming_status_label().get())
                        .foreground(Some(SemanticColorRole::Muted))
                },
            );

            let reasoning_block = when(
                move || !conv.streaming_reasoning_text().get().trim().is_empty(),
                move || {
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xxs)
                            .padding_step(SpacingStep::Lg, SpacingStep::Md)
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::BorderSoft, HAIRLINE)
                            .radius(RadiusTier::Sm)
                            .width(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("思考过程")
                                .role(TypeRole::Hint)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Muted),
                        ),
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
                        .value(move || conv.streaming_reasoning_text().get()),
                    ))
                },
            );

            let reply_text = when(
                move || !conv.streaming_reply_text().get().is_empty(),
                move || {
                    let mut style = NodeStyle::default();
                    {
                        let layout = style.layout_mut();
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                    }
                    let initial = conv.streaming_reply_text().get_untracked();
                    let mut last_source = initial.clone();
                    widget(NativeMarkdown::parse(&initial).style(style)).bind(move |md| {
                        let next = conv.streaming_reply_text().get();
                        if next != last_source {
                            *md = NativeMarkdown::parse(&next).style(md.style.clone());
                            last_source = next;
                        }
                    })
                },
            );

            let stream_inner = widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((status_line, reasoning_block, reply_text));

            let body = widget(
                Stack::column(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.max_height = Some(LengthSpec::Px(STREAMING_REPLY_MAX_HEIGHT_PX));
                    }),
            )
            .children(
                widget(
                    ScrollView::new(ScrollAxes::Vertical)
                        .label("实时回复")
                        .follow_end(true)
                        .with_layout(|layout| {
                            layout.width = Some(LengthSpec::Fill);
                            layout.min_width = Some(LengthSpec::Px(0.0));
                            layout.min_height = Some(LengthSpec::Px(0.0));
                            layout.max_height = Some(LengthSpec::Px(STREAMING_REPLY_MAX_HEIGHT_PX));
                            layout.allow_shrink = true;
                        }),
                )
                .children(stream_inner),
            );

            bind_target(
                widget(
                    Stack::row(0.0)
                        .align(AlignSpec::Start)
                        .width(LengthSpec::Fill)
                        .shrink(1.0)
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

fn build_message_timeline(store: Store<WorkbenchStore>) -> impl IntoView {
    let list = store
        .conversation()
        .timeline_entries()
        .keyed(|row| row.id.clone())
        .each_virtual(64.0, build_timeline_row)
        .measured()
        .gap(0.0)
        .scroll_view(vertical_fill_scroll_gutter("对话时间线").follow_end(true))
        .grow();
    bind_target(
        widget(
            Stack::fill_column(0.0)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .min_height(LengthSpec::Px(0.0)),
        ),
        target_ids::TIMELINE,
    )
    .children(list)
}

fn build_approval_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.approvals().is_empty(),
        move || {
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Md)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Text::new("待确认操作")
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .color(SemanticColorRole::Warning),
                ),
                conv.approvals()
                    .keyed(|item| item.action_id.clone())
                    .each(|item| {
                        let action_id = item.action_id().get_untracked();
                        let initial_tool = item.tool().get_untracked();

                        let prompt_view = widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            text(item.summary()).foreground(Some(SemanticColorRole::Muted)),
                            widget(Stack::spacer()),
                            status_badge("等待批准")
                                .tone(StatusTone::Warning)
                                .compact(true),
                        ));

                        let deny_btn = bind_target(
                            button("拒绝").kind(ButtonKind::Subtle).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ResolveApproval {
                                            session_id: item.session_id().get_untracked(),
                                            turn_id: item.turn_id().get_untracked(),
                                            action_id: item.action_id().get_untracked(),
                                            version: item.version().get_untracked(),
                                            approved: false,
                                        }));
                                },
                            ),
                            target_ids::approval_deny_target_id(&action_id),
                        );

                        let approve_btn = bind_target(
                            button("批准").kind(ButtonKind::Primary).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ResolveApproval {
                                            session_id: item.session_id().get_untracked(),
                                            turn_id: item.turn_id().get_untracked(),
                                            action_id: item.action_id().get_untracked(),
                                            version: item.version().get_untracked(),
                                            approved: true,
                                        }));
                                },
                            ),
                            target_ids::approval_approve_target_id(&action_id),
                        );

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
                        .slot(deny_btn, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
                        .slot(approve_btn, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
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

fn build_plan_review_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.pending_plan_reviews().is_empty(),
        move || {
            conv.pending_plan_reviews()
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
                                    .padding_step(SpacingStep::Lg, SpacingStep::Md)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::BorderSoft, HAIRLINE)
                                    .radius(RadiusTier::Sm)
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
                                            Some(LengthSpec::Px(PLAN_PREVIEW_MAX_HEIGHT_PX));
                                    }),
                            )
                            .children(
                                widget(vertical_fill_scroll("计划内容")).children(
                                    widget(NativeMarkdown::parse(&initial_md).style(md_style))
                                        .bind(move |md| {
                                            let next = plan.plan_markdown().get();
                                            if next != last_md {
                                                *md = NativeMarkdown::parse(&next)
                                                    .style(md.style.clone());
                                                last_md = next;
                                            }
                                        }),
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

                    let feedback_input = widget(
                        FormField::new("计划修改意见").hint("如需调整计划，请输入修改意见"),
                    )
                    .control(bind_target(
                        text_input()
                            .label("计划修改意见")
                            .placeholder("输入修改意见...")
                            .value(move || {
                                conv.plan_revision_feedbacks()
                                    .get()
                                    .get(&feedback_get_id)
                                    .cloned()
                                    .unwrap_or_default()
                            })
                            .on_cx(move |_, ev: &TextChanged, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::SetPlanRevisionFeedback {
                                        interaction_id: feedback_set_id.clone(),
                                        value: ev.value.to_string(),
                                    }));
                            }),
                        target_ids::plan_feedback_target_id(&interaction_id),
                    ));

                    let cancel_btn = bind_target(
                        button("取消").kind(ButtonKind::Text).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::CancelInteraction {
                                        interaction_id: cancel_id.clone(),
                                    }));
                            },
                        ),
                        target_ids::plan_cancel_target_id(&interaction_id),
                    );

                    let revise_btn = bind_target(
                        button("提交修改意见")
                            .kind(ButtonKind::Subtle)
                            .disabled(move || {
                                conv.plan_revision_feedbacks()
                                    .get()
                                    .get(&feedback_disabled_id)
                                    .is_none_or(|value| value.trim().is_empty())
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::RevisePlan {
                                        interaction_id: revise_id.clone(),
                                    }));
                            }),
                        target_ids::plan_revise_target_id(&interaction_id),
                    );

                    let approve_btn = bind_target(
                        button("批准并执行").kind(ButtonKind::Primary).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ApprovePlan {
                                        interaction_id: approve_id.clone(),
                                    }));
                            },
                        ),
                        target_ids::plan_approve_target_id(&interaction_id),
                    );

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
                        text(move || {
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
                    .children((steps_view, plan_md_view, risks_view, feedback_input));

                    widget(
                        InteractionRequestCard::new(initial_card_title).kind(CardKind::Outlined),
                    )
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
                    .slot(cancel_btn, |mut card, id| {
                        card.actions.push(id);
                        card
                    })
                    .slot(revise_btn, |mut card, id| {
                        card.actions.push(id);
                        card
                    })
                    .slot(approve_btn, |mut card, id| {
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

fn build_ask_user_section(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.pending_ask_users().is_empty(),
        move || {
            conv.pending_ask_users()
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
                                                            conv.ask_user_selected()
                                                                .get()
                                                                .iter()
                                                                .any(|s| s == &key_checked)
                                                        })
                                                        .on_cx(move |_, _: &ToggleChanged, cx| {
                                                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ToggleAskUserOption {
                                                                    interaction_id: inter_id
                                                                        .clone(),
                                                                    question_id: q_id_msg.clone(),
                                                                    value: opt_val.clone(),
                                                                    multi_select: true,
                                                                }));
                                                        }),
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
                                                        conv.ask_user_selected()
                                                            .get()
                                                            .iter()
                                                            .any(|s| s == &key_selected)
                                                    })
                                                    .on_cx(move |_, _: &Activate, cx| {
                                                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ToggleAskUserOption {
                                                                interaction_id: inter_id.clone(),
                                                                question_id: q_id_msg.clone(),
                                                                value: opt_val.clone(),
                                                                multi_select: false,
                                                            }));
                                                    }),
                                                    target,
                                                )
                                                .into_any()
                                            }
                                        })
                                        .container(widget(
                                            Stack::row(0.0)
                                                .gap_step(SpacingStep::Xs)
                                                .wrap(true)
                                                .min_width(LengthSpec::Px(0.0)),
                                        ))
                                },
                            );

                            let free_text_key = format!("{questions_interaction_id}::{q_id}");
                            let q_free_input = when(
                                move || q.allow_free_text().get(),
                                move || {
                                    let value_key = free_text_key.clone();
                                    let change_key = free_text_key.clone();
                                    bind_target(
                                        widget(
                                            TextInput::new("")
                                                .accessible_name("补充说明或自定义回答"),
                                        )
                                        .placeholder("输入补充说明或自定义回答...")
                                        .value(move || {
                                            conv.ask_user_free_texts()
                                                .get()
                                                .get(&value_key)
                                                .cloned()
                                                .unwrap_or_default()
                                        })
                                        .on_cx(move |_, ev: &TextChanged, cx| {
                                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::SetAskUserFreeText {
                                                    key: change_key.clone(),
                                                    value: ev.value.to_string(),
                                                }));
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

                    let cancel_btn = bind_target(
                        button("取消").kind(ButtonKind::Text).on_cx(
                            move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::CancelInteraction {
                                        interaction_id: cancel_id.clone(),
                                    }));
                            },
                        ),
                        target_ids::ask_user_cancel_target_id(&interaction_id),
                    );

                    let submit_btn = bind_target(
                        button("提交回答")
                            .kind(ButtonKind::Primary)
                            .disabled(move || {
                                let prefix = format!("{submit_disabled_id}::");
                                let has_selected = conv
                                    .ask_user_selected()
                                    .get()
                                    .iter()
                                    .any(|s| s.starts_with(&prefix));
                                let has_free_text = conv
                                    .ask_user_free_texts()
                                    .get()
                                    .iter()
                                    .any(|(k, v)| k.starts_with(&prefix) && !v.trim().is_empty());
                                !has_selected && !has_free_text
                            })
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::SubmitAskUser {
                                        interaction_id: submit_id.clone(),
                                    }));
                            }),
                        target_ids::ask_user_submit_target_id(&interaction_id),
                    );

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
                        .slot(questions_col, |card, id| card.body(id))
                        .slot(cancel_btn, |mut card, id| {
                            card.actions.push(id);
                            card
                        })
                        .slot(submit_btn, |mut card, id| {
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

fn active_project_name(store: Store<WorkbenchStore>) -> Option<String> {
    let shell = store.shell();
    let project_id = shell.active_project_id().get();
    if project_id.is_empty() {
        return None;
    }
    shell
        .projects()
        .get()
        .into_iter()
        .find(|row| row.id == project_id)
        .map(|row| row.name)
}

fn mode_icon(mode: LiliaMode) -> Icon {
    match mode {
        LiliaMode::Standard => tabler::MESSAGE_CIRCLE,
        LiliaMode::Code => tabler::CODE,
        LiliaMode::Minimal => tabler::BOLT,
        LiliaMode::Creator => tabler::PALETTE,
    }
}

fn mode_hint_zh(mode: LiliaMode) -> &'static str {
    match mode {
        LiliaMode::Standard => "通用问答与任务推进",
        LiliaMode::Code => "代码、Git 差异与终端工具",
        LiliaMode::Minimal => "轻量快速响应",
        LiliaMode::Creator => "创意策划与内容构建",
    }
}

fn model_chip_label(store: Store<WorkbenchStore>) -> String {
    let settings = store.settings();
    if !settings.provider_ready().get() {
        return String::from("配置模型");
    }
    let providers = settings.providers().get();
    let model = providers
        .iter()
        .find(|provider| provider.is_default)
        .or_else(|| providers.first())
        .map(|provider| provider.model.trim().to_owned())
        .filter(|model| !model.is_empty());
    model.unwrap_or_else(|| String::from("模型就绪"))
}

fn build_quick_action_menu() -> impl IntoView {
    bind_target(
        widget(
            ActionMenu::new()
                .trigger_icon(tabler::PLUS, "附件与会话操作")
                .bare_trigger(true)
                .compact_trigger(true)
                .placement(PopoverPlacement::Top),
        )
        .children((
            bind_target(
                widget(ActionMenuItem::new("添加文件或图片附件").leading(tabler::PAPERCLIP))
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::PickComposerAttachments));
                    }),
                target_ids::COMPOSER_ATTACH_FILES,
            ),
            bind_target(
                widget(ActionMenuItem::new("粘贴剪贴板图片").leading(tabler::CLIPBOARD))
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::PasteClipboardAttachments));
                    }),
                target_ids::COMPOSER_PASTE_IMAGE,
            ),
            bind_target(
                widget(ActionMenuItem::new("压缩上下文").leading(tabler::PACKAGE))
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::CompactActiveSession));
                    }),
                target_ids::COMPOSER_COMPACT,
            ),
            bind_target(
                widget(ActionMenuItem::new("分叉会话").leading(tabler::GIT_BRANCH))
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ForkActiveSession));
                    }),
                target_ids::COMPOSER_FORK,
            ),
        )),
        target_ids::COMPOSER_QUICK_ACTIONS,
    )
}

fn build_mode_picker_menu(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    dynamic(
        move || conv.custom_profiles().get(),
        move |profiles| {
            let profiles = profiles.clone();
            let mut trigger_text = Text::new("")
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Text)
                .truncating();
            {
                let layout = trigger_text.style.layout_mut();
                layout.flex_shrink = Some(1.0);
                layout.min_width = Some(LengthSpec::Px(0.0));
            }
            let trigger_view = widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .align(AlignSpec::Center)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(trigger_text).value(move || {
                    let active_profile = conv.active_profile_name().get();
                    if active_profile.is_empty() {
                        mode_label_zh(&conv.active_mode().get()).to_owned()
                    } else {
                        active_profile
                    }
                }),
                widget(
                    IconGlyph::new(tabler::CHEVRON_DOWN)
                        .size_role(TypeRole::Hint)
                        .role(SemanticColorRole::Muted)
                        .decorative(),
                ),
            ));
            let mut trigger_style = NodeStyle::default();
            {
                let layout = trigger_style.layout_mut();
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.flex_shrink = Some(1.0);
            }
            bind_target(
                widget(
                    ActionMenu::new()
                        .bare_trigger(true)
                        .placement(PopoverPlacement::Top)
                        .trigger_style(trigger_style),
                )
                .label(move || {
                    let active_profile = conv.active_profile_name().get();
                    if active_profile.is_empty() {
                        Arc::<str>::from(mode_label_zh(&conv.active_mode().get()))
                    } else {
                        Arc::<str>::from(active_profile)
                    }
                })
                .trigger(trigger_view)
                .with(move |menu| {
                    for mode in LiliaMode::ALL {
                        let action_id = ActionId::new(action_id_for_mode(mode));
                        let mode_id = mode.as_str();
                        let label = mode_label_zh(mode_id);
                        menu.add(
                            bind_target(
                                widget(
                                    ActionMenuItem::new(label)
                                        .leading(mode_icon(mode))
                                        .hint(mode_hint_zh(mode)),
                                )
                                .bind(move |item| {
                                    let is_selected = conv.active_profile_name().get().is_empty()
                                        && conv.active_mode().get() == mode_id;
                                    item.mark = MenuItemMark::Radio(is_selected);
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::DispatchAction(action_id.clone())));
                                }),
                                target_ids::mode_target_id(mode),
                            ),
                        );
                    }

                    for profile in &profiles {
                        let profile_name = profile.name.clone();
                        let activate_name = profile_name.clone();
                        let profile_target = target_ids::composer_profile_target_id(&profile_name);
                        let base_label = mode_label_zh(&profile.base_mode);
                        let hint = if profile.instruction_preview.trim().is_empty() {
                            format!("基于{base_label}模式")
                        } else {
                            format!("基于{base_label} · {}", profile.instruction_preview)
                        };
                        menu.add(
                            bind_target(
                                widget(
                                    ActionMenuItem::new(profile_name.clone())
                                        .leading(tabler::ADJUSTMENTS)
                                        .hint(hint),
                                )
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Radio(
                                        conv.active_profile_name().get() == profile_name,
                                    );
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::ActivateCustomProfile(activate_name.clone())));
                                }),
                                profile_target,
                            ),
                        );
                    }

                    menu.add(bind_target(
                        widget(ActionMenuItem::new("管理自定义配置...").leading(tabler::SETTINGS))
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::SelectSettingsSection(SettingsSection::Profiles)));
                            }),
                        target_ids::COMPOSER_MODE_MANAGE,
                    ));
                }),
                target_ids::COMPOSER_MODE_MENU,
            )
        },
    )
}

fn build_model_picker_control(store: Store<WorkbenchStore>) -> impl IntoView {
    let settings = store.settings();
    dynamic(
        move || settings.providers().get(),
        move |providers| {
            if providers.is_empty() {
                bind_target(
                    widget(
                        Button::new("配置模型")
                            .kind(ButtonKind::Warning)
                            .size(ControlSize::Small)
                            .icon(tabler::KEY),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::SelectSettingsSection(SettingsSection::Providers)));
                    }),
                    target_ids::COMPOSER_MODEL_CONFIGURE,
                )
                .into_any()
            } else {
                let mut trigger_text = Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Text)
                    .truncating();
                {
                    let layout = trigger_text.style.layout_mut();
                    layout.flex_shrink = Some(1.0);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                }
                let trigger_view = widget(
                    Stack::row(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .align(AlignSpec::Center)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(trigger_text).value(move || model_chip_label(store)),
                    widget(
                        IconGlyph::new(tabler::CHEVRON_DOWN)
                            .size_role(TypeRole::Hint)
                            .role(SemanticColorRole::Muted)
                            .decorative(),
                    ),
                ));
                let mut trigger_style = NodeStyle::default();
                {
                    let layout = trigger_style.layout_mut();
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.flex_shrink = Some(1.0);
                }
                bind_target(
                    widget(
                        ActionMenu::new()
                            .bare_trigger(true)
                            .placement(PopoverPlacement::Top)
                            .trigger_style(trigger_style),
                    )
                    .label(move || Arc::<str>::from(model_chip_label(store)))
                    .trigger(trigger_view)
                    .with(|menu| {
                        for provider in providers {
                            let id = provider.id.clone();
                            let item_target = target_ids::composer_model_item_target_id(&id);
                            let label = format!("{} · {}", provider.label, provider.model);
                            let hint = provider.endpoint.clone();
                            let is_default = provider.is_default;
                            menu.add(
                                bind_target(
                                    widget(
                                        ActionMenuItem::new(label).leading(tabler::CPU).hint(hint),
                                    )
                                    .bind(move |item| {
                                        item.mark = MenuItemMark::Radio(is_default);
                                    })
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::SetDefaultProvider(id.clone())));
                                    }),
                                    item_target,
                                ),
                            );
                        }
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new("管理模型服务...").leading(tabler::SETTINGS),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(SettingsMsg::SelectSettingsSection(SettingsSection::Providers)));
                            }),
                            target_ids::COMPOSER_MODEL_MANAGE,
                        ));
                    }),
                    target_ids::COMPOSER_MODEL_MENU,
                )
                .into_any()
            }
        },
    )
}

fn build_composer_attachments_row(store: Store<WorkbenchStore>) -> impl IntoView {
    let conv = store.conversation();
    when(
        move || !conv.composer_attachments().is_empty(),
        move || {
            widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xs)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                conv.composer_attachments()
                    .keyed(|item| item.id.clone())
                    .each(|item| {
                        let remove_id = item.id().get_untracked();
                        let remove_target =
                            target_ids::composer_attachment_remove_target_id(&remove_id);
                        let label_text = format!(
                            "{} · {}",
                            item.filename().get_untracked(),
                            format_attachment_size(item.size_bytes().get_untracked())
                        );
                        bind_target(
                            widget(
                                Chip::new(label_text)
                                    .dismissible(true)
                                    .close_label("移除附件")
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &ChipDismissed, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::RemoveComposerAttachment(remove_id.clone())));
                            }),
                            remove_target,
                        )
                    }),
            )
        },
    )
}

fn build_composer_completions(
    source: &Arc<str>,
    selection: TextSelection,
    skills: &[ComposerSkillRow],
    files: &[WorkspaceFileEntryRow],
) -> Arc<[TextCompletion]> {
    if selection.anchor != selection.focus {
        return Arc::from([]);
    }
    let caret = selection.focus;
    if caret > source.len() || !source.is_char_boundary(caret) {
        return Arc::from([]);
    }
    let prefix = &source[..caret];
    let slash_matches = matching_slash_commands(prefix, skills, 8);
    if !slash_matches.is_empty() {
        let items: Vec<TextCompletion> = slash_matches
            .into_iter()
            .map(|cmd| {
                let edit = TextCompletionEdit {
                    snippet: None,
                    variables: Default::default(),
                    source: Arc::clone(source),
                    caret,
                    range: 0..caret,
                    text: cmd.command.clone(),
                    additional: Vec::new(),
                    stops: Vec::new(),
                };
                let mut item = TextCompletion::new(cmd.command, cmd.category);
                item.detail = cmd.description;
                item.edit = Some(edit);
                item
            })
            .collect();
        return Arc::from(items);
    }

    if let Some(mention) = active_mention_query(prefix) {
        let candidates = match_workspace_mentions(files, &mention.query, 8);
        if !candidates.is_empty() {
            let items: Vec<TextCompletion> = candidates
                .into_iter()
                .map(|cand| {
                    let edit = TextCompletionEdit {
                        snippet: None,
                        variables: Default::default(),
                        source: Arc::clone(source),
                        caret,
                        range: mention.start_byte..caret,
                        text: format!("@{} ", cand.path),
                        additional: Vec::new(),
                        stops: Vec::new(),
                    };
                    let mut item = TextCompletion::new(cand.name, "文件");
                    item.detail = if cand.parent_path.is_empty() {
                        cand.path
                    } else {
                        cand.parent_path
                    };
                    item.edit = Some(edit);
                    item
                })
                .collect();
            return Arc::from(items);
        }
    }

    Arc::from([])
}

fn build_composer_block(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let conv = store.conversation();
    let tools = store.tools();
    let drop_banner = when(
        move || conv.file_drag_hovering().get(),
        move || callout(tabler::UPLOAD, StatusTone::Info, "松开鼠标以添加文件或图片附件"),
    );

    let edit_banner = when(
        move || conv.editing_user_turn_index().get().is_some(),
        move || {
            callout(
                tabler::PENCIL,
                StatusTone::Info,
                "正在编辑历史消息，发送后将从此处重新生成",
            )
            .trailing(bind_target(
                widget(
                    Button::new("取消")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::CancelEditUserMessage));
                }),
                target_ids::COMPOSER_EDIT_CANCEL,
            ))
        },
    );

    let blocking_banner = when(
        move || has_blocking_interaction(store),
        move || {
            callout(
                tabler::ALERT_CIRCLE,
                StatusTone::Warning,
                "请先处理上方待确认项后再发送新消息",
            )
        },
    );

    let attachments_row = build_composer_attachments_row(store);

    let initial_prompt = conv.draft_prompt().get_untracked();
    let prompt_area = bind_target(
        widget(flatten_composer_textarea(
            TextArea::new(initial_prompt)
                .accessible_name("任务描述输入框")
                .auto_grow(2, 6)
                .submit_on_enter(true),
        )),
        target_ids::COMPOSER_INPUT,
    )
    .placeholder("向 LiliaCode 描述任务（输入 @ 引用文件，输入 / 使用命令，Ctrl+V 可粘贴图片）...")
    .bind(move |ta| {
        let draft = conv.draft_prompt().get();
        let skills = conv.discovered_skills().get();
        let files = tools.workspace_files().get();
        let (source, selection) = if ta.state.value.as_str() == draft.as_str() {
            (Arc::from(ta.state.value.as_str()), ta.state.selection)
        } else {
            (Arc::from(draft.as_str()), TextSelection::caret(draft.len()))
        };
        ta.completions = build_composer_completions(&source, selection, &skills, &files);
    })
    .model(conv.draft_prompt())
    .on_cx(|_, ev: &TextCompletionAccepted, cx| {
        if ev.item.label.starts_with('/') {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::ExecuteSlashCommand(ev.item.label.clone())));
        }
    })
    .on_cx(move |_, _: &TextSubmitted, cx| {
        if !crate::store::has_blocking_interaction_untracked(store) {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::SubmitPrompt));
        }
    });

    let plan_toggle_btn = bind_target(
        widget(
            Button::new("计划")
                .kind(ButtonKind::Text)
                .size(ControlSize::Small)
                .icon(tabler::LIST_NUMBERS),
        )
        .label(move || {
            if conv.plan_mode_enabled().get() {
                String::from("计划中")
            } else {
                String::from("计划")
            }
        })
        .kind(move || {
            if conv.plan_mode_enabled().get() {
                ButtonKind::Selected
            } else {
                ButtonKind::Text
            }
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::TogglePlanMode));
        }),
        target_ids::COMPOSER_PLAN_TOGGLE,
    );

    let left_controls = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xxs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        build_quick_action_menu(),
        build_mode_picker_menu(store),
        plan_toggle_btn,
    ));

    let model_chip = build_model_picker_control(store);

    let action_button = dynamic(
        move || {
            conv.is_generating().get()
                && conv.generating_task_id().get() == shell.active_task_id().get()
        },
        move |generating| {
            if *generating {
                bind_target(
                    widget(
                        Button::new("停止")
                            .kind(ButtonKind::Danger)
                            .size(ControlSize::Small)
                            .icon(tabler::PLAYER_STOP),
                    )
                    .flex_shrink(0.0),
                    target_ids::COMPOSER_STOP,
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::StopGeneration));
                })
                .into_any()
            } else {
                bind_target(
                    widget(composer_send_button()).flex_shrink(0.0),
                    target_ids::COMPOSER_SEND,
                )
                .disabled(move || {
                    has_blocking_interaction(store)
                        || (conv.draft_prompt().get().trim().is_empty()
                            && conv.composer_attachments().is_empty())
                })
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(ConversationMsg::SubmitPrompt));
                })
                .into_any()
            }
        },
    );

    let right_controls = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((model_chip, action_button));

    let toolbar = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .wrap(true)
            .align(AlignSpec::Center)
            .justify(JustifySpec::SpaceBetween)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((left_controls, widget(Stack::spacer()), right_controls));

    let card = widget(composer_card())
        .bind(move |card| {
            card.style.border = Some(if conv.file_drag_hovering().get() {
                SemanticColorRole::Accent
            } else {
                SemanticColorRole::BorderSoft
            });
        })
        .children((
            drop_banner,
            edit_banner,
            blocking_banner,
            attachments_row,
            prompt_area,
            toolbar,
        ));

    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Percent(100.0))
            .min_width(LengthSpec::Px(0.0))
            .shrink(0.0),
    )
    .children((card, build_composer_status_bar(store)))
}
