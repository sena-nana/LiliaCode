//! How the runs of workflows and their steps stand, and what is said of them.

use lilia_contracts::StepWait;
use lilia_harness::{AttemptView, ProductWorkflowRunStatus, RunView, StepKind, StepView};
use nana_ui::runtime::view::{Store, StorePath};

use super::attention::{ConversationAttention, conversation_attention};
use super::{ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, run_error_text};

/// How a run or one of its steps stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RunState {
    /// Its turn did not come yet.
    Pending,
    Running,
    /// It goes on by itself later.
    Waits,
    /// A step failed and is tried again by itself later.
    Retries,
    NeedsYou,
    Succeeded,
    Skipped,
    Failed,
    Interrupted,
    Stopped,
}

impl RunState {
    pub const fn is_open(self) -> bool {
        matches!(
            self,
            Self::Running | Self::Waits | Self::Retries | Self::NeedsYou
        )
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "还没有运行",
            Self::Running => "运行中",
            Self::Waits => "等待中",
            Self::Retries => "等待重试",
            Self::NeedsYou => "等你处理",
            Self::Succeeded => "成功",
            Self::Skipped => "已跳过",
            Self::Failed => "失败",
            Self::Interrupted => "已中断",
            Self::Stopped => "已终止",
        }
    }
}

fn state_of(
    store: Store<WorkbenchStore>,
    status: ProductWorkflowRunStatus,
    attempt: Option<&AttemptView>,
) -> RunState {
    match status {
        ProductWorkflowRunStatus::Queued | ProductWorkflowRunStatus::Running => RunState::Running,
        ProductWorkflowRunStatus::Completed => RunState::Succeeded,
        ProductWorkflowRunStatus::Skipped => RunState::Skipped,
        ProductWorkflowRunStatus::Failed => RunState::Failed,
        ProductWorkflowRunStatus::Interrupted => RunState::Interrupted,
        ProductWorkflowRunStatus::Cancelled => RunState::Stopped,
        ProductWorkflowRunStatus::Waiting => match attempt.and_then(|one| one.waits_for) {
            Some(StepWait::Event) => RunState::Waits,
            Some(StepWait::Retry) => RunState::Retries,
            // The answer was given, but the turn is not over.
            Some(StepWait::Answer) if is_answered(store, attempt) => RunState::Running,
            _ => RunState::NeedsYou,
        },
    }
}

fn is_answered(store: Store<WorkbenchStore>, attempt: Option<&AttemptView>) -> bool {
    let id = attempt.and_then(|one| one.conversation_id.as_ref());
    let Some(id) = id.map(|id| id.as_str()) else {
        return false;
    };
    let row = store
        .shell()
        .conversations()
        .with(|rows| rows.iter().find(|row| row.id == id).cloned());
    row.is_some_and(|row| {
        conversation_attention(store, id, row.run_state) == ConversationAttention::Running
    })
}

/// The step the run is at or ended with.
pub fn current_step(run: &RunView) -> Option<(&StepView, &AttemptView)> {
    let mut steps = run.steps.iter().rev();
    steps.find_map(|step| Some((step, step.attempt.as_ref()?)))
}

/// Tracked.
pub fn run_state(store: Store<WorkbenchStore>, run: &RunView) -> RunState {
    let attempt = current_step(run).map(|(_, attempt)| attempt);
    state_of(store, run.status, attempt)
}

/// Tracked.
pub fn step_state(store: Store<WorkbenchStore>, step: &StepView) -> RunState {
    match &step.attempt {
        Some(attempt) => state_of(store, attempt.status, Some(attempt)),
        None => RunState::Pending,
    }
}

/// Whether the run goes on or waits for something.
pub fn is_unfinished(run: &RunView) -> bool {
    matches!(
        run.status,
        ProductWorkflowRunStatus::Queued
            | ProductWorkflowRunStatus::Running
            | ProductWorkflowRunStatus::Waiting
    )
}

/// Tracked.
pub fn run_label(store: Store<WorkbenchStore>, run: &RunView) -> &'static str {
    let state = run_state(store, run);
    let waits_for = current_step(run).and_then(|(_, attempt)| attempt.waits_for);
    match (state, waits_for) {
        (RunState::NeedsYou, Some(StepWait::Confirmation)) => "等你确认",
        (state, _) => state.label(),
    }
}

/// The steps to show. A condition only matters if the run stays there.
pub fn listed_steps(run: &RunView) -> Vec<StepView> {
    let mut steps = run.steps.clone();
    steps.retain(|step| {
        let attempt = step.attempt.as_ref();
        step.kind != StepKind::Condition
            || attempt.is_some_and(|one| !matches!(one.status, ProductWorkflowRunStatus::Completed))
    });
    steps
}

/// What came of an attempt, or why it stays where it is. `None` if there is nothing to say.
pub fn attempt_text(state: RunState, attempt: &AttemptView) -> Option<String> {
    let found = attempt.problems.map(|problems| {
        if problems {
            "发现问题"
        } else {
            "没有发现问题"
        }
    });
    let said = attempt.result.trim();
    let text = match (state, attempt.waits_for) {
        (RunState::NeedsYou, Some(StepWait::UnclearResult)) => "没有给出明确的结论",
        (RunState::NeedsYou, Some(StepWait::CostLimit)) => "已达到费用上限",
        (RunState::NeedsYou, Some(StepWait::TooManyRounds)) => "多次修改后仍发现问题",
        (RunState::Failed, _) => {
            let why = run_error_text(attempt.error.as_deref().unwrap_or_default());
            return Some(why.to_owned());
        }
        (RunState::Interrupted, _) => "运行中断，没有完成",
        (RunState::Succeeded, _) => {
            return match (found, said) {
                (Some("发现问题"), said) if !said.is_empty() => {
                    Some(format!("发现问题：{said}"))
                }
                (_, said) if !said.is_empty() => Some(said.to_owned()),
                (found, _) => found.map(str::to_owned),
            };
        }
        (state, _) => state.label(),
    };
    Some(text.to_owned())
}

/// Names an attempt among all runs.
pub fn attempt_key(run: &RunView, step: &StepView, attempt: &AttemptView) -> String {
    format!("{}/{}/{}", run.id, step.step_id, attempt.number)
}

/// Names a step among all runs, whatever attempt it is at.
pub fn step_key(run: &RunView, step: &StepView) -> String {
    format!("{}/{}", run.id, step.step_id)
}

/// The [`step_key`] of the attempt with this [`attempt_key`].
pub fn step_of_attempt(key: &str) -> &str {
    key.rsplit_once('/').map_or(key, |(step, _)| step)
}

/// The id of the run of the attempt or step with this [`attempt_key`] or [`step_key`].
pub fn run_of_attempt(key: &str) -> &str {
    key.split('/').next().unwrap_or_default()
}
