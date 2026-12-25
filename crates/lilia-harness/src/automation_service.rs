use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    AgentSessionRef, AgentStep, ConversationId, ExpectedRevision, ProductEntity, ProductEntityKind,
    ProductError, ProductWorkflow, ProductWorkflowRun, ProductWorkflowRunStatus,
    ProductWorkflowStatus, WorkflowAction, WorkflowDefinition, WorkflowId, WorkflowRunId,
    WorkflowStep, WorkflowStepRun,
};
use lilia_storage::{
    NewWorkflowRun, ProductRepository as _, SqliteProductStore, WorkflowStepResult,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::HarnessError;
use crate::conversation_bridge::LiliaConversationBridge;
use crate::permission_mode::LiliaPermissionMode;

/// The only step of an automation. Runs of older versions were recorded with the same name.
const AGENT_STEP: &str = "agent";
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

/// How the agent step of an automation went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationExecutionOutcome {
    pub status: ProductWorkflowRunStatus,
    pub session_id: Option<String>,
    pub summary: String,
    pub error: Option<String>,
}

/// Executes the agent step of an automation.
pub trait AutomationAgent {
    /// Where the step takes place: the conversation of the automation, or a new one.
    fn conversation(&self, automation: &AutomationSpec) -> Result<ConversationId, HarnessError>;

    fn run(
        &self,
        conversation_id: &ConversationId,
        step: &AgentStep,
        turn_id: &str,
    ) -> Result<AutomationExecutionOutcome, HarnessError>;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_run_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_run_at_ms: Option<u64>,
}

/// Automations and their schedule. An automation is a workflow with one agent step; its runs are
/// recorded before they do anything.
#[derive(Clone)]
pub struct AutomationService {
    product_store: Arc<SqliteProductStore>,
    /// How steps ended that could not be written yet.
    unwritten: Arc<Mutex<Vec<(ProductWorkflowRun, WorkflowStepResult)>>>,
    /// The runs that the exit before this start cut off.
    cut_off: Arc<Mutex<Vec<CutOff>>>,
}

/// A run and the conversation it took place in.
type CutOff = (WorkflowRunId, Option<ConversationId>);

impl AutomationService {
    pub fn new(product_store: Arc<SqliteProductStore>) -> Self {
        Self {
            product_store,
            unwritten: Arc::default(),
            cut_off: Arc::default(),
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
            Err(lilia_contracts::ProductError::NotFound { .. }) => Ok(None),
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
        let prompt = input.prompt.trim().to_owned();
        if name.is_empty() {
            return Err(HarnessError::Agent(
                "automation name must not be empty".into(),
            ));
        }
        if prompt.is_empty() {
            return Err(HarnessError::Agent(
                "automation prompt must not be empty".into(),
            ));
        }
        let interval_secs = input.interval_secs.max(1);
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
        let permission_mode = input.permission_mode;
        let cost_limit_cents = input.cost_limit_cents.filter(|cents| *cents > 0);
        let project_id = input
            .project_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let conversation_id = input
            .conversation_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let now_ms = now_unix_ms();
        let raw_id = input
            .id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("auto-{}", Uuid::new_v4()));
        let wf_id = WorkflowId::new(raw_id.clone())?;

        match self
            .product_store
            .get_entity(ProductEntityKind::Workflow, &raw_id)
        {
            Ok(ProductEntity::Workflow(mut existing)) => {
                let expected = ExpectedRevision::new(existing.revision.get())?;
                let prev = parse_definition_payload(existing.definition_ref.as_deref());
                let effective_tz = match tz_update {
                    None => prev.timezone,
                    Some(explicit) => explicit,
                };
                let payload = WorkflowDefinitionPayload {
                    prompt,
                    interval_secs,
                    interval_ms: interval_secs.saturating_mul(1_000),
                    cron_expr: cron_expr.clone(),
                    timezone: effective_tz.clone(),
                    permission_mode,
                    cost_limit_cents,
                    project_id,
                    conversation_id,
                    last_run_at_ms: prev.last_run_at_ms,
                    next_run_at_ms: if input.enabled {
                        Some(compute_next_run_ms(
                            cron_expr.as_deref(),
                            effective_tz.as_deref(),
                            interval_secs,
                            prev.last_run_at_ms,
                            now_ms,
                        )?)
                    } else {
                        None
                    },
                };
                existing.name = name;
                existing.version = existing.version.saturating_add(1);
                existing.status = if input.enabled {
                    ProductWorkflowStatus::Published
                } else {
                    ProductWorkflowStatus::Disabled
                };
                existing.definition_ref = Some(serde_json::to_string(&payload)?);
                existing.revision = existing.revision.next();
                self.product_store
                    .update_workflow(existing.clone(), expected)?;
                Ok(workflow_to_spec(&existing))
            }
            Ok(_) | Err(lilia_contracts::ProductError::NotFound { .. }) => {
                let mut wf = ProductWorkflow::new(wf_id, name)?;
                wf.status = if input.enabled {
                    ProductWorkflowStatus::Published
                } else {
                    ProductWorkflowStatus::Disabled
                };
                let initial_tz = tz_update.flatten();
                let next_run_at_ms = if input.enabled {
                    if let Some(ref expr) = cron_expr {
                        Some(next_cron_run_after_ms_in_timezone(
                            expr,
                            now_ms,
                            initial_tz.as_deref(),
                        )?)
                    } else {
                        Some(now_ms)
                    }
                } else {
                    None
                };
                let payload = WorkflowDefinitionPayload {
                    prompt,
                    interval_secs,
                    interval_ms: interval_secs.saturating_mul(1_000),
                    cron_expr,
                    timezone: initial_tz,
                    permission_mode,
                    cost_limit_cents,
                    project_id,
                    conversation_id,
                    last_run_at_ms: None,
                    next_run_at_ms,
                };
                wf.definition_ref = Some(serde_json::to_string(&payload)?);
                self.product_store.create_workflow(wf.clone())?;
                Ok(workflow_to_spec(&wf))
            }
            Err(err) => Err(HarnessError::Storage(err)),
        }
    }

    pub fn toggle_automation(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<AutomationSpec, HarnessError> {
        let target = id.trim();
        let ProductEntity::Workflow(mut wf) = self
            .product_store
            .get_entity(ProductEntityKind::Workflow, target)?
        else {
            return Err(HarnessError::Agent(format!(
                "automation `{target}` not found"
            )));
        };
        let expected = ExpectedRevision::new(wf.revision.get())?;
        let mut payload = parse_definition_payload(wf.definition_ref.as_deref());
        let now_ms = now_unix_ms();
        payload.next_run_at_ms = if enabled {
            Some(compute_next_run_ms(
                payload.cron_expr.as_deref(),
                payload.timezone.as_deref(),
                payload.interval_secs.max(1),
                payload.last_run_at_ms,
                now_ms,
            )?)
        } else {
            None
        };
        wf.definition_ref = Some(serde_json::to_string(&payload)?);
        let changed = wf.set_enabled(enabled);
        if !changed {
            wf.revision = wf.revision.next();
        }
        self.product_store.update_workflow(wf.clone(), expected)?;
        Ok(workflow_to_spec(&wf))
    }

    pub fn delete_automation(&self, id: &str) -> Result<bool, HarnessError> {
        Ok(self.product_store.delete_workflow(id.trim())?)
    }

    pub fn list_automation_runs(
        &self,
        automation_id: Option<&str>,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError> {
        self.write_results();
        let runs = self.product_store.list_workflow_runs(automation_id)?;
        Ok(runs.iter().filter_map(run_record).collect())
    }

    /// Runs an automation, whether it is due or not.
    pub fn run_automation_now(
        &self,
        id: &str,
        now_ms: u64,
        agent: &impl AutomationAgent,
    ) -> Result<AutomationRunRecord, HarnessError> {
        self.run_automation(id, now_ms, false, agent)?
            .ok_or_else(|| HarnessError::Agent("定时任务已删除".into()))
    }

    /// Runs every enabled automation that is due at `now_ms`, unless it is still running. Fails only
    /// if none could run.
    pub fn tick_due_automations(
        &self,
        now_ms: u64,
        agent: &impl AutomationAgent,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError> {
        self.write_results();
        let (mut executed, mut failure) = (Vec::new(), None);
        for automation in self.list_automations()? {
            if is_automation_due(&automation, now_ms) {
                match self.run_automation(&automation.id, now_ms, true, agent) {
                    Ok(run) => executed.extend(run),
                    Err(error) => failure = Some(error),
                }
            }
        }
        match failure {
            Some(error) if executed.is_empty() => Err(error),
            _ => {
                if let Some(error) = failure {
                    eprintln!("warning: automations: {error}");
                }
                Ok(executed)
            }
        }
    }

    /// The runs that the program did not end before it was started this time.
    pub fn interrupted_runs(&self) -> Result<Vec<AutomationRunRecord>, HarnessError> {
        let runs = self.cut_off_runs()?;
        Ok(runs.iter().filter_map(run_record).collect())
    }

    pub(crate) fn cut_off_runs(&self) -> Result<Vec<ProductWorkflowRun>, HarnessError> {
        let ids = lock(&self.cut_off).clone();
        let mut runs = Vec::new();
        for (id, _) in ids {
            runs.extend(self.product_store.get_workflow_run(&id)?);
        }
        Ok(runs)
    }

    /// Whether a run that was cut off took place in the conversation and is still news.
    pub fn is_cut_off_in(&self, conversation: &ConversationId) -> bool {
        let runs = lock(&self.cut_off);
        runs.iter().any(|(_, of)| of.as_ref() == Some(conversation))
    }

    /// The user looked at the conversation. Returns whether that was news.
    pub(crate) fn forget_cut_off_in(&self, conversation: &ConversationId) -> bool {
        let mut runs = lock(&self.cut_off);
        let before = runs.len();
        runs.retain(|(_, of)| of.as_ref() != Some(conversation));
        runs.len() < before
    }

    /// The user looked at the run. Returns its conversation if that was news.
    pub(crate) fn forget_cut_off(&self, run: &WorkflowRunId) -> Option<Option<ConversationId>> {
        let mut runs = lock(&self.cut_off);
        let at = runs.iter().position(|(id, _)| id == run)?;
        Some(runs.remove(at).1)
    }

    /// `None` if there was nothing to do or the automation was deleted while it ran.
    fn run_automation(
        &self,
        id: &str,
        now_ms: u64,
        only_if_due: bool,
        agent: &impl AutomationAgent,
    ) -> Result<Option<AutomationRunRecord>, HarnessError> {
        self.write_results();
        let id = id.trim();
        let turn_id = format!("turn-{}", Uuid::new_v4());
        let run_id = WorkflowRunId::new(format!("run-{id}-{}", Uuid::new_v4()))?;
        // Automations that were due at the same time run one after the other.
        let started_at_ms = now_ms.max(now_unix_ms());
        let mut planned = None;
        let run = self
            .product_store
            .start_workflow_run(id, |workflow, running| {
                let automation = workflow_to_spec(workflow);
                if only_if_due && !is_automation_due(&automation, now_ms) {
                    return None;
                }
                // Before it runs, so that it is not due again if the program ends meanwhile.
                update_payload(workflow, |payload, enabled| {
                    payload.next_run_at_ms = payload.next_run_after(enabled, started_at_ms);
                });
                if only_if_due && running {
                    return None;
                }
                let step = AgentStep {
                    prompt: automation.prompt.clone(),
                    permission_mode: automation
                        .permission_mode
                        .map(|mode| mode.as_str().to_owned()),
                    cost_limit_cents: automation.cost_limit_cents,
                    project_id: automation.project_id.clone(),
                };
                let run = NewWorkflowRun {
                    id: run_id,
                    definition: WorkflowDefinition {
                        steps: vec![WorkflowStep {
                            id: AGENT_STEP.into(),
                            action: WorkflowAction::Agent(step.clone()),
                        }],
                    },
                    conversation_id: automation
                        .conversation_id
                        .as_deref()
                        .and_then(|id| ConversationId::new(id).ok()),
                    turn_id: turn_id.clone(),
                    started_at: started_at_ms as i64,
                };
                planned = Some((automation, step));
                Some(run)
            });
        let run = match run {
            Err(ProductError::NotFound { .. }) if only_if_due => None,
            run => run?,
        };
        let (Some(run), Some((automation, step))) = (run, planned) else {
            return Ok(None);
        };
        let mut attempt = RunningStep {
            service: self,
            run,
            finished: false,
        };
        let outcome = agent.conversation(&automation).and_then(|conversation_id| {
            if !attempt.take_place_in(&conversation_id)? {
                return Ok(None);
            }
            agent.run(&conversation_id, &step, &turn_id).map(Some)
        });
        let outcome = match outcome {
            Ok(Some(outcome)) => outcome,
            Ok(None) => {
                attempt.finished = true;
                return Ok(None);
            }
            Err(err) => AutomationExecutionOutcome {
                status: ProductWorkflowRunStatus::Failed,
                session_id: None,
                summary: String::new(),
                error: Some(err.to_string()),
            },
        };
        attempt.finished = true;
        let finished_at_ms = now_unix_ms().max(started_at_ms);
        self.finish_run(&attempt.run, &automation.name, outcome, finished_at_ms)
    }

    /// Compares the runs that were not finished when the program ended with their conversations.
    /// Nothing is executed again. The logs of the conversations must have been recovered. Returns
    /// what went wrong; the other runs are settled all the same.
    pub(crate) fn settle_unfinished_runs(
        &self,
        conversations: &LiliaConversationBridge<'_>,
    ) -> Vec<HarnessError> {
        let runs = match self.product_store.list_running_workflow_runs() {
            Ok(runs) => runs,
            Err(error) => return vec![error.into()],
        };
        let mut failures = Vec::new();
        for run in runs {
            let settled = match run.steps.last() {
                Some(step) if step.turn_id.is_none() => {
                    self.settle_old_run(&run, step, conversations)
                }
                Some(step) => match conversations.logged_outcome(step) {
                    Some((outcome, finished_at_ms)) => self
                        .finish_run(&run, &run.name, outcome, finished_at_ms)
                        .map(drop),
                    None => {
                        lock(&self.cut_off).push((run.id.clone(), step.conversation_id.clone()));
                        self.finish_step(&run, interrupted()).map(drop)
                    }
                },
                None => Ok(()),
            };
            failures.extend(settled.err());
        }
        failures
    }

    /// Settles a run of a version that did not record which turn it wanted, only that it started
    /// when its automation was due or before.
    fn settle_old_run(
        &self,
        run: &ProductWorkflowRun,
        step: &WorkflowStepRun,
        conversations: &LiliaConversationBridge<'_>,
    ) -> Result<(), HarnessError> {
        let turns = match &step.conversation_id {
            Some(id) => conversations.turns_since(id, step.started_at),
            // The conversation of a first run was recorded only at its end.
            None => None,
        };
        if turns.as_ref().is_some_and(Vec::is_empty) {
            // It started earlier, or did nothing yet. What was due is made up for.
            let result = WorkflowStepResult {
                started_at: Some(0),
                ..interrupted()
            };
            self.product_store
                .finish_workflow_step(&run.id, step, &result, |_| {})?;
            return Ok(());
        }
        let automation = self.get_automation(run.workflow_id.as_str());
        let prompt = automation
            .ok()
            .flatten()
            .map(|automation| automation.prompt);
        let mut turns = turns.into_iter().flatten();
        let outcome = turns
            .find(|(_, asked)| Some(asked) == prompt.as_ref())
            .and_then(|(turn_id, _)| {
                conversations.logged_outcome(&WorkflowStepRun {
                    turn_id: Some(turn_id),
                    ..step.clone()
                })
            });
        match outcome {
            Some((outcome, at)) => self.finish_run(run, &run.name, outcome, at)?,
            None => self.finish_step(run, interrupted())?,
        };
        Ok(())
    }

    /// Records how the running step of `run` went, unless the step is not waited for any more.
    /// Returns how the run stands, `None` if it was deleted.
    fn finish_run(
        &self,
        run: &ProductWorkflowRun,
        name: &str,
        outcome: AutomationExecutionOutcome,
        finished_at_ms: u64,
    ) -> Result<Option<AutomationRunRecord>, HarnessError> {
        let result = WorkflowStepResult {
            status: outcome.status,
            agent_session: outcome
                .session_id
                .and_then(|id| AgentSessionRef::new(id).ok()),
            started_at: None,
            finished_at: Some(finished_at_ms as i64),
            summary: if outcome.status == ProductWorkflowRunStatus::Completed
                && outcome.summary.is_empty()
            {
                format!("Completed automation `{name}`")
            } else {
                outcome.summary
            },
            error: outcome.error,
        };
        self.finish_step(run, result)
    }

    /// Records `result` and when the automation is due next. A result that cannot be written now is
    /// kept, because until it is written the automation does not run again.
    fn finish_step(
        &self,
        run: &ProductWorkflowRun,
        result: WorkflowStepResult,
    ) -> Result<Option<AutomationRunRecord>, HarnessError> {
        if self.write_result(run, &result).is_err() {
            let mut finished = run.clone();
            finished.status = result.status;
            if let Some(step) = finished.steps.last_mut() {
                step.status = result.status;
                step.finished_at = result.finished_at;
                step.summary = result.summary.clone();
                step.error = result.error.clone();
            }
            lock(&self.unwritten).push((run.clone(), result));
            return Ok(run_record(&finished));
        }
        let run = self.product_store.get_workflow_run(&run.id)?;
        Ok(run.as_ref().and_then(run_record))
    }

    fn write_results(&self) {
        lock(&self.unwritten).retain(|(run, result)| self.write_result(run, result).is_err());
    }

    fn write_result(
        &self,
        run: &ProductWorkflowRun,
        result: &WorkflowStepResult,
    ) -> Result<(), HarnessError> {
        let Some(step) = run.steps.last() else {
            return Ok(());
        };
        let started_at_ms = step.started_at.max(0) as u64;
        let finished_at_ms = result.finished_at.map(|at| at.max(0) as u64);
        self.product_store
            .finish_workflow_step(&run.id, step, result, |workflow| {
                update_payload(workflow, |payload, enabled| {
                    match finished_at_ms {
                        Some(at) => {
                            payload.last_run_at_ms = Some(at);
                            payload.next_run_at_ms = payload.next_run_after(enabled, at);
                        }
                        // Nobody knows how it went: it runs again when it would have been due.
                        None => {
                            payload.last_run_at_ms =
                                payload.last_run_at_ms.max(Some(started_at_ms));
                            // Older versions planned the next one only at the end.
                            if payload
                                .next_run_at_ms
                                .is_none_or(|next| next <= started_at_ms)
                            {
                                payload.next_run_at_ms =
                                    payload.next_run_after(enabled, now_unix_ms());
                            }
                        }
                    }
                    if payload.conversation_id.is_none() {
                        payload.conversation_id = step
                            .conversation_id
                            .as_ref()
                            .map(|id| id.as_str().to_owned());
                    }
                });
            })?;
        Ok(())
    }
}

fn interrupted() -> WorkflowStepResult {
    WorkflowStepResult {
        status: ProductWorkflowRunStatus::Interrupted,
        agent_session: None,
        started_at: None,
        finished_at: None,
        summary: String::new(),
        error: None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A step being executed. It counts as interrupted if the execution panics.
struct RunningStep<'a> {
    service: &'a AutomationService,
    run: ProductWorkflowRun,
    finished: bool,
}

impl RunningStep<'_> {
    /// Records where the step takes place. Returns whether it is still to be executed.
    fn take_place_in(&mut self, conversation_id: &ConversationId) -> Result<bool, HarnessError> {
        let Some(step) = self.run.steps.last_mut() else {
            return Ok(false);
        };
        step.conversation_id = Some(conversation_id.clone());
        Ok(self.service.product_store.set_workflow_step_conversation(
            &self.run.id,
            step,
            conversation_id,
        )?)
    }
}

impl Drop for RunningStep<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.service.finish_step(&self.run, interrupted());
        }
    }
}

fn run_record(run: &ProductWorkflowRun) -> Option<AutomationRunRecord> {
    let first: &WorkflowStepRun = run.steps.first()?;
    let last = run.steps.last()?;
    Some(AutomationRunRecord {
        run_id: run.id.as_str().to_owned(),
        automation_id: run.workflow_id.as_str().to_owned(),
        conversation_id: last
            .conversation_id
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        status: last.status,
        run_status: AutomationRunStatus::from_product_status(last.status),
        started_at_ms: first.started_at.max(0) as u64,
        finished_at_ms: last.finished_at.map(|at| at.max(0) as u64),
        summary: last.summary.clone(),
        error: match last.status {
            ProductWorkflowRunStatus::Interrupted => Some(INTERRUPTED.to_owned()),
            _ => last.error.clone(),
        },
    })
}

fn is_automation_due(auto: &AutomationSpec, now_ms: u64) -> bool {
    if !auto.enabled {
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
    /// When the automation is due after a run at `at_ms`. `None` if it is not `enabled`.
    fn next_run_after(&self, enabled: bool, at_ms: u64) -> Option<u64> {
        let interval_secs = self.interval_secs.max(1);
        enabled.then(|| {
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
    let mut payload = parse_definition_payload(workflow.definition_ref.as_deref());
    change(
        &mut payload,
        workflow.status == ProductWorkflowStatus::Published,
    );
    if let Ok(encoded) = serde_json::to_string(&payload) {
        workflow.definition_ref = Some(encoded);
    }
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
            return Err(HarnessError::Agent(format!(
                "invalid cron expression `{expr}`: expected 5 fields (min hour dom month dow)"
            )));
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
                    .map_err(|_| HarnessError::Agent(format!("invalid cron timezone `{s}`")))?,
                m.parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("invalid cron timezone `{s}`")))?,
            )
        } else if digits.len() == 4 {
            (
                digits[..2]
                    .parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("invalid cron timezone `{s}`")))?,
                digits[2..]
                    .parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("invalid cron timezone `{s}`")))?,
            )
        } else {
            (
                digits
                    .parse::<i32>()
                    .map_err(|_| HarnessError::Agent(format!("invalid cron timezone `{s}`")))?,
                0,
            )
        };
        if !(0..=14).contains(&hours) || !(0..=59).contains(&mins) || (hours == 14 && mins > 0) {
            return Err(HarnessError::Agent(format!(
                "cron timezone offset `{s}` out of valid ±14:00 range"
            )));
        }
        return Ok(CronTimezone::FixedOffsetSecs(
            mult * (hours * 3600 + mins * 60),
        ));
    }
    Err(HarnessError::Agent(format!(
        "unsupported cron timezone `{s}` (expected local, UTC, ±HH:MM within ±14:00, or IANA zone)"
    )))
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
        return Err(HarnessError::Agent("empty cron field".into()));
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
                    .ok_or_else(|| HarnessError::Agent(format!("invalid cron step `{part}`")))?;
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
                return Err(HarnessError::Agent(format!("invalid cron range `{part}`")));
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
            "cron field `{raw}` produced no valid values"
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
                .map_err(|_| HarnessError::Agent(format!("invalid cron month `{raw}`")))?,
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
                .map_err(|_| HarnessError::Agent(format!("invalid cron weekday `{raw}`")))?,
        },
        CronFieldKind::Numeric => token
            .parse::<usize>()
            .map_err(|_| HarnessError::Agent(format!("invalid cron number `{raw}`")))?,
    };
    if val < min || val > max {
        return Err(HarnessError::Agent(format!(
            "cron value `{raw}` out of range [{min}..={max}]"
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
    use super::*;

    /// Answers with a function, in a conversation of its own.
    struct Agent<F>(F);

    impl<F> AutomationAgent for Agent<F>
    where
        F: Fn(&AgentStep) -> Result<AutomationExecutionOutcome, HarnessError>,
    {
        fn conversation(&self, _: &AutomationSpec) -> Result<ConversationId, HarnessError> {
            Ok(ConversationId::new("conversation-1")?)
        }

        fn run(
            &self,
            _: &ConversationId,
            step: &AgentStep,
            _: &str,
        ) -> Result<AutomationExecutionOutcome, HarnessError> {
            (self.0)(step)
        }
    }

    fn agent(
        answer: impl Fn(&AgentStep) -> Result<AutomationExecutionOutcome, HarnessError>,
    ) -> impl AutomationAgent {
        Agent(answer)
    }

    fn completed(summary: &str) -> AutomationExecutionOutcome {
        AutomationExecutionOutcome {
            status: ProductWorkflowRunStatus::Completed,
            session_id: Some("session-1".into()),
            summary: summary.into(),
            error: None,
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
                &agent(|step| {
                    let mut edited = input("second prompt");
                    edited.interval_secs = 60;
                    service.save_automation(edited).unwrap();
                    seen.borrow_mut().push(step.prompt.clone());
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
        assert_eq!(edited.conversation_id.as_deref(), Some("conversation-1"));
        service
            .run_automation_now(
                "hourly",
                now,
                &agent(|step| {
                    seen.borrow_mut().push(step.prompt.clone());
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
            .tick_due_automations(
                now_unix_ms(),
                &agent(|_| {
                    let [run] = &service.list_automation_runs(None).unwrap()[..] else {
                        panic!("the run is not recorded");
                    };
                    assert_eq!(run.status, ProductWorkflowRunStatus::Running);
                    assert_eq!(run.conversation_id.as_deref(), Some("conversation-1"));
                    let overlapping = service
                        .tick_due_automations(far, &agent(|_| panic!("it is still running")))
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
                    let [run] = &service.product_store.list_running_workflow_runs().unwrap()[..]
                    else {
                        panic!("the run is not recorded");
                    };
                    service.finish_step(run, interrupted()).unwrap();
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
    fn an_interrupted_run_of_an_older_version_does_not_make_the_automation_due() {
        let (store, service) = hourly();
        let due = service.get_automation("hourly").unwrap().unwrap();
        let started_at = due.next_run_at_ms.unwrap() as i64;
        let run = store
            .start_workflow_run("hourly", |_, _| {
                Some(NewWorkflowRun {
                    id: WorkflowRunId::new("run-1").unwrap(),
                    definition: serde_json::from_value(serde_json::json!({
                        "steps": [{ "id": "agent", "kind": "agent", "prompt": "go" }]
                    }))
                    .unwrap(),
                    conversation_id: None,
                    turn_id: "turn-1".into(),
                    started_at,
                })
            })
            .unwrap()
            .unwrap();

        service.finish_step(&run, interrupted()).unwrap();

        let automation = service.get_automation("hourly").unwrap().unwrap();
        assert!(!is_automation_due(&automation, now_unix_ms()));
    }

    fn sql(store: &SqliteProductStore, statements: &str) {
        store.db().lock().execute_batch(statements).unwrap();
    }

    const FULL_DISK: &str = "CREATE TRIGGER full_disk BEFORE UPDATE OF status ON workflow_steps
                             BEGIN SELECT RAISE(ABORT, 'disk full'); END;";

    #[test]
    fn a_result_that_cannot_be_written_is_written_later_and_the_automation_goes_on() {
        let (store, service) = hourly();
        sql(&store, FULL_DISK);

        let runs = service
            .tick_due_automations(now_unix_ms(), &agent(|_| Ok(completed("done"))))
            .unwrap();

        let [run] = &runs[..] else {
            panic!("{runs:?}");
        };
        assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
        let later = now_unix_ms() + 2 * 3_600_000;
        let blocked = service
            .tick_due_automations(later, &agent(|_| panic!("it is not known to have ended")))
            .unwrap();
        assert!(blocked.is_empty());

        sql(&store, "DROP TRIGGER full_disk;");
        let again = service
            .tick_due_automations(later, &agent(|_| Ok(completed("again"))))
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
            .tick_due_automations(now_unix_ms(), &agent(|_| Ok(completed("done"))))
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
                assert!(service.delete_automation("hourly").unwrap());
                Ok(completed("done"))
            }),
        );

        assert!(result.is_err());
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
            .tick_due_automations(
                now_unix_ms(),
                &agent(|_| {
                    service.delete_automation("second").unwrap();
                    Ok(completed("done"))
                }),
            )
            .unwrap();

        assert_eq!(runs.len(), 1);
    }

    #[test]
    fn a_panic_ends_the_run_and_does_not_block_the_next_one() {
        let (_, service) = hourly();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            service.tick_due_automations(now_unix_ms(), &agent(|_| panic!("simulated")))
        }));
        assert!(panicked.is_err());

        let next = service.get_automation("hourly").unwrap().unwrap();
        let runs = service
            .tick_due_automations(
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
            })
            .expect("save automation");
        assert_eq!(saved.id, "auto-nightly");
        assert_eq!(saved.permission_mode, Some(LiliaPermissionMode::Bypass));
        assert_eq!(saved.cost_limit_cents, Some(150));
        assert!(saved.enabled);

        let now = now_unix_ms().saturating_add(1_000);
        let due_runs = svc
            .tick_due_automations(
                now,
                &agent(|step| Ok(completed(&format!("Ran: {}", step.prompt)))),
            )
            .expect("tick due");
        assert_eq!(due_runs.len(), 1);
        assert_eq!(due_runs[0].status, ProductWorkflowRunStatus::Completed);
        assert_eq!(due_runs[0].summary, "Ran: Summarize git status");

        // Immediately ticking again at `now` should NOT fire because `next_run_at_ms` advanced +60s.
        let second_tick = svc
            .tick_due_automations(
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
            svc.tick_due_automations(far_future, &agent(|_| panic!("disabled")))
                .expect("tick disabled")
                .is_empty()
        );

        assert!(svc.delete_automation("auto-nightly").expect("delete"));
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
