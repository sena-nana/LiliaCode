//! Runs of workflows and the attempts at their steps.

use lilia_contracts::{
    AgentSessionRef, ConversationId, ExpectedRevision, ProductEntity, ProductEntityKind,
    ProductError, ProductResult, ProductWorkflow, ProductWorkflowRun, ProductWorkflowRunStatus,
    ProjectId, WorkflowAction, WorkflowDefinition, WorkflowId, WorkflowRunId, WorkflowStepRun,
};
use rusqlite::{Connection, Row, params};

use crate::SqliteProductStore;
use crate::product::{db_err, encode_json, entity_on, invalid_id, update_entity_on};

/// A run that starts with the first step of `definition`.
pub struct NewWorkflowRun {
    pub id: WorkflowRunId,
    pub definition: WorkflowDefinition,
    /// Where the step takes place, if that is known already.
    pub conversation_id: Option<ConversationId>,
    pub turn_id: String,
    /// Unix epoch milliseconds.
    pub started_at: i64,
}

/// How an attempt at a step ended, or that it waits for the user.
pub struct WorkflowStepResult {
    pub status: ProductWorkflowRunStatus,
    pub agent_session: Option<AgentSessionRef>,
    /// Set if the step did not start when it was recorded, 0 if nobody knows when.
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub summary: String,
    pub error: Option<String>,
}

impl SqliteProductStore {
    /// Records that a run starts. `plan` gets the stored workflow and whether a run of it is still
    /// running; it can change the workflow and returns `None` to start nothing.
    pub fn start_workflow_run(
        &self,
        workflow_id: &str,
        plan: impl FnOnce(&mut ProductWorkflow, bool) -> Option<NewWorkflowRun>,
    ) -> ProductResult<Option<ProductWorkflowRun>> {
        self.in_transaction(|conn| {
            let mut workflow = workflow_on(conn, workflow_id)?;
            let running = conn
                .query_row(
                    "SELECT EXISTS(
                       SELECT 1 FROM workflow_runs WHERE workflow_id = ?1 AND status = 'running'
                     )",
                    params![workflow_id],
                    |row| row.get(0),
                )
                .map_err(db_err)?;
            let stored = workflow.clone();
            let new = plan(&mut workflow, running);
            store_changed_on(conn, &stored, workflow.clone())?;
            let Some(new) = new else {
                return Ok(None);
            };
            let Some(step) = new.definition.steps.first() else {
                return Err(ProductError::InvalidInput {
                    field: "steps".into(),
                    message: "a workflow needs a step".into(),
                });
            };
            let WorkflowAction::Agent(agent) = &step.action;
            // A version never changes, so the first run of it stored the same.
            conn.execute(
                "INSERT INTO workflow_versions VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
                params![
                    workflow_id,
                    workflow.version as i64,
                    encode_json(&new.definition)?
                ],
            )
            .map_err(db_err)?;
            conn.execute(
                "INSERT INTO workflow_runs(
                   id, workflow_id, workflow_version, name, status, project_id, permission_mode,
                   cost_limit_cents
                 ) VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7)",
                params![
                    new.id.as_str(),
                    workflow_id,
                    workflow.version as i64,
                    workflow.name,
                    agent.project_id,
                    agent.permission_mode,
                    agent.cost_limit_cents.map(|cents| cents as i64),
                ],
            )
            .map_err(db_err)?;
            conn.execute(
                "INSERT INTO workflow_steps(
                   run_id, step_id, attempt, status, conversation_id, turn_id, started_at
                 ) VALUES (?1, ?2, 1, 'running', ?3, ?4, ?5)",
                params![
                    new.id.as_str(),
                    step.id,
                    new.conversation_id.as_ref().map(ConversationId::as_str),
                    new.turn_id,
                    new.started_at,
                ],
            )
            .map_err(db_err)?;
            Ok(runs_on(conn, "id = ?1", new.id.as_str())?.pop())
        })
    }

    /// Records where a running step takes place. Returns whether this attempt is still running.
    pub fn set_workflow_step_conversation(
        &self,
        run_id: &WorkflowRunId,
        step: &WorkflowStepRun,
        conversation_id: &ConversationId,
    ) -> ProductResult<bool> {
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE workflow_steps SET conversation_id = ?4
                     WHERE run_id = ?1 AND step_id = ?2 AND attempt = ?3 AND status = 'running'",
                    params![
                        run_id.as_str(),
                        step.step_id,
                        step.attempt,
                        conversation_id.as_str()
                    ],
                )
                .map_err(db_err)?;
            Ok(changed > 0)
        })
    }

    /// If a step wants the turn `turn_id` of the conversation, it wants `next` from now on.
    pub fn follow_workflow_turn(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        next: &str,
    ) -> ProductResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE workflow_steps SET turn_id = ?3 WHERE conversation_id = ?1 AND turn_id = ?2",
                params![conversation_id.as_str(), turn_id, next],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    /// Records how a step ended and lets `update` change the workflow. Returns `false` and changes
    /// nothing if this attempt is not running any more, because then the result is too late.
    pub fn finish_workflow_step(
        &self,
        run_id: &WorkflowRunId,
        step: &WorkflowStepRun,
        result: &WorkflowStepResult,
        update: impl FnOnce(&mut ProductWorkflow),
    ) -> ProductResult<bool> {
        self.in_transaction(|conn| {
            let changed = conn
                .execute(
                    "UPDATE workflow_steps
                     SET status = ?4, agent_session = ?5, finished_at = ?6, summary = ?7, error = ?8,
                         started_at = COALESCE(?9, started_at),
                         waits_for = CASE ?4 WHEN 'waiting' THEN 'answer' END
                     WHERE run_id = ?1 AND step_id = ?2 AND attempt = ?3 AND status = 'running'",
                    params![
                        run_id.as_str(),
                        step.step_id,
                        step.attempt,
                        status_to_str(result.status),
                        result.agent_session.as_ref().map(AgentSessionRef::as_str),
                        result.finished_at,
                        result.summary,
                        result.error,
                        result.started_at,
                    ],
                )
                .map_err(db_err)?;
            if changed == 0 {
                return Ok(false);
            }
            conn.execute(
                "UPDATE workflow_runs SET status = ?2 WHERE id = ?1",
                params![run_id.as_str(), status_to_str(result.status)],
            )
            .map_err(db_err)?;
            let workflow_id: String = conn
                .query_row(
                    "SELECT workflow_id FROM workflow_runs WHERE id = ?1",
                    params![run_id.as_str()],
                    |row| row.get(0),
                )
                .map_err(db_err)?;
            // What happened is recorded even if the workflow cannot be read any more.
            if let Ok(stored) = workflow_on(conn, &workflow_id) {
                let mut workflow = stored.clone();
                update(&mut workflow);
                store_changed_on(conn, &stored, workflow)?;
            }
            Ok(true)
        })
    }

    /// The runs of `workflow_id`, or of every workflow, with the ones started last first.
    pub fn list_workflow_runs(
        &self,
        workflow_id: Option<&str>,
    ) -> ProductResult<Vec<ProductWorkflowRun>> {
        self.with_conn(|conn| match workflow_id {
            Some(id) => runs_on(conn, "workflow_id = ?1", id),
            None => runs_on(conn, "?1 = ''", ""),
        })
    }

    pub fn list_running_workflow_runs(&self) -> ProductResult<Vec<ProductWorkflowRun>> {
        self.with_conn(|conn| runs_on(conn, "run.status = ?1", "running"))
    }

    pub fn get_workflow_run(
        &self,
        id: &WorkflowRunId,
    ) -> ProductResult<Option<ProductWorkflowRun>> {
        self.with_conn(|conn| Ok(runs_on(conn, "id = ?1", id.as_str())?.pop()))
    }

    /// Deletes a workflow with its versions and runs. Returns whether it existed.
    pub fn delete_workflow(&self, id: &str) -> ProductResult<bool> {
        self.in_transaction(|conn| {
            for table in ["workflow_versions", "workflow_runs"] {
                conn.execute(
                    &format!("DELETE FROM {table} WHERE workflow_id = ?1"),
                    params![id],
                )
                .map_err(db_err)?;
            }
            let deleted = conn
                .execute(
                    "DELETE FROM product_entities WHERE kind = 'workflow' AND id = ?1",
                    params![id],
                )
                .map_err(db_err)?;
            Ok(deleted > 0)
        })
    }

    fn in_transaction<T>(
        &self,
        change: impl FnOnce(&Connection) -> ProductResult<T>,
    ) -> ProductResult<T> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            let value = change(&transaction)?;
            transaction.commit().map_err(db_err)?;
            Ok(value)
        })
    }
}

fn workflow_on(conn: &Connection, id: &str) -> ProductResult<ProductWorkflow> {
    match entity_on(conn, ProductEntityKind::Workflow, id)? {
        Some(ProductEntity::Workflow(workflow)) => Ok(workflow),
        _ => Err(ProductError::NotFound {
            entity: ProductEntityKind::Workflow.as_str().into(),
            id: id.into(),
        }),
    }
}

fn store_changed_on(
    conn: &Connection,
    stored: &ProductWorkflow,
    mut workflow: ProductWorkflow,
) -> ProductResult<()> {
    if *stored == workflow {
        return Ok(());
    }
    workflow.revision = stored.revision.next();
    update_entity_on(
        conn,
        &ProductEntity::Workflow(workflow),
        ExpectedRevision::from(stored.revision),
    )
}

fn runs_on(
    conn: &Connection,
    condition: &str,
    value: &str,
) -> ProductResult<Vec<ProductWorkflowRun>> {
    let mut statement = conn
        .prepare(&format!(
            "SELECT id, workflow_id, workflow_version, step_id, attempt, step.status,
                    conversation_id, agent_session, started_at, finished_at, summary, error,
                    turn_id, name, run.status, project_id
             FROM workflow_runs AS run JOIN workflow_steps AS step ON run_id = id
             WHERE {condition}
             ORDER BY MIN(started_at) OVER (PARTITION BY id) DESC, id DESC, sequence"
        ))
        .map_err(db_err)?;
    let rows = statement
        .query_map(params![value], |row| Ok((run_from(row)?, step_from(row)?)))
        .map_err(db_err)?;
    let mut runs: Vec<ProductWorkflowRun> = Vec::new();
    for row in rows {
        let (run, step) = row.map_err(db_err)?;
        match runs.last_mut() {
            Some(last) if last.id == run.id => last.steps.push(step),
            _ => runs.push(ProductWorkflowRun {
                steps: vec![step],
                ..run
            }),
        }
    }
    Ok(runs)
}

fn run_from(row: &Row<'_>) -> rusqlite::Result<ProductWorkflowRun> {
    Ok(ProductWorkflowRun {
        id: WorkflowRunId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        workflow_id: WorkflowId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
        workflow_version: row.get::<_, i64>(2)?.max(0) as u64,
        name: row.get(13)?,
        status: status_from_str(&row.get::<_, String>(14)?),
        project_id: row
            .get::<_, Option<String>>(15)?
            .and_then(|id| ProjectId::new(id).ok()),
        steps: Vec::new(),
    })
}

fn step_from(row: &Row<'_>) -> rusqlite::Result<WorkflowStepRun> {
    Ok(WorkflowStepRun {
        step_id: row.get(3)?,
        attempt: row.get(4)?,
        status: status_from_str(&row.get::<_, String>(5)?),
        conversation_id: row
            .get::<_, Option<String>>(6)?
            .and_then(|id| ConversationId::new(id).ok()),
        agent_session: row
            .get::<_, Option<String>>(7)?
            .and_then(|id| AgentSessionRef::new(id).ok()),
        turn_id: row.get(12)?,
        started_at: row.get(8)?,
        finished_at: row.get(9)?,
        summary: row.get(10)?,
        error: row.get(11)?,
    })
}

const fn status_to_str(status: ProductWorkflowRunStatus) -> &'static str {
    match status {
        ProductWorkflowRunStatus::Queued => "queued",
        ProductWorkflowRunStatus::Running => "running",
        ProductWorkflowRunStatus::Waiting => "waiting",
        ProductWorkflowRunStatus::Completed => "completed",
        ProductWorkflowRunStatus::Cancelled => "cancelled",
        ProductWorkflowRunStatus::Failed => "failed",
        ProductWorkflowRunStatus::Interrupted => "interrupted",
    }
}

fn status_from_str(value: &str) -> ProductWorkflowRunStatus {
    match value {
        "queued" => ProductWorkflowRunStatus::Queued,
        "running" => ProductWorkflowRunStatus::Running,
        "waiting" => ProductWorkflowRunStatus::Waiting,
        "completed" => ProductWorkflowRunStatus::Completed,
        "cancelled" => ProductWorkflowRunStatus::Cancelled,
        "interrupted" => ProductWorkflowRunStatus::Interrupted,
        _ => ProductWorkflowRunStatus::Failed,
    }
}
