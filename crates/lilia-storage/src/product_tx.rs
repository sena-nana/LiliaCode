//! One transaction over the product data, for the commands of `lilia-product`, and the event log
//! they write. This module stores what it is given; the rules are in `lilia-product`.

use lilia_contracts::{
    Actor, AssignmentId, ConversationId, IdempotencyKey, MilestoneId, Page, PageRequest,
    ProductAssignment, ProductConversation, ProductEntity, ProductEntityKind, ProductError,
    ProductEvent, ProductEventSequence, ProductMilestone, ProductResult, ProductRevision,
    ProductTask, ProductTaskPriority, ProductTaskStatus, Project, ProjectId, TaskId, TaskSignal,
    WorkflowRunId,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::conversation::{labels_in_use_on, load_on};
use crate::product::{
    TASK_COLUMNS, db_err, decode_json, encode_json, entity_on, insert_entity_on, invalid_id,
    load_deps, load_project_on, map_task_row, milestones_on, update_entity_on,
};
use crate::{SqliteProductStore, ensure_expected_revision};

/// Reads and writes of one running transaction, see [`SqliteProductStore::transact`].
pub struct ProductTx<'a> {
    pub(crate) conn: &'a Connection,
}

/// The project and the task a conversation belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationLink {
    pub project_id: ProjectId,
    pub task_id: Option<TaskId>,
}

/// A stored task that cannot be read. It can still be deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableTask {
    pub id: String,
    /// What a command that deletes it has to expect.
    pub revision: ProductRevision,
    pub error: String,
}

/// What a task depends on, also known for one that cannot be read otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDependencies {
    pub id: TaskId,
    pub title: String,
    pub project_id: ProjectId,
    pub depends_on: Vec<TaskId>,
}

/// Rows that lost a reference to a deleted task, with their new revisions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unreferenced {
    pub conversations: Vec<(String, ProductRevision)>,
    pub tasks: Vec<(String, ProductRevision)>,
}

/// How many results of commands are kept, see [`ProductTx::store_command_result`].
const COMMAND_RESULTS_KEPT: i64 = 4096;

/// An event before it has its place in the log.
#[derive(Clone, Copy, Debug)]
pub struct NewProductEvent<'a> {
    pub command_id: &'a str,
    pub entity: ProductEntityKind,
    pub entity_id: &'a str,
    pub action: &'a str,
    pub revision: Option<ProductRevision>,
    pub actor: &'a Actor,
    pub occurred_at: i64,
    pub caused_by_run: Option<&'a WorkflowRunId>,
    pub signals: &'a [TaskSignal],
}

impl SqliteProductStore {
    /// For `lilia-product` and the schedule of workflows only. Anything else that changes product
    /// data here goes around the rules and leaves no event.
    ///
    /// Runs `work` in one transaction: everything it wrote is stored if it succeeds, nothing if it
    /// fails or panics. `work` must use only what it is given; calling the store again deadlocks.
    pub fn transact<T, E: From<ProductError>>(
        &self,
        work: impl FnOnce(&ProductTx<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let db = self.db();
        let conn = db.lock();
        let transaction =
            Transaction::new_unchecked(&conn, TransactionBehavior::Immediate).map_err(db_err)?;
        let done = work(&ProductTx { conn: &transaction })?;
        transaction.commit().map_err(db_err)?;
        Ok(done)
    }

    /// The tasks of a project in their order, archived ones included.
    /// [`Self::list_unreadable_project_tasks`] has the rows left out here.
    pub fn list_project_tasks(&self, project_id: &ProjectId) -> ProductResult<Vec<ProductTask>> {
        Ok(self
            .with_conn(|conn| read_project_tasks(conn, project_id))?
            .0)
    }

    pub fn list_unreadable_project_tasks(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<UnreadableTask>> {
        Ok(self
            .with_conn(|conn| read_project_tasks(conn, project_id))?
            .1)
    }

    /// The milestones of a project in their order, without those that cannot be read.
    pub fn list_project_milestones(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<ProductMilestone>> {
        self.with_conn(|conn| milestones_on(conn, project_id))
    }

    /// The events after `page.after`, oldest first. `next` is set while more follow.
    pub fn events_after(&self, page: &PageRequest) -> ProductResult<Page<ProductEvent>> {
        self.with_conn(|conn| events_on(conn, page))
    }

    /// See [`ProductTx::task_assignments`].
    pub fn list_task_assignments(&self, task: &TaskId) -> ProductResult<Vec<ProductAssignment>> {
        self.with_conn(|conn| assignments_on(conn, task))
    }

    /// Where the event log ends now.
    pub fn last_event_sequence(&self) -> ProductResult<ProductEventSequence> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM product_events",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|sequence| ProductEventSequence::new(sequence as u64))
            .map_err(db_err)
        })
    }
}

impl ProductTx<'_> {
    pub fn project(&self, id: &ProjectId) -> ProductResult<Option<Project>> {
        load_project_on(self.conn, id)
    }

    pub fn task(&self, id: &TaskId) -> ProductResult<Option<ProductTask>> {
        let task = self
            .conn
            .query_row(
                &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"),
                params![id.as_str()],
                map_task_row,
            )
            .optional()
            .map_err(db_err)?;
        task.map(|task| with_dependencies(self.conn, task))
            .transpose()
    }

    /// The revision of a task even if the rest of it cannot be read.
    pub fn task_revision(&self, id: &TaskId) -> ProductResult<Option<ProductRevision>> {
        self.conn
            .query_row(
                &format!("SELECT {READABLE_REVISION} FROM tasks WHERE id = ?1"),
                params![id.as_str()],
                |row| map_revision(row, 0),
            )
            .optional()
            .map_err(db_err)
    }

    /// The readable tasks of a project in their order, archived ones included.
    pub fn project_tasks(&self, project_id: &ProjectId) -> ProductResult<Vec<ProductTask>> {
        Ok(read_project_tasks(self.conn, project_id)?.0)
    }

    /// Every task of every project.
    pub fn task_dependencies(&self) -> ProductResult<Vec<TaskDependencies>> {
        let read = || {
            let mut tasks = self
                .conn
                .prepare(
                    "SELECT id, CAST(title AS TEXT), project_id FROM tasks
                     WHERE trim(id) <> '' ORDER BY id",
                )?
                .query_map([], |row| {
                    Ok(TaskDependencies {
                        id: TaskId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
                        title: row.get(1)?,
                        project_id: ProjectId::new(row.get::<_, String>(2)?).map_err(invalid_id)?,
                        depends_on: Vec::new(),
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for task in &mut tasks {
                task.depends_on = load_deps(self.conn, task.id.as_str()).map_err(invalid_id)?;
            }
            Ok(tasks)
        };
        read().map_err(db_err)
    }

    /// The place after the last task of `status`.
    pub fn next_sort_order(
        &self,
        project_id: &ProjectId,
        status: ProductTaskStatus,
    ) -> ProductResult<i64> {
        self.conn
            .query_row(
                "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM tasks
                 WHERE project_id = ?1 AND status = ?2",
                params![project_id.as_str(), status_to_str(status)],
                |row| row.get(0),
            )
            .map_err(db_err)
    }

    pub fn insert_task(&self, task: &ProductTask) -> ProductResult<()> {
        self.store_task(
            task,
            &format!(
                "INSERT INTO tasks({TASK_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18, ?19, ?20, ?21)"
            ),
        )?;
        self.store_dependencies(task)
    }

    /// Stores every field of `task` if the stored one still has the revision `expected`, and gives
    /// it the next one.
    pub fn update_task(
        &self,
        mut task: ProductTask,
        expected: ProductRevision,
    ) -> ProductResult<ProductTask> {
        let stored = self
            .task_revision(&task.id)?
            .ok_or_else(|| ProductError::NotFound {
                entity: "task".into(),
                id: task.id.as_str().into(),
            })?;
        ensure_expected_revision(expected.into(), stored)?;
        task.revision = expected.next();
        self.store_task(
            &task,
            "UPDATE tasks SET
               project_id = ?2, title = ?3, description = ?4, status = ?5, priority = ?6,
               assignment_id = ?7, completion_criteria_json = ?8, milestone_id = ?9,
               workflow_id = ?10, agent_profile_id = ?11, blocked_reason = ?12, sort_order = ?13,
               archived = ?14, tags_json = ?15, created_at = ?16, updated_at = ?17, revision = ?18,
               remind_when_ready = ?19, ready_notice = ?20, principle_ids_json = ?21
             WHERE id = ?1",
        )?;
        self.conn
            .execute(
                "DELETE FROM task_dependencies WHERE task_id = ?1",
                params![task.id.as_str()],
            )
            .map_err(db_err)?;
        self.store_dependencies(&task)?;
        Ok(task)
    }

    /// Renumbers a task without raising its revision. Only for keeping its place among the others
    /// while another task moves.
    pub fn renumber_task(&self, id: &TaskId, sort_order: i64) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE tasks SET sort_order = ?2 WHERE id = ?1",
                params![id.as_str(), sort_order],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Changes [`ProductTask::ready_notice`] without raising the revision: it is not part of what
    /// others read or edit of a task.
    pub fn set_ready_notice(&self, id: &TaskId, due: bool) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE tasks SET ready_notice = ?2 WHERE id = ?1",
                params![id.as_str(), due],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// As [`Self::set_ready_notice`], for all tasks that depend on `id` and now wait for it.
    pub fn owe_ready_notice_to_dependents(&self, id: &TaskId) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE tasks SET ready_notice = 1
                 WHERE id IN (SELECT task_id FROM task_dependencies WHERE depends_on_id = ?1)",
                params![id.as_str()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Deletes a task. Its conversations and the tasks depending on it stay, lose the reference and
    /// have their revisions raised.
    pub fn delete_task(&self, id: &TaskId) -> ProductResult<Unreferenced> {
        let unreferenced = Unreferenced {
            conversations: self.raise_revisions(
                "UPDATE conversations SET task_id = NULL, revision = revision + 1
                 WHERE task_id = ?1 RETURNING id, revision",
                id.as_str(),
            )?,
            tasks: self.raise_revisions(
                "UPDATE tasks SET revision = revision + 1
                 WHERE id IN (SELECT task_id FROM task_dependencies WHERE depends_on_id = ?1)
                 RETURNING id, revision",
                id.as_str(),
            )?,
        };
        self.conn
            .execute("DELETE FROM tasks WHERE id = ?1", params![id.as_str()])
            .map_err(db_err)?;
        for assignment in assignments_on(self.conn, id)? {
            self.delete_assignment(&assignment.id)?;
        }
        Ok(unreferenced)
    }

    pub(crate) fn raise_revisions(
        &self,
        sql: &str,
        referred_to: &str,
    ) -> ProductResult<Vec<(String, ProductRevision)>> {
        let mut raised = self
            .conn
            .prepare(sql)
            .and_then(|mut statement| {
                statement
                    .query_map(params![referred_to], |row| {
                        Ok((row.get(0)?, map_revision(row, 1)?))
                    })
                    .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
            })
            .map_err(db_err)?;
        raised.sort();
        Ok(raised)
    }

    pub fn milestone(&self, id: &MilestoneId) -> ProductResult<Option<ProductMilestone>> {
        let entity = entity_on(self.conn, ProductEntityKind::Milestone, id.as_str())?;
        Ok(entity.and_then(|entity| match entity {
            ProductEntity::Milestone(milestone) => Some(milestone),
            _ => None,
        }))
    }

    /// In their order, finished and cancelled ones included.
    pub fn project_milestones(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<ProductMilestone>> {
        milestones_on(self.conn, project_id)
    }

    pub fn insert_milestone(&self, milestone: &ProductMilestone) -> ProductResult<()> {
        insert_entity_on(self.conn, &ProductEntity::Milestone(milestone.clone()))
    }

    /// Stores `milestone` if the stored one still has the revision `expected`, and gives it the next
    /// one.
    pub fn update_milestone(
        &self,
        mut milestone: ProductMilestone,
        expected: ProductRevision,
    ) -> ProductResult<ProductMilestone> {
        milestone.revision = expected.next();
        let entity = ProductEntity::Milestone(milestone.clone());
        update_entity_on(self.conn, &entity, expected.into())?;
        Ok(milestone)
    }

    /// As [`Self::renumber_task`].
    pub fn renumber_milestone(
        &self,
        mut milestone: ProductMilestone,
        sort_order: i64,
    ) -> ProductResult<()> {
        milestone.sort_order = sort_order;
        let expected = milestone.revision.into();
        update_entity_on(self.conn, &ProductEntity::Milestone(milestone), expected)
    }

    /// Deletes a milestone with its note. Its tasks stay, lose the reference and have their
    /// revisions raised.
    /// Returns them.
    pub fn delete_milestone(
        &self,
        id: &MilestoneId,
    ) -> ProductResult<Vec<(String, ProductRevision)>> {
        let tasks = self.raise_revisions(
            "UPDATE tasks SET milestone_id = NULL, revision = revision + 1
             WHERE milestone_id = ?1 RETURNING id, revision",
            id.as_str(),
        )?;
        self.delete_milestone_note(id)?;
        self.conn
            .execute(
                "DELETE FROM product_entities WHERE kind = 'milestone' AND id = ?1",
                params![id.as_str()],
            )
            .map_err(db_err)?;
        Ok(tasks)
    }

    /// The roles of a task that have an agent of their own.
    pub fn task_assignments(&self, task: &TaskId) -> ProductResult<Vec<ProductAssignment>> {
        assignments_on(self.conn, task)
    }

    pub fn insert_assignment(&self, assignment: &ProductAssignment) -> ProductResult<()> {
        insert_entity_on(self.conn, &ProductEntity::Assignment(assignment.clone()))
    }

    /// Gives `assignment` the next revision.
    pub fn update_assignment(
        &self,
        mut assignment: ProductAssignment,
    ) -> ProductResult<ProductAssignment> {
        let expected = assignment.revision.into();
        assignment.revision = assignment.revision.next();
        let entity = ProductEntity::Assignment(assignment.clone());
        update_entity_on(self.conn, &entity, expected)?;
        Ok(assignment)
    }

    pub fn delete_assignment(&self, id: &AssignmentId) -> ProductResult<()> {
        self.conn
            .execute(
                "DELETE FROM product_entities WHERE kind = 'assignment' AND id = ?1",
                params![id.as_str()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Also answers for a conversation whose other fields cannot be read.
    pub fn conversation_link(
        &self,
        id: &ConversationId,
    ) -> ProductResult<Option<ConversationLink>> {
        self.conn
            .query_row(
                "SELECT project_id, task_id FROM conversations WHERE id = ?1",
                params![id.as_str()],
                |row| {
                    let task_id: Option<String> = row.get(1)?;
                    Ok(ConversationLink {
                        project_id: ProjectId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
                        task_id: task_id.map(TaskId::new).transpose().map_err(invalid_id)?,
                    })
                },
            )
            .optional()
            .map_err(db_err)
    }

    /// Links a conversation to `task_id` or to none. Returns its raised revision.
    pub fn set_conversation_task(
        &self,
        id: &ConversationId,
        task_id: Option<&TaskId>,
    ) -> ProductResult<ProductRevision> {
        self.conn
            .query_row(
                "UPDATE conversations SET task_id = ?2, revision = revision + 1 WHERE id = ?1
                 RETURNING revision",
                params![id.as_str(), task_id.map(TaskId::as_str)],
                |row| map_revision(row, 0),
            )
            .map_err(db_err)
    }

    pub fn conversation(&self, id: &ConversationId) -> ProductResult<ProductConversation> {
        load_on(self.conn, id)
    }

    /// Every label a conversation has, each spelling once.
    pub fn labels_in_use(&self) -> ProductResult<Vec<String>> {
        labels_in_use_on(self.conn)
    }

    /// Returns the raised revision.
    pub fn set_conversation_labels(
        &self,
        id: &ConversationId,
        labels: &[String],
    ) -> ProductResult<ProductRevision> {
        self.conn
            .query_row(
                "UPDATE conversations SET labels_json = ?2, revision = revision + 1 WHERE id = ?1
                 RETURNING revision",
                params![id.as_str(), encode_json(&labels)?],
                |row| map_revision(row, 0),
            )
            .map_err(db_err)
    }

    pub fn append_event(&self, event: NewProductEvent<'_>) -> ProductResult<ProductEvent> {
        self.conn
            .execute(
                "INSERT INTO product_events(
                   command_id, entity, entity_id, action, revision, actor_json, occurred_at,
                   caused_by_run, signals_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    event.command_id,
                    event.entity.as_str(),
                    event.entity_id,
                    event.action,
                    event.revision.map(|revision| revision.get() as i64),
                    encode_json(event.actor)?,
                    event.occurred_at,
                    event.caused_by_run.map(WorkflowRunId::as_str),
                    (!event.signals.is_empty())
                        .then(|| encode_json(&event.signals))
                        .transpose()?,
                ],
            )
            .map_err(db_err)?;
        Ok(ProductEvent {
            sequence: ProductEventSequence::new(self.conn.last_insert_rowid() as u64),
            command_id: event.command_id.into(),
            entity: event.entity.as_str().into(),
            entity_id: event.entity_id.into(),
            action: event.action.into(),
            revision: event.revision.map(ProductRevision::get),
            actor: Some(event.actor.clone()),
            occurred_at: Some(event.occurred_at),
            caused_by_run: event.caused_by_run.cloned(),
            signals: event.signals.to_vec(),
        })
    }

    /// As [`SqliteProductStore::events_after`].
    pub fn events_after(&self, page: &PageRequest) -> ProductResult<Page<ProductEvent>> {
        events_on(self.conn, page)
    }

    /// What [`Self::store_command_result`] stored under `key`.
    pub fn command_result(&self, key: &IdempotencyKey) -> ProductResult<Option<String>> {
        self.conn
            .query_row(
                "SELECT result_json FROM product_command_results WHERE idempotency_key = ?1",
                params![key.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)
    }

    /// The keys and results that contain `id` as a JSON string.
    pub fn command_results_that_name(&self, id: &str) -> ProductResult<Vec<(String, String)>> {
        let read = || {
            self.conn
                .prepare(
                    "SELECT idempotency_key, result_json FROM product_command_results
                     WHERE instr(result_json, json_quote(?1)) > 0",
                )?
                .query_map(params![id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()
        };
        read().map_err(db_err)
    }

    pub fn replace_command_result(&self, key: &str, result_json: &str) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE product_command_results SET result_json = ?2 WHERE idempotency_key = ?1",
                params![key, result_json],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Stores what a command returned, after its events were appended. The row refers to the end of
    /// the event log, which for a command without events is an earlier one. Only the results of the
    /// last 4096 commands are kept; an older key counts as unused.
    pub fn store_command_result(
        &self,
        key: &IdempotencyKey,
        command_id: &str,
        result_json: &str,
    ) -> ProductResult<()> {
        self.conn
            .execute(
                "INSERT INTO product_command_results(
                   idempotency_key, command_id, event_sequence, result_json
                 ) VALUES (?1, ?2, (SELECT MAX(sequence) FROM product_events), ?3)",
                params![key.as_str(), command_id, result_json],
            )
            .and_then(|_| {
                self.conn.execute(
                    "DELETE FROM product_command_results WHERE rowid <= ?1",
                    params![self.conn.last_insert_rowid() - COMMAND_RESULTS_KEPT],
                )
            })
            .map_err(db_err)?;
        Ok(())
    }

    /// Runs `sql` with the values of [`TASK_COLUMNS`].
    fn store_task(&self, task: &ProductTask, sql: &str) -> ProductResult<()> {
        self.conn
            .execute(
                sql,
                params![
                    task.id.as_str(),
                    task.project_id.as_str(),
                    task.title,
                    task.description,
                    status_to_str(task.status),
                    priority_to_str(task.priority),
                    task.assignment_id.as_ref().map(|id| id.as_str()),
                    encode_json(&task.completion_criteria)?,
                    task.milestone_id.as_ref().map(|id| id.as_str()),
                    task.workflow_id.as_ref().map(|id| id.as_str()),
                    task.agent_profile_id,
                    task.blocked_reason,
                    task.sort_order,
                    task.archived,
                    encode_json(&task.tags)?,
                    task.created_at,
                    task.updated_at,
                    task.revision.get() as i64,
                    task.remind_when_ready,
                    task.ready_notice,
                    encode_json(&task.principle_ids)?,
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    fn store_dependencies(&self, task: &ProductTask) -> ProductResult<()> {
        for dependency in &task.depends_on {
            self.conn
                .execute(
                    "INSERT INTO task_dependencies(task_id, depends_on_id) VALUES (?1, ?2)",
                    params![task.id.as_str(), dependency.as_str()],
                )
                .map_err(db_err)?;
        }
        Ok(())
    }
}

/// A revision that is not a positive number counts as the first one.
const READABLE_REVISION: &str = "MAX(CAST(revision AS INTEGER), 1)";

pub(crate) fn map_revision(
    row: &rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<ProductRevision> {
    ProductRevision::new(row.get::<_, i64>(column)? as u64).map_err(invalid_id)
}

fn read_project_tasks(
    conn: &Connection,
    project_id: &ProjectId,
) -> ProductResult<(Vec<ProductTask>, Vec<UnreadableTask>)> {
    let mut statement = conn
        .prepare(&format!(
            "SELECT {TASK_COLUMNS}, {READABLE_REVISION} FROM tasks
             WHERE project_id = ?1 ORDER BY sort_order, id"
        ))
        .map_err(db_err)?;
    let mut rows = statement
        .query(params![project_id.as_str()])
        .map_err(db_err)?;
    let (mut tasks, mut unreadable) = (Vec::new(), Vec::new());
    while let Some(row) = rows.next().map_err(db_err)? {
        let task = map_task_row(row)
            .map_err(db_err)
            .and_then(|task| with_dependencies(conn, task));
        match task {
            Ok(task) => tasks.push(task),
            Err(error) => {
                let id = row.get_ref(0).map_err(db_err)?;
                unreadable.push(UnreadableTask {
                    id: id.as_str().unwrap_or_default().into(),
                    revision: map_revision(row, 21).map_err(db_err)?,
                    error: error.to_string(),
                });
            }
        }
    }
    Ok((tasks, unreadable))
}

fn with_dependencies(conn: &Connection, mut task: ProductTask) -> ProductResult<ProductTask> {
    task.depends_on = load_deps(conn, task.id.as_str())?;
    Ok(task)
}

fn events_on(conn: &Connection, page: &PageRequest) -> ProductResult<Page<ProductEvent>> {
    let limit = page.normalized_limit();
    let after = page.after.unwrap_or(ProductEventSequence::ORIGIN);
    let mut items = conn
        .prepare(
            "SELECT sequence, command_id, entity, entity_id, action, revision, actor_json,
                    occurred_at, caused_by_run, signals_json
             FROM product_events WHERE sequence > ?1 ORDER BY sequence LIMIT ?2",
        )
        .and_then(|mut statement| {
            statement
                .query_map(params![after.get() as i64, limit as i64 + 1], map_event_row)
                .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        })
        .map_err(db_err)?;
    let more = items.len() > limit;
    items.truncate(limit);
    let next = items
        .last()
        .filter(|_| more)
        .map(|event: &ProductEvent| event.sequence);
    Ok(Page { items, next })
}

fn assignments_on(conn: &Connection, task: &TaskId) -> ProductResult<Vec<ProductAssignment>> {
    conn.prepare(
        "SELECT payload_json FROM product_entities
         WHERE kind = 'assignment'
           AND CASE WHEN json_valid(payload_json)
                 THEN json_extract(payload_json, '$.value.taskId')
               END = ?1
         ORDER BY id",
    )
    .and_then(|mut statement| {
        statement
            .query_map(params![task.as_str()], |row| {
                decode_json(&row.get::<_, String>(0)?)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .map(|entities| {
        entities
            .into_iter()
            .filter_map(|entity| match entity {
                ProductEntity::Assignment(assignment) => Some(assignment),
                _ => None,
            })
            .collect()
    })
    .map_err(db_err)
}

/// An actor that cannot be read is left out: one such event must not stop everyone reading the log.
fn map_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProductEvent> {
    let actor: Option<String> = row.get(6)?;
    let caused_by_run: Option<String> = row.get(8)?;
    let signals: Option<String> = row.get(9)?;
    Ok(ProductEvent {
        sequence: ProductEventSequence::new(row.get::<_, i64>(0)? as u64),
        command_id: row.get(1)?,
        entity: row.get(2)?,
        entity_id: row.get(3)?,
        action: row.get(4)?,
        revision: row
            .get::<_, Option<i64>>(5)?
            .map(|revision| revision as u64),
        actor: actor.and_then(|actor| serde_json::from_str(&actor).ok()),
        occurred_at: row.get(7)?,
        caused_by_run: caused_by_run.and_then(|run| WorkflowRunId::new(run).ok()),
        signals: signals
            .and_then(|signals| serde_json::from_str(&signals).ok())
            .unwrap_or_default(),
    })
}

fn status_to_str(status: ProductTaskStatus) -> &'static str {
    match status {
        ProductTaskStatus::Todo => "todo",
        ProductTaskStatus::InProgress => "in_progress",
        ProductTaskStatus::Blocked => "blocked",
        ProductTaskStatus::Done => "done",
        ProductTaskStatus::Cancelled => "cancelled",
    }
}

fn priority_to_str(priority: ProductTaskPriority) -> &'static str {
    match priority {
        ProductTaskPriority::Low => "low",
        ProductTaskPriority::Normal => "normal",
        ProductTaskPriority::High => "high",
        ProductTaskPriority::Urgent => "urgent",
    }
}
