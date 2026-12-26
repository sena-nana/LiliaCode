//! Who works on a task, and what they were set to do.

use lilia_contracts::ProductRole;
use lilia_harness::DEFAULT_AGENT_LABEL;
use lilia_product::{TaskChange, readiness};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, StorePath, computed, dynamic, each, status_badge, untrack, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, LengthSpec, MenuItemMark, PopoverAlignment,
    PopoverPlacement, SemanticColorRole, Stack, Text,
};

use super::automations::run_tone;
use super::detail::{Shown, conversation_card};
use super::parts::{column, field_row, hint, section_heading, select_chip};
use super::run_detail::{is_open, started_text};
use super::send;
use crate::messages::{AutomationMsg, ProjectPageMsg};
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, ProjectPageStoreStoreFields,
    WorkbenchStoreStoreFields, agent_label, find_run, run_label, run_state, runs_of_task,
};
use crate::target_ids::{self, bind_target};

const LABEL_INSET_PX: f32 = 72.0;

/// How to begin: with a conversation, or with the built-in workflow.
pub(super) fn build_start(shown: &Shown, has_begun: Computed<bool>) -> impl IntoView + use<> {
    let store = shown.store;
    let page = store.project_page();
    let (editable, task, id) = (shown.editable, shown.task, shown.id.to_string());
    let became_ready = move || {
        task.with(|task| {
            let task = task.as_ref().filter(|task| !task.depends_on.is_empty());
            task.is_some_and(|task| page.tasks().with(|tasks| readiness(task, tasks).can_start))
        })
    };
    let busy = {
        let id = id.clone();
        computed(move || page.starting().with(|tasks| tasks.contains(&id)))
    };
    // Only one of them at a time.
    let goes_on = {
        let id = id.clone();
        computed(move || {
            let runs = runs_of_task(store, &id);
            runs.iter()
                .any(|run| run.automation_id.is_none() && is_open(store, run))
        })
    };
    dynamic(
        move || (editable.get(), became_ready() || !has_begun.get()),
        move |&(editable, matters)| {
            if !editable {
                return ().into_any();
            }
            let (conversation, flow) = (id.clone(), id.clone());
            bind_target(
                widget(
                    ActionMenu::new()
                        .picker_trigger(None, "开始")
                        .trigger_kind(if matters {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Subtle
                        })
                        .placement(PopoverPlacement::Bottom)
                        .alignment(PopoverAlignment::End),
                )
                .with(move |menu| {
                    menu.add(bind_target(
                        widget(ActionMenuItem::new("开始普通会话").leading(tabler::MESSAGE))
                            .bind(move |item| item.disabled = busy.get())
                            .on_cx(move |_, _: &Activate, cx| {
                                send(cx, ProjectPageMsg::StartConversation(conversation.clone()));
                            }),
                        target_ids::TASK_START_CONVERSATION,
                    ));
                    menu.add(bind_target(
                        widget(
                            ActionMenuItem::new("实现、审查、测试").leading(tabler::PLAYER_PLAY),
                        )
                        .bind(move |item| item.disabled = busy.get() || goes_on.get())
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, ProjectPageMsg::StartFlow(flow.clone()));
                        }),
                        target_ids::TASK_START_FLOW,
                    ));
                    menu.add(bind_target(
                        widget(
                            ActionMenuItem::new("管理自动化")
                                .leading(tabler::ADJUSTMENTS_HORIZONTAL),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, AutomationMsg::ShowRun(String::new()));
                        }),
                        target_ids::TASK_MANAGE_AUTOMATIONS,
                    ));
                }),
                target_ids::TASK_START,
            )
            .into_any()
        },
    )
}

/// The runs that work on the task, beside its conversations.
pub(super) fn build_runs(shown: &Shown) -> impl IntoView + use<> {
    let (store, id) = (shown.store, shown.id.to_string());
    let ids = computed(move || {
        let runs = runs_of_task(store, &id).into_iter();
        runs.map(|run| run.id.as_str().to_owned())
            .collect::<Vec<_>>()
    });
    each(ids, Clone::clone, move |id: String| {
        let run = {
            let id = id.clone();
            computed(move || find_run(store, &id))
        };
        let target = target_ids::task_run_target_id(&id);
        dynamic(
            move || {
                let run = run.get()?;
                let state = (run_label(store, &run), run_tone(run_state(store, &run)));
                Some((run.name.clone(), started_text(store, &run), state))
            },
            move |said| {
                let Some((name, started, (label, tone))) = said.clone() else {
                    return ().into_any();
                };
                let id = id.clone();
                bind_target(
                    conversation_card(
                        tabler::PLAYER_PLAY,
                        name,
                        started,
                        status_badge(label).tone(tone).compact(true),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        send(cx, AutomationMsg::ShowRun(id.clone()));
                    }),
                    target.clone(),
                )
                .into_any()
            },
        )
    })
}

/// Which agent has which role.
pub(super) fn build_roles(shown: &Shown) -> impl IntoView + use<> {
    let shown = shown.clone();
    let editable = shown.editable;
    when(
        move || editable.get(),
        move || {
            widget(column(6.0)).children((
                section_heading(|| String::from("角色")),
                widget(column(0.0)).children(
                    ProductRole::ALL
                        .map(|role| build_role(&shown, role).into_any())
                        .into_iter()
                        .collect::<Vec<_>>(),
                ),
                widget(hint().nowrap(false)).value("改动只影响之后的运行。"),
            ))
        },
    )
}

fn build_role(shown: &Shown, role: ProductRole) -> impl IntoView + use<> {
    let store = shown.store;
    let agents = store.project_page().agents();
    let id = shown.id.to_string();
    let agent = computed(move || {
        agents.with(|agents| {
            let of_task = Some(agents).filter(|agents| agents.task == id)?;
            of_task.agents.get(&role).cloned()
        })
    });
    let name = computed(move || agent.with(|agent| agent.as_ref().map(|(name, _)| name.clone())));
    let profiles = store.conversation().composer().custom_profiles();
    let names = computed(move || {
        profiles.with(|profiles| {
            let names = profiles
                .iter()
                .map(|one| (one.name.clone(), one.label.clone()));
            names.collect::<Vec<_>>()
        })
    });
    let shown = shown.clone();
    let chosen = dynamic(
        move || names.get(),
        move |names| {
            let default = (None, String::from(DEFAULT_AGENT_LABEL));
            let named = names.iter().cloned();
            let named = named.map(|(name, label)| (Some(name), label));
            let choices: Vec<_> = std::iter::once(default).chain(named).collect();
            let label = move || match name.get() {
                Some(name) => agent_label(store, &name),
                None => String::from(DEFAULT_AGENT_LABEL),
            };
            let shown = shown.clone();
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger(role.label())
                        .trigger_kind(ButtonKind::Subtle)
                        .compact_trigger(true),
                )
                .bind(move |menu| {
                    menu.popover.accessible_name = format!("{}：{}", role.label(), label()).into();
                })
                .trigger(select_chip((), label))
                .with(move |menu| {
                    for (at, (choice, label)) in choices.into_iter().enumerate() {
                        let shown = shown.clone();
                        let held = choice.clone();
                        menu.add(bind_target(
                            widget(ActionMenuItem::new(label))
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Radio(name.get() == held);
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    if untrack(|| name.get()) != choice {
                                        let agent = choice.clone();
                                        let change = TaskChange::SetRoleAgent { role, agent };
                                        send(cx, shown.change(change));
                                    }
                                }),
                            target_ids::task_role_choice_target_id(role.as_str(), at),
                        ));
                    }
                }),
                target_ids::task_role_target_id(role.as_str()),
            )
        },
    );
    let problem = move || agent.with(|agent| agent.as_ref().and_then(|(_, problem)| *problem));
    widget(column(0.0)).children((
        field_row(role.label(), chosen),
        when(
            move || problem().is_some(),
            move || {
                widget(
                    Stack::row(0.0)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.padding_left = Some(LengthSpec::Px(LABEL_INSET_PX));
                        }),
                )
                .children(
                    widget(Text::new("").color(SemanticColorRole::Warning))
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || {
                            problem()
                                .map_or("", |problem| problem.user_message())
                                .to_owned()
                        }),
                )
            },
        ),
    ))
}
