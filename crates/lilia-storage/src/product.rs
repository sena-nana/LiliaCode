//! Product domain SQLite repositories (#56) — Project / Task / Workflow. Conversations are in
//! [`crate::conversation`].
//!
//! Separate from Agent Runtime and the unsupported legacy UI cache (`lilia.db`).

use std::cmp::Ordering;
use std::path::Path;
use std::sync::Mutex;

use crate::product_schema::{
    self, PRODUCT_SCHEMA_VERSION, ensure_product_schema_supported, read_schema_version,
};
use crate::repository::{ProductRepository, ensure_expected_revision};
use lilia_contracts::{
    AgentSessionBinding, AssignmentId, BindingId, ConflictKind, ConversationId,
    ConversationWorkspace, DEFAULT_WORKSPACE_PROJECT_NAME, ExpectedRevision, MemoryId, MilestoneId,
    ProductConversation, ProductEntity, ProductEntityKind, ProductError, ProductMilestone,
    ProductResult, ProductRevision, ProductTask, ProductTaskPriority, ProductTaskStatus,
    ProductWorkflow, Project, ProjectArchiveState, ProjectAssetId, ProjectId, TaskId, WorkflowId,
    default_workspace_project_id, is_default_workspace_project_id,
};

use crate::{Db, DbError, HomeWriter, LiliaDataPaths, ProductTx, open_owned_for_reading};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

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

    /// Upgrades the product database of the home `writer` owns if an older LiliaCode wrote it.
    pub fn upgrade_existing(writer: &HomeWriter) -> Result<(), DbError> {
        let path = writer.paths().product_db();
        if path.exists()
            && read_schema_version(&open_owned_for_reading(&path, writer)?)?
                < PRODUCT_SCHEMA_VERSION
        {
            Self::open(writer)?;
        }
        Ok(())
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
    /// the tables it refers to already present.
    pub(crate) fn from_db(conn: Db) -> Result<Self, DbError> {
        {
            let guard = conn.lock();
            Self::configure(&guard)
                .map_err(|error| DbError::storage("prepare product database", error))?;
            product_schema::upgrade(&guard, conn.path())?;
        }
        Ok(Self {
            conn,
            mutation_lock: Mutex::new(()),
        })
    }

    /// Whether plugins of this home only run once the user allowed them. Older versions ran all of
    /// them, and a home they left does not say so yet.
    pub fn plugin_consent_is_required(&self) -> Result<bool, DbError> {
        product_schema::plugin_consent_is_required(&self.conn.lock())
            .map_err(|error| DbError::storage("read whether plugins need consent", error))
    }

    pub fn require_plugin_consent(&self) -> Result<(), DbError> {
        product_schema::require_plugin_consent(&self.conn.lock())
            .map_err(|error| DbError::storage("require consent for plugins", error))
    }

    pub fn db(&self) -> Db {
        self.conn.clone()
    }

    pub fn path(&self) -> Option<&Path> {
        self.conn.path()
    }

    fn configure(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;\
             PRAGMA journal_mode = WAL;\
             PRAGMA synchronous = NORMAL;\
             PRAGMA busy_timeout = 5000;",
        )
    }

    pub(crate) fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> ProductResult<T>,
    ) -> ProductResult<T> {
        f(&self.conn.lock())
    }

    pub(crate) fn lock_mutation(&self) -> ProductResult<std::sync::MutexGuard<'_, ()>> {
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
            conn.execute(
                r#"INSERT INTO projects(
                     id, name, workspace_path, pinned, sort_order, archive,
                     git_workspace_json, settings_json, revision
                   )
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                   ON CONFLICT(id) DO UPDATE SET
                     name=excluded.name,
                     workspace_path=excluded.workspace_path,
                     pinned=excluded.pinned,
                     sort_order=excluded.sort_order,
                     archive=excluded.archive,
                     git_workspace_json=excluded.git_workspace_json,
                     settings_json=excluded.settings_json,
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
                          git_workspace_json, settings_json, revision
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
                              git_workspace_json, settings_json, revision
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

    pub fn get_task(&self, id: &TaskId) -> ProductResult<ProductTask> {
        self.with_conn(|conn| {
            let mut task = conn
                .query_row(
                    &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"),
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
                .prepare(&format!(
                    "SELECT {TASK_COLUMNS} FROM tasks ORDER BY sort_order ASC, id ASC"
                ))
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

    /// Deletes a project. Its tasks, milestones, conversations, workflows, assets and memories move
    /// to the default workspace. The assets and memories are switched off there: they were not
    /// meant for its conversations.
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
            for table in ["tasks", "conversations"] {
                transaction
                    .execute(
                        &format!(
                            "UPDATE {table} SET project_id = ?1, revision = revision + 1
                             WHERE project_id = ?2"
                        ),
                        params![default_project.id.as_str(), project_id.as_str()],
                    )
                    .map_err(db_err)?;
            }
            move_milestones_on(&transaction, project_id, &default_project.id)?;
            let tx = ProductTx { conn: &transaction };
            tx.move_workflows(project_id, &default_project.id)?;
            tx.move_assets(project_id, &default_project.id)?;
            tx.move_memories(project_id, &default_project.id)?;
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
    fn create_workflow(&self, workflow: ProductWorkflow) -> ProductResult<ProductWorkflow> {
        let entity = ProductEntity::Workflow(workflow.clone());
        self.with_conn(|conn| insert_entity_on(conn, &entity))?;
        Ok(workflow)
    }

    fn update_workflow(
        &self,
        mut workflow: ProductWorkflow,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductWorkflow> {
        workflow.revision = ProductRevision::new(expected.get())?.next();
        let entity = ProductEntity::Workflow(workflow.clone());
        self.with_conn(|conn| update_entity_on(conn, &entity, expected))?;
        Ok(workflow)
    }

    fn get_entity(&self, kind: ProductEntityKind, id: &str) -> ProductResult<ProductEntity> {
        match kind {
            ProductEntityKind::Project => ProjectId::new(id)
                .and_then(|id| self.get_project(&id))
                .map(ProductEntity::Project),
            ProductEntityKind::Task => TaskId::new(id)
                .and_then(|id| self.get_task(&id))
                .map(ProductEntity::Task),
            ProductEntityKind::Conversation => ConversationId::new(id)
                .and_then(|id| self.get_conversation(&id))
                .map(ProductEntity::Conversation),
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
            ProductEntityKind::ProjectAsset => ProjectAssetId::new(id)
                .and_then(|id| self.get_asset(&id))
                .map(ProductEntity::ProjectAsset),
            ProductEntityKind::Memory => MemoryId::new(id)
                .and_then(|id| self.get_memory(&id))
                .map(ProductEntity::Memory),
            _ => self.with_conn(|conn| {
                entity_on(conn, kind, id)?.ok_or_else(|| ProductError::NotFound {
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
            ProductEntityKind::Conversation => self.list_conversations().map(|values| {
                values
                    .into_iter()
                    .map(ProductEntity::Conversation)
                    .collect()
            }),
            ProductEntityKind::Binding => self
                .list_all_bindings()
                .map(|values| values.into_iter().map(ProductEntity::Binding).collect()),
            ProductEntityKind::ProjectAsset => self.list_assets().map(|values| {
                values
                    .into_iter()
                    .map(ProductEntity::ProjectAsset)
                    .collect()
            }),
            ProductEntityKind::Memory => self
                .list_memories()
                .map(|values| values.into_iter().map(ProductEntity::Memory).collect()),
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

    fn list_tasks(&self) -> ProductResult<Vec<ProductTask>> {
        SqliteProductStore::list_tasks(self)
    }

    fn create_conversation(
        &self,
        conversation: ProductConversation,
    ) -> ProductResult<ProductConversation> {
        SqliteProductStore::create_conversation(self, conversation)
    }

    fn get_conversation(&self, id: &ConversationId) -> ProductResult<ProductConversation> {
        SqliteProductStore::get_conversation(self, id)
    }

    fn list_conversations(&self) -> ProductResult<Vec<ProductConversation>> {
        SqliteProductStore::list_conversations(self)
    }

    fn update_conversation(
        &self,
        conversation: ProductConversation,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductConversation> {
        SqliteProductStore::update_conversation(self, conversation, expected)
    }

    fn rename_conversation(
        &self,
        id: &ConversationId,
        title: &str,
    ) -> ProductResult<ProductConversation> {
        SqliteProductStore::rename_conversation(self, id, title)
    }

    fn set_conversation_workspace(
        &self,
        id: &ConversationId,
        workspace: ConversationWorkspace,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductConversation> {
        SqliteProductStore::set_conversation_workspace(self, id, workspace, expected)
    }

    fn touch_conversation(&self, id: &ConversationId, at_ms: i64) -> ProductResult<()> {
        SqliteProductStore::touch_conversation(self, id, at_ms)
    }

    fn set_failure_seen(&self, id: &ConversationId, seen: bool) -> ProductResult<bool> {
        SqliteProductStore::set_failure_seen(self, id, seen)
    }

    fn follow_workflow_turn(
        &self,
        id: &ConversationId,
        turn_id: &str,
        next: &str,
    ) -> ProductResult<()> {
        SqliteProductStore::follow_workflow_turn(self, id, turn_id, next)
    }

    fn delete_conversation(&self, id: &ConversationId) -> ProductResult<()> {
        SqliteProductStore::delete_conversation(self, id)
    }

    fn record_binding(&self, binding: AgentSessionBinding) -> ProductResult<AgentSessionBinding> {
        SqliteProductStore::record_binding(self, binding)
    }

    fn replace_binding_for_conversation(
        &self,
        binding: AgentSessionBinding,
    ) -> ProductResult<AgentSessionBinding> {
        SqliteProductStore::replace_binding_for_conversation(self, binding)
    }

    fn list_bindings_for_conversation(
        &self,
        id: &ConversationId,
    ) -> ProductResult<Vec<AgentSessionBinding>> {
        SqliteProductStore::list_bindings_for_conversation(self, id)
    }

    fn find_conversation_by_session(
        &self,
        session_id: &str,
    ) -> ProductResult<Option<ConversationId>> {
        SqliteProductStore::find_conversation_by_session(self, session_id)
    }

    fn list_legacy_messages_for_conversation(
        &self,
        id: &ConversationId,
    ) -> ProductResult<Vec<crate::LegacyImportedMessage>> {
        crate::legacy_import::list_legacy_messages_for_conversation_on_db(&self.conn, id.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacySessionProvenance {
    pub id: String,
    /// The conversation the legacy session was imported into.
    pub task_id: String,
    pub legacy_backend: String,
    pub legacy_session_id: String,
    pub disposition: String,
    pub compat_until: Option<String>,
    pub notes: Option<String>,
}

fn insert_project_on(conn: &Connection, project: &Project) -> ProductResult<()> {
    conn.execute(
        r#"INSERT INTO projects(
             id, name, workspace_path, pinned, sort_order, archive,
             git_workspace_json, settings_json, revision
           ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
        params![
            project.id.as_str(),
            project.name,
            project.workspace_path,
            if project.pinned { 1 } else { 0 },
            project.sort_order,
            archive_to_str(project.archive),
            encode_json(&project.git_workspace)?,
            encode_json(&project.settings)?,
            project.revision.get() as i64,
        ],
    )
    .map_err(db_err)?;
    Ok(())
}

pub(crate) fn insert_entity_on(conn: &Connection, entity: &ProductEntity) -> ProductResult<()> {
    let payload_json = encode_json(entity)?;
    match conn.execute(
        r#"INSERT INTO product_entities(kind, id, payload_json, revision)
           VALUES (?1, ?2, ?3, ?4)"#,
        params![
            entity.kind().as_str(),
            entity.id(),
            payload_json,
            entity.revision().get() as i64,
        ],
    ) {
        Ok(_) => Ok(()),
        Err(err) if is_constraint_violation(&err) => Err(ProductError::Conflict {
            conflict: ConflictKind::DuplicateIdempotency,
            message: format!(
                "{} `{}` already exists",
                entity.kind().as_str(),
                entity.id()
            ),
        }),
        Err(err) => Err(db_err(err)),
    }
}

pub(crate) fn update_entity_on(
    conn: &Connection,
    entity: &ProductEntity,
    expected: ExpectedRevision,
) -> ProductResult<()> {
    let payload_json = encode_json(entity)?;
    let key = params![entity.kind().as_str(), entity.id()];
    let current = conn
        .query_row(
            "SELECT revision FROM product_entities WHERE kind = ?1 AND id = ?2",
            key,
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| ProductError::NotFound {
            entity: entity.kind().as_str().into(),
            id: entity.id().into(),
        })?;
    ensure_expected_revision(expected, ProductRevision::new(current as u64)?)?;
    conn.execute(
        r#"UPDATE product_entities SET payload_json = ?3, revision = ?4
           WHERE kind = ?1 AND id = ?2"#,
        params![
            entity.kind().as_str(),
            entity.id(),
            payload_json,
            entity.revision().get() as i64,
        ],
    )
    .map_err(db_err)?;
    Ok(())
}

/// A field of a stored milestone. `NULL` if the row is no JSON.
macro_rules! milestone_field {
    ($name:literal) => {
        concat!(
            "CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.value.",
            $name,
            "') END"
        )
    };
}
pub(crate) use milestone_field;

/// The milestones of a project in their order, without those that cannot be read.
pub(crate) fn milestones_on(
    conn: &Connection,
    project_id: &ProjectId,
) -> ProductResult<Vec<ProductMilestone>> {
    let rows = conn
        .prepare(concat!(
            "SELECT payload_json FROM product_entities WHERE kind = 'milestone' AND ",
            milestone_field!("projectId"),
            " = ?1"
        ))
        .and_then(|mut statement| {
            statement
                .query_map([project_id.as_str()], |row| {
                    Ok(decode_json(&row.get::<_, String>(0)?).ok())
                })?
                .collect::<rusqlite::Result<Vec<Option<ProductEntity>>>>()
        })
        .map_err(db_err)?;
    let mut milestones: Vec<ProductMilestone> = rows
        .into_iter()
        .filter_map(|entity| match entity {
            Some(ProductEntity::Milestone(milestone)) => Some(milestone),
            _ => None,
        })
        .collect();
    milestones.sort_by(|a, b| (a.sort_order, &a.id).cmp(&(b.sort_order, &b.id)));
    Ok(milestones)
}

/// Puts the milestones of `from` behind those of `to`, in their order. One that cannot be read
/// moves as well.
fn move_milestones_on(conn: &Connection, from: &ProjectId, to: &ProjectId) -> ProductResult<()> {
    conn.execute(
        concat!(
            "WITH milestones AS (
               SELECT id, ",
            milestone_field!("projectId"),
            " AS project_id, CAST(",
            milestone_field!("sortOrder"),
            " AS INTEGER) AS place
               FROM product_entities WHERE kind = 'milestone'
             ), moved AS (
               SELECT id, ROW_NUMBER() OVER (ORDER BY place, id)
                 + (SELECT COALESCE(MAX(place), -1) FROM milestones WHERE project_id = ?2) AS place
               FROM milestones WHERE project_id = ?1
             )
             UPDATE product_entities SET
               revision = product_entities.revision + 1,
               payload_json = json_set(
                 payload_json,
                 '$.value.projectId', ?2,
                 '$.value.sortOrder', moved.place,
                 '$.value.revision', product_entities.revision + 1
               )
             FROM moved WHERE kind = 'milestone' AND product_entities.id = moved.id"
        ),
        [from.as_str(), to.as_str()],
    )
    .map_err(db_err)?;
    Ok(())
}

pub(crate) fn db_err(err: rusqlite::Error) -> ProductError {
    ProductError::Unavailable {
        message: format!("sqlite product: {err}"),
    }
}

pub(crate) fn is_constraint_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(code, _)
            if code.code == rusqlite::ErrorCode::ConstraintViolation
    )
}

pub(crate) fn entity_on(
    conn: &Connection,
    kind: ProductEntityKind,
    id: &str,
) -> ProductResult<Option<ProductEntity>> {
    conn.query_row(
        "SELECT payload_json FROM product_entities WHERE kind = ?1 AND id = ?2",
        params![kind.as_str(), id],
        |row| decode_json(&row.get::<_, String>(0)?),
    )
    .optional()
    .map_err(db_err)
}

pub(crate) fn invalid_id(err: impl std::fmt::Display) -> rusqlite::Error {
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

fn status_from_str(value: &str) -> ProductTaskStatus {
    match value {
        "in_progress" => ProductTaskStatus::InProgress,
        "blocked" => ProductTaskStatus::Blocked,
        "done" => ProductTaskStatus::Done,
        "cancelled" => ProductTaskStatus::Cancelled,
        _ => ProductTaskStatus::Todo,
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
                conn.execute(
                    "UPDATE projects SET archive = ?2, workspace_path = ?3, revision = ?4
                     WHERE id = ?1",
                    params![
                        existing.id.as_str(),
                        archive_to_str(existing.archive),
                        existing.workspace_path,
                        existing.revision.get() as i64,
                    ],
                )
                .map_err(db_err)?;
            }
            existing
        }
        None => {
            let mut project = Project::new(default_id.clone(), DEFAULT_WORKSPACE_PROJECT_NAME)?;
            project.workspace_path = normalized_ws;
            insert_project_on(conn, &project)?;
            project
        }
    };

    Ok(project)
}

pub(crate) fn load_project_on(conn: &Connection, id: &ProjectId) -> ProductResult<Option<Project>> {
    conn.query_row(
        r#"SELECT id, name, workspace_path, pinned, sort_order, archive,
                  git_workspace_json, settings_json, revision
           FROM projects WHERE id = ?1"#,
        params![id.as_str()],
        map_project_row,
    )
    .optional()
    .map_err(db_err)
}

fn map_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let archive: String = row.get(5)?;
    let git_workspace_json: Option<String> = row.get(6)?;
    let settings_json: String = row.get(7)?;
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
        revision: ProductRevision::new(row.get::<_, i64>(8)? as u64).map_err(invalid_id)?,
    })
}

pub(crate) const TASK_COLUMNS: &str = "id, project_id, title, description, status, priority, \
     assignment_id, completion_criteria_json, milestone_id, workflow_id, agent_profile_id, \
     blocked_reason, sort_order, archived, tags_json, created_at, updated_at, revision, \
     remind_when_ready, ready_notice, principle_ids_json";

pub(crate) fn map_task_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProductTask> {
    let status: String = row.get(4)?;
    let priority: String = row.get(5)?;
    let assignment_id: Option<String> = row.get(6)?;
    let completion_criteria_json: String = row.get(7)?;
    let milestone_id: Option<String> = row.get(8)?;
    let workflow_id: Option<String> = row.get(9)?;
    let tags_json: String = row.get(14)?;
    let principle_ids_json: String = row.get(20)?;
    Ok(ProductTask {
        id: TaskId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        project_id: ProjectId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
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
        remind_when_ready: row.get(18)?,
        ready_notice: row.get(19)?,
        sort_order: row.get(12)?,
        archived: row.get::<_, i64>(13)? != 0,
        tags: decode_json(&tags_json)?,
        principle_ids: decode_json(&principle_ids_json)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
        revision: ProductRevision::new(row.get::<_, i64>(17)? as u64).map_err(invalid_id)?,
    })
}

pub(crate) fn load_deps(conn: &Connection, task_id: &str) -> ProductResult<Vec<TaskId>> {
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

pub(crate) fn encode_json(value: &impl Serialize) -> ProductResult<String> {
    serde_json::to_string(value).map_err(|err| ProductError::Unavailable {
        message: format!("encode product data: {err}"),
    })
}

pub(crate) fn decode_json<T: DeserializeOwned>(value: &str) -> rusqlite::Result<T> {
    serde_json::from_str(value).map_err(invalid_id)
}

pub(crate) fn current_unix_ms_i64() -> i64 {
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
    use lilia_contracts::{AgentSessionRef, ConversationWorktree, GitWorkspaceRef};

    fn conversation(store: &SqliteProductStore, id: &str) -> ProductConversation {
        let project = store.ensure_default_workspace_project(None).unwrap();
        store
            .create_conversation(
                ProductConversation::new(ConversationId::new(id).unwrap(), project.id, id).unwrap(),
            )
            .unwrap()
    }

    fn binding(conversation: &ProductConversation, id: &str) -> AgentSessionBinding {
        AgentSessionBinding {
            binding_id: BindingId::new(format!("binding-{id}")).unwrap(),
            conversation_id: conversation.id.clone(),
            agent_session: AgentSessionRef::new(format!("session-{id}")).unwrap(),
            profile_id: Some("native-coding".into()),
            revision: ProductRevision::INITIAL,
        }
    }

    #[test]
    fn replacing_a_binding_keeps_other_conversations_bound() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let (a, b) = (conversation(&store, "a"), conversation(&store, "b"));
        store.record_binding(binding(&a, "parent")).unwrap();
        store.record_binding(binding(&b, "other")).unwrap();
        assert!(matches!(
            store.record_binding(binding(&a, "other")),
            Err(ProductError::Conflict {
                conflict: ConflictKind::DuplicateBinding,
                ..
            })
        ));

        let forked = binding(&a, "forked");
        store
            .replace_binding_for_conversation(forked.clone())
            .unwrap();
        // The new binding cannot be stored, so the old one has to stay.
        assert!(
            store
                .replace_binding_for_conversation(binding(&a, "other"))
                .is_err()
        );

        assert_eq!(
            store.list_bindings_for_conversation(&a.id).unwrap(),
            [forked]
        );
        assert_eq!(
            store.find_conversation_by_session("session-other").unwrap(),
            Some(b.id.clone())
        );
        store.delete_conversation(&b.id).unwrap();
        assert_eq!(
            store.find_conversation_by_session("session-other").unwrap(),
            None
        );
    }

    #[test]
    fn projects_and_conversations_keep_every_field() {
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
        store.upsert_project(&project).unwrap();
        insert_task(&store, "task-1", "p1");
        let stored = ProductConversation {
            id: ConversationId::new("c1").unwrap(),
            project_id: project.id.clone(),
            task_id: None,
            title: "hello".into(),
            pinned: true,
            sort_order: 4,
            archived: true,
            labels: vec!["product-core".into()],
            forked_from: Some(ConversationId::new("c0").unwrap()),
            workspace: ConversationWorkspace::Worktree(ConversationWorktree {
                path: "/tmp/wt".into(),
                directory: "/tmp/wt".into(),
                project_directory: "/project".into(),
                branch: "topic".into(),
                base_branch: "main".into(),
                base_commit: "abc".into(),
            }),
            interrupted_at: Some(42),
            workflow_run_id: Some(lilia_contracts::WorkflowRunId::new("run-1").unwrap()),
            legacy_source: Some("codex".into()),
            created_at: 1,
            updated_at: 2,
            revision: ProductRevision::INITIAL,
        };
        let linked = ProductConversation {
            task_id: Some(TaskId::new("task-1").unwrap()),
            ..stored.clone()
        };
        assert!(store.create_conversation(linked.clone()).is_err());
        store.create_conversation(stored).unwrap();
        link(&store, "c1", "task-1");
        let stored = linked;

        assert_eq!(store.get_project(&project.id).unwrap(), project);
        assert_eq!(store.get_conversation(&stored.id).unwrap(), stored);

        let updated = ProductConversation {
            title: "again".into(),
            workspace: ConversationWorkspace::ProjectDirectory,
            ..stored.clone()
        };
        let updated = store
            .update_conversation(updated, stored.revision.into())
            .unwrap();
        assert_eq!(updated.revision.get(), 2);
        assert_eq!(store.list_conversations().unwrap(), [updated]);
    }

    #[test]
    fn the_workspace_changes_only_from_the_expected_revision_and_never_falls_back() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let (moved, other) = (conversation(&store, "moved"), conversation(&store, "other"));
        let worktree = ConversationWorkspace::Worktree(ConversationWorktree {
            path: "/tmp/wt".into(),
            directory: "/tmp/wt".into(),
            project_directory: "/project".into(),
            branch: "topic".into(),
            base_branch: "main".into(),
            base_commit: "abc".into(),
        });
        let first = ExpectedRevision::from(moved.revision);

        let changed = store
            .set_conversation_workspace(&moved.id, worktree.clone(), first)
            .unwrap();
        assert_eq!((changed.workspace, changed.revision.get()), (worktree, 2));
        assert!(matches!(
            store.set_conversation_workspace(
                &moved.id,
                ConversationWorkspace::ProjectDirectory,
                first
            ),
            Err(ProductError::Conflict {
                conflict: ConflictKind::StaleRevision,
                ..
            })
        ));

        let unknown = r#"{"kind":"elsewhere","host":"build"}"#;
        store
            .db()
            .lock()
            .execute(
                "UPDATE conversations SET workspace_json = ?1, labels_json = 'broken'
                 WHERE id = 'moved'",
                [unknown],
            )
            .unwrap();
        let unreadable = store.get_conversation(&moved.id).unwrap();
        assert_eq!(unreadable.workspace, ConversationWorkspace::Unreadable);
        assert!(unreadable.labels.is_empty());
        store.set_conversation_pinned(&moved.id, true).unwrap();
        store
            .move_conversation(&moved.id, &other.project_id)
            .unwrap();
        let renamed = ProductConversation {
            title: "Renamed".into(),
            workspace: ConversationWorkspace::ProjectDirectory,
            ..store.get_conversation(&moved.id).unwrap()
        };
        let revision = renamed.revision.into();
        let renamed = store.update_conversation(renamed, revision).unwrap();
        assert_eq!(renamed.workspace, ConversationWorkspace::Unreadable);
        assert_eq!(
            store.list_conversations().unwrap(),
            [renamed, other.clone()]
        );
        let stored: String = store
            .db()
            .lock()
            .query_row(
                "SELECT workspace_json FROM conversations WHERE id = 'moved'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, unknown);
        assert!(
            store
                .set_conversation_workspace(
                    &other.id,
                    ConversationWorkspace::Unreadable,
                    other.revision.into()
                )
                .is_err()
        );
    }

    #[test]
    fn a_row_that_cannot_be_read_is_reported_and_does_not_hide_the_others() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let readable = conversation(&store, "readable");
        conversation(&store, "broken");
        store
            .db()
            .lock()
            .execute(
                "UPDATE conversations SET revision = 0 WHERE id = 'broken'",
                [],
            )
            .unwrap();

        assert_eq!(store.list_conversations().unwrap(), [readable]);
        let unreadable = store.list_unreadable_conversations().unwrap();
        assert_eq!(unreadable.len(), 1);
        assert_eq!(unreadable[0].id, "broken");
        assert_eq!(store.conversation_ids().unwrap(), ["broken", "readable"]);
    }

    #[test]
    fn workflows_are_saved_only_from_the_expected_revision() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let workflow = ProductWorkflow::new(WorkflowId::new("w1").unwrap(), "First").unwrap();
        store.create_workflow(workflow.clone()).unwrap();
        assert!(matches!(
            store.create_workflow(workflow.clone()),
            Err(ProductError::Conflict {
                conflict: ConflictKind::DuplicateIdempotency,
                ..
            })
        ));
        let first = ExpectedRevision::from(workflow.revision);
        let renamed = ProductWorkflow {
            name: "Renamed".into(),
            ..workflow
        };

        let saved = store.update_workflow(renamed, first).unwrap();

        assert_eq!(saved.revision.get(), 2);
        assert!(matches!(
            store.update_workflow(saved.clone(), first),
            Err(ProductError::Conflict {
                conflict: ConflictKind::StaleRevision,
                ..
            })
        ));
        assert_eq!(
            store.list_entities(ProductEntityKind::Workflow).unwrap(),
            [ProductEntity::Workflow(saved)]
        );
    }

    #[test]
    fn concurrent_updates_have_one_winner_for_the_same_revision() {
        let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
        let conversation = conversation(&store, "conversation-concurrent");
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();
        for title in ["Left", "Right"] {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            let mut candidate = conversation.clone();
            candidate.title = title.into();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                store.update_conversation(candidate, ExpectedRevision::new(1).unwrap())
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

    fn insert_task(store: &SqliteProductStore, id: &str, project: &str) {
        store
            .db()
            .lock()
            .execute(
                r#"INSERT INTO tasks(id, project_id, title, completion_criteria_json)
                   VALUES (?1, ?2, 'A task', '[{"id":"c1","text":"Done when"}]')"#,
                params![id, project],
            )
            .unwrap();
    }

    fn link(store: &SqliteProductStore, conversation: &str, task: &str) {
        store
            .db()
            .lock()
            .execute(
                "UPDATE conversations SET task_id = ?2 WHERE id = ?1",
                params![conversation, task],
            )
            .unwrap();
    }

    #[test]
    fn a_linked_conversation_stays_with_its_task() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        for id in ["p-1", "p-2"] {
            let project = Project::new(ProjectId::new(id).unwrap(), id).unwrap();
            store.upsert_project(&project).unwrap();
        }
        let [first, second] = ["p-1", "p-2"].map(|id| ProjectId::new(id).unwrap());
        let id = conversation(&store, "chat").id;
        store.move_conversation(&id, &first).unwrap();
        insert_task(&store, "task-1", "p-1");
        link(&store, "chat", "task-1");
        let linked = store.get_conversation(&id).unwrap();

        assert!(matches!(
            store.move_conversation(&id, &second),
            Err(ProductError::InvalidState { .. })
        ));
        assert_eq!(store.move_conversation(&id, &first).unwrap(), linked);
        let elsewhere = ProductConversation {
            project_id: second,
            task_id: None,
            title: "Renamed".into(),
            ..linked.clone()
        };
        let updated = store
            .update_conversation(elsewhere, linked.revision.into())
            .unwrap();
        assert_eq!(
            updated,
            ProductConversation {
                title: "Renamed".into(),
                revision: linked.revision.next(),
                ..linked
            }
        );

        store.delete_project(&first).unwrap();
        let moved = store.get_conversation(&id).unwrap();
        let task = store.get_task(&TaskId::new("task-1").unwrap()).unwrap();
        assert_eq!(moved.project_id, task.project_id);
        assert_eq!(moved.task_id, Some(task.id));
    }

    #[test]
    fn conversations_can_be_pinned_archived_and_moved() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let mut project = Project::new(ProjectId::new("p-2").unwrap(), "Proj 2").unwrap();
        store.upsert_project(&project).unwrap();
        let id = conversation(&store, "direct").id;

        assert!(store.set_conversation_pinned(&id, true).unwrap().pinned);
        let same = store.set_conversation_pinned(&id, true).unwrap();
        assert_eq!(same.revision.get(), 2);
        let moved = store.move_conversation(&id, &project.id).unwrap();
        assert_eq!(moved.project_id, project.id);
        let archived = store.set_conversation_archived(&id, true).unwrap();
        assert!(archived.archived);
        assert_eq!(store.get_conversation(&id).unwrap(), archived);
        assert_eq!(archived.revision.get(), 4);

        store
            .touch_conversation(&id, archived.updated_at + 5)
            .unwrap();
        store.touch_conversation(&id, 1).unwrap();
        let touched = store.get_conversation(&id).unwrap();
        assert_eq!(touched.updated_at, archived.updated_at + 5);
        assert_eq!(touched.revision, archived.revision);

        project.archive = ProjectArchiveState::Archived;
        store.upsert_project(&project).unwrap();
        let other = conversation(&store, "other").id;
        assert!(matches!(
            store.move_conversation(&other, &project.id),
            Err(ProductError::InvalidState { .. })
        ));
    }

    #[test]
    fn deleting_a_project_moves_its_tasks_and_conversations_to_the_default_workspace() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let project = Project::new(ProjectId::new("p-1").unwrap(), "Proj 1").unwrap();
        store.upsert_project(&project).unwrap();
        let id = conversation(&store, "moved").id;
        let before = store.move_conversation(&id, &project.id).unwrap().revision;
        insert_task(&store, "task-1", "p-1");
        let default_project = store
            .ensure_default_workspace_project(Some("/tmp/default-ws"))
            .unwrap();
        assert_eq!(
            default_project.workspace_path.as_deref(),
            Some("/tmp/default-ws")
        );
        assert!(matches!(
            store.delete_project(&default_project.id),
            Err(ProductError::InvalidState { .. })
        ));

        store.delete_project(&project.id).unwrap();

        assert_eq!(
            store.list_projects().unwrap(),
            std::slice::from_ref(&default_project)
        );
        let moved = store.get_conversation(&id).unwrap();
        assert_eq!(moved.project_id, default_project.id);
        assert_eq!(moved.revision, before.next());
        let task = store.get_task(&TaskId::new("task-1").unwrap()).unwrap();
        assert_eq!(task.project_id, default_project.id);
        assert_eq!(task.revision.get(), 2);
        assert_eq!(task.status, ProductTaskStatus::Todo);
        assert_eq!(task.completion_criteria[0].text, "Done when");
        assert_eq!(store.list_tasks().unwrap(), [task]);
    }

    #[test]
    fn deleting_a_task_keeps_its_conversation() {
        let store = SqliteProductStore::open_in_memory().unwrap();
        let working = conversation(&store, "working");
        insert_task(&store, "task-1", working.project_id.as_str());
        link(&store, "working", "task-1");
        let working = store.get_conversation(&working.id).unwrap();
        assert!(working.task_id.is_some());

        store
            .db()
            .lock()
            .execute("DELETE FROM tasks WHERE id = 'task-1'", [])
            .unwrap();

        assert_eq!(
            store.get_conversation(&working.id).unwrap(),
            ProductConversation {
                task_id: None,
                ..working
            }
        );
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
        product_schema::upgrade(&conn, None).unwrap();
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
