//! Explicit read-only inspector and idempotent importer for legacy `db/lilia.db`.
//!
//! Hard constraints (see `AGENTS.md`):
//! - Never auto-import on startup; callers must invoke [`preview_legacy_import`] or
//!   [`execute_legacy_import`] explicitly.
//! - Always open the legacy SQLite file strictly in `SQLITE_OPEN_READ_ONLY` mode with
//!   `PRAGMA query_only = ON`; never modify, delete, or double-write the legacy DB.
//! - Record provenance rows in `legacy_session_provenance` and a durable audit entry
//!   in `migration_runs` inside `product.db`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    ConversationId, MemoryAuthor, MemoryContent, MemoryFeedback, MemoryId, MemoryScope,
    MemoryState, MemoryVersion, ProductConversation, ProductEntityKind, ProductError,
    ProductMemory, ProductResult, ProductRevision, ProductWorkflow, ProductWorkflowStatus, Project,
    ProjectArchiveState, ProjectId, WorkflowId, default_workspace_project_id,
};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::product::current_unix_ms_i64;
use crate::{LegacySessionProvenance, ProductRepository, ProductTx, SqliteProductStore};

const LEGACY_SOURCE_LABEL: &str = "legacy_lilia_db";
const LEGACY_MEMORY_ENTITY_KIND: &str = "legacy_memory";
const LEGACY_MESSAGE_ENTITY_KIND: &str = "legacy_message";
static NEXT_RUN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Imported legacy message row stored in `product_entities` (`legacy_message`) to fill the
/// conversation it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyImportedMessage {
    pub id: String,
    /// The imported conversation that shows this message.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// The task the message had in the legacy database.
    #[serde(default)]
    pub task_id: Option<String>,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub created_at: i64,
}

/// Entity counts discovered, imported, or skipped during a legacy `db/lilia.db` import.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyImportCounts {
    pub projects: usize,
    pub tasks: usize,
    pub conversations: usize,
    pub messages: usize,
    pub memories: usize,
    pub automations: usize,
    pub provenance_records: usize,
}

/// Dry-run inspection summary returned by [`preview_legacy_import`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyImportPreview {
    pub source_path: String,
    pub detected_tables: Vec<String>,
    pub counts: LegacyImportCounts,
    pub warnings: Vec<String>,
}

/// Detailed execution report returned by [`execute_legacy_import`] and stored in `migration_runs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyImportReport {
    pub run_id: String,
    pub mode: String,
    pub source_path: String,
    pub product_db: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: String,
    pub discovered: LegacyImportCounts,
    pub imported: LegacyImportCounts,
    pub skipped_existing: LegacyImportCounts,
    pub warnings: Vec<String>,
    pub error_summary: Option<String>,
}

/// Persisted audit record read from `product.db`'s `migration_runs` table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationRunRecord {
    pub run_id: String,
    pub mode: String,
    pub source_path: String,
    pub product_db: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub backup_path: Option<String>,
    pub counts: LegacyImportCounts,
    pub error_summary: Option<String>,
    pub report_json: String,
}

#[derive(Debug)]
struct LegacyProjectRow {
    id: String,
    name: String,
    workspace_path: Option<String>,
    pinned: bool,
    sort_order: i64,
    archived: bool,
}

#[derive(Debug)]
struct LegacyTaskRow {
    id: String,
    project_id: Option<String>,
    title: String,
    pinned: bool,
    sort_order: i64,
    archived: bool,
    created_at: i64,
    updated_at: i64,
    legacy_backend: Option<String>,
    legacy_session_id: Option<String>,
}

#[derive(Debug)]
struct LegacyConversationRow {
    id: String,
    project_id: Option<String>,
    task_id: Option<String>,
    title: String,
    created_at: i64,
    updated_at: i64,
    legacy_backend: Option<String>,
    legacy_session_id: Option<String>,
}

#[derive(Debug)]
struct LegacyMessageRow {
    id: String,
    conversation_id: Option<String>,
    task_id: Option<String>,
    role: String,
    content: String,
    created_at: i64,
}

#[derive(Debug)]
struct LegacyMemoryRow {
    id: String,
    scope: String,
    key: String,
    content: String,
    project_id: Option<String>,
    created_at: i64,
}

#[derive(Debug)]
struct LegacyAutomationRow {
    id: String,
    name: String,
    enabled: bool,
    schedule: Option<String>,
    prompt: Option<String>,
    project_id: Option<String>,
}

#[derive(Debug, Default)]
struct LegacySnapshot {
    detected_tables: Vec<String>,
    projects: Vec<LegacyProjectRow>,
    tasks: Vec<LegacyTaskRow>,
    conversations: Vec<LegacyConversationRow>,
    messages: Vec<LegacyMessageRow>,
    memories: Vec<LegacyMemoryRow>,
    automations: Vec<LegacyAutomationRow>,
    warnings: Vec<String>,
}

impl LegacySnapshot {
    fn counts(&self) -> LegacyImportCounts {
        LegacyImportCounts {
            projects: self.projects.len(),
            tasks: self.tasks.len(),
            conversations: self.conversations.len(),
            messages: self.messages.len(),
            memories: self.memories.len(),
            automations: self.automations.len(),
            provenance_records: 0,
        }
    }
}

/// Inspects a user-specified legacy `db/lilia.db` in strict read-only mode and returns
/// discovered tables, entity counts, and non-fatal schema warnings without touching `product.db`.
pub fn preview_legacy_import(
    legacy_db_path: impl AsRef<Path>,
) -> ProductResult<LegacyImportPreview> {
    let path = legacy_db_path.as_ref();
    let snapshot = read_legacy_snapshot(path)?;
    Ok(LegacyImportPreview {
        source_path: path.display().to_string(),
        counts: snapshot.counts(),
        detected_tables: snapshot.detected_tables,
        warnings: snapshot.warnings,
    })
}

/// Explicitly and idempotently imports projects, tasks, conversations, messages, memories,
/// automations, and `legacy_session_provenance` records from a read-only legacy `db/lilia.db`
/// into `product_store`, recording a durable audit entry in `migration_runs`.
pub fn execute_legacy_import(
    product_store: &SqliteProductStore,
    legacy_db_path: impl AsRef<Path>,
) -> ProductResult<LegacyImportReport> {
    let path = legacy_db_path.as_ref();
    let source_path = path.display().to_string();
    let product_db = product_store
        .path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ":memory:".to_owned());
    let run_id = generate_run_id();
    let started_at = now_iso_timestamp();

    let snapshot = match read_legacy_snapshot(path) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let finished_at = now_iso_timestamp();
            let report = LegacyImportReport {
                run_id: run_id.clone(),
                mode: "execute".to_owned(),
                source_path: source_path.clone(),
                product_db: product_db.clone(),
                status: "failed".to_owned(),
                started_at: started_at.clone(),
                finished_at: finished_at.clone(),
                discovered: LegacyImportCounts::default(),
                imported: LegacyImportCounts::default(),
                skipped_existing: LegacyImportCounts::default(),
                warnings: Vec::new(),
                error_summary: Some(err.to_string()),
            };
            let _ = record_migration_run(product_store, &report);
            return Err(err);
        }
    };

    let discovered = snapshot.counts();
    let mut imported = LegacyImportCounts::default();
    let mut skipped_existing = LegacyImportCounts::default();
    let mut warnings = snapshot.warnings;

    let mut known_project_ids: BTreeSet<String> = product_store
        .list_projects()?
        .into_iter()
        .map(|project| project.id.into_inner())
        .collect();
    // Before the savepoint, because this opens a transaction of its own.
    let default_project_id = default_workspace_project_id();
    let owners = snapshot.tasks.iter().map(|row| &row.project_id);
    let mut owners = owners.chain(snapshot.conversations.iter().map(|row| &row.project_id));
    if owners.any(|owner| {
        owner.as_deref().is_none_or(|id| {
            ProjectId::new(id).is_err()
                || !known_project_ids.contains(id)
                    && !snapshot.projects.iter().any(|row| row.id == id)
        })
    }) {
        product_store.ensure_default_workspace_project(None)?;
        known_project_ids.insert(default_project_id.as_str().to_owned());
    }

    {
        let db = product_store.db();
        let conn = db.lock();
        conn.execute_batch("SAVEPOINT legacy_import_tx;")
            .map_err(|err| ProductError::Unavailable {
                message: format!("failed to begin legacy import savepoint: {err}"),
            })?;
    }

    let import_res: ProductResult<()> = (|| {
        // 1. Projects
        for row in &snapshot.projects {
            let pid = match ProjectId::new(row.id.clone()) {
                Ok(id) => id,
                Err(_) => {
                    warnings.push(format!(
                        "skipped legacy project with invalid id `{}`",
                        row.id
                    ));
                    continue;
                }
            };
            if known_project_ids.contains(pid.as_str()) {
                skipped_existing.projects += 1;
                continue;
            }
            let name = if row.name.trim().is_empty() {
                format!("Legacy Project {}", pid.as_str())
            } else {
                row.name.trim().to_owned()
            };
            let mut project = Project::new(pid.clone(), name)?;
            project.workspace_path = row.workspace_path.clone();
            project.pinned = row.pinned;
            project.sort_order = row.sort_order;
            project.archive = if row.archived {
                ProjectArchiveState::Archived
            } else {
                ProjectArchiveState::Active
            };
            product_store.upsert_project(&project)?;
            known_project_ids.insert(pid.as_str().to_owned());
            imported.projects += 1;
        }

        let project_or_default = |raw: Option<&str>| {
            raw.and_then(|raw| ProjectId::new(raw).ok())
                .filter(|id| known_project_ids.contains(id.as_str()))
                .unwrap_or_else(|| default_project_id.clone())
        };

        // 2. Tasks. Every legacy task is a conversation.
        let mut known_conversation_ids: BTreeSet<String> =
            product_store.conversation_ids()?.into_iter().collect();
        let mut imported_task_ids = BTreeSet::new();

        for row in &snapshot.tasks {
            let cid = match ConversationId::new(row.id.clone()) {
                Ok(id) => id,
                Err(_) => {
                    warnings.push(format!("skipped legacy task with invalid id `{}`", row.id));
                    continue;
                }
            };
            if known_conversation_ids.contains(cid.as_str()) {
                skipped_existing.tasks += 1;
            } else {
                let project_id = project_or_default(row.project_id.as_deref());
                let title = if row.title.trim().is_empty() {
                    format!("Legacy Task {}", cid.as_str())
                } else {
                    row.title.trim().to_owned()
                };
                let mut conversation = ProductConversation::new(cid.clone(), project_id, title)?;
                conversation.pinned = row.pinned;
                conversation.sort_order = row.sort_order;
                conversation.archived = row.archived;
                conversation.created_at = row.created_at;
                conversation.updated_at = row.updated_at;
                conversation.legacy_source = Some(legacy_source(row.legacy_backend.as_deref()));
                product_store.create_conversation(conversation)?;
                known_conversation_ids.insert(cid.as_str().to_owned());
                imported_task_ids.insert(cid.as_str().to_owned());
                imported.tasks += 1;
            }

            let backend = row
                .legacy_backend
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(LEGACY_SOURCE_LABEL);
            let session_id = row
                .legacy_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("legacy-task:{}", cid.as_str()));
            let inserted = upsert_provenance_idempotent(
                product_store,
                &LegacySessionProvenance {
                    id: format!("prov:{}:{backend}", cid.as_str()),
                    task_id: cid.as_str().to_owned(),
                    legacy_backend: backend.to_owned(),
                    legacy_session_id: session_id,
                    disposition: "imported_readonly".to_owned(),
                    compat_until: None,
                    notes: Some(format!("Imported from {source_path}")),
                },
            )?;
            if inserted {
                imported.provenance_records += 1;
            } else {
                skipped_existing.provenance_records += 1;
            }
        }

        // 3. Conversations. One that belongs to a task becomes part of the conversation that task
        // now is. The program never showed the others, so they go to the archive.
        let mut merged_into = BTreeMap::new();

        for row in &snapshot.conversations {
            let cid = match ConversationId::new(row.id.clone()) {
                Ok(id) => id,
                Err(_) => {
                    warnings.push(format!(
                        "skipped legacy conversation with invalid id `{}`",
                        row.id
                    ));
                    continue;
                }
            };
            let owner = row
                .task_id
                .as_deref()
                .filter(|id| known_conversation_ids.contains(*id));
            if known_conversation_ids.contains(cid.as_str()) {
                skipped_existing.conversations += 1;
            } else if let Some(owner) = owner {
                merged_into.insert(row.id.as_str(), owner);
                if imported_task_ids.contains(owner) {
                    imported.conversations += 1;
                } else {
                    skipped_existing.conversations += 1;
                }
            } else {
                let project_id = project_or_default(row.project_id.as_deref());
                let title = if row.title.trim().is_empty() {
                    format!("Legacy Conversation {}", cid.as_str())
                } else {
                    row.title.trim().to_owned()
                };
                let mut conversation = ProductConversation::new(cid.clone(), project_id, title)?;
                conversation.archived = true;
                conversation.created_at = row.created_at;
                conversation.updated_at = row.updated_at;
                conversation.legacy_source = Some(legacy_source(row.legacy_backend.as_deref()));
                product_store.create_conversation(conversation)?;
                known_conversation_ids.insert(cid.as_str().to_owned());
                imported.conversations += 1;
            }

            if let Some(session_id) = row
                .legacy_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let backend = row
                    .legacy_backend
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("legacy_conversation");
                let prov_task_id = row
                    .task_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(cid.as_str());
                let inserted = upsert_provenance_idempotent(
                    product_store,
                    &LegacySessionProvenance {
                        id: format!("prov:{prov_task_id}:{backend}"),
                        task_id: prov_task_id.to_owned(),
                        legacy_backend: backend.to_owned(),
                        legacy_session_id: session_id.to_owned(),
                        disposition: "imported_readonly".to_owned(),
                        compat_until: None,
                        notes: Some(format!(
                            "Imported conversation `{}` from {source_path}",
                            cid.as_str()
                        )),
                    },
                )?;
                if inserted {
                    imported.provenance_records += 1;
                } else {
                    skipped_existing.provenance_records += 1;
                }
            }
        }

        // 4. Legacy messages (stored durably & idempotently in product_entities under legacy_message)
        for row in &snapshot.messages {
            let conversation_id = row
                .task_id
                .as_deref()
                .filter(|id| known_conversation_ids.contains(*id))
                .or_else(|| {
                    let id = row.conversation_id.as_deref()?;
                    Some(merged_into.get(id).copied().unwrap_or(id))
                });
            let payload = json!({
                "id": row.id,
                "conversationId": conversation_id,
                "taskId": row.task_id,
                "role": row.role,
                "content": row.content,
                "createdAt": row.created_at,
                "legacySource": LEGACY_SOURCE_LABEL,
            });
            let inserted = insert_aux_entity_idempotent(
                product_store,
                LEGACY_MESSAGE_ENTITY_KIND,
                &row.id,
                &payload,
            )?;
            if inserted {
                imported.messages += 1;
            } else {
                skipped_existing.messages += 1;
            }
        }

        // 5. Legacy memories -> memories (plus legacy_memory provenance)
        for row in &snapshot.memories {
            let scope = match row.scope.trim().to_ascii_lowercase().as_str() {
                "project"
                    if row
                        .project_id
                        .as_deref()
                        .is_some_and(|pid| known_project_ids.contains(pid)) =>
                {
                    MemoryScope::Project
                }
                "task" => MemoryScope::Conversation,
                _ => MemoryScope::Global,
            };
            let project_id = if scope == MemoryScope::Project {
                row.project_id.clone().map(ProjectId::new).transpose()?
            } else {
                None
            };
            let content_text = if row.content.trim().is_empty() {
                row.key.trim().to_owned()
            } else {
                row.content.trim().to_owned()
            };
            let title = if !row.key.trim().is_empty() {
                row.key.trim().to_owned()
            } else {
                content_text.chars().take(60).collect::<String>()
            };
            let ts_ms = normalize_legacy_timestamp_ms(row.created_at);
            let id = match MemoryId::new(row.id.clone()) {
                Ok(id) => id,
                Err(_) => {
                    warnings.push(String::from("skipped a legacy memory without an id"));
                    continue;
                }
            };
            let version = MemoryVersion {
                number: 1,
                content: MemoryContent {
                    title,
                    text: content_text,
                    tags: vec![LEGACY_SOURCE_LABEL.into()],
                },
                author: MemoryAuthor::Imported,
                conversation_id: None,
                created_at: ts_ms,
                restored_from: None,
                merged: Vec::new(),
            };
            let memory = ProductMemory {
                id,
                scope,
                project_id,
                conversation_id: None,
                content: version.content.clone(),
                version: version.number,
                origin: version.author,
                state: MemoryState::Active,
                // The user had written it down, as with those of the upgrade to version 14.
                always: true,
                feedback: MemoryFeedback::None,
                merged_into: None,
                kept_apart: Vec::new(),
                provided_count: 0,
                last_provided_at: None,
                counted_since: current_unix_ms_i64(),
                kept_at: None,
                created_at: ts_ms,
                updated_at: ts_ms,
                revision: ProductRevision::INITIAL,
            };
            let inserted_memory = ProductTx {
                conn: &product_store.db().lock(),
            }
            .insert_memory(&memory, &version)?;
            let payload = json!({
                "id": row.id,
                "scope": scope,
                "key": row.key,
                "content": row.content,
                "projectId": row.project_id,
                "createdAt": row.created_at,
                "legacySource": LEGACY_SOURCE_LABEL,
            });
            let _ = insert_aux_entity_idempotent(
                product_store,
                LEGACY_MEMORY_ENTITY_KIND,
                &row.id,
                &payload,
            )?;
            if inserted_memory {
                imported.memories += 1;
            } else {
                skipped_existing.memories += 1;
            }
        }

        // 6. Legacy automations -> ProductWorkflow entities (compatible with AutomationService)
        let existing_workflows: BTreeSet<String> = product_store
            .list_entities(ProductEntityKind::Workflow)?
            .into_iter()
            .map(|e| e.id().to_owned())
            .collect();

        for row in &snapshot.automations {
            let wid = match WorkflowId::new(row.id.clone()) {
                Ok(id) => id,
                Err(_) => {
                    warnings.push(format!(
                        "skipped legacy automation with invalid id `{}`",
                        row.id
                    ));
                    continue;
                }
            };
            if existing_workflows.contains(wid.as_str()) {
                skipped_existing.automations += 1;
                continue;
            }
            let name = if row.name.trim().is_empty() {
                format!("Legacy Automation {}", wid.as_str())
            } else {
                row.name.trim().to_owned()
            };
            let interval_secs = parse_legacy_schedule_secs(row.schedule.as_deref());
            let valid_project_id = row
                .project_id
                .as_deref()
                .filter(|pid| known_project_ids.contains(*pid));
            let prompt = row.prompt.clone().unwrap_or_default();
            let definition_ref = json!({
                "legacySource": LEGACY_SOURCE_LABEL,
                "schedule": row.schedule,
                "interval_secs": interval_secs,
                "interval_ms": interval_secs.saturating_mul(1000),
                "prompt": prompt,
                "project_id": valid_project_id,
            })
            .to_string();
            let workflow = ProductWorkflow {
                id: wid,
                name,
                version: 1,
                status: if row.enabled {
                    ProductWorkflowStatus::Published
                } else {
                    ProductWorkflowStatus::Disabled
                },
                definition_ref: Some(definition_ref),
                revision: ProductRevision::INITIAL,
            };
            product_store.create_workflow(workflow)?;
            imported.automations += 1;
        }

        Ok(())
    })();

    {
        let db = product_store.db();
        let conn = db.lock();
        if import_res.is_ok() {
            conn.execute_batch("RELEASE SAVEPOINT legacy_import_tx;")
                .map_err(|err| ProductError::Unavailable {
                    message: format!("failed to commit legacy import savepoint: {err}"),
                })?;
        } else {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT legacy_import_tx; RELEASE SAVEPOINT legacy_import_tx;",
            );
        }
    }

    let finished_at = now_iso_timestamp();
    match import_res {
        Ok(()) => {
            let report = LegacyImportReport {
                run_id,
                mode: "execute".to_owned(),
                source_path,
                product_db,
                status: "completed".to_owned(),
                started_at,
                finished_at,
                discovered,
                imported,
                skipped_existing,
                warnings,
                error_summary: None,
            };
            record_migration_run(product_store, &report)?;
            Ok(report)
        }
        Err(err) => {
            let report = LegacyImportReport {
                run_id,
                mode: "execute".to_owned(),
                source_path,
                product_db,
                status: "failed".to_owned(),
                started_at,
                finished_at,
                discovered,
                imported,
                skipped_existing,
                warnings,
                error_summary: Some(err.to_string()),
            };
            let _ = record_migration_run(product_store, &report);
            Err(err)
        }
    }
}

/// Lists all persisted `migration_runs` audit rows from `product_store`, newest first.
pub fn list_migration_runs(
    product_store: &SqliteProductStore,
) -> ProductResult<Vec<MigrationRunRecord>> {
    product_store.list_migration_runs()
}

/// Lists the legacy messages imported into a conversation in chronological order.
pub fn list_legacy_messages_for_conversation(
    product_store: &SqliteProductStore,
    conversation_id: &str,
) -> ProductResult<Vec<LegacyImportedMessage>> {
    list_legacy_messages_for_conversation_on_db(&product_store.db(), conversation_id)
}

pub(crate) fn list_legacy_messages_for_conversation_on_db(
    db: &crate::Db,
    conversation_id: &str,
) -> ProductResult<Vec<LegacyImportedMessage>> {
    let conn = db.lock();
    let failed = |err: rusqlite::Error| ProductError::Unavailable {
        message: format!("failed to read legacy messages: {err}"),
    };
    let mut stmt = conn
        .prepare("SELECT payload_json FROM product_entities WHERE kind = ?1")
        .map_err(failed)?;
    let rows = stmt
        .query_map(params![LEGACY_MESSAGE_ENTITY_KIND], |row| {
            row.get::<_, String>(0)
        })
        .map_err(failed)?;
    let mut out = Vec::new();
    for row in rows {
        if let Ok(message) = serde_json::from_str::<LegacyImportedMessage>(&row.map_err(failed)?)
            && message.conversation_id.as_deref() == Some(conversation_id)
            && !message.content.trim().is_empty()
        {
            out.push(message);
        }
    }
    out.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

fn legacy_source(backend: Option<&str>) -> String {
    backend
        .filter(|backend| !backend.trim().is_empty())
        .unwrap_or(LEGACY_SOURCE_LABEL)
        .to_owned()
}

fn normalize_legacy_timestamp_ms(raw: i64) -> i64 {
    if raw <= 0 {
        return SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
    }
    if raw < 10_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

fn parse_legacy_schedule_secs(raw: Option<&str>) -> u64 {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 3600;
    };
    let normalized = raw
        .strip_prefix("interval:")
        .or_else(|| raw.strip_prefix("every:"))
        .unwrap_or(raw)
        .trim()
        .to_ascii_lowercase();
    if let Ok(secs) = normalized.parse::<u64>() {
        return secs.max(1);
    }
    if let Some(num) = normalized
        .strip_suffix('s')
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        return num.max(1);
    }
    if let Some(num) = normalized
        .strip_suffix('m')
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        return num.saturating_mul(60).max(1);
    }
    if let Some(num) = normalized
        .strip_suffix('h')
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        return num.saturating_mul(3600).max(1);
    }
    if let Some(num) = normalized
        .strip_suffix('d')
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        return num.saturating_mul(86_400).max(1);
    }
    // Simple 5-field cron step in minutes (`*/N * * * *`)
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    if parts.len() == 5
        && let Some(mins) = parts[0]
            .strip_prefix("*/")
            .and_then(|v| v.parse::<u64>().ok())
        && parts[1] == "*"
    {
        return mins.saturating_mul(60).max(60);
    }
    3600
}

fn record_migration_run(
    product_store: &SqliteProductStore,
    report: &LegacyImportReport,
) -> ProductResult<()> {
    let report_json = serde_json::to_string(report).map_err(|err| ProductError::Unavailable {
        message: format!("failed to serialize migration run report: {err}"),
    })?;
    let db = product_store.db();
    let conn = db.lock();
    conn.execute(
        r#"INSERT INTO migration_runs
           (id, mode, legacy_db, product_db, status, started_at, finished_at, backup_path, report_json)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8)"#,
        params![
            report.run_id,
            report.mode,
            report.source_path,
            report.product_db,
            report.status,
            report.started_at,
            report.finished_at,
            report_json,
        ],
    )
    .map_err(|err| ProductError::Unavailable {
        message: format!("failed to insert migration_runs audit row: {err}"),
    })?;
    Ok(())
}

fn upsert_provenance_idempotent(
    product_store: &SqliteProductStore,
    record: &LegacySessionProvenance,
) -> ProductResult<bool> {
    let db = product_store.db();
    let conn = db.lock();
    let affected = conn
        .execute(
            r#"INSERT OR IGNORE INTO legacy_session_provenance
               (id, task_id, legacy_backend, legacy_session_id, disposition, compat_until, notes)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"#,
            params![
                record.id,
                record.task_id,
                record.legacy_backend,
                record.legacy_session_id,
                record.disposition,
                record.compat_until,
                record.notes,
            ],
        )
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to record legacy_session_provenance: {err}"),
        })?;
    Ok(affected > 0)
}

fn insert_aux_entity_idempotent(
    product_store: &SqliteProductStore,
    kind: &str,
    id: &str,
    payload: &serde_json::Value,
) -> ProductResult<bool> {
    let payload_json = serde_json::to_string(payload).map_err(|err| ProductError::Unavailable {
        message: format!("failed to serialize legacy entity `{kind}:{id}`: {err}"),
    })?;
    let db = product_store.db();
    let conn = db.lock();
    let affected = conn
        .execute(
            r#"INSERT OR IGNORE INTO product_entities(kind, id, payload_json, revision)
               VALUES (?1, ?2, ?3, 1)"#,
            params![kind, id, payload_json],
        )
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to insert legacy entity `{kind}:{id}`: {err}"),
        })?;
    Ok(affected > 0)
}

fn open_legacy_readonly(path: &Path) -> ProductResult<Connection> {
    if !path.exists() {
        return Err(ProductError::NotFound {
            entity: "legacy_db".to_owned(),
            id: path.display().to_string(),
        });
    }
    if !path.is_file() {
        return Err(ProductError::InvalidInput {
            field: "legacy_db_path".to_owned(),
            message: format!("`{}` is not a regular SQLite file", path.display()),
        });
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn =
        Connection::open_with_flags(path, flags).map_err(|err| ProductError::Unavailable {
            message: format!(
                "failed to open legacy database `{}` in read-only mode: {err}",
                path.display()
            ),
        })?;
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to enforce query_only on legacy database: {err}"),
        })?;
    Ok(conn)
}

fn read_legacy_snapshot(path: &Path) -> ProductResult<LegacySnapshot> {
    let conn = open_legacy_readonly(path)?;
    let tables = list_tables(&conn)?;
    let mut snapshot = LegacySnapshot {
        detected_tables: tables.iter().cloned().collect(),
        ..Default::default()
    };

    if tables.contains("projects") {
        snapshot.projects = read_legacy_projects(&conn, &mut snapshot.warnings)?;
    }
    if tables.contains("tasks") {
        snapshot.tasks = read_legacy_tasks(&conn, &mut snapshot.warnings)?;
    }
    if tables.contains("conversations") {
        snapshot.conversations = read_legacy_conversations(&conn, &mut snapshot.warnings)?;
    }
    for table in ["messages", "chat_messages", "conversation_messages"] {
        if tables.contains(table) {
            snapshot
                .messages
                .extend(read_legacy_messages(&conn, table, &mut snapshot.warnings)?);
        }
    }
    for table in ["memories", "memory_items", "user_memories"] {
        if tables.contains(table) {
            snapshot
                .memories
                .extend(read_legacy_memories(&conn, table, &mut snapshot.warnings)?);
        }
    }
    for table in ["automations", "workflows", "scheduled_tasks"] {
        if tables.contains(table) {
            snapshot.automations.extend(read_legacy_automations(
                &conn,
                table,
                &mut snapshot.warnings,
            )?);
        }
    }

    Ok(snapshot)
}

fn list_tables(conn: &Connection) -> ProductResult<BTreeSet<String>> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to inspect legacy sqlite_master: {err}"),
        })?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to read legacy table names: {err}"),
        })?;
    let mut set = BTreeSet::new();
    for row in rows {
        set.insert(row.map_err(|err| ProductError::Unavailable {
            message: format!("failed to decode legacy table name: {err}"),
        })?);
    }
    Ok(set)
}

fn table_columns(conn: &Connection, table: &str) -> ProductResult<BTreeSet<String>> {
    let sql = format!("PRAGMA table_info(\"{table}\")");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to inspect columns for legacy table `{table}`: {err}"),
        })?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to query columns for legacy table `{table}`: {err}"),
        })?;
    let mut cols = BTreeSet::new();
    for row in rows {
        cols.insert(row.map_err(|err| ProductError::Unavailable {
            message: format!("failed to decode column name for `{table}`: {err}"),
        })?);
    }
    Ok(cols)
}

fn pick_col<'a>(cols: &BTreeSet<String>, candidates: &[&'a str]) -> Option<&'a str> {
    candidates.iter().copied().find(|c| cols.contains(*c))
}

fn opt_text_expr(cols: &BTreeSet<String>, candidates: &[&str]) -> String {
    match pick_col(cols, candidates) {
        Some(col) => format!("CAST(\"{col}\" AS TEXT)"),
        None => "NULL".to_owned(),
    }
}

fn opt_int_expr(cols: &BTreeSet<String>, candidates: &[&str], default_val: i64) -> String {
    match pick_col(cols, candidates) {
        Some(col) => format!("COALESCE(CAST(\"{col}\" AS INTEGER), {default_val})"),
        None => default_val.to_string(),
    }
}

fn read_legacy_projects(
    conn: &Connection,
    warnings: &mut Vec<String>,
) -> ProductResult<Vec<LegacyProjectRow>> {
    let cols = table_columns(conn, "projects")?;
    let Some(id_col) = pick_col(&cols, &["id", "project_id"]) else {
        warnings.push("legacy `projects` table missing id column; skipped".to_owned());
        return Ok(Vec::new());
    };
    let name_expr = opt_text_expr(&cols, &["name", "title"]);
    let path_expr = opt_text_expr(&cols, &["workspace_path", "root_path", "path"]);
    let pinned_expr = opt_int_expr(&cols, &["pinned"], 0);
    let sort_expr = opt_int_expr(&cols, &["sort_order"], 0);
    let archive_expr = opt_text_expr(&cols, &["archive", "archived"]);

    let sql = format!(
        "SELECT CAST(\"{id_col}\" AS TEXT), {name_expr}, {path_expr}, {pinned_expr}, {sort_expr}, {archive_expr} FROM \"projects\""
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to query legacy projects: {err}"),
        })?;
    let rows = stmt
        .query_map([], |row| {
            let id: String = row.get(0)?;
            let name: Option<String> = row.get(1)?;
            let workspace_path: Option<String> = row.get(2)?;
            let pinned: i64 = row.get(3)?;
            let sort_order: i64 = row.get(4)?;
            let archive: Option<String> = row.get(5)?;
            Ok(LegacyProjectRow {
                id,
                name: name.unwrap_or_default(),
                workspace_path: workspace_path.filter(|s| !s.trim().is_empty()),
                pinned: pinned != 0,
                sort_order,
                archived: matches!(
                    archive.as_deref().map(str::trim),
                    Some("archived" | "1" | "true" | "TRUE")
                ),
            })
        })
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to read legacy projects: {err}"),
        })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|err| ProductError::Unavailable {
            message: format!("failed to decode legacy project: {err}"),
        })?);
    }
    Ok(out)
}

fn read_legacy_tasks(
    conn: &Connection,
    warnings: &mut Vec<String>,
) -> ProductResult<Vec<LegacyTaskRow>> {
    let cols = table_columns(conn, "tasks")?;
    let Some(id_col) = pick_col(&cols, &["id", "task_id"]) else {
        warnings.push("legacy `tasks` table missing id column; skipped".to_owned());
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT CAST(\"{id_col}\" AS TEXT), {}, {}, {}, {}, {}, {}, {}, {}, {} FROM \"tasks\"",
        opt_text_expr(&cols, &["project_id"]),
        opt_text_expr(&cols, &["title", "name"]),
        opt_int_expr(&cols, &["pinned"], 0),
        opt_int_expr(&cols, &["sort_order"], 0),
        opt_int_expr(&cols, &["archived"], 0),
        opt_int_expr(&cols, &["created_at"], 0),
        opt_int_expr(&cols, &["updated_at"], 0),
        opt_text_expr(&cols, &["legacy_source", "backend", "provider"]),
        opt_text_expr(
            &cols,
            &[
                "legacy_session_id",
                "session_id",
                "agent_session_id",
                "claude_session_id",
                "codex_session_id",
            ]
        ),
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to query legacy tasks: {err}"),
        })?;
    let rows = stmt
        .query_map([], |row| {
            Ok(LegacyTaskRow {
                id: row.get(0)?,
                project_id: row
                    .get::<_, Option<String>>(1)?
                    .filter(|s| !s.trim().is_empty()),
                title: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                pinned: row.get::<_, i64>(3)? != 0,
                sort_order: row.get(4)?,
                archived: row.get::<_, i64>(5)? != 0,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
                legacy_backend: row
                    .get::<_, Option<String>>(8)?
                    .filter(|s| !s.trim().is_empty()),
                legacy_session_id: row
                    .get::<_, Option<String>>(9)?
                    .filter(|s| !s.trim().is_empty()),
            })
        })
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to read legacy tasks: {err}"),
        })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|err| ProductError::Unavailable {
            message: format!("failed to decode legacy task: {err}"),
        })?);
    }
    Ok(out)
}

fn read_legacy_conversations(
    conn: &Connection,
    warnings: &mut Vec<String>,
) -> ProductResult<Vec<LegacyConversationRow>> {
    let cols = table_columns(conn, "conversations")?;
    let Some(id_col) = pick_col(&cols, &["id", "conversation_id"]) else {
        warnings.push("legacy `conversations` table missing id column; skipped".to_owned());
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT CAST(\"{id_col}\" AS TEXT), {}, {}, {}, {}, {}, {}, {} FROM \"conversations\"",
        opt_text_expr(&cols, &["project_id"]),
        opt_text_expr(&cols, &["task_id"]),
        opt_text_expr(&cols, &["title", "name"]),
        opt_int_expr(&cols, &["created_at"], 0),
        opt_int_expr(&cols, &["updated_at"], 0),
        opt_text_expr(&cols, &["legacy_source", "backend"]),
        opt_text_expr(
            &cols,
            &["legacy_session_id", "session_id", "agent_session_id"]
        ),
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to query legacy conversations: {err}"),
        })?;
    let rows = stmt
        .query_map([], |row| {
            Ok(LegacyConversationRow {
                id: row.get(0)?,
                project_id: row
                    .get::<_, Option<String>>(1)?
                    .filter(|s| !s.trim().is_empty()),
                task_id: row
                    .get::<_, Option<String>>(2)?
                    .filter(|s| !s.trim().is_empty()),
                title: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
                legacy_backend: row
                    .get::<_, Option<String>>(6)?
                    .filter(|s| !s.trim().is_empty()),
                legacy_session_id: row
                    .get::<_, Option<String>>(7)?
                    .filter(|s| !s.trim().is_empty()),
            })
        })
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to read legacy conversations: {err}"),
        })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|err| ProductError::Unavailable {
            message: format!("failed to decode legacy conversation: {err}"),
        })?);
    }
    Ok(out)
}

fn read_legacy_messages(
    conn: &Connection,
    table: &str,
    warnings: &mut Vec<String>,
) -> ProductResult<Vec<LegacyMessageRow>> {
    let cols = table_columns(conn, table)?;
    let Some(id_col) = pick_col(&cols, &["id", "message_id"]) else {
        warnings.push(format!("legacy `{table}` table missing id column; skipped"));
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT CAST(\"{id_col}\" AS TEXT), {}, {}, {}, {}, {} FROM \"{table}\"",
        opt_text_expr(&cols, &["conversation_id", "session_id"]),
        opt_text_expr(&cols, &["task_id"]),
        opt_text_expr(&cols, &["role", "sender"]),
        opt_text_expr(&cols, &["content", "body", "text"]),
        opt_int_expr(&cols, &["created_at", "timestamp"], 0),
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to query legacy messages `{table}`: {err}"),
        })?;
    let rows = stmt
        .query_map([], |row| {
            Ok(LegacyMessageRow {
                id: row.get(0)?,
                conversation_id: row
                    .get::<_, Option<String>>(1)?
                    .filter(|s| !s.trim().is_empty()),
                task_id: row
                    .get::<_, Option<String>>(2)?
                    .filter(|s| !s.trim().is_empty()),
                role: row
                    .get::<_, Option<String>>(3)?
                    .unwrap_or_else(|| "user".to_owned()),
                content: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                created_at: row.get(5)?,
            })
        })
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to read legacy messages `{table}`: {err}"),
        })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|err| ProductError::Unavailable {
            message: format!("failed to decode legacy message: {err}"),
        })?);
    }
    Ok(out)
}

fn read_legacy_memories(
    conn: &Connection,
    table: &str,
    warnings: &mut Vec<String>,
) -> ProductResult<Vec<LegacyMemoryRow>> {
    let cols = table_columns(conn, table)?;
    let Some(id_col) = pick_col(&cols, &["id", "memory_id"]) else {
        warnings.push(format!("legacy `{table}` table missing id column; skipped"));
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT CAST(\"{id_col}\" AS TEXT), {}, {}, {}, {}, {} FROM \"{table}\"",
        opt_text_expr(&cols, &["scope", "kind"]),
        opt_text_expr(&cols, &["key", "title", "name"]),
        opt_text_expr(&cols, &["content", "value", "summary", "body"]),
        opt_text_expr(&cols, &["project_id"]),
        opt_int_expr(&cols, &["created_at", "updated_at"], 0),
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to query legacy memories `{table}`: {err}"),
        })?;
    let rows = stmt
        .query_map([], |row| {
            Ok(LegacyMemoryRow {
                id: row.get(0)?,
                scope: row
                    .get::<_, Option<String>>(1)?
                    .unwrap_or_else(|| "global".to_owned()),
                key: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                content: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                project_id: row
                    .get::<_, Option<String>>(4)?
                    .filter(|s| !s.trim().is_empty()),
                created_at: row.get(5)?,
            })
        })
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to read legacy memories `{table}`: {err}"),
        })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|err| ProductError::Unavailable {
            message: format!("failed to decode legacy memory: {err}"),
        })?);
    }
    Ok(out)
}

fn read_legacy_automations(
    conn: &Connection,
    table: &str,
    warnings: &mut Vec<String>,
) -> ProductResult<Vec<LegacyAutomationRow>> {
    let cols = table_columns(conn, table)?;
    let Some(id_col) = pick_col(&cols, &["id", "automation_id", "workflow_id"]) else {
        warnings.push(format!("legacy `{table}` table missing id column; skipped"));
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT CAST(\"{id_col}\" AS TEXT), {}, {}, {}, {}, {} FROM \"{table}\"",
        opt_text_expr(&cols, &["name", "title"]),
        opt_text_expr(&cols, &["enabled", "status"]),
        opt_text_expr(
            &cols,
            &["schedule", "cron", "cron_expression", "interval_secs"]
        ),
        opt_text_expr(&cols, &["prompt", "command", "definition_ref"]),
        opt_text_expr(&cols, &["project_id"]),
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to query legacy automations `{table}`: {err}"),
        })?;
    let rows = stmt
        .query_map([], |row| {
            let status_raw: Option<String> = row.get(2)?;
            let enabled = !matches!(
                status_raw.as_deref().map(str::trim),
                Some("0" | "false" | "FALSE" | "disabled" | "draft")
            );
            Ok(LegacyAutomationRow {
                id: row.get(0)?,
                name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                enabled,
                schedule: row
                    .get::<_, Option<String>>(3)?
                    .filter(|s| !s.trim().is_empty()),
                prompt: row
                    .get::<_, Option<String>>(4)?
                    .filter(|s| !s.trim().is_empty()),
                project_id: row
                    .get::<_, Option<String>>(5)?
                    .filter(|s| !s.trim().is_empty()),
            })
        })
        .map_err(|err| ProductError::Unavailable {
            message: format!("failed to read legacy automations `{table}`: {err}"),
        })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|err| ProductError::Unavailable {
            message: format!("failed to decode legacy automation: {err}"),
        })?);
    }
    Ok(out)
}

fn generate_run_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = NEXT_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("mig-{ms}-{seq}")
}

fn now_iso_timestamp() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("unix_ms:{ms}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HomeWriter, LiliaDataPaths, WriterRole};
    use std::fs;
    use tempfile::tempdir;

    fn create_realistic_legacy_db(path: &Path) {
        let conn = Connection::open(path).expect("create legacy db");
        conn.execute_batch(
            r#"
            CREATE TABLE projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                workspace_path TEXT,
                pinned INTEGER DEFAULT 0,
                sort_order INTEGER DEFAULT 0,
                archive TEXT DEFAULT 'active'
            );
            CREATE TABLE tasks (
                id TEXT PRIMARY KEY,
                project_id TEXT,
                title TEXT NOT NULL,
                description TEXT,
                status TEXT DEFAULT 'waiting',
                priority TEXT DEFAULT 'high',
                legacy_source TEXT,
                session_id TEXT,
                created_at INTEGER DEFAULT 1700000000000,
                updated_at INTEGER DEFAULT 1700000005000
            );
            CREATE TABLE conversations (
                id TEXT PRIMARY KEY,
                project_id TEXT,
                task_id TEXT,
                title TEXT NOT NULL,
                status TEXT DEFAULT 'active',
                backend TEXT,
                session_id TEXT,
                created_at INTEGER DEFAULT 1700000000000,
                updated_at INTEGER DEFAULT 1700000001000
            );
            CREATE TABLE messages (
                id TEXT PRIMARY KEY,
                conversation_id TEXT,
                task_id TEXT,
                role TEXT,
                content TEXT,
                created_at INTEGER
            );
            CREATE TABLE memories (
                id TEXT PRIMARY KEY,
                scope TEXT,
                key TEXT,
                content TEXT,
                project_id TEXT,
                created_at INTEGER
            );
            CREATE TABLE automations (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                enabled INTEGER DEFAULT 1,
                schedule TEXT,
                prompt TEXT,
                project_id TEXT
            );

            INSERT INTO projects VALUES ('proj-legacy-1', 'Legacy Core', 'C:\legacy\core', 1, 0, 'active');
            INSERT INTO tasks VALUES ('task-legacy-1', 'proj-legacy-1', 'Migrate auth', 'Move to HMAC', 'done', 'high', 'codex', 'codex-sess-99', 1700000000000, 1700000005000);
            INSERT INTO tasks VALUES ('task-legacy-2', 'proj-legacy-1', 'Audit logs', NULL, 'waiting', 'normal', 'claude', 'claude-sess-42', 1700000006000, 1700000007000);
            INSERT INTO conversations VALUES ('conv-legacy-1', 'proj-legacy-1', 'task-legacy-1', 'Auth Discussion', 'closed', 'codex', 'codex-conv-99', 1700000000000, 1700000001000);
            INSERT INTO messages VALUES ('msg-1', 'conv-legacy-1', 'task-legacy-1', 'user', 'Check auth', 1700000000100);
            INSERT INTO messages VALUES ('msg-2', 'conv-legacy-1', 'task-legacy-1', 'assistant', 'Done', 1700000000200);
            INSERT INTO memories VALUES ('mem-1', 'project', 'style', 'Use rustfmt 2024', 'proj-legacy-1', 1700000000300);
            INSERT INTO automations VALUES ('auto-1', 'Nightly Check', 1, 'interval:3600', 'Run verify', 'proj-legacy-1');
            "#,
        )
        .expect("seed legacy db");
    }

    #[test]
    fn preview_and_execute_legacy_import_is_idempotent_records_audit_and_leaves_source_untouched() {
        let dir = tempdir().expect("tempdir");
        let legacy_path = dir.path().join("lilia.db");
        create_realistic_legacy_db(&legacy_path);

        let before_bytes = fs::read(&legacy_path).expect("read legacy bytes before");
        let before_mtime = fs::metadata(&legacy_path)
            .expect("metadata before")
            .modified()
            .expect("mtime before");

        // 1. Read-only preview
        let preview = preview_legacy_import(&legacy_path).expect("preview legacy");
        assert_eq!(preview.counts.projects, 1);
        assert_eq!(preview.counts.tasks, 2);
        assert_eq!(preview.counts.conversations, 1);
        assert_eq!(preview.counts.messages, 2);
        assert_eq!(preview.counts.memories, 1);
        assert_eq!(preview.counts.automations, 1);
        assert!(preview.detected_tables.contains(&"projects".to_owned()));
        assert!(preview.detected_tables.contains(&"automations".to_owned()));

        // 2. First explicit execution
        let writer = HomeWriter::acquire(
            &LiliaDataPaths::from_home(dir.path().join("home")),
            WriterRole::Desktop,
        )
        .expect("writer");
        let store = SqliteProductStore::open(&writer).expect("open product store");
        let first = execute_legacy_import(&store, &legacy_path).expect("first execute");
        assert_eq!(first.status, "completed");
        assert_eq!(first.imported.projects, 1);
        assert_eq!(first.imported.tasks, 2);
        assert_eq!(first.imported.conversations, 1);
        assert_eq!(first.imported.messages, 2);
        assert_eq!(first.imported.memories, 1);
        assert_eq!(first.imported.automations, 1);
        assert_eq!(first.imported.provenance_records, 2);
        assert_eq!(first.skipped_existing.tasks, 0);

        let projects = store.list_projects().expect("list projects");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "Legacy Core");

        let conversations = store.list_conversations().expect("list conversations");
        let imported_ids = conversations
            .iter()
            .map(|conversation| (conversation.id.as_str(), conversation.archived))
            .collect::<Vec<_>>();
        assert_eq!(
            imported_ids,
            [("task-legacy-1", false), ("task-legacy-2", false)]
        );
        assert!(store.list_tasks().expect("list tasks").is_empty());
        let messages = list_legacy_messages_for_conversation(&store, "task-legacy-1").unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|message| message.id.as_str())
                .collect::<Vec<_>>(),
            ["msg-1", "msg-2"]
        );

        let workflows = store
            .list_entities(ProductEntityKind::Workflow)
            .expect("list workflows");
        assert_eq!(workflows.len(), 1);

        let id = lilia_contracts::MemoryId::new("mem-1").unwrap();
        let memory = store.get_memory(&id).unwrap();
        assert_eq!(memory.content.text, "Use rustfmt 2024");
        assert_eq!(memory.origin, MemoryAuthor::Imported);
        assert!(memory.always);
        // What the user makes of it survives another import.
        let edited = lilia_contracts::ProductMemory {
            state: lilia_contracts::MemoryState::Disabled,
            ..memory.clone()
        };
        let edited = store
            .transact(|tx| tx.update_memory(edited.clone(), memory.revision, None))
            .unwrap();

        let provenance = store
            .list_legacy_session_provenance()
            .expect("list provenance");
        assert_eq!(provenance.len(), 2);
        assert!(
            provenance
                .iter()
                .any(|p| p.legacy_backend == "codex" && p.legacy_session_id == "codex-sess-99")
        );

        // 3. Re-import must be 100% idempotent (zero duplicates, all skipped)
        let second = execute_legacy_import(&store, &legacy_path).expect("second execute");
        assert_eq!(second.status, "completed");
        assert_eq!(second.imported.projects, 0);
        assert_eq!(second.imported.tasks, 0);
        assert_eq!(second.imported.conversations, 0);
        assert_eq!(second.imported.messages, 0);
        assert_eq!(second.imported.memories, 0);
        assert_eq!(store.get_memory(&id).unwrap(), edited);
        assert_eq!(second.imported.automations, 0);
        assert_eq!(second.skipped_existing.projects, 1);
        assert_eq!(second.skipped_existing.tasks, 2);
        assert_eq!(second.skipped_existing.conversations, 1);
        assert_eq!(
            store.list_conversations().expect("after reimport"),
            conversations
        );

        // 4. Durable migration_runs audit log records both runs
        let runs = list_migration_runs(&store).expect("list migration runs");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].status, "completed");
        assert_eq!(runs[1].status, "completed");
        assert_eq!(runs[1].counts.tasks, 2);

        // 5. Legacy DB file bytes and mtime remain completely untouched!
        let after_bytes = fs::read(&legacy_path).expect("read legacy bytes after");
        let after_mtime = fs::metadata(&legacy_path)
            .expect("metadata after")
            .modified()
            .expect("mtime after");
        assert_eq!(
            before_bytes, after_bytes,
            "legacy DB bytes must never be altered"
        );
        assert_eq!(
            before_mtime, after_mtime,
            "legacy DB mtime must never be altered"
        );
    }

    #[test]
    fn preview_and_import_handle_partial_or_empty_legacy_schema_gracefully() {
        let dir = tempdir().expect("tempdir");
        let legacy_path = dir.path().join("partial.db");
        let conn = Connection::open(&legacy_path).expect("create empty db");
        conn.execute_batch("CREATE TABLE notes (id TEXT PRIMARY KEY);")
            .expect("create unrelated table");
        drop(conn);

        let preview = preview_legacy_import(&legacy_path).expect("preview partial");
        assert_eq!(preview.counts, LegacyImportCounts::default());

        let store = SqliteProductStore::open_in_memory().expect("in-memory store");
        let report = execute_legacy_import(&store, &legacy_path).expect("execute partial");
        assert_eq!(report.status, "completed");
        assert_eq!(report.imported, LegacyImportCounts::default());
        assert_eq!(list_migration_runs(&store).expect("runs").len(), 1);
    }

    #[test]
    fn a_legacy_conversation_without_a_task_is_archived_and_shows_its_messages() {
        let dir = tempdir().expect("tempdir");
        let legacy_path = dir.path().join("lilia.db");
        create_realistic_legacy_db(&legacy_path);
        Connection::open(&legacy_path)
            .unwrap()
            .execute_batch(
                "INSERT INTO conversations(id, project_id, task_id, title)
                 VALUES ('conv-loose', 'proj-legacy-1', 'missing', 'Loose');
                 INSERT INTO messages VALUES ('msg-3', 'conv-loose', NULL, 'user', 'Alone', 5);
                 INSERT INTO messages VALUES ('msg-4', 'conv-legacy-1', NULL, 'user', 'Linked', 6);",
            )
            .unwrap();
        let store = SqliteProductStore::open_in_memory().unwrap();

        execute_legacy_import(&store, &legacy_path).unwrap();

        let loose = store
            .get_conversation(&ConversationId::new("conv-loose").unwrap())
            .unwrap();
        assert!(loose.archived);
        assert_eq!(loose.task_id, None);
        let contents = |id: &str| {
            list_legacy_messages_for_conversation(&store, id)
                .unwrap()
                .into_iter()
                .map(|message| message.content)
                .collect::<Vec<_>>()
        };
        assert_eq!(contents("conv-loose"), ["Alone"]);
        assert_eq!(contents("task-legacy-1"), ["Linked", "Check auth", "Done"]);
        assert!(contents("conv-legacy-1").is_empty());
    }

    #[test]
    fn rows_without_a_project_and_unreadable_conversations_do_not_stop_an_import() {
        let dir = tempdir().expect("tempdir");
        let legacy_path = dir.path().join("lilia.db");
        create_realistic_legacy_db(&legacy_path);
        Connection::open(&legacy_path)
            .unwrap()
            .execute_batch(
                "UPDATE tasks SET project_id = NULL WHERE id = 'task-legacy-1';
                 UPDATE tasks SET project_id = 'gone' WHERE id = 'task-legacy-2';",
            )
            .unwrap();
        let store = SqliteProductStore::open_in_memory().unwrap();

        let first = execute_legacy_import(&store, &legacy_path).unwrap();

        assert_eq!(first.imported.tasks, 2);
        for conversation in store.list_conversations().unwrap() {
            assert_eq!(conversation.project_id, default_workspace_project_id());
        }

        store
            .db()
            .lock()
            .execute(
                "UPDATE conversations SET revision = 0 WHERE id = 'task-legacy-1'",
                [],
            )
            .unwrap();
        let second = execute_legacy_import(&store, &legacy_path).unwrap();
        assert_eq!(second.imported.tasks, 0);
        assert_eq!(second.skipped_existing.tasks, 2);
    }

    #[test]
    fn imported_messages_keep_their_stored_json() {
        let stored = serde_json::json!({
            "id": "message-1",
            "conversationId": "conversation-1",
            "taskId": "task-1",
            "role": "user",
            "content": "Hello",
            "createdAt": 1
        });

        let message: LegacyImportedMessage = serde_json::from_value(stored.clone()).unwrap();

        assert_eq!(message.conversation_id.as_deref(), Some("conversation-1"));
        assert_eq!(message.task_id.as_deref(), Some("task-1"));
        assert_eq!(serde_json::to_value(message).unwrap(), stored);
    }
}
