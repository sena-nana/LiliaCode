use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_storage::LiliaDataPaths;
use mutsuki_agent_contracts::{AgentError, AgentResult, AgentSession};
use mutsuki_agent_services::SessionPersistence;
use rusqlite::{Connection, OptionalExtension, params};

use crate::HarnessError;

const AGENT_DIR_NAME: &str = "agent";
const SESSIONS_DB_FILE: &str = "sessions.sqlite3";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObservedSessionVersion {
    next_event_sequence: u64,
    updated_at: i64,
}

/// Durable SQLite persistence for Mutsuki [`AgentSession`]s under `LILIA_HOME/agent/sessions.sqlite3`.
///
/// Tracks per-session `(next_event_sequence, updated_at)` versions observed by this process so
/// two processes sharing `$LILIA_HOME` (e.g., Desktop and `lilia-service --serve`) cannot
/// silently clobber newer session events with a stale in-memory snapshot.
pub struct SqliteSessionPersistence {
    path: PathBuf,
    conn: Mutex<Connection>,
    observed_versions: Mutex<HashMap<String, ObservedSessionVersion>>,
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
            observed_versions: Mutex::new(HashMap::new()),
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

    /// Loads the latest persisted version of a single session directly from SQLite and refreshes
    /// this process's observed version watermark for it.
    pub fn load_session(&self, session_id: &str) -> Result<Option<AgentSession>, HarnessError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| HarnessError::Persistence("session store mutex poisoned".into()))?;
        let row: Option<(String, i64, i64)> = conn
            .query_row(
                "SELECT payload_json, next_event_sequence, updated_at
                 FROM agent_sessions WHERE session_id = ?1",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let Some((payload, next_seq, updated_at)) = row else {
            return Ok(None);
        };
        let session: AgentSession = serde_json::from_str(&payload)?;
        if let Ok(mut observed) = self.observed_versions.lock() {
            observed.insert(
                session.session_id.clone(),
                ObservedSessionVersion {
                    next_event_sequence: u64::try_from(next_seq.max(0)).unwrap_or(0),
                    updated_at,
                },
            );
        }
        Ok(Some(session))
    }

    /// Returns `true` when SQLite has a newer version of `session` written by another process.
    pub fn is_session_stale(&self, session: &AgentSession) -> Result<bool, HarnessError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| HarnessError::Persistence("session store mutex poisoned".into()))?;
        let row: Option<(i64, i64)> = conn
            .query_row(
                "SELECT next_event_sequence, updated_at
                 FROM agent_sessions WHERE session_id = ?1",
                params![session.session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let Some((db_seq_i64, db_updated_at)) = row else {
            return Ok(false);
        };
        let db_seq = u64::try_from(db_seq_i64.max(0)).unwrap_or(0);
        if db_seq > session.next_event_sequence {
            return Ok(true);
        }
        let observed = self
            .observed_versions
            .lock()
            .ok()
            .and_then(|guard| guard.get(&session.session_id).copied());
        Ok(observed.is_some_and(|obs| db_updated_at > obs.updated_at))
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
            .prepare(
                "SELECT payload_json, next_event_sequence, updated_at
                 FROM agent_sessions ORDER BY rowid ASC",
            )
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;
        let mut sessions = Vec::new();
        let mut watermarks = HashMap::new();
        for row in rows {
            let (payload, next_seq, updated_at) = row.map_err(|err| {
                AgentError::new("agent.session.persistence_failed", err.to_string())
            })?;
            let session: AgentSession = serde_json::from_str(&payload).map_err(|err| {
                AgentError::new(
                    "agent.session.persistence_invalid",
                    format!("failed to decode persisted session: {err}"),
                )
            })?;
            watermarks.insert(
                session.session_id.clone(),
                ObservedSessionVersion {
                    next_event_sequence: u64::try_from(next_seq.max(0)).unwrap_or(0),
                    updated_at,
                },
            );
            sessions.push(session);
        }
        if let Ok(mut observed) = self.observed_versions.lock() {
            *observed = watermarks;
        }
        Ok(sessions)
    }

    fn store(&self, session: &AgentSession) -> AgentResult<()> {
        let payload = serde_json::to_string(session)
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let turn_count_i64 = i64::try_from(session.turn_count).unwrap_or(i64::MAX);
        let next_seq_i64 = i64::try_from(session.next_event_sequence).unwrap_or(i64::MAX);

        let mut conn = self.conn.lock().map_err(|_| {
            AgentError::new(
                "agent.session.persistence_failed",
                "session store mutex poisoned",
            )
        })?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;

        let existing: Option<(i64, i64)> = tx
            .query_row(
                "SELECT next_event_sequence, updated_at
                 FROM agent_sessions WHERE session_id = ?1",
                params![session.session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;

        let mut updated_at_i64 = now_i64;
        if let Some((db_seq_i64, db_updated_at)) = existing {
            let db_seq = u64::try_from(db_seq_i64.max(0)).unwrap_or(0);
            let observed = self
                .observed_versions
                .lock()
                .ok()
                .and_then(|guard| guard.get(&session.session_id).copied());
            let concurrent_write_detected = db_seq > session.next_event_sequence
                || match observed {
                    Some(obs) => db_updated_at > obs.updated_at,
                    None => db_seq > 0 || db_updated_at > 0,
                };
            if concurrent_write_detected {
                return Err(AgentError::new(
                    "agent.session.concurrent_modification",
                    format!(
                        "session `{}` was modified concurrently in SQLite (db_seq={db_seq}, local_seq={}); refusing to clobber newer data",
                        session.session_id, session.next_event_sequence
                    ),
                ));
            }
            updated_at_i64 = now_i64.max(db_updated_at.saturating_add(1));
        }

        tx.execute(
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

        tx.commit()
            .map_err(|err| AgentError::new("agent.session.persistence_failed", err.to_string()))?;

        if let Ok(mut observed) = self.observed_versions.lock() {
            observed.insert(
                session.session_id.clone(),
                ObservedSessionVersion {
                    next_event_sequence: session.next_event_sequence,
                    updated_at: updated_at_i64,
                },
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::AgentMessage;
    use mutsuki_agent_sdk::{session_cell_ref, session_resource_ref};

    use super::*;

    fn sample_session(id: &str, seq: u64, msg: &str) -> AgentSession {
        let mut s = AgentSession::new(
            id,
            "lilia.profile.standard",
            session_resource_ref("test", id),
            session_cell_ref("test", id),
        );
        s.next_event_sequence = seq;
        s.turn_count = seq;
        s.messages.push(AgentMessage::user(msg));
        s
    }

    #[test]
    fn concurrent_process_writes_prevent_silent_session_clobber() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db_path = temp.path().join("sessions.sqlite3");

        let proc_a = SqliteSessionPersistence::open(&db_path).expect("open A");
        let proc_b = SqliteSessionPersistence::open(&db_path).expect("open B");

        let s1 = sample_session("sess-shared", 1, "turn 1");
        proc_a.store(&s1).expect("A stores v1");

        // Both processes load v1.
        let loaded_a = proc_a.load().expect("A load");
        let loaded_b = proc_b.load().expect("B load");
        assert_eq!(loaded_a.len(), 1);
        assert_eq!(loaded_b.len(), 1);

        // Process B advances session to v2 and persists.
        let mut s2_b = loaded_b[0].clone();
        s2_b.next_event_sequence = 2;
        s2_b.turn_count = 2;
        s2_b.messages.push(AgentMessage::user("turn 2 from B"));
        proc_b.store(&s2_b).expect("B stores v2");

        // Process A's stale snapshot must be detected as stale and refused on write.
        let mut stale_a = loaded_a[0].clone();
        assert!(proc_a.is_session_stale(&stale_a).expect("stale check"));
        stale_a
            .messages
            .push(AgentMessage::user("stale write from A"));
        let err = proc_a
            .store(&stale_a)
            .expect_err("stale write must fail instead of clobbering B");
        assert_eq!(err.code, "agent.session.concurrent_modification");

        // Process B's data on disk must still be intact.
        let refreshed = proc_a
            .load_session("sess-shared")
            .expect("reload")
            .expect("exists");
        assert_eq!(refreshed.next_event_sequence, 2);
        assert!(
            refreshed
                .messages
                .iter()
                .any(|m| m.content == "turn 2 from B")
        );

        // After refreshing watermark via load_session, Process A can safely write v3.
        let mut s3_a = refreshed;
        s3_a.next_event_sequence = 3;
        s3_a.turn_count = 3;
        proc_a.store(&s3_a).expect("A stores v3 after refresh");
    }
}
