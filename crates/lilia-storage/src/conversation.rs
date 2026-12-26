//! Conversations in `product.db` and the Agent sessions they are bound to.

use std::collections::HashSet;

use lilia_contracts::{
    AgentSessionBinding, AgentSessionRef, BindingId, ConflictKind, ConversationId,
    ConversationWorkspace, ExpectedRevision, ProductConversation, ProductError, ProductResult,
    ProductRevision, ProjectArchiveState, ProjectId, TaskId, WorkflowRunId,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::product::{
    current_unix_ms_i64, db_err, encode_json, invalid_id, is_constraint_violation, load_project_on,
};
use crate::{SqliteProductStore, ensure_expected_revision};

const COLUMNS: &str = "id, project_id, task_id, title, pinned, sort_order, archived, labels_json, \
     forked_from, workspace_json, interrupted_at, legacy_source, created_at, updated_at, revision, \
     workflow_run_id";
const BINDING_COLUMNS: &str = "binding_id, conversation_id, agent_session, profile_id, revision";

/// A stored conversation that cannot be read at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableConversation {
    pub id: String,
    pub error: String,
}

impl SqliteProductStore {
    /// The conversation has no task yet: only the commands of `lilia-product` link one.
    pub fn create_conversation(
        &self,
        conversation: ProductConversation,
    ) -> ProductResult<ProductConversation> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let exists = exists_on(conn, &conversation.id)?;
            if exists {
                return Err(ProductError::Conflict {
                    conflict: ConflictKind::DuplicateIdempotency,
                    message: format!("conversation `{}` already exists", conversation.id),
                });
            }
            if conversation.workspace == ConversationWorkspace::Unreadable {
                return Err(no_workspace());
            }
            if conversation.task_id.is_some() {
                return Err(ProductError::InvalidInput {
                    field: "task_id".into(),
                    message: "a new conversation cannot be linked to a task yet".into(),
                });
            }
            store_on(
                conn,
                &conversation,
                &format!(
                    "INSERT INTO conversations({COLUMNS})
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)"
                ),
            )
        })?;
        Ok(conversation)
    }

    pub fn get_conversation(&self, id: &ConversationId) -> ProductResult<ProductConversation> {
        self.with_conn(|conn| load_on(conn, id))
    }

    /// Pinned ones first. [`Self::list_unreadable_conversations`] has the rows left out here.
    pub fn list_conversations(&self) -> ProductResult<Vec<ProductConversation>> {
        Ok(self.read_conversations()?.0)
    }

    pub fn list_unreadable_conversations(&self) -> ProductResult<Vec<UnreadableConversation>> {
        Ok(self.read_conversations()?.1)
    }

    fn read_conversations(
        &self,
    ) -> ProductResult<(Vec<ProductConversation>, Vec<UnreadableConversation>)> {
        self.with_conn(|conn| {
            let mut statement = conn
                .prepare(&format!(
                    "SELECT {COLUMNS} FROM conversations
                     ORDER BY pinned DESC, sort_order ASC, id ASC"
                ))
                .map_err(db_err)?;
            let mut rows = statement.query([]).map_err(db_err)?;
            let (mut conversations, mut unreadable) = (Vec::new(), Vec::new());
            while let Some(row) = rows.next().map_err(db_err)? {
                match map_row(row) {
                    Ok(conversation) => conversations.push(conversation),
                    Err(error) => {
                        let id = row.get_ref(0).map_err(db_err)?;
                        let id = id.as_str().map(str::to_owned);
                        unreadable.push(UnreadableConversation {
                            id: id.unwrap_or_default(),
                            error: error.to_string(),
                        });
                    }
                }
            }
            Ok((conversations, unreadable))
        })
    }

    /// Every stored id, including those of conversations that cannot be read. Use this to decide
    /// whether a conversation exists.
    pub fn conversation_ids(&self) -> ProductResult<Vec<String>> {
        self.with_conn(|conn| {
            conn.prepare("SELECT id FROM conversations ORDER BY id")
                .and_then(|mut statement| {
                    statement
                        .query_map([], |row| row.get(0))
                        .and_then(Iterator::collect)
                })
                .map_err(db_err)
        })
    }

    /// Stores `conversation` if the stored one still has the revision `expected`. Its project and
    /// task stay as they are stored, and so does an unreadable workspace.
    pub fn update_conversation(
        &self,
        conversation: ProductConversation,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductConversation> {
        self.change_conversation(&conversation.id.clone(), Some(expected), |_, stored| {
            let before = std::mem::replace(stored, conversation);
            stored.project_id = before.project_id;
            stored.task_id = before.task_id;
            stored.workflow_run_id = before.workflow_run_id;
            if before.workspace == ConversationWorkspace::Unreadable {
                stored.workspace = before.workspace;
            }
            Ok(())
        })
    }

    pub fn rename_conversation(
        &self,
        id: &ConversationId,
        title: &str,
    ) -> ProductResult<ProductConversation> {
        self.change_conversation(id, None, |_, conversation| {
            if conversation.title != title {
                conversation.title = title.to_owned();
                conversation.updated_at = conversation.updated_at.max(current_unix_ms_i64());
            }
            Ok(())
        })
    }

    pub fn set_conversation_pinned(
        &self,
        id: &ConversationId,
        pinned: bool,
    ) -> ProductResult<ProductConversation> {
        self.change_conversation(id, None, |_, conversation| {
            if conversation.pinned != pinned {
                conversation.pinned = pinned;
                conversation.updated_at = current_unix_ms_i64();
            }
            Ok(())
        })
    }

    pub fn set_conversation_archived(
        &self,
        id: &ConversationId,
        archived: bool,
    ) -> ProductResult<ProductConversation> {
        self.change_conversation(id, None, |_, conversation| {
            if conversation.archived != archived {
                conversation.archived = archived;
                conversation.updated_at = conversation.updated_at.max(current_unix_ms_i64());
            }
            Ok(())
        })
    }

    /// Refused while the conversation is linked to a task, which stays in its project.
    pub fn move_conversation(
        &self,
        id: &ConversationId,
        project_id: &ProjectId,
    ) -> ProductResult<ProductConversation> {
        self.change_conversation(id, None, |conn, conversation| {
            let project =
                load_project_on(conn, project_id)?.ok_or_else(|| ProductError::NotFound {
                    entity: "project".into(),
                    id: project_id.as_str().into(),
                })?;
            if project.archive == ProjectArchiveState::Archived {
                return Err(ProductError::InvalidState {
                    message: format!("cannot move conversation to archived project `{project_id}`"),
                });
            }
            if &conversation.project_id != project_id {
                if conversation.task_id.is_some() {
                    return Err(ProductError::InvalidState {
                        message: "该对话已关联任务，请先解除关联再移动".into(),
                    });
                }
                conversation.project_id = project_id.clone();
                conversation.updated_at = current_unix_ms_i64();
            }
            Ok(())
        })
    }

    /// Changes the workspace whatever the conversation contains. The harness offers the setter for
    /// users, which refuses once the first message was sent.
    pub fn set_conversation_workspace(
        &self,
        id: &ConversationId,
        workspace: ConversationWorkspace,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductConversation> {
        self.change_conversation(id, Some(expected), |_, conversation| {
            if conversation.workspace != workspace {
                conversation.workspace = workspace;
                conversation.updated_at = conversation.updated_at.max(current_unix_ms_i64());
            }
            Ok(())
        })
    }

    /// Moves the last activity forward. The revision stays, so this never conflicts with an edit.
    pub fn touch_conversation(&self, id: &ConversationId, at_ms: i64) -> ProductResult<()> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE conversations SET updated_at = MAX(updated_at, ?2) WHERE id = ?1",
                params![id.as_str(), at_ms],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    /// Whether the user knows that the last run failed. A new run makes its failure news again. The
    /// revision stays. Returns whether that changed anything.
    pub fn set_failure_seen(&self, id: &ConversationId, seen: bool) -> ProductResult<bool> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE conversations SET failure_seen = ?2 WHERE id = ?1 AND failure_seen <> ?2",
                params![id.as_str(), seen],
            )
            .map(|changed| changed > 0)
            .map_err(db_err)
        })
    }

    pub fn conversations_with_seen_failure(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<HashSet<ConversationId>> {
        self.with_conn(|conn| {
            conn.prepare("SELECT id FROM conversations WHERE project_id = ?1 AND failure_seen <> 0")
                .and_then(|mut statement| {
                    statement
                        .query_map(params![project_id.as_str()], |row| {
                            ConversationId::new(row.get::<_, String>(0)?).map_err(invalid_id)
                        })
                        .and_then(Iterator::collect)
                })
                .map_err(db_err)
        })
    }

    /// Deletes a conversation and its session bindings.
    pub fn delete_conversation(&self, id: &ConversationId) -> ProductResult<()> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let deleted = conn
                .execute(
                    "DELETE FROM conversations WHERE id = ?1",
                    params![id.as_str()],
                )
                .map_err(db_err)?;
            if deleted == 0 {
                return Err(not_found(id));
            }
            Ok(())
        })
    }

    /// Applies `change` in a transaction. The revision is raised only if something changed.
    fn change_conversation(
        &self,
        id: &ConversationId,
        expected: Option<ExpectedRevision>,
        change: impl FnOnce(&Connection, &mut ProductConversation) -> ProductResult<()>,
    ) -> ProductResult<ProductConversation> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            let stored = load_on(&transaction, id)?;
            if let Some(expected) = expected {
                ensure_expected_revision(expected, stored.revision)?;
            }
            let mut conversation = stored.clone();
            change(&transaction, &mut conversation)?;
            conversation.revision = stored.revision;
            if conversation != stored {
                if conversation.workspace == ConversationWorkspace::Unreadable
                    && stored.workspace != ConversationWorkspace::Unreadable
                {
                    return Err(no_workspace());
                }
                conversation.revision = stored.revision.next();
                store_on(
                    &transaction,
                    &conversation,
                    "UPDATE conversations SET
                       project_id = ?2, task_id = ?3, title = ?4, pinned = ?5, sort_order = ?6,
                       archived = ?7, labels_json = ?8, forked_from = ?9,
                       workspace_json = COALESCE(?10, workspace_json), interrupted_at = ?11,
                       legacy_source = ?12, created_at = ?13, updated_at = ?14, revision = ?15,
                       workflow_run_id = ?16
                     WHERE id = ?1",
                )?;
            }
            transaction.commit().map_err(db_err)?;
            Ok(conversation)
        })
    }

    pub fn record_binding(
        &self,
        binding: AgentSessionBinding,
    ) -> ProductResult<AgentSessionBinding> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| insert_binding_on(conn, &binding))?;
        Ok(binding)
    }

    /// Makes `binding` the only one of its conversation.
    /// The replaced sessions stay known through [`Self::sessions_in_project`].
    pub fn replace_binding_for_conversation(
        &self,
        binding: AgentSessionBinding,
    ) -> ProductResult<AgentSessionBinding> {
        let _mutation = self.lock_mutation()?;
        self.with_conn(|conn| {
            let transaction = conn.unchecked_transaction().map_err(db_err)?;
            transaction
                .execute(
                    "INSERT OR IGNORE INTO replaced_agent_sessions(conversation_id, agent_session)
                     SELECT conversation_id, agent_session FROM agent_session_bindings
                     WHERE conversation_id = ?1 AND agent_session <> ?2",
                    params![
                        binding.conversation_id.as_str(),
                        binding.agent_session.as_str()
                    ],
                )
                .map_err(db_err)?;
            transaction
                .execute(
                    "DELETE FROM agent_session_bindings WHERE conversation_id = ?1",
                    params![binding.conversation_id.as_str()],
                )
                .map_err(db_err)?;
            insert_binding_on(&transaction, &binding)?;
            transaction.commit().map_err(db_err)
        })?;
        Ok(binding)
    }

    pub fn list_bindings_for_conversation(
        &self,
        id: &ConversationId,
    ) -> ProductResult<Vec<AgentSessionBinding>> {
        self.with_conn(|conn| {
            let mut statement = conn
                .prepare(&format!(
                    "SELECT {BINDING_COLUMNS} FROM agent_session_bindings
                     WHERE conversation_id = ?1"
                ))
                .map_err(db_err)?;
            let bindings = statement
                .query_map(params![id.as_str()], map_binding_row)
                .and_then(Iterator::collect)
                .map_err(db_err)?;
            Ok(bindings)
        })
    }

    /// Every session the conversations of the project work or worked in, by conversation.
    pub fn sessions_in_project(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<(String, String)>> {
        self.with_conn(|conn| {
            conn.prepare(
                "SELECT conversation_id, agent_session FROM agent_session_bindings
                 WHERE conversation_id IN (SELECT id FROM conversations WHERE project_id = ?1)
                 UNION
                 SELECT conversation_id, agent_session FROM replaced_agent_sessions
                 WHERE conversation_id IN (SELECT id FROM conversations WHERE project_id = ?1)",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(params![project_id.as_str()], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .and_then(Iterator::collect)
            })
            .map_err(db_err)
        })
    }

    pub fn list_all_bindings(&self) -> ProductResult<Vec<AgentSessionBinding>> {
        self.with_conn(|conn| {
            let mut statement = conn
                .prepare(&format!(
                    "SELECT {BINDING_COLUMNS} FROM agent_session_bindings
                     ORDER BY conversation_id ASC, binding_id ASC"
                ))
                .map_err(db_err)?;
            let bindings = statement
                .query_map([], map_binding_row)
                .and_then(Iterator::collect)
                .map_err(db_err)?;
            Ok(bindings)
        })
    }

    /// The conversation that used `session_id` until another session took its place.
    pub fn find_conversation_by_replaced_session(
        &self,
        session_id: &str,
    ) -> ProductResult<Option<ConversationId>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT conversation_id FROM replaced_agent_sessions
                 WHERE agent_session = ?1 LIMIT 1",
                params![session_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)?
            .map(ConversationId::new)
            .transpose()
        })
    }

    pub fn find_conversation_by_session(
        &self,
        session_id: &str,
    ) -> ProductResult<Option<ConversationId>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT conversation_id FROM agent_session_bindings
                 WHERE agent_session = ?1 LIMIT 1",
                params![session_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)?
            .map(ConversationId::new)
            .transpose()
        })
    }
}

fn not_found(id: &ConversationId) -> ProductError {
    ProductError::NotFound {
        entity: "conversation".into(),
        id: id.as_str().into(),
    }
}

fn exists_on(conn: &Connection, id: &ConversationId) -> ProductResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
        params![id.as_str()],
        |row| row.get(0),
    )
    .map_err(db_err)
}

/// Every label a conversation has, each spelling once and in no particular order.
pub(crate) fn labels_in_use_on(conn: &Connection) -> ProductResult<Vec<String>> {
    conn.prepare(
        "SELECT DISTINCT label.value
         FROM conversations,
              json_each(CASE WHEN json_valid(labels_json) THEN labels_json ELSE '[]' END) AS label
         WHERE label.type = 'text'",
    )
    .and_then(|mut statement| {
        statement
            .query_map([], |row| row.get(0))
            .and_then(Iterator::collect)
    })
    .map_err(db_err)
}

pub(crate) fn load_on(
    conn: &Connection,
    id: &ConversationId,
) -> ProductResult<ProductConversation> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM conversations WHERE id = ?1"),
        params![id.as_str()],
        map_row,
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| not_found(id))
}

fn no_workspace() -> ProductError {
    ProductError::InvalidInput {
        field: "workspace".into(),
        message: "an unreadable workspace cannot be chosen".into(),
    }
}

/// Runs `sql` with the values of [`COLUMNS`]. An unreadable workspace is NULL.
fn store_on(conn: &Connection, conversation: &ProductConversation, sql: &str) -> ProductResult<()> {
    let workspace = match &conversation.workspace {
        ConversationWorkspace::Unreadable => None,
        workspace => Some(encode_json(workspace)?),
    };
    conn.execute(
        sql,
        params![
            conversation.id.as_str(),
            conversation.project_id.as_str(),
            conversation.task_id.as_ref().map(TaskId::as_str),
            conversation.title,
            conversation.pinned,
            conversation.sort_order,
            conversation.archived,
            encode_json(&conversation.labels)?,
            conversation
                .forked_from
                .as_ref()
                .map(ConversationId::as_str),
            workspace,
            conversation.interrupted_at,
            conversation.legacy_source,
            conversation.created_at,
            conversation.updated_at,
            conversation.revision.get() as i64,
            conversation
                .workflow_run_id
                .as_ref()
                .map(WorkflowRunId::as_str),
        ],
    )
    .map_err(db_err)?;
    Ok(())
}

fn insert_binding_on(conn: &Connection, binding: &AgentSessionBinding) -> ProductResult<()> {
    if !exists_on(conn, &binding.conversation_id)? {
        return Err(not_found(&binding.conversation_id));
    }
    match conn.execute(
        &format!(
            "INSERT INTO agent_session_bindings({BINDING_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5)"
        ),
        params![
            binding.binding_id.as_str(),
            binding.conversation_id.as_str(),
            binding.agent_session.as_str(),
            binding.profile_id,
            binding.revision.get() as i64,
        ],
    ) {
        Ok(_) => Ok(()),
        Err(error) if is_constraint_violation(&error) => Err(ProductError::Conflict {
            conflict: ConflictKind::DuplicateBinding,
            message: format!("binding `{}` already exists", binding.binding_id),
        }),
        Err(error) => Err(db_err(error)),
    }
}

fn map_row(row: &Row<'_>) -> rusqlite::Result<ProductConversation> {
    let task_id: Option<String> = row.get(2)?;
    let labels = row.get_ref(7)?.as_str().unwrap_or_default();
    let forked_from: Option<String> = row.get(8)?;
    let workspace = row.get_ref(9)?.as_str().unwrap_or_default();
    Ok(ProductConversation {
        id: ConversationId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        project_id: ProjectId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
        task_id: task_id.map(TaskId::new).transpose().map_err(invalid_id)?,
        title: row.get(3)?,
        pinned: row.get::<_, i64>(4)? != 0,
        sort_order: row.get(5)?,
        archived: row.get::<_, i64>(6)? != 0,
        labels: serde_json::from_str(labels).unwrap_or_default(),
        forked_from: forked_from
            .map(ConversationId::new)
            .transpose()
            .map_err(invalid_id)?,
        workspace: serde_json::from_str(workspace).unwrap_or(ConversationWorkspace::Unreadable),
        interrupted_at: row.get(10)?,
        workflow_run_id: row
            .get::<_, Option<String>>(15)?
            .and_then(|run| WorkflowRunId::new(run).ok()),
        legacy_source: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        revision: ProductRevision::new(row.get::<_, i64>(14)? as u64).map_err(invalid_id)?,
    })
}

fn map_binding_row(row: &Row<'_>) -> rusqlite::Result<AgentSessionBinding> {
    Ok(AgentSessionBinding {
        binding_id: BindingId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        conversation_id: ConversationId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
        agent_session: AgentSessionRef::new(row.get::<_, String>(2)?).map_err(invalid_id)?,
        profile_id: row.get(3)?,
        revision: ProductRevision::new(row.get::<_, i64>(4)? as u64).map_err(invalid_id)?,
    })
}
