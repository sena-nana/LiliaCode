use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_storage::LiliaDataPaths;
use mutsuki_agent_contracts::{AgentError, AgentResult, AgentSession};
use mutsuki_agent_services::SessionPersistence;
use rusqlite::{Connection, params};

use crate::HarnessError;

const AGENT_DIR_NAME: &str = "agent";
const SESSIONS_DB_FILE: &str = "sessions.sqlite3";

/// Durable SQLite persistence for Mutsuki [`AgentSession`]s under `LILIA_HOME/agent/sessions.sqlite3`.
pub struct SqliteSessionPersistence {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl SqliteSessionPersistence {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, HarnessError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn =
            Connection::open(&path).map_err(|err| HarnessError::Persistence(err.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS agent_sessions (
                 session_id TEXT PRIMARY KEY NOT NULL,
                 profile_id TEXT NOT NULL,
                 title TEXT,
                 turn_count INTEGER NOT NULL DEFAULT 0,
                 next_event_sequence INTEGER NOT NULL DEFAULT 0,
                 payload_json TEXT NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT 0
             );",
        )
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;

        Ok(Self {
            path,
            conn: Mutex::new(conn),
        })
    }

    pub fn open_under_home(paths: &LiliaDataPaths) -> Result<Self, HarnessError> {
        Self::open(Self::default_path(paths))
    }

    pub fn default_path(paths: &LiliaDataPaths) -> PathBuf {
        paths.home().join(AGENT_DIR_NAME).join(SESSIONS_DB_FILE)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn session_count(&self) -> Result<usize, HarnessError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| HarnessError::Persistence("session store mutex poisoned".into()))?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM agent_sessions", [], |row| row.get(0))
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }
}

impl SessionPersistence for SqliteSessionPersistence {
    fn load(&self) -> AgentResult<Vec<AgentSession>> {
        let conn = self.conn.lock().map_err(|_| {
            AgentError::new(
                "agent.session.persistence_failed",
                "session store mutex poisoned",
            )
        })?;
        let mut stmt = conn
            .prepare("SELECT payload_json FROM agent_sessions ORDER BY rowid ASC")
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;
        let mut sessions = Vec::new();
        for row in rows {
            let payload = row.map_err(|err| {
                AgentError::new("agent.session.persistence_failed", err.to_string())
            })?;
            let session: AgentSession = serde_json::from_str(&payload).map_err(|err| {
                AgentError::new(
                    "agent.session.persistence_invalid",
                    format!("failed to decode persisted session: {err}"),
                )
            })?;
            sessions.push(session);
        }
        Ok(sessions)
    }

    fn store(&self, session: &AgentSession) -> AgentResult<()> {
        let payload = serde_json::to_string(session)
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;
        let updated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let updated_at_i64 = i64::try_from(updated_at).unwrap_or(i64::MAX);
        let turn_count_i64 = i64::try_from(session.turn_count).unwrap_or(i64::MAX);
        let next_seq_i64 = i64::try_from(session.next_event_sequence).unwrap_or(i64::MAX);

        let conn = self.conn.lock().map_err(|_| {
            AgentError::new(
                "agent.session.persistence_failed",
                "session store mutex poisoned",
            )
        })?;
        conn.execute(
            "INSERT INTO agent_sessions (
                 session_id, profile_id, title, turn_count, next_event_sequence, payload_json, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id) DO UPDATE SET
                 profile_id = excluded.profile_id,
                 title = excluded.title,
                 turn_count = excluded.turn_count,
                 next_event_sequence = excluded.next_event_sequence,
                 payload_json = excluded.payload_json,
                 updated_at = excluded.updated_at",
            params![
                session.session_id,
                session.profile_id,
                session.title,
                turn_count_i64,
                next_seq_i64,
                payload,
                updated_at_i64,
            ],
        )
        .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;
        Ok(())
    }
}
