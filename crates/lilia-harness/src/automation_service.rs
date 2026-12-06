use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    AgentSessionRef, ExpectedRevision, ProductEntity, ProductEntityKind, ProductRevision,
    ProductWorkflow, ProductWorkflowRun, ProductWorkflowRunStatus, ProductWorkflowStatus, TaskId,
    WorkflowId, WorkflowRunId,
};
use lilia_storage::{ProductRepository as _, SqliteProductStore};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::HarnessError;

const AUTOMATION_RUN_LOGS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS automation_run_logs (
  run_id TEXT PRIMARY KEY NOT NULL,
  automation_id TEXT NOT NULL,
  task_id TEXT,
  status TEXT NOT NULL,
  started_at_ms INTEGER NOT NULL,
  finished_at_ms INTEGER,
  summary TEXT NOT NULL DEFAULT '',
  error TEXT
);
CREATE INDEX IF NOT EXISTS idx_automation_run_logs_auto
  ON automation_run_logs(automation_id, started_at_ms DESC);
"#;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationSpec {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub interval_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub enabled: bool,
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveAutomationInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub prompt: String,
    pub interval_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationRunRecord {
    pub run_id: String,
    pub automation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub status: ProductWorkflowRunStatus,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationExecutionOutput {
    pub task_id: Option<TaskId>,
    pub session_id: Option<String>,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationExecutionOutcome {
    pub status: ProductWorkflowRunStatus,
    pub task_id: Option<TaskId>,
    pub session_id: Option<String>,
    pub summary: String,
    pub error: Option<String>,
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
    project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_run_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_run_at_ms: Option<u64>,
}

/// Durable automation CRUD + proactive scheduler over `product.db` `ProductWorkflow` &
/// `ProductWorkflowRun` entities.
#[derive(Clone)]
pub struct AutomationService {
    product_store: Arc<SqliteProductStore>,
}

impl AutomationService {
    pub fn new(product_store: Arc<SqliteProductStore>) -> Result<Self, HarnessError> {
        {
            let db = product_store.db();
            let guard = db.lock();
            guard
                .execute_batch(AUTOMATION_RUN_LOGS_SCHEMA)
                .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        }
        Ok(Self { product_store })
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
        let project_id = input
            .project_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let task_id = input
            .task_id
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
                let payload = WorkflowDefinitionPayload {
                    prompt,
                    interval_secs,
                    interval_ms: interval_secs.saturating_mul(1_000),
                    project_id,
                    task_id,
                    last_run_at_ms: prev.last_run_at_ms,
                    next_run_at_ms: if input.enabled {
                        Some(
                            prev.last_run_at_ms
                                .map(|last| {
                                    last.saturating_add(interval_secs.saturating_mul(1_000))
                                })
                                .unwrap_or(now_ms),
                        )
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
                    .update_entity(ProductEntity::Workflow(existing.clone()), expected)?;
                Ok(workflow_to_spec(&existing))
            }
            Ok(_) | Err(lilia_contracts::ProductError::NotFound { .. }) => {
                let mut wf = ProductWorkflow::new(wf_id, name)?;
                wf.status = if input.enabled {
                    ProductWorkflowStatus::Published
                } else {
                    ProductWorkflowStatus::Disabled
                };
                let payload = WorkflowDefinitionPayload {
                    prompt,
                    interval_secs,
                    interval_ms: interval_secs.saturating_mul(1_000),
                    project_id,
                    task_id,
                    last_run_at_ms: None,
                    next_run_at_ms: input.enabled.then_some(now_ms),
                };
                wf.definition_ref = Some(serde_json::to_string(&payload)?);
                self.product_store
                    .create_entity(ProductEntity::Workflow(wf.clone()))?;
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
            Some(
                payload
                    .last_run_at_ms
                    .map(|last| {
                        last.saturating_add(payload.interval_secs.max(1).saturating_mul(1_000))
                    })
                    .unwrap_or(now_ms),
            )
        } else {
            None
        };
        wf.definition_ref = Some(serde_json::to_string(&payload)?);
        let changed = wf.set_enabled(enabled);
        if !changed {
            wf.revision = wf.revision.next();
        }
        self.product_store
            .update_entity(ProductEntity::Workflow(wf.clone()), expected)?;
        Ok(workflow_to_spec(&wf))
    }

    pub fn delete_automation(&self, id: &str) -> Result<bool, HarnessError> {
        let target = id.trim();
        if target.is_empty() {
            return Ok(false);
        }
        let db = self.product_store.db();
        let guard = db.lock();
        let deleted = guard
            .execute(
                "DELETE FROM product_entities WHERE kind = 'workflow' AND id = ?1",
                params![target],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        Ok(deleted > 0)
    }

    pub fn list_automation_runs(
        &self,
        automation_id: Option<&str>,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError> {
        let db = self.product_store.db();
        let guard = db.lock();
        let mut stmt = guard
            .prepare(
                "SELECT run_id, automation_id, task_id, status, started_at_ms, finished_at_ms, summary, error
                 FROM automation_run_logs
                 ORDER BY started_at_ms DESC, run_id DESC",
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(AutomationRunRecord {
                    run_id: row.get(0)?,
                    automation_id: row.get(1)?,
                    task_id: row.get(2)?,
                    status: parse_run_status(&row.get::<_, String>(3)?),
                    started_at_ms: row.get::<_, i64>(4)?.max(0) as u64,
                    finished_at_ms: row.get::<_, Option<i64>>(5)?.map(|v| v.max(0) as u64),
                    summary: row.get(6)?,
                    error: row.get(7)?,
                })
            })
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            let record = row.map_err(|err| HarnessError::Persistence(err.to_string()))?;
            if let Some(filter) = automation_id
                && record.automation_id != filter
            {
                continue;
            }
            out.push(record);
        }
        Ok(out)
    }

    /// Executes a single automation immediately using `execute`, persisting both the
    /// `ProductEntity::WorkflowRun` and detailed run log + updating schedule timestamps.
    pub fn run_automation_now_with_executor<F>(
        &self,
        id: &str,
        now_ms: u64,
        execute: F,
    ) -> Result<AutomationRunRecord, HarnessError>
    where
        F: FnOnce(&AutomationSpec) -> Result<AutomationExecutionOutput, HarnessError>,
    {
        self.run_automation_now_with_outcome_executor(id, now_ms, |spec| {
            let output = execute(spec)?;
            Ok(AutomationExecutionOutcome {
                status: ProductWorkflowRunStatus::Completed,
                task_id: output.task_id,
                session_id: output.session_id,
                summary: output.summary,
                error: None,
            })
        })
    }

    /// Executes a single automation immediately with explicit status/error reporting (so e.g.
    /// `WaitingApproval` is recorded as `Failed` with preserved `task_id` rather than `Completed`).
    pub fn run_automation_now_with_outcome_executor<F>(
        &self,
        id: &str,
        now_ms: u64,
        execute: F,
    ) -> Result<AutomationRunRecord, HarnessError>
    where
        F: FnOnce(&AutomationSpec) -> Result<AutomationExecutionOutcome, HarnessError>,
    {
        let target = id.trim();
        let ProductEntity::Workflow(mut wf) = self
            .product_store
            .get_entity(ProductEntityKind::Workflow, target)?
        else {
            return Err(HarnessError::Agent(format!(
                "automation `{target}` not found"
            )));
        };
        let spec = workflow_to_spec(&wf);
        let run_id_raw = format!("run-{}-{}", wf.id.as_str(), Uuid::new_v4());
        let run_id = WorkflowRunId::new(run_id_raw.clone())?;
        let initial_task_id = spec
            .task_id
            .as_deref()
            .and_then(|raw| TaskId::new(raw.to_owned()).ok());

        let mut wf_run = ProductWorkflowRun {
            id: run_id.clone(),
            workflow_id: wf.id.clone(),
            workflow_version: wf.version,
            task_id: initial_task_id.clone(),
            status: ProductWorkflowRunStatus::Running,
            node_projection_ref: None,
            agent_session: None,
            revision: ProductRevision::INITIAL,
        };
        self.product_store
            .create_entity(ProductEntity::WorkflowRun(wf_run.clone()))?;

        let started_at_ms = now_ms;
        let exec_result = execute(&spec);
        let finished_at_ms = now_unix_ms().max(started_at_ms);

        let (final_status, final_task_id, summary, error_text, session_ref) = match exec_result {
            Ok(outcome) => (
                outcome.status,
                outcome.task_id.or(initial_task_id),
                outcome.summary,
                outcome.error,
                outcome
                    .session_id
                    .and_then(|sid| AgentSessionRef::new(sid).ok()),
            ),
            Err(err) => (
                ProductWorkflowRunStatus::Failed,
                initial_task_id,
                String::new(),
                Some(err.to_string()),
                None,
            ),
        };

        let expected_run = ExpectedRevision::new(wf_run.revision.get())?;
        wf_run.task_id = final_task_id.clone();
        wf_run.status = final_status;
        wf_run.agent_session = session_ref;
        wf_run.revision = wf_run.revision.next();
        self.product_store
            .update_entity(ProductEntity::WorkflowRun(wf_run), expected_run)?;

        // Update workflow schedule timestamps (`last_run_at_ms` & `next_run_at_ms`).
        let expected_wf = ExpectedRevision::new(wf.revision.get())?;
        let mut payload = parse_definition_payload(wf.definition_ref.as_deref());
        payload.last_run_at_ms = Some(finished_at_ms);
        payload.next_run_at_ms = if wf.status == ProductWorkflowStatus::Published {
            Some(finished_at_ms.saturating_add(payload.interval_secs.max(1).saturating_mul(1_000)))
        } else {
            None
        };
        if payload.task_id.is_none()
            && let Some(ref tid) = final_task_id
        {
            payload.task_id = Some(tid.as_str().to_owned());
        }
        wf.definition_ref = Some(serde_json::to_string(&payload)?);
        wf.revision = wf.revision.next();
        self.product_store
            .update_entity(ProductEntity::Workflow(wf.clone()), expected_wf)?;

        let record = AutomationRunRecord {
            run_id: run_id_raw,
            automation_id: wf.id.as_str().to_owned(),
            task_id: final_task_id.map(|t| t.as_str().to_owned()),
            status: final_status,
            started_at_ms,
            finished_at_ms: Some(finished_at_ms),
            summary,
            error: error_text,
        };
        self.persist_run_log(&record)?;
        Ok(record)
    }

    /// Evaluates every enabled automation and runs those whose `next_run_at_ms <= now_ms`.
    pub fn tick_due_automations_with_executor<F>(
        &self,
        now_ms: u64,
        mut execute: F,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError>
    where
        F: FnMut(&AutomationSpec) -> Result<AutomationExecutionOutput, HarnessError>,
    {
        self.tick_due_automations_with_outcome_executor(now_ms, |spec| {
            let output = execute(spec)?;
            Ok(AutomationExecutionOutcome {
                status: ProductWorkflowRunStatus::Completed,
                task_id: output.task_id,
                session_id: output.session_id,
                summary: output.summary,
                error: None,
            })
        })
    }

    pub fn tick_due_automations_with_outcome_executor<F>(
        &self,
        now_ms: u64,
        mut execute: F,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError>
    where
        F: FnMut(&AutomationSpec) -> Result<AutomationExecutionOutcome, HarnessError>,
    {
        let automations = self.list_automations()?;
        let mut executed = Vec::new();
        for auto in automations {
            if !auto.enabled {
                continue;
            }
            let due = match auto.next_run_at_ms {
                Some(next_ms) => now_ms >= next_ms,
                None => match auto.last_run_at_ms {
                    Some(last_ms) => {
                        now_ms.saturating_sub(last_ms)
                            >= auto.interval_secs.max(1).saturating_mul(1_000)
                    }
                    None => true,
                },
            };
            if !due {
                continue;
            }
            let record =
                self.run_automation_now_with_outcome_executor(&auto.id, now_ms, |spec| {
                    execute(spec)
                })?;
            executed.push(record);
        }
        Ok(executed)
    }

    fn persist_run_log(&self, record: &AutomationRunRecord) -> Result<(), HarnessError> {
        let db = self.product_store.db();
        let guard = db.lock();
        guard
            .execute(
                "INSERT INTO automation_run_logs
                   (run_id, automation_id, task_id, status, started_at_ms, finished_at_ms, summary, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(run_id) DO UPDATE SET
                   task_id = excluded.task_id,
                   status = excluded.status,
                   finished_at_ms = excluded.finished_at_ms,
                   summary = excluded.summary,
                   error = excluded.error",
                params![
                    record.run_id,
                    record.automation_id,
                    record.task_id.as_deref(),
                    run_status_str(record.status),
                    record.started_at_ms as i64,
                    record.finished_at_ms.map(|v| v as i64),
                    record.summary,
                    record.error.as_deref(),
                ],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        Ok(())
    }
}

fn workflow_to_spec(wf: &ProductWorkflow) -> AutomationSpec {
    let payload = parse_definition_payload(wf.definition_ref.as_deref());
    AutomationSpec {
        id: wf.id.as_str().to_owned(),
        name: wf.name.clone(),
        prompt: payload.prompt,
        interval_secs: payload.interval_secs.max(1),
        project_id: payload.project_id,
        task_id: payload.task_id,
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

const fn run_status_str(status: ProductWorkflowRunStatus) -> &'static str {
    match status {
        ProductWorkflowRunStatus::Queued => "queued",
        ProductWorkflowRunStatus::Running => "running",
        ProductWorkflowRunStatus::Waiting => "waiting",
        ProductWorkflowRunStatus::Completed => "completed",
        ProductWorkflowRunStatus::Cancelled => "cancelled",
        ProductWorkflowRunStatus::Failed => "failed",
    }
}

fn parse_run_status(raw: &str) -> ProductWorkflowRunStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "queued" => ProductWorkflowRunStatus::Queued,
        "running" => ProductWorkflowRunStatus::Running,
        "waiting" => ProductWorkflowRunStatus::Waiting,
        "completed" => ProductWorkflowRunStatus::Completed,
        "cancelled" => ProductWorkflowRunStatus::Cancelled,
        _ => ProductWorkflowRunStatus::Failed,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_service_crud_toggle_tick_and_run_history_work() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = AutomationService::new(Arc::clone(&store)).expect("init automation service");

        let saved = svc
            .save_automation(SaveAutomationInput {
                id: Some("auto-nightly".into()),
                name: "Nightly Audit".into(),
                prompt: "Summarize git status".into(),
                interval_secs: 60,
                project_id: None,
                task_id: None,
                enabled: true,
            })
            .expect("save automation");
        assert_eq!(saved.id, "auto-nightly");
        assert!(saved.enabled);

        let now = now_unix_ms().saturating_add(1_000);
        let due_runs = svc
            .tick_due_automations_with_executor(now, |spec| {
                Ok(AutomationExecutionOutput {
                    task_id: None,
                    session_id: Some("sess-auto-1".into()),
                    summary: format!("Ran: {}", spec.prompt),
                })
            })
            .expect("tick due");
        assert_eq!(due_runs.len(), 1);
        assert_eq!(due_runs[0].status, ProductWorkflowRunStatus::Completed);
        assert_eq!(due_runs[0].summary, "Ran: Summarize git status");

        // Immediately ticking again at `now` should NOT fire because `next_run_at_ms` advanced +60s.
        let second_tick = svc
            .tick_due_automations_with_executor(now, |_| {
                panic!("should not fire before interval elapses")
            })
            .expect("second tick");
        assert!(second_tick.is_empty());

        // Persisted `ProductEntity::WorkflowRun` exists in `product.db`.
        let runs_in_db = store
            .list_entities(ProductEntityKind::WorkflowRun)
            .expect("list workflow runs");
        assert_eq!(runs_in_db.len(), 1);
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
            svc.tick_due_automations_with_executor(far_future, |_| panic!("disabled"))
                .expect("tick disabled")
                .is_empty()
        );

        assert!(svc.delete_automation("auto-nightly").expect("delete"));
        assert!(
            svc.list_automations()
                .expect("list after delete")
                .is_empty()
        );
    }
}
