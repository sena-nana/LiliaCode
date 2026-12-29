//! How a run of a workflow goes on. Every function here changes a run in one transaction and looks
//! at its last step first: whoever comes too late changes nothing. The host executes the steps.

mod definition;
mod prompt;
mod trigger;

use lilia_contracts::{
    AgentSessionRef, AgentStep, ConditionOutcome, ConditionStep, ConversationId, ProductError,
    ProductResult, ProductTaskStatus, ProductWorkflowRun, ProductWorkflowRunStatus as Status,
    StepCondition, StepRetry, StepWait, TaskEvent, WaitStep, WorkflowAction, WorkflowDefinition,
    WorkflowRunId, WorkflowStep, WorkflowStepRun,
};
use lilia_storage::ProductTx;

use crate::{readiness, role_agents};

pub use definition::{
    READ_ONLY, TEMPLATE_ID, TEMPLATE_NAME, TEMPLATE_VERSION, asks_for_problems, check_definition,
    minute_of_day, template,
};
use prompt::open_problems;
pub use prompt::{last_result, name_of, problems_in, step_prompt, without_conclusion};
pub use trigger::{MOST_CHAINED_RUNS, MOST_RUNS_OF_ORIGIN, read_trigger_events};

const MICRO_PER_CENT: u64 = 10_000;

/// The time as far as the rules need it.
pub struct WorkflowClock<'a> {
    /// Unix epoch milliseconds.
    pub now: i64,
    /// When a clock in this time zone next shows a minute of the day.
    pub next_minute_of_day: &'a dyn Fn(u32, Option<&str>) -> Option<i64>,
}

/// How an attempt at an agent step ended, or that it waits for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepResult {
    pub outcome: StepOutcome,
    pub agent_session: Option<AgentSessionRef>,
    pub finished_at: Option<i64>,
    pub summary: String,
    pub error: Option<String>,
    /// What the attempt cost, in millionths of a US dollar.
    pub cost: Option<u64>,
    /// The mode of a failed attempt that surely did nothing and failed for a reason that may pass.
    /// Without the user it is tried again in no more than that. `None` leaves it to the user.
    pub retry_at_most: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Completed,
    WaitsForAnswer,
    Failed,
    /// The user stopped the turn.
    Cancelled,
    Interrupted,
    /// What the run may cost was used up.
    CostLimit,
}

/// What the user can do about a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunDecision {
    Approve,
    /// With what is to be changed.
    SendBack(String),
    Retry,
    /// Leaves the step failed instead of trying it again later.
    StopRetrying,
    /// Goes on with the next step, or stops waiting.
    Skip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RunAction {
    Approve,
    SendBack,
    Retry,
    StopRetrying,
    Skip,
    End,
}

impl RunDecision {
    pub const fn action(&self) -> RunAction {
        match self {
            Self::Approve => RunAction::Approve,
            Self::SendBack(_) => RunAction::SendBack,
            Self::Retry => RunAction::Retry,
            Self::StopRetrying => RunAction::StopRetrying,
            Self::Skip => RunAction::Skip,
        }
    }
}

/// What the user can do now.
pub fn run_actions(
    definition: Option<&WorkflowDefinition>,
    run: &ProductWorkflowRun,
) -> Vec<RunAction> {
    use RunAction::{Approve, End, Retry, SendBack, Skip, StopRetrying};
    let Some(last) = run.steps.last() else {
        return Vec::new();
    };
    let has_more = definition.is_some_and(|definition| definition.steps.len() > 1);
    let can_retry = definition.is_some_and(|definition| definition.step(&last.step_id).is_some());
    let mut actions = match (run.status, last.waits_for) {
        (Status::Completed | Status::Cancelled | Status::Skipped, _) => return Vec::new(),
        (Status::Waiting, Some(StepWait::Confirmation)) => {
            let step = definition.and_then(|definition| definition.step(&last.step_id));
            let can_send_back = matches!(step.map(|step| &step.action),
                Some(WorkflowAction::Confirm(confirm)) if confirm.send_back_to.is_some());
            let mut actions = vec![Approve];
            actions.extend(can_send_back.then_some(SendBack));
            actions
        }
        (Status::Waiting, Some(StepWait::Event)) => vec![Skip],
        (Status::Waiting, Some(StepWait::Retry)) => vec![Retry, StopRetrying],
        (Status::Waiting, Some(StepWait::Answer) | None)
        | (Status::Running | Status::Queued, _) => Vec::new(),
        (Status::Waiting | Status::Failed | Status::Interrupted, _) => vec![Retry, Skip],
    };
    actions.retain(|action| match action {
        Retry => can_retry,
        Skip => has_more,
        _ => true,
    });
    actions.push(End);
    actions
}

/// How often a step will still be tried again without the user, not counting the attempt that is
/// planned or at work.
pub fn retries_left(run: &ProductWorkflowRun, step: &str, retry: StepRetry) -> u32 {
    let last = run.steps.last();
    let is_open = usize::from(last.is_some_and(|one| one.status != Status::Failed));
    let failed = run.steps.iter().rev().skip(is_open).take_while(|one| {
        // One the user wanted begins a new count.
        one.step_id == step && one.status == Status::Failed && one.goes_to.is_none()
    });
    let used = failed.count() + is_open;
    // The first of them was no retry.
    (retry.times + 1).saturating_sub(used as u32)
}

/// What the finished attempts cost, in millionths of a US dollar.
pub fn run_cost(run: &ProductWorkflowRun) -> u64 {
    run.steps.iter().filter_map(|step| step.cost).sum()
}

/// Whether nothing is left of what the run may cost.
fn is_out_of_budget(run: &ProductWorkflowRun) -> bool {
    run.cost_limit_cents
        .is_some_and(|cents| run_cost(run) >= cents.saturating_mul(MICRO_PER_CENT))
}

fn limit_reached(run: &ProductWorkflowRun) -> Option<String> {
    let cents = run.cost_limit_cents?;
    Some(format!(
        "已达到本次运行的费用上限 ${}.{:02}",
        cents / 100,
        cents % 100
    ))
}

/// Stores `run`, which has no steps yet, and decides on its first one. `conversation` is where that
/// takes place if it is not to have its own.
pub fn start_run(
    tx: &ProductTx<'_>,
    clock: &WorkflowClock<'_>,
    run: ProductWorkflowRun,
    definition: &WorkflowDefinition,
    conversation: Option<ConversationId>,
) -> ProductResult<ProductWorkflowRun> {
    let mut walk = Walk {
        tx,
        clock,
        definition,
        run,
    };
    let first = definition.steps.first().ok_or_else(no_step)?;
    walk.enter(first, None)?;
    if let (Some(step), Some(_)) = (walk.run.steps.first_mut(), &conversation) {
        step.conversation_id = conversation;
    }
    tx.insert_workflow_run(&walk.run, definition)?;
    Ok(walk.run)
}

/// Stores `run`, which has no steps yet, as one that could not begin.
pub fn refuse_run(
    tx: &ProductTx<'_>,
    clock: &WorkflowClock<'_>,
    mut run: ProductWorkflowRun,
    definition: &WorkflowDefinition,
    problem: String,
) -> ProductResult<ProductWorkflowRun> {
    let first = definition.steps.first().map(|step| step.id.clone());
    run.status = Status::Failed;
    run.steps.push(WorkflowStepRun {
        status: Status::Failed,
        finished_at: Some(clock.now),
        error: Some(problem),
        ..new_attempt(first.unwrap_or_default(), 1, clock.now)
    });
    tx.insert_workflow_run(&run, definition)?;
    Ok(run)
}

/// Ends a step of a version that did not record which turn it wanted. When it started is not known:
/// what its automation was due for is still to be done.
pub fn forget_start(
    tx: &ProductTx<'_>,
    id: &WorkflowRunId,
) -> ProductResult<Option<ProductWorkflowRun>> {
    let Some(stored) = tx.workflow_run(id)? else {
        return Ok(None);
    };
    let mut run = stored.clone();
    run.status = Status::Interrupted;
    if let Some(step) = run.steps.last_mut() {
        step.status = Status::Interrupted;
        step.started_at = 0;
    }
    tx.update_workflow_run(&stored, &run)?;
    Ok(Some(run))
}

/// Records what the attempt at work cost until now, in case the program does not end it.
pub fn note_cost(
    tx: &ProductTx<'_>,
    attempt: (&WorkflowRunId, &WorkflowStepRun),
    cost: u64,
) -> ProductResult<()> {
    let Some(stored) = current(tx, attempt)? else {
        return Ok(());
    };
    let mut run = stored.clone();
    if let Some(step) = run.steps.last_mut()
        && step.is_at_work()
    {
        step.cost = step.cost.max(Some(cost));
    }
    tx.update_workflow_run(&stored, &run)
}

/// Whether the run may be active: an automation has one active run, and a task has one of the
/// built-in workflow.
pub fn is_blocked(tx: &ProductTx<'_>, run: &ProductWorkflowRun) -> ProductResult<bool> {
    let id = run.workflow_id.as_str();
    let is_automation = tx.workflow(id)?.is_some();
    Ok(tx
        .active_workflow_runs(id)?
        .iter()
        .any(|other| other.id != run.id && (is_automation || other.task_id == run.task_id)))
}

/// Marks a step that is next as running. `None` if it is not next any more.
pub fn begin_step(
    tx: &ProductTx<'_>,
    clock: &WorkflowClock<'_>,
    attempt: (&WorkflowRunId, &WorkflowStepRun),
    cost_before: Option<u64>,
) -> ProductResult<Option<ProductWorkflowRun>> {
    let Some(stored) = current(tx, attempt)?.filter(|run| is_last(run, Status::Queued)) else {
        return Ok(None);
    };
    let mut run = stored.clone();
    if let Some(step) = run.steps.last_mut() {
        step.status = Status::Running;
        step.started_at = step.started_at.max(clock.now);
        step.cost_before = cost_before;
        step.turn_id = Some(format!("turn-{}", uuid::Uuid::new_v4()));
    }
    tx.update_workflow_run(&stored, &run)?;
    Ok(Some(run))
}

/// Makes a step next again whose turn could not begin. `None` if it is not at work any more.
pub fn put_back_step(
    tx: &ProductTx<'_>,
    attempt: (&WorkflowRunId, &WorkflowStepRun),
) -> ProductResult<Option<ProductWorkflowRun>> {
    let Some(stored) = current(tx, attempt)?.filter(|run| is_last(run, Status::Running)) else {
        return Ok(None);
    };
    let mut run = stored.clone();
    if let Some(step) = run.steps.last_mut() {
        step.status = Status::Queued;
        step.turn_id = None;
        // What was spent meanwhile was spent by others.
        step.cost_before = None;
        step.cost = None;
    }
    tx.update_workflow_run(&stored, &run)?;
    Ok(Some(run))
}

/// Records how an agent step went and decides how the run goes on. `None` if the result comes too
/// late, because the attempt is not waited for any more.
pub fn finish_step(
    tx: &ProductTx<'_>,
    clock: &WorkflowClock<'_>,
    attempt: (&WorkflowRunId, &WorkflowStepRun),
    result: StepResult,
) -> ProductResult<Option<ProductWorkflowRun>> {
    let is_awaited = |run: &ProductWorkflowRun| {
        is_last(run, Status::Running)
            || run
                .steps
                .last()
                .is_some_and(|step| step.waits_for == Some(StepWait::Answer))
    };
    let Some(stored) = current(tx, attempt)?.filter(is_awaited) else {
        return Ok(None);
    };
    let definition = tx.workflow_definition(&stored)?;
    let step = definition
        .as_ref()
        .and_then(|definition| definition.step(&attempt.1.step_id))
        .cloned();
    let mut run = stored.clone();
    let Some(last) = run.steps.last_mut() else {
        return Ok(None);
    };
    last.agent_session = result.agent_session;
    last.finished_at = result.finished_at;
    last.waits_for = None;
    // The log does not say what a turn cost that the program did not end.
    last.cost = result.cost.max(last.cost);
    last.error = result.error;
    let mut goes_on = false;
    let has_more = definition.as_ref().is_some_and(|it| it.steps.len() > 1);
    let failed = result.outcome == StepOutcome::Failed;
    let (status, waits_for) = match result.outcome {
        StepOutcome::Completed => {
            let asks = match (&definition, &step) {
                (Some(definition), Some(step)) => asks_for_problems(definition, step),
                _ => false,
            };
            last.problems = asks.then(|| problems_in(&result.summary)).flatten();
            if asks && last.problems.is_none() {
                (Status::Waiting, Some(StepWait::UnclearResult))
            } else {
                goes_on = true;
                (Status::Completed, None)
            }
        }
        StepOutcome::WaitsForAnswer => (Status::Waiting, Some(StepWait::Answer)),
        StepOutcome::CostLimit => {
            last.error = last.error.take().or_else(|| limit_reached(&stored));
            (Status::Waiting, Some(StepWait::CostLimit))
        }
        StepOutcome::Failed => (Status::Failed, None),
        StepOutcome::Cancelled => (Status::Cancelled, None),
        StepOutcome::Interrupted => (Status::Interrupted, None),
    };
    last.summary = match last.problems {
        Some(_) => without_conclusion(&result.summary).to_owned(),
        None => result.summary,
    };
    last.status = status;
    last.waits_for = waits_for;
    run.status = match status {
        // The user stopped one step, the others are still to come.
        Status::Cancelled if has_more => Status::Interrupted,
        status => status,
    };
    if goes_on || failed {
        // A run of a version that did not record what it does had one step.
        let fallback = WorkflowDefinition::default();
        let mut walk = Walk {
            tx,
            clock,
            definition: definition.as_ref().unwrap_or(&fallback),
            run,
        };
        if goes_on {
            walk.go_on_after(&attempt.1.step_id)?;
        } else if let (Some(step), Some(mode)) = (&step, result.retry_at_most) {
            walk.retry_by_itself(step, mode);
        }
        run = walk.run;
    }
    tx.update_workflow_run(&stored, &run)?;
    Ok(Some(run))
}

/// Does what the user decided about the last step the user saw.
pub fn decide(
    tx: &ProductTx<'_>,
    clock: &WorkflowClock<'_>,
    attempt: (&WorkflowRunId, &WorkflowStepRun),
    decision: &RunDecision,
) -> ProductResult<ProductWorkflowRun> {
    let stored =
        current(tx, attempt)?.ok_or_else(|| refused("运行已经到了别的步骤，请查看后再决定。"))?;
    let definition = tx.workflow_definition(&stored)?;
    if !run_actions(definition.as_ref(), &stored).contains(&decision.action()) {
        return Err(refused("这一步现在不能这样处理。"));
    }
    if is_task_deleted(tx, &stored)? {
        return Err(refused("任务已删除，这次运行不能继续。"));
    }
    if is_blocked(tx, &stored)? {
        return Err(refused("另一次运行正在进行，请等它结束后再试。"));
    }
    let definition = definition.ok_or_else(no_step)?;
    let step = definition
        .step(&attempt.1.step_id)
        .ok_or_else(no_step)?
        .clone();
    let mut run = stored.clone();
    if is_last_planned(&run) {
        if matches!(decision, RunDecision::Retry) {
            take_current_agent(tx, &mut run, &step)?;
            begin_planned(&mut run, clock);
        } else {
            run.steps.pop();
            run.status = Status::Failed;
        }
        tx.update_workflow_run(&stored, &run)?;
        return Ok(run);
    }
    let last = run.steps.last_mut().ok_or_else(no_step)?;
    let waited_for = last.waits_for.take();
    last.due_at = None;
    last.finished_at = last.finished_at.or(Some(clock.now));
    let mut next = None;
    match decision {
        RunDecision::Approve => last.status = Status::Completed,
        RunDecision::Skip => last.status = Status::Skipped,
        RunDecision::StopRetrying => return Err(no_step()),
        RunDecision::SendBack(comment) => {
            let comment = comment.trim();
            if comment.is_empty() {
                return Err(ProductError::InvalidInput {
                    field: "comment".into(),
                    message: "请写明要修改什么。".into(),
                });
            }
            let WorkflowAction::Confirm(confirm) = &step.action else {
                return Err(no_step());
            };
            last.status = Status::Completed;
            last.comment = Some(comment.into());
            last.goes_to.clone_from(&confirm.send_back_to);
            next = Some((confirm.send_back_to.clone(), Some(comment.to_owned())));
        }
        RunDecision::Retry => match &step.action {
            WorkflowAction::Condition(ConditionStep {
                then: ConditionOutcome::GoBack { step: target, .. },
                ..
            }) => {
                last.status = Status::Completed;
                last.goes_to = Some(target.clone());
                next = Some((Some(target.clone()), last.comment.clone()));
            }
            _ => {
                if waited_for.is_some() {
                    last.status = Status::Failed;
                }
                last.goes_to = Some(step.id.clone());
                next = Some((Some(step.id.clone()), last.comment.clone()));
            }
        },
    }
    let next = match next {
        Some((target, comment)) => {
            let target = target.and_then(|id| definition.step(&id));
            Some((target.ok_or_else(no_step)?, comment))
        }
        None => None,
    };
    if let (RunDecision::Retry, Some((target, _))) = (decision, &next) {
        take_current_agent(tx, &mut run, target)?;
    }
    let mut walk = Walk {
        tx,
        clock,
        definition: &definition,
        run,
    };
    match next {
        Some((target, comment)) => walk.enter(target, comment)?,
        None => walk.go_on_after(&step.id)?,
    }
    tx.update_workflow_run(&stored, &walk.run)?;
    Ok(walk.run)
}

/// The task may have another agent for the step now, for example because the old one was deleted.
fn take_current_agent(
    tx: &ProductTx<'_>,
    run: &mut ProductWorkflowRun,
    step: &WorkflowStep,
) -> ProductResult<()> {
    let (
        WorkflowAction::Agent(AgentStep {
            role: Some(role), ..
        }),
        Some(task),
    ) = (&step.action, &run.task_id)
    else {
        return Ok(());
    };
    match role_agents(&tx.task_assignments(task)?).remove(role) {
        Some(agent) => run.agents.insert(*role, agent),
        None => run.agents.remove(role),
    };
    Ok(())
}

/// Ends a run. Returns the run and whether a turn may be at work for its last step. `None` if it was
/// over.
pub fn cancel_run(
    tx: &ProductTx<'_>,
    clock: &WorkflowClock<'_>,
    id: &WorkflowRunId,
) -> ProductResult<Option<(ProductWorkflowRun, bool)>> {
    let stored = tx.workflow_run(id)?.ok_or_else(|| gone(id))?;
    if run_actions(tx.workflow_definition(&stored)?.as_ref(), &stored).is_empty() {
        return Ok(None);
    }
    let mut run = stored.clone();
    run.status = Status::Cancelled;
    let mut at_work = false;
    if let Some(last) = run.steps.last_mut()
        && matches!(
            last.status,
            Status::Queued | Status::Running | Status::Waiting
        )
    {
        at_work = last.is_at_work();
        last.status = Status::Cancelled;
        last.waits_for = None;
        last.due_at = None;
        last.finished_at = Some(clock.now);
    }
    tx.update_workflow_run(&stored, &run)?;
    Ok(Some((run, at_work)))
}

fn is_task_deleted(tx: &ProductTx<'_>, run: &ProductWorkflowRun) -> ProductResult<bool> {
    Ok(match &run.task_id {
        Some(task) => tx.task(task)?.is_none(),
        None => false,
    })
}

/// Changes what a run that is not over may cost. Applies from its next step or attempt on.
pub fn set_run_cost_limit(
    tx: &ProductTx<'_>,
    id: &WorkflowRunId,
    cents: Option<u64>,
) -> ProductResult<ProductWorkflowRun> {
    let stored = tx.workflow_run(id)?.ok_or_else(|| gone(id))?;
    if run_actions(tx.workflow_definition(&stored)?.as_ref(), &stored).is_empty() {
        return Err(refused("这次运行已经结束。"));
    }
    let mut run = stored.clone();
    run.cost_limit_cents = cents.filter(|cents| *cents > 0);
    tx.update_workflow_run(&stored, &run)?;
    Ok(run)
}

/// Goes on with a run whose waiting is over. `None` if it still waits or waits for the user.
pub fn wake_run(
    tx: &ProductTx<'_>,
    clock: &WorkflowClock<'_>,
    id: &WorkflowRunId,
) -> ProductResult<Option<ProductWorkflowRun>> {
    let Some(stored) = tx.workflow_run(id)? else {
        return Ok(None);
    };
    let Some(last) = stored.steps.last() else {
        return Ok(None);
    };
    let is_due = last.due_at.is_some_and(|due| due <= clock.now);
    let mut run = stored.clone();
    match last.waits_for {
        Some(StepWait::Retry) if is_due => begin_planned(&mut run, clock),
        Some(StepWait::Event) => {
            let definition = tx.workflow_definition(&stored)?.ok_or_else(no_step)?;
            let step = definition.step(&last.step_id).ok_or_else(no_step)?;
            let over = match (&step.action, last.due_at) {
                (WorkflowAction::Wait(WaitStep::Task { event }), None) => {
                    task_wait(tx, &stored, *event, last.started_at)?
                }
                _ => is_due.then_some(Ok(())),
            };
            let Some(over) = over else {
                return Ok(None);
            };
            let mut walk = Walk {
                tx,
                clock,
                definition: &definition,
                run,
            };
            walk.end_waiting(&step.id, over)?;
            run = walk.run;
        }
        _ => return Ok(None),
    }
    tx.update_workflow_run(&stored, &run)?;
    Ok(Some(run))
}

fn is_last_planned(run: &ProductWorkflowRun) -> bool {
    let last = run.steps.last();
    last.is_some_and(|step| step.waits_for == Some(StepWait::Retry))
}

/// Makes the attempt that was planned for later the next one.
fn begin_planned(run: &mut ProductWorkflowRun, clock: &WorkflowClock<'_>) {
    let limit = is_out_of_budget(run).then(|| limit_reached(run));
    let Some(last) = run.steps.last_mut() else {
        return;
    };
    last.due_at = None;
    last.started_at = clock.now;
    match limit {
        // It was lowered meanwhile.
        Some(error) => {
            last.waits_for = Some(StepWait::CostLimit);
            last.error = error;
        }
        None => {
            last.waits_for = None;
            last.status = Status::Queued;
            run.status = Status::Running;
        }
    }
}

/// Whether what a step waits for happened, or why it never will. `None` if it still can.
fn task_wait(
    tx: &ProductTx<'_>,
    run: &ProductWorkflowRun,
    event: TaskEvent,
    since: i64,
) -> ProductResult<Option<Result<(), String>>> {
    let Some(id) = &run.task_id else {
        return Ok(Some(Err("没有可以等待的任务。".into())));
    };
    let Some(task) = tx.task(id)? else {
        return Ok(Some(Err("等待的任务已删除。".into())));
    };
    let holds = match event {
        TaskEvent::Done => task.status == ProductTaskStatus::Done,
        TaskEvent::Ready => readiness(&task, &tx.project_tasks(&task.project_id)?).can_start,
    };
    if holds || tx.task_event_since(id, event, since)? {
        return Ok(Some(Ok(())));
    }
    Ok((task.status == ProductTaskStatus::Cancelled).then(|| Err("等待的任务已取消。".into())))
}

struct Walk<'a> {
    tx: &'a ProductTx<'a>,
    clock: &'a WorkflowClock<'a>,
    definition: &'a WorkflowDefinition,
    run: ProductWorkflowRun,
}

impl<'a> Walk<'a> {
    fn go_on_after(&mut self, step: &str) -> ProductResult<()> {
        let steps = &self.definition.steps;
        let place = steps.iter().position(|other| other.id == step);
        match place.and_then(|place| steps.get(place + 1)) {
            Some(next) => self.enter(next, None),
            None => {
                self.run.status = Status::Completed;
                Ok(())
            }
        }
    }

    fn enter(&mut self, step: &'a WorkflowStep, comment: Option<String>) -> ProductResult<()> {
        let now = self.clock.now;
        let mut attempt = new_attempt(step.id.clone(), self.attempts(&step.id) + 1, now);
        let mut before = self.run.steps.iter().rev();
        let before = before.find(|other| other.step_id == step.id);
        attempt.at_most_mode = before.and_then(|before| before.at_most_mode.clone());
        match &step.action {
            WorkflowAction::Agent(_) => {
                attempt.comment = comment;
                attempt.conversation_id = self
                    .run
                    .steps
                    .iter()
                    .rev()
                    .filter(|other| other.step_id == step.id)
                    .find_map(|other| other.conversation_id.clone());
                if is_out_of_budget(&self.run) {
                    attempt.waits_for = Some(StepWait::CostLimit);
                    attempt.error = limit_reached(&self.run);
                } else {
                    attempt.status = Status::Queued;
                    if attempt.conversation_id.is_none() {
                        let id = format!("conv-{}", uuid::Uuid::new_v4());
                        attempt.conversation_id = Some(ConversationId::new(id)?);
                    }
                }
            }
            WorkflowAction::Confirm(confirm) => {
                attempt.waits_for = Some(StepWait::Confirmation);
                let question = confirm.question.trim();
                attempt.summary = match open_problems(self.definition, &self.run, step) {
                    Some(problems) => format!("{problems}{question}"),
                    None => question.into(),
                };
            }
            WorkflowAction::Wait(wait) => {
                attempt.waits_for = Some(StepWait::Event);
                match wait {
                    WaitStep::Elapsed { minutes } => {
                        attempt.due_at = Some(now + i64::from(*minutes) * 60_000);
                    }
                    WaitStep::TimeOfDay { time, timezone } => {
                        attempt.due_at = minute_of_day(time).and_then(|minute| {
                            (self.clock.next_minute_of_day)(minute, timezone.as_deref())
                        });
                    }
                    WaitStep::Task { event } => {
                        if let Some(over) = task_wait(self.tx, &self.run, *event, now)? {
                            self.run.steps.push(attempt);
                            return self.end_waiting(&step.id, over);
                        }
                    }
                }
                if attempt.due_at.is_none() && !matches!(wait, WaitStep::Task { .. }) {
                    self.run.steps.push(attempt);
                    return self.end_waiting(&step.id, Err("无法确定要等到什么时候。".into()));
                }
            }
            WorkflowAction::Condition(condition) => {
                return self.decide_condition(condition, attempt);
            }
        }
        if attempt.waits_for.is_some() {
            attempt.status = Status::Waiting;
        }
        self.run.status = match attempt.status {
            Status::Queued => Status::Running,
            status => status,
        };
        self.run.steps.push(attempt);
        Ok(())
    }

    fn decide_condition(
        &mut self,
        condition: &'a ConditionStep,
        mut attempt: WorkflowStepRun,
    ) -> ProductResult<()> {
        let id = attempt.step_id.clone();
        attempt.finished_at = Some(self.clock.now);
        let (holds, why) = match &condition.when {
            StepCondition::Result { step, problems } => {
                let last = self.run.steps.iter().rev().find(|one| one.step_id == *step);
                let found = last.and_then(|last| last.problems);
                let why = last.map(|last| last.summary.clone());
                (found == Some(*problems), why)
            }
            StepCondition::TaskStatus { status } => {
                let task = match &self.run.task_id {
                    Some(id) => self.tx.task(id)?,
                    None => None,
                };
                (task.is_some_and(|task| task.status == *status), None)
            }
        };
        if !holds {
            self.run.steps.push(attempt);
            return self.go_on_after(&id);
        }
        match &condition.then {
            ConditionOutcome::End => {
                self.run.steps.push(attempt);
                self.run.status = Status::Completed;
                Ok(())
            }
            ConditionOutcome::GoBack { step, times } => {
                attempt.comment = why.filter(|why| !why.trim().is_empty());
                if self.times_back(&id, *times) >= *times {
                    attempt.status = Status::Waiting;
                    attempt.waits_for = Some(StepWait::TooManyRounds);
                    attempt.finished_at = None;
                    self.run.status = Status::Waiting;
                    self.run.steps.push(attempt);
                    return Ok(());
                }
                attempt.goes_to = Some(step.clone());
                let comment = attempt.comment.clone();
                self.run.steps.push(attempt);
                self.enter(self.definition.step(step).ok_or_else(no_step)?, comment)
            }
        }
    }

    /// How often a condition went back by itself since the user last had something done again.
    fn times_back(&self, condition: &str, most: u32) -> u32 {
        let mut count = 0;
        for one in &self.run.steps {
            let is_by_user = match self.definition.step(&one.step_id).map(|step| &step.action) {
                Some(WorkflowAction::Condition(_)) => {
                    let counts = one.step_id == condition && one.goes_to.is_some();
                    count += u32::from(counts);
                    // It went back once more only because the user wanted it.
                    counts && count > most
                }
                _ => one.goes_to.is_some(),
            };
            if is_by_user {
                count = 0;
            }
        }
        count
    }

    /// `over` says why the step failed if what it waited for cannot happen any more.
    fn end_waiting(&mut self, step: &str, over: Result<(), String>) -> ProductResult<()> {
        if let Some(last) = self.run.steps.last_mut() {
            last.waits_for = None;
            last.due_at = None;
            last.finished_at = Some(self.clock.now);
            last.status = Status::Completed;
            if let Err(error) = over {
                last.status = Status::Failed;
                last.error = Some(error);
                self.run.status = Status::Failed;
                return Ok(());
            }
        }
        self.go_on_after(step)
    }

    /// Plans another attempt at a step that failed, if the user wanted that.
    fn retry_by_itself(&mut self, step: &'a WorkflowStep, at_most_mode: String) {
        let WorkflowAction::Agent(agent) = &step.action else {
            return;
        };
        let Some(retry) = agent.retry.filter(|_| !is_out_of_budget(&self.run)) else {
            return;
        };
        if retries_left(&self.run, &step.id, retry) == 0 {
            return;
        }
        let Some(last) = self.run.steps.last() else {
            return;
        };
        let next = WorkflowStepRun {
            attempt: last.attempt + 1,
            status: Status::Waiting,
            waits_for: Some(StepWait::Retry),
            at_most_mode: Some(at_most_mode),
            due_at: Some(self.clock.now + i64::from(retry.after_secs) * 1_000),
            agent_session: None,
            turn_id: None,
            started_at: self.clock.now,
            finished_at: None,
            summary: String::new(),
            error: None,
            cost_before: None,
            cost: None,
            ..last.clone()
        };
        self.run.steps.push(next);
        self.run.status = Status::Waiting;
    }

    fn attempts(&self, step: &str) -> u32 {
        let of_step = self.run.steps.iter().filter(|one| one.step_id == step);
        of_step.map(|one| one.attempt).max().unwrap_or_default()
    }
}

fn new_attempt(step_id: String, attempt: u32, now: i64) -> WorkflowStepRun {
    WorkflowStepRun {
        step_id,
        attempt,
        status: Status::Completed,
        waits_for: None,
        due_at: None,
        conversation_id: None,
        agent_session: None,
        turn_id: None,
        at_most_mode: None,
        started_at: now,
        finished_at: None,
        summary: String::new(),
        error: None,
        problems: None,
        comment: None,
        goes_to: None,
        cost_before: None,
        cost: None,
    }
}

/// The run if `attempt` is still its last step.
fn current(
    tx: &ProductTx<'_>,
    (id, step): (&WorkflowRunId, &WorkflowStepRun),
) -> ProductResult<Option<ProductWorkflowRun>> {
    let is_same = |run: &ProductWorkflowRun| {
        run.steps
            .last()
            .is_some_and(|last| (&last.step_id, last.attempt) == (&step.step_id, step.attempt))
    };
    Ok(tx.workflow_run(id)?.filter(is_same))
}

fn is_last(run: &ProductWorkflowRun, status: Status) -> bool {
    run.steps.last().is_some_and(|step| step.status == status)
}

fn refused(message: &str) -> ProductError {
    ProductError::InvalidState {
        message: message.into(),
    }
}

fn no_step() -> ProductError {
    refused("这次运行的步骤没有记录，不能继续。")
}

fn gone(id: &WorkflowRunId) -> ProductError {
    ProductError::NotFound {
        entity: "workflow_run".into(),
        id: id.as_str().into(),
    }
}
