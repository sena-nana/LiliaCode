use std::collections::{BTreeMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    AgentStep, ConversationId, ProductEntity, ProductEntityKind, ProductError, ProductResult,
    ProductRole, ProductTask, ProductTaskStatus, ProductWorkflow, ProductWorkflowRun,
    ProductWorkflowRunStatus, ProductWorkflowStatus, ProjectId, StepWait, TaskEvent, TaskId,
    WorkflowAction, WorkflowDefinition, WorkflowId, WorkflowRunId, WorkflowStep, WorkflowStepRun,
};
use lilia_product::workflow::{self, RunDecision, StepOutcome, StepResult, WorkflowClock};
use lilia_product::{readiness, role_agents};
use lilia_storage::{ProductRepository as _, ProductTx, SqliteProductStore, WorkflowTrigger};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::HarnessError;
use crate::automation_agent::{AgentProblem, failed, failure_of};
use crate::conversation_stops::StopMark;
use crate::permission_mode::LiliaPermissionMode;
use crate::run_state::ConversationRunStates;

/// The only step of an automation. Runs of older versions were recorded with the same name.
const AGENT_STEP: &str = "agent";
const MICRO_USD_PER_CENT: u64 = 10_000;
const INTERRUPTED: &str =
    "运行中断，没有完成。可以查看会话了解进度，或点击「立即运行」再运行一次。";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationSpec {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub interval_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<LiliaPermissionMode>,
    /// Most one run may spend, in US cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_limit_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "task_id")]
    pub conversation_id: Option<String>,
    /// What it does. Without steps the agent gets `prompt`, always in the same conversation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<WorkflowStep>,
    /// Runs once at this time instead of again and again, and is switched off then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub once_at_ms: Option<u64>,
    /// Runs when this happens to a task of its project instead of at a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_event: Option<TaskEvent>,
    /// Does not make up for a time at which the program was closed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_missed: bool,
    pub enabled: bool,
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveAutomationInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub prompt: String,
    pub interval_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<LiliaPermissionMode>,
    /// Most one run may spend, in US cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_limit_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "task_id")]
    pub conversation_id: Option<String>,
    /// What it does. Without steps the agent gets `prompt`, always in the same conversation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<WorkflowStep>,
    /// Runs once at this time instead of again and again, and is switched off then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub once_at_ms: Option<u64>,
    /// Runs when this happens to a task of its project instead of at a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_event: Option<TaskEvent>,
    /// Does not make up for a time at which the program was closed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_missed: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl SaveAutomationInput {
    pub fn with_cron_expr(mut self, cron_expr: impl Into<String>) -> Self {
        self.cron_expr = Some(cron_expr.into());
        self
    }

    pub fn with_permission_mode(mut self, mode: LiliaPermissionMode) -> Self {
        self.permission_mode = Some(mode);
        self
    }
}

/// Explicit automation run status distinguishing `WaitingApproval` from `Failed`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationRunStatus {
    #[default]
    Queued,
    Running,
    WaitingApproval,
    Completed,
    Cancelled,
    Failed,
    Interrupted,
    Skipped,
}

impl AutomationRunStatus {
    pub const fn from_product_status(status: ProductWorkflowRunStatus) -> Self {
        match status {
            ProductWorkflowRunStatus::Queued => Self::Queued,
            ProductWorkflowRunStatus::Running => Self::Running,
            ProductWorkflowRunStatus::Waiting => Self::WaitingApproval,
            ProductWorkflowRunStatus::Completed => Self::Completed,
            ProductWorkflowRunStatus::Cancelled => Self::Cancelled,
            ProductWorkflowRunStatus::Failed => Self::Failed,
            ProductWorkflowRunStatus::Interrupted => Self::Interrupted,
            ProductWorkflowRunStatus::Skipped => Self::Skipped,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationRunRecord {
    pub run_id: String,
    pub automation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "task_id")]
    pub conversation_id: Option<String>,
    pub status: ProductWorkflowRunStatus,
    #[serde(default)]
    pub run_status: AutomationRunStatus,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl AutomationRunRecord {
    pub const fn is_waiting_approval(&self) -> bool {
        matches!(self.run_status, AutomationRunStatus::WaitingApproval)
            || matches!(self.status, ProductWorkflowRunStatus::Waiting)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct WorkflowDefinitionPayload {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    interval_secs: u64,
    #[serde(default)]
    interval_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission_mode: Option<LiliaPermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost_limit_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "task_id")]
    conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    steps: Vec<WorkflowStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    once_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on_event: Option<TaskEvent>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skip_missed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_run_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_run_at_ms: Option<u64>,
}

/// An agent step to be executed.
pub struct StepWork<'a> {
    pub run: &'a ProductWorkflowRun,
    pub step: &'a AgentStep,
    /// The name of the agent, `None` for the default one.
    pub agent: Option<&'a str>,
    /// Where it takes place. It is created if it does not exist.
    pub conversation: &'a ConversationId,
    /// Whether every run of the automation uses that conversation, and the user too.
    pub shares_conversation: bool,
    pub title: &'a str,
    pub prompt: &'a str,
    /// The turn it takes place in, chosen beforehand.
    pub turn_id: &'a str,
    /// What the attempt may cost, in millionths of a US dollar.
    pub cost_limit: Option<u64>,
    /// Later stops of the conversation end it.
    pub since: StopMark,
}

/// The ids of turns, each with what it was asked.
pub(crate) type Turns = Result<Option<Vec<(String, String)>>, HarnessError>;

/// Executes the agent steps of workflows.
pub trait StepAgent {
    /// The stops of the user until now, which do not concern a step that begins afterwards.
    fn stops_until_now(&self) -> StopMark;

    /// What the steps of a run may do that have no mode of their own. `conversation` is where it
    /// takes place if the user chose that.
    fn permission_ceiling(&self, conversation: Option<&ConversationId>) -> LiliaPermissionMode;

    /// The mode that the agent of this name has itself.
    fn mode_of_agent(&self, agent: &str) -> Option<LiliaPermissionMode>;

    /// Why the agent of this name, or the default one, cannot work.
    fn problem_with(&self, agent: Option<&str>) -> Option<AgentProblem>;

    /// What the conversation cost until now, in millionths of a US dollar.
    fn spent(&self, conversation: &ConversationId) -> Option<u64>;

    /// `cost` and `finished_at` of the result are not needed.
    fn run(&self, work: &StepWork<'_>) -> Result<StepResult, HarnessError>;

    /// Fails as long as the database does not give the log of a conversation that it did not give
    /// when the program started. The log says nothing reliable about a step until then.
    fn recover(&self, conversation: &ConversationId) -> Result<(), HarnessError>;

    fn waits_for_user(&self, conversation: &ConversationId) -> bool;

    fn is_busy(&self, conversation: &ConversationId) -> bool;

    /// The turns that started in the conversation since `at`, each with what it was asked. `None`
    /// if its log is gone.
    fn turns_since(&self, conversation: &ConversationId, at: i64) -> Turns;

    /// How the turn of `step` ended, or that it waits for the user, and when. `None` if
    /// it did not start or was cut off.
    fn logged_result(&self, step: &WorkflowStepRun) -> Result<Option<StepResult>, HarnessError>;

    /// Stops the turn that `step` wanted, also if it did not begin yet, but no other one.
    fn end_turn(&self, step: &WorkflowStepRun) -> Result<(), HarnessError>;
}

/// Why a run starts.
enum Occasion {
    /// The user wants it.
    Now,
    Due,
    Event,
}

type Listener = Arc<dyn Fn() + Send + Sync>;
type Reporter = Arc<dyn Fn(AutomationRunRecord) + Send + Sync>;

/// Automations, their schedule and the runs of workflows. What a run does next is decided and
/// recorded before it happens.
#[derive(Clone)]
pub struct AutomationService {
    product_store: Arc<SqliteProductStore>,
    listener: Arc<Mutex<Option<Listener>>>,
    reporter: Arc<Mutex<Option<Reporter>>>,
    /// How steps ended that could not be written yet.
    unwritten: Arc<Mutex<Vec<Unwritten>>>,
    /// Until when what failed is not tried again, unless something else is to be done.
    rests_until: Arc<AtomicU64>,
    /// The runs that the exit before this start cut off.
    cut_off: Arc<Mutex<Vec<CutOff>>>,
    /// The runs that wait until the log of their conversation can be read.
    missed: Arc<Mutex<Vec<MissedStep>>>,
    at_work: Arc<(Mutex<Vec<WorkingRun>>, Condvar)>,
    is_closed: Arc<AtomicBool>,
    run_states: Arc<OnceLock<Weak<ConversationRunStates>>>,
}

/// A run that the exit before this start cut off.
#[derive(Clone)]
struct CutOff {
    run: WorkflowRunId,
    conversation: Option<ConversationId>,
    /// The user has to decide about the others.
    is_single_step: bool,
}

/// The step that a run was at when the program started, and whose log could not be read.
#[derive(Clone)]
struct MissedStep {
    run: WorkflowRunId,
    step: String,
    attempt: u32,
    conversation: ConversationId,
}

impl MissedStep {
    fn is(&self, step: &WorkflowStepRun) -> bool {
        self.step == step.step_id && self.attempt == step.attempt
    }
}

/// A run that a thread executes.
struct WorkingRun {
    token: Uuid,
    run: WorkflowRunId,
    conversation: Option<ConversationId>,
    by: StartedBy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartedBy {
    User,
    /// Only [`MOST_SCHEDULED`] of them are at work at the same time.
    Schedule,
}

const MOST_SCHEDULED: usize = 3;

/// Keeps a run in [`AutomationService::at_work`].
struct AtWork {
    service: AutomationService,
    token: Uuid,
}

impl CutOff {
    fn is_seen_in(&self, conversation: &ConversationId) -> bool {
        self.is_single_step && self.conversation.as_ref() == Some(conversation)
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        let (runs, left) = &*self.service.at_work;
        lock(runs).retain(|one| one.token != self.token);
        left.notify_all();
        self.service.tell();
    }
}

/// A run the schedule goes on with. One that has no step to execute needs no place.
type Scheduled = (ProductWorkflowRun, Option<AtWork>);

type Unwritten = (WorkflowRunId, WorkflowStepRun, StepResult);

const REST_AFTER_FAILURE_MS: u64 = 30_000;
const CONVERSATION_IS_TAKEN: &str = "它所用的会话正在进行或等待处理，请等它结束后再试。";
const UNREADABLE: &str = "无法读取这个自动化的设置，请重新填写并保存。";

impl AutomationService {
    pub fn new(product_store: Arc<SqliteProductStore>) -> Self {
        Self {
            product_store,
            listener: Arc::default(),
            reporter: Arc::default(),
            unwritten: Arc::default(),
            rests_until: Arc::default(),
            cut_off: Arc::default(),
            missed: Arc::default(),
            at_work: Arc::default(),
            is_closed: Arc::default(),
            run_states: Arc::default(),
        }
    }

    /// From now on no run starts in a conversation that is busy.
    pub(crate) fn watch_conversations(&self, states: &Arc<ConversationRunStates>) {
        let _ = self.run_states.set(Arc::downgrade(states));
    }

    /// Whether the conversation is busy, or another run than `except` has to end there first.
    fn is_taken(
        &self,
        conversation: &ConversationId,
        except: Option<&WorkflowRunId>,
    ) -> Result<bool, HarnessError> {
        Ok(self.is_busy(conversation)
            || self.product_store.is_taken_by_run(conversation, except)?)
    }

    fn is_busy(&self, conversation: &ConversationId) -> bool {
        let states = self.run_states.get().and_then(Weak::upgrade);
        states.is_some_and(|states| states.is_busy(conversation))
    }

    /// Tells the listener if something waited until the conversation is not busy any more.
    pub(crate) fn conversation_is_free(
        &self,
        conversation: &ConversationId,
    ) -> Result<(), HarnessError> {
        let run = self
            .product_store
            .active_run_in_conversation(conversation)?;
        if run.as_ref().is_some_and(is_queued)
            || self
                .list_automations()?
                .iter()
                .any(|one| one.enabled && one.shared_conversation().as_ref() == Some(conversation))
        {
            self.tell();
        }
        Ok(())
    }

    /// Called after an automation or a run changed, from the thread that changed it.
    pub fn set_listener(&self, listener: Option<Listener>) {
        *lock(&self.listener) = listener;
    }

    /// Called with a run that went on after the user answered, once it fails or waits again.
    pub fn set_reporter(&self, reporter: Option<Reporter>) {
        *lock(&self.reporter) = reporter;
    }

    /// Runs `change` completely or not at all, then tells the listener.
    fn transact<T>(
        &self,
        change: impl FnOnce(&ProductTx<'_>) -> ProductResult<T>,
    ) -> Result<T, HarnessError> {
        let value = self.product_store.transact(change)?;
        self.tell();
        Ok(value)
    }

    fn tell(&self) {
        let listener = lock(&self.listener).clone();
        if let Some(listener) = listener {
            listener();
        }
    }

    pub fn list_automations(&self) -> Result<Vec<AutomationSpec>, HarnessError> {
        let entities = self
            .product_store
            .list_entities(ProductEntityKind::Workflow)?;
        let mut out = Vec::new();
        for entity in entities {
            if let ProductEntity::Workflow(wf) = entity {
                out.push(workflow_to_spec(&wf));
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    pub fn get_automation(&self, id: &str) -> Result<Option<AutomationSpec>, HarnessError> {
        match self
            .product_store
            .get_entity(ProductEntityKind::Workflow, id.trim())
        {
            Ok(ProductEntity::Workflow(wf)) => Ok(Some(workflow_to_spec(&wf))),
            Ok(_) => Ok(None),
            Err(ProductError::NotFound { .. }) => Ok(None),
            Err(err) => Err(HarnessError::Storage(err)),
        }
    }

    pub fn save_automation(
        &self,
        input: SaveAutomationInput,
    ) -> Result<AutomationSpec, HarnessError> {
        self.save_automation_with_timezone_option(input, None)
    }

    pub fn save_automation_with_timezone(
        &self,
        input: SaveAutomationInput,
        timezone: Option<&str>,
    ) -> Result<AutomationSpec, HarnessError> {
        let normalized_tz = timezone.map(str::trim).filter(|s| !s.is_empty());
        self.save_automation_with_timezone_option(input, Some(normalized_tz))
    }

    /// Saves an automation with explicit three-state timezone semantics:
    /// - `None`: preserve existing timezone on update (or `None` on create)
    /// - `Some(None)`: clear explicit timezone back to `None` (system local)
    /// - `Some(Some(tz))`: validate and set `timezone` to `Some(tz)`
    pub fn save_automation_with_timezone_option(
        &self,
        input: SaveAutomationInput,
        timezone: Option<Option<&str>>,
    ) -> Result<AutomationSpec, HarnessError> {
        let name = input.name.trim().to_owned();
        let has_steps = !input.steps.is_empty();
        let prompt = match has_steps {
            true => String::new(),
            false => input.prompt.trim().to_owned(),
        };
        if name.is_empty() {
            return Err(HarnessError::Agent("请填写名称。".into()));
        }
        if prompt.is_empty() && !has_steps {
            return Err(HarnessError::Agent("请填写要做的事。".into()));
        }
        let cron_expr = input
            .cron_expr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(ref expr) = cron_expr {
            validate_cron_expr(expr)?;
        }
        let tz_update: Option<Option<String>> = match timezone {
            None => None,
            Some(None) => Some(None),
            Some(Some(raw_tz)) => {
                let trimmed = raw_tz.trim();
                if trimmed.is_empty() {
                    Some(None)
                } else {
                    parse_timezone_spec(Some(trimmed))?;
                    Some(Some(trimmed.to_owned()))
                }
            }
        };
        let interval_secs = input.interval_secs.max(1);
        let trimmed =
            |value: Option<String>| value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let mut payload = WorkflowDefinitionPayload {
            prompt,
            interval_secs,
            interval_ms: interval_secs.saturating_mul(1_000),
            cron_expr,
            timezone: None,
            permission_mode: input.permission_mode,
            cost_limit_cents: input.cost_limit_cents.filter(|cents| *cents > 0),
            project_id: trimmed(input.project_id),
            conversation_id: trimmed(input.conversation_id).filter(|_| !has_steps),
            steps: input.steps,
            once_at_ms: input.once_at_ms,
            on_event: input.on_event,
            skip_missed: input.skip_missed,
            last_run_at_ms: None,
            next_run_at_ms: None,
        };
        workflow::check_definition(&payload.definition(), payload.on_event.is_some())
            .map_err(HarnessError::Agent)?;

        let raw_id = trimmed(input.id).unwrap_or_else(|| format!("auto-{}", Uuid::new_v4()));
        let wf_id = WorkflowId::new(raw_id.clone())?;
        let enabled = input.enabled;
        let now_ms = now_unix_ms();
        let workflow = self.transact(|tx| {
            let stored = tx.workflow(&raw_id)?;
            let previous = stored
                .as_ref()
                .map(|stored| parse_definition_payload(stored.definition_ref.as_deref()));
            payload.last_run_at_ms = previous.as_ref().and_then(|it| it.last_run_at_ms);
            payload.timezone = match tz_update {
                None => previous.as_ref().and_then(|it| it.timezone.clone()),
                Some(explicit) => explicit,
            };
            // Taken over from its last runs, which were in another project.
            if payload.project_id.is_none()
                && previous.as_ref().is_some_and(|it| {
                    it.project_id.is_some() && it.conversation_id == payload.conversation_id
                })
            {
                payload.conversation_id = None;
            }
            let is_as_before = stored
                .as_ref()
                .is_some_and(|it| is_enabled(it) == enabled && !is_unreadable(it));
            payload.next_run_at_ms = match &previous {
                Some(it) if is_as_before && it.schedule() == payload.schedule() => {
                    it.next_run_at_ms
                }
                _ => payload.first_run_after_change(enabled, now_ms, previous.is_none())?,
            };
            let waits_for_events = enabled && payload.on_event.is_some();
            let status = if enabled {
                ProductWorkflowStatus::Published
            } else {
                ProductWorkflowStatus::Disabled
            };
            let definition_ref = Some(encode(&payload)?);
            let Some(stored) = stored else {
                let mut workflow = ProductWorkflow::new(wf_id, name)?;
                workflow.status = status;
                workflow.definition_ref = definition_ref;
                read_events(tx)?;
                tx.insert_workflow(&workflow)?;
                return Ok(workflow);
            };
            let mut workflow = stored.clone();
            workflow.name = name;
            workflow.version = workflow.version.saturating_add(1);
            workflow.status = status;
            workflow.definition_ref = definition_ref;
            change_automation(tx, &stored, workflow, waits_for_events)
        })?;
        Ok(workflow_to_spec(&workflow))
    }

    pub fn toggle_automation(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<AutomationSpec, HarnessError> {
        let target = id.trim();
        let now_ms = now_unix_ms();
        let workflow = self.transact(|tx| {
            let stored = tx.workflow(target)?.ok_or_else(|| not_found(target))?;
            if is_enabled(&stored) == enabled {
                return Ok(stored);
            }
            let mut workflow = stored.clone();
            workflow.set_enabled(enabled);
            if is_unreadable(&stored) {
                if enabled {
                    return Err(refused(UNREADABLE));
                }
                return change_automation(tx, &stored, workflow, false);
            }
            let mut payload = parse_definition_payload(stored.definition_ref.as_deref());
            payload.next_run_at_ms = payload.first_run_after_change(enabled, now_ms, false)?;
            workflow.definition_ref = Some(encode(&payload)?);
            let waits_for_events = enabled && payload.on_event.is_some();
            change_automation(tx, &stored, workflow, waits_for_events)
        })?;
        Ok(workflow_to_spec(&workflow))
    }

    /// Deletes an automation with its runs. A turn that is at work for one of them is stopped.
    pub fn delete_automation(
        &self,
        id: &str,
        agent: &impl StepAgent,
    ) -> Result<bool, HarnessError> {
        let end_runs = |tx: &ProductTx<'_>| {
            let mut at_work = Vec::new();
            for run in tx.active_workflow_runs(id.trim())? {
                let cancelled = with_clock(now_unix_ms(), |clock| {
                    workflow::cancel_run(tx, clock, &run.id)
                })?;
                at_work.extend(cancelled.and_then(turn_at_work));
            }
            ProductResult::Ok(at_work)
        };
        let stop = |steps: Vec<_>| steps.iter().try_for_each(|step| stop_turn(step, agent));
        // Only the runs say which turns are theirs, so they are kept until those are closed.
        stop(self.transact(end_runs)?)?;
        // Those of runs that ended before, when their turns could not be closed.
        self.close_turns_of_ended_steps(Some(id.trim()), agent)?;
        let (started_since, deleted) =
            self.transact(|tx| ProductResult::Ok((end_runs(tx)?, tx.delete_workflow(id.trim())?)))?;
        stop(started_since)?;
        Ok(deleted)
    }

    pub fn list_automation_runs(
        &self,
        automation_id: Option<&str>,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError> {
        self.write_results();
        let runs = self.product_store.list_workflow_runs(automation_id)?;
        Ok(runs.iter().filter_map(run_record).collect())
    }

    /// Runs an automation, whether it is due or not, until it ends or waits. The error is
    /// [`HarnessError::Cancelled`] if the user deleted the automation meanwhile.
    pub fn run_automation_now(
        &self,
        id: &str,
        now_ms: u64,
        agent: &impl StepAgent,
    ) -> Result<AutomationRunRecord, HarnessError> {
        self.write_results();
        let deleted = || HarnessError::Cancelled {
            reason: "the automation was deleted".into(),
            partial_output: None,
        };
        let run = self
            .start_automation(id.trim(), now_ms, &Occasion::Now, agent)?
            .ok_or_else(|| HarnessError::Agent("自动化已删除".into()))?;
        let (run, _at_work) = run;
        let run = self.advance(run, agent)?.ok_or_else(deleted)?;
        run_record(&run).ok_or_else(deleted)
    }

    /// Starts the built-in workflow for a task. [`Self::execute_run`] executes it.
    pub fn start_template(
        &self,
        task: &TaskId,
        cost_limit_cents: Option<u64>,
        agent: &impl StepAgent,
    ) -> Result<ProductWorkflowRun, HarnessError> {
        let definition = workflow::template();
        self.transact(|tx| {
            let task = tx.task(task)?.ok_or_else(|| ProductError::NotFound {
                entity: "task".into(),
                id: task.as_str().into(),
            })?;
            if !is_open(&task) {
                return Err(refused("任务已经结束或归档。"));
            }
            let run = ProductWorkflowRun {
                id: WorkflowRunId::new(format!("run-{}", Uuid::new_v4()))?,
                workflow_id: WorkflowId::new(workflow::TEMPLATE_ID)?,
                workflow_version: workflow::TEMPLATE_VERSION,
                name: workflow::TEMPLATE_NAME.into(),
                status: ProductWorkflowRunStatus::Running,
                project_id: Some(task.project_id.clone()),
                task_id: Some(task.id.clone()),
                permission_mode: Some(agent.permission_ceiling(None).as_str().into()),
                cost_limit_cents: cost_limit_cents.filter(|cents| *cents > 0),
                agents: agents_for(tx, &definition, &task)?,
                step_agents: BTreeMap::new(),
                chain_depth: 0,
                steps: Vec::new(),
            };
            if let Some(problem) = agent_problem(&definition, &run, agent) {
                return Err(refused(&problem));
            }
            if workflow::is_blocked(tx, &run)? {
                return Err(refused("这个任务的流程还没有结束。"));
            }
            with_clock(now_unix_ms(), |clock| {
                workflow::start_run(tx, clock, run, &definition, None)
            })
        })
    }

    /// Executes a run until it ends or waits. `None` if it was deleted.
    pub fn execute_run(
        &self,
        id: &WorkflowRunId,
        agent: &impl StepAgent,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        let Some(run) = self.product_store.get_workflow_run(id)? else {
            return Ok(None);
        };
        let _at_work = self.work_on(&run, StartedBy::User);
        self.advance(run, agent)
    }

    /// Records what the user decided about an attempt that waits or failed.
    /// [`Self::execute_run`] goes on with the run.
    pub fn decide_run(
        &self,
        id: &WorkflowRunId,
        step: (&str, u32),
        decision: &RunDecision,
        agent: &impl StepAgent,
    ) -> Result<ProductWorkflowRun, HarnessError> {
        let is_retry = matches!(decision, RunDecision::Retry);
        if is_retry
            && let Some(run) = self.product_store.get_workflow_run(id)?
            && let Some(conversation) = conversation_of(&run)
            && self.is_busy(conversation)
        {
            return Err(refused(CONVERSATION_IS_TAKEN).into());
        }
        let decided = self.transact(|tx| {
            let run = tx.workflow_run(id)?;
            let attempt = run.as_ref().and_then(|run| {
                run.steps
                    .iter()
                    .find(|one| (one.step_id.as_str(), one.attempt) == step)
            });
            let attempt = attempt.ok_or_else(|| ProductError::NotFound {
                entity: "workflow_run".into(),
                id: id.as_str().into(),
            })?;
            let mut decided = with_clock(now_unix_ms(), |clock| {
                workflow::decide(tx, clock, (id, attempt), decision)
            })?;
            if is_retry && decided.task_id.is_none() {
                take_current_step_agent(tx, &mut decided, agent)?;
            }
            if is_retry
                && let Some(conversation) = conversation_of(&decided)
                && tx.is_taken_by_run(conversation, Some(id))?
            {
                return Err(refused(CONVERSATION_IS_TAKEN));
            }
            Ok(decided)
        })?;
        Ok(decided)
    }

    /// Ends a run. A turn that is at work for it is stopped, and what it still says is ignored.
    pub fn cancel_run(
        &self,
        id: &WorkflowRunId,
        agent: &impl StepAgent,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        let cancelled = self.transact(|tx| {
            with_clock(now_unix_ms(), |clock| workflow::cancel_run(tx, clock, id))
        })?;
        let Some(cancelled) = cancelled else {
            return Ok(self.product_store.get_workflow_run(id)?);
        };
        let run = cancelled.0.clone();
        if let Some(step) = turn_at_work(cancelled) {
            stop_turn(&step, agent)?;
        }
        Ok(Some(run))
    }

    pub fn set_run_cost_limit(
        &self,
        id: &WorkflowRunId,
        cents: Option<u64>,
    ) -> Result<ProductWorkflowRun, HarnessError> {
        self.transact(|tx| workflow::set_run_cost_limit(tx, id, cents))
    }

    /// Starts what is due at `now_ms` and returns at once: goes on with runs whose waiting is over,
    /// and starts enabled automations unless one of their runs is still active. Each run has a
    /// thread, and what finds no place stays due. `report` is called for each run once it ended or
    /// waits, without a record if it goes on by itself later, and for each failure.
    pub fn start_due_automations<A, R>(&self, now_ms: u64, agent: &A, report: R)
    where
        A: StepAgent + Clone + Send + 'static,
        R: Fn(Result<Option<AutomationRunRecord>, HarnessError>) + Clone + Send + 'static,
    {
        let (scheduled, failures) = self.take_due(now_ms, agent);
        for failure in failures {
            report(Err(failure));
        }
        for (run, at_work) in scheduled {
            let (service, agent, report_end) = (self.clone(), agent.clone(), report.clone());
            let started = std::thread::Builder::new()
                .name("lilia-workflow-run".into())
                .spawn(move || {
                    let ended = service.execute_scheduled((run, at_work), &agent);
                    report_end(ended);
                });
            if let Err(error) = started {
                self.rest();
                report(Err(HarnessError::Agent(error.to_string())));
            }
        }
    }

    fn execute_scheduled(
        &self,
        (run, _at_work): Scheduled,
        agent: &impl StepAgent,
    ) -> Result<Option<AutomationRunRecord>, HarnessError> {
        let id = run.id.clone();
        let ended = catch_unwind(AssertUnwindSafe(|| self.advance(run, agent)));
        // The step that panicked was recorded as interrupted.
        let ended = ended.unwrap_or_else(|_| Ok(self.product_store.get_workflow_run(&id)?));
        if ended.is_err() || !lock(&self.unwritten).is_empty() {
            self.rest();
        }
        let record = ended?.as_ref().and_then(run_record);
        Ok(record.filter(|run| run.status != ProductWorkflowRunStatus::Running))
    }

    fn rest(&self) {
        let until = now_unix_ms() + REST_AFTER_FAILURE_MS;
        self.rests_until.store(until, Ordering::Relaxed);
    }

    /// Records what begins at `now_ms`. The caller executes it.
    fn take_due(&self, now_ms: u64, agent: &impl StepAgent) -> (Vec<Scheduled>, Vec<HarnessError>) {
        let (mut taken, mut failures) = (Vec::new(), Vec::new());
        if self.is_closed.load(Ordering::Acquire) {
            return (taken, failures);
        }
        self.write_results();
        if lock(&self.unwritten).is_empty() {
            self.rests_until.store(0, Ordering::Relaxed);
        } else {
            self.rest();
        }
        if let Err(error) = self.take_due_into(&mut taken, &mut failures, now_ms, agent) {
            failures.push(error);
        }
        if !failures.is_empty() {
            self.rest();
        }
        (taken, failures)
    }

    fn take_due_into(
        &self,
        taken: &mut Vec<Scheduled>,
        failures: &mut Vec<HarnessError>,
        now_ms: u64,
        agent: &impl StepAgent,
    ) -> Result<(), HarnessError> {
        self.retry_missed(agent);
        if self.product_store.has_unread_trigger_events()? {
            failures.extend(self.transact(read_events).err());
        }
        let mut active = self.product_store.list_active_workflow_runs()?;
        active.sort_by_key(|run| run.steps.last().map(|step| step.started_at));
        for run in active {
            if self.is_at_work(&run.id) || self.is_missed(&run.id) {
                continue;
            }
            let next = match run.steps.last().and_then(|step| step.waits_for) {
                Some(StepWait::Event | StepWait::Retry) => self.wake(&run, now_ms),
                Some(StepWait::Answer) => self.settle_unnoticed(&run, agent),
                Some(_) => Ok(None),
                None => Ok(is_queued(&run).then_some(run)),
            };
            match next {
                Ok(Some(run)) if !is_queued(&run) => taken.push((run, None)),
                Ok(Some(run)) if self.has_place(conversation_of(&run), Some(&run.id))? => {
                    let at_work = self.work_on(&run, StartedBy::Schedule);
                    taken.push((run, Some(at_work)));
                }
                Ok(_) => {}
                Err(error) => failures.push(error),
            }
        }
        let automations = self.list_automations()?;
        let mut due: Vec<_> = automations.iter().collect();
        due.retain(|one| is_automation_due(one, now_ms));
        due.sort_by_key(|one| one.next_run_at_ms);
        let due = due
            .into_iter()
            .map(|one| (one.id.clone(), one.shared_conversation(), Occasion::Due));
        let triggers = self.product_store.list_open_triggers()?;
        let triggered = triggers.iter().map(|one| {
            let id = one.workflow_id.as_str();
            let conversation = conversation_of_automation(&automations, id);
            (id.to_owned(), conversation, Occasion::Event)
        });
        for (id, conversation, occasion) in due.chain(triggered) {
            if !self.has_place(conversation.as_ref(), None)? {
                continue;
            }
            match self.start_automation(&id, now_ms, &occasion, agent) {
                Ok(run) => taken.extend(run.map(|(run, at_work)| (run, Some(at_work)))),
                Err(error) => failures.push(error),
            }
        }
        Ok(())
    }

    /// Whether the schedule may execute a run now, `run` or a new one. Runs in the same
    /// `conversation` take turns, or each would pay for the other.
    fn has_place(
        &self,
        conversation: Option<&ConversationId>,
        run: Option<&WorkflowRunId>,
    ) -> Result<bool, HarnessError> {
        if let Some(conversation) = conversation
            && self.is_taken(conversation, run)?
        {
            return Ok(false);
        }
        let runs = lock(&self.at_work.0);
        let scheduled = runs.iter().filter(|one| one.by == StartedBy::Schedule);
        Ok(scheduled.count() < MOST_SCHEDULED
            && (conversation.is_none()
                || runs
                    .iter()
                    .all(|one| one.conversation.as_ref() != conversation)))
    }

    fn is_at_work(&self, run: &WorkflowRunId) -> bool {
        lock(&self.at_work.0).iter().any(|one| one.run == *run)
    }

    fn work_on(&self, run: &ProductWorkflowRun, by: StartedBy) -> AtWork {
        let token = Uuid::new_v4();
        let mut runs = lock(&self.at_work.0);
        if by == StartedBy::User {
            // The schedule was faster, but the user does not take its place.
            for one in runs.iter_mut().filter(|one| one.run == run.id) {
                one.by = by;
            }
        }
        runs.push(WorkingRun {
            token,
            run: run.id.clone(),
            conversation: conversation_of(run).cloned(),
            by,
        });
        AtWork {
            service: self.clone(),
            token,
        }
    }

    /// From now on no step begins. What is next goes on after the next start.
    pub fn close(&self) {
        self.is_closed.store(true, Ordering::Release);
    }

    /// Closes the service and interrupts the steps at work. Waits until their results are written,
    /// but not longer than `patience`.
    pub fn close_and_interrupt(&self, patience: Duration, agent: &impl StepAgent) {
        self.close();
        let deadline = Instant::now() + patience;
        while !lock(&self.at_work.0).is_empty() && Instant::now() < deadline {
            let active = self.product_store.list_active_workflow_runs();
            for run in active.unwrap_or_default() {
                if let Some(step) = run.steps.last()
                    && step.status == ProductWorkflowRunStatus::Running
                    && let Some(conversation) = &step.conversation_id
                    && agent.is_busy(conversation)
                    && !agent.waits_for_user(conversation)
                {
                    let _ = agent.end_turn(step);
                }
            }
            // A turn may begin only after this.
            let (runs, left) = &*self.at_work;
            let _ = left.wait_timeout_while(lock(runs), Duration::from_millis(100), |runs| {
                !runs.is_empty()
            });
        }
    }

    /// The runs that the program did not end before it was started this time.
    pub fn interrupted_runs(&self) -> Result<Vec<AutomationRunRecord>, HarnessError> {
        let mut records = Vec::new();
        let ids = lock(&self.cut_off).clone().into_iter();
        for id in ids.map(|one| one.run) {
            let run = self.product_store.get_workflow_run(&id)?;
            records.extend(run.as_ref().and_then(run_record));
        }
        Ok(records)
    }

    /// Those that the user did not look at yet.
    pub(crate) fn cut_off_runs(&self) -> HashSet<WorkflowRunId> {
        let runs = lock(&self.cut_off);
        runs.iter().map(|one| one.run.clone()).collect()
    }

    /// Whether a run that was cut off took place in the conversation and is still news.
    pub fn is_cut_off_in(&self, conversation: &ConversationId) -> bool {
        lock(&self.cut_off)
            .iter()
            .any(|one| one.is_seen_in(conversation))
    }

    /// The user looked at the conversation. Returns whether that was news.
    pub(crate) fn forget_cut_off_in(&self, conversation: &ConversationId) -> bool {
        let mut runs = lock(&self.cut_off);
        let before = runs.len();
        runs.retain(|one| !one.is_seen_in(conversation));
        runs.len() < before
    }

    /// The user looked at the run. Returns its conversation if that was news.
    pub(crate) fn forget_cut_off(&self, run: &WorkflowRunId) -> Option<Option<ConversationId>> {
        let mut runs = lock(&self.cut_off);
        let mut places = runs.iter();
        let at = places.position(|one| one.is_single_step && one.run == *run)?;
        Some(runs.remove(at).conversation)
    }

    /// Records what the step at work in a conversation cost until now.
    pub(crate) fn note_spent(
        &self,
        conversation: &ConversationId,
        spent: u64,
    ) -> Result<(), HarnessError> {
        let run = self
            .product_store
            .active_run_in_conversation(conversation)?;
        let Some((run, step)) = run.as_ref().and_then(|run| Some((run, run.steps.last()?))) else {
            return Ok(());
        };
        let Some(before) = step.cost_before else {
            return Ok(());
        };
        let cost = spent.saturating_sub(before);
        if cost <= step.cost.unwrap_or(0) {
            return Ok(());
        }
        self.transact(|tx| workflow::note_cost(tx, (&run.id, step), cost))
    }

    /// When [`Self::start_due_automations`] has something to do, `now_ms` if it has already. `None`
    /// if only a change can bring something about, such as the end of a run others wait for.
    pub fn next_due_at(&self, now_ms: u64) -> Result<Option<u64>, HarnessError> {
        let rests_until = self.rests_until.load(Ordering::Relaxed);
        let no_sooner = |at: u64| at.max(rests_until);
        if self.product_store.has_unread_trigger_events()? {
            return Ok(Some(no_sooner(now_ms)));
        }
        let active = self.product_store.list_active_workflow_runs()?;
        let idle = active.iter().filter(|run| !self.is_at_work(&run.id));
        let mut all = Vec::new();
        for run in idle {
            let Some(last) = run.steps.last() else {
                continue;
            };
            match last.waits_for {
                Some(StepWait::Event | StepWait::Retry) => {
                    all.extend(last.due_at.map(|at| at.max(0) as u64));
                }
                _ if is_queued(run) && self.has_place(conversation_of(run), Some(&run.id))? => {
                    all.push(now_ms);
                }
                _ => {}
            }
        }
        let is_active = |id: &str| active.iter().any(|run| run.workflow_id.as_str() == id);
        let automations = self.list_automations()?;
        for one in &automations {
            // One that is to run once waits for the run that is still active.
            if one.enabled
                && !(one.once_at_ms.is_some() && is_active(&one.id))
                && self.has_place(one.shared_conversation().as_ref(), None)?
            {
                all.extend(one.next_run_at_ms);
            }
        }
        let triggers = self.product_store.list_open_triggers()?;
        for trigger in triggers {
            let id = trigger.workflow_id.as_str();
            let conversation = conversation_of_automation(&automations, id);
            if !is_active(id) && self.has_place(conversation.as_ref(), None)? {
                all.push(now_ms);
                break;
            }
        }
        if !lock(&self.unwritten).is_empty() {
            all.push(now_ms);
        }
        Ok(all.into_iter().min().map(no_sooner))
    }

    fn wake(
        &self,
        run: &ProductWorkflowRun,
        now_ms: u64,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        // Nothing is written or told while it still waits.
        let woken = self.product_store.transact(|tx| {
            let woken = with_clock(now_ms, |clock| workflow::wake_run(tx, clock, &run.id))?;
            if let Some(run) = &woken {
                plan_after(tx, run, Some(now_ms))?;
            }
            ProductResult::Ok(woken)
        })?;
        if woken.is_some() {
            self.tell();
        }
        Ok(woken)
    }

    /// `None` if there is nothing to do or the automation was deleted.
    fn start_automation(
        &self,
        id: &str,
        now_ms: u64,
        occasion: &Occasion,
        agent: &impl StepAgent,
    ) -> Result<Option<(ProductWorkflowRun, AtWork)>, HarnessError> {
        let started_at_ms = now_ms.max(now_unix_ms());
        let chosen = self.get_automation(id)?;
        let chosen = chosen.and_then(|automation| automation.shared_conversation());
        let is_busy = chosen.is_some_and(|conversation| self.is_busy(&conversation));
        self.transact(|tx| {
            let Some(stored) = tx.workflow(id)? else {
                return Ok(None);
            };
            let mut automation = workflow_to_spec(&stored);
            let is_free = tx.active_workflow_runs(id)?.is_empty();
            let mut trigger = None;
            let mut updated = stored.clone();
            match occasion {
                Occasion::Now if !is_free => {
                    return Err(refused("上一次运行还没有结束。"));
                }
                Occasion::Now => {}
                Occasion::Due => {
                    if !is_automation_due(&automation, now_ms) {
                        return Ok(None);
                    }
                    // Before it runs, so that it is not due again if the program ends meanwhile.
                    if is_free && automation.once_at_ms.is_some() {
                        updated.status = ProductWorkflowStatus::Disabled;
                    }
                }
                Occasion::Event => {
                    if !is_free {
                        return Ok(None);
                    }
                    trigger = tx.next_trigger(id)?;
                    if trigger.is_none() {
                        return Ok(None);
                    }
                }
            }
            if !is_free && automation.once_at_ms.is_some() {
                // It runs as soon as the other run is over.
                return Ok(None);
            }
            let conversation = automation.shared_conversation();
            let is_taken = match &conversation {
                Some(conversation) => is_busy || tx.is_taken_by_run(conversation, None)?,
                None => false,
            };
            if is_free && is_taken {
                return match occasion {
                    Occasion::Now => Err(refused(CONVERSATION_IS_TAKEN)),
                    Occasion::Due | Occasion::Event => Ok(None),
                };
            }
            let mut problem = None;
            if is_unreadable(&stored) {
                // When it was to run is not known either.
                updated.status = ProductWorkflowStatus::Disabled;
                problem = Some(UNREADABLE.to_owned());
            }
            update_payload(&mut updated, |payload, enabled| {
                payload.next_run_at_ms = payload.next_run_after(enabled, started_at_ms);
            });
            if !is_free {
                tx.update_workflow(&stored, updated)?;
                return Ok(None);
            }
            let task = match &trigger {
                None => None,
                Some(trigger) => match startable(tx, &automation, trigger)? {
                    Some(task) => Some(task),
                    None => {
                        tx.settle_trigger(trigger, None)?;
                        return Ok(None);
                    }
                },
            };
            if trigger.as_ref().is_some_and(|trigger| trigger.is_refused) {
                problem = Some(format!(
                    "同一次变化已经自动启动了 {} 次运行，这一次没有启动。",
                    workflow::MOST_RUNS_OF_ORIGIN
                ));
            }
            let definition = automation.definition();
            let checked = workflow::check_definition(&definition, task.is_some());
            problem = problem.or(checked.err());
            let conversation = match conversation {
                // It may have been chosen before the automation came to another project.
                Some(id) => tx
                    .conversation(&id)
                    .is_ok_and(|found| {
                        let project = automation.project_id.as_deref();
                        project.is_none_or(|project| project == found.project_id.as_str())
                    })
                    .then_some(id),
                None => None,
            };
            let run = new_run(
                tx,
                &automation,
                &definition,
                task.as_ref(),
                trigger.as_ref(),
                agent.permission_ceiling(conversation.as_ref()),
            )?;
            let problem = problem.or_else(|| agent_problem(&definition, &run, agent));
            if let (Some(problem), Occasion::Now) = (&problem, occasion) {
                return Err(refused(problem));
            }
            let is_refused = problem.is_some();
            let run = with_clock(started_at_ms, |clock| match problem {
                Some(problem) => workflow::refuse_run(tx, clock, run, &definition, problem),
                None => workflow::start_run(tx, clock, run, &definition, conversation),
            })?;
            if let Some(trigger) = &trigger {
                tx.settle_trigger(trigger, Some(&run.id))?;
            }
            if automation.steps.is_empty() && !is_refused {
                automation.conversation_id = run
                    .steps
                    .first()
                    .and_then(|step| step.conversation_id.as_ref())
                    .map(|id| id.as_str().to_owned());
                update_payload(&mut updated, |payload, _| {
                    payload.conversation_id = automation.conversation_id;
                });
            }
            tx.update_workflow(&stored, updated)?;
            let by = match occasion {
                Occasion::Now => StartedBy::User,
                Occasion::Due | Occasion::Event => StartedBy::Schedule,
            };
            // Before anyone else sees that the run is there.
            let at_work = self.work_on(&run, by);
            Ok(Some((run, at_work)))
        })
    }

    /// Executes the steps that are next until the run ends or waits.
    fn advance(
        &self,
        mut run: ProductWorkflowRun,
        agent: &impl StepAgent,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        while is_queued(&run) && !self.is_closed.load(Ordering::Acquire) {
            let Some(step) = run.steps.last().cloned() else {
                break;
            };
            let spent = |id: &ConversationId| agent.spent(id);
            let cost_before = step.conversation_id.as_ref().and_then(spent);
            let since = agent.stops_until_now();
            let begun = self.transact(|tx| {
                with_clock(now_unix_ms(), |clock| {
                    workflow::begin_step(tx, clock, (&run.id, &step), cost_before)
                })
            })?;
            let Some(begun) = begun else {
                return Ok(self.product_store.get_workflow_run(&run.id)?);
            };
            let Some(step) = begun.steps.last().cloned() else {
                break;
            };
            let mut attempt = RunningStep {
                service: self,
                run: &begun,
                step: &step,
                finished: false,
            };
            let result = self.execute_step(&begun, &step, since, agent);
            if let Err(HarnessError::AnswerFirst) = result {
                // A turn that came before it waits. It is executed once that is over.
                let queued = self.transact(|tx| workflow::put_back_step(tx, (&run.id, &step)))?;
                attempt.finished = true;
                return match queued {
                    Some(run) => Ok(Some(run)),
                    None => Ok(self.product_store.get_workflow_run(&run.id)?),
                };
            }
            let result =
                result.unwrap_or_else(|error| failed(failure_of(&error), StepOutcome::Failed));
            attempt.finished = true;
            let finished_at = (now_unix_ms() as i64).max(step.started_at);
            let (outcome, error) = match result.outcome {
                StepOutcome::Cancelled if self.is_closed.load(Ordering::Acquire) => {
                    (StepOutcome::Interrupted, None)
                }
                outcome => (outcome, result.error),
            };
            let result = StepResult {
                outcome,
                error,
                finished_at: Some(finished_at),
                cost: cost_of(&step, agent),
                ..result
            };
            let waits = result.outcome == StepOutcome::WaitsForAnswer;
            let Some(next) = self.finish_step(&begun, &step, result)? else {
                return Ok(self.product_store.get_workflow_run(&run.id)?);
            };
            run = next;
            if waits
                && let Some(conversation) = &step.conversation_id
                && !agent.is_busy(conversation)
            {
                // The user answered before it was recorded that the step waits.
                match self.settle_answered(conversation, agent)? {
                    Some(settled) => run = settled,
                    None => return Ok(self.product_store.get_workflow_run(&run.id)?),
                }
            }
        }
        Ok(Some(run))
    }

    fn execute_step(
        &self,
        run: &ProductWorkflowRun,
        attempt: &WorkflowStepRun,
        since: StopMark,
        agent: &impl StepAgent,
    ) -> Result<StepResult, HarnessError> {
        let unknown = || HarnessError::Agent("这次运行的步骤没有记录，不能继续。".into());
        let definition = self
            .product_store
            .get_workflow_definition(run)?
            .ok_or_else(unknown)?;
        let step = definition.step(&attempt.step_id).ok_or_else(unknown)?;
        let WorkflowAction::Agent(action) = &step.action else {
            return Err(unknown());
        };
        let conversation = attempt.conversation_id.as_ref().ok_or_else(unknown)?;
        let task = match &run.task_id {
            Some(id) => match self.product_store.get_task(id) {
                Err(ProductError::NotFound { .. }) => {
                    return Err(HarnessError::Agent("任务已删除。".into()));
                }
                task => Some(task?),
            },
            None => None,
        };
        let name = run.agent_of(&step.id, action);
        if let Some(problem) = agent.problem_with(name) {
            return Err(HarnessError::Agent(problem.user_message().into()));
        }
        let automation = self.get_automation(run.workflow_id.as_str())?;
        let shares_conversation = automation
            .and_then(|automation| automation.shared_conversation())
            .is_some_and(|shared| shared == *conversation);
        let subject = task.as_ref().map_or(&run.name, |task| &task.title);
        let title = match shares_conversation {
            true => format!("自动化：{}", run.name),
            false => format!("{}：{subject}", workflow::name_of(&definition, step)),
        };
        // An automation of one step gets its prompt as the user wrote it.
        let prompt = workflow::step_prompt(&definition, run, task.as_ref()).ok_or_else(unknown)?;
        agent.run(&StepWork {
            run,
            step: action,
            agent: name,
            conversation,
            shares_conversation,
            title: &title,
            prompt: &prompt,
            turn_id: attempt.turn_id.as_deref().ok_or_else(unknown)?,
            cost_limit: run.cost_limit_cents.map(|cents| {
                cents
                    .saturating_mul(MICRO_USD_PER_CENT)
                    .saturating_sub(workflow::run_cost(run))
            }),
            since,
        })
    }

    /// Records how a step went that waited for an answer in `conversation`, unless it still waits,
    /// and what follows. Nothing is executed. `None` if no step waited there.
    pub(crate) fn settle_answered(
        &self,
        conversation: &ConversationId,
        agent: &impl StepAgent,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        let run = self
            .product_store
            .active_run_in_conversation(conversation)?;
        let Some((run, step)) = run.and_then(|run| {
            let step = run.steps.last()?.clone();
            Some((run, step))
        }) else {
            return Ok(None);
        };
        if step.waits_for != Some(StepWait::Answer) || agent.is_busy(conversation) {
            return Ok(None);
        }
        self.settle_step(&run, &step, agent)
    }

    /// Goes on with the run that waited for the answer in `conversation`, until it ends or waits.
    pub(crate) fn go_on_after_answer(
        &self,
        conversation: &ConversationId,
        agent: &impl StepAgent,
    ) -> Result<(), HarnessError> {
        let Some(run) = self.settle_answered(conversation, agent)? else {
            return Ok(());
        };
        let run = self.execute_run(&run.id, agent)?;
        let needs_user = |run: &AutomationRunRecord| {
            matches!(
                run.status,
                ProductWorkflowRunStatus::Waiting | ProductWorkflowRunStatus::Failed
            )
        };
        let record = run.as_ref().and_then(run_record).filter(needs_user);
        let reporter = lock(&self.reporter).clone();
        if let (Some(record), Some(reporter)) = (record, reporter) {
            reporter(record);
        }
        Ok(())
    }

    /// Goes on with a run if the answer came before it could be recorded that the run waits for it.
    fn settle_unnoticed(
        &self,
        run: &ProductWorkflowRun,
        agent: &impl StepAgent,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        let step = run.steps.last();
        match step.and_then(|step| step.conversation_id.as_ref()) {
            Some(id) if !agent.waits_for_user(id) => self.settle_answered(id, agent),
            _ => Ok(None),
        }
    }

    /// Records what the log says about a step nobody watched.
    fn settle_step(
        &self,
        run: &ProductWorkflowRun,
        step: &WorkflowStepRun,
        agent: &impl StepAgent,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        let cost = cost_of(step, agent);
        let result = StepResult {
            cost,
            ..settled(agent.logged_result(step))?
        };
        self.finish_step(run, step, result)
    }

    /// Compares the steps that were at work when the program ended with their conversations, and
    /// passes over what was missed meanwhile where that is wanted. Nothing is executed. The logs of
    /// the conversations must have been recovered; what depends on one that could not be read is
    /// left to [`Self::settle_missed`].
    pub(crate) fn recover(&self, agent: &impl StepAgent) -> Vec<HarnessError> {
        let mut failures = Vec::new();
        let mut waiting = HashSet::new();
        let active = self.product_store.list_active_workflow_runs();
        for run in active.unwrap_or_else(|error| {
            failures.push(error.into());
            Vec::new()
        }) {
            let Some(step) = run.steps.last() else {
                continue;
            };
            let waits_for_answer = step.waits_for == Some(StepWait::Answer);
            // Older versions left runs waiting; an answer is for the one that was started last.
            if waits_for_answer && !waiting.insert(step.conversation_id.clone()) {
                failures.extend(self.finish_step(&run, step, interrupted()).err());
                continue;
            }
            if !waits_for_answer && step.status != ProductWorkflowRunStatus::Running {
                continue;
            }
            let conversation = step.conversation_id.as_ref();
            let recovered = conversation.map_or(Ok(()), |id| agent.recover(id));
            if let Err(error) = recovered.and_then(|()| self.settle_cut_off(&run, step, agent)) {
                let missed = conversation.map(|conversation| MissedStep {
                    run: run.id.clone(),
                    step: step.step_id.clone(),
                    attempt: step.attempt,
                    conversation: conversation.clone(),
                });
                lock(&self.missed).extend(missed);
                failures.push(error);
            }
        }
        failures.extend(self.close_turns_of_ended_steps(None, agent).err());
        let now_ms = now_unix_ms();
        let automations = self.list_automations().unwrap_or_else(|error| {
            failures.push(error);
            Vec::new()
        });
        for automation in automations {
            if automation.skip_missed && is_automation_due(&automation, now_ms) {
                failures.extend(self.skip_missed_run(&automation.id, now_ms).err());
            }
        }
        failures
    }

    /// Compares a step that was at work or waited for an answer when the program ended with the log
    /// of its conversation.
    fn settle_cut_off(
        &self,
        run: &ProductWorkflowRun,
        step: &WorkflowStepRun,
        agent: &impl StepAgent,
    ) -> Result<(), HarnessError> {
        if step.status != ProductWorkflowRunStatus::Running {
            let conversation = step.conversation_id.as_ref();
            if !conversation.is_some_and(|id| agent.waits_for_user(id)) {
                self.settle_step(run, step, agent)?;
            }
            return Ok(());
        }
        if step.turn_id.is_none() {
            self.settle_old_step(run, step, agent)?;
            return Ok(());
        }
        if let Some(now) = self.settle_step(run, step, agent)?
            && now.status == ProductWorkflowRunStatus::Interrupted
        {
            let definition = self.product_store.get_workflow_definition(&now);
            lock(&self.cut_off).push(CutOff {
                run: run.id.clone(),
                conversation: step.conversation_id.clone(),
                is_single_step: !definition.is_ok_and(|it| it.is_some_and(|it| it.steps.len() > 1)),
            });
        }
        Ok(())
    }

    fn is_missed(&self, run: &WorkflowRunId) -> bool {
        lock(&self.missed).iter().any(|one| one.run == *run)
    }

    /// Settles the runs that [`Self::recover`] left because the log of `conversation` could not be
    /// read. It must have been recovered by now. A run that went on since is left alone.
    pub(crate) fn settle_missed(
        &self,
        conversation: &ConversationId,
        agent: &impl StepAgent,
    ) -> Result<(), HarnessError> {
        let missed = lock(&self.missed).clone();
        let missed = missed
            .iter()
            .filter(|one| one.conversation == *conversation);
        for missed in missed {
            let active = self.product_store.list_active_workflow_runs()?;
            if let Some(run) = active.iter().find(|run| run.id == missed.run)
                && let Some(step) = run.steps.last().filter(|step| missed.is(step))
            {
                self.settle_cut_off(run, step, agent)?;
            }
            lock(&self.missed).retain(|one| one.run != missed.run);
        }
        self.close_turns_of_ended_steps(None, agent)
    }

    fn retry_missed(&self, agent: &impl StepAgent) {
        let missed = lock(&self.missed).clone();
        for conversation in missed.iter().map(|one| &one.conversation) {
            let is_at_work = agent.is_busy(conversation) && !agent.waits_for_user(conversation);
            if !is_at_work && agent.recover(conversation).is_ok() {
                // What fails is tried again.
                let _ = self.settle_missed(conversation, agent);
            }
        }
    }

    /// Nobody waits any more for the turns of steps that are over, also if the program ended before
    /// it could close them.
    fn close_turns_of_ended_steps(
        &self,
        workflow: Option<&str>,
        agent: &impl StepAgent,
    ) -> Result<(), HarnessError> {
        for (run, conversation, turn) in self.product_store.list_turns_of_ended_steps()? {
            if !agent.waits_for_user(&conversation) {
                continue;
            }
            let run = self.product_store.get_workflow_run(&run)?;
            let run = run.filter(|run| workflow.is_none_or(|id| run.workflow_id.as_str() == id));
            let mut steps = run.iter().flat_map(|run| &run.steps);
            if let Some(step) = steps.find(|step| step.turn_id.as_ref() == Some(&turn)) {
                stop_turn(step, agent)?;
            }
        }
        Ok(())
    }

    /// Settles the step of a version that did not record which turn it wanted, only that it started
    /// when its automation was due or before.
    fn settle_old_step(
        &self,
        run: &ProductWorkflowRun,
        step: &WorkflowStepRun,
        agent: &impl StepAgent,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        let turns = match &step.conversation_id {
            Some(id) => match agent.turns_since(id, step.started_at) {
                Ok(turns) => turns,
                Err(error) => return self.finish_step(run, step, settled(Err(error))?),
            },
            // The conversation of a first run was recorded only at its end.
            None => None,
        };
        if turns.as_ref().is_some_and(Vec::is_empty) {
            // It started earlier, or did nothing yet. What was due is made up for.
            return self.transact(|tx| workflow::forget_start(tx, &run.id));
        }
        let automation = self.get_automation(run.workflow_id.as_str());
        let automation = automation.ok().flatten();
        let prompt = automation.map(|automation| automation.prompt);
        let mut turns = turns.into_iter().flatten();
        let turn = turns.find(|(_, asked)| Some(asked) == prompt.as_ref());
        let result = turn.map(|(turn_id, _)| {
            agent.logged_result(&WorkflowStepRun {
                turn_id: Some(turn_id),
                ..step.clone()
            })
        });
        self.finish_step(run, step, settled(result.unwrap_or(Ok(None)))?)
    }

    fn skip_missed_run(&self, id: &str, now_ms: u64) -> Result<(), HarnessError> {
        self.transact(|tx| {
            let Some(stored) = tx.workflow(id)? else {
                return Ok(());
            };
            let mut updated = stored.clone();
            if workflow_to_spec(&stored).once_at_ms.is_some() {
                updated.status = ProductWorkflowStatus::Disabled;
            }
            update_payload(&mut updated, |payload, enabled| {
                payload.next_run_at_ms = payload.next_run_after(enabled, now_ms);
            });
            tx.update_workflow(&stored, updated)
        })
    }

    /// Records how a step went, unless it is not waited for any more, and what follows. A result
    /// that cannot be written now is kept, because until it is written the run does not go on and
    /// the automation does not run again.
    fn finish_step(
        &self,
        run: &ProductWorkflowRun,
        step: &WorkflowStepRun,
        result: StepResult,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        if let Ok(finished) = self.write_result(&run.id, step, &result) {
            return Ok(finished);
        }
        let definition = self.product_store.get_workflow_definition(run);
        let has_more = definition.is_ok_and(|it| it.is_some_and(|it| it.steps.len() > 1));
        let finished = until_written(run, &result, has_more);
        lock(&self.unwritten).push((run.id.clone(), step.clone(), result));
        Ok(Some(finished))
    }

    fn write_results(&self) {
        let kept = std::mem::take(&mut *lock(&self.unwritten));
        for (run, step, result) in kept {
            if self.write_result(&run, &step, &result).is_err() {
                lock(&self.unwritten).push((run, step, result));
            }
        }
    }

    fn write_result(
        &self,
        run: &WorkflowRunId,
        step: &WorkflowStepRun,
        result: &StepResult,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        let finished_at = result.finished_at.map(|at| at.max(0) as u64);
        self.transact(|tx| {
            let finished = with_clock(now_unix_ms(), |clock| {
                workflow::finish_step(tx, clock, (run, step), result.clone())
            })?;
            if let Some(run) = &finished {
                plan_after(tx, run, finished_at)?;
            }
            Ok(finished)
        })
    }
}

/// How a run looks whose last step ended with a result that is not written yet. What follows if
/// it `has_more` steps is decided when it is.
fn until_written(
    run: &ProductWorkflowRun,
    result: &StepResult,
    has_more: bool,
) -> ProductWorkflowRun {
    let mut run = run.clone();
    let status = match result.outcome {
        StepOutcome::Completed => ProductWorkflowRunStatus::Completed,
        StepOutcome::WaitsForAnswer | StepOutcome::CostLimit => ProductWorkflowRunStatus::Waiting,
        StepOutcome::Failed => ProductWorkflowRunStatus::Failed,
        StepOutcome::Cancelled => ProductWorkflowRunStatus::Cancelled,
        StepOutcome::Interrupted => ProductWorkflowRunStatus::Interrupted,
    };
    if let Some(step) = run.steps.last_mut() {
        step.status = status;
        step.finished_at = result.finished_at;
        step.summary = result.summary.clone();
        step.error = result.error.clone();
    }
    if !has_more {
        run.status = status;
    }
    run
}

/// A step being executed. It counts as interrupted if the execution panics.
struct RunningStep<'a> {
    service: &'a AutomationService,
    run: &'a ProductWorkflowRun,
    step: &'a WorkflowStepRun,
    finished: bool,
}

impl Drop for RunningStep<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.service.finish_step(self.run, self.step, interrupted());
        }
    }
}

/// The result of a step that nobody watched, by what its log says.
/// Fails if the database may give the log later.
fn settled(logged: Result<Option<StepResult>, HarnessError>) -> Result<StepResult, HarnessError> {
    match logged {
        Ok(result) => Ok(result.unwrap_or_else(interrupted)),
        Err(error @ HarnessError::Persistence(_)) => Err(error),
        Err(error) => Ok(failed(failure_of(&error), StepOutcome::Failed)),
    }
}

fn interrupted() -> StepResult {
    StepResult {
        error: None,
        ..failed(String::new(), StepOutcome::Interrupted)
    }
}

fn is_queued(run: &ProductWorkflowRun) -> bool {
    run.steps
        .last()
        .is_some_and(|step| step.status == ProductWorkflowRunStatus::Queued)
}

/// The step of a run that was ended while a turn may have been at work for it.
fn turn_at_work((mut run, at_work): (ProductWorkflowRun, bool)) -> Option<WorkflowStepRun> {
    run.steps.pop().filter(|_| at_work)
}

fn stop_turn(step: &WorkflowStepRun, agent: &impl StepAgent) -> Result<(), HarnessError> {
    match agent.end_turn(step) {
        Err(HarnessError::Storage(ProductError::NotFound { .. })) => Ok(()),
        ended => ended,
    }
}

pub(crate) fn conversation_of(run: &ProductWorkflowRun) -> Option<&ConversationId> {
    run.steps.last()?.conversation_id.as_ref()
}

fn cost_of(step: &WorkflowStepRun, agent: &impl StepAgent) -> Option<u64> {
    let spent = agent.spent(step.conversation_id.as_ref()?)?;
    Some(spent.saturating_sub(step.cost_before?))
}

fn is_open(task: &ProductTask) -> bool {
    !task.archived
        && !matches!(
            task.status,
            ProductTaskStatus::Done | ProductTaskStatus::Cancelled
        )
}

/// The task an event is to start a run for, if that still makes sense.
fn startable(
    tx: &ProductTx<'_>,
    automation: &AutomationSpec,
    trigger: &WorkflowTrigger,
) -> ProductResult<Option<ProductTask>> {
    let Some(task) = tx.task(&trigger.task_id)? else {
        return Ok(None);
    };
    let holds = match automation.on_event {
        _ if !automation.enabled => false,
        Some(TaskEvent::Ready) => {
            is_open(&task) && readiness(&task, &tx.project_tasks(&task.project_id)?).can_start
        }
        Some(TaskEvent::Done) => task.status == ProductTaskStatus::Done,
        None => false,
    };
    Ok(holds.then_some(task))
}

fn new_run(
    tx: &ProductTx<'_>,
    automation: &AutomationSpec,
    definition: &WorkflowDefinition,
    task: Option<&ProductTask>,
    trigger: Option<&WorkflowTrigger>,
    ceiling: LiliaPermissionMode,
) -> ProductResult<ProductWorkflowRun> {
    let project = automation.project_id.as_deref();
    let project = project.and_then(|id| ProjectId::new(id).ok());
    let ceiling = automation.permission_mode.unwrap_or(ceiling);
    Ok(ProductWorkflowRun {
        id: WorkflowRunId::new(format!("run-{}-{}", automation.id, Uuid::new_v4()))?,
        workflow_id: WorkflowId::new(automation.id.clone())?,
        workflow_version: automation.version,
        name: automation.name.clone(),
        status: ProductWorkflowRunStatus::Running,
        project_id: task.map(|task| task.project_id.clone()).or(project),
        task_id: task.map(|task| task.id.clone()),
        permission_mode: Some(ceiling.as_str().into()),
        cost_limit_cents: automation.cost_limit_cents,
        agents: match task {
            Some(task) => agents_for(tx, definition, task)?,
            None => BTreeMap::new(),
        },
        step_agents: agent_steps(definition)
            .filter_map(|(_, step, agent)| Some((step.id.clone(), agent.agent.clone()?)))
            .collect(),
        chain_depth: trigger.map_or(0, |trigger| trigger.chain_depth),
        steps: Vec::new(),
    })
}

/// The agents of the roles that `definition` has, as they are for the task now.
fn agents_for(
    tx: &ProductTx<'_>,
    definition: &WorkflowDefinition,
    task: &ProductTask,
) -> ProductResult<BTreeMap<ProductRole, String>> {
    let mut agents = role_agents(&tx.task_assignments(&task.id)?);
    agents.retain(|role, _| agent_steps(definition).any(|(_, _, agent)| agent.role == Some(*role)));
    Ok(agents)
}

/// The agent steps with their places.
fn agent_steps(
    definition: &WorkflowDefinition,
) -> impl Iterator<Item = (usize, &WorkflowStep, &AgentStep)> {
    let steps = definition.steps.iter().enumerate();
    steps.filter_map(|(at, step)| match &step.action {
        WorkflowAction::Agent(agent) => Some((at, step, agent)),
        _ => None,
    })
}

/// The automation may have another agent for the step that is next now, for example because the old
/// one was deleted. It works in the mode that the step has now, unless the run allows less.
fn take_current_step_agent(
    tx: &ProductTx<'_>,
    run: &mut ProductWorkflowRun,
    agents: &impl StepAgent,
) -> ProductResult<()> {
    let Some(stored) = tx.workflow(run.workflow_id.as_str())? else {
        return Ok(());
    };
    let Some(next) = run.steps.last().map(|step| step.step_id.clone()) else {
        return Ok(());
    };
    let automation = workflow_to_spec(&stored);
    if automation.on_event.is_some() {
        // Now the roles of a task say who works.
        return Ok(());
    }
    let definition = automation.definition();
    let mut steps = agent_steps(&definition);
    let Some((_, _, agent)) = steps.find(|(_, step, _)| step.id == next) else {
        return Ok(());
    };
    let before = run.clone();
    match &agent.agent {
        Some(agent) => run.step_agents.insert(next, agent.clone()),
        None => run.step_agents.remove(&next),
    };
    let chosen = agent.permission_mode.as_deref();
    let chosen = chosen.and_then(LiliaPermissionMode::from_str_lossy);
    let mode = chosen.unwrap_or_else(|| {
        let shared = conversation_of(run).filter(|_| automation.steps.is_empty());
        let unset = automation.permission_mode;
        let unset = unset.unwrap_or_else(|| agents.permission_ceiling(shared));
        let own = agent.agent.as_deref();
        let own = own.and_then(|name| agents.mode_of_agent(name));
        own.map_or(unset, |own| unset.at_most(own))
    });
    if let Some(attempt) = run.steps.last_mut() {
        let limit = attempt.at_most_mode.as_deref();
        let limit = limit.and_then(LiliaPermissionMode::from_str_lossy);
        let limit = limit.map_or(mode, |limit| limit.at_most(mode));
        attempt.at_most_mode = Some(limit.as_str().into());
    }
    tx.update_workflow_run(&before, run)
}

/// Why the run cannot be executed, in words for the user.
fn agent_problem(
    definition: &WorkflowDefinition,
    run: &ProductWorkflowRun,
    agent: &impl StepAgent,
) -> Option<String> {
    agent_steps(definition).find_map(|(at, step, action)| {
        let name = run.agent_of(&step.id, action);
        let problem = agent.problem_with(name)?.user_message();
        Some(match action.role {
            _ if run.step_agents.contains_key(&step.id) && definition.steps.len() > 1 => {
                format!("第 {} 步：{problem}", at + 1)
            }
            Some(role) if run.agents.contains_key(&role) => format!("{}：{problem}", role.label()),
            _ => problem.to_owned(),
        })
    })
}

/// Plans when the automation of `run` is due after a step ended at `finished_at`, `None` if that is
/// not known. Does nothing while the run goes on.
fn plan_after(
    tx: &ProductTx<'_>,
    run: &ProductWorkflowRun,
    finished_at: Option<u64>,
) -> ProductResult<()> {
    // What happened is recorded even if the automation cannot be read any more.
    let Ok(Some(stored)) = tx.workflow(run.workflow_id.as_str()) else {
        return Ok(());
    };
    if run.status == ProductWorkflowRunStatus::Running {
        return Ok(());
    }
    let started_at = run
        .steps
        .last()
        .map_or(0, |step| step.started_at.max(0) as u64);
    let mut updated = stored.clone();
    update_payload(&mut updated, |payload, enabled| match finished_at {
        // Older versions started others while one waited, so this may be long ago.
        Some(at) if payload.last_run_at_ms > Some(at) => {}
        Some(at) => {
            payload.last_run_at_ms = Some(at);
            payload.next_run_at_ms = payload.next_run_after(enabled, at);
        }
        None => {
            payload.last_run_at_ms = payload.last_run_at_ms.max(Some(started_at));
            // Versions that recorded runs as entities planned the next one only at the end.
            if payload.next_run_at_ms.is_none_or(|next| next <= started_at) {
                payload.next_run_at_ms = payload.next_run_after(enabled, now_unix_ms());
            }
        }
    });
    tx.update_workflow(&stored, updated)
}

/// Stores an automation as the user wants it from now on. What happened before still starts the one
/// it was.
fn change_automation(
    tx: &ProductTx<'_>,
    stored: &ProductWorkflow,
    workflow: ProductWorkflow,
    waits_for_events: bool,
) -> ProductResult<ProductWorkflow> {
    read_events(tx)?;
    if !waits_for_events {
        while let Some(trigger) = tx.next_trigger(stored.id.as_str())? {
            tx.settle_trigger(&trigger, None)?;
        }
    }
    tx.update_workflow(stored, workflow)?;
    tx.workflow(stored.id.as_str())?
        .ok_or_else(|| not_found(stored.id.as_str()))
}

/// Notes what the events since the last call are to start.
fn read_events(tx: &ProductTx<'_>) -> ProductResult<()> {
    while workflow::read_trigger_events(tx, |workflow, signal, task| {
        let automation = workflow_to_spec(workflow);
        let is_in_project = automation
            .project_id
            .is_none_or(|project| project == task.project_id.as_str());
        is_in_project && automation.on_event == Some(signal.event)
    })? {}
    Ok(())
}

fn with_clock<T>(now_ms: u64, decide: impl FnOnce(&WorkflowClock<'_>) -> T) -> T {
    decide(&WorkflowClock {
        now: now_ms as i64,
        next_minute_of_day: &|minute, timezone| {
            let cron = format!("{} {} * * *", minute % 60, minute / 60);
            let next = next_cron_run_after_ms_in_timezone(&cron, now_ms, timezone);
            next.ok().map(|at| at as i64)
        },
    })
}

fn refused(message: &str) -> ProductError {
    ProductError::InvalidState {
        message: message.into(),
    }
}

fn not_found(id: &str) -> ProductError {
    ProductError::NotFound {
        entity: "workflow".into(),
        id: id.into(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl AutomationSpec {
    fn definition(&self) -> WorkflowDefinition {
        definition_of(&self.steps, &self.prompt, self.permission_mode)
    }

    /// Where every run takes place if the automation has no steps.
    fn shared_conversation(&self) -> Option<ConversationId> {
        let id = self.conversation_id.as_deref();
        id.filter(|_| self.steps.is_empty())
            .and_then(|id| ConversationId::new(id).ok())
    }
}

fn definition_of(
    steps: &[WorkflowStep],
    prompt: &str,
    permission_mode: Option<LiliaPermissionMode>,
) -> WorkflowDefinition {
    let permission_mode = permission_mode.map(|mode| mode.as_str().to_owned());
    if !steps.is_empty() {
        let mut steps = steps.to_vec();
        for step in &mut steps {
            if let WorkflowAction::Agent(agent) = &mut step.action
                && agent.permission_mode.is_none()
            {
                agent.permission_mode.clone_from(&permission_mode);
            }
        }
        return WorkflowDefinition { steps };
    }
    WorkflowDefinition {
        steps: vec![WorkflowStep {
            id: AGENT_STEP.into(),
            name: String::new(),
            action: WorkflowAction::Agent(AgentStep {
                prompt: prompt.to_owned(),
                permission_mode,
                ..AgentStep::default()
            }),
        }],
    }
}

fn run_record(run: &ProductWorkflowRun) -> Option<AutomationRunRecord> {
    let first: &WorkflowStepRun = run.steps.first()?;
    let last = run.steps.last()?;
    // Hosts tell the user that a run waits for an approval.
    let status = match last.waits_for {
        Some(StepWait::Event | StepWait::Retry) => ProductWorkflowRunStatus::Running,
        _ => run.status,
    };
    Some(AutomationRunRecord {
        run_id: run.id.as_str().to_owned(),
        automation_id: run.workflow_id.as_str().to_owned(),
        conversation_id: last
            .conversation_id
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        status,
        run_status: match last.status {
            // It starts once its conversation is free.
            ProductWorkflowRunStatus::Queued => AutomationRunStatus::Queued,
            _ => AutomationRunStatus::from_product_status(status),
        },
        started_at_ms: first.started_at.max(0) as u64,
        finished_at_ms: last.finished_at.map(|at| at.max(0) as u64),
        summary: last.summary.clone(),
        error: match last.status {
            ProductWorkflowRunStatus::Interrupted => Some(INTERRUPTED.to_owned()),
            _ => last.error.clone(),
        },
    })
}

fn conversation_of_automation(automations: &[AutomationSpec], id: &str) -> Option<ConversationId> {
    let mut all = automations.iter();
    all.find(|one| one.id == id)?.shared_conversation()
}

fn is_automation_due(auto: &AutomationSpec, now_ms: u64) -> bool {
    if !auto.enabled || auto.on_event.is_some() {
        return false;
    }
    match auto.next_run_at_ms {
        Some(next_ms) => now_ms >= next_ms,
        None => match auto.last_run_at_ms {
            Some(last_ms) => {
                if let Some(ref expr) = auto.cron_expr
                    && let Ok(next) =
                        next_cron_run_after_ms_in_timezone(expr, last_ms, auto.timezone.as_deref())
                {
                    now_ms >= next
                } else {
                    now_ms.saturating_sub(last_ms)
                        >= auto.interval_secs.max(1).saturating_mul(1_000)
                }
            }
            None => true,
        },
    }
}

fn compute_next_run_ms(
    cron_expr: Option<&str>,
    timezone: Option<&str>,
    interval_secs: u64,
    last_run_at_ms: Option<u64>,
    now_ms: u64,
) -> Result<u64, HarnessError> {
    if let Some(expr) = cron_expr {
        let anchor = last_run_at_ms.unwrap_or(now_ms);
        return next_cron_run_after_ms_in_timezone(expr, anchor, timezone);
    }
    Ok(last_run_at_ms
        .map(|last| last.saturating_add(interval_secs.max(1).saturating_mul(1_000)))
        .unwrap_or(now_ms))
}

impl WorkflowDefinitionPayload {
    fn definition(&self) -> WorkflowDefinition {
        definition_of(&self.steps, &self.prompt, self.permission_mode)
    }

    fn schedule(&self) -> impl PartialEq + '_ {
        (
            self.interval_secs.max(1),
            &self.cron_expr,
            &self.timezone,
            self.once_at_ms,
            self.on_event,
        )
    }

    /// When the automation is due after the user created it or changed when it runs, at `now_ms`.
    /// When it ran before does not count any more.
    fn first_run_after_change(
        &self,
        enabled: bool,
        now_ms: u64,
        is_new: bool,
    ) -> ProductResult<Option<u64>> {
        if !enabled || self.on_event.is_some() {
            return Ok(None);
        }
        if let Some(at) = self.once_at_ms {
            if at <= now_ms {
                return Err(refused("运行时间已经过去，请重新选择。"));
            }
            return Ok(Some(at));
        }
        compute_next_run_ms(
            self.cron_expr.as_deref(),
            self.timezone.as_deref(),
            self.interval_secs.max(1),
            (!is_new).then_some(now_ms),
            now_ms,
        )
        .map(Some)
        .map_err(|error| refused(&error.user_message()))
    }

    /// When the automation is due after a run at `at_ms`. `None` if it is not `enabled` or not to
    /// run again by itself. One that is to run once is enabled until it does.
    fn next_run_after(&self, enabled: bool, at_ms: u64) -> Option<u64> {
        if enabled && self.once_at_ms.is_some() {
            return self.once_at_ms;
        }
        let interval_secs = self.interval_secs.max(1);
        (enabled && self.on_event.is_none()).then(|| {
            compute_next_run_ms(
                self.cron_expr.as_deref(),
                self.timezone.as_deref(),
                interval_secs,
                Some(at_ms),
                at_ms,
            )
            .unwrap_or_else(|_| at_ms.saturating_add(interval_secs.saturating_mul(1_000)))
        })
    }
}

/// `change` also gets whether the automation is enabled.
fn update_payload(
    workflow: &mut ProductWorkflow,
    change: impl FnOnce(&mut WorkflowDefinitionPayload, bool),
) {
    if is_unreadable(workflow) {
        return;
    }
    let mut payload = parse_definition_payload(workflow.definition_ref.as_deref());
    change(
        &mut payload,
        workflow.status == ProductWorkflowStatus::Published,
    );
    if let Ok(encoded) = encode(&payload) {
        workflow.definition_ref = Some(encoded);
    }
}

fn is_enabled(workflow: &ProductWorkflow) -> bool {
    workflow.status == ProductWorkflowStatus::Published
}

/// Whether it has settings that this version cannot read. They must not be written over.
fn is_unreadable(workflow: &ProductWorkflow) -> bool {
    let text = workflow
        .definition_ref
        .as_deref()
        .unwrap_or_default()
        .trim();
    let interval = text.strip_prefix("interval:");
    let is_interval = interval.is_some_and(|secs| secs.trim().parse::<u64>().is_ok());
    !text.is_empty()
        && !is_interval
        && serde_json::from_str::<WorkflowDefinitionPayload>(text).is_err()
}

fn encode(payload: &WorkflowDefinitionPayload) -> ProductResult<String> {
    serde_json::to_string(payload).map_err(|error| refused(&error.to_string()))
}

fn workflow_to_spec(wf: &ProductWorkflow) -> AutomationSpec {
    let payload = parse_definition_payload(wf.definition_ref.as_deref());
    AutomationSpec {
        id: wf.id.as_str().to_owned(),
        name: wf.name.clone(),
        prompt: payload.prompt,
        interval_secs: payload.interval_secs.max(1),
        cron_expr: payload.cron_expr,
        timezone: payload.timezone,
        permission_mode: payload.permission_mode,
        cost_limit_cents: payload.cost_limit_cents,
        project_id: payload.project_id,
        conversation_id: payload.conversation_id,
        steps: payload.steps,
        once_at_ms: payload.once_at_ms,
        on_event: payload.on_event,
        skip_missed: payload.skip_missed,
        enabled: wf.status == ProductWorkflowStatus::Published,
        version: wf.version,
        last_run_at_ms: payload.last_run_at_ms,
        next_run_at_ms: payload.next_run_at_ms,
    }
}

fn parse_definition_payload(raw: Option<&str>) -> WorkflowDefinitionPayload {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return WorkflowDefinitionPayload {
            interval_secs: 3600,
            interval_ms: 3_600_000,
            ..Default::default()
        };
    };
    if let Some(secs_str) = text.strip_prefix("interval:")
        && let Ok(secs) = secs_str.trim().parse::<u64>()
    {
        return WorkflowDefinitionPayload {
            interval_secs: secs.max(1),
            interval_ms: secs.max(1).saturating_mul(1_000),
            ..Default::default()
        };
    }
    let mut parsed: WorkflowDefinitionPayload = serde_json::from_str(text).unwrap_or_default();
    if parsed.interval_secs == 0 && parsed.interval_ms > 0 {
        parsed.interval_secs = parsed.interval_ms.div_ceil(1_000).max(1);
    }
    if parsed.interval_secs == 0 {
        parsed.interval_secs = 3600;
    }
    if parsed.interval_ms == 0 {
        parsed.interval_ms = parsed.interval_secs.saturating_mul(1_000);
    }
    parsed
}

const fn default_true() -> bool {
    true
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Debug)]
pub struct CronSchedule {
    minutes: [bool; 60],
    hours: [bool; 24],
    days: [bool; 32],
    months: [bool; 13],
    weekdays: [bool; 7],
    dom_any: bool,
    dow_any: bool,
}

impl CronSchedule {
    pub fn parse(expr: &str) -> Result<Self, HarnessError> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(HarnessError::Agent(format!("无法识别运行时间“{expr}”。")));
        }
        let (min_vals, _) = parse_cron_field(fields[0], 0, 59, CronFieldKind::Numeric)?;
        let (hour_vals, _) = parse_cron_field(fields[1], 0, 23, CronFieldKind::Numeric)?;
        let (day_vals, dom_any) = parse_cron_field(fields[2], 1, 31, CronFieldKind::Numeric)?;
        let (month_vals, _) = parse_cron_field(fields[3], 1, 12, CronFieldKind::Month)?;
        let (dow_vals, dow_any) = parse_cron_field(fields[4], 0, 7, CronFieldKind::Weekday)?;

        let mut minutes = [false; 60];
        for v in min_vals {
            minutes[v] = true;
        }
        let mut hours = [false; 24];
        for v in hour_vals {
            hours[v] = true;
        }
        let mut days = [false; 32];
        for v in day_vals {
            days[v] = true;
        }
        let mut months = [false; 13];
        for v in month_vals {
            months[v] = true;
        }
        let mut weekdays = [false; 7];
        for v in dow_vals {
            weekdays[v % 7] = true;
        }
        Ok(Self {
            minutes,
            hours,
            days,
            months,
            weekdays,
            dom_any,
            dow_any,
        })
    }

    pub fn matches_unix_minute(&self, unix_minute: u64) -> bool {
        self.matches_shifted_minute(unix_minute as i64)
    }

    fn matches_shifted_minute(&self, shifted_minute: i64) -> bool {
        let minute = shifted_minute.rem_euclid(60) as usize;
        let total_hours = shifted_minute.div_euclid(60);
        let hour = total_hours.rem_euclid(24) as usize;
        let days_since_epoch = total_hours.div_euclid(24);
        // 1970-01-01 was Thursday (dow = 4).
        let dow = (((days_since_epoch + 4).rem_euclid(7)) as usize) % 7;
        let (year_day, month, day) = civil_from_days(days_since_epoch);
        let _ = year_day;
        if !self.minutes[minute] || !self.hours[hour] || !self.months[month] {
            return false;
        }
        let dom_match = self.days[day];
        let dow_match = self.weekdays[dow];
        if !self.dom_any && !self.dow_any {
            dom_match || dow_match
        } else {
            dom_match && dow_match
        }
    }

    /// Evaluates the next matching cron timestamp after `after_ms` in the **local system timezone**.
    pub fn next_after_ms(&self, after_ms: u64) -> Result<u64, HarnessError> {
        self.next_after_ms_in_timezone(after_ms, None)
    }

    /// Evaluates the next matching cron timestamp after `after_ms` in an explicit `timezone`
    /// (`None` / `"local"` defaults to the local system timezone; `"UTC"`, `"+08:00"`, `"-05:00"`,
    /// and common IANA zone names supported).
    pub fn next_after_ms_in_timezone(
        &self,
        after_ms: u64,
        timezone: Option<&str>,
    ) -> Result<u64, HarnessError> {
        let tz = parse_timezone_spec(timezone)?;
        let mut candidate_minute = (after_ms / 60_000).saturating_add(1);
        let max_minute = candidate_minute.saturating_add(4 * 366 * 24 * 60);
        let mut cached_bucket: u64 = u64::MAX;
        let mut cached_offset_secs: i32 = 0;

        while candidate_minute <= max_minute {
            let offset_secs = match tz {
                CronTimezone::Utc => 0,
                CronTimezone::FixedOffsetSecs(secs) => secs,
                CronTimezone::Local => {
                    // Recompute per 15-minute bucket (never per UTC day!) so DST transitions
                    // at any local hour/half-hour take effect immediately.
                    let bucket = candidate_minute / 15;
                    if bucket != cached_bucket {
                        cached_bucket = bucket;
                        cached_offset_secs =
                            local_timezone_offset_secs((candidate_minute as i64) * 60);
                    }
                    cached_offset_secs
                }
                CronTimezone::IanaDst(zone) => {
                    let bucket = candidate_minute / 15;
                    if bucket != cached_bucket {
                        cached_bucket = bucket;
                        cached_offset_secs = zone.offset_secs_at((candidate_minute as i64) * 60);
                    }
                    cached_offset_secs
                }
            };
            let shifted_minute = (candidate_minute as i64) + (offset_secs as i64) / 60;
            if self.matches_shifted_minute(shifted_minute) {
                return Ok(candidate_minute.saturating_mul(60_000));
            }
            candidate_minute += 1;
        }
        Err(HarnessError::Agent(
            "cron expression did not match any date within 4 years".into(),
        ))
    }

    pub fn next_after_ms_with_offset_secs(
        &self,
        after_ms: u64,
        offset_secs: i32,
    ) -> Result<u64, HarnessError> {
        let mut candidate_minute = (after_ms / 60_000).saturating_add(1);
        let max_minute = candidate_minute.saturating_add(4 * 366 * 24 * 60);
        let offset_mins = (offset_secs as i64) / 60;
        while candidate_minute <= max_minute {
            if self.matches_shifted_minute((candidate_minute as i64) + offset_mins) {
                return Ok(candidate_minute.saturating_mul(60_000));
            }
            candidate_minute += 1;
        }
        Err(HarnessError::Agent(
            "cron expression did not match any date within 4 years".into(),
        ))
    }
}

pub fn validate_cron_expr(expr: &str) -> Result<(), HarnessError> {
    CronSchedule::parse(expr).map(|_| ())
}

pub fn next_cron_run_after_ms(expr: &str, after_ms: u64) -> Result<u64, HarnessError> {
    CronSchedule::parse(expr)?.next_after_ms(after_ms)
}

pub fn next_cron_run_after_ms_in_timezone(
    expr: &str,
    after_ms: u64,
    timezone: Option<&str>,
) -> Result<u64, HarnessError> {
    CronSchedule::parse(expr)?.next_after_ms_in_timezone(after_ms, timezone)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IanaDstRule {
    Us,
    Eu,
    Australia,
    NewZealand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IanaDstZone {
    std_offset_secs: i32,
    rule: IanaDstRule,
}

impl IanaDstZone {
    fn offset_secs_at(self, unix_secs: i64) -> i32 {
        let approx_days = (unix_secs + i64::from(self.std_offset_secs)).div_euclid(86_400);
        let (year, _, _) = civil_from_days(approx_days);
        let is_dst = match self.rule {
            IanaDstRule::Us => {
                // 2nd Sunday of March 02:00 standard -> 1st Sunday of November 02:00 DST (01:00 std)
                let start_day = nth_sunday_of_month(year, 3, 2);
                let end_day = nth_sunday_of_month(year, 11, 1);
                let start_utc = start_day * 86_400 + 2 * 3_600 - i64::from(self.std_offset_secs);
                let end_utc =
                    end_day * 86_400 + 2 * 3_600 - i64::from(self.std_offset_secs + 3_600);
                unix_secs >= start_utc && unix_secs < end_utc
            }
            IanaDstRule::Eu => {
                // Last Sunday of March 01:00 UTC -> Last Sunday of October 01:00 UTC
                let start_utc = last_sunday_of_month(year, 3) * 86_400 + 3_600;
                let end_utc = last_sunday_of_month(year, 10) * 86_400 + 3_600;
                unix_secs >= start_utc && unix_secs < end_utc
            }
            IanaDstRule::Australia => {
                // 1st Sunday of October 02:00 std -> 1st Sunday of April 03:00 DST (02:00 std)
                let end_day = nth_sunday_of_month(year, 4, 1);
                let start_day = nth_sunday_of_month(year, 10, 1);
                let end_utc =
                    end_day * 86_400 + 3 * 3_600 - i64::from(self.std_offset_secs + 3_600);
                let start_utc = start_day * 86_400 + 2 * 3_600 - i64::from(self.std_offset_secs);
                unix_secs < end_utc || unix_secs >= start_utc
            }
            IanaDstRule::NewZealand => {
                // Last Sunday of September 02:00 std -> 1st Sunday of April 03:00 DST (02:00 std)
                let end_day = nth_sunday_of_month(year, 4, 1);
                let start_day = last_sunday_of_month(year, 9);
                let end_utc =
                    end_day * 86_400 + 3 * 3_600 - i64::from(self.std_offset_secs + 3_600);
                let start_utc = start_day * 86_400 + 2 * 3_600 - i64::from(self.std_offset_secs);
                unix_secs < end_utc || unix_secs >= start_utc
            }
        };
        if is_dst {
            self.std_offset_secs + 3_600
        } else {
            self.std_offset_secs
        }
    }
}

fn nth_sunday_of_month(year: i64, month: usize, nth: i64) -> i64 {
    let first_day = days_from_civil(year, month, 1);
    let first_dow = (first_day + 4).rem_euclid(7); // 0 = Sun
    let delta = (7 - first_dow) % 7;
    first_day + delta + (nth - 1) * 7
}

fn last_sunday_of_month(year: i64, month: usize) -> i64 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let last_day = days_from_civil(next_year, next_month, 1) - 1;
    let last_dow = (last_day + 4).rem_euclid(7);
    last_day - last_dow
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CronTimezone {
    Local,
    Utc,
    FixedOffsetSecs(i32),
    IanaDst(IanaDstZone),
}

fn parse_timezone_spec(raw: Option<&str>) -> Result<CronTimezone, HarnessError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(CronTimezone::Local);
    };
    let lower = s.to_ascii_lowercase();
    if lower == "local" {
        return Ok(CronTimezone::Local);
    }
    if matches!(lower.as_str(), "utc" | "z" | "gmt" | "etc/utc" | "etc/gmt") {
        return Ok(CronTimezone::Utc);
    }
    if let Some(etc_rest) = lower.strip_prefix("etc/gmt") {
        // POSIX Etc/GMT sign is inverted (Etc/GMT-8 == +08:00, Etc/GMT+5 == -05:00).
        if let Some(sign) = etc_rest.chars().next().filter(|c| *c == '+' || *c == '-')
            && let Ok(hours) = etc_rest[1..].parse::<i32>()
        {
            let secs = if sign == '-' {
                hours * 3600
            } else {
                -hours * 3600
            };
            if (-14 * 3600..=14 * 3600).contains(&secs) {
                return Ok(CronTimezone::FixedOffsetSecs(secs));
            }
        }
    }
    if let Some(iana) = parse_common_iana_zone(&lower) {
        return Ok(iana);
    }
    let trimmed = lower
        .strip_prefix("utc")
        .or_else(|| lower.strip_prefix("gmt"))
        .unwrap_or(&lower)
        .trim();
    if let Some(sign) = trimmed.chars().next().filter(|c| *c == '+' || *c == '-') {
        let mult = if sign == '-' { -1 } else { 1 };
        let digits = trimmed[1..].trim();
        let (hours, mins) = if let Some((h, m)) = digits.split_once(':') {
            (
                h.parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("无法识别时区“{s}”。")))?,
                m.parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("无法识别时区“{s}”。")))?,
            )
        } else if digits.len() == 4 {
            (
                digits[..2]
                    .parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("无法识别时区“{s}”。")))?,
                digits[2..]
                    .parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("无法识别时区“{s}”。")))?,
            )
        } else {
            (
                digits
                    .parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("无法识别时区“{s}”。")))?,
                0,
            )
        };
        if !(0..=14).contains(&hours) || !(0..=59).contains(&mins) || (hours == 14 && mins > 0) {
            return Err(HarnessError::Agent(format!("无法识别时区“{s}”。")));
        }
        return Ok(CronTimezone::FixedOffsetSecs(
            mult * (hours * 3600 + mins * 60),
        ));
    }
    Err(HarnessError::Agent(format!("无法识别时区“{s}”。")))
}

fn parse_common_iana_zone(lower: &str) -> Option<CronTimezone> {
    match lower {
        "asia/shanghai" | "asia/chongqing" | "asia/harbin" | "asia/urumqi" | "asia/hong_kong"
        | "asia/taipei" | "asia/singapore" | "asia/kuala_lumpur" | "asia/manila"
        | "australia/perth" => Some(CronTimezone::FixedOffsetSecs(8 * 3600)),
        "asia/tokyo" | "asia/seoul" => Some(CronTimezone::FixedOffsetSecs(9 * 3600)),
        "asia/kolkata" | "asia/calcutta" => Some(CronTimezone::FixedOffsetSecs(5 * 3600 + 1800)),
        "asia/dubai" => Some(CronTimezone::FixedOffsetSecs(4 * 3600)),
        "asia/bangkok" | "asia/jakarta" | "asia/ho_chi_minh" => {
            Some(CronTimezone::FixedOffsetSecs(7 * 3600))
        }
        "america/phoenix" => Some(CronTimezone::FixedOffsetSecs(-7 * 3600)),
        "pacific/honolulu" => Some(CronTimezone::FixedOffsetSecs(-10 * 3600)),
        "america/new_york" | "america/toronto" | "america/detroit" => {
            Some(CronTimezone::IanaDst(IanaDstZone {
                std_offset_secs: -5 * 3600,
                rule: IanaDstRule::Us,
            }))
        }
        "america/chicago" | "america/winnipeg" => Some(CronTimezone::IanaDst(IanaDstZone {
            std_offset_secs: -6 * 3600,
            rule: IanaDstRule::Us,
        })),
        "america/denver" | "america/edmonton" => Some(CronTimezone::IanaDst(IanaDstZone {
            std_offset_secs: -7 * 3600,
            rule: IanaDstRule::Us,
        })),
        "america/los_angeles" | "america/vancouver" => Some(CronTimezone::IanaDst(IanaDstZone {
            std_offset_secs: -8 * 3600,
            rule: IanaDstRule::Us,
        })),
        "america/anchorage" => Some(CronTimezone::IanaDst(IanaDstZone {
            std_offset_secs: -9 * 3600,
            rule: IanaDstRule::Us,
        })),
        "europe/london" | "europe/dublin" | "europe/lisbon" => {
            Some(CronTimezone::IanaDst(IanaDstZone {
                std_offset_secs: 0,
                rule: IanaDstRule::Eu,
            }))
        }
        "europe/paris" | "europe/berlin" | "europe/rome" | "europe/madrid" | "europe/amsterdam"
        | "europe/zurich" | "europe/brussels" | "europe/vienna" | "europe/warsaw" => {
            Some(CronTimezone::IanaDst(IanaDstZone {
                std_offset_secs: 3600,
                rule: IanaDstRule::Eu,
            }))
        }
        "europe/athens" | "europe/helsinki" | "europe/bucharest" => {
            Some(CronTimezone::IanaDst(IanaDstZone {
                std_offset_secs: 2 * 3600,
                rule: IanaDstRule::Eu,
            }))
        }
        "australia/sydney" | "australia/melbourne" => Some(CronTimezone::IanaDst(IanaDstZone {
            std_offset_secs: 10 * 3600,
            rule: IanaDstRule::Australia,
        })),
        "pacific/auckland" => Some(CronTimezone::IanaDst(IanaDstZone {
            std_offset_secs: 12 * 3600,
            rule: IanaDstRule::NewZealand,
        })),
        _ => None,
    }
}

fn days_from_civil(year: i64, month: usize, day: usize) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Returns the local system timezone offset in seconds east of UTC for `unix_secs`.
pub fn local_timezone_offset_secs(unix_secs: i64) -> i32 {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Clone, Copy, Default)]
        struct WinSystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SystemTimeToTzSpecificLocalTime(
                lp_time_zone_information: *const core::ffi::c_void,
                lp_universal_time: *const WinSystemTime,
                lp_local_time: *mut WinSystemTime,
            ) -> i32;
        }
        let days = unix_secs.div_euclid(86_400);
        let rem = unix_secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        let utc_st = WinSystemTime {
            year: year as u16,
            month: month as u16,
            day_of_week: 0,
            day: day as u16,
            hour: (rem / 3_600) as u16,
            minute: ((rem % 3_600) / 60) as u16,
            second: (rem % 60) as u16,
            milliseconds: 0,
        };
        let mut local_st = WinSystemTime::default();
        let ok =
            unsafe { SystemTimeToTzSpecificLocalTime(core::ptr::null(), &utc_st, &mut local_st) };
        if ok != 0 {
            let local_days = days_from_civil(
                i64::from(local_st.year),
                usize::from(local_st.month),
                usize::from(local_st.day),
            );
            let local_secs = local_days * 86_400
                + i64::from(local_st.hour) * 3_600
                + i64::from(local_st.minute) * 60
                + i64::from(local_st.second);
            return (local_secs - unix_secs) as i32;
        }
        0
    }
    #[cfg(unix)]
    {
        use std::ffi::{c_char, c_int, c_long};
        #[repr(C)]
        struct Tm {
            tm_sec: c_int,
            tm_min: c_int,
            tm_hour: c_int,
            tm_mday: c_int,
            tm_mon: c_int,
            tm_year: c_int,
            tm_wday: c_int,
            tm_yday: c_int,
            tm_isdst: c_int,
            _gmtoff: c_long,
            _zone: *const c_char,
        }
        unsafe extern "C" {
            fn localtime_r(timep: *const c_long, result: *mut Tm) -> *mut Tm;
        }
        let Some(time_val) = c_long::try_from(unix_secs).ok() else {
            return 0;
        };
        let mut tm = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            _gmtoff: 0,
            _zone: core::ptr::null(),
        };
        let ptr = unsafe { localtime_r(&time_val, &mut tm) };
        if !ptr.is_null() {
            let local_days = days_from_civil(
                i64::from(tm.tm_year) + 1900,
                (tm.tm_mon + 1).max(1) as usize,
                tm.tm_mday.max(1) as usize,
            );
            let local_secs = local_days * 86_400
                + i64::from(tm.tm_hour) * 3_600
                + i64::from(tm.tm_min) * 60
                + i64::from(tm.tm_sec);
            return (local_secs - unix_secs) as i32;
        }
        0
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = unix_secs;
        0
    }
}

#[derive(Clone, Copy)]
enum CronFieldKind {
    Numeric,
    Month,
    Weekday,
}

fn parse_cron_field(
    raw: &str,
    min: usize,
    max: usize,
    kind: CronFieldKind,
) -> Result<(Vec<usize>, bool), HarnessError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HarnessError::Agent("请填写运行时间。".into()));
    }
    let mut is_wildcard = false;
    let mut values = Vec::new();
    for part in trimmed.split(',') {
        let part = part.trim();
        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let s = rhs
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| {
                        HarnessError::Agent(format!("无法识别运行时间中的“{part}”。"))
                    })?;
                (lhs.trim(), s)
            }
            None => (part, 1usize),
        };
        if range_part == "*" {
            if step == 1 {
                is_wildcard = true;
            }
            let mut v = min;
            while v <= max {
                values.push(v);
                v += step;
            }
        } else if let Some((start_s, end_s)) = range_part.split_once('-') {
            let start = parse_cron_atom(start_s, min, max, kind)?;
            let end = parse_cron_atom(end_s, min, max, kind)?;
            if start > end {
                return Err(HarnessError::Agent(format!(
                    "无法识别运行时间中的“{part}”。"
                )));
            }
            let mut v = start;
            while v <= end {
                values.push(v);
                v += step;
            }
        } else {
            let val = parse_cron_atom(range_part, min, max, kind)?;
            if step > 1 {
                let mut v = val;
                while v <= max {
                    values.push(v);
                    v += step;
                }
            } else {
                values.push(val);
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    if values.is_empty() {
        return Err(HarnessError::Agent(format!(
            "无法识别运行时间中的“{raw}”。"
        )));
    }
    Ok((values, is_wildcard))
}

fn parse_cron_atom(
    raw: &str,
    min: usize,
    max: usize,
    kind: CronFieldKind,
) -> Result<usize, HarnessError> {
    let token = raw.trim().to_ascii_lowercase();
    let val = match kind {
        CronFieldKind::Month => match token.as_str() {
            "jan" => 1,
            "feb" => 2,
            "mar" => 3,
            "apr" => 4,
            "may" => 5,
            "jun" => 6,
            "jul" => 7,
            "aug" => 8,
            "sep" => 9,
            "oct" => 10,
            "nov" => 11,
            "dec" => 12,
            _ => token
                .parse::<usize>()
                .map_err(|_| HarnessError::Agent(format!("无法识别运行时间中的“{raw}”。")))?,
        },
        CronFieldKind::Weekday => match token.as_str() {
            "sun" => 0,
            "mon" => 1,
            "tue" => 2,
            "wed" => 3,
            "thu" => 4,
            "fri" => 5,
            "sat" => 6,
            _ => token
                .parse::<usize>()
                .map_err(|_| HarnessError::Agent(format!("无法识别运行时间中的“{raw}”。")))?,
        },
        CronFieldKind::Numeric => token
            .parse::<usize>()
            .map_err(|_| HarnessError::Agent(format!("无法识别运行时间中的“{raw}”。")))?,
    };
    if val < min || val > max {
        return Err(HarnessError::Agent(format!(
            "无法识别运行时间中的“{raw}”。"
        )));
    }
    Ok(val)
}

/// Howard Hinnant civil-from-days algorithm returning `(year, month 1..=12, day 1..=31)`.
fn civil_from_days(z: i64) -> (i64, usize, usize) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as usize, d as usize)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    /// Answers with a function. Conversations cost nothing and are never busy.
    struct Agent<F> {
        answer: F,
        gives_logs: bool,
    }

    impl<F> StepAgent for Agent<F>
    where
        F: Fn(&StepWork<'_>) -> Result<StepResult, HarnessError>,
    {
        fn stops_until_now(&self) -> StopMark {
            StopMark::BEFORE_ALL
        }

        fn permission_ceiling(&self, _: Option<&ConversationId>) -> LiliaPermissionMode {
            LiliaPermissionMode::Ask
        }

        fn mode_of_agent(&self, _: &str) -> Option<LiliaPermissionMode> {
            None
        }

        fn problem_with(&self, _: Option<&str>) -> Option<AgentProblem> {
            None
        }

        fn spent(&self, _: &ConversationId) -> Option<u64> {
            Some(0)
        }

        fn run(&self, work: &StepWork<'_>) -> Result<StepResult, HarnessError> {
            (self.answer)(work)
        }

        fn recover(&self, _: &ConversationId) -> Result<(), HarnessError> {
            let missed = || HarnessError::Persistence("simulated".into());
            self.gives_logs.then_some(()).ok_or_else(missed)
        }

        fn waits_for_user(&self, _: &ConversationId) -> bool {
            false
        }

        fn is_busy(&self, _: &ConversationId) -> bool {
            false
        }

        fn turns_since(&self, _: &ConversationId, _: i64) -> Turns {
            Ok(Some(Vec::new()))
        }

        fn logged_result(&self, _: &WorkflowStepRun) -> Result<Option<StepResult>, HarnessError> {
            Ok(None)
        }

        fn end_turn(&self, _: &WorkflowStepRun) -> Result<(), HarnessError> {
            Ok(())
        }
    }

    fn agent(answer: impl Fn(&StepWork<'_>) -> Result<StepResult, HarnessError>) -> impl StepAgent {
        Agent {
            answer,
            gives_logs: true,
        }
    }

    impl AutomationService {
        /// Executes what is due one after the other.
        fn tick(
            &self,
            now_ms: u64,
            agent: &impl StepAgent,
        ) -> Result<Vec<AutomationRunRecord>, HarnessError> {
            let (scheduled, mut failures) = self.take_due(now_ms, agent);
            let mut records = Vec::new();
            for one in scheduled {
                match self.execute_scheduled(one, agent) {
                    Ok(record) => records.extend(record),
                    Err(error) => failures.push(error),
                }
            }
            match failures.pop() {
                Some(error) if records.is_empty() => Err(error),
                _ => Ok(records),
            }
        }
    }

    fn completed(summary: &str) -> StepResult {
        StepResult {
            outcome: StepOutcome::Completed,
            agent_session: None,
            finished_at: None,
            summary: summary.into(),
            error: None,
            cost: None,
            retry_at_most: None,
        }
    }

    fn hourly() -> (Arc<SqliteProductStore>, AutomationService) {
        let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
        let service = AutomationService::new(Arc::clone(&store));
        service.save_automation(input("first prompt")).unwrap();
        (store, service)
    }

    fn input(prompt: &str) -> SaveAutomationInput {
        SaveAutomationInput {
            id: Some("hourly".into()),
            name: "Hourly".into(),
            prompt: prompt.into(),
            interval_secs: 3_600,
            enabled: true,
            ..Default::default()
        }
    }

    fn pinned_prompts(store: &SqliteProductStore) -> Vec<(i64, String)> {
        let db = store.db();
        let conn = db.lock();
        conn.prepare(
            "SELECT workflow_version, json_extract(definition_json, '$.steps[0].prompt')
             FROM workflow_runs AS run
             JOIN workflow_versions AS version
               ON version.workflow_id = run.workflow_id AND version = workflow_version
             ORDER BY workflow_version",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    #[test]
    fn an_edit_during_a_run_changes_only_the_next_run() {
        let (store, service) = hourly();
        let seen = std::cell::RefCell::new(Vec::new());
        let now = now_unix_ms();

        let run = service
            .run_automation_now(
                "hourly",
                now,
                &agent(|work| {
                    let mut edited = input("second prompt");
                    edited.interval_secs = 60;
                    // The conversation of the run is stored before its turn begins.
                    let stored = service.get_automation("hourly").unwrap().unwrap();
                    edited.conversation_id = stored.conversation_id;
                    service.save_automation(edited).unwrap();
                    seen.borrow_mut().push(work.prompt.to_owned());
                    Ok(completed("done"))
                }),
            )
            .unwrap();

        assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
        assert_eq!(
            service.list_automation_runs(None).unwrap(),
            std::slice::from_ref(&run)
        );
        let edited = service.get_automation("hourly").unwrap().unwrap();
        assert_eq!(
            (edited.prompt.as_str(), edited.version),
            ("second prompt", 2)
        );
        assert_eq!(edited.last_run_at_ms, run.finished_at_ms);
        assert_eq!(
            edited.next_run_at_ms,
            run.finished_at_ms.map(|at| at + 60_000)
        );
        assert_eq!(edited.conversation_id, run.conversation_id);
        service
            .run_automation_now(
                "hourly",
                now,
                &agent(|work| {
                    seen.borrow_mut().push(work.prompt.to_owned());
                    Ok(completed("done"))
                }),
            )
            .unwrap();
        assert_eq!(*seen.borrow(), ["first prompt", "second prompt"]);
        assert_eq!(
            pinned_prompts(&store),
            [(1, "first prompt".into()), (2, "second prompt".into())]
        );
    }

    #[test]
    fn switching_an_automation_off_during_a_run_keeps_its_result() {
        let (_, service) = hourly();

        let run = service
            .run_automation_now(
                "hourly",
                now_unix_ms(),
                &agent(|_| {
                    service.toggle_automation("hourly", false).unwrap();
                    Ok(completed("done"))
                }),
            )
            .unwrap();

        assert_eq!(service.list_automation_runs(None).unwrap(), [run]);
        let automation = service.get_automation("hourly").unwrap().unwrap();
        assert_eq!(
            (automation.enabled, automation.next_run_at_ms),
            (false, None)
        );
    }

    #[test]
    fn a_run_is_recorded_with_its_conversation_before_it_does_anything() {
        let (_, service) = hourly();
        let far = now_unix_ms() + 10 * 3_600_000;

        service
            .tick(
                now_unix_ms(),
                &agent(|work| {
                    let [run] = &service.list_automation_runs(None).unwrap()[..] else {
                        panic!("the run is not recorded");
                    };
                    assert_eq!(run.status, ProductWorkflowRunStatus::Running);
                    assert_eq!(
                        run.conversation_id.as_deref(),
                        Some(work.conversation.as_str())
                    );
                    let overlapping = service
                        .tick(far, &agent(|_| panic!("it is still running")))
                        .unwrap();
                    assert!(overlapping.is_empty());
                    let next = service.get_automation("hourly").unwrap().unwrap();
                    assert!(!is_automation_due(&next, far));
                    Ok(completed("done"))
                }),
            )
            .unwrap();

        assert_eq!(service.list_automation_runs(None).unwrap().len(), 1);
    }

    #[test]
    fn a_result_that_comes_too_late_changes_nothing() {
        let (_, service) = hourly();

        let run = service
            .run_automation_now(
                "hourly",
                now_unix_ms(),
                &agent(|_| {
                    assert!(service.recover(&agent(|_| unreachable!())).is_empty());
                    Ok(completed("too late"))
                }),
            )
            .unwrap();

        assert_eq!(run.status, ProductWorkflowRunStatus::Interrupted);
        assert_eq!((run.summary.as_str(), run.finished_at_ms), ("", None));
        assert_eq!(
            service.list_automation_runs(None).unwrap(),
            std::slice::from_ref(&run)
        );
        let automation = service.get_automation("hourly").unwrap().unwrap();
        assert_eq!(automation.last_run_at_ms, Some(run.started_at_ms));
    }

    #[test]
    fn a_step_that_began_after_a_missed_one_is_not_settled_in_its_place() {
        let (_, service) = hourly();
        let step = |id: &str| WorkflowStep {
            id: id.into(),
            name: id.into(),
            action: WorkflowAction::Agent(AgentStep {
                prompt: id.into(),
                ..AgentStep::default()
            }),
        };
        let mut two = input("");
        two.steps = vec![step("first"), step("second")];
        service.save_automation(two).unwrap();
        let missed = std::cell::OnceCell::new();

        let run = service.run_automation_now(
            "hourly",
            now_unix_ms(),
            &agent(|work| {
                if missed.set(work.conversation.clone()).is_ok() {
                    let failing = Agent {
                        answer: |_: &StepWork<'_>| unreachable!(),
                        gives_logs: false,
                    };
                    assert_eq!(service.recover(&failing).len(), 1);
                } else {
                    let first = missed.get().unwrap();
                    let recovered = agent(|_| unreachable!());
                    service.settle_missed(first, &recovered).unwrap();
                }
                Ok(completed("done"))
            }),
        );

        assert_eq!(run.unwrap().status, ProductWorkflowRunStatus::Completed);
        assert!(lock(&service.missed).is_empty());
    }

    #[test]
    fn an_interrupted_run_of_an_older_version_does_not_make_the_automation_due() {
        let (store, service) = hourly();
        let due = service.get_automation("hourly").unwrap().unwrap();
        let running = agent(|_| {
            // Older versions planned the next run only at the end.
            store.transact(|tx| {
                let stored = tx.workflow("hourly")?.unwrap();
                let mut unplanned = stored.clone();
                update_payload(&mut unplanned, |payload, _| {
                    payload.next_run_at_ms = due.next_run_at_ms;
                });
                tx.update_workflow(&stored, unplanned)
            })?;
            assert!(service.recover(&agent(|_| unreachable!())).is_empty());
            Ok(completed("too late"))
        });

        service.tick(now_unix_ms(), &running).unwrap();

        let automation = service.get_automation("hourly").unwrap().unwrap();
        assert!(!is_automation_due(&automation, now_unix_ms()));
    }

    fn sql(store: &SqliteProductStore, statements: &str) {
        store.db().lock().execute_batch(statements).unwrap();
    }

    const FULL_DISK: &str = "CREATE TRIGGER full_disk BEFORE UPDATE OF status ON workflow_steps
                             WHEN old.status = 'running' BEGIN SELECT RAISE(ABORT, 'disk full'); END;";

    #[test]
    fn a_result_that_cannot_be_written_is_written_later_and_the_automation_goes_on() {
        let (store, service) = hourly();
        sql(&store, FULL_DISK);

        let runs = service
            .tick(now_unix_ms(), &agent(|_| Ok(completed("done"))))
            .unwrap();

        let [run] = &runs[..] else {
            panic!("{runs:?}");
        };
        assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
        let later = now_unix_ms() + 2 * 3_600_000;
        let blocked = service
            .tick(later, &agent(|_| panic!("it is not known to have ended")))
            .unwrap();
        assert!(blocked.is_empty());

        sql(&store, "DROP TRIGGER full_disk;");
        let again = service
            .tick(later, &agent(|_| Ok(completed("again"))))
            .unwrap();
        assert_eq!(again.len(), 1);
        let history = service.list_automation_runs(None).unwrap();
        assert_eq!(history[1], *run);
        assert_eq!((history.len(), &history[0]), (2, &again[0]));
    }

    #[test]
    fn an_automation_that_cannot_run_does_not_stop_the_others() {
        let (store, service) = hourly();
        for id in ["another", "zeroth"] {
            let mut other = input(id);
            other.id = Some(id.into());
            other.name = id.into();
            service.save_automation(other).unwrap();
        }
        sql(
            &store,
            "CREATE TRIGGER refused BEFORE INSERT ON workflow_runs WHEN new.workflow_id = 'hourly'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        );

        let runs = service
            .tick(now_unix_ms(), &agent(|_| Ok(completed("done"))))
            .unwrap();

        assert_eq!(runs.len(), 2);
    }

    #[test]
    fn deleting_an_automation_during_a_run_leaves_nothing_behind() {
        let (store, service) = hourly();

        let result = service.run_automation_now(
            "hourly",
            now_unix_ms(),
            &agent(|_| {
                assert!(
                    service
                        .delete_automation("hourly", &agent(|_| unreachable!()))
                        .unwrap()
                );
                Ok(completed("done"))
            }),
        );

        assert!(result.is_err_and(|error| error.is_cancelled()));
        assert!(service.list_automation_runs(None).unwrap().is_empty());
        assert!(service.list_automations().unwrap().is_empty());
        assert!(pinned_prompts(&store).is_empty());
    }

    #[test]
    fn an_automation_deleted_by_an_earlier_one_is_skipped() {
        let (_, service) = hourly();
        let mut second = input("second");
        second.id = Some("second".into());
        second.name = "Second".into();
        service.save_automation(second).unwrap();

        let runs = service
            .tick(
                now_unix_ms(),
                &agent(|_| {
                    service
                        .delete_automation("second", &agent(|_| unreachable!()))
                        .unwrap();
                    Ok(completed("done"))
                }),
            )
            .unwrap();

        assert_eq!(runs.len(), 1);
    }

    #[test]
    fn a_panic_ends_the_run_and_does_not_block_the_next_one() {
        let (_, service) = hourly();
        let panicked = service
            .tick(now_unix_ms(), &agent(|_| panic!("simulated")))
            .unwrap();
        assert_eq!(panicked[0].status, ProductWorkflowRunStatus::Interrupted);

        let next = service.get_automation("hourly").unwrap().unwrap();
        let runs = service
            .tick(
                next.next_run_at_ms.unwrap(),
                &agent(|_| Ok(completed("done"))),
            )
            .unwrap();

        assert_eq!(runs.len(), 1);
        let statuses: Vec<_> = service
            .list_automation_runs(None)
            .unwrap()
            .iter()
            .map(|run| run.status)
            .collect();
        assert_eq!(
            statuses,
            [
                ProductWorkflowRunStatus::Completed,
                ProductWorkflowRunStatus::Interrupted
            ]
        );
    }

    type End = fn() -> Result<StepResult, HarnessError>;

    struct HeldTurn {
        automation: String,
        conversation: ConversationId,
        end: Option<End>,
    }

    /// Works until a test lets it go or the turn is ended.
    #[derive(Clone)]
    struct HeldAgent {
        started: mpsc::Sender<String>,
        turns: Arc<(Mutex<Vec<HeldTurn>>, Condvar)>,
    }

    impl HeldAgent {
        fn end(&self, which: impl Fn(&HeldTurn) -> bool, end: End) {
            let mut turns = lock(&self.turns.0);
            let turn = turns.iter_mut().find(|turn| which(turn));
            turn.expect("it is at work").end = Some(end);
            self.turns.1.notify_all();
        }

        fn let_go(&self, automation: &str, end: End) {
            self.end(|turn| turn.automation == automation, end);
        }
    }

    impl StepAgent for HeldAgent {
        fn stops_until_now(&self) -> StopMark {
            StopMark::BEFORE_ALL
        }

        fn permission_ceiling(&self, _: Option<&ConversationId>) -> LiliaPermissionMode {
            LiliaPermissionMode::Ask
        }

        fn mode_of_agent(&self, _: &str) -> Option<LiliaPermissionMode> {
            None
        }

        fn problem_with(&self, _: Option<&str>) -> Option<AgentProblem> {
            None
        }

        fn spent(&self, _: &ConversationId) -> Option<u64> {
            Some(0)
        }

        fn run(&self, work: &StepWork<'_>) -> Result<StepResult, HarnessError> {
            let automation = work.run.workflow_id.as_str().to_owned();
            lock(&self.turns.0).push(HeldTurn {
                automation: automation.clone(),
                conversation: work.conversation.clone(),
                end: None,
            });
            self.started.send(automation.clone()).unwrap();
            let place = |turns: &[HeldTurn]| {
                let found = turns.iter().position(|turn| turn.automation == automation);
                found.expect("it is at work")
            };
            let (mut turns, waited) = self
                .turns
                .1
                .wait_timeout_while(lock(&self.turns.0), SOON, |turns| {
                    turns[place(turns)].end.is_none()
                })
                .unwrap();
            assert!(!waited.timed_out(), "nobody let it go");
            let place = place(&turns);
            let turn = turns.remove(place);
            drop(turns);
            turn.end.unwrap()()
        }

        fn recover(&self, _: &ConversationId) -> Result<(), HarnessError> {
            Ok(())
        }

        fn waits_for_user(&self, _: &ConversationId) -> bool {
            false
        }

        fn is_busy(&self, conversation: &ConversationId) -> bool {
            let turns = lock(&self.turns.0);
            turns.iter().any(|turn| turn.conversation == *conversation)
        }

        fn turns_since(&self, _: &ConversationId, _: i64) -> Turns {
            Ok(Some(Vec::new()))
        }

        fn logged_result(&self, _: &WorkflowStepRun) -> Result<Option<StepResult>, HarnessError> {
            Ok(None)
        }

        fn end_turn(&self, step: &WorkflowStepRun) -> Result<(), HarnessError> {
            self.end(
                |turn| Some(&turn.conversation) == step.conversation_id.as_ref(),
                || Ok(failed(String::new(), StepOutcome::Cancelled)),
            );
            Ok(())
        }
    }

    const SOON: Duration = Duration::from_secs(20);

    /// Several automations that are due, and what is told of them.
    struct Several {
        service: AutomationService,
        agent: HeldAgent,
        started: mpsc::Receiver<String>,
        reports: mpsc::Receiver<Result<Option<AutomationRunRecord>, HarnessError>>,
        report: mpsc::Sender<Result<Option<AutomationRunRecord>, HarnessError>>,
    }

    impl Several {
        fn new(ids: &[&str]) -> Self {
            let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
            let service = AutomationService::new(store);
            for id in ids {
                let mut automation = input(id);
                automation.id = Some((*id).into());
                automation.name = (*id).into();
                service.save_automation(automation).unwrap();
            }
            let (start, started) = mpsc::channel();
            let (report, reports) = mpsc::channel();
            Self {
                service,
                agent: HeldAgent {
                    started: start,
                    turns: Arc::default(),
                },
                started,
                reports,
                report,
            }
        }

        fn start_due(&self) {
            let report = self.report.clone();
            self.service
                .start_due_automations(now_unix_ms(), &self.agent, move |ended| {
                    let _ = report.send(ended);
                });
        }

        /// Which begin, in the order of their names.
        fn next_started(&self, count: usize) -> Vec<String> {
            let next = || self.started.recv_timeout(SOON).unwrap();
            let mut started: Vec<_> = (0..count).map(|_| next()).collect();
            started.sort();
            started
        }

        fn next_ended(&self) -> Option<(String, ProductWorkflowRunStatus)> {
            let run = self.reports.recv_timeout(SOON).unwrap().unwrap();
            run.map(|run| (run.automation_id, run.status))
        }

        fn is_due(&self) -> bool {
            let now = now_unix_ms();
            let due = self.service.next_due_at(now).unwrap();
            due.is_some_and(|due| due <= now)
        }
    }

    const DONE: End = || Ok(completed("done"));

    #[test]
    fn a_long_run_holds_up_neither_the_schedule_nor_the_user() {
        let several = Several::new(&["a", "b", "c", "d", "e"]);
        several.start_due();
        assert_eq!(several.next_started(MOST_SCHEDULED), ["a", "b", "c"]);
        assert!(!several.is_due(), "the others wait for a place");

        let by_user = std::thread::spawn({
            let (service, agent) = (several.service.clone(), several.agent.clone());
            move || service.run_automation_now("d", now_unix_ms(), &agent)
        });
        assert_eq!(several.next_started(1), ["d"]);
        let refused = several
            .service
            .run_automation_now("a", now_unix_ms(), &several.agent);
        assert!(refused.is_err(), "it runs already");

        several.agent.let_go("b", DONE);
        let done = ProductWorkflowRunStatus::Completed;
        assert_eq!(several.next_ended(), Some(("b".into(), done)));
        assert!(several.is_due());
        several.start_due();
        assert_eq!(several.next_started(1), ["e"]);

        for id in ["e", "c", "a", "d"] {
            several.agent.let_go(id, DONE);
            if id != "d" {
                assert_eq!(several.next_ended(), Some((id.into(), done)));
            }
        }
        assert_eq!(by_user.join().unwrap().unwrap().status, done);
        let runs = several.service.list_automation_runs(None).unwrap();
        assert_eq!(runs.len(), 5);
        assert!(runs.iter().all(|run| run.status == done), "{runs:?}");
        assert!(!several.is_due());
    }

    #[test]
    fn a_run_that_fails_panics_or_is_ended_leaves_the_others_alone() {
        let several = Several::new(&["a", "b", "c", "d"]);
        several.start_due();
        assert_eq!(several.next_started(3), ["a", "b", "c"]);

        let refuse: End = || Err(HarnessError::Agent("refused".into()));
        several.agent.let_go("a", refuse);
        let failed = Some(("a".into(), ProductWorkflowRunStatus::Failed));
        assert_eq!(several.next_ended(), failed);
        several.agent.let_go("b", || panic!("simulated"));
        let interrupted = Some(("b".into(), ProductWorkflowRunStatus::Interrupted));
        assert_eq!(several.next_ended(), interrupted);
        several.start_due();
        assert_eq!(several.next_started(1), ["d"]);
        let runs = several.service.list_automation_runs(Some("c")).unwrap();
        let id = WorkflowRunId::new(runs[0].run_id.clone()).unwrap();
        several.service.cancel_run(&id, &several.agent).unwrap();
        let cancelled = Some(("c".into(), ProductWorkflowRunStatus::Cancelled));
        assert_eq!(several.next_ended(), cancelled);

        several.agent.let_go("d", DONE);
        let done = Some(("d".into(), ProductWorkflowRunStatus::Completed));
        assert_eq!(several.next_ended(), done);
    }

    #[test]
    fn an_exit_interrupts_all_runs_and_starts_nothing_more() {
        let several = Several::new(&["a", "b", "c", "d"]);
        several.start_due();
        several.next_started(3);

        several.service.close_and_interrupt(SOON, &several.agent);

        several.start_due();
        let runs = several.service.list_automation_runs(None).unwrap();
        let interrupted = ProductWorkflowRunStatus::Interrupted;
        assert_eq!(runs.len(), 3);
        assert!(runs.iter().all(|run| run.status == interrupted), "{runs:?}");
        assert!(several.agent.turns.0.lock().unwrap().is_empty());
        assert!(several.started.try_recv().is_err());
    }

    #[test]
    fn automation_service_crud_toggle_tick_and_run_history_work() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = AutomationService::new(store);

        let saved = svc
            .save_automation(SaveAutomationInput {
                id: Some("auto-nightly".into()),
                name: "Nightly Audit".into(),
                prompt: "Summarize git status".into(),
                interval_secs: 60,
                cron_expr: None,
                permission_mode: Some(LiliaPermissionMode::Bypass),
                cost_limit_cents: Some(150),
                project_id: None,
                conversation_id: None,
                enabled: true,
                ..Default::default()
            })
            .expect("save automation");
        assert_eq!(saved.id, "auto-nightly");
        assert_eq!(saved.permission_mode, Some(LiliaPermissionMode::Bypass));
        assert_eq!(saved.cost_limit_cents, Some(150));
        assert!(saved.enabled);

        let now = now_unix_ms().saturating_add(1_000);
        let due_runs = svc
            .tick(
                now,
                &agent(|work| Ok(completed(&format!("Ran: {}", work.prompt)))),
            )
            .expect("tick due");
        assert_eq!(due_runs.len(), 1);
        assert_eq!(due_runs[0].status, ProductWorkflowRunStatus::Completed);
        assert_eq!(due_runs[0].summary, "Ran: Summarize git status");

        // Immediately ticking again at `now` should NOT fire because `next_run_at_ms` advanced +60s.
        let second_tick = svc
            .tick(
                now,
                &agent(|_| panic!("should not fire before interval elapses")),
            )
            .expect("second tick");
        assert!(second_tick.is_empty());

        assert_eq!(
            svc.list_automation_runs(Some("auto-nightly"))
                .expect("list run logs")
                .len(),
            1
        );

        let disabled = svc
            .toggle_automation("auto-nightly", false)
            .expect("disable");
        assert!(!disabled.enabled);

        // Even far in the future, disabled automation does not fire.
        let far_future = now.saturating_add(3_600_000);
        assert!(
            svc.tick(far_future, &agent(|_| panic!("disabled")))
                .expect("tick disabled")
                .is_empty()
        );

        assert!(
            svc.delete_automation("auto-nightly", &agent(|_| unreachable!()))
                .expect("delete")
        );
        assert!(
            svc.list_automations()
                .expect("list after delete")
                .is_empty()
        );
        assert!(
            svc.list_automation_runs(Some("auto-nightly"))
                .expect("cascade deletes run logs")
                .is_empty()
        );
    }

    #[test]
    fn cron_expressions_give_the_next_time_in_their_timezone() {
        validate_cron_expr("*/15 9-17 * * mon-fri").expect("valid cron");
        assert!(validate_cron_expr("invalid cron").is_err());

        // 2026-01-05 09:00:00 UTC is Monday (1_767_603_600_000 ms).
        // In UTC, next `*/15 9-17 * * mon-fri` after 09:00:00 is 09:15:00 (+900_000 ms).
        let mon_09_00_ms: u64 = 1_767_603_600_000;
        let next_utc =
            next_cron_run_after_ms_in_timezone("*/15 9-17 * * mon-fri", mon_09_00_ms, Some("UTC"))
                .expect("next utc");
        assert_eq!(next_utc, mon_09_00_ms + 15 * 60_000);

        // Explicit timezone offset (+08:00): 2026-01-05 09:00:00 UTC is 17:00:00 +08:00,
        // so `0 9 * * *` in +08:00 fires at 2026-01-06 01:00:00 UTC (next day 09:00 +08:00).
        let next_plus8 =
            next_cron_run_after_ms_in_timezone("0 9 * * *", mon_09_00_ms, Some("+08:00"))
                .expect("next +08:00");
        assert_eq!(next_plus8, mon_09_00_ms + 16 * 3_600_000);

        // Default evaluation uses local system timezone offset consistently.
        let local_offset = local_timezone_offset_secs((mon_09_00_ms / 1000) as i64);
        let sched = CronSchedule::parse("0 12 * * *").expect("parse noon");
        assert_eq!(
            sched.next_after_ms(mon_09_00_ms).unwrap(),
            sched
                .next_after_ms_with_offset_secs(mon_09_00_ms, local_offset)
                .unwrap()
        );
    }

    #[test]
    fn cron_handles_dst_iana_and_clearing_timezone() {
        let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
        let svc = AutomationService::new(store);

        // 1. Timezone validation (±14:00 + IANA zones) and clearing back to None
        assert!(
            next_cron_run_after_ms_in_timezone("0 9 * * *", 1_767_603_600_000, Some("+14:00"))
                .is_ok()
        );
        assert!(
            next_cron_run_after_ms_in_timezone("0 9 * * *", 1_767_603_600_000, Some("-14:00"))
                .is_ok()
        );
        assert!(
            next_cron_run_after_ms_in_timezone("0 9 * * *", 1_767_603_600_000, Some("+14:30"))
                .is_err()
        );
        assert!(
            next_cron_run_after_ms_in_timezone("0 9 * * *", 1_767_603_600_000, Some("+15:00"))
                .is_err()
        );
        assert!(
            next_cron_run_after_ms_in_timezone(
                "0 9 * * *",
                1_767_603_600_000,
                Some("Invalid/Zone")
            )
            .is_err()
        );

        // DST spring-forward in America/New_York: 2026-03-08 02:00 EST -> 03:00 EDT.
        // Start just after 2026-03-08 00:30 EST (= 05:30 UTC). `0 9 * * *` must fire at 09:00 EDT (= 13:00 UTC),
        // NOT 14:00 UTC (which an un-updated UTC-day-cached EST -05:00 offset would have produced!).
        let mar8_0530_utc_ms =
            (days_from_civil(2026, 3, 8) * 86_400 + 5 * 3_600 + 1_800) as u64 * 1_000;
        let expected_ny_spring_ms =
            (days_from_civil(2026, 3, 8) * 86_400 + 13 * 3_600) as u64 * 1_000;
        assert_eq!(
            next_cron_run_after_ms_in_timezone(
                "0 9 * * *",
                mar8_0530_utc_ms,
                Some("America/New_York")
            )
            .unwrap(),
            expected_ny_spring_ms
        );

        // DST fall-back in America/New_York: 2026-11-01 02:00 EDT -> 01:00 EST.
        // Start at 2026-11-01 00:30 EDT (= 04:30 UTC). `0 9 * * *` must fire at 09:00 EST (= 14:00 UTC),
        // NOT 13:00 UTC!
        let nov1_0430_utc_ms =
            (days_from_civil(2026, 11, 1) * 86_400 + 4 * 3_600 + 1_800) as u64 * 1_000;
        let expected_ny_fall_ms =
            (days_from_civil(2026, 11, 1) * 86_400 + 14 * 3_600) as u64 * 1_000;
        assert_eq!(
            next_cron_run_after_ms_in_timezone(
                "0 9 * * *",
                nov1_0430_utc_ms,
                Some("America/New_York")
            )
            .unwrap(),
            expected_ny_fall_ms
        );

        // 2. AutomationSpec.timezone persisted, used by is_automation_due, and clearable back to None
        let created = svc
            .save_automation_with_timezone(
                SaveAutomationInput {
                    id: Some("auto-tz".into()),
                    name: "TZ Job".into(),
                    prompt: "ping".into(),
                    interval_secs: 60,
                    cron_expr: Some("0 9 * * *".into()),
                    permission_mode: None,
                    cost_limit_cents: None,
                    project_id: None,
                    conversation_id: None,
                    enabled: true,
                    ..Default::default()
                },
                Some("Asia/Shanghai"),
            )
            .unwrap();
        assert_eq!(created.timezone.as_deref(), Some("Asia/Shanghai"));

        // is_automation_due respects `timezone` when `next_run_at_ms` is absent
        let mut manual_spec = created.clone();
        manual_spec.next_run_at_ms = None;
        let shanghai_before_9 = (days_from_civil(2026, 1, 5) * 86_400) as u64 * 1_000; // 08:00 +08:00
        manual_spec.last_run_at_ms = Some(shanghai_before_9);
        let shanghai_at_0900 = shanghai_before_9 + 3_600_000; // 09:00 +08:00 = 01:00 UTC
        assert!(is_automation_due(&manual_spec, shanghai_at_0900));

        // Clearing timezone via save_automation_with_timezone(..., None) resets timezone to None
        let cleared = svc
            .save_automation_with_timezone(
                SaveAutomationInput {
                    id: Some("auto-tz".into()),
                    name: "TZ Job".into(),
                    prompt: "ping".into(),
                    interval_secs: 60,
                    cron_expr: Some("0 9 * * *".into()),
                    permission_mode: None,
                    cost_limit_cents: None,
                    project_id: None,
                    conversation_id: None,
                    enabled: true,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert_eq!(cleared.timezone, None);
    }

    #[test]
    fn stored_workflow_definitions_keep_their_json() {
        let stored = serde_json::json!({
            "prompt": "Summarize",
            "interval_secs": 60,
            "interval_ms": 60000,
            "cron_expr": "0 3 * * *",
            "timezone": "UTC",
            "permission_mode": "auto_edit",
            "cost_limit_cents": 150,
            "project_id": "project-1",
            "task_id": "task-1",
            "last_run_at_ms": 10,
            "next_run_at_ms": 20
        });

        let payload: WorkflowDefinitionPayload = serde_json::from_value(stored.clone()).unwrap();

        assert_eq!(payload.project_id.as_deref(), Some("project-1"));
        assert_eq!(payload.conversation_id.as_deref(), Some("task-1"));
        assert_eq!(serde_json::to_value(payload).unwrap(), stored);
    }
}
