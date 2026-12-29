//! One run: its steps, what the user can decide, and what it costs.

use lilia_contracts::StepWait;
use lilia_harness::{
    AttemptView, PlannedRetry, ProductWorkflowRunStatus, RunView, StepKind, StepView,
};
use lilia_product::workflow::{RunAction, RunDecision};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, El, IntoView, Store, StorePath, button, computed, dynamic, node_ref, text_input,
    untrack, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, FlexWrap, IconGlyph, LengthSpec,
    PopoverAlignment, PopoverPlacement, SemanticColorRole, Stack, Text, TextSubmitted,
};
use nana_ui::theme::{HAIRLINE, TextWeight, TypeRole};
use nana_ui::{ButtonKind, Icon};

use super::date_field::moment_label;
use super::parts::{
    column, detail_frame, detail_top, footer, hint, link_row, opened_field, row, with_footer,
};
use super::send;
use crate::messages::{AutomationMsg, DesktopMessage, ProjectPageMsg};
use crate::panels::truncating_text;
use crate::store::{
    AutomationsStoreStoreFields, ProjectPageStoreStoreFields, RunState, WorkbenchStore,
    WorkbenchStoreStoreFields, agent_label, attempt_key, attempt_text, cents_text, current_step,
    find_automation, find_run, is_unfinished, last_run, listed_steps, parse_cost_limit_cents,
    run_error_text, run_state, show_run, step_key, step_state, today, took_text,
};
use crate::target_ids::{self, bind_target};

const STEP_ICON_PX: f32 = 16.0;
const LINK_ICON_PX: f32 = 14.0;
const LINK_HEIGHT_PX: f32 = 28.0;
const NOTE_LINES: u16 = 6;
const LIMIT_WIDTH_PX: f32 = 96.0;
const MICRO_USD_PER_CENT: f64 = 1e4;
/// Between things that are said one after the other in a line.
pub(super) const GAP: &str = "　";

type Run = Computed<Option<RunView>>;

pub(super) fn state_role(state: RunState) -> SemanticColorRole {
    match state {
        RunState::Running | RunState::Retries => SemanticColorRole::Accent,
        RunState::NeedsYou => SemanticColorRole::Warning,
        RunState::Failed | RunState::Interrupted => SemanticColorRole::Danger,
        RunState::Succeeded => SemanticColorRole::Success,
        RunState::Pending | RunState::Waits | RunState::Skipped | RunState::Stopped => {
            SemanticColorRole::Muted
        }
    }
}

fn state_icon(state: RunState) -> Icon {
    match state {
        RunState::Running => tabler::PLAYER_PLAY,
        RunState::NeedsYou => tabler::USER,
        RunState::Succeeded => tabler::CHECK,
        RunState::Failed | RunState::Interrupted => tabler::ALERT_TRIANGLE,
        RunState::Pending | RunState::Waits | RunState::Retries => tabler::CLOCK,
        RunState::Skipped => tabler::PLAYER_SKIP_FORWARD,
        RunState::Stopped => tabler::CIRCLE_X,
    }
}

pub(super) fn glyph(icon: Icon, size: f32, role: SemanticColorRole) -> impl IntoView {
    widget(IconGlyph::new(icon).size(size).role(role).decorative())
}

/// Whether the user can still decide something about the run. One that was started again since is
/// only history.
pub(super) fn is_open(store: Store<WorkbenchStore>, run: &RunView) -> bool {
    let active = store.project_page().automations().active();
    let is_last = || {
        let last = run.automation_id.as_deref();
        let last = last.and_then(|id| last_run(store, id));
        last.is_some_and(|last| last.id == run.id)
    };
    is_unfinished(run)
        || active.with(|active| active.iter().any(|id| id == run.id.as_str()))
        || (run.status == ProductWorkflowRunStatus::Interrupted && is_last())
}

pub(super) fn started_text(store: Store<WorkbenchStore>, run: &RunView) -> String {
    match run.started_at {
        0 => String::from("时间未知"),
        at => format!("{} 开始", moment_label(at, today(store))),
    }
}

pub(super) fn build_run(store: Store<WorkbenchStore>, id: &str) -> impl IntoView + use<> {
    let own = id.to_owned();
    let run = computed(move || find_run(store, &own));
    let started = move || {
        run.with(|run| {
            run.as_ref()
                .map(|run| started_text(store, run))
                .unwrap_or_default()
        })
    };
    let name = move || {
        run.with(|run| {
            run.as_ref()
                .map_or_else(String::new, |run| run.name.clone())
        })
    };
    let title = widget(column(6.0).with_layout(|layout| {
        layout.padding_top = Some(LengthSpec::Px(4.0));
    }))
    .children((
        widget(
            Text::new("")
                .role(TypeRole::Section)
                .weight(TextWeight::Semibold),
        )
        .value(name),
        build_task_link(run),
    ));
    let detail = detail_frame(
        "运行详情",
        detail_top(
            widget(hint()).value(started),
            build_menu(store, run),
            move |_| show_run(store, String::new()),
        ),
        (title, build_steps(store, run)),
    );
    with_footer(detail, build_footer(store, run))
}

fn build_task_link(run: Run) -> impl IntoView {
    let task = move || run.with(|run| run.as_ref()?.task.clone());
    dynamic(task, |task| {
        let Some(task) = task else {
            return ().into_any();
        };
        let id = task.id.as_str().to_owned();
        let item = link_row(format!("任务：{}", task.title), LINK_HEIGHT_PX, 0.0);
        bind_target(
            widget(item)
                .content(widget(row(8.0)).children((
                    glyph(tabler::LIST, LINK_ICON_PX, SemanticColorRole::Muted),
                    truncating_text(task.title.clone()),
                )))
                .on_cx(move |_, _: &Activate, cx| {
                    send(cx, ProjectPageMsg::OpenTask(id.clone()));
                }),
            target_ids::RUN_TASK,
        )
        .into_any()
    })
}

fn build_menu(store: Store<WorkbenchStore>, run: Run) -> impl IntoView {
    let offered = move || {
        let run = run.get()?;
        let can_limit = is_open(store, &run) && !run.is_task_deleted;
        let automation = run.automation_id.clone();
        let automation = automation.filter(|id| find_automation(store, id).is_some());
        (can_limit || automation.is_some()).then_some((run.id, can_limit, automation))
    };
    dynamic(offered, move |offered| {
        let Some((run, can_limit, automation)) = offered.clone() else {
            return ().into_any();
        };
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
                if can_limit {
                    menu.add(bind_target(
                        widget(ActionMenuItem::new("修改费用上限…").leading(tabler::PENCIL))
                            .on(move |_: &Activate| enter_limit(store, run.as_str())),
                        target_ids::RUN_CHANGE_LIMIT,
                    ));
                }
                if let Some(automation) = automation {
                    menu.add(bind_target(
                        widget(ActionMenuItem::new("查看自动化").leading(tabler::CLOCK)).on_cx(
                            move |_, _: &Activate, cx| {
                                send(cx, AutomationMsg::Select(automation.clone()));
                            },
                        ),
                        target_ids::RUN_AUTOMATION,
                    ));
                }
            }),
            target_ids::RUN_MENU,
        )
        .into_any()
    })
}

/// Shows the field for the limit with the one the run has.
fn enter_limit(store: Store<WorkbenchStore>, id: &str) {
    let automations = store.project_page().automations();
    let limit = untrack(|| find_run(store, id)).and_then(|run| run.cost_limit_cents);
    automations.limits().update(|limits| {
        let limit = limit.map(cents_text).unwrap_or_default();
        limits.insert(id.to_owned(), limit);
    });
}

pub(super) fn build_steps(store: Store<WorkbenchStore>, run: Run) -> impl IntoView {
    let shown = move || {
        let run = run.get()?;
        let steps: Vec<_> = listed_steps(&run)
            .into_iter()
            .map(|step| (step_state(store, &step), step))
            .collect();
        let is_open = is_open(store, &run);
        // What a field is in must not be built again when only these change.
        let run = RunView {
            task: None,
            spent_usd: 0.0,
            has_unpriced: false,
            cost_limit_cents: None,
            ..run
        };
        Some((run, steps, is_open))
    };
    dynamic(shown, move |shown| {
        let Some((run, steps, is_open)) = shown else {
            return ().into_any();
        };
        if steps.is_empty() {
            return widget(hint().nowrap(false))
                .value("这次运行没有留下步骤记录。")
                .into_any();
        }
        let last = steps.len() - 1;
        let current = current_step(run).map(|(step, _)| step.step_id.as_str());
        let steps = steps.iter().enumerate();
        let steps: Vec<_> = steps
            .map(|(at, (state, step))| {
                let is_current = *is_open && current == Some(step.step_id.as_str());
                build_step(store, run, (step, *state), at == last, is_current)
            })
            .collect();
        widget(column(0.0)).children(steps).into_any()
    })
}

/// What is said below the name of a step.
fn step_text(
    store: Store<WorkbenchStore>,
    run: &RunView,
    step: &StepView,
    state: RunState,
) -> String {
    let Some(attempt) = &step.attempt else {
        let text = if is_unfinished(run) || !run.actions.is_empty() {
            ""
        } else {
            "没有运行"
        };
        return text.to_owned();
    };
    let mut said: Vec<String> = Vec::new();
    said.extend(step.agent.as_deref().map(|name| agent_label(store, name)));
    if attempt.number > 1 && step.kind == StepKind::Agent {
        said.push(format!("第 {} 次", attempt.number));
    }
    if step.kind == StepKind::Agent && attempt.started_at > 0 {
        let end = attempt.finished_at.filter(|_| !state.is_open());
        said.extend(end.map(|end| took_text((end - attempt.started_at).max(0) as u64)));
    }
    said.extend(match (state, step.kind, attempt.due_at) {
        (RunState::Succeeded, StepKind::Confirm, _) => Some(String::from("已通过")),
        (RunState::Waits, _, Some(due)) => Some(format!("等到{}", moment_label(due, today(store)))),
        (RunState::Retries, _, Some(due)) => {
            Some(format!("{} 自动重试", moment_label(due, today(store))))
        }
        _ => attempt_text(state, attempt),
    });
    said.join(GAP)
}

/// A step with its place on the line that joins the steps.
fn build_step(
    store: Store<WorkbenchStore>,
    run: &RunView,
    (step, state): (&StepView, RunState),
    is_last: bool,
    is_current: bool,
) -> impl IntoView + use<> {
    let line = (!is_last).then(|| {
        widget(
            Stack::column(0.0)
                .surface(SemanticColorRole::Border)
                .grow(1.0)
                .width(LengthSpec::Px(HAIRLINE)),
        )
    });
    let attempt = step.attempt.as_ref();
    let conversation = attempt.and_then(|attempt| attempt.conversation_id.clone());
    let open = conversation.map(|conversation| {
        bind_target(
            button("打开会话")
                .kind(ButtonKind::Text)
                .on_cx(move |_, _: &Activate, cx| {
                    let id = conversation.as_str().to_owned();
                    send(cx, AutomationMsg::OpenConversation(id));
                }),
            target_ids::run_conversation_target_id(run.id.as_str(), &step.step_id),
        )
    });
    let text = step_text(store, run, step, state);
    let text = (!text.is_empty()).then(|| widget(hint().nowrap(false)).value(text));
    let title = Text::new(step.name.as_str());
    let title = match state {
        RunState::Pending => title.color(SemanticColorRole::Muted),
        _ => title.weight(TextWeight::Medium),
    };
    let controls = attempt
        .filter(|_| is_current)
        .map(|attempt| build_controls(store, run, step, attempt, state));
    widget(
        Stack::row(10.0)
            .align(AlignSpec::Stretch)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::column(4.0)
                .align(AlignSpec::Center)
                .width(LengthSpec::Px(STEP_ICON_PX))
                .shrink(0.0)
                .with_layout(|layout| {
                    layout.padding_top = Some(LengthSpec::Px(2.0));
                    layout.height = None;
                }),
        )
        .children((
            glyph(state_icon(state), STEP_ICON_PX, state_role(state)),
            line,
        )),
        widget(
            Stack::column(8.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.padding_bottom = Some(LengthSpec::Px(if is_last { 0.0 } else { 16.0 }));
                }),
        )
        .children((
            widget(
                Stack::row(8.0)
                    .align(AlignSpec::Start)
                    .width(LengthSpec::Fill)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Stack::column(1.0)
                        .grow(1.0)
                        .shrink(1.0)
                        .width(LengthSpec::Px(0.0))
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((widget(title), text)),
                widget(Stack::column(0.0).width(LengthSpec::Shrink).shrink(0.0)).children(open),
            )),
            controls,
        )),
    ))
}

/// What the user has to know to decide about the step the run is at.
fn note_of(
    run: &RunView,
    step: &StepView,
    attempt: &AttemptView,
    state: RunState,
) -> Option<String> {
    if run.is_task_deleted {
        return Some(String::from("任务已删除，这次运行只能终止。"));
    }
    if let Some(planned) = &attempt.planned_retry {
        return Some(retry_note(planned));
    }
    let has_conversation = attempt.conversation_id.is_some();
    let note = match (state, attempt.waits_for) {
        (RunState::NeedsYou, Some(StepWait::Confirmation)) => {
            let question = attempt.summary.trim();
            return (question != step.name).then(|| question.to_owned());
        }
        (RunState::NeedsYou, Some(StepWait::Answer)) => "请打开会话答复，之后运行会继续。",
        (RunState::NeedsYou, Some(StepWait::UnclearResult)) => {
            "不能确定有没有发现问题，所以不算通过。决定前可以先看看会话。"
        }
        (RunState::NeedsYou, Some(StepWait::TooManyRounds)) => {
            return attempt.comment.clone();
        }
        (RunState::NeedsYou, Some(StepWait::CostLimit)) => "提高上限后可以继续，也可以终止运行。",
        (RunState::Failed | RunState::Interrupted, _)
            if has_conversation && run.actions.contains(&RunAction::Retry) =>
        {
            "这一步可能已经做了一部分。重试前可以先看看会话。"
        }
        _ => return None,
    };
    Some(note.to_owned())
}

fn retry_note(planned: &PlannedRetry) -> String {
    let why = planned.failure.as_deref().map(run_error_text);
    let why = why.unwrap_or_default().trim_end_matches('。');
    let failed = match why {
        "" | "没有完成" => String::from("上一次没有完成。"),
        why => format!("上一次没有完成：{why}。"),
    };
    let more = match planned.more {
        0 => String::new(),
        more => format!("这次之后还会再试 {more} 次。"),
    };
    format!("{failed}还没有改动文件，也没有运行命令。{more}")
}

fn build_controls(
    store: Store<WorkbenchStore>,
    run: &RunView,
    step: &StepView,
    attempt: &AttemptView,
    state: RunState,
) -> impl IntoView + use<> {
    let automations = store.project_page().automations();
    let changing = automations.changing();
    let id = run.id.as_str().to_owned();
    let is_busy = {
        let id = id.clone();
        move || changing.with(|changing| changing.contains(&id))
    };
    let decide = {
        let (id, step, attempt) = (id.clone(), step.step_id.clone(), attempt.number);
        move |decision: RunDecision| {
            DesktopMessage::from(AutomationMsg::Decide {
                run: id.clone(),
                step: step.clone(),
                attempt,
                decision,
            })
        }
    };
    let deciding = |label: &'static str, kind, decision: RunDecision, target| {
        let decide = decide.clone();
        decision_button(label, kind, is_busy.clone(), target).on_cx(move |_, _: &Activate, cx| {
            send(cx, decide(decision.clone()));
        })
    };
    let is_last = run
        .steps
        .last()
        .is_some_and(|last| last.step_id == step.step_id);
    let can = |action| run.actions.contains(&action);
    let waits_for = attempt.waits_for;
    let mut buttons = Vec::new();
    if can(RunAction::Approve) {
        buttons.push(
            deciding(
                "通过",
                ButtonKind::Primary,
                RunDecision::Approve,
                target_ids::RUN_APPROVE,
            )
            .into_any(),
        );
    }
    let key = attempt_key(run, step, attempt);
    if can(RunAction::SendBack) {
        let comments = automations.comments();
        let (key, own) = (key.clone(), step_key(run, step));
        buttons.push(
            decision_button(
                "退回修改…",
                ButtonKind::Subtle,
                is_busy.clone(),
                target_ids::RUN_SEND_BACK,
            )
            .on(move |_: &Activate| {
                let mut text = None;
                let late = automations.late_comments();
                late.update(|late| text = late.remove(&own));
                comments.update(|comments| {
                    let text = text.unwrap_or_default();
                    comments.entry(key.clone()).or_insert(text);
                });
            })
            .into_any(),
        );
    }
    if waits_for == Some(StepWait::CostLimit) {
        // To skip the step does not help: the next one would wait as well.
        if can(RunAction::Retry) {
            buttons.push(
                decision_button(
                    "提高上限…",
                    ButtonKind::Primary,
                    is_busy.clone(),
                    target_ids::RUN_RAISE_LIMIT,
                )
                .on(move |_: &Activate| enter_limit(store, &id))
                .into_any(),
            );
        }
    } else {
        if can(RunAction::Retry) {
            let label = match waits_for {
                Some(StepWait::TooManyRounds) => "再修改一次",
                Some(StepWait::Retry) => "现在重试",
                _ => "重试这一步",
            };
            buttons.push(
                deciding(
                    label,
                    ButtonKind::Primary,
                    RunDecision::Retry,
                    target_ids::RUN_RETRY,
                )
                .into_any(),
            );
        }
        if can(RunAction::StopRetrying) {
            buttons.push(
                deciding(
                    "不再重试",
                    ButtonKind::Subtle,
                    RunDecision::StopRetrying,
                    target_ids::RUN_STOP_RETRYING,
                )
                .into_any(),
            );
        }
        if can(RunAction::Skip) {
            let label = match (state, is_last) {
                (RunState::Waits, _) => "不再等待",
                (_, true) => "跳过，结束运行",
                (_, false) => "跳过，继续下一步",
            };
            buttons.push(
                deciding(
                    label,
                    ButtonKind::Subtle,
                    RunDecision::Skip,
                    target_ids::RUN_SKIP,
                )
                .into_any(),
            );
        }
    }
    let note = note_of(run, step, attempt, state).map(|note| {
        let mut text = hint().nowrap(false);
        text.style.layout_mut().text_ext.line_clamp = Some(NOTE_LINES);
        widget(text).value(note)
    });
    let buttons = (!buttons.is_empty()).then(|| {
        widget(
            Stack::row(8.0)
                .align(AlignSpec::Center)
                .width(LengthSpec::Fill)
                .with_layout(|layout| layout.flex_wrap = FlexWrap::Wrap),
        )
        .children(buttons)
    });
    widget(column(8.0)).children((note, build_comment(store, key, decide, is_busy, buttons)))
}

fn decision_button(
    label: &'static str,
    kind: ButtonKind,
    is_busy: impl Fn() -> bool + Send + 'static,
    target: &'static str,
) -> El<Button> {
    bind_target(button(label).kind(kind).disabled(is_busy), target)
}

/// The `buttons`, and below them the field for what is to be changed while the user writes it.
fn build_comment(
    store: Store<WorkbenchStore>,
    key: String,
    decide: impl Fn(RunDecision) -> DesktopMessage + Clone + Send + 'static,
    is_busy: impl Fn() -> bool + Clone + Send + 'static,
    buttons: Option<impl IntoView + 'static>,
) -> impl IntoView {
    let comments = store.project_page().automations().comments();
    let typed = {
        let key = key.clone();
        move || comments.with(|comments| comments.get(&key).cloned())
    };
    let is_writing = {
        let typed = typed.clone();
        move || typed().is_some()
    };
    let field = when(is_writing, move || {
        let (shown, submitted, decided) = (typed.clone(), typed.clone(), typed.clone());
        let (edited, closed) = (key.clone(), key.clone());
        let (submit, decide) = (decide.clone(), decide.clone());
        let comment_of = |typed: Option<String>| typed.filter(|text| !text.trim().is_empty());
        let cannot = {
            let (typed, is_busy) = (typed.clone(), is_busy.clone());
            move || is_busy() || comment_of(typed()).is_none()
        };
        let input = node_ref();
        let content = (
            bind_target(
                text_input()
                    .node_ref(input)
                    .label("要修改什么")
                    .placeholder("要修改什么")
                    .value(move || shown().unwrap_or_default())
                    .on(move |changed: &nana_ui::runtime::TextChanged| {
                        comments.update(|comments| {
                            comments.insert(edited.clone(), changed.value.to_string());
                        });
                    })
                    .on_cx(move |_, _: &TextSubmitted, cx| {
                        if let Some(comment) = comment_of(submitted()) {
                            send(cx, submit(RunDecision::SendBack(comment)));
                        }
                    }),
                target_ids::RUN_COMMENT,
            ),
            widget(Stack::row(8.0).align(AlignSpec::Center)).children((
                bind_target(
                    button("退回修改")
                        .kind(ButtonKind::Primary)
                        .disabled(cannot)
                        .on_cx(move |_, _: &Activate, cx| {
                            if let Some(comment) = comment_of(decided()) {
                                send(cx, decide(RunDecision::SendBack(comment)));
                            }
                        }),
                    target_ids::RUN_SEND_COMMENT,
                ),
                bind_target(
                    button("取消")
                        .kind(ButtonKind::Ghost)
                        .on(move |_: &Activate| {
                            comments.update(|comments| {
                                comments.remove(&closed);
                            });
                        }),
                    target_ids::RUN_CANCEL_COMMENT,
                ),
            )),
        );
        opened_field(column(8.0), input, content)
    });
    (buttons, field)
}

fn cost_text(run: &RunView) -> String {
    let mut said = Vec::new();
    if run.spent_usd > 0.0 {
        said.push(format!("已用 ${:.2}", run.spent_usd));
        said.extend(run.has_unpriced.then(|| String::from("部分没有价格")));
    } else if run.has_unpriced {
        said.push(String::from("没有价格"));
    }
    if let Some(limit) = run.cost_limit_cents {
        said.push(format!("上限 ${}", cents_text(limit)));
    }
    said.join("，")
}

/// What the run costs and the way to end it. Stays in view.
pub(super) fn build_footer(store: Store<WorkbenchStore>, run: Run) -> impl IntoView {
    let automations = store.project_page().automations();
    let shown = move || {
        let run = run.get()?;
        let id = run.id.as_str().to_owned();
        let is_open = is_open(store, &run) && run.actions.contains(&RunAction::End);
        let is_limiting = is_open && automations.limits().with(|limits| limits.contains_key(&id));
        // A run that is about to be ended by the only thing it does is stopped, not decided about.
        let can_end = is_open && run_state(store, &run) != RunState::Stopped;
        let is_shown = can_end || !cost_text(&run).is_empty();
        is_shown.then_some((id, can_end && !is_limiting, is_limiting))
    };
    dynamic(shown, move |shown| {
        let Some((id, can_end, is_limiting)) = shown.clone() else {
            return ().into_any();
        };
        if is_limiting {
            return build_limit(store, run, id, footer(Stack::column(8.0))).into_any();
        }
        let text = move || run.with(|run| run.as_ref().map(cost_text).unwrap_or_default());
        let end = can_end.then(|| {
            let ended = id.clone();
            bind_target(
                button("终止运行")
                    .kind(ButtonKind::Ghost)
                    .disabled(move || automations.changing().with(|ids| ids.contains(&id)))
                    .on_cx(move |_, _: &Activate, cx| {
                        send(cx, AutomationMsg::Stop(ended.clone()));
                    }),
                target_ids::AUTOMATION_STOP,
            )
        });
        widget(footer(Stack::row(8.0).align(AlignSpec::Center)))
            .children((widget(hint()).value(text), widget(Stack::spacer()), end))
            .into_any()
    })
}

/// Why a run that `spent` so much in US dollars cannot go on with the limit that was `typed`.
fn limit_refusal(typed: &str, spent: f64) -> Option<String> {
    match parse_cost_limit_cents(typed) {
        Err(_) => Some(String::from("上限应是一个金额，例如 5 或 0.50")),
        Ok(Some(cents)) if cents as f64 * MICRO_USD_PER_CENT <= spent * 1e6 => {
            Some(format!("上限要高于已用的 ${spent:.2}"))
        }
        Ok(_) => None,
    }
}

fn build_limit(store: Store<WorkbenchStore>, run: Run, id: String, footer: Stack) -> impl IntoView {
    let limits = store.project_page().automations().limits();
    let changing = store.project_page().automations().changing();
    let typed = {
        let id = id.clone();
        move || limits.with(|limits| limits.get(&id).cloned().unwrap_or_default())
    };
    // The attempt that goes on once the limit is higher.
    let resume = computed(move || {
        let run = run.get()?;
        let (step, attempt) = current_step(&run)?;
        (attempt.waits_for == Some(StepWait::CostLimit))
            .then(|| (step.step_id.clone(), attempt.number))
    });
    let refusal = {
        let typed = typed.clone();
        computed(move || {
            let spent = run.with(|run| run.as_ref().map_or(0.0, |run| run.spent_usd));
            limit_refusal(&typed(), spent)
        })
    };
    let is_refused = move || refusal.with(Option::is_some);
    let spent = computed(move || {
        run.with(|run| {
            let spent = run.as_ref().map(|run| RunView {
                cost_limit_cents: None,
                ..run.clone()
            });
            spent.as_ref().map(cost_text).unwrap_or_default()
        })
    });
    let said = (
        when(
            move || spent.with(|spent| !spent.is_empty()),
            move || widget(hint()).value(move || spent.get()),
        ),
        when(is_refused, move || {
            widget(hint().nowrap(false).color(SemanticColorRole::Warning))
                .value(move || refusal.get().unwrap_or_default())
        }),
    );
    let input = node_ref();
    let (edited, saved, closed, busy) = (id.clone(), id.clone(), id.clone(), id);
    let line = widget(row(8.0)).children((
        widget(hint()).value("上限（美元）"),
        bind_target(
            text_input()
                .node_ref(input)
                .label("费用上限（美元）")
                .placeholder("不限制")
                .bind(move |input| input.invalid = is_refused())
                .value(typed)
                .on(move |changed: &nana_ui::runtime::TextChanged| {
                    limits.update(|limits| {
                        limits.insert(edited.clone(), changed.value.to_string());
                    });
                })
                .width(LengthSpec::Px(LIMIT_WIDTH_PX))
                .flex_shrink(1.0),
            target_ids::RUN_LIMIT,
        ),
        widget(Stack::spacer()),
        bind_target(
            button("取消")
                .kind(ButtonKind::Ghost)
                .on(move |_: &Activate| {
                    limits.update(|limits| {
                        limits.remove(&closed);
                    });
                }),
            target_ids::RUN_CANCEL_LIMIT,
        ),
        bind_target(
            button("")
                .label(move || {
                    let label = if resume.with(Option::is_some) {
                        "继续"
                    } else {
                        "保存"
                    };
                    String::from(label)
                })
                .kind(ButtonKind::Primary)
                .disabled(move || is_refused() || changing.with(|ids| ids.contains(&busy)))
                .on_cx(move |_, _: &Activate, cx| {
                    send(
                        cx,
                        AutomationMsg::SetLimit {
                            run: saved.clone(),
                            resume: untrack(|| resume.get()),
                        },
                    );
                }),
            target_ids::RUN_SAVE_LIMIT,
        ),
    ));
    opened_field(footer, input, (said, line))
}
