//! The steps of an automation in its editor.

use std::sync::Arc;

use lilia_contracts::{
    ConditionOutcome, ProductRole, ProductTaskStatus, StepCondition, StepRetry, TaskEvent,
    WaitStep, WorkflowAction, WorkflowStep,
};
use lilia_harness::{DEFAULT_AGENT_LABEL, StepKind};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, Computed, IntoView, Store, StorePath, computed, dynamic, each, node_ref, on_mount,
    signal, text_input, untrack, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, FlexWrap, LengthSpec, MenuItemMark,
    PopoverAlignment, PopoverPlacement, SemanticColorRole, SizeChanged, Stack, Text, TextArea,
    TextChanged,
};
use nana_ui::theme::{HAIRLINE, RadiusTier};
use nana_ui::{ButtonKind, Icon};

use super::parts::{bring_into_view, column, hint, link_row, row, select_chip};
use super::run_detail::glyph;
use super::send;
use crate::messages::AutomationMsg;
use crate::panels::truncating_text;
use crate::store::{
    AutomationDraftStoreFields, AutomationsStoreStoreFields, ComposerStoreStoreFields,
    ConversationStoreStoreFields, Deciding, PERMISSIONS, ProjectPageStoreStoreFields, RETRIES,
    RETRY_AFTER, ROUNDS, Schedule, UnusedChoice, WAITS, WorkbenchStore, WorkbenchStoreStoreFields,
    agent_label, agent_problem, agents_before, condition_on, free_step_id, keep_chosen_permission,
    minutes_text, new_step, outcome_of, permission_label, retry_of, seconds_text, step_kind,
    step_kind_label, step_permission, step_permission_text, step_title, unset_permission_text,
    unused_choice,
};
use crate::target_ids::{self, bind_target};

const ICON_PX: f32 = 16.0;
const HEAD_PX: f32 = 28.0;
const TIME_INPUT_PX: f32 = 76.0;
const KINDS: [StepKind; 4] = [
    StepKind::Agent,
    StepKind::Condition,
    StepKind::Confirm,
    StepKind::Wait,
];

pub(super) fn kind_icon(kind: StepKind) -> Icon {
    match kind {
        StepKind::Agent => tabler::MESSAGE,
        StepKind::Condition => tabler::GIT_FORK,
        StepKind::Confirm => tabler::USER,
        StepKind::Wait => tabler::CLOCK,
    }
}

/// A button that shows what is chosen and opens the few other choices. It `says_name` if nothing
/// beside it says what it is about.
pub(super) fn choice<T: Clone + PartialEq + Send + Sync + 'static>(
    name: &'static str,
    says_name: bool,
    target: &'static str,
    options: impl Fn() -> Vec<(T, String)> + Send + 'static,
    chosen: impl Fn() -> T + Send + 'static,
    choose: impl Fn(T) + Clone + Send + 'static,
) -> impl IntoView {
    let options = computed(options);
    let chosen = computed(chosen);
    let label = move || {
        let chosen = chosen.get();
        let label = options.with(|options| {
            let option = options.iter().find(|(value, _)| *value == chosen);
            option.map_or("请选择", |(_, label)| label).to_owned()
        });
        if says_name {
            format!("{name}：{label}")
        } else {
            label
        }
    };
    dynamic(
        move || options.get(),
        move |options| {
            let (options, choose) = (options.clone(), choose.clone());
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger(name)
                        .trigger_kind(ButtonKind::Subtle)
                        .compact_trigger(true),
                )
                .bind(move |menu| {
                    let label = label();
                    menu.popover.accessible_name = Arc::from(if says_name {
                        label
                    } else {
                        format!("{name}：{label}")
                    });
                })
                .trigger(select_chip((), label))
                .with(move |menu| {
                    for (at, (value, label)) in options.into_iter().enumerate() {
                        let (choose, held) = (choose.clone(), value.clone());
                        menu.add(bind_target(
                            widget(ActionMenuItem::new(label))
                                .bind(move |item| {
                                    item.mark = MenuItemMark::Radio(chosen.get() == held);
                                })
                                .on_cx(move |_, _: &Activate, cx| {
                                    choose(value.clone());
                                    send(cx, AutomationMsg::StepsChanged);
                                }),
                            target_ids::choice_target_id(target, at),
                        ));
                    }
                }),
                target,
            )
        },
    )
}

pub(super) fn named<T: Copy, const N: usize>(
    values: [T; N],
    label: impl Fn(T) -> &'static str,
) -> Vec<(T, String)> {
    values.map(|one| (one, label(one).to_owned())).to_vec()
}

#[derive(Clone)]
struct Step {
    store: Store<WorkbenchStore>,
    id: Arc<str>,
}

impl Step {
    fn read<T: Default>(&self, read: impl FnOnce(&[WorkflowStep], usize) -> T) -> T {
        let steps = self.store.project_page().automations().draft().steps();
        steps.with(|steps| {
            let at = steps.iter().position(|step| *step.id == *self.id);
            at.map(|at| read(steps, at)).unwrap_or_default()
        })
    }

    fn action<T: Default>(&self, read: impl FnOnce(&WorkflowAction) -> T) -> T {
        self.read(|steps, at| read(&steps[at].action))
    }

    fn edit(&self, change: impl FnOnce(&mut WorkflowAction)) {
        self.arrange(|steps, at| change(&mut steps[at].action));
    }

    fn arrange(&self, change: impl FnOnce(&mut Vec<WorkflowStep>, usize)) {
        let automations = self.store.project_page().automations();
        automations.revealed_step().set(String::new());
        automations.draft().steps().update(|steps| {
            if let Some(at) = steps.iter().position(|step| *step.id == *self.id) {
                change(steps, at);
            }
        });
    }

    /// The agent steps before this one, as the user counts them.
    fn earlier(&self) -> Vec<(Option<String>, String)> {
        self.read(|steps, at| {
            let earlier = agents_before(steps, at).into_iter();
            earlier
                .map(|(place, id)| (Some(id.to_owned()), format!("第 {} 步", place + 1)))
                .collect()
        })
    }
}

fn has_task(store: Store<WorkbenchStore>) -> Computed<bool> {
    let schedule = store.project_page().automations().draft().schedule();
    computed(move || schedule.with(|schedule: &Schedule| schedule.rhythm.event().is_some()))
}

pub(super) fn build_steps(store: Store<WorkbenchStore>) -> impl IntoView {
    let draft = store.project_page().automations().draft();
    let ids = computed(move || {
        draft.steps().with(|steps| {
            let ids = steps.iter().map(|step| step.id.clone());
            ids.collect::<Vec<_>>()
        })
    });
    let cards = each(ids, Clone::clone, move |id: String| {
        build_card(Step {
            store,
            id: Arc::from(id),
        })
    })
    .container(widget(column(8.0)));
    widget(column(8.0)).children((cards, widget(Stack::row(0.0)).children(build_add(store))))
}

fn build_add(store: Store<WorkbenchStore>) -> impl IntoView {
    let draft = store.project_page().automations().draft();
    let has_task = has_task(store);
    let offered = computed(move || {
        let has_task = has_task.get();
        draft.steps().with(|steps| {
            let mut kinds = KINDS.to_vec();
            kinds.retain(|kind| new_step(*kind, steps, has_task).is_some());
            kinds
        })
    });
    dynamic(
        move || offered.get(),
        move |kinds| {
            let kinds = kinds.clone();
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger("添加步骤")
                        .trigger_kind(ButtonKind::Subtle)
                        .compact_trigger(true),
                )
                .trigger(select_chip(
                    glyph(tabler::PLUS, ICON_PX, SemanticColorRole::Text),
                    "添加步骤",
                ))
                .with(move |menu| {
                    for kind in kinds {
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new(step_kind_label(kind)).leading(kind_icon(kind)),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                let steps = draft.steps().get_untracked();
                                let step = new_step(kind, &steps, untrack(|| has_task.get()));
                                if let Some(mut step) = step {
                                    // The id of a step that was saved stays with it.
                                    let saved = draft.opened_from().get_untracked();
                                    let saved = saved.map(|saved| saved.steps).unwrap_or_default();
                                    step.id = free_step_id(&[&steps, &saved]);
                                    draft.open_step().set(step.id.clone());
                                    draft.steps().update(|steps| steps.push(step));
                                    send(cx, AutomationMsg::StepsChanged);
                                }
                            }),
                            target_ids::automation_new_step_target_id(&format!("{kind:?}")),
                        ));
                    }
                }),
                target_ids::AUTOMATION_ADD_STEP,
            )
        },
    )
}

fn build_card(step: Step) -> impl IntoView {
    let automations = step.store.project_page().automations();
    let (open_step, revealed) = (automations.draft().open_step(), automations.revealed_step());
    let shown = {
        let id = Arc::clone(&step.id);
        computed(move || open_step.with(|open| **open == *id))
    };
    let place = {
        let step = step.clone();
        computed(move || {
            step.read(|steps, at| Some((at, step_kind(&steps[at]), step_title(steps, at))))
        })
    };
    let icon = dynamic(
        move || place.with(|place| place.as_ref().map(|(_, kind, _)| *kind)),
        |kind| kind.map(|kind| glyph(kind_icon(kind), ICON_PX, SemanticColorRole::Muted)),
    );
    let number = move || {
        place.with(|place| {
            let number = place.as_ref().map(|(at, ..)| (at + 1).to_string());
            number.unwrap_or_default()
        })
    };
    let title = move || {
        place.with(|place| {
            place
                .as_ref()
                .map(|(.., title)| title.clone())
                .unwrap_or_default()
        })
    };
    let note = {
        let (step, has_task) = (step.clone(), has_task(step.store));
        computed(move || note_on_agent(&step, has_task.get()))
    };
    let permission = {
        let step = step.clone();
        computed(move || {
            let draft = step.store.project_page().automations().draft();
            let agent = step.action(|action| match action {
                WorkflowAction::Agent(agent) => Some(agent.clone()),
                _ => None,
            });
            let agent = agent.filter(|_| !shown.get())?;
            Some(draft.with(|draft| step_permission_text(step.store, draft, &agent)))
        })
    };
    let opened = Arc::clone(&step.id);
    let head = bind_target(
        widget(link_row(String::new(), HEAD_PX, 0.0))
            .bind(move |item| {
                let how = if shown.get() { "收起" } else { "展开" };
                let mut said = title();
                if let Some(permission) = permission.get() {
                    said.push_str(&format!("，{permission}"));
                }
                item.label = format!("第 {} 步，{said}，{how}", number());
            })
            .content(widget(row(10.0)).children((
                widget(Text::new("").color(SemanticColorRole::Muted).nowrap(true)).value(number),
                icon,
                truncating_text(title),
                when(
                    move || permission.with(Option::is_some),
                    move || {
                        widget(Text::new("").color(SemanticColorRole::Muted).nowrap(true))
                            .value(move || permission.get().unwrap_or_default())
                    },
                ),
            )))
            .on(move |_: &Activate| {
                let next = if untrack(|| shown.get()) {
                    ""
                } else {
                    &*opened
                };
                revealed.set(String::new());
                open_step.set(next.to_owned());
            }),
        target_ids::automation_step_target_id(&step.id),
    );
    let details = {
        let step = step.clone();
        when(
            move || shown.get(),
            move || {
                let (step, read) = (step.clone(), step.clone());
                dynamic(
                    move || read.read(|steps, at| Some(step_kind(&steps[at]))),
                    move |kind| build_details(&step, *kind),
                )
            },
        )
    };
    let whole = node_ref();
    let is_revealed = {
        let id = Arc::clone(&step.id);
        move || revealed.with(|revealed| **revealed == *id)
    };
    let placed = signal(0_u32);
    let reveal = {
        let is_revealed = is_revealed.clone();
        dynamic(
            move || is_revealed().then(|| placed.get()),
            move |placed| {
                if placed.is_some() {
                    on_mount(move |cx| {
                        if let Some(whole) = whole.get_untracked() {
                            bring_into_view(cx, whole);
                        }
                    });
                }
            },
        )
    };
    widget(
        Stack::column(10.0)
            .surface(SemanticColorRole::Surface)
            .radius(RadiusTier::Lg)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .padding_xy(12.0, 10.0),
    )
    .bind(move |card| {
        let role = if shown.get() {
            SemanticColorRole::Accent
        } else {
            SemanticColorRole::Border
        };
        *card = card.clone().border(role, HAIRLINE);
    })
    .node_ref(whole)
    // One that opens or is new has its place only then.
    .on(move |_: &SizeChanged| {
        if untrack(&is_revealed) {
            placed.update(|times| *times += 1);
        }
    })
    .children((
        widget(row(4.0)).children((
            widget(
                Stack::row(0.0)
                    .grow(1.0)
                    .shrink(1.0)
                    .width(LengthSpec::Px(0.0))
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(head),
            build_card_menu(step),
        )),
        details,
        reveal,
        when(
            move || note.with(Option::is_some),
            move || {
                bind_target(
                    widget(hint().nowrap(false).color(SemanticColorRole::Warning))
                        .value(move || note.get().unwrap_or_default()),
                    target_ids::AUTOMATION_AGENT_NOTE,
                )
            },
        ),
    ))
}

fn build_card_menu(step: Step) -> impl IntoView {
    let place = {
        let step = step.clone();
        move || step.read(|steps, at| (at, steps.len()))
    };
    dynamic(place, move |&(at, count)| {
        if count < 2 {
            return ().into_any();
        }
        let moved = |by: isize| {
            let step = step.clone();
            move |_: &Activate| {
                step.arrange(|steps, at| {
                    if let Some(to) = at.checked_add_signed(by).filter(|to| *to < steps.len()) {
                        steps.swap(at, to);
                    }
                });
            }
        };
        let (up, down, id) = (moved(-1), moved(1), Arc::clone(&step.id));
        let deleted = step.clone();
        let target = target_ids::automation_step_menu_target_id(&step.id);
        bind_target(
            widget(
                ActionMenu::new()
                    .trigger_icon(tabler::DOTS, "更多操作")
                    .trigger_kind(ButtonKind::Ghost)
                    .compact_trigger(true)
                    .placement(PopoverPlacement::Bottom)
                    .alignment(PopoverAlignment::End),
            )
            .with(move |menu| {
                let target = |action| target_ids::automation_step_action_target_id(&id, action);
                if at > 0 {
                    menu.add(bind_target(
                        widget(ActionMenuItem::new("上移").leading(tabler::ARROW_UP)).on(up),
                        target("up"),
                    ));
                }
                if at + 1 < count {
                    menu.add(bind_target(
                        widget(ActionMenuItem::new("下移").leading(tabler::ARROW_DOWN)).on(down),
                        target("down"),
                    ));
                }
                menu.add(bind_target(
                    widget(
                        ActionMenuItem::new("删除")
                            .leading(tabler::TRASH)
                            .danger(true),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        deleted.arrange(|steps, at| {
                            steps.remove(at);
                        });
                        send(cx, AutomationMsg::StepsChanged);
                    }),
                    target("delete"),
                ));
            }),
            target,
        )
        .into_any()
    })
}

/// Choices that go to the next line where there is no room.
fn choices() -> Stack {
    Stack::row(8.0)
        .align(AlignSpec::Center)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
        .with_layout(|layout| layout.flex_wrap = FlexWrap::Wrap)
}

fn build_details(step: &Step, kind: Option<StepKind>) -> AnyView {
    match kind {
        Some(StepKind::Agent) => build_agent(step).into_any(),
        Some(StepKind::Condition) => build_condition(step).into_any(),
        Some(StepKind::Confirm) => build_confirm(step).into_any(),
        Some(StepKind::Wait) => build_wait(step).into_any(),
        None => ().into_any(),
    }
}

fn agent_of(action: &WorkflowAction) -> Option<String> {
    match action {
        WorkflowAction::Agent(agent) => agent.agent.clone(),
        _ => None,
    }
}

fn build_agent_choice(step: &Step) -> impl IntoView + use<> {
    let store = step.store;
    let profiles = store.conversation().composer().custom_profiles();
    let (listed, read, edited) = (step.clone(), step.clone(), step.clone());
    choice(
        "代理",
        true,
        target_ids::AUTOMATION_AGENT,
        move || {
            let mut agents = vec![(None, String::from(DEFAULT_AGENT_LABEL))];
            profiles.with(|profiles| {
                let profiles = profiles.iter();
                agents.extend(profiles.map(|one| (Some(one.name.clone()), one.label.clone())));
            });
            // One that is gone stays there until the user chooses another.
            let chosen = listed.action(agent_of);
            if let Some(name) = &chosen
                && agents.iter().all(|(agent, _)| *agent != chosen)
            {
                agents.push((chosen.clone(), name.clone()));
            }
            agents
        },
        move || read.action(agent_of),
        move |chosen| {
            edited.edit(|action| {
                if let WorkflowAction::Agent(agent) = action {
                    agent.agent = chosen;
                }
            });
        },
    )
}

/// What the user has to know of who does the step.
fn note_on_agent(step: &Step, has_task: bool) -> Option<String> {
    let store = step.store;
    match step.read(|steps, at| unused_choice(&steps[at], has_task)) {
        Some(UnusedChoice::Role(role)) => Some(format!(
            "角色“{}”只用于由任务触发的自动化，保存后不再保留。",
            role.label()
        )),
        Some(UnusedChoice::Agent(name)) => Some(format!(
            "由任务触发时按角色选择代理，“{}”保存后不再保留。",
            agent_label(store, &name)
        )),
        None => {
            let problem = agent_problem(store, &step.action(agent_of)?)?;
            Some(problem.user_message().to_owned())
        }
    }
}

fn build_agent(step: &Step) -> impl IntoView + use<> {
    let has_task = has_task(step.store);
    let who = {
        let step = step.clone();
        // Only tasks have agents for the roles.
        dynamic(
            move || has_task.get(),
            move |&has_task| {
                if !has_task {
                    return build_agent_choice(&step).into_any();
                }
                let (read, edited) = (step.clone(), step.clone());
                choice(
                    "角色",
                    true,
                    target_ids::AUTOMATION_ROLE,
                    || {
                        let mut roles = vec![(None, String::from("默认"))];
                        roles.extend(
                            named(ProductRole::ALL, ProductRole::label)
                                .into_iter()
                                .map(|(role, label)| (Some(role), label)),
                        );
                        roles
                    },
                    move || {
                        read.action(|action| match action {
                            WorkflowAction::Agent(agent) => agent.role,
                            _ => None,
                        })
                    },
                    move |role| {
                        edited.edit(|action| {
                            if let WorkflowAction::Agent(agent) = action {
                                agent.role = role;
                            }
                        });
                    },
                )
                .into_any()
            },
        )
    };
    let permission_of = |action: &WorkflowAction| match action {
        WorkflowAction::Agent(agent) => step_permission(agent),
        _ => None,
    };
    let (read, listed, edited) = (step.clone(), step.clone(), step.clone());
    let permission = choice(
        "权限",
        true,
        target_ids::AUTOMATION_PERMISSION,
        move || {
            let modes = named(PERMISSIONS, permission_label).into_iter();
            let mut modes: Vec<_> = modes.map(|(mode, label)| (Some(mode), label)).collect();
            let unset = listed.action(|action| match action {
                WorkflowAction::Agent(agent) => Some(agent.clone()),
                _ => None,
            });
            if let Some(agent) = unset.filter(|agent| step_permission(agent).is_none()) {
                let draft = listed.store.project_page().automations().draft();
                let label = draft.with(|draft| unset_permission_text(listed.store, draft, &agent));
                modes.insert(0, (None, label));
            }
            modes
        },
        move || read.action(permission_of),
        move |mode| {
            edited.edit(|action| {
                if let WorkflowAction::Agent(agent) = action {
                    agent.permission_mode = mode.map(|mode| mode.as_str().to_owned());
                }
            });
            keep_chosen_permission(edited.store, &edited.id);
        },
    );
    let (read, edited) = (step.clone(), step.clone());
    let prompt = bind_target(
        widget(TextArea::new("").auto_grow(3, 8))
            .label(Some(Arc::from("指令")))
            .placeholder("告诉代理要做什么")
            .value(move || {
                read.action(|action| match action {
                    WorkflowAction::Agent(agent) => agent.prompt.clone(),
                    _ => String::new(),
                })
            })
            .on(move |changed: &TextChanged| {
                edited.edit(|action| {
                    if let WorkflowAction::Agent(agent) = action {
                        agent.prompt = changed.value.to_string();
                    }
                });
            }),
        target_ids::AUTOMATION_PROMPT,
    );
    widget(column(10.0)).children((
        widget(choices()).children((who, permission)),
        prompt,
        build_retry(step),
    ))
}

fn build_retry(step: &Step) -> impl IntoView + use<> {
    let retry_of_step = |action: &WorkflowAction| match action {
        WorkflowAction::Agent(agent) => agent.retry,
        _ => None,
    };
    let times_of = move |action: &WorkflowAction| retry_of_step(action).map(|retry| retry.times);
    let after_of =
        move |action: &WorkflowAction| retry_of_step(action).map(|retry| retry.after_secs);
    let change = |step: &Step, change: &dyn Fn(Option<StepRetry>) -> Option<StepRetry>| {
        step.edit(|action| {
            if let WorkflowAction::Agent(agent) = action {
                agent.retry = change(agent.retry);
            }
        });
    };
    let (read, edited) = (step.clone(), step.clone());
    let times = choice(
        "失败后",
        false,
        target_ids::AUTOMATION_RETRIES,
        || {
            let mut offered = vec![(None, String::from("不自动重试"))];
            offered.extend(RETRIES.map(|times| (Some(times), format!("自动重试 {times} 次"))));
            offered
        },
        move || read.action(times_of),
        move |times| change(&edited, &|before| retry_of(times, before)),
    );
    let is_on = {
        let step = step.clone();
        computed(move || step.action(times_of).is_some())
    };
    let after = {
        let step = step.clone();
        when(
            move || is_on.get(),
            move || {
                let (listed, read, edited) = (step.clone(), step.clone(), step.clone());
                choice(
                    "间隔",
                    false,
                    target_ids::AUTOMATION_RETRY_AFTER,
                    move || {
                        let mut offered = RETRY_AFTER.to_vec();
                        let chosen = listed.action(after_of);
                        offered.extend(chosen.filter(|chosen| !offered.contains(chosen)));
                        let offered = offered.into_iter();
                        offered
                            .map(|after| (Some(after), format!("间隔 {}", seconds_text(after))))
                            .collect()
                    },
                    move || read.action(after_of),
                    move |after| {
                        change(&edited, &|before| {
                            let after_secs = after?;
                            before.map(|before| StepRetry {
                                after_secs,
                                ..before
                            })
                        });
                    },
                )
            },
        )
    };
    let note = when(
        move || is_on.get(),
        || {
            widget(hint().nowrap(false))
                .value("这一步改动过文件或运行过命令时，不会自动重试，由你决定。")
        },
    );
    widget(column(6.0)).children((
        widget(choices()).children((widget(hint()).value("失败后"), times, after)),
        note,
    ))
}

fn build_condition(step: &Step) -> impl IntoView + use<> {
    let store = step.store;
    let has_task = has_task(store);
    let asked_of = |action: &WorkflowAction| match action {
        WorkflowAction::Condition(condition) => match &condition.when {
            StepCondition::Result { step, .. } => Some(step.clone()),
            StepCondition::TaskStatus { .. } => None,
        },
        _ => None,
    };
    let deciding_of = |action: &WorkflowAction| match action {
        WorkflowAction::Condition(condition) => Some(Deciding::of(&condition.when)),
        _ => None,
    };
    let asked = {
        let (of_result, step) = (step.clone(), step.clone());
        when(
            move || of_result.action(asked_of).is_some(),
            move || {
                let (listed, read, edited) = (step.clone(), step.clone(), step.clone());
                choice(
                    "判断哪一步",
                    false,
                    target_ids::AUTOMATION_ASKED,
                    move || listed.earlier(),
                    move || read.action(asked_of),
                    move |asked| {
                        edited.edit(|action| {
                            if let WorkflowAction::Condition(condition) = action
                                && let Some(when) =
                                    condition_on(Deciding::of(&condition.when), asked)
                            {
                                condition.when = when;
                            }
                        });
                    },
                )
            },
        )
    };
    let (listed, read, edited) = (step.clone(), step.clone(), step.clone());
    let deciding = choice(
        "什么情况",
        false,
        target_ids::AUTOMATION_DECIDING,
        move || {
            let mut offered = Vec::new();
            if !listed.earlier().is_empty() {
                offered.extend([false, true].map(Deciding::Problems));
            }
            if has_task.get() {
                offered.extend(
                    [
                        ProductTaskStatus::Todo,
                        ProductTaskStatus::InProgress,
                        ProductTaskStatus::Blocked,
                        ProductTaskStatus::Done,
                        ProductTaskStatus::Cancelled,
                    ]
                    .map(Deciding::Status),
                );
            }
            // What was chosen stays there although it does not fit any more.
            let chosen = listed.action(deciding_of);
            offered.extend(chosen.filter(|chosen| !offered.contains(chosen)));
            let offered = offered.into_iter();
            offered
                .map(|one| (Some(one), one.label().to_owned()))
                .collect()
        },
        move || read.action(deciding_of),
        move |deciding| {
            let last = edited.earlier().pop().and_then(|(id, _)| id);
            edited.edit(|action| {
                let asked = asked_of(action).or(last);
                if let WorkflowAction::Condition(condition) = action
                    && let Some(when) = deciding.and_then(|one| condition_on(one, asked))
                {
                    condition.when = when;
                }
            });
        },
    );
    let back_of = |action: &WorkflowAction| match action {
        WorkflowAction::Condition(condition) => match &condition.then {
            ConditionOutcome::GoBack { step, times } => Some((step.clone(), *times)),
            ConditionOutcome::End => None,
        },
        _ => None,
    };
    let (listed, read, edited) = (step.clone(), step.clone(), step.clone());
    let outcome = choice(
        "然后",
        false,
        target_ids::AUTOMATION_OUTCOME,
        move || {
            let mut outcomes = vec![(None, String::from("结束运行"))];
            let earlier = listed.earlier().into_iter();
            outcomes.extend(earlier.map(|(id, place)| (id, format!("回到{place}"))));
            outcomes
        },
        move || read.action(back_of).map(|(step, _)| step),
        move |target| {
            edited.edit(|action| {
                let times = back_of(action).map(|(_, times)| times);
                if let WorkflowAction::Condition(condition) = action {
                    condition.then = outcome_of(target, times);
                }
            });
        },
    );
    let rounds = {
        let (goes_back, step) = (step.clone(), step.clone());
        when(
            move || goes_back.action(back_of).is_some(),
            move || {
                let (read, edited) = (step.clone(), step.clone());
                choice(
                    "最多返回",
                    true,
                    target_ids::AUTOMATION_ROUNDS,
                    || ROUNDS.map(|times| (times, format!("{times} 次"))).to_vec(),
                    move || read.action(back_of).map_or(0, |(_, times)| times),
                    move |chosen| {
                        edited.edit(|action| {
                            if let WorkflowAction::Condition(condition) = action
                                && let ConditionOutcome::GoBack { times, .. } = &mut condition.then
                            {
                                *times = chosen;
                            }
                        });
                    },
                )
            },
        )
    };
    widget(choices()).children((
        asked,
        deciding,
        widget(Text::new("时").color(SemanticColorRole::Muted).nowrap(true)),
        outcome,
        rounds,
    ))
}

fn build_confirm(step: &Step) -> impl IntoView + use<> {
    let (read, edited) = (step.clone(), step.clone());
    let question = bind_target(
        text_input()
            .label("要确认什么")
            .placeholder("要确认什么")
            .value(move || {
                read.action(|action| match action {
                    WorkflowAction::Confirm(confirm) => confirm.question.clone(),
                    _ => String::new(),
                })
            })
            .on(move |changed: &TextChanged| {
                edited.edit(|action| {
                    if let WorkflowAction::Confirm(confirm) = action {
                        confirm.question = changed.value.to_string();
                    }
                });
            }),
        target_ids::AUTOMATION_QUESTION,
    );
    let (listed, read, edited) = (step.clone(), step.clone(), step.clone());
    let target = choice(
        "需要修改时退回到",
        true,
        target_ids::AUTOMATION_SEND_BACK_TO,
        move || {
            let mut targets = vec![(None, String::from("不能退回"))];
            targets.extend(listed.earlier());
            targets
        },
        move || {
            read.action(|action| match action {
                WorkflowAction::Confirm(confirm) => confirm.send_back_to.clone(),
                _ => None,
            })
        },
        move |target| {
            edited.edit(|action| {
                if let WorkflowAction::Confirm(confirm) = action {
                    confirm.send_back_to = target;
                }
            });
        },
    );
    widget(column(10.0)).children((question, widget(choices()).children(target)))
}

fn build_wait(step: &Step) -> impl IntoView + use<> {
    #[derive(Clone, Copy, PartialEq)]
    enum Until {
        Elapsed(u32),
        Time,
        Task(TaskEvent),
    }
    let until_of = |action: &WorkflowAction| match action {
        WorkflowAction::Wait(WaitStep::Elapsed { minutes }) => Some(Until::Elapsed(*minutes)),
        WorkflowAction::Wait(WaitStep::TimeOfDay { .. }) => Some(Until::Time),
        WorkflowAction::Wait(WaitStep::Task { event }) => Some(Until::Task(*event)),
        _ => None,
    };
    let label = |until| match until {
        Until::Elapsed(minutes) => minutes_text(minutes),
        Until::Time => String::from("到指定时间"),
        Until::Task(TaskEvent::Ready) => String::from("到任务可以开始"),
        Until::Task(TaskEvent::Done) => String::from("到任务完成"),
    };
    let has_task = has_task(step.store);
    let (listed, read, edited) = (step.clone(), step.clone(), step.clone());
    let until = choice(
        "等待",
        true,
        target_ids::AUTOMATION_WAIT_FOR,
        move || {
            let mut offered = WAITS.map(Until::Elapsed).to_vec();
            offered.push(Until::Time);
            if has_task.get() {
                offered.extend([TaskEvent::Ready, TaskEvent::Done].map(Until::Task));
            }
            let chosen = listed.action(until_of);
            offered.extend(chosen.filter(|chosen| !offered.contains(chosen)));
            let offered = offered.into_iter();
            offered.map(|one| (Some(one), label(one))).collect()
        },
        move || read.action(until_of),
        move |until| {
            edited.edit(|action| {
                let wait = match until {
                    Some(Until::Elapsed(minutes)) => WaitStep::Elapsed { minutes },
                    Some(Until::Task(event)) => WaitStep::Task { event },
                    Some(Until::Time) if until_of(action) != until => WaitStep::TimeOfDay {
                        time: String::from("09:00"),
                        timezone: None,
                    },
                    _ => return,
                };
                *action = WorkflowAction::Wait(wait);
            });
        },
    );
    let time = {
        let (is_time, step) = (step.clone(), step.clone());
        when(
            move || is_time.action(until_of) == Some(Until::Time),
            move || {
                let (read, edited) = (step.clone(), step.clone());
                bind_target(
                    text_input()
                        .label("时间")
                        .placeholder("09:00")
                        .width(LengthSpec::Px(TIME_INPUT_PX))
                        .flex_shrink(0.0)
                        .value(move || {
                            read.action(|action| match action {
                                WorkflowAction::Wait(WaitStep::TimeOfDay { time, .. }) => {
                                    time.clone()
                                }
                                _ => String::new(),
                            })
                        })
                        .on(move |changed: &TextChanged| {
                            edited.edit(|action| {
                                if let WorkflowAction::Wait(WaitStep::TimeOfDay { time, .. }) =
                                    action
                                {
                                    *time = changed.value.to_string();
                                }
                            });
                        }),
                    target_ids::AUTOMATION_WAIT_TIME,
                )
            },
        )
    };
    widget(choices()).children((until, time))
}
