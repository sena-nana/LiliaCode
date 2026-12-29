//! What hosts do with the runs of workflows, and what they show of them.

use std::collections::{BTreeMap, HashMap, HashSet};

use lilia_contracts::{
    ConversationId, ProductError, ProductResult, ProductRole, ProductWorkflowRun,
    ProductWorkflowRunStatus as Status, ProjectId, StepRetry, StepWait, TaskId, WorkflowAction,
    WorkflowDefinition, WorkflowRunId, WorkflowStepRun,
};
use lilia_product::workflow::{self, RunAction, RunDecision, TEMPLATE_ID};
use lilia_product::{
    Attention, AttentionReason, AttentionSubject, RunFailure, TaskName, visible_line,
};
use lilia_storage::SqliteProductStore;

use crate::automation_service::{StepAgent as _, conversation_of};
use crate::project_overview::{attention_line, has_unpriced_usage};
use crate::runtime::{LiliaHarnessRuntime, LiliaTurnExecutor};
use crate::{AgentProblem, AutomationSpec, HarnessError};

/// A run as a list or a page of its own shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunView {
    pub id: WorkflowRunId,
    /// `None` for the built-in workflow.
    pub automation_id: Option<String>,
    pub name: String,
    pub project_id: Option<ProjectId>,
    pub task: Option<TaskName>,
    /// It was started for a task that is not there any more. It can only be ended.
    pub is_task_deleted: bool,
    pub status: Status,
    /// Unix epoch milliseconds, as every time here.
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// Every step in its order, also those that were not reached.
    pub steps: Vec<StepView>,
    pub spent_usd: f64,
    /// `spent_usd` leaves out what a model without a known price used.
    pub has_unpriced: bool,
    pub cost_limit_cents: Option<u64>,
    /// What the user can do now.
    pub actions: Vec<RunAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StepKind {
    Agent,
    Condition,
    Confirm,
    Wait,
}

/// A step of a run with its last attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct StepView {
    pub step_id: String,
    pub name: String,
    pub kind: StepKind,
    pub role: Option<ProductRole>,
    /// The name of the agent, `None` for the default one.
    pub agent: Option<String>,
    /// `None` if the run did not come here yet, or went back to an earlier step since.
    pub attempt: Option<AttemptView>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttemptView {
    /// What [`LiliaTurnExecutor::decide_run`] takes.
    pub number: u32,
    pub status: Status,
    pub waits_for: Option<StepWait>,
    pub due_at: Option<i64>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// Whether the agent found problems, if it had to say so.
    pub problems: Option<bool>,
    /// The first line of what the step says.
    pub result: String,
    /// All of it.
    pub summary: String,
    pub error: Option<String>,
    /// What the attempt was to change, or what the user wrote when sending the result back.
    pub comment: Option<String>,
    /// `None` if there is no conversation, or no longer.
    pub conversation_id: Option<ConversationId>,
    /// If it waits to begin by itself after one that failed.
    pub planned_retry: Option<PlannedRetry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedRetry {
    /// Why the attempt before failed, in words for the user.
    pub failure: Option<String>,
    /// How many more can follow by themselves after this one.
    pub more: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AutomationView {
    pub spec: AutomationSpec,
    pub steps: usize,
    pub last_run: Option<RunView>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectAutomations {
    /// The runs that go on, wait or need the user, the one started last first.
    pub active: Vec<RunView>,
    /// Those of the project and those of no project.
    pub automations: Vec<AutomationView>,
}

impl LiliaTurnExecutor {
    /// Starts 实现、审查、测试 for a task. Returns at once; [`Self::execute_run`] does the work.
    pub fn start_task_flow(
        &self,
        task: &TaskId,
        cost_limit_cents: Option<u64>,
    ) -> Result<ProductWorkflowRun, HarnessError> {
        self.automations()
            .start_template(task, cost_limit_cents, self)
    }

    /// Executes a run until it ends or waits. Does nothing if another thread does already.
    pub fn execute_run(
        &self,
        run: &WorkflowRunId,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        self.automations().execute_run(run, self)
    }

    /// Records what the user decided about the attempt that was shown. Returns at once;
    /// [`Self::execute_run`] goes on with the run.
    pub fn decide_run(
        &self,
        run: &WorkflowRunId,
        step: &str,
        attempt: u32,
        decision: &RunDecision,
    ) -> Result<ProductWorkflowRun, HarnessError> {
        self.automations()
            .decide_run(run, (step, attempt), decision, self)
    }

    /// Ends a run and the turn that is at work for it.
    pub fn cancel_run(
        &self,
        run: &WorkflowRunId,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        self.automations().cancel_run(run, self)
    }

    /// Changes what a run may cost over all its steps and attempts. A run that waits because of the
    /// limit goes on with [`RunDecision::Retry`].
    pub fn set_run_cost_limit(
        &self,
        run: &WorkflowRunId,
        cents: Option<u64>,
    ) -> Result<ProductWorkflowRun, HarnessError> {
        self.automations().set_run_cost_limit(run, cents)
    }

    /// The agent of each role of a task and why it cannot work, if so. A role without an entry has
    /// the default agent.
    pub fn task_agents(
        &self,
        task: &TaskId,
    ) -> Result<BTreeMap<ProductRole, (String, Option<AgentProblem>)>, HarnessError> {
        let agents = self.product_service.task_agents(task)?;
        Ok(agents
            .into_iter()
            .map(|(role, agent)| {
                let problem = self.problem_with(Some(&agent));
                (role, (agent, problem))
            })
            .collect())
    }
}

impl LiliaTurnExecutor {
    /// Those of the agents called `names` that cannot work, and why.
    pub fn agent_problems(
        &self,
        names: impl IntoIterator<Item = String>,
    ) -> BTreeMap<String, AgentProblem> {
        let names: HashSet<String> = names.into_iter().collect();
        let problem = |name: String| Some((self.problem_with(Some(&name))?, name));
        let problems = names.into_iter().filter_map(problem);
        problems.map(|(problem, name)| (name, problem)).collect()
    }
}

impl LiliaHarnessRuntime {
    /// Not for the UI thread, like all views of runs: reads the sessions of its conversations.
    pub fn run_view(&self, run: &WorkflowRunId) -> Result<Option<RunView>, HarnessError> {
        let store = self.product_store();
        match store.get_workflow_run(run)? {
            Some(run) => Ok(Some(self.view_of(&run)?)),
            None => Ok(None),
        }
    }

    /// The runs of a task, the one started last first.
    pub fn task_runs(&self, task: &TaskId) -> Result<Vec<RunView>, HarnessError> {
        let store = self.product_store();
        let runs = store.list_task_runs(task)?;
        let views = runs.iter().map(|run| self.view_of(run));
        Ok(views.collect::<ProductResult<_>>()?)
    }

    pub fn project_automations(
        &self,
        project: &ProjectId,
    ) -> Result<ProjectAutomations, HarnessError> {
        let store = self.product_store();
        let runs = store.list_workflow_runs(None)?;
        let is_shown = |other: Option<&str>| other.is_none_or(|other| other == project.as_str());
        let mut automations = Vec::new();
        for spec in self.list_automations()? {
            if !is_shown(spec.project_id.as_deref()) {
                continue;
            }
            let last_run = runs.iter().find(|run| run.workflow_id.as_str() == spec.id);
            automations.push(AutomationView {
                steps: spec.steps.len().max(1),
                last_run: last_run.map(|run| self.view_of(run)).transpose()?,
                spec,
            });
        }
        let cut_off = self.automation_service().cut_off_runs();
        let active = open_runs(store, &cut_off, project, &runs)?;
        let active = active.into_iter().map(|run| self.view_of(run));
        Ok(ProjectAutomations {
            active: active.collect::<ProductResult<_>>()?,
            automations,
        })
    }

    /// Which of `runs`, that are all in the order of the store, go on, wait or need the user in
    /// `project`. Reads no sessions.
    pub fn open_runs(
        &self,
        project: &ProjectId,
        runs: &[ProductWorkflowRun],
    ) -> Result<Vec<WorkflowRunId>, HarnessError> {
        let cut_off = self.automation_service().cut_off_runs();
        let open = open_runs(self.product_store(), &cut_off, project, runs)?;
        Ok(open.into_iter().map(|run| run.id.clone()).collect())
    }
}

fn open_runs<'a>(
    store: &SqliteProductStore,
    cut_off: &HashSet<WorkflowRunId>,
    project: &ProjectId,
    runs: &'a [ProductWorkflowRun],
) -> ProductResult<Vec<&'a ProductWorkflowRun>> {
    let mut open = Vec::new();
    for run in latest_runs(runs) {
        let of_project = project_of(store, run).is_none_or(|other| other == *project);
        if of_project && is_open(store, cut_off, run)? {
            open.push(run);
        }
    }
    Ok(open)
}

impl LiliaHarnessRuntime {
    /// The runs of a project that do not go on without the user, and the conversations whose failure
    /// they already say. Runs of no project are where their conversation is.
    pub(crate) fn runs_needing_user(
        &self,
        project: &ProjectId,
    ) -> ProductResult<(Vec<Attention>, HashSet<ConversationId>)> {
        let store = self.product_store();
        let cut_off = self.automation_service().cut_off_runs();
        let runs = store.list_workflow_runs(None)?;
        let (mut attention, mut said) = (Vec::new(), HashSet::new());
        for run in open_runs(store, &cut_off, project, &runs)? {
            let Some(last) = run.steps.last() else {
                continue;
            };
            let reason = match (run.status, last.waits_for) {
                (Status::Waiting, Some(StepWait::Confirmation)) => {
                    AttentionReason::Confirmation(attention_line(&last.summary))
                }
                (Status::Waiting, Some(StepWait::UnclearResult)) => AttentionReason::UnclearResult,
                (Status::Waiting, Some(StepWait::TooManyRounds)) => {
                    AttentionReason::TooManyRounds(last.comment.as_deref().map(attention_line))
                }
                (Status::Waiting, Some(StepWait::CostLimit)) => AttentionReason::LimitReached,
                (Status::Failed, _) => {
                    AttentionReason::Failed(last.error.as_deref().map(|error| RunFailure {
                        code: String::new(),
                        message: attention_line(error),
                    }))
                }
                (Status::Interrupted, _) => AttentionReason::Interrupted,
                (Status::Waiting, Some(StepWait::Retry)) => {
                    // Its conversation failed, but nobody has to do anything about that yet.
                    said.extend(last.conversation_id.clone());
                    continue;
                }
                // The conversation says what the agent asks.
                _ => continue,
            };
            if let Some(conversation) = &last.conversation_id {
                said.insert(conversation.clone());
            }
            let task = match &run.task_id {
                Some(id) => store.get_task(id).ok(),
                None => None,
            };
            attention.push(Attention {
                subject: AttentionSubject::Run(run.id.clone()),
                title: match task {
                    Some(task) => format!("{}：{}", run.name, visible_line(&task.title)),
                    None => run.name.clone(),
                },
                reason,
                since: Some(last.finished_at.unwrap_or(last.started_at)),
            });
        }
        Ok((attention, said))
    }
}

/// Without the runs after which the same was started again for the same task.
fn latest_runs(runs: &[ProductWorkflowRun]) -> impl Iterator<Item = &ProductWorkflowRun> {
    let mut seen = HashSet::new();
    runs.iter().filter(move |run| {
        let is_latest = seen.insert((&run.workflow_id, &run.task_id));
        is_latest || matches!(run.status, Status::Running | Status::Waiting)
    })
}

/// The project of a run, or else that of the conversation it is in.
fn project_of(store: &SqliteProductStore, run: &ProductWorkflowRun) -> Option<ProjectId> {
    run.project_id.clone().or_else(|| {
        let conversation = conversation_of(run)?;
        Some(store.get_conversation(conversation).ok()?.project_id)
    })
}

/// Whether the run goes on, waits or needs the user. A single step that failed is over if its
/// conversation says so. That one was `cut_off` is news until the next start.
fn is_open(
    store: &SqliteProductStore,
    cut_off: &HashSet<WorkflowRunId>,
    run: &ProductWorkflowRun,
) -> ProductResult<bool> {
    Ok(match run.status {
        Status::Queued | Status::Running | Status::Waiting => true,
        Status::Interrupted | Status::Failed => {
            let has_conversation = conversation_of(run).is_some();
            (run.status == Status::Interrupted && cut_off.contains(&run.id))
                || store
                    .get_workflow_definition(run)?
                    .is_some_and(|definition| {
                        definition.steps.len() > 1
                            || run.status == Status::Failed && !has_conversation
                    })
        }
        Status::Completed | Status::Cancelled | Status::Skipped => false,
    })
}

impl LiliaHarnessRuntime {
    fn view_of(&self, run: &ProductWorkflowRun) -> ProductResult<RunView> {
        let store = self.product_store();
        let definition = store.get_workflow_definition(run)?;
        let task = run.task_id.as_ref().map(|id| store.get_task(id));
        let is_task_deleted = matches!(task, Some(Err(ProductError::NotFound { .. })));
        let task = task.and_then(Result::ok).map(|task| TaskName {
            title: visible_line(&task.title),
            id: task.id,
        });
        let is_over = !matches!(
            run.status,
            Status::Queued | Status::Running | Status::Waiting
        );
        let mut actions = workflow::run_actions(definition.as_ref(), run);
        actions.retain(|action| !is_task_deleted || *action == RunAction::End);
        let is_template = run.workflow_id.as_str() == TEMPLATE_ID;
        Ok(RunView {
            id: run.id.clone(),
            automation_id: (!is_template).then(|| run.workflow_id.as_str().to_owned()),
            name: run.name.clone(),
            project_id: run.project_id.clone(),
            task,
            is_task_deleted,
            status: run.status,
            started_at: run.steps.first().map_or(0, |step| step.started_at),
            finished_at: run
                .steps
                .last()
                .filter(|_| is_over)
                .and_then(|step| step.finished_at),
            steps: definition
                .as_ref()
                .map(|definition| steps_of(store, definition, run))
                .unwrap_or_default(),
            spent_usd: self.run_cost(run) as f64 / 1e6,
            has_unpriced: self.has_unpriced(run),
            cost_limit_cents: run.cost_limit_cents,
            actions,
        })
    }

    fn has_unpriced(&self, run: &ProductWorkflowRun) -> bool {
        let conversations: HashSet<_> = run
            .steps
            .iter()
            .filter_map(|step| step.conversation_id.as_ref())
            .collect();
        conversations.into_iter().any(|id| {
            let is_of_run = |at: i64| {
                let mut steps = run.steps.iter();
                steps.any(|step| {
                    step.conversation_id.as_ref() == Some(id)
                        && step.started_at <= at
                        && step.finished_at.is_none_or(|end| at <= end)
                })
            };
            has_unpriced_usage(&self.shared_engine(), id, is_of_run).unwrap_or(false)
        })
    }

    /// What the run cost until now, with what its step at work cost already.
    fn run_cost(&self, run: &ProductWorkflowRun) -> u64 {
        let recorded = workflow::run_cost(run);
        let at_work = run.steps.last().filter(|step| {
            step.status == Status::Running || step.waits_for == Some(StepWait::Answer)
        });
        let Some(step) = at_work else {
            return recorded;
        };
        let now = step.conversation_id.as_ref().and_then(|id| {
            let spent = self.shared_engine().conversation_cost_usd(id.as_str())?;
            Some(((spent * 1e6).round() as u64).saturating_sub(step.cost_before?))
        });
        let known = step.cost.unwrap_or(0);
        recorded - known + now.unwrap_or(0).max(known)
    }
}

fn steps_of(
    store: &SqliteProductStore,
    definition: &WorkflowDefinition,
    run: &ProductWorkflowRun,
) -> Vec<StepView> {
    let place = |id: &str| definition.steps.iter().position(|step| step.id == id);
    let mut current: HashMap<usize, &WorkflowStepRun> = HashMap::new();
    for attempt in &run.steps {
        if let Some(at) = place(&attempt.step_id) {
            // What came after a step that is done again is not valid any more.
            current.retain(|other, _| *other < at);
            current.insert(at, attempt);
        }
    }
    let views = definition.steps.iter().enumerate().map(|(at, step)| {
        let (kind, agent) = match &step.action {
            WorkflowAction::Agent(agent) => (StepKind::Agent, Some(agent)),
            WorkflowAction::Condition(_) => (StepKind::Condition, None),
            WorkflowAction::Confirm(_) => (StepKind::Confirm, None),
            WorkflowAction::Wait(_) => (StepKind::Wait, None),
        };
        let who = agent.and_then(|agent| run.agent_of(&step.id, agent));
        StepView {
            step_id: step.id.clone(),
            name: visible_line(&workflow::name_of(definition, step)),
            kind,
            role: agent.and_then(|agent| agent.role),
            agent: who.map(str::to_owned),
            attempt: current.get(&at).map(|attempt| AttemptView {
                planned_retry: (attempt.waits_for == Some(StepWait::Retry))
                    .then(|| planned_retry(run, attempt, agent?.retry))
                    .flatten(),
                ..attempt_of(store, attempt)
            }),
        }
    });
    views.collect()
}

fn planned_retry(
    run: &ProductWorkflowRun,
    planned: &WorkflowStepRun,
    retry: Option<StepRetry>,
) -> Option<PlannedRetry> {
    let before = run.steps.iter().rev().nth(1);
    Some(PlannedRetry {
        failure: before.and_then(|failed| failed.error.clone()),
        more: workflow::retries_left(run, &planned.step_id, retry?),
    })
}

fn attempt_of(store: &SqliteProductStore, attempt: &WorkflowStepRun) -> AttemptView {
    let exists = |id: &&ConversationId| store.get_conversation(id).is_ok();
    AttemptView {
        number: attempt.attempt,
        status: attempt.status,
        waits_for: attempt.waits_for,
        due_at: attempt.due_at,
        started_at: attempt.started_at,
        finished_at: attempt.finished_at,
        problems: attempt.problems,
        result: attention_line(attempt.summary.trim().lines().next().unwrap_or_default()),
        summary: attempt.summary.clone(),
        error: attempt.error.clone(),
        comment: attempt.comment.clone(),
        conversation_id: attempt.conversation_id.as_ref().filter(exists).cloned(),
        planned_retry: None,
    }
}
