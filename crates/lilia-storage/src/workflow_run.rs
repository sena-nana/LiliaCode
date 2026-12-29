//! Workflows, their runs, the attempts at the steps and the events that are to start runs. This
//! module stores what it is given; how a run goes on is decided in `lilia-product`.

use lilia_contracts::{
    AgentSessionRef, ConversationId, ExpectedRevision, ProductEntity, ProductEntityKind,
    ProductEventSequence, ProductResult, ProductWorkflow, ProductWorkflowRun,
    ProductWorkflowRunStatus, ProjectId, StepWait, TaskId, WorkflowDefinition, WorkflowId,
    WorkflowRunId, WorkflowStepRun,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::product::{
    db_err, decode_json, encode_json, entity_on, insert_entity_on, invalid_id, update_entity_on,
};
use crate::{ProductTx, SqliteProductStore};

/// An event that is to start a workflow for a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowTrigger {
    pub workflow_id: WorkflowId,
    pub event: ProductEventSequence,
    pub task_id: TaskId,
    /// Of the run it starts.
    pub chain_depth: u32,
    /// The event, or the run started without one, that all this goes back to.
    pub origin: String,
    /// It starts nothing, because its origin started enough. Only a run that says so is recorded.
    pub is_refused: bool,
}

impl ProductTx<'_> {
    pub fn workflow(&self, id: &str) -> ProductResult<Option<ProductWorkflow>> {
        let entity = entity_on(self.conn, ProductEntityKind::Workflow, id)?;
        Ok(entity.and_then(|entity| match entity {
            ProductEntity::Workflow(workflow) => Some(workflow),
            _ => None,
        }))
    }

    /// Those that cannot be read are left out.
    pub fn workflows(&self) -> ProductResult<Vec<ProductWorkflow>> {
        self.conn
            .prepare(
                "SELECT payload_json FROM product_entities WHERE kind = 'workflow' ORDER BY id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| Ok(decode_json(&row.get::<_, String>(0)?).ok()))?
                    .collect::<rusqlite::Result<Vec<Option<ProductEntity>>>>()
            })
            .map(|entities| {
                entities
                    .into_iter()
                    .filter_map(|entity| match entity {
                        Some(ProductEntity::Workflow(workflow)) => Some(workflow),
                        _ => None,
                    })
                    .collect()
            })
            .map_err(db_err)
    }

    /// Stores a workflow that is still as `stored` and raises its revision. Does nothing if nothing
    /// changed.
    pub fn update_workflow(
        &self,
        stored: &ProductWorkflow,
        mut workflow: ProductWorkflow,
    ) -> ProductResult<()> {
        if *stored == workflow {
            return Ok(());
        }
        workflow.revision = stored.revision.next();
        update_entity_on(
            self.conn,
            &ProductEntity::Workflow(workflow),
            ExpectedRevision::from(stored.revision),
        )
    }

    pub fn insert_workflow(&self, workflow: &ProductWorkflow) -> ProductResult<()> {
        insert_entity_on(self.conn, &ProductEntity::Workflow(workflow.clone()))
    }

    /// Deletes a workflow with its versions, runs and triggers. Returns whether it existed.
    pub fn delete_workflow(&self, id: &str) -> ProductResult<bool> {
        for table in ["workflow_versions", "workflow_runs", "workflow_triggers"] {
            let delete = format!("DELETE FROM {table} WHERE workflow_id = ?1");
            self.conn.execute(&delete, params![id]).map_err(db_err)?;
        }
        let deleted = self
            .conn
            .execute(
                "DELETE FROM product_entities WHERE kind = 'workflow' AND id = ?1",
                params![id],
            )
            .map_err(db_err)?;
        Ok(deleted > 0)
    }

    pub fn workflow_run(&self, id: &WorkflowRunId) -> ProductResult<Option<ProductWorkflowRun>> {
        Ok(runs_on(self.conn, "id = ?1", id.as_str())?.pop())
    }

    /// The runs of a workflow that go on by themselves or wait.
    pub fn active_workflow_runs(
        &self,
        workflow_id: &str,
    ) -> ProductResult<Vec<ProductWorkflowRun>> {
        runs_on(
            self.conn,
            "status IN ('running', 'waiting') AND workflow_id = ?1",
            workflow_id,
        )
    }

    /// What the run does. `None` for one of an older version, which did not record it.
    pub fn workflow_definition(
        &self,
        run: &ProductWorkflowRun,
    ) -> ProductResult<Option<WorkflowDefinition>> {
        definition_on(self.conn, run)
    }

    /// Stores a new run with its first steps and what its version of the workflow does.
    pub fn insert_workflow_run(
        &self,
        run: &ProductWorkflowRun,
        definition: &WorkflowDefinition,
    ) -> ProductResult<()> {
        // A version never changes, so the first run of it stored the same.
        self.conn
            .execute(
                "INSERT INTO workflow_versions VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
                params![
                    run.workflow_id.as_str(),
                    run.workflow_version as i64,
                    encode_json(definition)?
                ],
            )
            .map_err(db_err)?;
        self.conn
            .execute(
                "INSERT INTO workflow_runs(
                   id, workflow_id, workflow_version, name, status, project_id, task_id,
                   permission_mode, cost_limit_cents, agents_json, step_agents_json,
                   chain_depth
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    run.id.as_str(),
                    run.workflow_id.as_str(),
                    run.workflow_version as i64,
                    run.name,
                    status_to_str(run.status),
                    run.project_id.as_ref().map(ProjectId::as_str),
                    run.task_id.as_ref().map(TaskId::as_str),
                    run.permission_mode,
                    run.cost_limit_cents.map(|cents| cents as i64),
                    encode_json(&run.agents)?,
                    encode_json(&run.step_agents)?,
                    run.chain_depth,
                ],
            )
            .map_err(db_err)?;
        run.steps
            .iter()
            .try_for_each(|step| self.put_step(run, step))
    }

    /// Stores how a run stands and the steps that `stored` does not have or has differently. An
    /// attempt at the end that never began can be missing.
    pub fn update_workflow_run(
        &self,
        stored: &ProductWorkflowRun,
        run: &ProductWorkflowRun,
    ) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE workflow_runs SET status = ?2, cost_limit_cents = ?3, agents_json = ?4,
                   step_agents_json = ?5
                 WHERE id = ?1",
                params![
                    run.id.as_str(),
                    status_to_str(run.status),
                    run.cost_limit_cents.map(|cents| cents as i64),
                    encode_json(&run.agents)?,
                    encode_json(&run.step_agents)?,
                ],
            )
            .map_err(db_err)?;
        for dropped in stored.steps.iter().skip(run.steps.len()) {
            self.conn
                .execute(
                    "DELETE FROM workflow_steps WHERE run_id = ?1 AND step_id = ?2 AND attempt = ?3",
                    params![run.id.as_str(), dropped.step_id, dropped.attempt],
                )
                .map_err(db_err)?;
        }
        for (index, step) in run.steps.iter().enumerate() {
            if stored.steps.get(index) != Some(step) {
                self.put_step(run, step)?;
            }
        }
        Ok(())
    }

    fn put_step(&self, run: &ProductWorkflowRun, step: &WorkflowStepRun) -> ProductResult<()> {
        self.conn
            .execute(
                "INSERT INTO workflow_steps(
                   run_id, step_id, attempt, status, waits_for, due_at, conversation_id,
                   agent_session, started_at, finished_at, summary, error, problems, comment,
                   goes_to, cost_before, cost, turn_id, at_most_mode
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                           ?17, ?18, ?19)
                 ON CONFLICT(run_id, step_id, attempt) DO UPDATE SET
                   status = excluded.status, waits_for = excluded.waits_for,
                   due_at = excluded.due_at, conversation_id = excluded.conversation_id,
                   agent_session = excluded.agent_session, started_at = excluded.started_at,
                   finished_at = excluded.finished_at, summary = excluded.summary,
                   error = excluded.error, problems = excluded.problems,
                   comment = excluded.comment, goes_to = excluded.goes_to,
                   cost_before = excluded.cost_before, cost = excluded.cost,
                   turn_id = excluded.turn_id, at_most_mode = excluded.at_most_mode",
                params![
                    run.id.as_str(),
                    step.step_id,
                    step.attempt,
                    status_to_str(step.status),
                    step.waits_for.map(wait_to_str),
                    step.due_at,
                    step.conversation_id.as_ref().map(ConversationId::as_str),
                    step.agent_session.as_ref().map(AgentSessionRef::as_str),
                    step.started_at,
                    step.finished_at,
                    step.summary,
                    step.error,
                    step.problems,
                    step.comment,
                    step.goes_to,
                    step.cost_before.map(|cost| cost as i64),
                    step.cost.map(|cost| cost as i64),
                    step.turn_id,
                    step.at_most_mode,
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// See [`SqliteProductStore::is_taken_by_run`].
    pub fn is_taken_by_run(
        &self,
        conversation: &ConversationId,
        except: Option<&WorkflowRunId>,
    ) -> ProductResult<bool> {
        is_taken_on(self.conn, conversation, except)
    }

    /// The run whose step is at work in the conversation of this session.
    pub fn run_at_work_in(
        &self,
        session: &AgentSessionRef,
    ) -> ProductResult<Option<WorkflowRunId>> {
        self.conn
            .query_row(
                "SELECT run_id FROM workflow_steps
                 WHERE status IN ('running', 'waiting') AND conversation_id IN (
                   SELECT conversation_id FROM agent_session_bindings WHERE agent_session = ?1
                   UNION
                   SELECT conversation_id FROM replaced_agent_sessions WHERE agent_session = ?1
                 )",
                params![session.as_str()],
                |row| WorkflowRunId::new(row.get::<_, String>(0)?).map_err(invalid_id),
            )
            .optional()
            .map_err(db_err)
    }

    /// Moves the runs of a project and the automations made for it.
    pub(crate) fn move_workflows(&self, from: &ProjectId, to: &ProjectId) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE workflow_runs SET project_id = ?2 WHERE project_id = ?1",
                params![from.as_str(), to.as_str()],
            )
            .map_err(db_err)?;
        for stored in self.workflows()? {
            let settings = stored.definition_ref.as_deref().unwrap_or_default();
            let Ok(mut settings) = serde_json::from_str::<serde_json::Value>(settings) else {
                continue;
            };
            let Some(project) = settings.get_mut("project_id") else {
                continue;
            };
            if project.as_str() != Some(from.as_str()) {
                continue;
            }
            *project = to.as_str().into();
            let mut moved = stored.clone();
            moved.definition_ref = Some(settings.to_string());
            self.update_workflow(&stored, moved)?;
        }
        Ok(())
    }

    /// Up to which event the log was read for triggers.
    pub fn trigger_cursor(&self) -> ProductResult<ProductEventSequence> {
        self.conn
            .query_row("SELECT sequence FROM workflow_event_cursor", [], |row| {
                Ok(ProductEventSequence::new(row.get::<_, i64>(0)? as u64))
            })
            .map_err(db_err)
    }

    pub fn set_trigger_cursor(&self, cursor: ProductEventSequence) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE workflow_event_cursor SET sequence = ?1",
                params![cursor.get() as i64],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Does nothing if the event started or is to start this workflow for the task already.
    pub fn insert_trigger(&self, trigger: &WorkflowTrigger) -> ProductResult<()> {
        self.conn
            .execute(
                "INSERT INTO workflow_triggers VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL) ON CONFLICT DO NOTHING",
                params![
                    trigger.workflow_id.as_str(),
                    trigger.event.get() as i64,
                    trigger.task_id.as_str(),
                    trigger.chain_depth,
                    trigger.origin,
                    trigger.is_refused,
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// The oldest one that did not start a run yet.
    pub fn next_trigger(&self, workflow_id: &str) -> ProductResult<Option<WorkflowTrigger>> {
        let condition = "run_id IS NULL AND workflow_id = ?1";
        Ok(triggers_on(self.conn, condition, workflow_id)?
            .into_iter()
            .next())
    }

    /// What started the run, if an event did.
    pub fn trigger_of(&self, run: &WorkflowRunId) -> ProductResult<Option<WorkflowTrigger>> {
        Ok(triggers_on(self.conn, "run_id = ?1", run.as_str())?.pop())
    }

    pub fn count_triggers_of_origin(&self, origin: &str) -> ProductResult<u32> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM workflow_triggers WHERE origin = ?1",
                params![origin],
                |row| row.get(0),
            )
            .map_err(db_err)
    }

    /// Records which run `trigger` started, or that it starts none.
    pub fn settle_trigger(
        &self,
        trigger: &WorkflowTrigger,
        run: Option<&WorkflowRunId>,
    ) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE workflow_triggers SET run_id = ?4
                 WHERE workflow_id = ?1 AND event_sequence = ?2 AND task_id = ?3",
                params![
                    trigger.workflow_id.as_str(),
                    trigger.event.get() as i64,
                    trigger.task_id.as_str(),
                    run.map_or("", WorkflowRunId::as_str),
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Whether `event` happened to the task at `since` or later.
    pub fn task_event_since(
        &self,
        task: &TaskId,
        event: lilia_contracts::TaskEvent,
        since: i64,
    ) -> ProductResult<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS(
                   SELECT 1 FROM product_events, json_each(signals_json) AS signal
                   WHERE signals_json IS NOT NULL AND occurred_at >= ?3
                     AND json_extract(signal.value, '$.taskId') = ?1
                     AND json_extract(signal.value, '$.event') = json_extract(?2, '$')
                 )",
                params![task.as_str(), encode_json(&event)?, since],
                |row| row.get(0),
            )
            .map_err(db_err)
    }
}

impl SqliteProductStore {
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

    /// The runs of a task, with the ones started last first.
    pub fn list_task_runs(&self, task: &TaskId) -> ProductResult<Vec<ProductWorkflowRun>> {
        self.with_conn(|conn| runs_on(conn, "task_id = ?1", task.as_str()))
    }

    /// The runs with a step that is next, runs or waits.
    pub fn list_active_workflow_runs(&self) -> ProductResult<Vec<ProductWorkflowRun>> {
        self.with_conn(|conn| runs_on(conn, "status IN ('running', 'waiting') AND ?1 = ''", ""))
    }

    /// The run whose step waits for an answer in this conversation, or runs there.
    pub fn active_run_in_conversation(
        &self,
        conversation: &ConversationId,
    ) -> ProductResult<Option<ProductWorkflowRun>> {
        self.with_conn(|conn| {
            let runs = runs_on(
                conn,
                "status IN ('running', 'waiting') AND id IN (
                   SELECT run_id FROM workflow_steps WHERE conversation_id = ?1
                 )",
                conversation.as_str(),
            )?;
            let here = runs.into_iter().filter_map(|run| {
                let step = run.steps.last()?;
                let is_here = step.conversation_id.as_ref() == Some(conversation);
                let is_working = step.is_at_work();
                is_here.then_some((is_working, run))
            });
            let found = here.reduce(|one, other| if other.0 && !one.0 { other } else { one });
            Ok(found.map(|(_, run)| run))
        })
    }

    /// Whether a run other than `except` works or is next in the conversation, or waits for the
    /// user's answer there.
    pub fn is_taken_by_run(
        &self,
        conversation: &ConversationId,
        except: Option<&WorkflowRunId>,
    ) -> ProductResult<bool> {
        self.with_conn(|conn| is_taken_on(conn, conversation, except))
    }

    pub fn get_workflow_run(
        &self,
        id: &WorkflowRunId,
    ) -> ProductResult<Option<ProductWorkflowRun>> {
        self.with_conn(|conn| Ok(runs_on(conn, "id = ?1", id.as_str())?.pop()))
    }

    /// See [`ProductTx::workflow_definition`].
    pub fn get_workflow_definition(
        &self,
        run: &ProductWorkflowRun,
    ) -> ProductResult<Option<WorkflowDefinition>> {
        self.with_conn(|conn| definition_on(conn, run))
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

    /// Records how much the steps that take place in the conversation may do from now on in runs that
    /// are not over. `limit` says it from what was recorded before.
    pub fn limit_workflow_mode(
        &self,
        conversation_id: &ConversationId,
        limit: impl Fn(Option<&str>) -> &'static str,
    ) -> ProductResult<()> {
        self.transact(|tx| {
            let steps: Vec<(i64, Option<String>)> = tx
                .conn
                .prepare(
                    "SELECT sequence, at_most_mode FROM workflow_steps
                     JOIN workflow_runs AS run ON run.id = run_id
                     WHERE conversation_id = ?1
                       AND run.status NOT IN ('completed', 'cancelled', 'skipped')",
                )
                .and_then(|mut statement| {
                    statement
                        .query_map([conversation_id.as_str()], |row| {
                            Ok((row.get(0)?, row.get(1)?))
                        })?
                        .collect()
                })
                .map_err(db_err)?;
            for (sequence, recorded) in steps {
                tx.conn
                    .execute(
                        "UPDATE workflow_steps SET at_most_mode = ?2 WHERE sequence = ?1",
                        params![sequence, limit(recorded.as_deref())],
                    )
                    .map_err(db_err)?;
            }
            Ok(())
        })
    }

    /// What [`Self::limit_workflow_mode`] recorded for the step that wants the turn.
    pub fn workflow_mode_limit(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> ProductResult<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT at_most_mode FROM workflow_steps
                 WHERE conversation_id = ?1 AND (turn_id IS NULL OR turn_id = ?2)
                   AND (status = 'running' OR waits_for = 'answer')
                 ORDER BY sequence DESC LIMIT 1",
                params![conversation_id.as_str(), turn_id],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(db_err)
        })
    }

    /// The turns that steps wanted which are over, with their runs and conversations.
    pub fn list_turns_of_ended_steps(
        &self,
    ) -> ProductResult<Vec<(WorkflowRunId, ConversationId, String)>> {
        self.with_conn(|conn| {
            conn.prepare(
                "SELECT run_id, conversation_id, turn_id FROM workflow_steps
                 WHERE conversation_id IS NOT NULL AND turn_id IS NOT NULL
                   AND status NOT IN ('queued', 'running') AND waits_for IS NOT 'answer'",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((
                            WorkflowRunId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
                            ConversationId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
                            row.get(2)?,
                        ))
                    })?
                    .collect()
            })
            .map_err(db_err)
        })
    }

    /// The triggers that did not start a run yet.
    pub fn list_open_triggers(&self) -> ProductResult<Vec<WorkflowTrigger>> {
        self.with_conn(|conn| triggers_on(conn, "run_id IS NULL AND ?1 = ''", ""))
    }

    /// Whether events were not looked at for triggers yet.
    pub fn has_unread_trigger_events(&self) -> ProductResult<bool> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS(
                   SELECT 1 FROM product_events, workflow_event_cursor AS cursor
                   WHERE product_events.sequence > cursor.sequence
                 )",
                [],
                |row| row.get(0),
            )
            .map_err(db_err)
        })
    }
}

fn definition_on(
    conn: &Connection,
    run: &ProductWorkflowRun,
) -> ProductResult<Option<WorkflowDefinition>> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT definition_json FROM workflow_versions WHERE workflow_id = ?1 AND version = ?2",
            params![run.workflow_id.as_str(), run.workflow_version as i64],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)?;
    Ok(stored.and_then(|stored| serde_json::from_str(&stored).ok()))
}

fn triggers_on(
    conn: &Connection,
    condition: &str,
    value: &str,
) -> ProductResult<Vec<WorkflowTrigger>> {
    conn.prepare(&format!(
        "SELECT workflow_id, event_sequence, task_id, chain_depth, origin, is_refused
         FROM workflow_triggers WHERE {condition} ORDER BY event_sequence, task_id"
    ))
    .and_then(|mut statement| {
        statement
            .query_map(params![value], |row| {
                Ok(WorkflowTrigger {
                    workflow_id: WorkflowId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
                    event: ProductEventSequence::new(row.get::<_, i64>(1)? as u64),
                    task_id: TaskId::new(row.get::<_, String>(2)?).map_err(invalid_id)?,
                    chain_depth: row.get(3)?,
                    origin: row.get(4)?,
                    is_refused: row.get(5)?,
                })
            })?
            .collect()
    })
    .map_err(db_err)
}

fn is_taken_on(
    conn: &Connection,
    conversation: &ConversationId,
    except: Option<&WorkflowRunId>,
) -> ProductResult<bool> {
    conn.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM workflow_steps
           WHERE conversation_id = ?1 AND run_id IS NOT ?2
             AND (status IN ('queued', 'running') OR waits_for = 'answer')
         )",
        params![conversation.as_str(), except.map(WorkflowRunId::as_str)],
        |row| row.get(0),
    )
    .map_err(db_err)
}

fn runs_on(
    conn: &Connection,
    condition: &str,
    value: &str,
) -> ProductResult<Vec<ProductWorkflowRun>> {
    let mut statement = conn
        .prepare(&format!(
            "SELECT id, workflow_id, workflow_version, name, run.status, project_id, task_id,
                    permission_mode, cost_limit_cents, agents_json, chain_depth,
                    step_id, attempt, step.status, waits_for, due_at, conversation_id,
                    agent_session, started_at, finished_at, summary, error, problems, comment,
                    goes_to, cost_before, cost, turn_id, at_most_mode, step_agents_json
             FROM (SELECT * FROM workflow_runs WHERE {condition}) AS run
             JOIN workflow_steps AS step ON run_id = id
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
    let unsigned = |value: i64| value.max(0) as u64;
    Ok(ProductWorkflowRun {
        id: WorkflowRunId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        workflow_id: WorkflowId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
        workflow_version: unsigned(row.get(2)?),
        name: row.get(3)?,
        status: status_from_str(&row.get::<_, String>(4)?),
        project_id: row
            .get::<_, Option<String>>(5)?
            .and_then(|id| ProjectId::new(id).ok()),
        task_id: row
            .get::<_, Option<String>>(6)?
            .and_then(|id| TaskId::new(id).ok()),
        permission_mode: row.get(7)?,
        cost_limit_cents: row.get::<_, Option<i64>>(8)?.map(unsigned),
        agents: serde_json::from_str(&row.get::<_, String>(9)?).unwrap_or_default(),
        step_agents: serde_json::from_str(&row.get::<_, String>("step_agents_json")?)
            .unwrap_or_default(),
        chain_depth: row.get(10)?,
        steps: Vec::new(),
    })
}

fn step_from(row: &Row<'_>) -> rusqlite::Result<WorkflowStepRun> {
    let unsigned = |value: Option<i64>| value.map(|value| value.max(0) as u64);
    Ok(WorkflowStepRun {
        step_id: row.get(11)?,
        attempt: row.get(12)?,
        status: status_from_str(&row.get::<_, String>(13)?),
        waits_for: row
            .get::<_, Option<String>>(14)?
            .map(|wait| wait_from_str(&wait)),
        due_at: row.get(15)?,
        conversation_id: row
            .get::<_, Option<String>>(16)?
            .and_then(|id| ConversationId::new(id).ok()),
        agent_session: row
            .get::<_, Option<String>>(17)?
            .and_then(|id| AgentSessionRef::new(id).ok()),
        started_at: row.get(18)?,
        finished_at: row.get(19)?,
        summary: row.get(20)?,
        error: row.get(21)?,
        problems: row.get(22)?,
        comment: row.get(23)?,
        goes_to: row.get(24)?,
        cost_before: unsigned(row.get(25)?),
        cost: unsigned(row.get(26)?),
        turn_id: row.get(27)?,
        at_most_mode: row.get(28)?,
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
        ProductWorkflowRunStatus::Skipped => "skipped",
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
        "skipped" => ProductWorkflowRunStatus::Skipped,
        _ => ProductWorkflowRunStatus::Failed,
    }
}

const fn wait_to_str(wait: StepWait) -> &'static str {
    match wait {
        StepWait::Answer => "answer",
        StepWait::Confirmation => "confirmation",
        StepWait::UnclearResult => "unclear_result",
        StepWait::CostLimit => "cost_limit",
        StepWait::TooManyRounds => "too_many_rounds",
        StepWait::Event => "event",
        StepWait::Retry => "retry",
    }
}

fn wait_from_str(value: &str) -> StepWait {
    match value {
        "confirmation" => StepWait::Confirmation,
        "unclear_result" => StepWait::UnclearResult,
        "cost_limit" => StepWait::CostLimit,
        "too_many_rounds" => StepWait::TooManyRounds,
        "event" => StepWait::Event,
        "retry" => StepWait::Retry,
        _ => StepWait::Answer,
    }
}
