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
use crate::permission_mode::LiliaPermissionMode;

const DEFAULT_AUTOMATION_LEASE_MS: u64 = 120_000;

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
CREATE TABLE IF NOT EXISTS automation_leases (
  automation_id TEXT PRIMARY KEY NOT NULL,
  owner_id TEXT NOT NULL,
  leased_until_ms INTEGER NOT NULL
);
"#;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationSpec {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub interval_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<LiliaPermissionMode>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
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
    cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission_mode: Option<LiliaPermissionMode>,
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
        let cron_expr = input
            .cron_expr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(ref expr) = cron_expr {
            validate_cron_expr(expr)?;
        }
        let permission_mode = input.permission_mode;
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
                    cron_expr: cron_expr.clone(),
                    permission_mode,
                    project_id,
                    task_id,
                    last_run_at_ms: prev.last_run_at_ms,
                    next_run_at_ms: if input.enabled {
                        Some(compute_next_run_ms(
                            cron_expr.as_deref(),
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
                let next_run_at_ms = if input.enabled {
                    if let Some(ref expr) = cron_expr {
                        Some(next_cron_run_after_ms(expr, now_ms)?)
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
                    permission_mode,
                    project_id,
                    task_id,
                    last_run_at_ms: None,
                    next_run_at_ms,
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
            Some(compute_next_run_ms(
                payload.cron_expr.as_deref(),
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
            Some(
                compute_next_run_ms(
                    payload.cron_expr.as_deref(),
                    payload.interval_secs.max(1),
                    Some(finished_at_ms),
                    finished_at_ms,
                )
                .unwrap_or_else(|_| {
                    finished_at_ms
                        .saturating_add(payload.interval_secs.max(1).saturating_mul(1_000))
                }),
            )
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

    pub fn try_claim_automation_lease(
        &self,
        automation_id: &str,
        owner_id: &str,
        now_ms: u64,
        lease_ttl_ms: u64,
    ) -> Result<bool, HarnessError> {
        let expires_at = now_ms.saturating_add(lease_ttl_ms.max(1_000));
        let db = self.product_store.db();
        let guard = db.lock();
        let changed = guard
            .execute(
                "INSERT INTO automation_leases (automation_id, owner_id, leased_until_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(automation_id) DO UPDATE SET
                   owner_id = excluded.owner_id,
                   leased_until_ms = excluded.leased_until_ms
                 WHERE automation_leases.leased_until_ms <= ?4
                    OR automation_leases.owner_id = excluded.owner_id",
                params![
                    automation_id.trim(),
                    owner_id.trim(),
                    expires_at as i64,
                    now_ms as i64
                ],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        Ok(changed > 0)
    }

    pub fn release_automation_lease(
        &self,
        automation_id: &str,
        owner_id: &str,
    ) -> Result<bool, HarnessError> {
        let db = self.product_store.db();
        let guard = db.lock();
        let deleted = guard
            .execute(
                "DELETE FROM automation_leases WHERE automation_id = ?1 AND owner_id = ?2",
                params![automation_id.trim(), owner_id.trim()],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        Ok(deleted > 0)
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
        let owner_id = format!("tick-{}", Uuid::new_v4());
        let mut executed = Vec::new();
        for auto in automations {
            if !is_automation_due(&auto, now_ms) {
                continue;
            }
            if !self.try_claim_automation_lease(
                &auto.id,
                &owner_id,
                now_ms,
                DEFAULT_AUTOMATION_LEASE_MS,
            )? {
                continue;
            }
            // Re-verify fresh spec after claiming the cross-process SQLite lease.
            let fresh = self.get_automation(&auto.id)?;
            let run_result = if let Some(current) = fresh
                && is_automation_due(&current, now_ms)
            {
                Some(
                    self.run_automation_now_with_outcome_executor(&current.id, now_ms, |spec| {
                        execute(spec)
                    }),
                )
            } else {
                None
            };
            let _ = self.release_automation_lease(&auto.id, &owner_id);
            if let Some(res) = run_result {
                executed.push(res?);
            }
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

fn is_automation_due(auto: &AutomationSpec, now_ms: u64) -> bool {
    if !auto.enabled {
        return false;
    }
    match auto.next_run_at_ms {
        Some(next_ms) => now_ms >= next_ms,
        None => match auto.last_run_at_ms {
            Some(last_ms) => {
                if let Some(ref expr) = auto.cron_expr
                    && let Ok(next) = next_cron_run_after_ms(expr, last_ms)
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
    interval_secs: u64,
    last_run_at_ms: Option<u64>,
    now_ms: u64,
) -> Result<u64, HarnessError> {
    if let Some(expr) = cron_expr {
        let anchor = last_run_at_ms.unwrap_or(now_ms);
        return next_cron_run_after_ms(expr, anchor);
    }
    Ok(last_run_at_ms
        .map(|last| last.saturating_add(interval_secs.max(1).saturating_mul(1_000)))
        .unwrap_or(now_ms))
}

fn workflow_to_spec(wf: &ProductWorkflow) -> AutomationSpec {
    let payload = parse_definition_payload(wf.definition_ref.as_deref());
    AutomationSpec {
        id: wf.id.as_str().to_owned(),
        name: wf.name.clone(),
        prompt: payload.prompt,
        interval_secs: payload.interval_secs.max(1),
        cron_expr: payload.cron_expr,
        permission_mode: payload.permission_mode,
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
        let minute = (unix_minute % 60) as usize;
        let total_hours = unix_minute / 60;
        let hour = (total_hours % 24) as usize;
        let days_since_epoch = (total_hours / 24) as i64;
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

    pub fn next_after_ms(&self, after_ms: u64) -> Result<u64, HarnessError> {
        let mut candidate_minute = (after_ms / 60_000).saturating_add(1);
        // Search up to ~4 years (2,102,400 minutes) to cover Feb 29 leap years.
        let max_minute = candidate_minute.saturating_add(4 * 366 * 24 * 60);
        while candidate_minute <= max_minute {
            if self.matches_unix_minute(candidate_minute) {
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
                cron_expr: None,
                permission_mode: Some(LiliaPermissionMode::Bypass),
                project_id: None,
                task_id: None,
                enabled: true,
            })
            .expect("save automation");
        assert_eq!(saved.id, "auto-nightly");
        assert_eq!(saved.permission_mode, Some(LiliaPermissionMode::Bypass));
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

    #[test]
    fn cron_parser_and_atomic_lease_prevent_duplicate_firing() {
        validate_cron_expr("*/15 9-17 * * mon-fri").expect("valid cron");
        assert!(validate_cron_expr("invalid cron").is_err());

        // 2026-01-05 09:00:00 UTC is Monday (1_767_603_600_000 ms).
        // Next `*/15 9-17 * * mon-fri` after 09:00:00 should be 09:15:00 (+900_000 ms).
        let mon_09_00_ms: u64 = 1_767_603_600_000;
        let next = next_cron_run_after_ms("*/15 9-17 * * mon-fri", mon_09_00_ms).expect("next");
        assert_eq!(next, mon_09_00_ms + 15 * 60_000);

        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = AutomationService::new(store).expect("init svc");
        assert!(
            svc.try_claim_automation_lease("auto-1", "desktop", 1_000, 60_000)
                .expect("desktop claims")
        );
        assert!(
            !svc.try_claim_automation_lease("auto-1", "daemon", 1_500, 60_000)
                .expect("daemon blocked while lease active")
        );
        assert!(
            svc.try_claim_automation_lease("auto-1", "daemon", 61_000, 60_000)
                .expect("daemon claims after expiry")
        );
    }
}
