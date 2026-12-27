//! Schema of `product.db`: its version guards and the upgrade from every released version.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use lilia_contracts::{
    ConversationWorkspace, DEFAULT_WORKSPACE_PROJECT_ID, DEFAULT_WORKSPACE_PROJECT_NAME,
};

use crate::{DbError, HomeWriter, open_owned_for_reading};

pub const PRODUCT_SCHEMA_VERSION: i64 = 14;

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

/// Version 8 separates conversations from tasks. Every task so far was a conversation, so its row
/// moves to `conversations` under the same id and the task list starts empty. The tables that
/// referred to it are rebuilt because SQLite cannot change a foreign key in place.
const CONVERSATIONS_V8: &str = r#"
CREATE TABLE conversations (
  id TEXT PRIMARY KEY NOT NULL,
  project_id TEXT NOT NULL,
  task_id TEXT,
  title TEXT NOT NULL,
  pinned INTEGER NOT NULL DEFAULT 0,
  sort_order INTEGER NOT NULL DEFAULT 0,
  archived INTEGER NOT NULL DEFAULT 0,
  labels_json TEXT NOT NULL DEFAULT '[]',
  forked_from TEXT,
  workspace_json TEXT NOT NULL,
  interrupted_at INTEGER,
  legacy_source TEXT,
  created_at INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL DEFAULT 0,
  revision INTEGER NOT NULL DEFAULT 1,
  FOREIGN KEY (project_id) REFERENCES projects(id),
  FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE SET NULL
);
CREATE INDEX idx_conversations_project ON conversations(project_id);
CREATE INDEX idx_conversations_task ON conversations(task_id);
"#;

const TASK_ROWS_TO_CONVERSATIONS_V8: &str = r#"
INSERT INTO conversations(
  id, project_id, title, pinned, sort_order, archived, labels_json, workspace_json,
  interrupted_at, legacy_source, created_at, updated_at, revision
)
SELECT
  id,
  CASE WHEN project_id IN (SELECT id FROM projects) THEN project_id ELSE ?1 END,
  title, pinned, sort_order, archived, tags_json, ?2,
  interrupted_at, legacy_source, created_at, updated_at, revision
FROM tasks
"#;

const REFERENCES_TO_CONVERSATIONS_V8: &str = r#"
CREATE TABLE agent_session_bindings_v8 (
  binding_id TEXT PRIMARY KEY NOT NULL,
  conversation_id TEXT NOT NULL,
  agent_session TEXT NOT NULL,
  profile_id TEXT,
  revision INTEGER NOT NULL DEFAULT 1,
  FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);
INSERT INTO agent_session_bindings_v8(
  binding_id, conversation_id, agent_session, profile_id, revision
)
SELECT binding_id, task_id, agent_session, profile_id, revision
FROM agent_session_bindings
WHERE task_id IN (SELECT id FROM conversations)
ORDER BY rowid;
DROP TABLE agent_session_bindings;
ALTER TABLE agent_session_bindings_v8 RENAME TO agent_session_bindings;

CREATE TABLE product_task_handoffs_v8 (
  handoff_id TEXT PRIMARY KEY NOT NULL,
  conversation_id TEXT NOT NULL UNIQUE,
  payload_json TEXT NOT NULL,
  accepted_at INTEGER NOT NULL,
  FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);
INSERT INTO product_task_handoffs_v8(handoff_id, conversation_id, payload_json, accepted_at)
SELECT handoff_id, task_id, payload_json, accepted_at
FROM product_task_handoffs
WHERE task_id IN (SELECT id FROM conversations)
ORDER BY rowid;
DROP TABLE product_task_handoffs;
ALTER TABLE product_task_handoffs_v8 RENAME TO product_task_handoffs;
"#;

const TASKS_V8: &str = r#"
DROP TABLE task_dependencies;
DROP TABLE tasks;
CREATE TABLE tasks (
  id TEXT PRIMARY KEY NOT NULL,
  project_id TEXT NOT NULL,
  title TEXT NOT NULL,
  description TEXT,
  status TEXT NOT NULL DEFAULT 'todo',
  priority TEXT NOT NULL DEFAULT 'normal',
  assignment_id TEXT,
  completion_criteria_json TEXT NOT NULL DEFAULT '[]',
  milestone_id TEXT,
  workflow_id TEXT,
  agent_profile_id TEXT,
  blocked_reason TEXT,
  sort_order INTEGER NOT NULL DEFAULT 0,
  archived INTEGER NOT NULL DEFAULT 0,
  tags_json TEXT NOT NULL DEFAULT '[]',
  created_at INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL DEFAULT 0,
  revision INTEGER NOT NULL DEFAULT 1,
  FOREIGN KEY (project_id) REFERENCES projects(id)
);
CREATE INDEX idx_tasks_project ON tasks(project_id);
CREATE TABLE task_dependencies (
  task_id TEXT NOT NULL,
  depends_on_id TEXT NOT NULL,
  PRIMARY KEY (task_id, depends_on_id),
  FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE,
  FOREIGN KEY (depends_on_id) REFERENCES tasks(id) ON DELETE CASCADE
);

DELETE FROM product_entities WHERE kind = 'assignment';
DELETE FROM product_command_results;
ALTER TABLE product_events ADD COLUMN actor_json TEXT;
ALTER TABLE product_events ADD COLUMN occurred_at INTEGER;
ALTER TABLE product_events ADD COLUMN caused_by_run TEXT;
UPDATE product_events SET entity = 'conversation' WHERE entity = 'task';
"#;

const MIGRATION_V9: &str = r#"
ALTER TABLE tasks ADD COLUMN remind_when_ready INTEGER NOT NULL DEFAULT 1;
ALTER TABLE tasks ADD COLUMN ready_notice INTEGER NOT NULL DEFAULT 0;
UPDATE tasks SET ready_notice = 1 WHERE id IN (
  SELECT task_id FROM task_dependencies
  JOIN tasks AS dependency ON dependency.id = depends_on_id
  WHERE dependency.status <> 'done'
);
"#;

/// Nobody recorded which earlier failures the user knows, so only the interruptions, which are
/// announced until the conversation goes on, stay news.
const MIGRATION_V10: &str = r#"
ALTER TABLE conversations ADD COLUMN failure_seen INTEGER NOT NULL DEFAULT 0;
UPDATE conversations SET failure_seen = 1 WHERE interrupted_at IS NULL;
CREATE TABLE replaced_agent_sessions (
  conversation_id TEXT NOT NULL,
  agent_session TEXT NOT NULL,
  PRIMARY KEY (conversation_id, agent_session),
  FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);
"#;

/// Runs and their steps. Until version 10 a run was an entity, which stayed `running` when the
/// program ended, and what it brought was only in the log, a table of the harness.
const MIGRATION_V11: &str = r#"
CREATE TABLE workflow_versions (
  workflow_id TEXT NOT NULL,
  version INTEGER NOT NULL,
  definition_json TEXT NOT NULL,
  PRIMARY KEY (workflow_id, version)
);
CREATE TABLE workflow_runs (
  id TEXT PRIMARY KEY NOT NULL,
  workflow_id TEXT NOT NULL,
  workflow_version INTEGER NOT NULL,
  name TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'interrupted',
  project_id TEXT,
  task_id TEXT,
  permission_mode TEXT,
  cost_limit_cents INTEGER,
  agents_json TEXT NOT NULL DEFAULT '{}',
  chain_depth INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX workflow_runs_of_workflow ON workflow_runs(workflow_id);
CREATE TABLE workflow_steps (
  sequence INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id TEXT NOT NULL,
  step_id TEXT NOT NULL,
  attempt INTEGER NOT NULL,
  status TEXT NOT NULL,
  conversation_id TEXT,
  agent_session TEXT,
  turn_id TEXT,
  started_at INTEGER NOT NULL,
  finished_at INTEGER,
  summary TEXT NOT NULL DEFAULT '',
  error TEXT,
  waits_for TEXT,
  due_at INTEGER,
  problems INTEGER,
  comment TEXT,
  goes_to TEXT,
  cost_before INTEGER,
  cost INTEGER,
  UNIQUE (run_id, step_id, attempt),
  FOREIGN KEY (run_id) REFERENCES workflow_runs(id) ON DELETE CASCADE
);
CREATE INDEX workflow_steps_of_conversation ON workflow_steps(conversation_id);

-- What an event is to start, and by which run it was started.
CREATE TABLE workflow_triggers (
  workflow_id TEXT NOT NULL,
  event_sequence INTEGER NOT NULL,
  task_id TEXT NOT NULL,
  chain_depth INTEGER NOT NULL,
  run_id TEXT,
  PRIMARY KEY (workflow_id, event_sequence, task_id)
);
-- The last event that was looked at for that.
CREATE TABLE workflow_event_cursor (sequence INTEGER NOT NULL);
INSERT INTO workflow_event_cursor SELECT COALESCE(MAX(sequence), 0) FROM product_events;
ALTER TABLE product_events ADD COLUMN signals_json TEXT;
ALTER TABLE conversations ADD COLUMN workflow_run_id TEXT;

CREATE TEMP TABLE old_runs AS
SELECT rowid AS position, id,
       json_extract(payload_json, '$.value.workflowId') AS workflow_id,
       json_extract(payload_json, '$.value.workflowVersion') AS version,
       json_extract(payload_json, '$.value.status') AS status,
       json_extract(payload_json, '$.value.conversationId') AS conversation_id,
       json_extract(payload_json, '$.value.agentSession') AS agent_session
FROM product_entities
WHERE kind = 'workflow_run' AND json_valid(payload_json);

INSERT INTO workflow_runs(id, workflow_id, workflow_version)
SELECT run_id, automation_id, COALESCE(version, 0)
FROM automation_run_logs LEFT JOIN old_runs ON id = run_id
ORDER BY started_at_ms, run_id;
INSERT INTO workflow_steps(
  run_id, step_id, attempt, status, conversation_id, agent_session, started_at, finished_at,
  summary, error
)
SELECT run_id, 'agent', 1,
       CASE COALESCE(run_status, log.status)
         WHEN 'waiting_approval' THEN 'waiting'
         WHEN 'waiting' THEN 'waiting'
         WHEN 'completed' THEN 'completed'
         WHEN 'cancelled' THEN 'cancelled'
         ELSE 'failed'
       END,
       log.conversation_id, agent_session, started_at_ms, finished_at_ms, summary, error
FROM automation_run_logs AS log LEFT JOIN old_runs ON id = run_id
ORDER BY started_at_ms, run_id;

-- What is not in the log ended with the program or could not be written. Its times are unknown. The
-- newest run of a workflow that is still due may have started when that was due; its conversation
-- will tell.
CREATE TEMP TABLE unlogged_runs AS
SELECT run.*, due.at AS due_at
FROM old_runs AS run
JOIN product_entities AS workflow ON workflow.kind = 'workflow' AND workflow.id = run.workflow_id
LEFT JOIN (
  SELECT id,
         CASE WHEN json_valid(definition) THEN json_extract(definition, '$.next_run_at_ms') END AS at
  FROM (
    SELECT id,
           CASE WHEN json_valid(payload_json)
             THEN json_extract(payload_json, '$.value.definitionRef')
           END AS definition
    FROM product_entities WHERE kind = 'workflow'
  )
) AS due
  ON due.id = run.workflow_id
  AND due.at <= CAST(strftime('%s', 'now') AS INTEGER) * 1000
  AND run.status = 'running'
  AND run.position = (
    SELECT MAX(position) FROM old_runs WHERE workflow_id = run.workflow_id
  )
WHERE run.id NOT IN (SELECT id FROM workflow_runs);
INSERT INTO workflow_runs(id, workflow_id, workflow_version)
SELECT id, workflow_id, COALESCE(version, 0) FROM unlogged_runs ORDER BY position;
INSERT INTO workflow_steps(
  run_id, step_id, attempt, status, conversation_id, agent_session, started_at
)
SELECT id, 'agent', 1,
       CASE
         WHEN due_at IS NOT NULL THEN 'running'
         WHEN status = 'waiting_approval' THEN 'waiting'
         WHEN status IN ('waiting', 'completed', 'cancelled', 'failed') THEN status
         ELSE 'interrupted'
       END,
       conversation_id, agent_session, COALESCE(due_at, 0)
FROM unlogged_runs ORDER BY position;

UPDATE workflow_steps SET waits_for = 'answer' WHERE status = 'waiting';
UPDATE workflow_runs SET
  status = (SELECT step.status FROM workflow_steps AS step WHERE step.run_id = workflow_runs.id),
  name = COALESCE((
    SELECT CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.value.name') END
    FROM product_entities WHERE kind = 'workflow' AND id = workflow_id
  ), '');

DROP TABLE unlogged_runs;
DROP TABLE old_runs;
DROP TABLE automation_run_logs;
DROP TABLE IF EXISTS automation_leases;
DELETE FROM product_entities WHERE kind = 'workflow_run';
"#;

/// Version 11 had no use for triggers yet and did not say in its events what they are to start.
const MIGRATION_V12: &str = r#"
ALTER TABLE workflow_steps ADD COLUMN at_most_mode TEXT;
ALTER TABLE workflow_runs ADD COLUMN step_agents_json TEXT NOT NULL DEFAULT '{}';
DROP TABLE workflow_triggers;
CREATE TABLE workflow_triggers (
  workflow_id TEXT NOT NULL,
  event_sequence INTEGER NOT NULL,
  task_id TEXT NOT NULL,
  chain_depth INTEGER NOT NULL,
  origin TEXT NOT NULL,
  is_refused INTEGER NOT NULL,
  run_id TEXT,
  PRIMARY KEY (workflow_id, event_sequence, task_id)
);
CREATE INDEX workflow_triggers_of_origin ON workflow_triggers(origin);
CREATE INDEX workflow_triggers_of_run ON workflow_triggers(run_id);
UPDATE workflow_event_cursor
SET sequence = MAX(sequence, (SELECT COALESCE(MAX(sequence), 0) FROM product_events));
"#;

/// The rows of the kind `project_asset` in `product_entities` stay and are no longer read: only a
/// reference was kept there, and no program was found that wrote any.
const MIGRATION_V13: &str = r#"
CREATE TABLE project_assets (
  id TEXT PRIMARY KEY NOT NULL,
  project_id TEXT NOT NULL REFERENCES projects(id),
  usage TEXT NOT NULL,
  sort_order INTEGER NOT NULL,
  revision INTEGER NOT NULL
);
CREATE INDEX project_assets_of_project ON project_assets(project_id, sort_order);
CREATE TABLE project_asset_versions (
  asset_id TEXT NOT NULL REFERENCES project_assets(id) ON DELETE CASCADE,
  number INTEGER NOT NULL,
  content_json TEXT NOT NULL,
  author_json TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  restored_from INTEGER,
  PRIMARY KEY (asset_id, number)
);
ALTER TABLE tasks ADD COLUMN principle_ids_json TEXT NOT NULL DEFAULT '[]';
CREATE TABLE milestone_notes (
  milestone_id TEXT PRIMARY KEY NOT NULL,
  text TEXT NOT NULL,
  milestone_state TEXT NOT NULL,
  conversation_id TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE milestone_note_tasks (
  milestone_id TEXT NOT NULL REFERENCES milestone_notes(milestone_id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  task_id TEXT NOT NULL,
  title TEXT NOT NULL,
  state TEXT NOT NULL,
  PRIMARY KEY (milestone_id, position)
);
"#;

/// Until version 13 the harness created the memories when it first opened a home, at first without
/// the last two columns, and the import of a legacy database could create them before that.
const MEMORIES_UNTIL_V13: &str = r#"
CREATE TABLE IF NOT EXISTS product_memories (
  id TEXT PRIMARY KEY NOT NULL,
  scope TEXT NOT NULL,
  project_id TEXT,
  conversation_id TEXT,
  title TEXT NOT NULL,
  content TEXT NOT NULL,
  tags_json TEXT NOT NULL DEFAULT '[]',
  source TEXT NOT NULL DEFAULT 'manual',
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  last_accessed_at INTEGER,
  hit_count INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_product_memories_scope_project
  ON product_memories(scope, project_id, updated_at_ms DESC);
"#;

/// What a memory said before is unknown, so its first version is what it says now. Those that were
/// not extracted took part in every conversation and stay that way. `last_accessed_at` and
/// `hit_count` counted mere searches as well and are no longer used.
///
/// Memories used to name the conversation they came from, whatever their scope. That belongs to the
/// version; the memory itself only says where it applies.
///
/// The index holds the active memories and follows the table by itself.
const MIGRATION_V14: &str = r#"
ALTER TABLE product_memories ADD COLUMN version INTEGER NOT NULL DEFAULT 1;
ALTER TABLE product_memories ADD COLUMN revision INTEGER NOT NULL DEFAULT 1;
ALTER TABLE product_memories ADD COLUMN state TEXT NOT NULL DEFAULT 'active';
ALTER TABLE product_memories ADD COLUMN always INTEGER NOT NULL DEFAULT 0;
ALTER TABLE product_memories ADD COLUMN feedback TEXT NOT NULL DEFAULT 'none';
ALTER TABLE product_memories ADD COLUMN merged_into TEXT;
ALTER TABLE product_memories ADD COLUMN kept_apart_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE product_memories ADD COLUMN provided_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE product_memories ADD COLUMN last_provided_at INTEGER;
ALTER TABLE product_memories ADD COLUMN counted_since INTEGER NOT NULL DEFAULT 0;
ALTER TABLE product_memories ADD COLUMN kept_at INTEGER;
UPDATE product_memories SET
  always = lower(trim(source)) NOT IN ('auto_extracted', 'auto'),
  counted_since = CAST(strftime('%s', 'now') AS INTEGER) * 1000;
UPDATE product_memories SET source = 'imported'
WHERE always AND id IN (SELECT id FROM product_entities WHERE kind = 'legacy_memory');

CREATE TABLE product_memory_versions (
  memory_id TEXT NOT NULL REFERENCES product_memories(id) ON DELETE CASCADE,
  number INTEGER NOT NULL,
  title TEXT NOT NULL,
  content TEXT NOT NULL,
  tags_json TEXT NOT NULL,
  author TEXT NOT NULL,
  conversation_id TEXT,
  created_at INTEGER NOT NULL,
  restored_from INTEGER,
  merged_json TEXT NOT NULL DEFAULT '[]',
  PRIMARY KEY (memory_id, number)
);
INSERT INTO product_memory_versions(
  memory_id, number, title, content, tags_json, author, conversation_id, created_at
)
SELECT id, 1, title, content, tags_json, source, conversation_id, updated_at_ms
FROM product_memories;
UPDATE product_memories SET scope = CASE
  WHEN lower(trim(scope)) = 'project' THEN 'project'
  WHEN lower(trim(scope)) IN ('conversation', 'task') THEN 'conversation'
  ELSE 'global' END;
UPDATE product_memories SET conversation_id = NULL WHERE scope <> 'conversation';
UPDATE product_memories SET project_id = NULL WHERE scope = 'global';

CREATE VIRTUAL TABLE product_memory_index
USING fts5(id UNINDEXED, title, content, tags, tokenize = 'unicode61');
INSERT INTO product_memory_index(id, title, content, tags)
SELECT id, title, content, tags_json FROM product_memories;
CREATE TRIGGER product_memory_index_insert AFTER INSERT ON product_memories
WHEN new.state = 'active' BEGIN
  INSERT INTO product_memory_index(id, title, content, tags)
  VALUES (new.id, new.title, new.content, new.tags_json);
END;
CREATE TRIGGER product_memory_index_update
AFTER UPDATE OF id, title, content, tags_json, state ON product_memories BEGIN
  DELETE FROM product_memory_index WHERE id = old.id;
  INSERT INTO product_memory_index(id, title, content, tags)
  SELECT new.id, new.title, new.content, new.tags_json WHERE new.state = 'active';
END;
CREATE TRIGGER product_memory_index_delete AFTER DELETE ON product_memories BEGIN
  DELETE FROM product_memory_index WHERE id = old.id;
END;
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

pub(crate) fn read_schema_version(conn: &Connection) -> Result<i64, DbError> {
    let read = || {
        if !has_table(conn, "schema_migrations")? {
            return Ok(0);
        }
        conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
    };
    read().map_err(|error| DbError::storage("read product schema version", error))
}

/// Brings the database to [`PRODUCT_SCHEMA_VERSION`] in one transaction: it either has the new
/// schema afterwards or is exactly as before. `path` is the file behind `conn`, if there is one; a
/// copy of its previous contents then stays next to it.
pub(crate) fn upgrade(conn: &Connection, path: Option<&Path>) -> Result<(), DbError> {
    let current = read_schema_version(conn)?;
    if current >= PRODUCT_SCHEMA_VERSION {
        return Ok(());
    }
    let backup = match path {
        Some(path) if current > 0 => Some(Backup::write(conn, path, current)?),
        _ => None,
    };
    // Dropping the old tables must not cascade. SQLite ignores this inside a transaction.
    conn.execute_batch("PRAGMA foreign_keys = OFF;")
        .map_err(|error| DbError::storage("prepare product database upgrade", error))?;
    let upgraded = upgrade_in_transaction(conn, current, backup);
    let enforced = conn
        .execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|error| DbError::storage("enforce product database references", error));
    upgraded.and(enforced)
}

/// Kept beside the version of the tables, which did not change with it.
const PLUGIN_CONSENT: &str = "plugin-consent";

/// Remembers that plugins of this home only run once the user allowed them.
pub(crate) fn require_plugin_consent(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(crate::db::LEDGER)?;
    conn.execute(
        "INSERT OR IGNORE INTO lilia_migrations (id, applied_at)
         VALUES (?1, CAST(unixepoch('subsec') * 1000 AS INTEGER))",
        [PLUGIN_CONSENT],
    )?;
    Ok(())
}

pub(crate) fn plugin_consent_is_required(conn: &Connection) -> rusqlite::Result<bool> {
    conn.execute_batch(crate::db::LEDGER)?;
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM lilia_migrations WHERE id = ?1)",
        [PLUGIN_CONSENT],
        |row| row.get(0),
    )
}

fn upgrade_in_transaction(
    conn: &Connection,
    current: i64,
    backup: Option<Backup>,
) -> Result<(), DbError> {
    let run = || -> rusqlite::Result<Transaction<'_>> {
        let transaction = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        for (version, sql) in [
            (1, MIGRATION_V1),
            (2, MIGRATION_V2),
            (3, MIGRATION_V3),
            (4, MIGRATION_V4),
            (5, MIGRATION_V5),
            (6, MIGRATION_V6),
            (7, MIGRATION_V7),
        ] {
            if current < version {
                transaction.execute_batch(sql)?;
                record_version(&transaction, version)?;
            }
        }
        if current < 8 {
            separate_conversations_from_tasks(&transaction)?;
            record_version(&transaction, 8)?;
        }
        for (version, sql) in [(9, MIGRATION_V9), (10, MIGRATION_V10)] {
            if current < version {
                transaction.execute_batch(sql)?;
                record_version(&transaction, version)?;
            }
        }
        if current < 11 {
            complete_automation_log(&transaction)?;
            transaction.execute_batch(MIGRATION_V11)?;
            record_version(&transaction, 11)?;
        }
        if current < 12 {
            transaction.execute_batch(MIGRATION_V12)?;
            record_version(&transaction, 12)?;
        }
        if current < 13 {
            transaction.execute_batch(MIGRATION_V13)?;
            record_version(&transaction, 13)?;
        }
        if current < 14 {
            keep_versions_of_memories(&transaction)?;
            record_version(&transaction, 14)?;
        }
        if current == 0 {
            require_plugin_consent(&transaction)?;
        }
        Ok(transaction)
    };
    let transaction = run().map_err(|error| DbError::storage("upgrade product database", error))?;
    let kept = backup.map(Backup::keep).transpose()?;
    transaction.commit().map_err(|error| {
        if let Some(kept) = kept {
            let _ = std::fs::remove_file(kept);
        }
        DbError::storage("upgrade product database", error)
    })
}

fn record_version(conn: &Connection, version: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO schema_migrations(version) VALUES (?1)",
        params![version],
    )?;
    Ok(())
}

const BACK_UP: &str = "back up product database";

/// A copy of the database taken before an upgrade. Until [`Backup::keep`] it has a fixed name, so
/// attempts that fail or are cut short leave at most this file and its journal, which the next
/// attempt replaces.
struct Backup {
    pending: PathBuf,
    database: PathBuf,
    version: i64,
}

impl Backup {
    fn write(conn: &Connection, database: &Path, version: i64) -> Result<Self, DbError> {
        let failed = |error| DbError::unwritable(BACK_UP, error);
        let backup = Self {
            pending: with_suffix(database, &format!(".v{version}.bak.partial")),
            database: database.to_path_buf(),
            version,
        };
        backup.discard().map_err(failed)?;
        let target = backup.pending.to_str().ok_or_else(|| DbError::Storage {
            operation: BACK_UP,
            message: "the path is not valid Unicode".into(),
        })?;
        // SQLite fills an existing empty file. It gets the permissions first, so that nobody else
        // can read the copy at any time.
        let permissions = std::fs::metadata(database).map_err(failed)?.permissions();
        std::fs::File::create_new(&backup.pending)
            .and_then(|file| file.set_permissions(permissions))
            .map_err(failed)?;
        conn.execute("VACUUM INTO ?1", params![target])
            .map_err(|error| DbError::storage(BACK_UP, error))?;
        // SQLite does not flush the file it writes here.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&backup.pending)
            .and_then(|file| file.sync_all())
            .map_err(failed)?;
        Ok(backup)
    }

    fn discard(&self) -> std::io::Result<()> {
        for file in [with_suffix(&self.pending, "-journal"), self.pending.clone()] {
            match std::fs::remove_file(file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    /// Gives the copy its final name, one that no earlier backup has.
    fn keep(self) -> Result<PathBuf, DbError> {
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();
        let name = format!(".v{}-{seconds}", self.version);
        let kept = std::iter::once(format!("{name}.bak"))
            .chain((2..).map(|count| format!("{name}-{count}.bak")))
            .map(|suffix| with_suffix(&self.database, &suffix))
            .find(|path| !path.exists())
            .expect("the list of names has no end");
        std::fs::rename(&self.pending, &kept)
            .map_err(|error| DbError::unwritable(BACK_UP, error))?;
        Ok(kept)
    }
}

impl Drop for Backup {
    fn drop(&mut self) {
        let _ = self.discard();
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn separate_conversations_from_tasks(conn: &Connection) -> rusqlite::Result<()> {
    if conn
        .prepare("SELECT 1 FROM tasks WHERE project_id IS NULL OR project_id NOT IN (SELECT id FROM projects)")?
        .exists([])?
    {
        ensure_default_workspace(conn)?;
    }
    let workspace = json!(ConversationWorkspace::ProjectDirectory).to_string();

    let tasks = count(conn, "tasks")?;
    conn.execute_batch(CONVERSATIONS_V8)?;
    conn.execute(
        TASK_ROWS_TO_CONVERSATIONS_V8,
        params![DEFAULT_WORKSPACE_PROJECT_ID, workspace],
    )?;
    let revealed = fold_in_hidden_conversations(conn, &workspace)?;
    // A row whose conversation is missing stays behind in the backup.
    let referring = |table: &str| {
        count(
            conn,
            &format!("{table} WHERE task_id IN (SELECT id FROM conversations)"),
        )
    };
    let bindings = referring("agent_session_bindings")?;
    let handoffs = referring("product_task_handoffs")?;
    conn.execute_batch(REFERENCES_TO_CONVERSATIONS_V8)?;
    for kind in ["workflow_run", "artifact"] {
        rewrite_payloads(conn, kind, |payload| {
            let Some(value) = payload.get_mut("value").and_then(Value::as_object_mut) else {
                return false;
            };
            let Some(owner) = value.remove("taskId") else {
                return false;
            };
            value.insert("conversationId".into(), owner);
            true
        })?;
    }
    conn.execute_batch(TASKS_V8)?;
    rename_task_columns(conn)?;

    for (table, expected) in [
        ("conversations", tasks + revealed),
        ("agent_session_bindings", bindings),
        ("product_task_handoffs", handoffs),
    ] {
        let found = count(conn, table)?;
        if found != expected {
            return Err(inconsistent(format!(
                "{table} has {found} rows instead of {expected}"
            )));
        }
    }
    if conn.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(inconsistent("a row refers to a missing row".into()));
    }
    Ok(())
}

fn ensure_default_workspace(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO projects(id, name) VALUES (?1, ?2)",
        params![DEFAULT_WORKSPACE_PROJECT_ID, DEFAULT_WORKSPACE_PROJECT_NAME],
    )?;
    Ok(())
}

fn inconsistent(message: String) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(message.into())
}

fn count(conn: &Connection, rows: &str) -> rusqlite::Result<i64> {
    conn.query_row(&format!("SELECT COUNT(*) FROM {rows}"), [], |row| {
        row.get(0)
    })
}

/// The import of a legacy database stored its conversations where the program never showed them.
/// One that belongs to a task becomes part of the conversation that task now is; any other appears
/// in the archive. Returns how many were added.
fn fold_in_hidden_conversations(conn: &Connection, workspace: &str) -> rusqlite::Result<i64> {
    let hidden = {
        let mut statement = conn.prepare(
            "SELECT id, payload_json, revision FROM product_entities
             WHERE kind = 'conversation' ORDER BY id",
        )?;
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let exists = |id: &str| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
            params![id],
            |row| row.get::<_, bool>(0),
        )
    };
    let mut merged_into = std::collections::HashMap::<String, String>::new();
    let mut same_id = Vec::new();
    let mut separate = Vec::new();
    for (id, payload, revision) in hidden {
        let payload = serde_json::from_str::<Value>(&payload).unwrap_or_default();
        let value = payload["value"].clone();
        if exists(&id)? {
            same_id.push((id, value));
            continue;
        }
        match value["taskId"].as_str() {
            Some(owner) if exists(owner)? => {
                merged_into.insert(id, owner.to_owned());
            }
            _ => separate.push((id, value, revision)),
        }
    }
    let forked_from = |value: &Value| {
        let source = value["forkedFrom"].as_str()?;
        Some(merged_into.get(source).cloned().unwrap_or(source.into()))
    };
    for (id, value) in &same_id {
        conn.execute(
            "UPDATE conversations
             SET legacy_source = COALESCE(legacy_source, ?2),
                 forked_from = COALESCE(forked_from, ?3),
                 labels_json = CASE labels_json WHEN '[]' THEN ?4 ELSE labels_json END
             WHERE id = ?1",
            params![
                id,
                value["legacySource"].as_str(),
                forked_from(value),
                labels(value)
            ],
        )?;
    }
    for (id, value, revision) in &separate {
        let title = value["title"].as_str().unwrap_or_default().trim();
        let project_id = match value["projectId"].as_str() {
            Some(project_id)
                if conn
                    .prepare_cached("SELECT 1 FROM projects WHERE id = ?1")?
                    .exists([project_id])? =>
            {
                project_id
            }
            _ => {
                ensure_default_workspace(conn)?;
                DEFAULT_WORKSPACE_PROJECT_ID
            }
        };
        conn.execute(
            "INSERT INTO conversations(
               id, project_id, title, archived, labels_json, forked_from, workspace_json,
               legacy_source, created_at, updated_at, revision
             )
             VALUES (
               ?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10
             )",
            params![
                id,
                project_id,
                if title.is_empty() { id } else { title },
                labels(value),
                forked_from(value),
                workspace,
                value["legacySource"].as_str(),
                value["createdAt"].as_i64().unwrap_or_default(),
                value["updatedAt"].as_i64().unwrap_or_default(),
                revision,
            ],
        )?;
    }
    conn.execute(
        "DELETE FROM product_entities WHERE kind = 'conversation'",
        [],
    )?;

    let mut lookup = Ok(());
    rewrite_payloads(conn, "legacy_message", |message| {
        let owner = match message["taskId"].as_str().map(|id| (id, exists(id))) {
            Some((id, Ok(true))) => Some(id.to_owned()),
            Some((_, Err(error))) => {
                lookup = Err(error);
                return false;
            }
            _ => message["conversationId"]
                .as_str()
                .and_then(|id| merged_into.get(id))
                .cloned(),
        };
        match owner {
            Some(owner) if message["conversationId"].as_str() != Some(&owner) => {
                message["conversationId"] = Value::String(owner);
                true
            }
            _ => false,
        }
    })?;
    lookup?;
    Ok(separate.len() as i64)
}

fn labels(conversation: &Value) -> String {
    match &conversation["labels"] {
        labels @ Value::Array(items) if items.iter().all(Value::is_string) => labels.to_string(),
        _ => "[]".into(),
    }
}

/// Stores the payloads of `kind` that `change` reports as changed. Unreadable ones stay as they
/// are.
fn rewrite_payloads(
    conn: &Connection,
    kind: &str,
    mut change: impl FnMut(&mut Value) -> bool,
) -> rusqlite::Result<()> {
    let payloads = {
        let mut statement =
            conn.prepare("SELECT id, payload_json FROM product_entities WHERE kind = ?1")?;
        statement
            .query_map(params![kind], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut update =
        conn.prepare("UPDATE product_entities SET payload_json = ?3 WHERE kind = ?1 AND id = ?2")?;
    for (id, payload) in payloads {
        if let Ok(mut payload) = serde_json::from_str::<Value>(&payload)
            && payload.is_object()
            && change(&mut payload)
        {
            update.execute(params![kind, id, payload.to_string()])?;
        }
    }
    Ok(())
}

/// The harness created these tables when it first opened a home, so they may not exist yet.
fn rename_task_columns(conn: &Connection) -> rusqlite::Result<()> {
    for table in ["product_memories", "automation_run_logs"] {
        if has_column(conn, table, "task_id")? {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} RENAME COLUMN task_id TO conversation_id;"
            ))?;
        }
    }
    if has_table(conn, "product_memories")? {
        conn.execute(
            "UPDATE product_memories SET scope = 'conversation' WHERE scope = 'task'",
            [],
        )?;
    }
    Ok(())
}

/// The harness created the log when it first opened, at first without `run_status`.
fn complete_automation_log(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS automation_run_logs (
           run_id TEXT PRIMARY KEY NOT NULL,
           automation_id TEXT NOT NULL,
           conversation_id TEXT,
           status TEXT NOT NULL,
           run_status TEXT,
           started_at_ms INTEGER NOT NULL,
           finished_at_ms INTEGER,
           summary TEXT NOT NULL DEFAULT '',
           error TEXT
         );",
    )?;
    if !has_column(conn, "automation_run_logs", "run_status")? {
        conn.execute_batch("ALTER TABLE automation_run_logs ADD COLUMN run_status TEXT;")?;
    }
    Ok(())
}

fn keep_versions_of_memories(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(MEMORIES_UNTIL_V13)?;
    for (column, definition) in [
        ("last_accessed_at", "INTEGER"),
        ("hit_count", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !has_column(conn, "product_memories", column)? {
            conn.execute_batch(&format!(
                "ALTER TABLE product_memories ADD COLUMN {column} {definition};"
            ))?;
        }
    }
    // A damaged index cannot be dropped. It holds nothing of its own, so it may as well stay.
    let _ = conn.execute_batch("DROP TABLE IF EXISTS product_memories_fts;");
    conn.execute_batch(MIGRATION_V14)
}

fn has_table(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![table],
        |row| row.get(0),
    )
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        params![table, column],
        |row| row.get(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LiliaDataPaths, ProductRepository, SqliteProductStore, WriterRole};
    use lilia_contracts::{
        ConversationId, MemoryAuthor, MemoryId, MemoryScope, MemoryState, ProductConversation,
        ProductEntity, ProductEntityKind, ProductMemory, ProductWorkflowRunStatus, ProjectId,
    };

    const MIGRATIONS: [&str; 7] = [
        MIGRATION_V1,
        MIGRATION_V2,
        MIGRATION_V3,
        MIGRATION_V4,
        MIGRATION_V5,
        MIGRATION_V6,
        MIGRATION_V7,
    ];

    /// What a used home of version 7 contains, including the tables of the harness.
    const USED_HOME_V7: &str = r#"
        INSERT INTO projects(id, name, workspace_path, sort_order, revision) VALUES
          ('p1', 'Demo', '/work/demo', 1, 3);
        INSERT INTO tasks(
          id, project_id, title, status, blocked_reason, pinned, sort_order, archived, tags_json,
          description, priority, completion_criteria_json, parent_id, created_at, updated_at,
          revision, legacy_source, interrupted_at
        ) VALUES
          ('task-a', 'p1', 'First chat', 'done', NULL, 1, 2, 0, '["ui"]',
           'Imported text', 'high', '["It works"]', NULL, 10, 20, 5, 'codex', NULL),
          ('task-b', 'p1', 'Cut off', 'blocked', 'needs a key', 0, 0, 0, '[]',
           NULL, 'normal', '[]', 'task-a', 11, 21, 2, NULL, 77),
          ('task-c', NULL, 'Old and archived', 'draft', NULL, 0, 0, 1, '[]',
           NULL, 'normal', '[]', NULL, 12, 22, 1, NULL, NULL);
        INSERT INTO task_dependencies VALUES ('task-b', 'task-a');
        INSERT INTO agent_session_bindings VALUES
          ('bind-1', 'task-a', NULL, 'session-a', 'native', 1),
          ('bind-2', 'task-b', 'conversation:task-b', 'session-b', NULL, 4);
        INSERT INTO product_task_handoffs VALUES ('handoff-1', 'task-b', '{"id":"handoff-1"}', 9);
        INSERT INTO legacy_session_provenance(
          id, task_id, legacy_backend, legacy_session_id, disposition
        ) VALUES ('prov-1', 'task-a', 'codex', 'old-session', 'imported_readonly');
        INSERT INTO product_events(command_id, entity, entity_id, action, revision) VALUES
          ('cmd-1', 'task', 'task-a', 'created', 1),
          ('cmd-2', 'project', 'p1', 'updated', 2);
        INSERT INTO product_command_results VALUES ('key-1', 'cmd-1', 1, '{}');
        INSERT INTO product_entities(kind, id, payload_json, revision) VALUES
          ('conversation', 'conv-linked',
           '{"kind":"conversation","value":{"id":"conv-linked","projectId":"p1","taskId":"task-a","title":"Linked","archived":false}}', 1),
          ('conversation', 'conv-hidden',
           '{"kind":"conversation","value":{"id":"conv-hidden","projectId":"p1","taskId":null,"title":"Hidden","archived":false,"labels":["old"],"forkedFrom":"conv-linked","legacySource":"claude","createdAt":5,"updatedAt":6}}', 3),
          ('conversation', 'conv-lost',
           '{"kind":"conversation","value":{"id":"conv-lost","projectId":"gone","taskId":"gone","title":" "}}', 1),
          ('conversation', 'task-b',
           '{"kind":"conversation","value":{"id":"task-b","projectId":"p1","title":"Same id","legacySource":"codex","labels":["merged"],"forkedFrom":"conv-linked"}}', 1),
          ('legacy_message', 'm1',
           '{"id":"m1","conversationId":"conv-linked","taskId":"task-a","role":"user","content":"by task","createdAt":1}', 1),
          ('legacy_message', 'm2',
           '{"id":"m2","conversationId":"conv-linked","taskId":null,"role":"user","content":"by conversation","createdAt":2}', 1),
          ('legacy_message', 'm3',
           '{"id":"m3","conversationId":"conv-hidden","taskId":null,"role":"user","content":"hidden","createdAt":3}', 1),
          ('legacy_message', 'm4', 'not json', 1),
          ('workflow', 'wf-1',
           '{"kind":"workflow","value":{"id":"wf-1","name":"Nightly","version":1,"status":"published","definitionRef":"{\"prompt\":\"go\",\"task_id\":\"task-a\"}","revision":2}}', 2),
          ('workflow_run', 'run-1',
           '{"kind":"workflow_run","value":{"id":"run-1","workflowId":"wf-1","workflowVersion":1,"taskId":"task-a","status":"completed","nodeProjectionRef":null,"agentSession":"session-a","revision":2}}', 2),
          ('workflow_run', 'run-2',
           '{"kind":"workflow_run","value":{"id":"run-2","workflowId":"wf-1","workflowVersion":1,"taskId":null,"status":"failed","nodeProjectionRef":null,"agentSession":null,"revision":1}}', 1),
          ('artifact', 'art-1',
           '{"kind":"artifact","value":{"id":"art-1","taskId":"task-b","agentSession":"session-b","sourceEventId":null,"artifactRef":"ref","resourceRef":null,"mediaType":"text/plain","materialization":"referenced","retention":"session","provenance":null,"revision":1}}', 1),
          ('assignment', 'as-1',
           '{"kind":"assignment","value":{"id":"as-1","taskId":"task-a","role":"r","assignee":"a","agentProfileId":null,"status":"active","revision":1}}', 1);

        CREATE TABLE product_memories (
          id TEXT PRIMARY KEY NOT NULL, scope TEXT NOT NULL, project_id TEXT, task_id TEXT,
          title TEXT NOT NULL, content TEXT NOT NULL, tags_json TEXT NOT NULL DEFAULT '[]',
          source TEXT NOT NULL DEFAULT 'manual', created_at_ms INTEGER NOT NULL,
          updated_at_ms INTEGER NOT NULL
        );
        INSERT INTO product_memories VALUES
          ('mem-1', 'task', NULL, 'task-a', 'T', 'only here', '[]', 'manual', 1, 1),
          ('mem-2', 'project', 'p1', NULL, 'P', 'in the project', '[]', 'manual', 1, 1);
        CREATE TABLE automation_run_logs (
          run_id TEXT PRIMARY KEY NOT NULL, automation_id TEXT NOT NULL, task_id TEXT,
          status TEXT NOT NULL, run_status TEXT, started_at_ms INTEGER NOT NULL,
          finished_at_ms INTEGER, summary TEXT NOT NULL DEFAULT '', error TEXT
        );
        INSERT INTO automation_run_logs VALUES
          ('run-1', 'wf-1', 'task-a', 'completed', NULL, 1, 2, 'ok', NULL);
    "#;

    fn home() -> (tempfile::TempDir, LiliaDataPaths) {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        std::fs::create_dir_all(paths.db_dir()).unwrap();
        (home, paths)
    }

    /// The returned connection keeps the last changes in the WAL.
    fn create(paths: &LiliaDataPaths, version: usize, contents: &str) -> Connection {
        let conn = Connection::open(paths.product_db()).unwrap();
        conn.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        for (index, sql) in MIGRATIONS[..version].iter().enumerate() {
            conn.execute_batch(sql).unwrap();
            record_version(&conn, index as i64 + 1).unwrap();
        }
        conn.execute_batch(contents).unwrap();
        conn
    }

    fn open(paths: &LiliaDataPaths) -> Result<SqliteProductStore, DbError> {
        SqliteProductStore::open(&HomeWriter::acquire(paths, WriterRole::Desktop).unwrap())
    }

    /// Schema and rows of every table.
    fn contents(path: &Path) -> Vec<String> {
        let conn = Connection::open(path).unwrap();
        let objects = conn
            .prepare("SELECT type, name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<(String, String, String)>>>()
            .unwrap();
        let mut out = Vec::new();
        for (kind, name, sql) in objects {
            out.push(format!("{kind} {name} {sql}"));
            if kind != "table" {
                continue;
            }
            let mut statement = conn.prepare(&format!("SELECT * FROM {name}")).unwrap();
            let columns = statement.column_count();
            let rows = statement
                .query_map([], |row| {
                    (0..columns)
                        .map(|column| row.get::<_, rusqlite::types::Value>(column))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap()
                .map(|row| format!("{name}: {:?}", row.unwrap()))
                .collect::<Vec<_>>();
            out.extend(rows);
        }
        out
    }

    fn backups(paths: &LiliaDataPaths) -> Vec<PathBuf> {
        let mut files = std::fs::read_dir(paths.db_dir())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains(".bak"))
            .collect::<Vec<_>>();
        files.sort();
        files
    }

    fn get(store: &SqliteProductStore, id: &str) -> ProductConversation {
        store
            .get_conversation(&ConversationId::new(id).unwrap())
            .unwrap()
    }

    fn messages(store: &SqliteProductStore, id: &str) -> Vec<String> {
        crate::list_legacy_messages_for_conversation(store, id)
            .unwrap()
            .into_iter()
            .map(|message| message.content)
            .collect()
    }

    #[test]
    fn a_used_home_becomes_conversations_and_loses_nothing_they_need() {
        let (_home, paths) = home();
        drop(create(&paths, 7, USED_HOME_V7));
        let before = contents(&paths.product_db());

        let store = open(&paths).unwrap();

        let a = get(&store, "task-a");
        assert_eq!(
            (
                a.title.as_str(),
                a.project_id.as_str(),
                a.pinned,
                a.sort_order,
                a.archived
            ),
            ("First chat", "p1", true, 2, false)
        );
        assert_eq!((a.created_at, a.updated_at, a.revision.get()), (10, 20, 5));
        assert_eq!(a.labels, ["ui"]);
        assert_eq!(a.legacy_source.as_deref(), Some("codex"));
        assert_eq!(a.workspace, ConversationWorkspace::ProjectDirectory);
        assert_eq!((a.task_id, a.forked_from), (None, None));
        let b = get(&store, "task-b");
        assert_eq!((b.title.as_str(), b.interrupted_at), ("Cut off", Some(77)));
        assert_eq!(b.legacy_source.as_deref(), Some("codex"));
        assert_eq!(b.labels, ["merged"]);
        assert_eq!(b.forked_from.unwrap().as_str(), "task-a");
        let c = get(&store, "task-c");
        assert_eq!(c.project_id.as_str(), DEFAULT_WORKSPACE_PROJECT_ID);
        assert!(c.archived);
        let hidden = get(&store, "conv-hidden");
        assert!(hidden.archived);
        assert_eq!((hidden.title.as_str(), hidden.updated_at), ("Hidden", 6));
        assert_eq!(hidden.labels, ["old"]);
        assert_eq!(hidden.forked_from.unwrap().as_str(), "task-a");
        let lost = get(&store, "conv-lost");
        assert_eq!(
            (lost.title.as_str(), lost.project_id.as_str(), lost.archived),
            ("conv-lost", DEFAULT_WORKSPACE_PROJECT_ID, true)
        );
        assert_eq!(store.list_conversations().unwrap().len(), 5);
        assert!(store.list_tasks().unwrap().is_empty());

        let bindings = store
            .list_all_bindings()
            .unwrap()
            .into_iter()
            .map(|binding| {
                (
                    binding.binding_id.into_inner(),
                    binding.conversation_id.into_inner(),
                    binding.agent_session.as_str().to_owned(),
                    binding.profile_id,
                    binding.revision.get(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            bindings,
            [
                (
                    "bind-1".into(),
                    "task-a".into(),
                    "session-a".into(),
                    Some("native".into()),
                    1
                ),
                (
                    "bind-2".into(),
                    "task-b".into(),
                    "session-b".into(),
                    None,
                    4
                ),
            ]
        );

        assert_eq!(messages(&store, "task-a"), ["by task", "by conversation"]);
        assert_eq!(messages(&store, "conv-hidden"), ["hidden"]);

        let runs = store.list_workflow_runs(Some("wf-1")).unwrap();
        let owners = runs
            .iter()
            .map(|run| {
                let owner = run.steps[0].conversation_id.as_ref();
                (run.id.as_str(), owner.map(ConversationId::as_str))
            })
            .collect::<Vec<_>>();
        assert_eq!(owners, [("run-1", Some("task-a")), ("run-2", None)]);
        let ProductEntity::Artifact(artifact) = store
            .get_entity(ProductEntityKind::Artifact, "art-1")
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(artifact.conversation_id.as_str(), "task-b");
        assert_eq!(
            store
                .list_entities(ProductEntityKind::Workflow)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(store.list_legacy_session_provenance().unwrap().len(), 1);

        {
            let db = store.db();
            let conn = db.lock();
            let text = |sql: &str| {
                conn.query_row(sql, [], |row| row.get::<_, String>(0))
                    .unwrap()
            };
            assert_eq!(
                text("SELECT conversation_id FROM product_task_handoffs"),
                "task-b"
            );
            assert_eq!(
                text(
                    "SELECT scope || ':' || conversation_id FROM product_memories WHERE id = 'mem-1'"
                ),
                "conversation:task-a"
            );
            assert_eq!(
                text("SELECT scope FROM product_memories WHERE id = 'mem-2'"),
                "project"
            );
            assert_eq!(
                text("SELECT group_concat(entity) FROM product_events WHERE actor_json IS NULL"),
                "conversation,project"
            );
            assert_eq!(
                count(&conn, "product_entities WHERE kind = 'assignment'").unwrap(),
                0
            );
            assert_eq!(count(&conn, "product_command_results").unwrap(), 0);
            assert!(
                conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, bool>(0))
                    .unwrap()
            );
        }

        let [backup] = &backups(&paths)[..] else {
            panic!("expected one backup");
        };
        assert!(backup.to_string_lossy().contains(".v7-"));
        assert_eq!(contents(backup), before);
    }

    #[test]
    fn the_upgraded_file_has_the_new_version_and_opening_it_again_changes_nothing() {
        let (_home, paths) = home();
        drop(create(&paths, 7, USED_HOME_V7));
        drop(open(&paths).unwrap());
        let upgraded = contents(&paths.product_db());

        drop(open(&paths).unwrap());

        assert_eq!(contents(&paths.product_db()), upgraded);
        assert_eq!(backups(&paths).len(), 1);
        // Version 7 programs compare this number.
        let conn = Connection::open(paths.product_db()).unwrap();
        assert_eq!(read_schema_version(&conn).unwrap(), PRODUCT_SCHEMA_VERSION);
    }

    #[test]
    fn a_failed_upgrade_leaves_the_old_data_and_the_next_start_succeeds() {
        // Each one makes a later step fail.
        for (obstacle, removal) in [
            (
                "CREATE TABLE conversations (id TEXT);",
                "DROP TABLE conversations;",
            ),
            (
                "CREATE TRIGGER obstacle BEFORE DELETE ON product_entities
                 WHEN OLD.kind = 'conversation' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                "DROP TRIGGER obstacle;",
            ),
            (
                "CREATE TABLE product_task_handoffs_v8 (id TEXT);",
                "DROP TABLE product_task_handoffs_v8;",
            ),
            (
                "CREATE TRIGGER obstacle BEFORE UPDATE ON product_events
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                "DROP TRIGGER obstacle;",
            ),
            (
                "PRAGMA foreign_keys = OFF;
                 CREATE TABLE extra (project_id TEXT REFERENCES projects(id));
                 INSERT INTO extra VALUES ('missing');",
                "DROP TABLE extra;",
            ),
            (
                "CREATE TRIGGER obstacle BEFORE INSERT ON schema_migrations
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                "DROP TRIGGER obstacle;",
            ),
        ] {
            let (_home, paths) = home();
            let conn = create(&paths, 7, USED_HOME_V7);
            conn.execute_batch(obstacle).unwrap();
            drop(conn);
            let before = contents(&paths.product_db());

            for _ in 0..2 {
                assert!(open(&paths).is_err(), "{obstacle}");
                assert_eq!(contents(&paths.product_db()), before, "{obstacle}");
                assert!(backups(&paths).is_empty(), "{obstacle}");
            }

            Connection::open(paths.product_db())
                .unwrap()
                .execute_batch(removal)
                .unwrap();
            assert_eq!(open(&paths).unwrap().list_conversations().unwrap().len(), 5);
            assert_eq!(backups(&paths).len(), 1);
        }
    }

    #[test]
    fn without_a_backup_nothing_is_upgraded() {
        let (_home, paths) = home();
        drop(create(&paths, 7, USED_HOME_V7));
        let before = contents(&paths.product_db());
        // A directory of this name can be neither replaced nor written to.
        let blocked = with_suffix(&paths.product_db(), ".v7.bak.partial");
        std::fs::create_dir(&blocked).unwrap();

        assert!(matches!(open(&paths), Err(DbError::Unwritable { .. })));
        assert_eq!(contents(&paths.product_db()), before);

        std::fs::remove_dir(&blocked).unwrap();
        // What an attempt that was cut short leaves behind.
        std::fs::write(&blocked, "half a copy").unwrap();
        std::fs::write(with_suffix(&blocked, "-journal"), "half a journal").unwrap();
        drop(open(&paths).unwrap());
        assert_eq!(backups(&paths).len(), 1);
        assert_eq!(contents(&backups(&paths)[0]), before);
    }

    #[test]
    fn a_full_disk_is_told_apart_from_unusable_data() {
        let (_home, paths) = home();
        let conn = create(&paths, 7, USED_HOME_V7);
        conn.query_row("PRAGMA max_page_count = 1", [], |_| Ok(()))
            .unwrap();

        assert!(matches!(
            upgrade(&conn, Some(&paths.product_db())),
            Err(DbError::Unwritable { .. })
        ));
        assert_eq!(read_schema_version(&conn).unwrap(), 7);
        assert!(backups(&paths).is_empty());
    }

    #[test]
    fn references_to_missing_conversations_do_not_block_the_upgrade() {
        let (_home, paths) = home();
        let conn = create(&paths, 7, USED_HOME_V7);
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO agent_session_bindings VALUES
               ('bind-hidden', 'conv-hidden', NULL, 'session-hidden', NULL, 1),
               ('bind-gone', 'gone', NULL, 'session-gone', NULL, 1);
             INSERT INTO product_task_handoffs VALUES
               ('handoff-hidden', 'conv-hidden', '{}', 9),
               ('handoff-gone', 'gone', '{}', 9);",
        )
        .unwrap();
        drop(conn);

        let store = open(&paths).unwrap();

        let owner = |session| store.find_conversation_by_session(session).unwrap();
        assert_eq!(
            owner("session-hidden"),
            Some(ConversationId::new("conv-hidden").unwrap())
        );
        assert_eq!(owner("session-gone"), None);
        assert_eq!(
            count(&store.db().lock(), "product_task_handoffs").unwrap(),
            2
        );
        assert!(
            contents(&backups(&paths)[0])
                .iter()
                .any(|row| row.contains("session-gone"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_backup_is_as_private_as_the_database() {
        use std::os::unix::fs::PermissionsExt;
        for mode in [0o600, 0o640] {
            let (_home, paths) = home();
            drop(create(&paths, 7, USED_HOME_V7));
            let private = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(paths.product_db(), private).unwrap();

            drop(open(&paths).unwrap());

            let backup = std::fs::metadata(&backups(&paths)[0]).unwrap();
            assert_eq!(backup.permissions().mode() & 0o777, mode);
        }
    }

    #[test]
    fn earlier_backups_are_kept() {
        let (_home, paths) = home();
        let conn = create(&paths, 7, USED_HOME_V7);
        let database = paths.product_db();
        let first = Backup::write(&conn, &database, 7).unwrap().keep().unwrap();
        let earlier = std::fs::read(&first).unwrap();

        for _ in 0..3 {
            Backup::write(&conn, &database, 7).unwrap().keep().unwrap();
        }

        assert_eq!(backups(&paths).len(), 4);
        assert_eq!(std::fs::read(&first).unwrap(), earlier);
    }

    #[test]
    fn changes_still_in_the_wal_are_upgraded_and_backed_up() {
        let (_home, paths) = home();
        let conn = create(&paths, 7, USED_HOME_V7);
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        conn.execute("UPDATE tasks SET title = 'Late' WHERE id = 'task-a'", [])
            .unwrap();
        // Copied while open, like the files a killed program leaves.
        let (_crashed, copy) = home();
        for suffix in ["", "-wal"] {
            std::fs::copy(
                with_suffix(&paths.product_db(), suffix),
                with_suffix(&copy.product_db(), suffix),
            )
            .unwrap();
        }

        let store = open(&copy).unwrap();

        assert_eq!(get(&store, "task-a").title, "Late");
        assert!(
            contents(&backups(&copy)[0])
                .iter()
                .any(|row| row.starts_with("tasks:") && row.contains("Late"))
        );
    }

    #[test]
    fn a_home_of_version_8_keeps_its_tasks_and_announces_only_what_still_waits() {
        let (_home, paths) = home();
        let conn = create(
            &paths,
            7,
            "INSERT INTO projects(id, name) VALUES ('p1', 'Demo');",
        );
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        separate_conversations_from_tasks(&conn).unwrap();
        record_version(&conn, 8).unwrap();
        conn.execute_batch(
            "INSERT INTO tasks(id, project_id, title, status, revision) VALUES
               ('done', 'p1', 'Done', 'done', 2),
               ('open', 'p1', 'Open', 'cancelled', 1),
               ('ready', 'p1', 'Ready', 'todo', 3),
               ('waits', 'p1', 'Waits', 'todo', 4);
             INSERT INTO task_dependencies VALUES
               ('ready', 'done'), ('waits', 'done'), ('waits', 'open');",
        )
        .unwrap();
        drop(conn);

        let tasks = open(&paths).unwrap().list_tasks().unwrap();

        let found: Vec<_> = tasks
            .iter()
            .map(|task| {
                let settings = (task.remind_when_ready, task.ready_notice);
                (
                    task.id.as_str(),
                    task.revision.get(),
                    task.depends_on.len(),
                    settings,
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("done", 2, 0, (true, false)),
                ("open", 1, 0, (true, false)),
                ("ready", 3, 1, (true, false)),
                ("waits", 4, 2, (true, true)),
            ]
        );
        assert!(backups(&paths)[0].to_string_lossy().contains(".v8-"));
    }

    #[test]
    fn a_home_of_version_9_keeps_its_data_and_announces_only_interruptions() {
        let (_home, paths) = home();
        let conn = create(
            &paths,
            7,
            "INSERT INTO projects(id, name) VALUES ('p1', 'Demo');",
        );
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        separate_conversations_from_tasks(&conn).unwrap();
        record_version(&conn, 8).unwrap();
        conn.execute_batch(MIGRATION_V9).unwrap();
        record_version(&conn, 9).unwrap();
        conn.execute_batch(
            "INSERT INTO tasks(id, project_id, title, ready_notice) VALUES ('t', 'p1', 'T', 1);
             INSERT INTO conversations(id, project_id, title, workspace_json, interrupted_at)
             VALUES ('old', 'p1', 'Old', '{\"kind\":\"projectDirectory\"}', NULL),
                    ('cut', 'p1', 'Cut off', '{\"kind\":\"projectDirectory\"}', 7);",
        )
        .unwrap();
        drop(conn);

        let store = open(&paths).unwrap();

        assert!(store.list_tasks().unwrap()[0].ready_notice);
        let project = ProjectId::new("p1").unwrap();
        let seen = store.conversations_with_seen_failure(&project).unwrap();
        assert_eq!(seen, [ConversationId::new("old").unwrap()].into());
        assert!(backups(&paths)[0].to_string_lossy().contains(".v9-"));
    }

    #[test]
    fn a_home_of_version_10_keeps_its_runs_and_leaves_the_last_one_to_be_checked() {
        let (_home, paths) = home();
        let conn = create(&paths, 7, "");
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        separate_conversations_from_tasks(&conn).unwrap();
        record_version(&conn, 8).unwrap();
        for (version, sql) in [(9, MIGRATION_V9), (10, MIGRATION_V10)] {
            conn.execute_batch(sql).unwrap();
            record_version(&conn, version).unwrap();
        }
        let entity = |kind: &str, value: Value| {
            let payload = serde_json::json!({ "kind": kind, "value": value });
            conn.execute(
                "INSERT INTO product_entities VALUES (?1, ?2, ?3, 1)",
                params![kind, value["id"].as_str(), payload.to_string()],
            )
            .unwrap();
        };
        for (id, definition) in [
            ("due", r#"{"prompt":"go","next_run_at_ms":500}"#),
            (
                "planned",
                r#"{"prompt":"go","next_run_at_ms":99999999999999}"#,
            ),
            ("imported", "interval:60"),
        ] {
            entity(
                "workflow",
                serde_json::json!({
                    "id": id, "name": id, "version": 4, "status": "published",
                    "definitionRef": definition, "revision": 1
                }),
            );
        }
        for (id, workflow, status) in [
            ("z-first", "due", "completed"),
            ("logged-waiting", "due", "failed"),
            ("unlogged", "due", "completed"),
            ("killed-before", "due", "running"),
            ("killed-last", "due", "running"),
            ("killed-manual", "planned", "running"),
            ("killed-import", "imported", "running"),
            ("orphan", "deleted", "running"),
        ] {
            entity(
                "workflow_run",
                serde_json::json!({
                    "id": id, "workflowId": workflow, "workflowVersion": 3,
                    "conversationId": "chat", "status": status, "nodeProjectionRef": null,
                    "agentSession": "session", "revision": 2
                }),
            );
        }
        conn.execute_batch(
            "INSERT INTO product_entities VALUES ('workflow_run', 'broken', 'no json', 1);
             CREATE TABLE automation_run_logs (
               run_id TEXT PRIMARY KEY NOT NULL, automation_id TEXT NOT NULL,
               conversation_id TEXT, status TEXT NOT NULL, run_status TEXT,
               started_at_ms INTEGER NOT NULL, finished_at_ms INTEGER,
               summary TEXT NOT NULL DEFAULT '', error TEXT
             );
             INSERT INTO automation_run_logs VALUES
               ('z-first', 'due', 'chat', 'completed', NULL, 100, 150, 'all good', NULL),
               ('logged-waiting', 'due', 'chat', 'failed', 'waiting_approval', 200, 250, '', 'asks');
             CREATE TABLE automation_leases (
               automation_id TEXT PRIMARY KEY NOT NULL, owner_id TEXT NOT NULL,
               leased_until_ms INTEGER NOT NULL
             );
             INSERT INTO automation_leases VALUES ('due', 'dead process', 99999999999999);
             INSERT INTO product_events(command_id, entity, entity_id, action, occurred_at)
               VALUES ('c', 'task', 't', 'changed', 1);",
        )
        .unwrap();
        drop(conn);

        let store = open(&paths).unwrap();

        use ProductWorkflowRunStatus::{Completed, Interrupted, Running, Waiting};
        assert!(!store.has_unread_trigger_events().unwrap());
        let runs = store.list_workflow_runs(None).unwrap();
        let mut found: Vec<_> = runs
            .iter()
            .map(|run| {
                let [step] = &run.steps[..] else {
                    panic!("{run:?}");
                };
                assert_eq!((run.workflow_version, step.attempt), (3, 1));
                assert_eq!((run.status, &step.turn_id), (step.status, &None));
                assert_eq!(run.name, run.workflow_id.as_str());
                let waits = (step.status == Waiting).then_some(lilia_contracts::StepWait::Answer);
                assert_eq!(step.waits_for, waits);
                (run.id.as_str(), step.status, step.started_at)
            })
            .collect();
        assert_eq!(found[0].0, "killed-last");
        found.sort_by_key(|(id, ..)| *id);
        assert_eq!(
            found,
            [
                ("killed-before", Interrupted, 0),
                ("killed-import", Interrupted, 0),
                ("killed-last", Running, 500),
                ("killed-manual", Interrupted, 0),
                ("logged-waiting", Waiting, 200),
                ("unlogged", Completed, 0),
                ("z-first", Completed, 100),
            ]
        );
        let first = &runs
            .iter()
            .find(|run| run.id.as_str() == "z-first")
            .unwrap();
        assert_eq!(first.steps[0].summary, "all good");
        assert_eq!(first.steps[0].finished_at, Some(150));
        assert_eq!(
            store
                .list_entities(ProductEntityKind::Workflow)
                .unwrap()
                .len(),
            3
        );
        assert!(backups(&paths)[0].to_string_lossy().contains(".v10-"));
    }

    #[test]
    fn a_home_of_version_11_keeps_its_runs_and_its_events_start_nothing() {
        let (_home, paths) = home();
        let conn = create(&paths, 7, "");
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        separate_conversations_from_tasks(&conn).unwrap();
        record_version(&conn, 8).unwrap();
        for (version, sql) in [(9, MIGRATION_V9), (10, MIGRATION_V10)] {
            conn.execute_batch(sql).unwrap();
            record_version(&conn, version).unwrap();
        }
        complete_automation_log(&conn).unwrap();
        conn.execute_batch(MIGRATION_V11).unwrap();
        record_version(&conn, 11).unwrap();
        // As that version wrote them.
        conn.execute_batch(
            r#"INSERT INTO workflow_versions VALUES ('nightly', 2, '{"steps":[{"id":"agent",
                 "kind":"agent","prompt":"go","permissionMode":"auto_edit","costLimitCents":150,
                 "projectId":"p1"}]}');
               INSERT INTO workflow_runs(
                 id, workflow_id, workflow_version, name, status, project_id, permission_mode,
                 cost_limit_cents
               ) VALUES
                 ('done', 'nightly', 2, 'Nightly', 'completed', 'p1', 'auto_edit', 150),
                 ('asks', 'nightly', 2, 'Nightly', 'waiting', 'p1', 'auto_edit', 150),
                 ('cut', 'nightly', 2, 'Nightly', 'interrupted', 'p1', 'auto_edit', 150),
                 ('at-work', 'nightly', 2, 'Nightly', 'running', 'p1', 'auto_edit', 150);
               INSERT INTO workflow_steps(
                 run_id, step_id, attempt, status, conversation_id, turn_id, started_at,
                 finished_at, summary, waits_for
               ) VALUES
                 ('done', 'agent', 1, 'completed', 'chat', 't1', 100, 150, 'all good', NULL),
                 ('asks', 'agent', 1, 'waiting', 'chat', 't2', 200, 250, '', 'answer'),
                 ('cut', 'agent', 1, 'interrupted', NULL, 't3', 300, NULL, '', NULL),
                 ('at-work', 'agent', 1, 'running', 'chat', 't4', 400, NULL, '', NULL);
               INSERT INTO product_events(command_id, entity, entity_id, action, occurred_at)
               VALUES ('c', 'task', 't', 'changed', 1);"#,
        )
        .unwrap();
        drop(conn);

        let store = open(&paths).unwrap();

        use ProductWorkflowRunStatus::{Completed, Interrupted, Running, Waiting};
        let runs = store.list_workflow_runs(None).unwrap();
        let found: Vec<_> = runs
            .iter()
            .map(|run| {
                assert_eq!(run.cost_limit_cents, Some(150));
                assert_eq!(run.project_id.as_ref().unwrap().as_str(), "p1");
                let step = &run.steps[0];
                assert_eq!(run.status, step.status);
                (run.id.as_str(), step.status, step.turn_id.as_deref())
            })
            .collect();
        assert_eq!(
            found,
            [
                ("at-work", Running, Some("t4")),
                ("cut", Interrupted, Some("t3")),
                ("asks", Waiting, Some("t2")),
                ("done", Completed, Some("t1")),
            ]
        );
        assert_eq!(
            runs[2].steps[0].waits_for,
            Some(lilia_contracts::StepWait::Answer)
        );
        assert_eq!(runs[3].steps[0].summary, "all good");
        let definition = store.get_workflow_definition(&runs[0]).unwrap().unwrap();
        let lilia_contracts::WorkflowAction::Agent(agent) = &definition.steps[0].action else {
            panic!("{definition:?}");
        };
        assert_eq!(
            (agent.prompt.as_str(), agent.permission_mode.as_deref()),
            ("go", Some("auto_edit"))
        );
        assert!(!store.has_unread_trigger_events().unwrap());
        let trigger = crate::WorkflowTrigger {
            workflow_id: runs[0].workflow_id.clone(),
            event: lilia_contracts::ProductEventSequence::new(2),
            task_id: lilia_contracts::TaskId::new("t").unwrap(),
            chain_depth: 0,
            origin: "2".into(),
            is_refused: true,
        };
        store.transact(|tx| tx.insert_trigger(&trigger)).unwrap();
        assert_eq!(store.list_open_triggers().unwrap(), [trigger]);
        assert!(backups(&paths)[0].to_string_lossy().contains(".v11-"));
    }

    #[test]
    fn a_home_of_version_12_keeps_its_tasks_and_its_old_assets_untouched() {
        let (_home, paths) = home();
        let conn = create(&paths, 7, "");
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        separate_conversations_from_tasks(&conn).unwrap();
        record_version(&conn, 8).unwrap();
        complete_automation_log(&conn).unwrap();
        for (version, sql) in [
            (9, MIGRATION_V9),
            (10, MIGRATION_V10),
            (11, MIGRATION_V11),
            (12, MIGRATION_V12),
        ] {
            conn.execute_batch(sql).unwrap();
            record_version(&conn, version).unwrap();
        }
        // As that version wrote them. No program is known to have written the assets.
        conn.execute_batch(
            r#"INSERT INTO projects(id, name, asset_ids_json) VALUES ('p1', 'Demo', '["old"]');
               INSERT INTO tasks(id, project_id, title, status, tags_json, revision, ready_notice)
               VALUES ('t1', 'p1', 'Kept', 'in_progress', '["ui"]', 4, 1);
               INSERT INTO product_entities(kind, id, payload_json, revision) VALUES
                 ('project_asset', 'old',
                  '{"kind":"project_asset","value":{"id":"old","projectId":"p1",
                    "kind":"architecture","title":"Old","contentRef":"docs/old.md","version":1,
                    "proposalStatus":"applied","rollbackOf":null,"revision":2}}', 2),
                 ('project_asset', 'broken', 'not json', 1);
               INSERT INTO product_events(command_id, entity, entity_id, action, occurred_at)
               VALUES ('c', 'task', 't1', 'created', 1);"#,
        )
        .unwrap();
        let old_assets = |path: &Path| {
            let rows = contents(path).into_iter();
            rows.filter(|row| row.starts_with("product_entities: ["))
                .collect::<Vec<_>>()
        };
        let before = old_assets(&paths.product_db());
        assert_eq!(before.len(), 2);
        drop(conn);

        let store = open(&paths).unwrap();

        let task = store
            .get_task(&lilia_contracts::TaskId::new("t1").unwrap())
            .unwrap();
        assert_eq!((task.title.as_str(), task.revision.get()), ("Kept", 4));
        assert_eq!(
            (task.tags.as_slice(), task.ready_notice),
            (&["ui".into()][..], true)
        );
        assert!(task.principle_ids.is_empty());
        assert_eq!(
            store
                .list_milestone_notes(&ProjectId::new("p1").unwrap())
                .unwrap(),
            []
        );
        // Projects are written without the list of assets they once had.
        let project = store.get_project(&ProjectId::new("p1").unwrap()).unwrap();
        store.upsert_project(&project).unwrap();
        assert!(
            store
                .list_entities(ProductEntityKind::ProjectAsset)
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.last_event_sequence().unwrap().get(), 1);
        drop(store);
        assert_eq!(old_assets(&paths.product_db()), before);

        let upgraded = contents(&paths.product_db());
        drop(open(&paths).unwrap());
        assert_eq!(contents(&paths.product_db()), upgraded);
        assert_eq!(backups(&paths).len(), 1);
        assert!(backups(&paths)[0].to_string_lossy().contains(".v12-"));
    }

    /// A home of version 13, whose memories the harness had created as `memories` says.
    fn home_of_version_13(memories: &str) -> (tempfile::TempDir, LiliaDataPaths) {
        let (home, paths) = home();
        let conn = create(&paths, 7, "");
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        separate_conversations_from_tasks(&conn).unwrap();
        record_version(&conn, 8).unwrap();
        complete_automation_log(&conn).unwrap();
        for (version, sql) in [
            (9, MIGRATION_V9),
            (10, MIGRATION_V10),
            (11, MIGRATION_V11),
            (12, MIGRATION_V12),
            (13, MIGRATION_V13),
        ] {
            conn.execute_batch(sql).unwrap();
            record_version(&conn, version).unwrap();
        }
        conn.execute_batch(memories).unwrap();
        (home, paths)
    }

    /// As version 13 had them, with the index of that time.
    const MEMORIES_OF_VERSION_13: &str = r#"
        CREATE TABLE product_memories (
          id TEXT PRIMARY KEY NOT NULL, scope TEXT NOT NULL, project_id TEXT,
          conversation_id TEXT, title TEXT NOT NULL, content TEXT NOT NULL,
          tags_json TEXT NOT NULL DEFAULT '[]', source TEXT NOT NULL DEFAULT 'manual',
          created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL,
          last_accessed_at INTEGER, hit_count INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX idx_product_memories_scope_project
          ON product_memories(scope, project_id, updated_at_ms DESC);
        CREATE VIRTUAL TABLE product_memories_fts
          USING fts5(id UNINDEXED, title, content, tags, tokenize = 'unicode61');
    "#;

    fn memory(store: &SqliteProductStore, id: &str) -> ProductMemory {
        store.get_memory(&MemoryId::new(id).unwrap()).unwrap()
    }

    #[test]
    fn a_home_of_version_13_keeps_every_memory_as_it_was() {
        let long = "长".repeat(900);
        let (_home, paths) = home_of_version_13(&format!(
            r#"{MEMORIES_OF_VERSION_13}
            INSERT INTO projects(id, name) VALUES ('p1', 'Demo');
            INSERT INTO product_memories VALUES
              ('manual', 'project', 'p1', 'c-old', 'Tabs', ' {long}
 ', '["a","b"]', 'manual', 1, 20, 9, 7),
              ('found', 'global', 'p1', 'c-old', 'Lint', 'Run clippy', '[]', 'auto_extracted', 2, 30, NULL, 0),
              ('legacy', 'global', NULL, NULL, 'Old', 'From before', '[]', 'manual', 3, 40, NULL, 0),
              ('orphan', 'project', 'gone', NULL, 'Lost', 'Its project is gone', '[]', 'manual', 4, 50, NULL, 0),
              ('talk', 'conversation', 'p1', 'c-gone', 'Talk', 'Only there', '[]', 'manual', 5, 60, NULL, 0);
            INSERT INTO product_memories_fts VALUES ('manual', 'Tabs', 'x', '');
            INSERT INTO product_entities(kind, id, payload_json, revision)
            VALUES ('legacy_memory', 'legacy', '{{}}', 1);"#
        ));

        let store = open(&paths).unwrap();

        let manual = memory(&store, "manual");
        assert_eq!(manual.scope, MemoryScope::Project);
        assert_eq!(manual.project_id, Some(ProjectId::new("p1").unwrap()));
        assert_eq!(manual.conversation_id, None);
        assert_eq!(manual.content.title, "Tabs");
        assert_eq!(manual.content.text, format!(" {long}\n "));
        assert_eq!(manual.content.tags, ["a", "b"]);
        assert_eq!((manual.created_at, manual.updated_at), (1, 20));
        assert_eq!((manual.version, manual.revision.get()), (1, 1));
        // Searches were counted, not uses.
        assert_eq!((manual.provided_count, manual.last_provided_at), (0, None));
        assert!(manual.counted_since > 0);

        for (id, origin, always, time) in [
            ("manual", MemoryAuthor::Manual, true, 20),
            ("found", MemoryAuthor::AutoExtracted, false, 30),
            ("legacy", MemoryAuthor::Imported, true, 40),
            ("orphan", MemoryAuthor::Manual, true, 50),
            ("talk", MemoryAuthor::Manual, true, 60),
        ] {
            let memory = memory(&store, id);
            assert_eq!((memory.origin, memory.always), (origin, always), "{id}");
            assert_eq!(memory.state, MemoryState::Active);
            let (versions, has_older) = store.list_memory_versions(&memory.id, None, 9).unwrap();
            assert!(!has_older);
            assert_eq!(versions.len(), 1);
            assert_eq!(versions[0].content, memory.content);
            assert_eq!((versions[0].author, versions[0].created_at), (origin, time));
        }
        assert_eq!(memory(&store, "found").project_id, None);
        let old = ConversationId::new("c-old").unwrap();
        for id in ["manual", "found"] {
            let (versions, _) = store
                .list_memory_versions(&memory(&store, id).id, None, 9)
                .unwrap();
            assert_eq!(versions[0].conversation_id.as_ref(), Some(&old));
        }
        assert!(memory(&store, "talk").conversation_id.is_some());
        let orphan = memory(&store, "orphan");
        assert_eq!(orphan.project_id, Some(ProjectId::new("gone").unwrap()));
        assert_eq!(store.list_memories().unwrap().len(), 5);
        assert_eq!(store.search_memories(&["clippy"], 9).unwrap().len(), 1);
        drop(store);

        let upgraded = contents(&paths.product_db());
        drop(open(&paths).unwrap());
        assert_eq!(contents(&paths.product_db()), upgraded);
        let backups = backups(&paths);
        assert_eq!(backups.len(), 1);
        assert!(backups[0].to_string_lossy().contains(".v13-"));
        let kept = contents(&backups[0]);
        let rows = |table: &str| kept.iter().filter(|row| row.starts_with(table)).count();
        assert_eq!(rows("product_memories: ["), 5);
        assert_eq!(rows("product_memories_fts: ["), 1);
    }

    #[test]
    fn homes_that_never_had_memories_or_older_ones_upgrade_too() {
        let (_home, paths) = home_of_version_13("");
        assert!(open(&paths).unwrap().list_memories().unwrap().is_empty());

        let (_home, paths) = home_of_version_13(
            "CREATE TABLE product_memories (
               id TEXT PRIMARY KEY NOT NULL, scope TEXT NOT NULL, project_id TEXT,
               conversation_id TEXT, title TEXT NOT NULL, content TEXT NOT NULL,
               tags_json TEXT NOT NULL DEFAULT '[]', source TEXT NOT NULL DEFAULT 'manual',
               created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL
             );
             INSERT INTO product_memories
             VALUES ('m', 'global', NULL, NULL, 'Tabs', 'Use tabs', '[]', 'manual', 1, 2);",
        );
        let store = open(&paths).unwrap();
        assert_eq!(memory(&store, "m").content.text, "Use tabs");
    }

    #[test]
    fn a_damaged_memory_neither_blocks_the_upgrade_nor_hides_others() {
        let (_home, paths) = home_of_version_13(&format!(
            "{MEMORIES_OF_VERSION_13}
            INSERT INTO product_memories VALUES
              ('good', 'global', NULL, NULL, 'Tabs', 'Use tabs', '[]', 'manual', 1, 2, NULL, 0),
              ('tags', 'global', NULL, NULL, 'Tags', 'Bad tags', 'not json', 'manual', 1, 2, NULL, 0),
              ('time', 'global', NULL, NULL, 'Time', 'Bad time', '[]', 'manual', 'x', 'y', NULL, 0),
              ('word', 'planet', '', '', 'Word', 'Bad words', '[]', 'someone', 1, 2, NULL, 0),
              ('byte', 'global', NULL, NULL, 'Byte', x'5573ff65', '[]', 'manual', 1, 2, NULL, 0),
              ('', 'global', NULL, NULL, 'No id', 'Out of reach', '[]', 'manual', 1, 2, NULL, 0);"
        ));
        let store = open(&paths).unwrap();
        let mut texts: Vec<_> = store
            .list_memories()
            .unwrap()
            .into_iter()
            .map(|memory| memory.content.text)
            .collect();
        texts.sort();
        assert_eq!(
            texts,
            [
                "Bad tags",
                "Bad time",
                "Bad words",
                "Use tabs",
                "Us\u{fffd}e"
            ]
        );
        for memory in store.list_memories().unwrap() {
            let (versions, _) = store.list_memory_versions(&memory.id, None, 9).unwrap();
            assert_eq!(versions[0].content, memory.content);
        }
        assert_eq!(store.search_memories(&["tabs"], 9).unwrap().len(), 1);
        drop(store);
        // What cannot be shown is still there.
        let stored = contents(&paths.product_db());
        let is_there = |text: &str| {
            let mut rows = stored.iter();
            rows.any(|row| row.starts_with("product_memories: [") && row.contains(text))
        };
        assert!(is_there("Out of reach"));
        assert!(is_there("not json"));
    }

    #[test]
    fn homes_of_older_versions_upgrade_in_one_step() {
        for (version, sql) in [
            (
                1,
                "INSERT INTO projects(id, name) VALUES ('p1', 'Demo');
                 INSERT INTO tasks(id, project_id, title, status, revision) VALUES
                   ('cut', 'p1', 'Cut off', 'blocked', 3);
                 INSERT INTO agent_session_bindings(binding_id, task_id, agent_session) VALUES
                   ('b1', 'cut', 's1');",
            ),
            (
                6,
                "INSERT INTO projects(id, name) VALUES ('p1', 'Demo');
                 INSERT INTO tasks(
                   id, project_id, title, status, blocked_reason, updated_at, revision
                 ) VALUES
                   ('cut', 'p1', 'Cut off', 'blocked',
                    'Interrupted by unexpected application exit', 70, 3);
                 INSERT INTO agent_session_bindings(binding_id, task_id, agent_session) VALUES
                   ('b1', 'cut', 's1');",
            ),
        ] {
            let (_home, paths) = home();
            let conn = create(&paths, version, sql);
            conn.execute_batch("CREATE TABLE conversations (id TEXT);")
                .unwrap();
            let before = contents(&paths.product_db());
            assert!(open(&paths).is_err());
            assert_eq!(contents(&paths.product_db()), before);
            conn.execute_batch("DROP TABLE conversations;").unwrap();
            drop(conn);

            let store = open(&paths).unwrap();

            let cut = get(&store, "cut");
            assert_eq!((cut.title.as_str(), cut.revision.get()), ("Cut off", 3));
            assert_eq!(cut.interrupted_at, (version == 6).then_some(70));
            assert_eq!(
                store.find_conversation_by_session("s1").unwrap(),
                Some(cut.id)
            );
            assert!(
                backups(&paths)[0]
                    .to_string_lossy()
                    .contains(&format!(".v{version}-"))
            );
        }
    }

    #[test]
    fn a_new_home_needs_no_backup() {
        let (_home, paths) = home();
        let store = open(&paths).unwrap();
        assert!(store.list_conversations().unwrap().is_empty());
        assert!(backups(&paths).is_empty());
    }
}
