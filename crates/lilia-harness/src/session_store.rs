use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_storage::{
    DbError, HomeWriter, LiliaDataPaths, open_owned_for_reading, open_read_only_connection,
};
use mutsuki_agent_contracts::{
    AgentError, AgentEvent, AgentMessage, AgentResult, AgentRole, AgentSession,
};
use mutsuki_agent_services::{OnDemandSessionPersistence, SessionPersistence};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use serde_json::Value;

use crate::HarnessError;
use crate::engine::ScannedSession;
use crate::session_digest::SessionDigest;

const AGENT_DIR_NAME: &str = "agent";
const SESSIONS_DB_FILE: &str = "sessions.sqlite3";
/// `PRAGMA user_version` of `sessions.sqlite3`. Every database written so far carries 0; the first
/// incompatible layout must raise it so that older programs refuse the file.
const SESSION_SCHEMA_VERSION: i64 = 0;
/// Has to be raised when a summary of the same log becomes another one. All are made again then.
const SUMMARY_VERSION: i64 = 1;

/// The event sequence and the time of a log.
type StoredAs = (i64, i64);
type Summary = (Arc<SessionDigest>, ScannedSession);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObservedSessionVersion {
    next_event_sequence: u64,
    updated_at: i64,
}

pub(crate) struct StoredDigest {
    pub(crate) session_id: String,
    /// Unix epoch milliseconds.
    pub(crate) updated_at_ms: i64,
    pub(crate) digest: Arc<SessionDigest>,
}

pub(crate) enum SessionSince {
    Missing,
    Same,
    Changed {
        sequence: i64,
        session: Box<AgentSession>,
    },
}

/// Durable SQLite persistence for Mutsuki [`AgentSession`]s under `LILIA_HOME/agent/sessions.sqlite3`.
///
/// Tracks per-session `(next_event_sequence, updated_at)` versions observed by this store so that a
/// stale in-memory snapshot cannot silently clobber newer session events.
pub struct SqliteSessionPersistence {
    path: PathBuf,
    conn: Mutex<Connection>,
    observed_versions: Mutex<HashMap<String, ObservedSessionVersion>>,
    digests: Mutex<HashMap<String, (StoredAs, Arc<SessionDigest>)>>,
    /// The sessions whose log was damaged when it was last wanted.
    unreadable: Mutex<HashSet<String>>,
    /// Set when the database is writable. Declared last: the home is released after the file is
    /// closed.
    _writer: Option<HomeWriter>,
}

impl SqliteSessionPersistence {
    /// Opens the session database of the home `writer` owns. The home stays owned for as long as
    /// the store exists.
    pub(crate) fn open(writer: &HomeWriter) -> Result<Self, HarnessError> {
        let path = Self::default_path(writer.paths());
        ensure_session_schema_supported(writer)?;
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
             );
             CREATE TABLE IF NOT EXISTS session_summaries (
                 session_id TEXT PRIMARY KEY NOT NULL,
                 version INTEGER NOT NULL,
                 next_event_sequence INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 summary_json TEXT NOT NULL
             );",
        )
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;

        Ok(Self::from_connection(path, conn, Some(writer.clone())))
    }

    /// Opens the existing session database of `paths` for reading while another process writes it.
    pub(crate) fn open_read_only(paths: &LiliaDataPaths) -> Result<Self, HarnessError> {
        let path = Self::default_path(paths);
        let conn = open_read_only_connection(&path)?;
        check_schema_version(&conn, &path)?;
        Ok(Self::from_connection(path, conn, None))
    }

    fn from_connection(path: PathBuf, conn: Connection, writer: Option<HomeWriter>) -> Self {
        Self {
            path,
            conn: Mutex::new(conn),
            observed_versions: Mutex::new(HashMap::new()),
            digests: Mutex::default(),
            unreadable: Mutex::default(),
            _writer: writer,
        }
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

    pub fn list_session_ids(&self) -> Result<Vec<String>, HarnessError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| HarnessError::Persistence("session store mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare("SELECT session_id FROM agent_sessions ORDER BY rowid ASC")
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row.map_err(|err| HarnessError::Persistence(err.to_string()))?);
        }
        Ok(ids)
    }

    /// The digests of all sessions, the oldest first. Holds one log at a time. A session that
    /// cannot be read is left out.
    pub(crate) fn digests(&self) -> Result<Vec<StoredDigest>, HarnessError> {
        let stored = {
            let conn = lock(&self.conn);
            let mut rows = conn
                .prepare("SELECT session_id, updated_at FROM agent_sessions ORDER BY rowid ASC")
                .map_err(|err| HarnessError::Persistence(err.to_string()))?;
            rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .and_then(|rows| rows.collect::<Result<Vec<(String, i64)>, _>>())
                .map_err(|err| HarnessError::Persistence(err.to_string()))?
        };
        let mut digests = Vec::with_capacity(stored.len());
        for (session_id, updated_at_ms) in stored {
            if let Ok(Some(digest)) = self.digest(&session_id) {
                digests.push(StoredDigest {
                    session_id,
                    updated_at_ms,
                    digest,
                });
            }
        }
        Ok(digests)
    }

    /// Returns the local timezone offset from UTC in seconds, as reported by SQLite's localtime.
    pub fn local_utc_offset_secs(&self) -> i64 {
        let Ok(conn) = self.conn.lock() else {
            return 0;
        };
        conn.query_row(
            "SELECT CAST(strftime('%s', 'now', 'localtime') AS INTEGER) - CAST(strftime('%s', 'now') AS INTEGER)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0)
    }

    /// Loads the latest persisted version of a single session directly from SQLite and refreshes
    /// this process's observed version watermark for it.
    pub fn load_session(&self, session_id: &str) -> Result<Option<AgentSession>, HarnessError> {
        let session = self.read_session(session_id);
        let mut unreadable = lock(&self.unreadable);
        match &session {
            Ok(_) => {
                unreadable.remove(session_id);
            }
            Err(HarnessError::HistoryUnreadable) => {
                unreadable.insert(session_id.to_owned());
            }
            Err(_) => {}
        }
        session
    }

    /// Whether the log was damaged when it was last wanted.
    pub(crate) fn is_unreadable(&self, session_id: &str) -> bool {
        lock(&self.unreadable).contains(session_id)
    }

    pub(crate) fn unreadable_sessions(&self) -> Vec<String> {
        lock(&self.unreadable).iter().cloned().collect()
    }

    fn read_session(&self, session_id: &str) -> Result<Option<AgentSession>, HarnessError> {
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
            .map_err(log_error)?;
        let Some((payload, next_seq, updated_at)) = row else {
            return Ok(None);
        };
        let session = decode_session(session_id, &payload)?;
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

    /// What is counted from a session, `None` if it is not stored. Only a session that was stored
    /// again since the last call is read again.
    pub(crate) fn digest(
        &self,
        session_id: &str,
    ) -> Result<Option<Arc<SessionDigest>>, HarnessError> {
        let stored_as: Option<StoredAs> = lock(&self.conn)
            .query_row(
                "SELECT next_event_sequence, updated_at FROM agent_sessions WHERE session_id = ?1",
                [session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let known = lock(&self.digests).get(session_id).cloned();
        if let Some((known_as, digest)) = known
            && Some(known_as) == stored_as
        {
            return Ok(Some(digest));
        }
        Ok(self.summary(session_id)?.map(|(digest, _)| digest))
    }

    /// All that lists, states, statistics and limits need of a session, `None` if it is not
    /// stored. The log is only read if it changed since its summary was stored.
    pub(crate) fn summary(&self, session_id: &str) -> Result<Option<Summary>, HarnessError> {
        self.summary_of_version(session_id, Some(SUMMARY_VERSION))
    }

    /// Reads the log if `version` is `None`.
    fn summary_of_version(
        &self,
        session_id: &str,
        version: Option<i64>,
    ) -> Result<Option<Summary>, HarnessError> {
        type Row = (i64, i64, Option<String>, Option<String>);
        let mark = |error: &HarnessError| {
            if matches!(error, HarnessError::HistoryUnreadable) {
                lock(&self.unreadable).insert(session_id.to_owned());
            }
        };
        let row: Option<Row> = lock(&self.conn)
            .query_row(
                "SELECT log.next_event_sequence, log.updated_at, known.summary_json,
                        CASE WHEN known.summary_json IS NULL THEN log.payload_json END
                 FROM agent_sessions log LEFT JOIN session_summaries known
                   ON known.session_id = log.session_id AND known.version = ?2
                  AND known.next_event_sequence = log.next_event_sequence
                  AND known.updated_at = log.updated_at
                 WHERE log.session_id = ?1",
                params![session_id, version],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(log_error)
            .inspect_err(mark)?;
        let Some((sequence, updated_at, known, payload)) = row else {
            return Ok(None);
        };
        let (digest, scanned) = if let Some(known) = known {
            match serde_json::from_str(&known) {
                Ok(summary) => summary,
                Err(_) => return self.summary_of_version(session_id, None),
            }
        } else {
            let session =
                decode_session(session_id, &payload.unwrap_or_default()).inspect_err(mark)?;
            let summary = (SessionDigest::of(&session), ScannedSession::of(&session));
            // Without it the log is read again the next time.
            let _ = lock(&self.conn).execute(
                "INSERT OR REPLACE INTO session_summaries
                     (session_id, version, next_event_sequence, updated_at, summary_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    session_id,
                    SUMMARY_VERSION,
                    sequence,
                    updated_at,
                    serde_json::to_string(&summary)?
                ],
            );
            summary
        };
        let digest = Arc::new(digest);
        lock(&self.digests).insert(
            session_id.to_owned(),
            ((sequence, updated_at), Arc::clone(&digest)),
        );
        Ok(Some((digest, scanned)))
    }

    /// The messages of a session, none if it is not stored. Leaves the sessions in memory alone.
    pub(crate) fn messages(&self, session_id: &str) -> Result<Vec<AgentMessage>, HarnessError> {
        Ok(match self.session_after(session_id, None)? {
            SessionSince::Changed { session, .. } => session.messages,
            SessionSince::Missing | SessionSince::Same => Vec::new(),
        })
    }

    /// Reads a session only if it got events since `known`.
    pub(crate) fn session_after(
        &self,
        session_id: &str,
        known: Option<i64>,
    ) -> Result<SessionSince, HarnessError> {
        // The payload is only touched when it is needed: it can be megabytes.
        let row: Option<(i64, Option<String>)> = lock(&self.conn)
            .query_row(
                "SELECT next_event_sequence,
                        CASE WHEN next_event_sequence IS ?2 THEN NULL ELSE payload_json END
                 FROM agent_sessions WHERE session_id = ?1",
                params![session_id, known],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(log_error)?;
        Ok(match row {
            None => SessionSince::Missing,
            Some((_, None)) => SessionSince::Same,
            Some((sequence, Some(payload))) => SessionSince::Changed {
                sequence,
                session: Box::new(decode_session(session_id, &payload)?),
            },
        })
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

fn decode_session(session_id: &str, payload: &str) -> Result<AgentSession, HarnessError> {
    serde_json::from_str(payload)
        .ok()
        .filter(|session: &AgentSession| {
            session.session_id == session_id && !session.profile_id.trim().is_empty()
        })
        .ok_or(HarnessError::HistoryUnreadable)
}

/// A log that is not text is damaged. What does not concern the files may be over the next time.
fn log_error(error: rusqlite::Error) -> HarnessError {
    match error {
        rusqlite::Error::InvalidColumnType(..) | rusqlite::Error::FromSqlConversionFailure(..) => {
            HarnessError::HistoryUnreadable
        }
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(
                failure.code,
                ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase
            ) =>
        {
            HarnessError::DatabaseDamaged
        }
        error => HarnessError::Persistence(error.to_string()),
    }
}

const INVALID_SESSION: &str = "agent.session.persistence_invalid";
const DAMAGED_DATABASE: &str = "agent.session.persistence_damaged";
const FAILED: &str = "agent.session.persistence_failed";

/// Tells a damaged log from one that the database does not give now.
pub(crate) fn history_error(error: AgentError) -> HarnessError {
    match error.code.as_str() {
        INVALID_SESSION => HarnessError::HistoryUnreadable,
        DAMAGED_DATABASE => HarnessError::DatabaseDamaged,
        _ => HarnessError::Persistence(error.message),
    }
}

/// `None` if the log was only not there or did not take what was to be added.
pub(crate) fn storage_error(error: AgentError) -> Option<HarnessError> {
    let is_of_storage = [INVALID_SESSION, DAMAGED_DATABASE, FAILED].contains(&error.code.as_str());
    is_of_storage.then(|| history_error(error))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Fails when the session database of the home `writer` owns was written by a newer LiliaCode,
/// without changing what it contains. A missing file is supported.
pub(crate) fn ensure_session_schema_supported(writer: &HomeWriter) -> Result<(), HarnessError> {
    let path = SqliteSessionPersistence::default_path(writer.paths());
    if !path.exists() {
        return Ok(());
    }
    check_schema_version(&open_owned_for_reading(&path, writer)?, &path)
}

fn check_schema_version(conn: &Connection, path: &Path) -> Result<(), HarnessError> {
    let found: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;
    if found > SESSION_SCHEMA_VERSION {
        return Err(DbError::SchemaTooNew {
            database: path.to_path_buf(),
            found,
            supported: SESSION_SCHEMA_VERSION,
        }
        .into());
    }
    Ok(())
}

/// Inspects a persisted [`AgentSession`] and returns all `turn_id`s of un-finalized / crashed
/// turns (left in `running` state or with dangling tool calls that lack results and are not
/// awaiting interactive approval/input) in deterministic event order.
pub fn detect_interrupted_turns(session: &AgentSession) -> Vec<String> {
    let mut turn_order: Vec<&str> = Vec::new();
    let mut seen_turns: BTreeSet<&str> = BTreeSet::new();
    let mut turn_states: BTreeMap<&str, &str> = BTreeMap::new();
    let mut completed_calls: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut started_calls: Vec<(&str, &str)> = Vec::new();
    let mut last_turn_id: Option<&str> = None;

    for env in &session.events {
        if let Some(tid) = env.meta.turn_id.as_deref().filter(|t| !t.is_empty()) {
            if seen_turns.insert(tid) {
                turn_order.push(tid);
            }
            last_turn_id = Some(tid);
        }
        match &env.event {
            AgentEvent::TurnState { turn_id, status } => {
                if seen_turns.insert(turn_id.as_str()) {
                    turn_order.push(turn_id.as_str());
                }
                turn_states.insert(turn_id.as_str(), status.as_str());
                last_turn_id = Some(turn_id.as_str());
            }
            AgentEvent::FinalResponse { turn_id, .. } => {
                if seen_turns.insert(turn_id.as_str()) {
                    turn_order.push(turn_id.as_str());
                }
                turn_states.insert(turn_id.as_str(), "completed");
                last_turn_id = Some(turn_id.as_str());
            }
            AgentEvent::Cancelled { turn_id } => {
                if seen_turns.insert(turn_id.as_str()) {
                    turn_order.push(turn_id.as_str());
                }
                turn_states.insert(turn_id.as_str(), "cancelled");
                last_turn_id = Some(turn_id.as_str());
            }
            AgentEvent::Failed {
                turn_id: Some(turn_id),
                ..
            } => {
                if seen_turns.insert(turn_id.as_str()) {
                    turn_order.push(turn_id.as_str());
                }
                turn_states.insert(turn_id.as_str(), "failed");
                last_turn_id = Some(turn_id.as_str());
            }
            AgentEvent::ToolCall {
                turn_id, call_id, ..
            }
            | AgentEvent::ToolCallStarted {
                turn_id, call_id, ..
            } => {
                if seen_turns.insert(turn_id.as_str()) {
                    turn_order.push(turn_id.as_str());
                }
                started_calls.push((turn_id.as_str(), call_id.as_str()));
                last_turn_id = Some(turn_id.as_str());
            }
            AgentEvent::ToolCallCompleted {
                turn_id, call_id, ..
            }
            | AgentEvent::ToolResult {
                turn_id, call_id, ..
            } => {
                completed_calls.insert((turn_id.as_str(), call_id.as_str()));
            }
            AgentEvent::UserMessage { turn_id, .. } => {
                if seen_turns.insert(turn_id.as_str()) {
                    turn_order.push(turn_id.as_str());
                }
                last_turn_id = Some(turn_id.as_str());
            }
            _ => {}
        }
    }

    let open_call_turns: BTreeSet<&str> = started_calls
        .iter()
        .filter(|(turn_id, call_id)| !completed_calls.contains(&(*turn_id, *call_id)))
        .map(|(turn_id, _)| *turn_id)
        .collect();

    let mut interrupted: Vec<String> = Vec::new();
    let mut added: BTreeSet<&str> = BTreeSet::new();

    for &turn_id in &turn_order {
        let state = turn_states.get(turn_id).copied();
        let is_running = matches!(state, Some("running" | "started"));
        let has_open_call = open_call_turns.contains(turn_id)
            && !matches!(
                state,
                Some(
                    "completed"
                        | "failed"
                        | "cancelled"
                        | "interrupted"
                        | "waiting_approval"
                        | "waiting_interaction"
                )
            );
        if (is_running || has_open_call) && added.insert(turn_id) {
            interrupted.push(turn_id.to_owned());
        }
    }

    if let Some(last_asst_pos) = session
        .messages
        .iter()
        .rposition(|msg| msg.role == AgentRole::Assistant)
    {
        let replied_ids: BTreeSet<&str> = session.messages[last_asst_pos + 1..]
            .iter()
            .filter(|msg| msg.role == AgentRole::Tool)
            .filter_map(|msg| {
                msg.metadata
                    .as_ref()
                    .and_then(|meta| meta.get("tool_call_id").or_else(|| meta.get("call_id")))
                    .and_then(Value::as_str)
            })
            .collect();
        let has_dangling_msg_call = session.messages[last_asst_pos]
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("tool_calls"))
            .and_then(Value::as_array)
            .is_some_and(|calls| {
                calls.iter().any(|c| {
                    c.get("call_id")
                        .or_else(|| c.get("id"))
                        .and_then(Value::as_str)
                        .is_some_and(|id| !replied_ids.contains(id))
                })
            });
        if has_dangling_msg_call
            && let Some(tid) = last_turn_id
            && !matches!(
                turn_states.get(tid).copied(),
                Some(
                    "completed"
                        | "failed"
                        | "cancelled"
                        | "interrupted"
                        | "waiting_approval"
                        | "waiting_interaction"
                )
            )
            && added.insert(tid)
        {
            interrupted.push(tid.to_owned());
        }
    }

    interrupted
}

/// Inspects a persisted [`AgentSession`] and returns the `turn_id` of an un-finalized / crashed
/// turn (a turn left in `running` state or with dangling tool calls that lack results and are
/// not awaiting interactive approval/input).
pub fn detect_interrupted_turn(session: &AgentSession) -> Option<String> {
    detect_interrupted_turns(session).into_iter().next()
}

impl OnDemandSessionPersistence for SqliteSessionPersistence {
    fn session_ids(&self) -> AgentResult<Vec<String>> {
        self.list_session_ids()
            .map_err(|err| AgentError::new(FAILED, err.to_string()))
    }

    fn load_session(&self, session_id: &str) -> AgentResult<Option<AgentSession>> {
        Self::load_session(self, session_id).map_err(|err| {
            let code = match err {
                HarnessError::HistoryUnreadable => INVALID_SESSION,
                HarnessError::DatabaseDamaged => DAMAGED_DATABASE,
                _ => FAILED,
            };
            AgentError::new(code, err.to_string())
        })
    }
}

impl SessionPersistence for SqliteSessionPersistence {
    fn load(&self) -> AgentResult<Vec<AgentSession>> {
        let mut sessions = Vec::new();
        for session_id in self.session_ids()? {
            sessions.extend(OnDemandSessionPersistence::load_session(self, &session_id)?);
        }
        Ok(sessions)
    }

    fn store(&self, session: &AgentSession) -> AgentResult<()> {
        let payload = serde_json::to_string(session)
            .map_err(|err| AgentError::new(FAILED, err.to_string()))?;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let turn_count_i64 = i64::try_from(session.turn_count).unwrap_or(i64::MAX);
        let next_seq_i64 = i64::try_from(session.next_event_sequence).unwrap_or(i64::MAX);

        let mut conn = self
            .conn
            .lock()
            .map_err(|_| AgentError::new(FAILED, "session store mutex poisoned"))?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|err| AgentError::new(FAILED, err.to_string()))?;

        let existing: Option<(i64, i64)> = tx
            .query_row(
                "SELECT next_event_sequence, updated_at
                 FROM agent_sessions WHERE session_id = ?1",
                params![session.session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| AgentError::new(FAILED, err.to_string()))?;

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
        .map_err(|err| AgentError::new(FAILED, err.to_string()))?;

        tx.commit()
            .map_err(|err| AgentError::new(FAILED, err.to_string()))?;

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

    use lilia_storage::WriterRole;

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
        let writer =
            HomeWriter::acquire(&LiliaDataPaths::from_home(temp.path()), WriterRole::Desktop)
                .expect("writer");

        let proc_a = SqliteSessionPersistence::open(&writer).expect("open A");
        let proc_b = SqliteSessionPersistence::open(&writer).expect("open B");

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

    #[test]
    fn a_newer_session_schema_is_refused_without_touching_the_file() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = LiliaDataPaths::from_home(home.path());
        let db_path = SqliteSessionPersistence::default_path(&paths);
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        Connection::open(&db_path)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE future (id TEXT); PRAGMA user_version = {};",
                SESSION_SCHEMA_VERSION + 1
            ))
            .unwrap();
        let before = std::fs::read(&db_path).unwrap();

        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
        assert!(SqliteSessionPersistence::open(&writer).is_err());
        assert!(SqliteSessionPersistence::open_read_only(&paths).is_err());
        assert_eq!(std::fs::read(&db_path).unwrap(), before);
    }

    #[test]
    fn detect_interrupted_turns_discovers_all_unfinished_turns_in_order() {
        use mutsuki_agent_contracts::{AgentEventEnvelope, AgentEventMeta};

        let mut session = sample_session("sess-multi-int", 0, "hi");
        session.events = vec![
            AgentEventEnvelope {
                session_id: "sess-multi-int".into(),
                sequence: 1,
                meta: AgentEventMeta::new("e1", "test").with_turn("turn-a"),
                event: AgentEvent::ToolCall {
                    turn_id: "turn-a".into(),
                    call_id: "call-a".into(),
                    name: "workspace.read_file".into(),
                    input: serde_json::json!({}),
                },
            },
            AgentEventEnvelope {
                session_id: "sess-multi-int".into(),
                sequence: 2,
                meta: AgentEventMeta::new("e2", "test").with_turn("turn-b"),
                event: AgentEvent::TurnState {
                    turn_id: "turn-b".into(),
                    status: "started".into(),
                },
            },
            AgentEventEnvelope {
                session_id: "sess-multi-int".into(),
                sequence: 3,
                meta: AgentEventMeta::new("e3", "test").with_turn("turn-c"),
                event: AgentEvent::TurnState {
                    turn_id: "turn-c".into(),
                    status: "completed".into(),
                },
            },
        ];

        let detected = detect_interrupted_turns(&session);
        assert_eq!(detected, vec!["turn-a", "turn-b"]);
    }
}
