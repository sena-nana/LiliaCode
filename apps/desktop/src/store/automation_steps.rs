//! The steps of an automation as the user puts them together.

use lilia_contracts::{
    AgentStep, ConditionOutcome, ConditionStep, ConfirmStep, ProductRole, ProductTaskStatus,
    StepCondition, StepRetry, TaskEvent, WaitStep, WorkflowAction, WorkflowStep,
};
use lilia_harness::{AgentProblem, AutomationSpec, LiliaPermissionMode, StepKind};
use nana_ui::runtime::view::{Store, StorePath};

use super::{
    AutomationsStoreStoreFields, ComposerStoreStoreFields, ConversationStoreStoreFields,
    ProjectPageStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, status_label,
};

/// How often a condition may go back.
pub const ROUNDS: [u32; 5] = [1, 2, 3, 4, 5];
const DEFAULT_ROUNDS: u32 = 2;
/// How long a step can wait, in minutes.
pub const WAITS: [u32; 10] = [5, 15, 30, 60, 120, 360, 720, 1_440, 2_880, 10_080];

/// How often a failed step can be tried again by itself.
pub const RETRIES: [u32; 5] = [1, 2, 3, 4, 5];
/// How long that waits after a failure, in seconds.
pub const RETRY_AFTER: [u32; 6] = [60, 300, 600, 1_800, 3_600, 21_600];
const DEFAULT_RETRY_AFTER: u32 = 300;

pub const fn step_kind(step: &WorkflowStep) -> StepKind {
    match step.action {
        WorkflowAction::Agent(_) => StepKind::Agent,
        WorkflowAction::Condition(_) => StepKind::Condition,
        WorkflowAction::Confirm(_) => StepKind::Confirm,
        WorkflowAction::Wait(_) => StepKind::Wait,
    }
}

pub const fn step_kind_label(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Agent => "代理",
        StepKind::Condition => "条件",
        StepKind::Confirm => "由你确认",
        StepKind::Wait => "等待",
    }
}

pub fn step_permission(agent: &AgentStep) -> Option<LiliaPermissionMode> {
    let mode = agent.permission_mode.as_deref()?;
    LiliaPermissionMode::from_str_lossy(mode)
}

/// What a step says about who does its work although nothing goes by it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnusedChoice {
    Role(ProductRole),
    Agent(String),
}

/// Only tasks have agents for the roles, and with a task the roles decide.
pub fn unused_choice(step: &WorkflowStep, has_task: bool) -> Option<UnusedChoice> {
    match &step.action {
        WorkflowAction::Agent(agent) if has_task => agent.agent.clone().map(UnusedChoice::Agent),
        WorkflowAction::Agent(agent) => agent.role.map(UnusedChoice::Role),
        _ => None,
    }
}

/// `steps` as they are saved.
pub(super) fn without_unused(steps: &[WorkflowStep], has_task: bool) -> Vec<WorkflowStep> {
    let mut steps = steps.to_vec();
    for step in &mut steps {
        if let WorkflowAction::Agent(agent) = &mut step.action {
            if has_task {
                agent.agent = None;
            } else {
                agent.role = None;
            }
        }
    }
    steps
}

/// The agents that steps of `automation` chose themselves.
pub fn chosen_agents(automation: &AutomationSpec) -> impl Iterator<Item = String> + '_ {
    automation
        .steps
        .iter()
        .filter_map(|step| match &step.action {
            WorkflowAction::Agent(agent) => agent.agent.clone(),
            _ => None,
        })
}

/// What to call the agent `name`. Tracked.
pub fn agent_label(store: Store<WorkbenchStore>, name: &str) -> String {
    let profiles = store.conversation().composer().custom_profiles();
    let label = profiles.with(|profiles| {
        let profile = profiles.iter().find(|one| one.name == name);
        profile.map(|one| one.label.clone())
    });
    label.unwrap_or_else(|| name.to_owned())
}

/// Why the agent `name` cannot work, if so. Tracked.
pub fn agent_problem(store: Store<WorkbenchStore>, name: &str) -> Option<AgentProblem> {
    let profiles = store.conversation().composer().custom_profiles();
    let exists = profiles.with(|profiles| profiles.iter().any(|one| one.name == name));
    let problems = store.project_page().automations().agent_problems();
    let known = problems.with(|problems| problems.get(name).copied());
    match known {
        None | Some(AgentProblem::Deleted) => (!exists).then_some(AgentProblem::Deleted),
        known => known,
    }
}

/// Asks before every change, as a new automation does.
pub fn agent_step(
    id: String,
    prompt: String,
    permission: Option<LiliaPermissionMode>,
) -> WorkflowStep {
    WorkflowStep {
        id,
        name: String::new(),
        action: WorkflowAction::Agent(AgentStep {
            prompt,
            permission_mode: permission.map(|mode| mode.as_str().into()),
            ..AgentStep::default()
        }),
    }
}

/// The agent steps before place `at`, by place and id. Conditions can refer to them, and the run
/// can go back to them.
pub fn agents_before(steps: &[WorkflowStep], at: usize) -> Vec<(usize, &str)> {
    let before = steps.iter().take(at).enumerate();
    before
        .filter(|(_, step)| matches!(step.action, WorkflowAction::Agent(_)))
        .map(|(at, step)| (at, step.id.as_str()))
        .collect()
}

/// An id that no step in any of `lists` has.
pub fn free_step_id(lists: &[&[WorkflowStep]]) -> String {
    let mut number = lists.first().map_or(0, |steps| steps.len()) + 1;
    loop {
        let id = format!("step-{number}");
        if lists
            .iter()
            .all(|steps| steps.iter().all(|step| step.id != id))
        {
            return id;
        }
        number += 1;
    }
}

/// A step to put behind `steps`. `None` for a condition that nothing can decide.
pub fn new_step(kind: StepKind, steps: &[WorkflowStep], has_task: bool) -> Option<WorkflowStep> {
    let id = free_step_id(&[steps]);
    let last = agents_before(steps, steps.len()).pop();
    let last = last.map(|(_, id)| id.to_owned());
    let action = match kind {
        StepKind::Agent => {
            return Some(agent_step(
                id,
                String::new(),
                Some(LiliaPermissionMode::Ask),
            ));
        }
        StepKind::Condition => WorkflowAction::Condition(ConditionStep {
            when: match last {
                Some(step) => StepCondition::Result {
                    step,
                    problems: false,
                },
                None if has_task => StepCondition::TaskStatus {
                    status: ProductTaskStatus::Done,
                },
                None => return None,
            },
            then: ConditionOutcome::End,
        }),
        StepKind::Confirm => WorkflowAction::Confirm(ConfirmStep {
            question: String::new(),
            send_back_to: last,
        }),
        StepKind::Wait => WorkflowAction::Wait(WaitStep::Elapsed { minutes: 60 }),
    };
    Some(WorkflowStep {
        id,
        name: String::new(),
        action,
    })
}

/// What a condition decides on, without the step it asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deciding {
    Problems(bool),
    Status(ProductTaskStatus),
}

impl Deciding {
    pub fn of(when: &StepCondition) -> Self {
        match when {
            StepCondition::Result { problems, .. } => Self::Problems(*problems),
            StepCondition::TaskStatus { status } => Self::Status(*status),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Problems(false) => "没有发现问题",
            Self::Problems(true) => "发现问题",
            Self::Status(ProductTaskStatus::Todo) => "任务待开始",
            Self::Status(ProductTaskStatus::InProgress) => "任务进行中",
            Self::Status(ProductTaskStatus::Blocked) => "任务受阻",
            Self::Status(ProductTaskStatus::Done) => "任务已完成",
            Self::Status(ProductTaskStatus::Cancelled) => "任务已取消",
        }
    }
}

/// `asked` is the step that a result comes from.
pub fn condition_on(deciding: Deciding, asked: Option<String>) -> Option<StepCondition> {
    Some(match deciding {
        Deciding::Problems(problems) => StepCondition::Result {
            step: asked?,
            problems,
        },
        Deciding::Status(status) => StepCondition::TaskStatus { status },
    })
}

/// `target` is the step to go back to, `None` ends the run.
pub fn outcome_of(target: Option<String>, times: Option<u32>) -> ConditionOutcome {
    match target {
        Some(step) => ConditionOutcome::GoBack {
            step,
            times: times.unwrap_or(DEFAULT_ROUNDS),
        },
        None => ConditionOutcome::End,
    }
}

/// `None` leaves each failure to the user. The time between the attempts stays as it was.
pub fn retry_of(times: Option<u32>, before: Option<StepRetry>) -> Option<StepRetry> {
    Some(StepRetry {
        times: times?,
        after_secs: before.map_or(DEFAULT_RETRY_AFTER, |before| before.after_secs),
    })
}

pub fn seconds_text(seconds: u32) -> String {
    match seconds {
        seconds if seconds.is_multiple_of(60) => minutes_text(seconds / 60),
        seconds => format!("{seconds} 秒"),
    }
}

pub fn minutes_text(minutes: u32) -> String {
    match minutes {
        minutes if minutes % 1_440 == 0 => format!("{} 天", minutes / 1_440),
        minutes if minutes % 60 == 0 => format!("{} 小时", minutes / 60),
        minutes => format!("{minutes} 分钟"),
    }
}

/// A place as the user counts, seen from place `at`.
pub fn place_text(steps: &[WorkflowStep], id: &str, at: usize) -> String {
    match steps.iter().position(|step| step.id == id) {
        Some(place) if place + 1 == at => String::from("上一步"),
        Some(place) => format!("第 {} 步", place + 1),
        None => String::from("已删除的步骤"),
    }
}

/// What the step at place `at` does, in one line.
pub fn step_title(steps: &[WorkflowStep], at: usize) -> String {
    let Some(step) = steps.get(at) else {
        return String::new();
    };
    let kind = step_kind_label(step_kind(step));
    let what = match &step.action {
        _ if !step.name.trim().is_empty() => step.name.trim().to_owned(),
        WorkflowAction::Agent(agent) => first_line(&agent.prompt),
        WorkflowAction::Confirm(confirm) => first_line(&confirm.question),
        WorkflowAction::Condition(condition) => {
            let when = match &condition.when {
                StepCondition::Result { step, problems } => {
                    let found = Deciding::Problems(*problems).label();
                    format!("{}{found}时", place_text(steps, step, at))
                }
                StepCondition::TaskStatus { status } => {
                    format!("任务{}时", status_label(*status))
                }
            };
            match &condition.then {
                ConditionOutcome::End => format!("{when}，结束运行"),
                ConditionOutcome::GoBack { step, .. } => {
                    format!("{when}，回到{}", place_text(steps, step, at))
                }
            }
        }
        WorkflowAction::Wait(WaitStep::Elapsed { minutes }) => minutes_text(*minutes),
        WorkflowAction::Wait(WaitStep::TimeOfDay { time, .. }) => format!("到 {}", time.trim()),
        WorkflowAction::Wait(WaitStep::Task { event }) => String::from(match event {
            TaskEvent::Ready => "任务可以开始",
            TaskEvent::Done => "任务完成",
        }),
    };
    if what.is_empty() {
        kind.to_owned()
    } else {
        format!("{kind}：{what}")
    }
}

fn first_line(text: &str) -> String {
    text.trim().lines().next().unwrap_or_default().to_owned()
}
