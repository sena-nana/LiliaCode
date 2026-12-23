//! Product domain SQLite repositories (#56) — Project / Task / Binding.
//!
//! Separate from Agent Runtime and the unsupported legacy UI cache (`lilia.db`).

use std::cmp::Ordering;
use std::path::Path;
use std::sync::Mutex;

use crate::repository::{ProductRepository, ensure_expected_revision};
use lilia_contracts::{
    AgentSessionBinding, AgentSessionRef, AssignmentId, BindingId, ConflictKind, ConversationId,
    DEFAULT_WORKSPACE_PROJECT_NAME, ExpectedRevision, MilestoneId, ProductCommandMeta,
    ProductConversation, ProductConversationStatus, ProductEntity, ProductEntityKind, ProductError,
    ProductEventSequence, ProductResult, ProductRevision, ProductTask, ProductTaskPriority,
    ProductTaskStatus, Project, ProjectArchiveState, ProjectId, TaskId, WorkflowId,
    default_workspace_project_id, is_default_workspace_project_id,
};

use crate::{Db, DbError, HomeWriter, LiliaDataPaths, open_owned_for_reading};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub const PRODUCT_SCHEMA_VERSION: i64 = 7;

const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
  version INTEGER PRIMARY KEY NOT NULL,
  applied_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS projects (
  id TEXT PRIMARY KEY NOT NULL,
  name TEXT NOT NULL,
  workspace_path TEXT,
  pinned INTEGER NOT NULL DEFAULT 0,
  sort_order INTEGER NOT NULL DEFAULT 0,
  archive TEXT NOT NULL DEFAULT 'active',
  revision INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS tasks (
  id TEXT PRIMARY KEY NOT NULL,
  project_id TEXT,
  title TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'draft',
  parent_id TEXT,
  pinned INTEGER NOT NULL DEFAULT 0,
  sort_order INTEGER NOT NULL DEFAULT 0,
  revision INTEGER NOT NULL DEFAULT 1,
  legacy_source TEXT,
  FOREIGN KEY (project_id) REFERENCES projects(id)
);

CREATE TABLE IF NOT EXISTS task_dependencies (
  task_id TEXT NOT NULL,
  depends_on_id TEXT NOT NULL,
  PRIMARY KEY (task_id, depends_on_id),
  FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE,
  FOREIGN KEY (depends_on_id) REFERENCES tasks(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS agent_session_bindings (
  binding_id TEXT PRIMARY KEY NOT NULL,
  task_id TEXT NOT NULL,
  conversation_id TEXT,
  agent_session TEXT NOT NULL,
  profile_id TEXT,
  revision INTEGER NOT NULL DEFAULT 1,
  FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS migration_runs (
  id TEXT PRIMARY KEY NOT NULL,
  mode TEXT NOT NULL,
  legacy_db TEXT NOT NULL,
  product_db TEXT NOT NULL,
  status TEXT NOT NULL,
  started_at TEXT NOT NULL,
  finished_at TEXT,
  backup_path TEXT,
  report_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS legacy_session_provenance (
  id TEXT PRIMARY KEY NOT NULL,
  task_id TEXT NOT NULL,
  legacy_backend TEXT NOT NULL,
  legacy_session_id TEXT NOT NULL,
  disposition TEXT NOT NULL,
  compat_until TEXT,
  notes TEXT,
  UNIQUE (task_id, legacy_backend)
);
"#;

const MIGRATION_V2: &str = r#"
ALTER TABLE projects ADD COLUMN git_workspace_json TEXT;
ALTER TABLE projects ADD COLUMN settings_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE projects ADD COLUMN asset_ids_json TEXT NOT NULL DEFAULT '[]';

ALTER TABLE tasks ADD COLUMN description TEXT;
ALTER TABLE tasks ADD COLUMN priority TEXT NOT NULL DEFAULT 'normal';
ALTER TABLE tasks ADD COLUMN assignment_id TEXT;
ALTER TABLE tasks ADD COLUMN completion_criteria_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN milestone_id TEXT;
ALTER TABLE tasks ADD COLUMN workflow_id TEXT;
ALTER TABLE tasks ADD COLUMN agent_profile_id TEXT;
ALTER TABLE tasks ADD COLUMN blocked_reason TEXT;
ALTER TABLE tasks ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN tags_json TEXT NOT NULL DEFAULT '[]';
"#;

const MIGRATION_V3: &str = r#"
CREATE TABLE IF NOT EXISTS product_entities (
  kind TEXT NOT NULL,
  id TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  revision INTEGER NOT NULL,
  PRIMARY KEY (kind, id)
);
"#;

const MIGRATION_V4: &str = r#"
CREATE TABLE IF NOT EXISTS product_events (
  sequence INTEGER PRIMARY KEY AUTOINCREMENT,
  command_id TEXT NOT NULL,
  entity TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  action TEXT NOT NULL,
  revision INTEGER
);

CREATE TABLE IF NOT EXISTS product_command_results (
  idempotency_key TEXT PRIMARY KEY NOT NULL,
  command_id TEXT NOT NULL,
  event_sequence INTEGER NOT NULL,
  result_json TEXT NOT NULL,
  FOREIGN KEY (event_sequence) REFERENCES product_events(sequence)
);
"#;

const MIGRATION_V5: &str = r#"
ALTER TABLE tasks ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0;
"#;

const MIGRATION_V6: &str = r#"
CREATE TABLE IF NOT EXISTS product_task_handoffs (
  handoff_id TEXT PRIMARY KEY NOT NULL,
  task_id TEXT NOT NULL UNIQUE,
  payload_json TEXT NOT NULL,
  accepted_at INTEGER NOT NULL,
  FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
"#;

/// Version 6 recorded an interrupted turn only through this reason.
const MIGRATION_V7: &str = r#"
ALTER TABLE tasks ADD COLUMN interrupted_at INTEGER;
UPDATE tasks
SET interrupted_at = updated_at, blocked_reason = NULL
WHERE status = 'blocked' AND blocked_reason = 'Interrupted by unexpected application exit';
"#;

/// Fails when the product database of the home `writer` owns was written by a newer LiliaCode,
/// without changing what it contains. A missing file is supported.
pub fn ensure_product_schema_supported(writer: &HomeWriter) -> Result<(), DbError> {
    let path = writer.paths().product_db();
    if !path.exists() {
        return Ok(());
    }
    let found = read_schema_version(&open_owned_for_reading(&path, writer)?)?;
    if found > PRODUCT_SCHEMA_VERSION {
        return Err(DbError::SchemaTooNew {
            database: path,
            found,
            supported: PRODUCT_SCHEMA_VERSION,
        });
    }
    Ok(())
}

fn read_schema_version(conn: &Connection) -> Result<i64, DbError> {
    let read = || {
        let versioned = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        if !versioned {
            return Ok(0);
        }
        conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
    };
    read().map_err(|error: rusqlite::Error| DbError::Storage {
        operation: "read product schema version",
        message: error.to_string(),
    })
}

/// Durable product domain repository (SQLite).
pub struct SqliteProductStore {
    conn: Db,
    mutation_lock: Mutex<()>,
}

impl SqliteProductStore {
    /// Opens the product database of the home `writer` owns, creating and migrating it as needed.
    pub fn open(writer: &HomeWriter) -> Result<Self, DbError> {
        let path = writer.paths().product_db();
        ensure_product_schema_supported(writer)?;
        Self::from_db(Db::open(&path, writer)?)
    }

    /// Opens an existing, already migrated product database for reading while any program may
    /// hold the writer. Every write through the returned store fails.
    pub fn open_read_only(paths: &LiliaDataPaths) -> Result<Self, DbError> {
        let path = paths.product_db();
        let conn = Db::open_read_only(&path)?;
        let found = read_schema_version(&conn.lock())?;
        match found.cmp(&PRODUCT_SCHEMA_VERSION) {
            Ordering::Equal => {}
            Ordering::Greater => {
                return Err(DbError::SchemaTooNew {
                    database: path,
                    found,
                    supported: PRODUCT_SCHEMA_VERSION,
                });
            }
            Ordering::Less => {
                return Err(DbError::SchemaOutdated {
                    database: path,
                    found,
                    required: PRODUCT_SCHEMA_VERSION,
                });
            }
        }
        Ok(Self {
            conn,
            mutation_lock: Mutex::new(()),
        })
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        Self::from_db(Db::in_memory()?)
    }

    /// Joins an already-open handle. The product schema is the first thing
    /// written to `product.db`, so every other domain sharing this handle sees
    /// `projects` and `tasks` already present.
    pub(crate) fn from_db(conn: Db) -> Result<Self, DbError> {
        {
            let guard = conn.lock();
            Self::configure(&guard)
                .and_then(|()| Self::migrate(&guard))
                .map_err(|error| DbError::Storage {
                    operation: "prepare product database",
                    message: error.to_string(),
                })?;
        }
        Ok(Self {
            conn,
            mutation_lock: Mutex::new(()),
        })
    }

    pub fn db(&self) -> Db {
        self.conn.clone()
    }

    pub fn path(&self) -> Option<&Path> {
        self.conn.path()
    }

    fn configure(conn: &Connection) -> ProductResult<()> {
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;\
             PRAGMA journal_mode = WAL;\
             PRAGMA synchronous = NORMAL;\
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(db_err)
    }

    fn migrate(conn: &Connection) -> ProductResult<()> {
        conn.execute_batch(MIGRATION_V1).map_err(db_err)?;
        let current: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        if current < 1 {
            conn.execute(
                "INSERT INTO schema_migrations(version) VALUES (?1)",
                params![1],
            )
            .map_err(db_err)?;
        }
        if current < 2 {
            conn.execute_batch(MIGRATION_V2).map_err(db_err)?;
            conn.execute(
                "INSERT INTO schema_migrations(version) VALUES (?1)",
                params![2],
            )
            .map_err(db_err)?;
        }
        if current < 3 {
            conn.execute_batch(MIGRATION_V3).map_err(db_err)?;
            conn.execute(
                "INSERT INTO schema_migrations(version) VALUES (?1)",
                params![3],
            )
            .map_err(db_err)?;
        }
        if current < 4 {
            conn.execute_batch(MIGRATION_V4).map_err(db_err)?;
            conn.execute(
                "INSERT INTO schema_migrations(version) VALUES (?1)",
                params![4],
            )
            .map_err(db_err)?;
        }
        if current < 5 {
            conn.execute_batch(MIGRATION_V5).map_err(db_err)?;
            conn.execute(
                "INSERT INTO schema_migrations(version) VALUES (?1)",
                params![5],
            )
            .map_err(db_err)?;
        }
        if current < 6 {
            conn.execute_batch(MIGRATION_V6).map_err(db_err)?;
            conn.execute(
                "INSERT INTO schema_migrations(version) VALUES (?1)",
                params![6],
            )
            .map_err(db_err)?;
        }
        if current < 7 {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            transaction.execute_batch(MIGRATION_V7).map_err(db_err)?;
            transaction
                .execute(
                    "INSERT INTO schema_migrations(version) VALUES (?1)",
                    params![7],
                )
                .map_err(db_err)?;
            transaction.commit().map_err(db_err)?;
        }
        Ok(())
    }

    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> ProductResult<T>) -> ProductResult<T> {
        f(&self.conn.lock())
    }

    fn lock_mutation(&self) -> ProductResult<std::sync::MutexGuard<'_, ()>> {
        self.mutation_lock
            .lock()
            .map_err(|_| ProductError::Unavailable {
                message: "sqlite product mutation lock poisoned".into(),
            })
    }

    pub fn upsert_project(&self, project: &Project) -> ProductResult<()> {
        self.with_conn(|conn| {
            let git_workspace_json = encode_json(&project.git_workspace)?;
            let settings_json = encode_json(&project.settings)?;
            let asset_ids_json = encode_json(&project.asset_ids)?;
            conn.execute(
                r#"INSERT INTO projects(
                     id, name, workspace_path, pinned, sort_order, archive,
                     git_workspace_json, settings_json, asset_ids_json, revision
                   )
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                   ON CONFLICT(id) DO UPDATE SET
                     name=excluded.name,
                     workspace_path=excluded.workspace_path,
                     pinned=excluded.pinned,
                     sort_order=excluded.sort_order,
                     archive=excluded.archive,
                     git_workspace_json=excluded.git_workspace_json,
                     settings_json=excluded.settings_json,
                     asset_ids_json=excluded.asset_ids_json,
                     revision=excluded.revision"#,
                params![
                    project.id.as_str(),
                    project.name,
                    project.workspace_path,
                    if project.pinned { 1 } else { 0 },
                    project.sort_order,
                    archive_to_str(project.archive),
                    git_workspace_json,
                    settings_json,
                    asset_ids_json,
                    project.revision.get() as i64,
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn ensure_default_workspace_project(
        &self,
        workspace_path: Option<&str>,
    ) -> ProductResult<Project> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            let project = ensure_default_workspace_project_on(&transaction, workspace_path)?;
            transaction.commit().map_err(db_err)?;
            Ok(project)
        })
    }

    pub fn get_project(&self, id: &ProjectId) -> ProductResult<Project> {
        self.with_conn(|conn| {
            conn.query_row(
                r#"SELECT id, name, workspace_path, pinned, sort_order, archive,
                          git_workspace_json, settings_json, asset_ids_json, revision
                   FROM projects WHERE id = ?1"#,
                params![id.as_str()],
                map_project_row,
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| ProductError::NotFound {
                entity: "project".into(),
                id: id.as_str().to_string(),
            })
        })
    }

    pub fn list_projects(&self) -> ProductResult<Vec<Project>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"SELECT id, name, workspace_path, pinned, sort_order, archive,
                              git_workspace_json, settings_json, asset_ids_json, revision
                       FROM projects
                       ORDER BY pinned DESC, sort_order ASC, id ASC"#,
                )
                .map_err(db_err)?;
            let rows = stmt.query_map([], map_project_row).map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    pub fn upsert_task(&self, task: &ProductTask) -> ProductResult<()> {
        self.with_conn(|conn| {
            let completion_criteria_json = encode_json(&task.completion_criteria)?;
            let tags_json = encode_json(&task.tags)?;
            conn.execute(
                r#"INSERT INTO tasks(
                     id, project_id, title, description, status, priority, assignment_id,
                     completion_criteria_json, milestone_id, workflow_id, agent_profile_id,
                     blocked_reason, parent_id, pinned, sort_order, archived, tags_json,
                     created_at, updated_at, revision, legacy_source, interrupted_at
                   )
                   VALUES (
                     ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22
                   )
                   ON CONFLICT(id) DO UPDATE SET
                     project_id=excluded.project_id,
                     title=excluded.title,
                     description=excluded.description,
                     status=excluded.status,
                     priority=excluded.priority,
                     assignment_id=excluded.assignment_id,
                     completion_criteria_json=excluded.completion_criteria_json,
                     milestone_id=excluded.milestone_id,
                     workflow_id=excluded.workflow_id,
                     agent_profile_id=excluded.agent_profile_id,
                     blocked_reason=excluded.blocked_reason,
                     parent_id=excluded.parent_id,
                     pinned=excluded.pinned,
                     sort_order=excluded.sort_order,
                     archived=excluded.archived,
                     tags_json=excluded.tags_json,
                     created_at=excluded.created_at,
                     updated_at=excluded.updated_at,
                     revision=excluded.revision,
                     legacy_source=excluded.legacy_source,
                     interrupted_at=excluded.interrupted_at"#,
                params![
                    task.id.as_str(),
                    task.project_id.as_str(),
                    task.title,
                    task.description,
                    status_to_str(task.status),
                    priority_to_str(task.priority),
                    task.assignment_id.as_ref().map(|id| id.as_str()),
                    completion_criteria_json,
                    task.milestone_id.as_ref().map(|id| id.as_str()),
                    task.workflow_id.as_ref().map(|id| id.as_str()),
                    task.agent_profile_id,
                    task.blocked_reason,
                    task.parent_id.as_ref().map(|id| id.as_str()),
                    if task.pinned { 1 } else { 0 },
                    task.sort_order,
                    if task.archived { 1 } else { 0 },
                    tags_json,
                    task.created_at,
                    task.updated_at,
                    task.revision.get() as i64,
                    task.legacy_source,
                    task.interrupted_at,
                ],
            )
            .map_err(db_err)?;
            conn.execute(
                "DELETE FROM task_dependencies WHERE task_id = ?1",
                params![task.id.as_str()],
            )
            .map_err(db_err)?;
            for dep in &task.depends_on {
                conn.execute(
                    "INSERT INTO task_dependencies(task_id, depends_on_id) VALUES (?1, ?2)",
                    params![task.id.as_str(), dep.as_str()],
                )
                .map_err(db_err)?;
            }
            Ok(())
        })
    }

    pub fn get_task(&self, id: &TaskId) -> ProductResult<ProductTask> {
        self.with_conn(|conn| {
            let mut task = conn
                .query_row(
                    r#"SELECT id, project_id, title, description, status, priority, assignment_id,
                              completion_criteria_json, milestone_id, workflow_id, agent_profile_id,
                              blocked_reason, parent_id, pinned, sort_order, archived, tags_json,
                              created_at, updated_at, revision, legacy_source, interrupted_at
                       FROM tasks WHERE id = ?1"#,
                    params![id.as_str()],
                    map_task_row,
                )
                .optional()
                .map_err(db_err)?
                .ok_or_else(|| ProductError::NotFound {
                    entity: "task".into(),
                    id: id.as_str().to_string(),
                })?;
            task.depends_on = load_deps(conn, id.as_str())?;
            Ok(task)
        })
    }

    pub fn list_tasks(&self) -> ProductResult<Vec<ProductTask>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"SELECT id, project_id, title, description, status, priority, assignment_id,
                              completion_criteria_json, milestone_id, workflow_id, agent_profile_id,
                              blocked_reason, parent_id, pinned, sort_order, archived, tags_json,
                              created_at, updated_at, revision, legacy_source, interrupted_at
                       FROM tasks
                       ORDER BY pinned DESC, sort_order ASC, id ASC"#,
                )
                .map_err(db_err)?;
            let rows = stmt.query_map([], map_task_row).map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                let mut task = row.map_err(db_err)?;
                task.depends_on = load_deps(conn, task.id.as_str())?;
                out.push(task);
            }
            Ok(out)
        })
    }

    pub fn upsert_binding(&self, binding: &AgentSessionBinding) -> ProductResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO agent_session_bindings
                   (binding_id, task_id, conversation_id, agent_session, profile_id, revision)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                   ON CONFLICT(binding_id) DO UPDATE SET
                     task_id=excluded.task_id,
                     conversation_id=excluded.conversation_id,
                     agent_session=excluded.agent_session,
                     profile_id=excluded.profile_id,
                     revision=excluded.revision"#,
                params![
                    binding.binding_id.as_str(),
                    binding.task_id.as_str(),
                    binding
                        .conversation_id
                        .as_ref()
                        .map(|id| id.as_str().to_string()),
                    binding.agent_session.as_str(),
                    binding.profile_id,
                    binding.revision.get() as i64,
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn list_bindings_for_task(
        &self,
        task_id: &TaskId,
    ) -> ProductResult<Vec<AgentSessionBinding>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"SELECT binding_id, task_id, conversation_id, agent_session, profile_id, revision
                       FROM agent_session_bindings WHERE task_id = ?1"#,
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![task_id.as_str()], map_binding_row)
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    pub fn find_task_id_by_session(&self, session_id: &str) -> ProductResult<Option<TaskId>> {
        self.with_conn(|conn| {
            let task_id: Option<String> = conn
                .query_row(
                    "SELECT task_id FROM agent_session_bindings WHERE agent_session = ?1 LIMIT 1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            task_id.map(TaskId::new).transpose()
        })
    }

    pub fn set_task_pinned(&self, task_id: &TaskId, pinned: bool) -> ProductResult<ProductTask> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            let mut task =
                load_task_on(&transaction, task_id)?.ok_or_else(|| ProductError::NotFound {
                    entity: "task".into(),
                    id: task_id.as_str().into(),
                })?;
            let current_rev = task.revision;
            if task.pinned != pinned {
                task.pinned = pinned;
                task.updated_at = current_unix_ms_i64();
                task.revision = current_rev.next();
                update_entity_on(
                    &transaction,
                    &ProductEntity::Task(task.clone()),
                    ExpectedRevision::new(current_rev.get())?,
                )?;
            }
            transaction.commit().map_err(db_err)?;
            Ok(task)
        })
    }

    pub fn set_task_archived(
        &self,
        task_id: &TaskId,
        archived: bool,
    ) -> ProductResult<ProductTask> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            let mut task =
                load_task_on(&transaction, task_id)?.ok_or_else(|| ProductError::NotFound {
                    entity: "task".into(),
                    id: task_id.as_str().into(),
                })?;
            let now = current_unix_ms_i64();
            let mut conversations = load_task_conversations_on(&transaction, task_id)?;
            apply_task_archive_state_on(
                &transaction,
                &mut task,
                &mut conversations,
                archived,
                now,
                None,
            )?;
            transaction.commit().map_err(db_err)?;
            Ok(task)
        })
    }

    pub fn move_task_project(
        &self,
        task_id: &TaskId,
        project_id: &ProjectId,
    ) -> ProductResult<ProductTask> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            let mut task =
                load_task_on(&transaction, task_id)?.ok_or_else(|| ProductError::NotFound {
                    entity: "task".into(),
                    id: task_id.as_str().into(),
                })?;
            let project = load_project_on(&transaction, project_id)?.ok_or_else(|| {
                ProductError::NotFound {
                    entity: "project".into(),
                    id: project_id.as_str().into(),
                }
            })?;
            if project.archive == ProjectArchiveState::Archived {
                return Err(ProductError::InvalidState {
                    message: format!("cannot move task to archived project `{project_id}`"),
                });
            }
            if &task.project_id != project_id {
                let current_rev = task.revision;
                task.project_id = project_id.clone();
                task.updated_at = current_unix_ms_i64();
                task.revision = current_rev.next();
                update_entity_on(
                    &transaction,
                    &ProductEntity::Task(task.clone()),
                    ExpectedRevision::new(current_rev.get())?,
                )?;
            }
            transaction.commit().map_err(db_err)?;
            Ok(task)
        })
    }

    pub fn delete_task(&self, task_id: &TaskId) -> ProductResult<()> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            let exists = load_task_on(&transaction, task_id)?.is_some();
            if !exists {
                return Err(ProductError::NotFound {
                    entity: "task".into(),
                    id: task_id.as_str().into(),
                });
            }
            transaction
                .execute(
                    "DELETE FROM task_dependencies WHERE task_id = ?1 OR depends_on_id = ?1",
                    params![task_id.as_str()],
                )
                .map_err(db_err)?;
            transaction
                .execute(
                    "DELETE FROM agent_session_bindings WHERE task_id = ?1",
                    params![task_id.as_str()],
                )
                .map_err(db_err)?;
            transaction
                .execute(
                    "DELETE FROM product_task_handoffs WHERE task_id = ?1",
                    params![task_id.as_str()],
                )
                .map_err(db_err)?;
            transaction
                .execute("DELETE FROM tasks WHERE id = ?1", params![task_id.as_str()])
                .map_err(db_err)?;
            transaction.commit().map_err(db_err)?;
            Ok(())
        })
    }

    pub fn delete_project(&self, project_id: &ProjectId) -> ProductResult<()> {
        if is_default_workspace_project_id(project_id.as_str()) {
            return Err(ProductError::InvalidState {
                message: "default workspace project cannot be deleted".into(),
            });
        }
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            let exists = load_project_on(&transaction, project_id)?.is_some();
            if !exists {
                return Err(ProductError::NotFound {
                    entity: "project".into(),
                    id: project_id.as_str().into(),
                });
            }
            let default_project = ensure_default_workspace_project_on(&transaction, None)?;
            transaction
                .execute(
                    "UPDATE tasks SET project_id = ?1, revision = revision + 1 WHERE project_id = ?2",
                    params![default_project.id.as_str(), project_id.as_str()],
                )
                .map_err(db_err)?;
            transaction
                .execute(
                    "DELETE FROM projects WHERE id = ?1",
                    params![project_id.as_str()],
                )
                .map_err(db_err)?;
            transaction.commit().map_err(db_err)?;
            Ok(())
        })
    }

    pub fn list_all_bindings(&self) -> ProductResult<Vec<AgentSessionBinding>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"SELECT binding_id, task_id, conversation_id, agent_session, profile_id, revision
                       FROM agent_session_bindings
                       ORDER BY task_id ASC, binding_id ASC"#,
                )
                .map_err(db_err)?;
            let rows = stmt.query_map([], map_binding_row).map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    /// Read legacy session provenance rows (schema retained for existing product.db).
    pub fn list_legacy_session_provenance(&self) -> ProductResult<Vec<LegacySessionProvenance>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"SELECT id, task_id, legacy_backend, legacy_session_id, disposition, compat_until, notes
                       FROM legacy_session_provenance
                       ORDER BY task_id, legacy_backend"#,
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(LegacySessionProvenance {
                        id: row.get(0)?,
                        task_id: row.get(1)?,
                        legacy_backend: row.get(2)?,
                        legacy_session_id: row.get(3)?,
                        disposition: row.get(4)?,
                        compat_until: row.get(5)?,
                        notes: row.get(6)?,
                    })
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    /// Reads all recorded `migration_runs` audit entries from `product.db`, newest first.
    pub fn list_migration_runs(
        &self,
    ) -> ProductResult<Vec<crate::legacy_import::MigrationRunRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"SELECT id, mode, legacy_db, product_db, status, started_at, finished_at, backup_path, report_json
                       FROM migration_runs
                       ORDER BY rowid DESC"#,
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([], |row| {
                    let report_json: String = row.get(8)?;
                    let parsed = serde_json::from_str::<crate::legacy_import::LegacyImportReport>(
                        &report_json,
                    )
                    .ok();
                    let counts = parsed
                        .as_ref()
                        .map(|r| r.imported.clone())
                        .unwrap_or_default();
                    let error_summary = parsed.and_then(|r| r.error_summary);
                    Ok(crate::legacy_import::MigrationRunRecord {
                        run_id: row.get(0)?,
                        mode: row.get(1)?,
                        source_path: row.get(2)?,
                        product_db: row.get(3)?,
                        status: row.get(4)?,
                        started_at: row.get(5)?,
                        finished_at: row.get(6)?,
                        backup_path: row.get(7)?,
                        counts,
                        error_summary,
                        report_json,
                    })
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }
}

impl ProductRepository for SqliteProductStore {
    fn create_entity(&self, entity: ProductEntity) -> ProductResult<ProductEntity> {
        match entity {
            ProductEntity::Project(project) => {
                self.create_project(project).map(ProductEntity::Project)
            }
            ProductEntity::Task(task) => self.create_task(task).map(ProductEntity::Task),
            ProductEntity::Binding(binding) => {
                self.record_binding(binding).map(ProductEntity::Binding)
            }
            entity => {
                let payload_json = encode_json(&entity)?;
                let kind = entity.kind();
                let id = entity.id().to_string();
                let revision = entity.revision();
                self.with_conn(|conn| {
                    let result = conn.execute(
                        r#"INSERT INTO product_entities(kind, id, payload_json, revision)
                           VALUES (?1, ?2, ?3, ?4)"#,
                        params![kind.as_str(), id, payload_json, revision.get() as i64],
                    );
                    match result {
                        Ok(_) => Ok(()),
                        Err(err) if is_constraint_violation(&err) => Err(ProductError::Conflict {
                            conflict: ConflictKind::DuplicateIdempotency,
                            message: format!("{} `{}` already exists", kind.as_str(), id),
                        }),
                        Err(err) => Err(db_err(err)),
                    }
                })?;
                Ok(entity)
            }
        }
    }

    fn update_entity(
        &self,
        mut entity: ProductEntity,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductEntity> {
        let _mutation = self.lock_mutation()?;
        let current = self.get_entity(entity.kind(), entity.id())?;
        ensure_expected_revision(expected, current.revision())?;
        entity.set_revision(current.revision().next());
        match &entity {
            ProductEntity::Project(project) => self.upsert_project(project)?,
            ProductEntity::Task(task) => self.upsert_task(task)?,
            ProductEntity::Binding(binding) => self.upsert_binding(binding)?,
            _ => {
                let payload_json = encode_json(&entity)?;
                let changed = self.with_conn(|conn| {
                    conn.execute(
                        r#"UPDATE product_entities
                           SET payload_json = ?1, revision = ?2
                           WHERE kind = ?3 AND id = ?4 AND revision = ?5"#,
                        params![
                            payload_json,
                            entity.revision().get() as i64,
                            entity.kind().as_str(),
                            entity.id(),
                            expected.get() as i64,
                        ],
                    )
                    .map_err(db_err)
                })?;
                if changed != 1 {
                    let latest = self.get_entity(entity.kind(), entity.id())?;
                    ensure_expected_revision(expected, latest.revision())?;
                    return Err(ProductError::Unavailable {
                        message: "product entity update did not affect a row".into(),
                    });
                }
            }
        }
        Ok(entity)
    }

    fn get_entity(&self, kind: ProductEntityKind, id: &str) -> ProductResult<ProductEntity> {
        match kind {
            ProductEntityKind::Project => ProjectId::new(id)
                .and_then(|id| self.get_project(&id))
                .map(ProductEntity::Project),
            ProductEntityKind::Task => TaskId::new(id)
                .and_then(|id| self.get_task(&id))
                .map(ProductEntity::Task),
            ProductEntityKind::Binding => {
                let binding_id = BindingId::new(id)?;
                self.list_all_bindings()?
                    .into_iter()
                    .find(|binding| binding.binding_id == binding_id)
                    .map(ProductEntity::Binding)
                    .ok_or_else(|| ProductError::NotFound {
                        entity: kind.as_str().into(),
                        id: id.into(),
                    })
            }
            _ => self.with_conn(|conn| {
                conn.query_row(
                    r#"SELECT payload_json FROM product_entities
                       WHERE kind = ?1 AND id = ?2"#,
                    params![kind.as_str(), id],
                    |row| {
                        let payload_json: String = row.get(0)?;
                        decode_json(&payload_json)
                    },
                )
                .optional()
                .map_err(db_err)?
                .ok_or_else(|| ProductError::NotFound {
                    entity: kind.as_str().into(),
                    id: id.into(),
                })
            }),
        }
    }

    fn list_entities(&self, kind: ProductEntityKind) -> ProductResult<Vec<ProductEntity>> {
        match kind {
            ProductEntityKind::Project => self
                .list_projects()
                .map(|values| values.into_iter().map(ProductEntity::Project).collect()),
            ProductEntityKind::Task => self
                .list_tasks()
                .map(|values| values.into_iter().map(ProductEntity::Task).collect()),
            ProductEntityKind::Binding => self
                .list_all_bindings()
                .map(|values| values.into_iter().map(ProductEntity::Binding).collect()),
            _ => self.with_conn(|conn| {
                let mut stmt = conn
                    .prepare(
                        r#"SELECT payload_json FROM product_entities
                           WHERE kind = ?1 ORDER BY id ASC"#,
                    )
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map(params![kind.as_str()], |row| {
                        let payload_json: String = row.get(0)?;
                        decode_json(&payload_json)
                    })
                    .map_err(db_err)?;
                let mut entities = Vec::new();
                for row in rows {
                    entities.push(row.map_err(db_err)?);
                }
                Ok(entities)
            }),
        }
    }

    fn create_project(&self, project: Project) -> ProductResult<Project> {
        let _mutation = self.lock_mutation()?;
        match self.get_project(&project.id) {
            Ok(_) => {
                return Err(ProductError::Conflict {
                    conflict: ConflictKind::DuplicateIdempotency,
                    message: format!("project `{}` already exists", project.id),
                });
            }
            Err(ProductError::NotFound { .. }) => {}
            Err(err) => return Err(err),
        }
        self.upsert_project(&project)?;
        Ok(project)
    }

    fn create_task(&self, task: ProductTask) -> ProductResult<ProductTask> {
        let _mutation = self.lock_mutation()?;
        match self.get_task(&task.id) {
            Ok(_) => {
                return Err(ProductError::Conflict {
                    conflict: ConflictKind::DuplicateIdempotency,
                    message: format!("task `{}` already exists", task.id),
                });
            }
            Err(ProductError::NotFound { .. }) => {}
            Err(err) => return Err(err),
        }
        self.upsert_task(&task)?;
        Ok(task)
    }

    fn get_project(&self, project_id: &ProjectId) -> ProductResult<Project> {
        SqliteProductStore::get_project(self, project_id)
    }

    fn ensure_default_workspace_project(
        &self,
        workspace_path: Option<&str>,
    ) -> ProductResult<Project> {
        SqliteProductStore::ensure_default_workspace_project(self, workspace_path)
    }

    fn update_project(&self, mut project: Project) -> ProductResult<Project> {
        let _mutation = self.lock_mutation()?;
        let current = self.get_project(&project.id)?;
        project.revision = current.revision.next();
        self.upsert_project(&project)?;
        Ok(project)
    }

    fn delete_project(&self, project_id: &ProjectId) -> ProductResult<()> {
        SqliteProductStore::delete_project(self, project_id)
    }

    fn list_projects(&self) -> ProductResult<Vec<Project>> {
        SqliteProductStore::list_projects(self)
    }

    fn get_task(&self, task_id: &TaskId) -> ProductResult<ProductTask> {
        SqliteProductStore::get_task(self, task_id)
    }

    fn update_task(&self, mut task: ProductTask) -> ProductResult<ProductTask> {
        let _mutation = self.lock_mutation()?;
        let current = self.get_task(&task.id)?;
        task.revision = current.revision.next();
        self.upsert_task(&task)?;
        Ok(task)
    }

    fn delete_task(&self, task_id: &TaskId) -> ProductResult<()> {
        SqliteProductStore::delete_task(self, task_id)
    }

    fn list_tasks(&self) -> ProductResult<Vec<ProductTask>> {
        SqliteProductStore::list_tasks(self)
    }

    fn record_binding(&self, binding: AgentSessionBinding) -> ProductResult<AgentSessionBinding> {
        let _mutation = self.lock_mutation()?;
        self.get_task(&binding.task_id)?;
        if self
            .list_all_bindings()?
            .iter()
            .any(|existing| existing.binding_id == binding.binding_id)
        {
            return Err(ProductError::Conflict {
                conflict: ConflictKind::DuplicateBinding,
                message: format!("binding `{}` already exists", binding.binding_id),
            });
        }
        self.upsert_binding(&binding)?;
        Ok(binding)
    }

    fn list_bindings_for_task(&self, task_id: &TaskId) -> ProductResult<Vec<AgentSessionBinding>> {
        SqliteProductStore::list_bindings_for_task(self, task_id)
    }

    fn find_task_id_by_session(&self, session_id: &str) -> ProductResult<Option<TaskId>> {
        SqliteProductStore::find_task_id_by_session(self, session_id)
    }

    fn replace_binding_for_task(
        &self,
        binding: AgentSessionBinding,
    ) -> ProductResult<AgentSessionBinding> {
        let _mutation = self.lock_mutation()?;
        self.get_task(&binding.task_id)?;
        self.with_conn(|connection| {
            let transaction = connection.unchecked_transaction().map_err(db_err)?;
            transaction
                .execute(
                    "DELETE FROM agent_session_bindings WHERE task_id = ?1",
                    params![binding.task_id.as_str()],
                )
                .map_err(db_err)?;
            transaction
                .execute(
                    r#"INSERT INTO agent_session_bindings
                       (binding_id, task_id, conversation_id, agent_session, profile_id, revision)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6)"#,
                    params![
                        binding.binding_id.as_str(),
                        binding.task_id.as_str(),
                        binding
                            .conversation_id
                            .as_ref()
                            .map(|id| id.as_str().to_owned()),
                        binding.agent_session.as_str(),
                        binding.profile_id.as_deref(),
                        binding.revision.get() as i64,
                    ],
                )
                .map_err(db_err)?;
            transaction.commit().map_err(db_err)?;
            Ok(binding)
        })
    }

    fn touch_task(&self, task_id: &TaskId, at_ms: i64) -> ProductResult<()> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE tasks SET updated_at = MAX(updated_at, ?2) WHERE id = ?1",
                params![task_id.as_str(), at_ms],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    fn list_legacy_messages_for_task(
        &self,
        task_id: &TaskId,
    ) -> ProductResult<Vec<crate::LegacyImportedMessage>> {
        crate::legacy_import::list_legacy_messages_for_task_on_db(&self.conn, task_id.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacySessionProvenance {
    pub id: String,
    pub task_id: String,
    pub legacy_backend: String,
    pub legacy_session_id: String,
    pub disposition: String,
    pub compat_until: Option<String>,
    pub notes: Option<String>,
}

fn record_product_event_fields_on(
    conn: &Connection,
    meta: &ProductCommandMeta,
    kind: ProductEntityKind,
    entity_id: &str,
    action: &str,
    revision: ProductRevision,
) -> ProductResult<ProductEventSequence> {
    conn.execute(
        r#"INSERT INTO product_events(
             command_id, entity, entity_id, action, revision
           ) VALUES (?1, ?2, ?3, ?4, ?5)"#,
        params![
            meta.command_id,
            kind.as_str(),
            entity_id,
            action,
            revision.get() as i64,
        ],
    )
    .map_err(db_err)?;
    Ok(ProductEventSequence::new(conn.last_insert_rowid() as u64))
}

fn record_product_event_on(
    conn: &Connection,
    meta: &ProductCommandMeta,
    entity: &ProductEntity,
    action: &str,
) -> ProductResult<ProductEventSequence> {
    record_product_event_fields_on(
        conn,
        meta,
        entity.kind(),
        entity.id(),
        action,
        entity.revision(),
    )
}

fn insert_entity_on(conn: &Connection, entity: &ProductEntity) -> ProductResult<()> {
    let result = match entity {
        ProductEntity::Project(project) => {
            let git_workspace_json = encode_json(&project.git_workspace)?;
            let settings_json = encode_json(&project.settings)?;
            let asset_ids_json = encode_json(&project.asset_ids)?;
            conn.execute(
                r#"INSERT INTO projects(
                     id, name, workspace_path, pinned, sort_order, archive,
                     git_workspace_json, settings_json, asset_ids_json, revision
                   ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"#,
                params![
                    project.id.as_str(),
                    project.name,
                    project.workspace_path,
                    if project.pinned { 1 } else { 0 },
                    project.sort_order,
                    archive_to_str(project.archive),
                    git_workspace_json,
                    settings_json,
                    asset_ids_json,
                    project.revision.get() as i64,
                ],
            )
        }
        ProductEntity::Task(task) => {
            let completion_criteria_json = encode_json(&task.completion_criteria)?;
            let tags_json = encode_json(&task.tags)?;
            let changed = conn
                .execute(
                    r#"INSERT INTO tasks(
                     id, project_id, title, description, status, priority, assignment_id,
                     completion_criteria_json, milestone_id, workflow_id, agent_profile_id,
                     blocked_reason, parent_id, pinned, sort_order, archived, tags_json,
                     created_at, updated_at, revision, legacy_source, interrupted_at
                   ) VALUES (
                     ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22
                   )"#,
                    params![
                        task.id.as_str(),
                        task.project_id.as_str(),
                        task.title,
                        task.description,
                        status_to_str(task.status),
                        priority_to_str(task.priority),
                        task.assignment_id.as_ref().map(|id| id.as_str()),
                        completion_criteria_json,
                        task.milestone_id.as_ref().map(|id| id.as_str()),
                        task.workflow_id.as_ref().map(|id| id.as_str()),
                        task.agent_profile_id,
                        task.blocked_reason,
                        task.parent_id.as_ref().map(|id| id.as_str()),
                        if task.pinned { 1 } else { 0 },
                        task.sort_order,
                        if task.archived { 1 } else { 0 },
                        tags_json,
                        task.created_at,
                        task.updated_at,
                        task.revision.get() as i64,
                        task.legacy_source,
                        task.interrupted_at,
                    ],
                )
                .map_err(db_err)?;
            insert_task_dependencies_on(conn, task)?;
            return if changed == 1 {
                Ok(())
            } else {
                Err(ProductError::Unavailable {
                    message: "product task insert did not affect a row".into(),
                })
            };
        }
        ProductEntity::Binding(binding) => conn.execute(
            r#"INSERT INTO agent_session_bindings(
                 binding_id, task_id, conversation_id, agent_session, profile_id, revision
               ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"#,
            params![
                binding.binding_id.as_str(),
                binding.task_id.as_str(),
                binding.conversation_id.as_ref().map(|id| id.as_str()),
                binding.agent_session.as_str(),
                binding.profile_id,
                binding.revision.get() as i64,
            ],
        ),
        entity => {
            let payload_json = encode_json(entity)?;
            conn.execute(
                r#"INSERT INTO product_entities(kind, id, payload_json, revision)
                   VALUES (?1, ?2, ?3, ?4)"#,
                params![
                    entity.kind().as_str(),
                    entity.id(),
                    payload_json,
                    entity.revision().get() as i64,
                ],
            )
        }
    };
    match result {
        Ok(1) => Ok(()),
        Ok(_) => Err(ProductError::Unavailable {
            message: format!(
                "product {} insert did not affect a row",
                entity.kind().as_str()
            ),
        }),
        Err(err) if is_constraint_violation(&err) => Err(ProductError::Conflict {
            conflict: if entity.kind() == ProductEntityKind::Binding {
                ConflictKind::DuplicateBinding
            } else {
                ConflictKind::DuplicateIdempotency
            },
            message: format!(
                "{} `{}` already exists or references a missing entity",
                entity.kind().as_str(),
                entity.id()
            ),
        }),
        Err(err) => Err(db_err(err)),
    }
}

fn update_entity_on(
    conn: &Connection,
    entity: &ProductEntity,
    expected: ExpectedRevision,
) -> ProductResult<()> {
    let changed = match entity {
        ProductEntity::Project(project) => {
            let git_workspace_json = encode_json(&project.git_workspace)?;
            let settings_json = encode_json(&project.settings)?;
            let asset_ids_json = encode_json(&project.asset_ids)?;
            conn.execute(
                r#"UPDATE projects SET
                     name = ?1,
                     workspace_path = ?2,
                     pinned = ?3,
                     sort_order = ?4,
                     archive = ?5,
                     git_workspace_json = ?6,
                     settings_json = ?7,
                     asset_ids_json = ?8,
                     revision = ?9
                   WHERE id = ?10 AND revision = ?11"#,
                params![
                    project.name,
                    project.workspace_path,
                    if project.pinned { 1 } else { 0 },
                    project.sort_order,
                    archive_to_str(project.archive),
                    git_workspace_json,
                    settings_json,
                    asset_ids_json,
                    project.revision.get() as i64,
                    project.id.as_str(),
                    expected.get() as i64,
                ],
            )
        }
        ProductEntity::Task(task) => {
            let completion_criteria_json = encode_json(&task.completion_criteria)?;
            let tags_json = encode_json(&task.tags)?;
            let changed = conn
                .execute(
                    r#"UPDATE tasks SET
                     project_id = ?1,
                     title = ?2,
                     description = ?3,
                     status = ?4,
                     priority = ?5,
                     assignment_id = ?6,
                     completion_criteria_json = ?7,
                     milestone_id = ?8,
                     workflow_id = ?9,
                     agent_profile_id = ?10,
                     blocked_reason = ?11,
                     parent_id = ?12,
                     pinned = ?13,
                     sort_order = ?14,
                     archived = ?15,
                     tags_json = ?16,
                     created_at = ?17,
                     updated_at = ?18,
                     revision = ?19,
                     legacy_source = ?20,
                     interrupted_at = ?21
                   WHERE id = ?22 AND revision = ?23"#,
                    params![
                        task.project_id.as_str(),
                        task.title,
                        task.description,
                        status_to_str(task.status),
                        priority_to_str(task.priority),
                        task.assignment_id.as_ref().map(|id| id.as_str()),
                        completion_criteria_json,
                        task.milestone_id.as_ref().map(|id| id.as_str()),
                        task.workflow_id.as_ref().map(|id| id.as_str()),
                        task.agent_profile_id,
                        task.blocked_reason,
                        task.parent_id.as_ref().map(|id| id.as_str()),
                        if task.pinned { 1 } else { 0 },
                        task.sort_order,
                        if task.archived { 1 } else { 0 },
                        tags_json,
                        task.created_at,
                        task.updated_at,
                        task.revision.get() as i64,
                        task.legacy_source,
                        task.interrupted_at,
                        task.id.as_str(),
                        expected.get() as i64,
                    ],
                )
                .map_err(db_err)?;
            if changed == 1 {
                conn.execute(
                    "DELETE FROM task_dependencies WHERE task_id = ?1",
                    params![task.id.as_str()],
                )
                .map_err(db_err)?;
                insert_task_dependencies_on(conn, task)?;
            }
            return match changed {
                1 => Ok(()),
                _ => Err(ProductError::Unavailable {
                    message: "product task update did not affect a row".into(),
                }),
            };
        }
        ProductEntity::Binding(binding) => conn.execute(
            r#"UPDATE agent_session_bindings SET
                 task_id = ?1,
                 conversation_id = ?2,
                 agent_session = ?3,
                 profile_id = ?4,
                 revision = ?5
               WHERE binding_id = ?6 AND revision = ?7"#,
            params![
                binding.task_id.as_str(),
                binding.conversation_id.as_ref().map(|id| id.as_str()),
                binding.agent_session.as_str(),
                binding.profile_id,
                binding.revision.get() as i64,
                binding.binding_id.as_str(),
                expected.get() as i64,
            ],
        ),
        entity => {
            let payload_json = encode_json(entity)?;
            conn.execute(
                r#"UPDATE product_entities
                   SET payload_json = ?1, revision = ?2
                   WHERE kind = ?3 AND id = ?4 AND revision = ?5"#,
                params![
                    payload_json,
                    entity.revision().get() as i64,
                    entity.kind().as_str(),
                    entity.id(),
                    expected.get() as i64,
                ],
            )
        }
    }
    .map_err(db_err)?;
    if changed == 1 {
        Ok(())
    } else {
        Err(ProductError::Unavailable {
            message: format!(
                "product {} update did not affect a row",
                entity.kind().as_str()
            ),
        })
    }
}

fn insert_task_dependencies_on(conn: &Connection, task: &ProductTask) -> ProductResult<()> {
    for dependency in &task.depends_on {
        conn.execute(
            "INSERT INTO task_dependencies(task_id, depends_on_id) VALUES (?1, ?2)",
            params![task.id.as_str(), dependency.as_str()],
        )
        .map_err(db_err)?;
    }
    Ok(())
}

fn db_err(err: rusqlite::Error) -> ProductError {
    ProductError::Unavailable {
        message: format!("sqlite product: {err}"),
    }
}

fn is_constraint_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(code, _)
            if code.code == rusqlite::ErrorCode::ConstraintViolation
    )
}

fn invalid_id(err: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            err.to_string(),
        )),
    )
}

fn archive_to_str(state: ProjectArchiveState) -> &'static str {
    match state {
        ProjectArchiveState::Active => "active",
        ProjectArchiveState::Archived => "archived",
    }
}

fn archive_from_str(value: &str) -> ProjectArchiveState {
    match value {
        "archived" => ProjectArchiveState::Archived,
        _ => ProjectArchiveState::Active,
    }
}

fn status_to_str(status: ProductTaskStatus) -> &'static str {
    match status {
        ProductTaskStatus::Draft => "draft",
        ProductTaskStatus::Waiting => "waiting",
        ProductTaskStatus::Running => "running",
        ProductTaskStatus::Blocked => "blocked",
        ProductTaskStatus::Done => "done",
        ProductTaskStatus::Cancelled => "cancelled",
    }
}

fn status_from_str(value: &str) -> ProductTaskStatus {
    match value {
        "waiting" => ProductTaskStatus::Waiting,
        "running" => ProductTaskStatus::Running,
        "blocked" => ProductTaskStatus::Blocked,
        "done" => ProductTaskStatus::Done,
        "cancelled" => ProductTaskStatus::Cancelled,
        _ => ProductTaskStatus::Draft,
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

fn priority_from_str(value: &str) -> ProductTaskPriority {
    match value {
        "low" => ProductTaskPriority::Low,
        "high" => ProductTaskPriority::High,
        "urgent" => ProductTaskPriority::Urgent,
        _ => ProductTaskPriority::Normal,
    }
}

fn ensure_default_workspace_project_on(
    conn: &Connection,
    workspace_path: Option<&str>,
) -> ProductResult<Project> {
    let default_id = default_workspace_project_id();
    let normalized_ws = workspace_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned);

    let project = match load_project_on(conn, &default_id)? {
        Some(mut existing) => {
            let mut changed = false;
            let expected = ExpectedRevision::new(existing.revision.get())?;
            if existing.archive != ProjectArchiveState::Active {
                existing.archive = ProjectArchiveState::Active;
                changed = true;
            }
            if let Some(ws) = normalized_ws
                && existing.workspace_path.as_deref() != Some(ws.as_str())
            {
                existing.workspace_path = Some(ws);
                changed = true;
            }
            if changed {
                existing.revision = existing.revision.next();
                update_entity_on(conn, &ProductEntity::Project(existing.clone()), expected)?;
            }
            existing
        }
        None => {
            let mut project = Project::new(default_id.clone(), DEFAULT_WORKSPACE_PROJECT_NAME)?;
            project.workspace_path = normalized_ws;
            insert_entity_on(conn, &ProductEntity::Project(project.clone()))?;
            project
        }
    };

    conn.execute(
        r#"UPDATE tasks
           SET project_id = ?1,
               revision = revision + 1
           WHERE project_id IS NULL OR TRIM(project_id) = ''"#,
        params![default_id.as_str()],
    )
    .map_err(db_err)?;

    let conversation_payloads = {
        let mut statement = conn
            .prepare("SELECT payload_json FROM product_entities WHERE kind = 'conversation' ORDER BY id ASC")
            .map_err(db_err)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        let mut payloads = Vec::new();
        for row in rows {
            payloads.push(row.map_err(db_err)?);
        }
        payloads
    };
    for payload in conversation_payloads {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&payload)
            && value
                .get("value")
                .and_then(|v| v.get("projectId"))
                .and_then(|v| v.as_str())
                .is_none_or(|s| s.trim().is_empty())
            && let Ok(ProductEntity::Conversation(mut conv)) =
                decode_json::<ProductEntity>(&payload)
        {
            let expected = ExpectedRevision::new(conv.revision.get())?;
            conv.project_id = default_id.clone();
            conv.revision = conv.revision.next();
            update_entity_on(conn, &ProductEntity::Conversation(conv), expected)?;
        }
    }

    Ok(project)
}

fn load_project_on(conn: &Connection, id: &ProjectId) -> ProductResult<Option<Project>> {
    conn.query_row(
        r#"SELECT id, name, workspace_path, pinned, sort_order, archive,
                  git_workspace_json, settings_json, asset_ids_json, revision
           FROM projects WHERE id = ?1"#,
        params![id.as_str()],
        map_project_row,
    )
    .optional()
    .map_err(db_err)
}

fn load_task_conversations_on(
    conn: &Connection,
    task_id: &TaskId,
) -> ProductResult<Vec<ProductConversation>> {
    let mut statement = conn
        .prepare("SELECT payload_json FROM product_entities WHERE kind = 'conversation' ORDER BY id ASC")
        .map_err(db_err)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_err)?;
    let mut conversations = Vec::new();
    for row in rows {
        let payload = row.map_err(db_err)?;
        if let ProductEntity::Conversation(conversation) =
            decode_json::<ProductEntity>(&payload).map_err(db_err)?
            && conversation.task_id.as_ref() == Some(task_id)
        {
            conversations.push(conversation);
        }
    }
    conversations.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(conversations)
}

fn apply_task_archive_state_on(
    conn: &Connection,
    task: &mut ProductTask,
    conversations: &mut [ProductConversation],
    archived: bool,
    updated_at: i64,
    meta: Option<&ProductCommandMeta>,
) -> ProductResult<Option<ProductEventSequence>> {
    let action = if archived { "archived" } else { "restored" };
    let mut last_sequence = None;
    if task.archived != archived {
        let revision = task.revision;
        task.archived = archived;
        task.updated_at = task.updated_at.max(updated_at);
        task.revision = revision.next();
        let entity = ProductEntity::Task(task.clone());
        update_entity_on(conn, &entity, ExpectedRevision::new(revision.get())?)?;
        if let Some(meta) = meta {
            last_sequence = Some(record_product_event_on(conn, meta, &entity, action)?);
        }
    }
    let desired_status = if archived {
        ProductConversationStatus::Closed
    } else {
        ProductConversationStatus::Active
    };
    for conversation in conversations {
        if conversation.archived == archived && conversation.status == desired_status {
            continue;
        }
        let revision = conversation.revision;
        conversation.archived = archived;
        conversation.status = desired_status;
        conversation.updated_at = conversation.updated_at.max(updated_at);
        conversation.revision = revision.next();
        let entity = ProductEntity::Conversation(conversation.clone());
        update_entity_on(conn, &entity, ExpectedRevision::new(revision.get())?)?;
        if let Some(meta) = meta {
            last_sequence = Some(record_product_event_on(conn, meta, &entity, action)?);
        }
    }
    Ok(last_sequence)
}

fn load_task_on(conn: &Connection, id: &TaskId) -> ProductResult<Option<ProductTask>> {
    let task = conn
        .query_row(
            r#"SELECT id, project_id, title, description, status, priority, assignment_id,
                      completion_criteria_json, milestone_id, workflow_id, agent_profile_id,
                      blocked_reason, parent_id, pinned, sort_order, archived, tags_json,
                      created_at, updated_at, revision, legacy_source, interrupted_at
               FROM tasks WHERE id = ?1"#,
            params![id.as_str()],
            map_task_row,
        )
        .optional()
        .map_err(db_err)?;
    task.map(|mut task| {
        task.depends_on = load_deps(conn, id.as_str())?;
        Ok(task)
    })
    .transpose()
}

fn map_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let archive: String = row.get(5)?;
    let git_workspace_json: Option<String> = row.get(6)?;
    let settings_json: String = row.get(7)?;
    let asset_ids_json: String = row.get(8)?;
    Ok(Project {
        id: ProjectId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        name: row.get(1)?,
        workspace_path: row.get(2)?,
        pinned: row.get::<_, i64>(3)? != 0,
        sort_order: row.get(4)?,
        archive: archive_from_str(&archive),
        git_workspace: git_workspace_json
            .as_deref()
            .map(decode_json)
            .transpose()?
            .flatten(),
        settings: decode_json(&settings_json)?,
        asset_ids: decode_json(&asset_ids_json)?,
        revision: ProductRevision::new(row.get::<_, i64>(9)? as u64).map_err(invalid_id)?,
    })
}

fn map_task_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProductTask> {
    let project_id: Option<String> = row.get(1)?;
    let status: String = row.get(4)?;
    let priority: String = row.get(5)?;
    let assignment_id: Option<String> = row.get(6)?;
    let completion_criteria_json: String = row.get(7)?;
    let milestone_id: Option<String> = row.get(8)?;
    let workflow_id: Option<String> = row.get(9)?;
    let parent_id: Option<String> = row.get(12)?;
    let tags_json: String = row.get(16)?;
    Ok(ProductTask {
        id: TaskId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        project_id: match project_id {
            Some(raw) if !raw.trim().is_empty() => ProjectId::new(raw).map_err(invalid_id)?,
            _ => default_workspace_project_id(),
        },
        title: row.get(2)?,
        description: row.get(3)?,
        status: status_from_str(&status),
        priority: priority_from_str(&priority),
        assignment_id: assignment_id
            .map(AssignmentId::new)
            .transpose()
            .map_err(invalid_id)?,
        completion_criteria: decode_json(&completion_criteria_json)?,
        milestone_id: milestone_id
            .map(MilestoneId::new)
            .transpose()
            .map_err(invalid_id)?,
        workflow_id: workflow_id
            .map(WorkflowId::new)
            .transpose()
            .map_err(invalid_id)?,
        agent_profile_id: row.get(10)?,
        blocked_reason: row.get(11)?,
        depends_on: Vec::new(),
        parent_id: parent_id.map(TaskId::new).transpose().map_err(invalid_id)?,
        pinned: row.get::<_, i64>(13)? != 0,
        sort_order: row.get(14)?,
        archived: row.get::<_, i64>(15)? != 0,
        tags: decode_json(&tags_json)?,
        created_at: row.get(17)?,
        updated_at: row.get(18)?,
        revision: ProductRevision::new(row.get::<_, i64>(19)? as u64).map_err(invalid_id)?,
        legacy_source: row.get(20)?,
        interrupted_at: row.get(21)?,
    })
}

fn map_binding_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentSessionBinding> {
    let conversation_id: Option<String> = row.get(2)?;
    Ok(AgentSessionBinding {
        binding_id: BindingId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        task_id: TaskId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
        conversation_id: conversation_id
            .map(ConversationId::new)
            .transpose()
            .map_err(invalid_id)?,
        agent_session: AgentSessionRef::new(row.get::<_, String>(3)?).map_err(invalid_id)?,
        profile_id: row.get(4)?,
        revision: ProductRevision::new(row.get::<_, i64>(5)? as u64).map_err(invalid_id)?,
    })
}

fn load_deps(conn: &Connection, task_id: &str) -> ProductResult<Vec<TaskId>> {
    let mut stmt = conn
        .prepare(
            "SELECT depends_on_id FROM task_dependencies WHERE task_id = ?1 ORDER BY depends_on_id",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![task_id], |row| row.get::<_, String>(0))
        .map_err(db_err)?;
    let mut out = Vec::new();
    for row in rows {
        let id = row.map_err(db_err)?;
        out.push(TaskId::new(id).map_err(|err| ProductError::InvalidInput {
            field: "depends_on".into(),
            message: err.to_string(),
        })?);
    }
    Ok(out)
}

fn encode_json(value: &impl Serialize) -> ProductResult<String> {
    serde_json::to_string(value).map_err(|err| ProductError::Unavailable {
        message: format!("encode product data: {err}"),
    })
}

fn decode_json<T: DeserializeOwned>(value: &str) -> rusqlite::Result<T> {
    serde_json::from_str(value).map_err(invalid_id)
}

fn current_unix_ms_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;
    use crate::WriterRole;
    use lilia_contracts::{
        GitWorkspaceRef, ProductConversation, ProductEntity, ProjectAssetId, ProjectSettings,
    };

    fn task_archive_fixture(
        store: &SqliteProductStore,
        suffix: &str,
    ) -> (ProductTask, ProductConversation) {
        let default_project = store.ensure_default_workspace_project(None).unwrap();
        let task = ProductTask::new(
            TaskId::new(format!("task-archive-{suffix}")).unwrap(),
            default_project.id.clone(),
            "Task archive",
        )
        .unwrap();
        store
            .create_entity(ProductEntity::Task(task.clone()))
            .unwrap();
        let conversation = ProductConversation::new(
            ConversationId::new(format!("conversation:task-archive-{suffix}")).unwrap(),
            default_project.id,
            Some(task.id.clone()),
            "Task archive",
        )
        .unwrap();
        store
            .create_entity(ProductEntity::Conversation(conversation.clone()))
            .unwrap();
        (task, conversation)
    }

    #[test]
    fn task_archive_rolls_back_the_task_when_a_conversation_write_fails() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let (task, conversation) = task_archive_fixture(&store, "rollback");
        store
            .with_conn(|conn| {
                conn.execute_batch(
                    r#"CREATE TRIGGER fail_task_archive_conversation
                       BEFORE UPDATE ON product_entities
                       WHEN OLD.kind = 'conversation'
                       BEGIN
                         SELECT RAISE(ABORT, 'injected conversation archive failure');
                       END;"#,
                )
                .map_err(db_err)
            })
            .unwrap();
        assert!(store.set_task_archived(&task.id, true).is_err());
        assert_eq!(store.get_task(&task.id).unwrap(), task);
        assert_eq!(
            store
                .get_entity(ProductEntityKind::Conversation, conversation.id.as_str())
                .unwrap(),
            ProductEntity::Conversation(conversation)
        );
    }

    #[test]
    fn replace_binding_for_task_is_atomic_and_keeps_other_tasks() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let project = Project::new(ProjectId::new("p-replace-bind").unwrap(), "Demo").unwrap();
        store.upsert_project(&project).unwrap();
        let task_a =
            ProductTask::new(TaskId::new("replace-a").unwrap(), project.id.clone(), "A").unwrap();
        let task_b =
            ProductTask::new(TaskId::new("replace-b").unwrap(), project.id.clone(), "B").unwrap();
        store.upsert_task(&task_a).unwrap();
        store.upsert_task(&task_b).unwrap();
        for (task, binding, session) in [
            (&task_a, "binding-parent", "session-parent"),
            (&task_b, "binding-other", "session-other"),
        ] {
            store
                .upsert_binding(&AgentSessionBinding {
                    binding_id: BindingId::new(binding).unwrap(),
                    task_id: task.id.clone(),
                    conversation_id: None,
                    agent_session: AgentSessionRef::new(session).unwrap(),
                    profile_id: Some("native-coding".into()),
                    revision: ProductRevision::INITIAL,
                })
                .unwrap();
        }
        let forked = AgentSessionBinding {
            binding_id: BindingId::new("binding-forked").unwrap(),
            task_id: task_a.id.clone(),
            conversation_id: None,
            agent_session: AgentSessionRef::new("session-forked").unwrap(),
            profile_id: Some("native-coding".into()),
            revision: ProductRevision::INITIAL,
        };
        <SqliteProductStore as ProductRepository>::replace_binding_for_task(&store, forked.clone())
            .unwrap();

        assert_eq!(
            store.list_bindings_for_task(&task_a.id).unwrap(),
            vec![forked]
        );
        assert_eq!(store.list_bindings_for_task(&task_b.id).unwrap().len(), 1);
    }

    #[test]
    fn project_task_roundtrip() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let mut project = Project::new(ProjectId::new("p1").unwrap(), "Demo").unwrap();
        project.git_workspace = Some(GitWorkspaceRef {
            repository: Some("openai/lilia".into()),
            branch: Some("main".into()),
            worktree_path: Some("/tmp/lilia".into()),
        });
        project.settings.default_agent_profile_id = Some("reviewer".into());
        project
            .settings
            .values
            .insert("theme".into(), "system".into());
        project.asset_ids = vec![ProjectAssetId::new("asset-1").unwrap()];
        store.upsert_project(&project).unwrap();
        let mut task =
            ProductTask::new(TaskId::new("t1").unwrap(), project.id.clone(), "hello").unwrap();
        task.description = Some("Product Core persistence".into());
        task.priority = ProductTaskPriority::High;
        task.assignment_id = Some(AssignmentId::new("assignment-1").unwrap());
        task.completion_criteria = vec!["roundtrip".into()];
        task.milestone_id = Some(MilestoneId::new("milestone-1").unwrap());
        task.workflow_id = Some(WorkflowId::new("workflow-1").unwrap());
        task.agent_profile_id = Some("reviewer".into());
        task.blocked_reason = Some("waiting for review".into());
        task.interrupted_at = Some(42);
        task.archived = true;
        task.tags = vec!["product-core".into()];
        task.legacy_source = Some("codex".into());
        store.upsert_task(&task).unwrap();
        assert_eq!(store.get_project(&project.id).unwrap(), project);
        assert_eq!(store.get_task(&task.id).unwrap(), task);
    }

    #[test]
    fn migrates_v1_rows_with_v2_defaults() {
        let db = Db::in_memory().unwrap();
        {
            let conn = db.lock();
            SqliteProductStore::configure(&conn).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute("INSERT INTO schema_migrations(version) VALUES (1)", [])
                .unwrap();
            conn.execute(
                "INSERT INTO projects(id, name, revision) VALUES ('p1', 'Legacy', 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tasks(id, project_id, title, revision) VALUES ('t1', 'p1', 'Legacy task', 1)",
                [],
            )
            .unwrap();
        }

        let store = SqliteProductStore::from_db(db).unwrap();

        let project = store.get_project(&ProjectId::new("p1").unwrap()).unwrap();
        assert_eq!(project.settings, ProjectSettings::default());
        assert!(project.asset_ids.is_empty());
        let task = store.get_task(&TaskId::new("t1").unwrap()).unwrap();
        assert_eq!(task.priority, ProductTaskPriority::Normal);
        assert!(task.completion_criteria.is_empty());
        assert!(task.tags.is_empty());
    }

    #[test]
    fn migrates_v6_tasks_and_their_interruptions() {
        let db = Db::in_memory().unwrap();
        {
            let conn = db.lock();
            SqliteProductStore::configure(&conn).unwrap();
            for migration in [
                MIGRATION_V1,
                MIGRATION_V2,
                MIGRATION_V3,
                MIGRATION_V4,
                MIGRATION_V5,
                MIGRATION_V6,
            ] {
                conn.execute_batch(migration).unwrap();
            }
            conn.execute_batch(
                "INSERT INTO schema_migrations(version) VALUES (1), (2), (3), (4), (5), (6);
                 INSERT INTO projects(id, name, revision) VALUES ('p1', 'Demo', 1);
                 INSERT INTO tasks(id, project_id, title, status, blocked_reason, updated_at, revision)
                 VALUES
                   ('cut', 'p1', 'Cut off', 'blocked', 'Interrupted by unexpected application exit', 70, 3),
                   ('blocked', 'p1', 'Blocked', 'blocked', 'needs a key', 80, 2);",
            )
            .unwrap();
        }

        let store = SqliteProductStore::from_db(db).unwrap();

        let cut = store.get_task(&TaskId::new("cut").unwrap()).unwrap();
        assert_eq!((cut.interrupted_at, cut.blocked_reason), (Some(70), None));
        assert_eq!(
            (cut.title.as_str(), cut.updated_at, cut.revision.get()),
            ("Cut off", 70, 3)
        );
        let blocked = store.get_task(&TaskId::new("blocked").unwrap()).unwrap();
        assert_eq!(blocked.interrupted_at, None);
        assert_eq!(blocked.blocked_reason.as_deref(), Some("needs a key"));
        assert_eq!(blocked.status, ProductTaskStatus::Blocked);
        assert_eq!(
            read_schema_version(&store.conn.lock()).unwrap(),
            PRODUCT_SCHEMA_VERSION
        );
    }

    #[test]
    fn generic_product_entities_roundtrip_with_revision_conflicts() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let conversation = ProductConversation::new(
            ConversationId::new("conversation-1").unwrap(),
            default_workspace_project_id(),
            None,
            "First",
        )
        .unwrap();
        let created = store
            .create_entity(ProductEntity::Conversation(conversation))
            .unwrap();
        let mut conversation = match created {
            ProductEntity::Conversation(value) => value,
            _ => unreachable!(),
        };
        let expected = ExpectedRevision::new(conversation.revision.get()).unwrap();
        conversation.title = "Renamed".into();
        let updated = store
            .update_entity(ProductEntity::Conversation(conversation), expected)
            .unwrap();
        assert_eq!(updated.revision().get(), 2);
        assert!(matches!(
            store.update_entity(updated, expected),
            Err(ProductError::Conflict {
                conflict: ConflictKind::StaleRevision,
                ..
            })
        ));
        assert_eq!(
            store
                .list_entities(ProductEntityKind::Conversation)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn concurrent_updates_have_one_winner_for_the_same_revision() {
        let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
        let conversation = ProductConversation::new(
            ConversationId::new("conversation-concurrent").unwrap(),
            default_workspace_project_id(),
            None,
            "First",
        )
        .unwrap();
        store
            .create_entity(ProductEntity::Conversation(conversation.clone()))
            .unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();
        for title in ["Left", "Right"] {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            let mut candidate = conversation.clone();
            candidate.title = title.into();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                store.update_entity(
                    ProductEntity::Conversation(candidate),
                    ExpectedRevision::new(1).unwrap(),
                )
            }));
        }
        barrier.wait();
        let results = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(
                    result,
                    Err(ProductError::Conflict {
                        conflict: ConflictKind::StaleRevision,
                        ..
                    })
                ))
                .count(),
            1
        );
    }

    #[test]
    fn direct_task_pin_archive_and_move_project_methods_work() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let p1 = Project::new(ProjectId::new("p-1").unwrap(), "Proj 1").unwrap();
        let p2 = Project::new(ProjectId::new("p-2").unwrap(), "Proj 2").unwrap();
        store.upsert_project(&p1).unwrap();
        store.upsert_project(&p2).unwrap();

        let task = ProductTask::new(
            TaskId::new("t-direct").unwrap(),
            p1.id.clone(),
            "Direct Task",
        )
        .unwrap();
        store.upsert_task(&task).unwrap();

        let pinned = store.set_task_pinned(&task.id, true).unwrap();
        assert!(pinned.pinned);
        assert!(store.get_task(&task.id).unwrap().pinned);

        let moved = store.move_task_project(&task.id, &p2.id).unwrap();
        assert_eq!(moved.project_id, p2.id);
        assert_eq!(store.get_task(&task.id).unwrap().project_id, p2.id);

        let default_project = store
            .ensure_default_workspace_project(Some("/tmp/default-ws"))
            .unwrap();
        assert_eq!(default_project.id, default_workspace_project_id());
        assert_eq!(
            default_project.workspace_path.as_deref(),
            Some("/tmp/default-ws")
        );
        assert!(matches!(
            store.delete_project(&default_project.id),
            Err(ProductError::InvalidState { .. })
        ));

        store.delete_project(&p2.id).unwrap();
        assert_eq!(
            store.get_task(&task.id).unwrap().project_id,
            default_workspace_project_id()
        );

        let archived = store.set_task_archived(&task.id, true).unwrap();
        assert!(archived.archived);
        assert!(store.get_task(&task.id).unwrap().archived);

        let (bound_task, bound_conv) = task_archive_fixture(&store, "direct-sync");
        store.set_task_archived(&bound_task.id, true).unwrap();
        let ProductEntity::Conversation(archived_conv) = store
            .get_entity(ProductEntityKind::Conversation, bound_conv.id.as_str())
            .expect("bound conversation after archive")
        else {
            panic!("expected conversation entity");
        };
        assert!(archived_conv.archived);
        assert_eq!(archived_conv.status, ProductConversationStatus::Closed);

        store.set_task_archived(&bound_task.id, false).unwrap();
        let ProductEntity::Conversation(restored_conv) = store
            .get_entity(ProductEntityKind::Conversation, bound_conv.id.as_str())
            .expect("bound conversation after restore")
        else {
            panic!("expected conversation entity");
        };
        assert!(!restored_conv.archived);
        assert_eq!(restored_conv.status, ProductConversationStatus::Active);
    }

    #[test]
    fn migrates_null_project_tasks_and_conversations_into_default_workspace() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO tasks(id, project_id, title, revision) VALUES ('legacy-null-task', NULL, 'Legacy Unscoped', 1)",
                    [],
                )
                .map_err(db_err)?;
                conn.execute(
                    r#"INSERT INTO product_entities(kind, id, payload_json, revision)
                       VALUES ('conversation', 'legacy-null-conv', '{"kind":"conversation","value":{"id":"legacy-null-conv","projectId":null,"taskId":"legacy-null-task","title":"Legacy Conv","status":"active","archived":false,"labels":[],"bindingIds":[],"forkedFrom":null,"migratedFrom":null,"legacySource":null,"timelineCursor":0,"createdAt":0,"updatedAt":0,"revision":1}}', 1)"#,
                    [],
                )
                .map_err(db_err)?;
                Ok(())
            })
            .unwrap();

        let default_project = store
            .ensure_default_workspace_project(Some("/tmp/migrated-default-ws"))
            .unwrap();
        assert_eq!(default_project.id, default_workspace_project_id());
        assert_eq!(default_project.name, DEFAULT_WORKSPACE_PROJECT_NAME);

        let migrated_task = store
            .get_task(&TaskId::new("legacy-null-task").unwrap())
            .unwrap();
        assert_eq!(migrated_task.project_id, default_workspace_project_id());
        let migrated_conv = match store
            .get_entity(ProductEntityKind::Conversation, "legacy-null-conv")
            .unwrap()
        {
            ProductEntity::Conversation(c) => c,
            _ => unreachable!(),
        };
        assert_eq!(migrated_conv.project_id, default_workspace_project_id());
    }

    fn home_with_schema_version(version: i64) -> (tempfile::TempDir, LiliaDataPaths) {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        std::fs::create_dir_all(paths.db_dir()).unwrap();
        // Not yet in WAL mode, so that switching the journal mode would also count as a change.
        Connection::open(paths.product_db())
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY NOT NULL);
                 INSERT INTO schema_migrations(version) VALUES ({version});"
            ))
            .unwrap();
        (home, paths)
    }

    #[test]
    fn a_newer_schema_is_refused_without_touching_the_file() {
        let (_home, paths) = home_with_schema_version(PRODUCT_SCHEMA_VERSION + 1);
        let before = std::fs::read(paths.product_db()).unwrap();
        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();

        assert!(SqliteProductStore::open(&writer).is_err());
        assert!(SqliteProductStore::open_read_only(&paths).is_err());
        assert!(matches!(
            ensure_product_schema_supported(&writer),
            Err(DbError::SchemaTooNew { found, .. }) if found == PRODUCT_SCHEMA_VERSION + 1
        ));

        assert_eq!(std::fs::read(paths.product_db()).unwrap(), before);
    }

    /// A home whose program died while changing `rows`, and its `product.db` as last committed.
    /// The unfinished transaction also claims a newer schema.
    fn home_with_interrupted_transaction(
        committed_version: i64,
    ) -> (tempfile::TempDir, LiliaDataPaths, Vec<u8>) {
        let source = tempfile::tempdir().unwrap();
        let source_db = source.path().join("product.db");
        let conn = Connection::open(&source_db).unwrap();
        conn.execute_batch(MIGRATION_V1).unwrap();
        SqliteProductStore::migrate(&conn).unwrap();
        // The small cache makes SQLite write changed pages before the commit.
        conn.execute_batch(
            "PRAGMA journal_mode = DELETE;
             PRAGMA cache_size = 5;
             CREATE TABLE rows (id INTEGER PRIMARY KEY, value INTEGER, filler TEXT);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 4000)
             INSERT INTO rows SELECT i, 1, hex(zeroblob(50)) FROM n;",
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (?1, 0)",
            [committed_version],
        )
        .unwrap();
        let committed = std::fs::read(&source_db).unwrap();
        conn.execute_batch(
            "BEGIN;
             INSERT INTO schema_migrations(version, applied_at) VALUES (100000, 0);
             UPDATE rows SET value = 2;
             DELETE FROM rows WHERE id % 7 = 0;",
        )
        .unwrap();

        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        std::fs::create_dir_all(paths.db_dir()).unwrap();
        std::fs::copy(&source_db, paths.product_db()).unwrap();
        std::fs::copy(
            source.path().join("product.db-journal"),
            paths.db_dir().join("product.db-journal"),
        )
        .unwrap();
        assert_ne!(std::fs::read(paths.product_db()).unwrap(), committed);
        (home, paths, committed)
    }

    #[test]
    fn an_interrupted_transaction_is_rolled_back_by_the_writer_and_never_read_as_is() {
        let (_home, paths, _) = home_with_interrupted_transaction(PRODUCT_SCHEMA_VERSION);
        let interrupted = std::fs::read(paths.product_db()).unwrap();

        assert!(matches!(
            SqliteProductStore::open_read_only(&paths),
            Err(DbError::UnfinishedWrite { .. })
        ));
        assert_eq!(std::fs::read(paths.product_db()).unwrap(), interrupted);

        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
        let store = SqliteProductStore::open(&writer).unwrap();
        let reader = SqliteProductStore::open_read_only(&paths).unwrap();
        for db in [store.db(), reader.db()] {
            let rows: (i64, i64) = db
                .lock()
                .query_row("SELECT COUNT(*), SUM(value) FROM rows", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .unwrap();
            assert_eq!(rows, (4000, 4000));
        }
    }

    #[test]
    fn a_newer_schema_with_an_interrupted_transaction_only_gets_rolled_back() {
        let (_home, paths, committed) =
            home_with_interrupted_transaction(PRODUCT_SCHEMA_VERSION + 1);
        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();

        assert!(matches!(
            SqliteProductStore::open(&writer),
            Err(DbError::SchemaTooNew { found, .. }) if found == PRODUCT_SCHEMA_VERSION + 1
        ));

        // The journal mode is part of the file, so this also covers the switch to WAL.
        assert_eq!(std::fs::read(paths.product_db()).unwrap(), committed);
    }

    #[test]
    fn read_only_open_does_not_migrate_an_older_schema() {
        let (_home, paths) = home_with_schema_version(1);
        let before = std::fs::read(paths.product_db()).unwrap();

        assert!(SqliteProductStore::open_read_only(&paths).is_err());

        assert_eq!(std::fs::read(paths.product_db()).unwrap(), before);
    }

    #[test]
    fn read_only_store_sees_the_writers_data_and_cannot_change_it() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        assert!(SqliteProductStore::open_read_only(&paths).is_err());
        assert!(!paths.product_db().exists());

        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
        let store = SqliteProductStore::open(&writer).unwrap();
        let reader = SqliteProductStore::open_read_only(&paths).unwrap();
        let project = Project::new(ProjectId::new("shared").unwrap(), "Shared").unwrap();
        store.upsert_project(&project).unwrap();

        assert_eq!(reader.list_projects().unwrap(), vec![project.clone()]);
        assert!(reader.upsert_project(&project).is_err());
    }
}
