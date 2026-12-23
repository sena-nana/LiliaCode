use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    AgentSessionRef, ConversationId, ExpectedRevision, ProductEntity, ProductEntityKind,
    ProductRevision, ProductWorkflow, ProductWorkflowRun, ProductWorkflowRunStatus,
    ProductWorkflowStatus, WorkflowId, WorkflowRunId,
};
use lilia_storage::{ProductRepository as _, SqliteProductStore};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::HarnessError;
use crate::permission_mode::LiliaPermissionMode;

const DEFAULT_AUTOMATION_LEASE_MS: u64 = 120_000;
const DEFAULT_LEASE_RENEW_INTERVAL_MS: u64 = 40_000;

const AUTOMATION_RUN_LOGS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS automation_run_logs (
  run_id TEXT PRIMARY KEY NOT NULL,
  automation_id TEXT NOT NULL,
  conversation_id TEXT,
  status TEXT NOT NULL,
  run_status TEXT,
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
}

impl AutomationRunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "waiting_approval" | "waiting" => Self::WaitingApproval,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            _ => Self::Failed,
        }
    }

    pub const fn from_product_status(status: ProductWorkflowRunStatus) -> Self {
        match status {
            ProductWorkflowRunStatus::Queued => Self::Queued,
            ProductWorkflowRunStatus::Running => Self::Running,
            ProductWorkflowRunStatus::Waiting => Self::WaitingApproval,
            ProductWorkflowRunStatus::Completed => Self::Completed,
            ProductWorkflowRunStatus::Cancelled => Self::Cancelled,
            ProductWorkflowRunStatus::Failed => Self::Failed,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationExecutionOutput {
    pub conversation_id: Option<ConversationId>,
    pub session_id: Option<String>,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationExecutionOutcome {
    pub status: ProductWorkflowRunStatus,
    pub conversation_id: Option<ConversationId>,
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
            ensure_automation_run_log_columns(&guard)?;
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
        let target = id.trim();
        if target.is_empty() {
            return Ok(false);
        }
        let db = self.product_store.db();
        let mut guard = db.lock();
        let tx = guard
            .transaction()
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let _ = tx
            .execute(
                "DELETE FROM automation_run_logs WHERE automation_id = ?1",
                params![target],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let deleted = tx
            .execute(
                "DELETE FROM product_entities WHERE kind = 'workflow' AND id = ?1",
                params![target],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        tx.commit()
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
                "SELECT run_id, automation_id, conversation_id, status, run_status, started_at_ms, finished_at_ms, summary, error
                 FROM automation_run_logs
                 ORDER BY started_at_ms DESC, run_id DESC",
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let status = parse_run_status(&row.get::<_, String>(3)?);
                let run_status = row
                    .get::<_, Option<String>>(4)?
                    .map(|raw| AutomationRunStatus::parse(&raw))
                    .unwrap_or_else(|| AutomationRunStatus::from_product_status(status));
                Ok(AutomationRunRecord {
                    run_id: row.get(0)?,
                    automation_id: row.get(1)?,
                    conversation_id: row.get(2)?,
                    status,
                    run_status,
                    started_at_ms: row.get::<_, i64>(5)?.max(0) as u64,
                    finished_at_ms: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
                    summary: row.get(7)?,
                    error: row.get(8)?,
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
                conversation_id: output.conversation_id,
                session_id: output.session_id,
                summary: output.summary,
                error: None,
            })
        })
    }

    /// Executes a single automation immediately with explicit status/error reporting (so e.g.
    /// `WaitingApproval` is recorded as `Failed` with preserved `conversation_id` rather than `Completed`).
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
        let initial_conversation_id = spec
            .conversation_id
            .as_deref()
            .and_then(|raw| ConversationId::new(raw.to_owned()).ok());

        let mut wf_run = ProductWorkflowRun {
            id: run_id.clone(),
            workflow_id: wf.id.clone(),
            workflow_version: wf.version,
            conversation_id: initial_conversation_id.clone(),
            status: ProductWorkflowRunStatus::Running,
            node_projection_ref: None,
            agent_session: None,
            revision: ProductRevision::INITIAL,
        };
        self.product_store.create_workflow_run(wf_run.clone())?;

        let started_at_ms = now_ms;
        let exec_result = execute(&spec);
        let finished_at_ms = now_unix_ms().max(started_at_ms);

        let (final_status, final_conversation_id, summary, error_text, session_ref) =
            match exec_result {
                Ok(outcome) => (
                    outcome.status,
                    outcome.conversation_id.or(initial_conversation_id),
                    outcome.summary,
                    outcome.error,
                    outcome
                        .session_id
                        .and_then(|sid| AgentSessionRef::new(sid).ok()),
                ),
                Err(err) => (
                    ProductWorkflowRunStatus::Failed,
                    initial_conversation_id,
                    String::new(),
                    Some(err.to_string()),
                    None,
                ),
            };

        let expected_run = ExpectedRevision::new(wf_run.revision.get())?;
        wf_run.conversation_id = final_conversation_id.clone();
        wf_run.status = final_status;
        wf_run.agent_session = session_ref;
        wf_run.revision = wf_run.revision.next();
        self.product_store
            .update_workflow_run(wf_run, expected_run)?;

        // Update workflow schedule timestamps (`last_run_at_ms` & `next_run_at_ms`).
        let expected_wf = ExpectedRevision::new(wf.revision.get())?;
        let mut payload = parse_definition_payload(wf.definition_ref.as_deref());
        payload.last_run_at_ms = Some(finished_at_ms);
        payload.next_run_at_ms = if wf.status == ProductWorkflowStatus::Published {
            Some(
                compute_next_run_ms(
                    payload.cron_expr.as_deref(),
                    payload.timezone.as_deref(),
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
        if payload.conversation_id.is_none()
            && let Some(ref tid) = final_conversation_id
        {
            payload.conversation_id = Some(tid.as_str().to_owned());
        }
        wf.definition_ref = Some(serde_json::to_string(&payload)?);
        wf.revision = wf.revision.next();
        self.product_store
            .update_workflow(wf.clone(), expected_wf)?;

        let run_status = AutomationRunStatus::from_product_status(final_status);
        let record = AutomationRunRecord {
            run_id: run_id_raw,
            automation_id: wf.id.as_str().to_owned(),
            conversation_id: final_conversation_id.map(|t| t.as_str().to_owned()),
            status: final_status,
            run_status,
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
                conversation_id: output.conversation_id,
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

    pub fn renew_lease(
        &self,
        automation_id: &str,
        owner_id: &str,
        now_ms: u64,
        lease_ttl_ms: u64,
    ) -> Result<bool, HarnessError> {
        let expires_at = now_ms.saturating_add(lease_ttl_ms.max(1_000));
        let db = self.product_store.db();
        let guard = db.lock();
        let updated = guard
            .execute(
                "UPDATE automation_leases
                 SET leased_until_ms = ?3
                 WHERE automation_id = ?1 AND owner_id = ?2",
                params![automation_id.trim(), owner_id.trim(), expires_at as i64],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        Ok(updated > 0)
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
        execute: F,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError>
    where
        F: FnMut(&AutomationSpec) -> Result<AutomationExecutionOutcome, HarnessError>,
    {
        self.tick_due_automations_with_lease_config(
            now_ms,
            DEFAULT_AUTOMATION_LEASE_MS,
            DEFAULT_LEASE_RENEW_INTERVAL_MS,
            execute,
        )
    }

    pub fn tick_due_automations_with_lease_config<F>(
        &self,
        now_ms: u64,
        lease_ttl_ms: u64,
        renew_interval_ms: u64,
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
            if !self.try_claim_automation_lease(&auto.id, &owner_id, now_ms, lease_ttl_ms)? {
                continue;
            }
            let mut lease_guard = AutomationLeaseGuard::new(self, &auto.id, &owner_id);
            // Re-verify fresh spec after claiming the cross-process SQLite lease.
            let fresh = self.get_automation(&auto.id)?;
            let run_result = if let Some(current) = fresh
                && is_automation_due(&current, now_ms)
            {
                let hb_stop = Arc::clone(&lease_guard.stop_heartbeat);
                let hb_svc = self.clone();
                let hb_auto_id = current.id.clone();
                let hb_owner = owner_id.clone();
                let step_ms = renew_interval_ms.clamp(25, lease_ttl_ms.max(50) / 2);
                lease_guard.hb_thread = std::thread::Builder::new()
                    .name(format!("auto-lease-hb-{}", current.id))
                    .spawn(move || {
                        let mut elapsed = 0u64;
                        while !hb_stop.load(Ordering::Acquire) {
                            let sleep_ms = 25u64.min(step_ms.saturating_sub(elapsed).max(1));
                            std::thread::sleep(Duration::from_millis(sleep_ms));
                            elapsed = elapsed.saturating_add(sleep_ms);
                            if hb_stop.load(Ordering::Acquire) {
                                break;
                            }
                            if elapsed >= step_ms {
                                elapsed = 0;
                                let _ = hb_svc.renew_lease(
                                    &hb_auto_id,
                                    &hb_owner,
                                    now_unix_ms(),
                                    lease_ttl_ms,
                                );
                            }
                        }
                    })
                    .ok();

                let outcome =
                    self.run_automation_now_with_outcome_executor(&current.id, now_ms, |spec| {
                        execute(spec)
                    });
                Some(outcome)
            } else {
                None
            };
            drop(lease_guard);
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
                   (run_id, automation_id, conversation_id, status, run_status, started_at_ms, finished_at_ms, summary, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(run_id) DO UPDATE SET
                   conversation_id = excluded.conversation_id,
                   status = excluded.status,
                   run_status = excluded.run_status,
                   finished_at_ms = excluded.finished_at_ms,
                   summary = excluded.summary,
                   error = excluded.error",
                params![
                    record.run_id,
                    record.automation_id,
                    record.conversation_id.as_deref(),
                    run_status_str(record.status),
                    record.run_status.as_str(),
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

struct AutomationLeaseGuard<'a> {
    svc: &'a AutomationService,
    automation_id: String,
    owner_id: String,
    stop_heartbeat: Arc<AtomicBool>,
    hb_thread: Option<std::thread::JoinHandle<()>>,
}

impl<'a> AutomationLeaseGuard<'a> {
    fn new(svc: &'a AutomationService, automation_id: &str, owner_id: &str) -> Self {
        Self {
            svc,
            automation_id: automation_id.to_owned(),
            owner_id: owner_id.to_owned(),
            stop_heartbeat: Arc::new(AtomicBool::new(false)),
            hb_thread: None,
        }
    }
}

impl Drop for AutomationLeaseGuard<'_> {
    fn drop(&mut self) {
        self.stop_heartbeat.store(true, Ordering::Release);
        if let Some(handle) = self.hb_thread.take() {
            let _ = handle.join();
        }
        let _ = self
            .svc
            .release_automation_lease(&self.automation_id, &self.owner_id);
    }
}

fn ensure_automation_run_log_columns(conn: &rusqlite::Connection) -> Result<(), HarnessError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(automation_run_logs)")
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|err| HarnessError::Persistence(err.to_string()))?
        .filter_map(Result::ok)
        .collect();
    if !cols.iter().any(|c| c == "run_status") {
        conn.execute(
            "ALTER TABLE automation_run_logs ADD COLUMN run_status TEXT",
            [],
        )
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;
    }
    Ok(())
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
            .tick_due_automations_with_executor(now, |spec| {
                Ok(AutomationExecutionOutput {
                    conversation_id: None,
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
        assert!(
            svc.list_automation_runs(Some("auto-nightly"))
                .expect("cascade deletes run logs")
                .is_empty()
        );
    }

    #[test]
    fn cron_parser_and_atomic_lease_prevent_duplicate_firing() {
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
            svc.renew_lease("auto-1", "desktop", 50_000, 60_000)
                .expect("renew lease extends deadline")
        );
        // At 61_000ms the original lease would have expired, but renewal pushed it to 110_000ms.
        assert!(
            !svc.try_claim_automation_lease("auto-1", "daemon", 61_000, 60_000)
                .expect("daemon still blocked by renewed lease")
        );
        assert!(
            svc.try_claim_automation_lease("auto-1", "daemon", 111_000, 60_000)
                .expect("daemon claims after renewed expiry")
        );
    }

    #[test]
    fn lease_heartbeat_prevents_double_fire_and_waiting_approval_status_is_explicit() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = AutomationService::new(Arc::clone(&store)).expect("init svc");

        svc.save_automation(SaveAutomationInput {
            id: Some("auto-long-approval".into()),
            name: "Long Job".into(),
            prompt: "Run slow check".into(),
            interval_secs: 60,
            cron_expr: None,
            permission_mode: None,
            cost_limit_cents: None,
            project_id: None,
            conversation_id: None,
            enabled: true,
        })
        .expect("save");

        let now = now_unix_ms();
        let svc_concurrent = svc.clone();
        let runs = svc
            .tick_due_automations_with_lease_config(now, 1_000, 50, |spec| {
                // Sleep past the initial lease window (or wait for heartbeat) and verify another worker cannot claim
                std::thread::sleep(Duration::from_millis(120));
                assert!(
                    !svc_concurrent
                        .try_claim_automation_lease(&spec.id, "other-daemon", now_unix_ms(), 1_000)
                        .expect("lease check"),
                    "concurrent worker must be blocked while heartbeat renews lease"
                );
                Ok(AutomationExecutionOutcome {
                    status: ProductWorkflowRunStatus::Waiting,
                    conversation_id: None,
                    session_id: None,
                    summary: "Paused pending approval".into(),
                    error: None,
                })
            })
            .expect("tick with heartbeat");

        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, ProductWorkflowRunStatus::Waiting);
        assert_eq!(runs[0].run_status, AutomationRunStatus::WaitingApproval);
        assert!(runs[0].is_waiting_approval());

        let persisted = svc
            .list_automation_runs(Some("auto-long-approval"))
            .expect("list runs");
        assert_eq!(persisted.len(), 1);
        assert_eq!(
            persisted[0].run_status,
            AutomationRunStatus::WaitingApproval
        );
        assert!(persisted[0].is_waiting_approval());
    }

    #[test]
    fn lease_raii_guard_releases_on_panic_and_cron_handles_dst_iana_and_clearing_timezone() {
        // 1. RAII Drop guard stops heartbeat and releases SQLite lease even if executor panics
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = AutomationService::new(Arc::clone(&store)).expect("init svc");
        svc.save_automation(SaveAutomationInput {
            id: Some("auto-panic".into()),
            name: "Panic Job".into(),
            prompt: "boom".into(),
            interval_secs: 60,
            cron_expr: None,
            permission_mode: None,
            cost_limit_cents: None,
            project_id: None,
            conversation_id: None,
            enabled: true,
        })
        .unwrap();

        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = svc.tick_due_automations_with_lease_config(now_unix_ms(), 60_000, 25, |_| {
                panic!("simulated executor panic");
            });
        }));
        assert!(panic_res.is_err());
        // Another worker can immediately claim the lease because Drop released it cleanly!
        assert!(
            svc.try_claim_automation_lease("auto-panic", "other-worker", now_unix_ms(), 60_000)
                .unwrap(),
            "lease must be released by RAII Drop guard after panic"
        );

        // 2. Timezone validation (±14:00 + IANA zones) and clearing back to None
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

        // 3. AutomationSpec.timezone persisted, used by is_automation_due, and clearable back to None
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
