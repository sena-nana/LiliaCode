use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_storage::SqliteProductStore;
use mutsuki_agent_bundle::SessionStore;
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentError, AgentRole, AgentSessionGetRequest,
    AgentToolDescriptor, AgentToolExecuteRequest, AgentToolExecuteResult,
    ContextInjectionPlacement, ContextItemRef, ContextPriority, ContextProvenance,
    ContextProviderRequest, ContextProviderResult, ToolSideEffect, ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    AgentContextProviderCollectProtocol, ToolBuilder, orchestration_runner, result_event,
    runtime_failure, task_payload, unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, DomainEvent, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::HarnessError;

pub const MEMORY_CONTEXT_PLUGIN_ID: &str = "lilia.plugin.memory.context";
pub const MEMORY_CONTEXT_PROVIDER_ID: &str = "lilia.context.memory";
pub const MEMORY_TOOLS_PLUGIN_ID: &str = "lilia.plugin.memory";
pub const MEMORY_TOOLS_RUNNER_ID: &str = "lilia.plugin.memory.tools.runner";
pub const MEMORY_TOOL_PROTOCOL: &str = "lilia.memory.tool/execute@1";
pub const MEMORY_SAVE_TOOL_NAME: &str = "memory.save";
pub const MEMORY_SEARCH_TOOL_NAME: &str = "memory.search";
pub const MEMORY_DELETE_TOOL_NAME: &str = "memory.delete";
pub const MEMORY_UPDATE_TOOL_NAME: &str = "memory.update";

/// Optional structured extractor callback invoked on `(user_prompt, assistant_reply)` before
/// falling back to the built-in heuristic extractor.
pub type StructuredMemoryExtractor =
    Arc<dyn Fn(&str, &str) -> Result<Vec<ExtractedMemoryCandidate>, HarnessError> + Send + Sync>;

#[derive(Clone, Debug)]
pub struct MemoryToolProtocol;

impl SdkProtocol for MemoryToolProtocol {
    const PROTOCOL_ID: &'static str = MEMORY_TOOL_PROTOCOL;
}

impl ProtocolSpec for MemoryToolProtocol {}

const MAX_INJECTED_MEMORIES: usize = 8;
const MAX_AUTO_EXTRACTED_PER_TURN: usize = 3;
const MAX_MEMORY_CONTENT_CHARS: usize = 400;

const MEMORIES_SCHEMA: &str = r#"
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    #[default]
    Global,
    Project,
    /// Written as "task" before conversations and tasks were separate.
    #[serde(alias = "task")]
    Conversation,
}

impl MemoryScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Conversation => "conversation",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project" => Self::Project,
            "conversation" | "task" => Self::Conversation,
            _ => Self::Global,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySource {
    #[default]
    Manual,
    AutoExtracted,
}

impl MemorySource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AutoExtracted => "auto_extracted",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto_extracted" | "auto" => Self::AutoExtracted,
            _ => Self::Manual,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: String,
    pub scope: MemoryScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "task_id")]
    pub conversation_id: Option<String>,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub source: MemorySource,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_accessed_at: Option<u64>,
    #[serde(default)]
    pub hit_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveMemoryInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub scope: MemoryScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "task_id")]
    pub conversation_id: Option<String>,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source: MemorySource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedMemoryCandidate {
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
}

/// Durable memory CRUD, post-turn auto-extraction, and relevance ranking over `product.db`.
#[derive(Clone)]
pub struct MemoryService {
    product_store: Arc<SqliteProductStore>,
    structured_extractor: Arc<Mutex<Option<StructuredMemoryExtractor>>>,
}

impl MemoryService {
    pub fn new(product_store: Arc<SqliteProductStore>) -> Result<Self, HarnessError> {
        {
            let db = product_store.db();
            let guard = db.lock();
            guard
                .execute_batch(MEMORIES_SCHEMA)
                .map_err(|err| HarnessError::Persistence(err.to_string()))?;
            ensure_memory_columns(&guard)?;
            ensure_memory_fts_table(&guard)?;
        }
        Ok(Self {
            product_store,
            structured_extractor: Arc::new(Mutex::new(None)),
        })
    }

    pub fn has_structured_extractor(&self) -> bool {
        self.structured_extractor
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    pub fn set_structured_extractor(&self, extractor: Option<StructuredMemoryExtractor>) {
        if let Ok(mut guard) = self.structured_extractor.lock() {
            *guard = extractor;
        }
    }

    pub fn list_memories(
        &self,
        scope: Option<MemoryScope>,
        project_id: Option<&str>,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        let db = self.product_store.db();
        let guard = db.lock();
        let mut stmt = guard
            .prepare(
                "SELECT id, scope, project_id, conversation_id, title, content, tags_json, source,
                        created_at_ms, updated_at_ms, last_accessed_at, hit_count
                 FROM product_memories
                 ORDER BY updated_at_ms DESC, id ASC",
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let rows = stmt
            .query_map([], map_memory_row)
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            let record = row.map_err(|err| HarnessError::Persistence(err.to_string()))?;
            if let Some(expected_scope) = scope
                && record.scope != expected_scope
            {
                continue;
            }
            if let Some(pid) = project_id
                && record.project_id.as_deref() != Some(pid)
            {
                continue;
            }
            out.push(record);
        }
        Ok(out)
    }

    /// Strictly lists memories whose `project_id` equals `project_id` (excluding global and
    /// other-project memories).
    pub fn list_memories_for_project(
        &self,
        project_id: &str,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        let pid = project_id.trim();
        if pid.is_empty() {
            return Ok(Vec::new());
        }
        let db = self.product_store.db();
        let guard = db.lock();
        let mut stmt = guard
            .prepare(
                "SELECT id, scope, project_id, conversation_id, title, content, tags_json, source,
                        created_at_ms, updated_at_ms, last_accessed_at, hit_count
                 FROM product_memories
                 WHERE project_id = ?1
                 ORDER BY updated_at_ms DESC, id ASC",
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let rows = stmt
            .query_map(params![pid], map_memory_row)
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|err| HarnessError::Persistence(err.to_string()))?);
        }
        Ok(out)
    }

    pub fn get_memory(&self, id: &str) -> Result<Option<MemoryRecord>, HarnessError> {
        let target = id.trim();
        if target.is_empty() {
            return Ok(None);
        }
        let db = self.product_store.db();
        let guard = db.lock();
        guard
            .query_row(
                "SELECT id, scope, project_id, conversation_id, title, content, tags_json, source,
                        created_at_ms, updated_at_ms, last_accessed_at, hit_count
                 FROM product_memories WHERE id = ?1",
                params![target],
                map_memory_row,
            )
            .optional()
            .map_err(|err| HarnessError::Persistence(err.to_string()))
    }

    pub fn save_memory(&self, input: SaveMemoryInput) -> Result<MemoryRecord, HarnessError> {
        let title = input.title.trim().to_owned();
        let content = truncate_chars(input.content.trim(), MAX_MEMORY_CONTENT_CHARS);
        if title.is_empty() {
            return Err(HarnessError::Agent("memory title must not be empty".into()));
        }
        if content.is_empty() {
            return Err(HarnessError::Agent(
                "memory content must not be empty".into(),
            ));
        }

        let project_id = input
            .project_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let conversation_id = input
            .conversation_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let scope = input.scope;
        let (project_id, conversation_id) = match scope {
            MemoryScope::Global => (None, None),
            MemoryScope::Project => (project_id, None),
            MemoryScope::Conversation => (project_id, conversation_id),
        };
        let mut tags: Vec<String> = input
            .tags
            .into_iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        tags.sort();
        tags.dedup();
        let tags_json = serde_json::to_string(&tags)?;

        let now_ms = now_unix_ms();
        let explicit_id = input
            .id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let db = self.product_store.db();
        let guard = db.lock();

        // Reuse existing row on explicit ID, normalized title match, high similarity dedup,
        // or superseded contradiction within the same (scope, project_id, task_id) bucket.
        let existing: Option<(String, u64, Option<u64>, u64)> = if let Some(ref id) = explicit_id {
            guard
                .query_row(
                    "SELECT id, created_at_ms, last_accessed_at, hit_count FROM product_memories WHERE id = ?1",
                    params![id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)? as u64,
                            row.get::<_, Option<i64>>(2)?.map(|v| v.max(0) as u64),
                            row.get::<_, i64>(3)?.max(0) as u64,
                        ))
                    },
                )
                .optional()
                .map_err(|err| HarnessError::Persistence(err.to_string()))?
        } else {
            let exact = guard
                .query_row(
                    "SELECT id, created_at_ms, last_accessed_at, hit_count FROM product_memories
                     WHERE scope = ?1
                       AND COALESCE(project_id, '') = COALESCE(?2, '')
                       AND (scope != 'conversation' OR COALESCE(conversation_id, '') = COALESCE(?4, ''))
                       AND lower(title) = lower(?3)
                     LIMIT 1",
                    params![
                        scope.as_str(),
                        project_id.as_deref(),
                        title,
                        conversation_id.as_deref()
                    ],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)? as u64,
                            row.get::<_, Option<i64>>(2)?.map(|v| v.max(0) as u64),
                            row.get::<_, i64>(3)?.max(0) as u64,
                        ))
                    },
                )
                .optional()
                .map_err(|err| HarnessError::Persistence(err.to_string()))?;

            if exact.is_some() {
                exact
            } else {
                find_similar_or_conflicting_memory(
                    &guard,
                    scope,
                    project_id.as_deref(),
                    conversation_id.as_deref(),
                    &title,
                    &content,
                )?
            }
        };

        let (id, created_at_ms, last_accessed_at, hit_count) = match existing {
            Some((existing_id, created_at, accessed, hits)) => {
                (existing_id, created_at, accessed, hits)
            }
            None => (
                explicit_id.unwrap_or_else(|| format!("mem-{}", Uuid::new_v4())),
                now_ms,
                None,
                0,
            ),
        };

        guard
            .execute(
                "INSERT INTO product_memories
                   (id, scope, project_id, conversation_id, title, content, tags_json, source, created_at_ms, updated_at_ms, last_accessed_at, hit_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(id) DO UPDATE SET
                   scope = excluded.scope,
                   project_id = excluded.project_id,
                   conversation_id = excluded.conversation_id,
                   title = excluded.title,
                   content = excluded.content,
                   tags_json = excluded.tags_json,
                   source = excluded.source,
                   updated_at_ms = excluded.updated_at_ms",
                params![
                    id,
                    scope.as_str(),
                    project_id.as_deref(),
                    conversation_id.as_deref(),
                    title,
                    content,
                    tags_json,
                    input.source.as_str(),
                    created_at_ms as i64,
                    now_ms as i64,
                    last_accessed_at.map(|v| v as i64),
                    hit_count as i64,
                ],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        sync_memory_fts_row(&guard, &id, &title, &content, &tags_json);

        Ok(MemoryRecord {
            id,
            scope,
            project_id,
            conversation_id,
            title,
            content,
            tags,
            source: input.source,
            created_at_ms,
            updated_at_ms: now_ms,
            last_accessed_at,
            hit_count,
        })
    }

    /// Updates an existing memory record by `id`.
    pub fn update_memory(
        &self,
        id: &str,
        title: Option<String>,
        content: Option<String>,
        scope: Option<MemoryScope>,
        tags: Option<Vec<String>>,
    ) -> Result<MemoryRecord, HarnessError> {
        let existing = self
            .get_memory(id)?
            .ok_or_else(|| HarnessError::Agent(format!("memory `{}` not found", id.trim())))?;
        let next_scope = scope.unwrap_or(existing.scope);
        let (next_project_id, next_conversation_id) = match next_scope {
            MemoryScope::Global => (None, None),
            MemoryScope::Project => (existing.project_id, None),
            MemoryScope::Conversation => (existing.project_id, existing.conversation_id),
        };
        self.save_memory(SaveMemoryInput {
            id: Some(existing.id),
            scope: next_scope,
            project_id: next_project_id,
            conversation_id: next_conversation_id,
            title: title.unwrap_or(existing.title),
            content: content.unwrap_or(existing.content),
            tags: tags.unwrap_or(existing.tags),
            source: existing.source,
        })
    }

    pub fn delete_memory(&self, id: &str) -> Result<bool, HarnessError> {
        let target = id.trim();
        if target.is_empty() {
            return Ok(false);
        }
        let db = self.product_store.db();
        let guard = db.lock();
        let affected = guard
            .execute(
                "DELETE FROM product_memories WHERE id = ?1",
                params![target],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let _ = guard.execute(
            "DELETE FROM product_memories_fts WHERE id = ?1",
            params![target],
        );
        Ok(affected > 0)
    }

    /// Selects the highest-signal memories eligible for a turn (`Global` + matching `Project`),
    /// enforcing a minimum relevance cutoff when `query` has searchable tokens.
    pub fn search_relevant_memories(
        &self,
        project_id: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.search_relevant_memories_for_conversation(project_id, None, query, limit)
    }

    /// Selects the highest-signal memories eligible for a specific conversation (`Global` + matching
    /// `Project` + matching `Conversation`), ensuring `MemoryScope::Conversation` never leaks into others.
    pub fn search_relevant_memories_for_conversation(
        &self,
        project_id: Option<&str>,
        conversation_id: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.search_relevant_memories_with_min_score(
            project_id,
            conversation_id,
            query,
            limit,
            DEFAULT_MIN_MEMORY_RELEVANCE_SCORE,
        )
    }

    /// Selects memories scoped to `(project_id, task_id)` whose relevance score meets `min_score`
    /// whenever `query` yields non-empty search tokens.
    pub fn search_relevant_memories_with_min_score(
        &self,
        project_id: Option<&str>,
        conversation_id: Option<&str>,
        query: &str,
        limit: usize,
        min_score: i64,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        let limit = limit.max(1);
        let all = self.list_memories(None, None)?;
        let query_tokens = tokenize(query);
        let fts_scores = self.query_fts_bm25_scores(&query_tokens);
        let now_ms = now_unix_ms();

        let mut scored: Vec<(i64, u64, MemoryRecord)> = all
            .into_iter()
            .filter(|rec| match rec.scope {
                MemoryScope::Global => true,
                MemoryScope::Project => {
                    project_id.is_some_and(|pid| rec.project_id.as_deref() == Some(pid))
                }
                MemoryScope::Conversation => {
                    conversation_id.is_some_and(|tid| rec.conversation_id.as_deref() == Some(tid))
                        && (rec.project_id.is_none()
                            || project_id.is_some_and(|pid| rec.project_id.as_deref() == Some(pid)))
                }
            })
            .filter_map(|rec| {
                let mut relevance_score: i64 = match rec.scope {
                    MemoryScope::Conversation => 15,
                    MemoryScope::Project => 10,
                    MemoryScope::Global => 5,
                };
                if rec.source == MemorySource::Manual {
                    relevance_score += 10;
                }
                if !query_tokens.is_empty() {
                    let haystack = format!("{} {} {}", rec.title, rec.content, rec.tags.join(" "));
                    let mem_tokens = tokenize(&haystack);
                    let overlap = query_tokens.intersection(&mem_tokens).count() as i64;
                    let fts_bonus = fts_scores.get(&rec.id).copied().unwrap_or(0);
                    relevance_score += overlap * 25 + fts_bonus;
                    if relevance_score < min_score {
                        return None;
                    }
                }
                let recency_ref = rec.last_accessed_at.unwrap_or(rec.updated_at_ms);
                let age_ms = now_ms.saturating_sub(recency_ref);
                let recency_bonus = if age_ms <= 3_600_000 {
                    12
                } else if age_ms <= 86_400_000 {
                    8
                } else if age_ms <= 7 * 86_400_000 {
                    4
                } else {
                    0
                };
                let hit_bonus = (((rec.hit_count + 1) as f64).ln() * 6.0).round() as i64;
                let total_score = relevance_score + recency_bonus + hit_bonus;
                Some((total_score, rec.updated_at_ms, rec))
            })
            .collect();

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.id.cmp(&b.2.id))
        });

        let mut selected: Vec<MemoryRecord> =
            scored.into_iter().take(limit).map(|(_, _, r)| r).collect();
        self.record_memory_hits(&mut selected);
        Ok(selected)
    }

    fn query_fts_bm25_scores(
        &self,
        query_tokens: &BTreeSet<String>,
    ) -> std::collections::HashMap<String, i64> {
        let mut out = std::collections::HashMap::new();
        if query_tokens.is_empty() {
            return out;
        }
        let match_expr = query_tokens
            .iter()
            .take(12)
            .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        if match_expr.is_empty() {
            return out;
        }
        let db = self.product_store.db();
        let guard = db.lock();
        let Ok(mut stmt) = guard.prepare(
            "SELECT id, bm25(product_memories_fts, 2.0, 1.0, 1.5) AS rank
             FROM product_memories_fts
             WHERE product_memories_fts MATCH ?1
             LIMIT 64",
        ) else {
            return out;
        };
        let Ok(rows) = stmt.query_map(params![match_expr], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        }) else {
            return out;
        };
        for row in rows.flatten() {
            // SQLite bm25() returns negative scores where more-negative means stronger match.
            let boost = ((-row.1).clamp(0.0, 20.0) * 5.0).round() as i64 + 10;
            out.insert(row.0, boost);
        }
        out
    }

    fn record_memory_hits(&self, records: &mut [MemoryRecord]) {
        if records.is_empty() {
            return;
        }
        let accessed_ms = now_unix_ms();
        let db = self.product_store.db();
        let guard = db.lock();
        for rec in records.iter_mut() {
            let next_hits = rec.hit_count.saturating_add(1);
            if guard
                .execute(
                    "UPDATE product_memories SET last_accessed_at = ?1, hit_count = ?2 WHERE id = ?3",
                    params![accessed_ms as i64, next_hits as i64, rec.id],
                )
                .is_ok()
            {
                rec.last_accessed_at = Some(accessed_ms);
                rec.hit_count = next_hits;
            }
        }
    }

    /// Extracts durable user preferences/facts from a completed turn (using any registered
    /// structured extractor with heuristic fallback) and persists them.
    pub fn extract_and_persist_from_turn(
        &self,
        project_id: Option<&str>,
        conversation_id: Option<&str>,
        user_prompt: &str,
        assistant_reply: &str,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        let extractor = self
            .structured_extractor
            .lock()
            .ok()
            .and_then(|g| g.clone());
        let candidates = extract_memories_from_turn_with_extractor(
            user_prompt,
            assistant_reply,
            extractor.as_ref().map(|arc| {
                arc.as_ref()
                    as &dyn Fn(&str, &str) -> Result<Vec<ExtractedMemoryCandidate>, HarnessError>
            }),
        );
        let mut persisted = Vec::with_capacity(candidates.len());
        let scope = if project_id.is_some() {
            MemoryScope::Project
        } else {
            MemoryScope::Global
        };
        for candidate in candidates {
            let saved = self.save_memory(SaveMemoryInput {
                id: None,
                scope,
                project_id: project_id.map(str::to_owned),
                conversation_id: conversation_id.map(str::to_owned),
                title: candidate.title,
                content: candidate.content,
                tags: candidate.tags,
                source: MemorySource::AutoExtracted,
            })?;
            persisted.push(saved);
        }
        Ok(persisted)
    }
}

pub type StructuredMemoryExtractorFn<'a> =
    &'a dyn Fn(&str, &str) -> Result<Vec<ExtractedMemoryCandidate>, HarnessError>;

/// Runs an optional structured extractor first, falling back to heuristic
/// [`extract_memories_from_turn`] if absent, errored, or empty.
pub fn extract_memories_from_turn_with_extractor(
    user_prompt: &str,
    assistant_reply: &str,
    extractor: Option<StructuredMemoryExtractorFn<'_>>,
) -> Vec<ExtractedMemoryCandidate> {
    if let Some(cb) = extractor
        && let Ok(items) = cb(user_prompt, assistant_reply)
        && !items.is_empty()
    {
        return items
            .into_iter()
            .take(MAX_AUTO_EXTRACTED_PER_TURN)
            .collect();
    }
    extract_memories_from_turn(user_prompt, assistant_reply)
}

/// Deterministic post-turn extractor detecting durable preferences, conventions, decisions, and
/// explicit "remember" instructions across BOTH user and assistant turn text.
pub fn extract_memories_from_turn(
    user_prompt: &str,
    assistant_reply: &str,
) -> Vec<ExtractedMemoryCandidate> {
    let mut out = Vec::new();
    let mut seen_lower = BTreeSet::new();

    for (text, is_assistant) in [(user_prompt, false), (assistant_reply, true)] {
        for raw_sentence in split_candidate_sentences(text) {
            let trimmed = raw_sentence.trim();
            if trimmed.len() < 8 {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            let matched = if is_assistant {
                match_assistant_memory_directive(trimmed, &lower)
            } else {
                match_memory_directive(trimmed, &lower)
            };
            let Some((tag, content)) = matched else {
                continue;
            };
            let cleaned = content
                .trim()
                .trim_matches(|ch: char| matches!(ch, '"' | '\'' | ':' | '：' | '-' | '—' | ' '))
                .to_owned();
            if cleaned.len() < 6 {
                continue;
            }
            let key = cleaned.to_ascii_lowercase();
            if !seen_lower.insert(key) {
                continue;
            }
            let title = build_memory_title(&cleaned);
            out.push(ExtractedMemoryCandidate {
                title,
                content: truncate_chars(&cleaned, MAX_MEMORY_CONTENT_CHARS),
                tags: vec![tag.to_owned(), "auto".to_owned()],
            });
            if out.len() >= MAX_AUTO_EXTRACTED_PER_TURN {
                return out;
            }
        }
    }

    out
}

fn match_assistant_memory_directive<'a>(
    original: &'a str,
    lower: &str,
) -> Option<(&'static str, &'a str)> {
    const ASSISTANT_EN: &[(&str, &str)] = &[
        ("decision: ", "architecture"),
        ("architecture note: ", "architecture"),
        ("convention: ", "convention"),
        ("we decided to ", "architecture"),
        ("decided to use ", "architecture"),
        ("this project uses ", "architecture"),
        ("this repository uses ", "architecture"),
        ("the codebase uses ", "architecture"),
        ("remember: ", "preference"),
    ];
    for (prefix, tag) in ASSISTANT_EN {
        if let Some(pos) = lower.find(prefix) {
            let slice = if *prefix == "decision: "
                || *prefix == "architecture note: "
                || *prefix == "convention: "
                || *prefix == "remember: "
            {
                &original[pos + prefix.len()..]
            } else {
                &original[pos..]
            };
            return Some((tag, slice));
        }
    }

    const ASSISTANT_ZH: &[(&str, &str)] = &[
        ("已决定使用", "architecture"),
        ("架构决定：", "architecture"),
        ("项目架构采用", "architecture"),
        ("约定：", "convention"),
        ("约定:", "convention"),
        ("本项目使用", "architecture"),
    ];
    for (prefix, tag) in ASSISTANT_ZH {
        if let Some(pos) = original.find(prefix) {
            return Some((tag, &original[pos..]));
        }
    }
    None
}

fn match_memory_directive<'a>(original: &'a str, lower: &str) -> Option<(&'static str, &'a str)> {
    const EN_EXPLICIT: &[(&str, &str)] = &[
        ("remember that ", "preference"),
        ("please remember that ", "preference"),
        ("remember: ", "preference"),
        ("please remember: ", "preference"),
        ("remember ", "preference"),
        ("always use ", "convention"),
        ("we always use ", "convention"),
        ("never use ", "constraint"),
        ("do not use ", "constraint"),
        ("don't use ", "constraint"),
        ("i prefer ", "preference"),
        ("we prefer ", "preference"),
        ("our stack uses ", "architecture"),
        ("this project uses ", "architecture"),
        ("project uses ", "architecture"),
        ("keep in mind ", "preference"),
        ("my preference is ", "preference"),
        ("our convention is ", "convention"),
        ("make sure to always ", "convention"),
        ("always respond in ", "preference"),
        ("please reply in ", "preference"),
        ("always reply in ", "preference"),
    ];
    for (prefix, tag) in EN_EXPLICIT {
        if let Some(pos) = lower.find(prefix) {
            let slice = if *prefix == "remember that "
                || *prefix == "please remember that "
                || *prefix == "remember: "
                || *prefix == "please remember: "
                || *prefix == "remember "
                || *prefix == "keep in mind "
            {
                &original[pos + prefix.len()..]
            } else {
                &original[pos..]
            };
            return Some((tag, slice));
        }
    }

    const ZH_EXPLICIT: &[(&str, &str)] = &[
        ("请记住：", "preference"),
        ("请记住:", "preference"),
        ("请记住", "preference"),
        ("记住：", "preference"),
        ("记住:", "preference"),
        ("记住", "preference"),
        ("以后都", "convention"),
        ("默认使用", "convention"),
        ("习惯使用", "preference"),
        ("请使用", "convention"),
        ("请用", "preference"),
        ("必须使用", "convention"),
        ("偏好：", "preference"),
        ("偏好:", "preference"),
        ("约定：", "convention"),
        ("约定:", "convention"),
        ("本项目使用", "architecture"),
        ("不要使用", "constraint"),
        ("禁止使用", "constraint"),
    ];
    for (prefix, tag) in ZH_EXPLICIT {
        if let Some(pos) = original.find(prefix) {
            let slice = if prefix.contains("记住") {
                &original[pos + prefix.len()..]
            } else {
                &original[pos..]
            };
            return Some((tag, slice));
        }
    }

    None
}

fn split_candidate_sentences(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for line in text.lines() {
        for segment in line.split(['.', '!', ';', '。', '！', '；']) {
            let trimmed = segment.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
    }
    parts
}

fn build_memory_title(content: &str) -> String {
    let single_line: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&single_line, 64)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{truncated}…")
}

const DEFAULT_MIN_MEMORY_RELEVANCE_SCORE: i64 = 15;
const TOOL_SEARCH_MIN_RELEVANCE_SCORE: i64 = 25;

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF // Hiragana & Katakana
            | 0x3400..=0x4DBF // CJK Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
    )
}

fn tokenize(text: &str) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut BTreeSet<String>| {
        if buf.chars().count() >= 2 {
            out.insert(buf.to_ascii_lowercase());
        }
        buf.clear();
    };
    let flush_cjk = |buf: &mut Vec<char>, out: &mut BTreeSet<String>| {
        if buf.len() == 1 {
            out.insert(buf[0].to_string());
        } else {
            for win in buf.windows(2) {
                let mut gram = String::with_capacity(8);
                gram.push(win[0]);
                gram.push(win[1]);
                out.insert(gram);
            }
        }
        buf.clear();
    };

    for ch in text.chars() {
        if is_cjk_char(ch) {
            flush_ascii(&mut ascii_buf, &mut tokens);
            cjk_buf.push(ch);
        } else if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_buf, &mut tokens);
            ascii_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut tokens);
            flush_cjk(&mut cjk_buf, &mut tokens);
        }
    }
    flush_ascii(&mut ascii_buf, &mut tokens);
    flush_cjk(&mut cjk_buf, &mut tokens);
    tokens
}

fn map_memory_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let tags_raw: String = row.get(6)?;
    let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
    Ok(MemoryRecord {
        id: row.get(0)?,
        scope: MemoryScope::parse(&row.get::<_, String>(1)?),
        project_id: row.get(2)?,
        conversation_id: row.get(3)?,
        title: row.get(4)?,
        content: row.get(5)?,
        tags,
        source: MemorySource::parse(&row.get::<_, String>(7)?),
        created_at_ms: row.get::<_, i64>(8)?.max(0) as u64,
        updated_at_ms: row.get::<_, i64>(9)?.max(0) as u64,
        last_accessed_at: row.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u64),
        hit_count: row.get::<_, Option<i64>>(11)?.unwrap_or(0).max(0) as u64,
    })
}

fn ensure_memory_columns(conn: &rusqlite::Connection) -> Result<(), HarnessError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(product_memories)")
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|err| HarnessError::Persistence(err.to_string()))?
        .filter_map(Result::ok)
        .collect();
    if !cols.iter().any(|c| c == "last_accessed_at") {
        conn.execute(
            "ALTER TABLE product_memories ADD COLUMN last_accessed_at INTEGER",
            [],
        )
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;
    }
    if !cols.iter().any(|c| c == "hit_count") {
        conn.execute(
            "ALTER TABLE product_memories ADD COLUMN hit_count INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;
    }
    Ok(())
}

type ExistingMemoryMatch = Option<(String, u64, Option<u64>, u64)>;

fn find_similar_or_conflicting_memory(
    conn: &rusqlite::Connection,
    scope: MemoryScope,
    project_id: Option<&str>,
    conversation_id: Option<&str>,
    new_title: &str,
    new_content: &str,
) -> Result<ExistingMemoryMatch, HarnessError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, title, content, created_at_ms, last_accessed_at, hit_count
             FROM product_memories
             WHERE scope = ?1
               AND COALESCE(project_id, '') = COALESCE(?2, '')
               AND (scope != 'conversation' OR COALESCE(conversation_id, '') = COALESCE(?3, ''))
             ORDER BY updated_at_ms DESC",
        )
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;
    let rows = stmt
        .query_map(
            params![scope.as_str(), project_id, conversation_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)? as u64,
                    row.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
                    row.get::<_, i64>(5)?.max(0) as u64,
                ))
            },
        )
        .map_err(|err| HarnessError::Persistence(err.to_string()))?;

    let new_norm = normalize_memory_text(new_content);
    let new_tokens = strip_polarity_tokens(&tokenize(&format!("{new_title} {new_content}")));
    let new_neg = has_negative_polarity(new_content);
    let new_subject = extract_fact_subject_prefix(new_content);

    for row in rows {
        let (id, old_title, old_content, created_at, accessed, hits) =
            row.map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let old_norm = normalize_memory_text(&old_content);
        if !new_norm.is_empty()
            && !old_norm.is_empty()
            && (new_norm == old_norm
                || (new_norm.len() >= 16 && old_norm.contains(&new_norm))
                || (old_norm.len() >= 16 && new_norm.contains(&old_norm)))
        {
            return Ok(Some((id, created_at, accessed, hits)));
        }

        let old_tokens = strip_polarity_tokens(&tokenize(&format!("{old_title} {old_content}")));
        let overlap = new_tokens.intersection(&old_tokens).count();
        let union = new_tokens.union(&old_tokens).count();

        // High normalized similarity deduplication (Jaccard >= 0.70 with >= 3 shared tokens)
        if union > 0 && overlap >= 3 && (overlap * 100 / union) >= 70 {
            return Ok(Some((id, created_at, accessed, hits)));
        }

        // Contradiction replacement: opposing polarity on the same topic or updated same-subject fact
        let old_neg = has_negative_polarity(&old_content);
        if new_neg != old_neg && overlap >= 2 {
            return Ok(Some((id, created_at, accessed, hits)));
        }
        if let (Some(ns), Some(os)) = (new_subject, extract_fact_subject_prefix(&old_content))
            && ns == os
        {
            return Ok(Some((id, created_at, accessed, hits)));
        }
        let lower_new = new_content.to_ascii_lowercase();
        if (lower_new.contains("instead of ") || lower_new.contains("rather than ")) && overlap >= 2
        {
            return Ok(Some((id, created_at, accessed, hits)));
        }
    }
    Ok(None)
}

fn normalize_memory_text(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || is_cjk_char(c) {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn has_negative_polarity(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "never use",
        "do not use",
        "don't use",
        "avoid using",
        "stop using",
        "no longer use",
        "不要使用",
        "禁止使用",
        "不再使用",
    ]
    .iter()
    .any(|pat| lower.contains(pat) || text.contains(pat))
}

fn strip_polarity_tokens(tokens: &BTreeSet<String>) -> BTreeSet<String> {
    const STOP: &[&str] = &[
        // Polarity / directive / English stop words
        "always",
        "never",
        "use",
        "using",
        "used",
        "uses",
        "do",
        "does",
        "did",
        "not",
        "don",
        "dont",
        "prefer",
        "remember",
        "that",
        "this",
        "these",
        "those",
        "the",
        "our",
        "we",
        "you",
        "your",
        "they",
        "their",
        "should",
        "must",
        "can",
        "could",
        "will",
        "would",
        "shall",
        "may",
        "might",
        "instead",
        "rather",
        "than",
        "project",
        "please",
        "of",
        "for",
        "in",
        "to",
        "is",
        "are",
        "was",
        "were",
        "be",
        "been",
        "being",
        "on",
        "with",
        "by",
        "as",
        "at",
        "from",
        "into",
        "about",
        "an",
        "and",
        "or",
        "if",
        "so",
        "it",
        "its",
        "has",
        "have",
        "had",
        "all",
        "any",
        "when",
        "what",
        "which",
        "who",
        "how",
        "make",
        "sure",
        "keep",
        "mind",
        "note",
        "stack",
        "repo",
        "repository",
        "codebase",
        "app",
        "default",
        "mode",
        "avoid",
        "stop",
        "longer",
        // Chinese stop words (single chars and 2-char bigrams)
        "的",
        "了",
        "和",
        "与",
        "在",
        "是",
        "为",
        "对",
        "把",
        "将",
        "都",
        "请",
        "要",
        "用",
        "使用",
        "不要",
        "禁止",
        "不再",
        "记住",
        "请记",
        "我们",
        "以后",
        "默认",
        "习惯",
        "必须",
        "项目",
        "本项",
        "目使",
        "偏好",
        "约定",
        "决定",
    ];
    tokens
        .iter()
        .filter(|t| !STOP.contains(&t.as_str()))
        .cloned()
        .collect()
}

fn extract_fact_subject_prefix(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    for (pat, key) in [
        ("always respond in ", "reply_language"),
        ("always reply in ", "reply_language"),
        ("please reply in ", "reply_language"),
        ("database is ", "database"),
        ("default package manager is ", "package_manager"),
    ] {
        if lower.contains(pat) {
            return Some(key);
        }
    }
    None
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Returns the Mutsuki tool descriptors exposed for agent-driven memory management.
pub fn memory_tool_descriptors() -> Vec<AgentToolDescriptor> {
    let mut save = ToolBuilder::for_protocol::<MemoryToolProtocol>(
        MEMORY_SAVE_TOOL_NAME,
        "Save a durable cross-session memory (user preference, architectural decision, or verified repo convention); never store secrets or transient single-turn scratch notes.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["title", "content"],
        "properties": {
            "title": { "type": "string", "description": "Short descriptive title for the memory." },
            "content": { "type": "string", "description": "Concise durable fact, preference, or convention to remember." },
            "scope": { "type": "string", "enum": ["global", "project", "conversation"] },
            "tags": { "type": "array", "items": { "type": "string" } }
        },
        "additionalProperties": false
    }))
    .side_effect(ToolSideEffect::None)
    .requires_approval(false)
    .build();
    save.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;

    let mut search = ToolBuilder::for_protocol::<MemoryToolProtocol>(
        MEMORY_SEARCH_TOOL_NAME,
        "Search saved durable global and project memories relevant to the current task before assuming prior decisions.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["query"],
        "properties": {
            "query": { "type": "string", "description": "Keywords or topic to search in saved memories." },
            "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
        },
        "additionalProperties": false
    }))
    .side_effect(ToolSideEffect::None)
    .requires_approval(false)
    .build();
    search.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;

    let mut delete = ToolBuilder::for_protocol::<MemoryToolProtocol>(
        MEMORY_DELETE_TOOL_NAME,
        "Delete an obsolete, incorrect, or superseded durable memory by `id`.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["id"],
        "properties": {
            "id": { "type": "string", "description": "Memory ID to delete." }
        },
        "additionalProperties": false
    }))
    .side_effect(ToolSideEffect::None)
    .requires_approval(false)
    .build();
    delete.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;

    let mut update = ToolBuilder::for_protocol::<MemoryToolProtocol>(
        MEMORY_UPDATE_TOOL_NAME,
        "Update an existing durable memory in place when a convention, preference, or fact evolves (prefer updating over duplicating).",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["id"],
        "properties": {
            "id": { "type": "string", "description": "Existing memory ID to update." },
            "title": { "type": "string" },
            "content": { "type": "string" },
            "scope": { "type": "string", "enum": ["global", "project", "conversation"] },
            "tags": { "type": "array", "items": { "type": "string" } }
        },
        "additionalProperties": false
    }))
    .side_effect(ToolSideEffect::None)
    .requires_approval(false)
    .build();
    update.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;

    vec![save, search, delete, update]
}

/// Builds the Mutsuki tools plugin exposing `memory.save` and `memory.search`.
pub fn memory_tools_plugin(
    service: Arc<MemoryService>,
    product_store: Arc<SqliteProductStore>,
) -> PluginBuilder {
    PluginBuilder::new(MEMORY_TOOLS_PLUGIN_ID)
        .protocol::<MemoryToolProtocol>()
        .runner(Box::new(MemoryToolsRunner::new(service, product_store)))
}

struct MemoryToolsRunner {
    descriptor: RunnerDescriptor,
    service: Arc<MemoryService>,
    product_store: Arc<SqliteProductStore>,
}

impl MemoryToolsRunner {
    fn new(service: Arc<MemoryService>, product_store: Arc<SqliteProductStore>) -> Self {
        let descriptor = orchestration_runner(MEMORY_TOOLS_RUNNER_ID, MEMORY_TOOLS_PLUGIN_ID)
            .accepts::<MemoryToolProtocol>()
            .build();
        Self {
            descriptor,
            service,
            product_store,
        }
    }

    fn resolve_session_scope(&self, session_id: Option<&str>) -> (Option<String>, Option<String>) {
        let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return (None, None);
        };
        let Ok(Some(conversation_id)) = self.product_store.find_conversation_by_session(sid) else {
            return (None, None);
        };
        let project_id = self
            .product_store
            .get_conversation(&conversation_id)
            .ok()
            .map(|conversation| conversation.project_id.as_str().to_owned());
        (project_id, Some(conversation_id.as_str().to_owned()))
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != MEMORY_TOOL_PROTOCOL {
            return Err(unsupported_protocol(MEMORY_TOOLS_PLUGIN_ID, task));
        }
        let req: AgentToolExecuteRequest = task_payload(MEMORY_TOOLS_PLUGIN_ID, task)?;
        let (project_id, conversation_id) = self.resolve_session_scope(req.session_id.as_deref());
        let outcome = match req.name.as_str() {
            MEMORY_SAVE_TOOL_NAME => {
                let title = req
                    .input
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let content = req
                    .input
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let scope = req
                    .input
                    .get("scope")
                    .and_then(Value::as_str)
                    .map(MemoryScope::parse)
                    .unwrap_or_else(|| {
                        if project_id.is_some() {
                            MemoryScope::Project
                        } else {
                            MemoryScope::Global
                        }
                    });
                let tags = req
                    .input
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                self.service
                    .save_memory(SaveMemoryInput {
                        id: None,
                        scope,
                        project_id,
                        conversation_id,
                        title,
                        content,
                        tags,
                        source: MemorySource::Manual,
                    })
                    .map(|saved| json!({ "saved": saved }))
            }
            MEMORY_SEARCH_TOOL_NAME => {
                let query = req.input.get("query").and_then(Value::as_str).unwrap_or("");
                let limit = req
                    .input
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map_or(MAX_INJECTED_MEMORIES, |n| (n as usize).clamp(1, 20));
                self.service
                    .search_relevant_memories_with_min_score(
                        project_id.as_deref(),
                        conversation_id.as_deref(),
                        query,
                        limit,
                        TOOL_SEARCH_MIN_RELEVANCE_SCORE,
                    )
                    .map(|memories| json!({ "memories": memories, "count": memories.len() }))
            }
            MEMORY_DELETE_TOOL_NAME => (|| -> Result<Value, HarnessError> {
                match req
                    .input
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                {
                    Some(id) => match self.service.get_memory(&id)? {
                        Some(existing) => {
                            authorize_memory_mutation(
                                &existing,
                                project_id.as_deref(),
                                conversation_id.as_deref(),
                            )?;
                            self.service
                                .delete_memory(&id)
                                .map(|deleted| json!({ "deleted": deleted, "id": id }))
                        }
                        None => Ok(json!({ "deleted": false, "id": id })),
                    },
                    None => Err(HarnessError::Agent("memory.delete requires `id`".into())),
                }
            })(),
            MEMORY_UPDATE_TOOL_NAME => (|| -> Result<Value, HarnessError> {
                match req
                    .input
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                {
                    Some(id) => {
                        let existing = self.service.get_memory(&id)?.ok_or_else(|| {
                            HarnessError::Agent(format!("memory `{id}` not found"))
                        })?;
                        authorize_memory_mutation(
                            &existing,
                            project_id.as_deref(),
                            conversation_id.as_deref(),
                        )?;
                        let title = req
                            .input
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let content = req
                            .input
                            .get("content")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let scope = req
                            .input
                            .get("scope")
                            .and_then(Value::as_str)
                            .map(MemoryScope::parse);
                        let tags = req.input.get("tags").and_then(Value::as_array).map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        });
                        self.service
                            .update_memory(&id, title, content, scope, tags)
                            .map(|updated| json!({ "updated": updated }))
                    }
                    None => Err(HarnessError::Agent("memory.update requires `id`".into())),
                }
            })(),
            other => Err(HarnessError::Agent(format!(
                "unsupported memory tool `{other}`"
            ))),
        };

        let exec_result = match outcome {
            Ok(output) => AgentToolExecuteResult {
                call_id: req.call_id,
                name: req.name,
                output: Some(output),
                output_ref: None,
                error: None,
                approved: true,
            },
            Err(err) => AgentToolExecuteResult {
                call_id: req.call_id,
                name: req.name,
                output: None,
                output_ref: None,
                error: Some(AgentError::new("memory.tool_failed", err.to_string())),
                approved: true,
            },
        };
        result_event(
            task.task_id.clone(),
            "lilia.memory.tool.executed",
            exec_result,
        )
    }
}

fn authorize_memory_mutation(
    record: &MemoryRecord,
    caller_project_id: Option<&str>,
    caller_conversation_id: Option<&str>,
) -> Result<(), HarnessError> {
    match record.scope {
        MemoryScope::Global => Ok(()),
        MemoryScope::Project => {
            if caller_project_id.is_some() && record.project_id.as_deref() == caller_project_id {
                Ok(())
            } else {
                Err(HarnessError::Agent(format!(
                    "memory `{}` is not owned by the caller's project scope",
                    record.id
                )))
            }
        }
        MemoryScope::Conversation => {
            let conversation_ok = caller_conversation_id.is_some()
                && record.conversation_id.as_deref() == caller_conversation_id;
            let project_ok = record.project_id.is_none()
                || (caller_project_id.is_some()
                    && record.project_id.as_deref() == caller_project_id);
            if conversation_ok && project_ok {
                Ok(())
            } else {
                Err(HarnessError::Agent(format!(
                    "memory `{}` is not owned by the caller's task scope",
                    record.id
                )))
            }
        }
    }
}

impl Runner for MemoryToolsRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

/// Builds the Mutsuki context provider plugin `lilia.context.memory`.
pub fn memory_context_plugin(
    service: Arc<MemoryService>,
    product_store: Arc<SqliteProductStore>,
) -> PluginBuilder {
    PluginBuilder::new(MEMORY_CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(MemoryContextRunner::new(service, product_store)))
}

/// Builds the Mutsuki context provider plugin `lilia.context.memory` wired to live turn prompts
/// and durable [`SessionStore`] so relevance ranking always receives the active user query.
pub fn memory_context_plugin_with_queries(
    service: Arc<MemoryService>,
    product_store: Arc<SqliteProductStore>,
    sessions: SessionStore,
    active_turn_prompts: Arc<Mutex<BTreeMap<String, String>>>,
) -> PluginBuilder {
    PluginBuilder::new(MEMORY_CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(
            MemoryContextRunner::new(service, product_store)
                .with_session_store(sessions)
                .with_active_turn_prompts(active_turn_prompts),
        ))
}

pub struct MemoryContextRunner {
    descriptor: RunnerDescriptor,
    service: Arc<MemoryService>,
    product_store: Arc<SqliteProductStore>,
    sessions: Option<SessionStore>,
    active_turn_prompts: Option<Arc<Mutex<BTreeMap<String, String>>>>,
}

impl MemoryContextRunner {
    pub fn new(service: Arc<MemoryService>, product_store: Arc<SqliteProductStore>) -> Self {
        let descriptor = orchestration_runner(MEMORY_CONTEXT_PROVIDER_ID, MEMORY_CONTEXT_PLUGIN_ID)
            .accepts::<AgentContextProviderCollectProtocol>()
            .build();
        Self {
            descriptor,
            service,
            product_store,
            sessions: None,
            active_turn_prompts: None,
        }
    }

    pub fn with_session_store(mut self, sessions: SessionStore) -> Self {
        self.sessions = Some(sessions);
        self
    }

    pub fn with_active_turn_prompts(
        mut self,
        active_turn_prompts: Arc<Mutex<BTreeMap<String, String>>>,
    ) -> Self {
        self.active_turn_prompts = Some(active_turn_prompts);
        self
    }

    fn resolve_scope_for_session(&self, session_id: &str) -> (Option<String>, Option<String>) {
        let Some(conversation_id) = self
            .product_store
            .find_conversation_by_session(session_id)
            .ok()
            .flatten()
        else {
            return (None, None);
        };
        let project_id = self
            .product_store
            .get_conversation(&conversation_id)
            .ok()
            .map(|conversation| conversation.project_id.as_str().to_owned());
        (project_id, Some(conversation_id.as_str().to_owned()))
    }

    fn resolve_query(&self, request: &ContextProviderRequest) -> String {
        if let Some(native_query) = request
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return native_query.to_owned();
        }
        if let Some(explicit) = request
            .input
            .get("query")
            .or_else(|| request.input.get("prompt"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return explicit.to_owned();
        }
        if let Some(prompts) = &self.active_turn_prompts
            && let Ok(guard) = prompts.lock()
            && let Some(active) = guard
                .get(&request.session_id)
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return active.to_owned();
        }
        if let Some(sessions) = &self.sessions
            && let Ok(session) = sessions.get(AgentSessionGetRequest {
                session_id: request.session_id.clone(),
            })
            && let Some(latest_user) = session
                .messages
                .iter()
                .rev()
                .find(|msg| msg.role == AgentRole::User && !msg.content.trim().is_empty())
        {
            return latest_user.content.trim().to_owned();
        }
        String::new()
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL {
            return Err(unsupported_protocol(MEMORY_CONTEXT_PLUGIN_ID, task));
        }
        let request: ContextProviderRequest = task_payload(MEMORY_CONTEXT_PLUGIN_ID, task)?;
        if request.provider_id != MEMORY_CONTEXT_PROVIDER_ID {
            return Err(runtime_failure(
                MEMORY_CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(format!(
                    "context provider `{MEMORY_CONTEXT_PROVIDER_ID}` cannot serve `{}`",
                    request.provider_id
                )),
            ));
        }

        let (project_id, conversation_id) = self.resolve_scope_for_session(&request.session_id);
        let query = self.resolve_query(&request);
        let source_version = request
            .input
            .get("source_version")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("1");

        let memories = self
            .service
            .search_relevant_memories_for_conversation(
                project_id.as_deref(),
                conversation_id.as_deref(),
                &query,
                MAX_INJECTED_MEMORIES,
            )
            .map_err(|err| {
                runtime_failure(
                    MEMORY_CONTEXT_PLUGIN_ID,
                    &task.task_id,
                    AgentError::new("memory.query_failed", err.to_string()),
                )
            })?;

        let mut items = Vec::with_capacity(memories.len());
        let summary = if memories.is_empty() {
            "Saved memories: none.".to_owned()
        } else {
            let mut lines = vec!["Relevant saved memories:".to_owned()];
            for mem in &memories {
                let line = format!("- [{}] {}: {}", mem.scope.as_str(), mem.title, mem.content);
                let est_bytes = line.len() as u64;
                let est_tokens = est_bytes.div_ceil(4).max(1);
                items.push(ContextItemRef {
                    item_id: format!("memory:{}", mem.id),
                    category: "memory".to_owned(),
                    provenance: ContextProvenance::new(
                        MEMORY_CONTEXT_PROVIDER_ID,
                        "memory",
                        mem.id.clone(),
                        source_version,
                    ),
                    summary: line.clone(),
                    details: None,
                    estimated_tokens: est_tokens,
                    estimated_bytes: est_bytes,
                    priority: ContextPriority::Normal,
                    required: false,
                    placement: ContextInjectionPlacement::Trailing,
                });
                lines.push(line);
            }
            lines.join("\n")
        };

        let estimated_bytes = summary.len() as u64;
        let estimated_tokens = estimated_bytes.div_ceil(4).max(1);
        let required = request
            .input
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let output = ContextProviderResult {
            provider_id: request.provider_id,
            summary,
            details: None,
            estimated_tokens,
            estimated_bytes,
            priority: 5,
            required,
            placement: ContextInjectionPlacement::Trailing,
        };
        let output_value = serde_json::to_value(&output).map_err(|err| {
            runtime_failure(
                MEMORY_CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(err.to_string()),
            )
        })?;
        let items_value = serde_json::json!({
            "provider_id": MEMORY_CONTEXT_PROVIDER_ID,
            "items": items,
        });

        let mut result = RunnerResult::completed(task.task_id.clone());
        result.output = Some(output_value.clone());
        result.events.push(DomainEvent {
            event_id: format!("{}:items", task.task_id),
            kind: "lilia.context.memory.items".into(),
            payload: items_value,
        });
        result.events.push(DomainEvent {
            event_id: format!("{}:result", task.task_id),
            kind: "lilia.context.memory.collected".into(),
            payload: output_value,
        });
        Ok(result)
    }
}

impl Runner for MemoryContextRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

fn ensure_memory_fts_table(conn: &rusqlite::Connection) -> Result<(), HarnessError> {
    if conn
        .execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS product_memories_fts
             USING fts5(id UNINDEXED, title, content, tags, tokenize='unicode61');
             INSERT INTO product_memories_fts(id, title, content, tags)
             SELECT id, title, content, tags_json
             FROM product_memories
             WHERE id NOT IN (SELECT id FROM product_memories_fts);",
        )
        .is_err()
    {
        // Tolerate SQLite builds without FTS5; search_relevant_memories falls back to token scoring.
    }
    Ok(())
}

fn sync_memory_fts_row(
    conn: &rusqlite::Connection,
    id: &str,
    title: &str,
    content: &str,
    tags_json: &str,
) {
    let _ = conn.execute(
        "DELETE FROM product_memories_fts WHERE id = ?1",
        params![id],
    );
    let _ = conn.execute(
        "INSERT INTO product_memories_fts (id, title, content, tags) VALUES (?1, ?2, ?3, ?4)",
        params![id, title, content, tags_json],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use lilia_storage::ProductRepository;

    #[test]
    fn memory_service_crud_relevance_and_auto_extraction_work() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = MemoryService::new(store).expect("init memory service");

        let m1 = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Global,
                project_id: None,
                conversation_id: None,
                title: "Rust toolchain".into(),
                content: "Always run cargo clippy with -D warnings".into(),
                tags: vec!["rust".into(), "lint".into()],
                source: MemorySource::Manual,
            })
            .expect("save m1");
        let m2 = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-alpha".into()),
                conversation_id: None,
                title: "Database engine".into(),
                content: "This project uses SQLite in WAL mode".into(),
                tags: vec!["sqlite".into()],
                source: MemorySource::Manual,
            })
            .expect("save m2");

        assert_eq!(svc.list_memories(None, None).expect("list").len(), 2);
        let ranked = svc
            .search_relevant_memories(Some("proj-alpha"), "sqlite wal database", 5)
            .expect("search");
        assert_eq!(ranked[0].id, m2.id);

        // Project B sees global memory but NOT Project A's memory.
        let proj_b = svc
            .search_relevant_memories(Some("proj-beta"), "sqlite", 5)
            .expect("search b");
        assert_eq!(proj_b.len(), 1);
        assert_eq!(proj_b[0].id, m1.id);

        // Post-turn extraction captures explicit preference/convention directives.
        let extracted = svc
            .extract_and_persist_from_turn(
                Some("proj-alpha"),
                Some("task-1"),
                "Remember that we use NanaUI retained trees. Always use cargo xtask verify.",
                "Understood, I will follow those rules.",
            )
            .expect("extract");
        assert_eq!(extracted.len(), 2);
        assert!(
            extracted
                .iter()
                .any(|m| m.content.contains("NanaUI retained trees"))
        );

        // Re-extracting the same turn is idempotent (no duplicate rows).
        let before = svc.list_memories(None, None).expect("list before").len();
        let _ = svc
            .extract_and_persist_from_turn(
                Some("proj-alpha"),
                Some("task-1"),
                "Remember that we use NanaUI retained trees.",
                "Noted.",
            )
            .expect("re-extract");
        assert_eq!(
            svc.list_memories(None, None).expect("list after").len(),
            before
        );

        assert!(svc.delete_memory(&m1.id).expect("delete"));
        assert!(!svc.delete_memory(&m1.id).expect("delete again"));
        assert!(svc.get_memory(&m1.id).expect("get deleted").is_none());
    }

    #[test]
    fn memory_context_runner_prefers_native_request_query_and_emits_trailing_placement() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = Arc::new(MemoryService::new(Arc::clone(&store)).expect("init memory service"));
        svc.save_memory(SaveMemoryInput {
            id: None,
            scope: MemoryScope::Global,
            project_id: None,
            conversation_id: None,
            title: "WGPU renderer".into(),
            content: "NanaUI renders retained trees using WGPU shaders".into(),
            tags: vec!["wgpu".into(), "nanaui".into()],
            source: MemorySource::Manual,
        })
        .expect("save wgpu memory");
        svc.save_memory(SaveMemoryInput {
            id: None,
            scope: MemoryScope::Global,
            project_id: None,
            conversation_id: None,
            title: "SQLite config".into(),
            content: "Enable WAL mode for SQLite product storage".into(),
            tags: vec!["sqlite".into(), "wal".into()],
            source: MemorySource::Manual,
        })
        .expect("save sqlite memory");

        let active_prompts = Arc::new(Mutex::new(BTreeMap::from([(
            "sess-1".to_owned(),
            "sqlite wal storage".to_owned(),
        )])));
        let runner = MemoryContextRunner::new(svc, store).with_active_turn_prompts(active_prompts);

        let request = ContextProviderRequest {
            session_id: "sess-1".into(),
            turn_id: "turn-1".into(),
            provider_id: MEMORY_CONTEXT_PROVIDER_ID.into(),
            input: json!({ "query": "sqlite wal" }),
            query: Some("nanaui wgpu shaders".into()),
        };
        assert_eq!(runner.resolve_query(&request), "nanaui wgpu shaders");

        let task = Task::new(
            "mem-task-1",
            AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
            serde_json::to_value(&request).expect("encode request"),
        );
        let result = runner.run_task(&task).expect("run memory context task");
        let output: ContextProviderResult =
            serde_json::from_value(result.output.expect("provider output")).expect("decode result");
        assert_eq!(output.placement, ContextInjectionPlacement::Trailing);
        let wgpu_pos = output.summary.find("WGPU renderer").expect("wgpu memory");
        let sqlite_pos = output.summary.find("SQLite config").expect("sqlite memory");
        assert!(
            wgpu_pos < sqlite_pos,
            "native request.query must rank WGPU memory first: {}",
            output.summary
        );

        let items_event = result
            .events
            .iter()
            .find(|ev| ev.kind == "lilia.context.memory.items")
            .expect("items event");
        let items: Vec<ContextItemRef> =
            serde_json::from_value(items_event.payload["items"].clone()).expect("decode items");
        assert!(!items.is_empty());
        assert!(
            items
                .iter()
                .all(|item| item.placement == ContextInjectionPlacement::Trailing)
        );
    }

    #[test]
    fn cjk_tokenizer_conversation_scoping_and_relevance_cutoff_work() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = MemoryService::new(store).expect("init memory service");

        let zh = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-zh".into()),
                conversation_id: None,
                title: "中文风格".into(),
                content: "请使用中文编写所有架构文档".into(),
                tags: vec!["语言".into()],
                source: MemorySource::AutoExtracted,
            })
            .expect("save zh");
        let irrelevant_auto = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-zh".into()),
                conversation_id: None,
                title: "Unrelated setting".into(),
                content: "PostgreSQL vacuum tuning notes".into(),
                tags: vec!["postgres".into()],
                source: MemorySource::AutoExtracted,
            })
            .expect("save unrelated");
        let conversation1_mem = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Conversation,
                project_id: Some("proj-zh".into()),
                conversation_id: Some("task-a".into()),
                title: "Task A secret".into(),
                content: "Architecture token for task A only".into(),
                tags: Vec::new(),
                source: MemorySource::Manual,
            })
            .expect("save task1");

        // CJK bigram query matches zh memory, filters out irrelevant auto memory, and blocks task-a leakage to task-b.
        let results_b = svc
            .search_relevant_memories_for_conversation(
                Some("proj-zh"),
                Some("task-b"),
                "架构文档",
                10,
            )
            .expect("search task-b");
        assert!(results_b.iter().any(|m| m.id == zh.id));
        assert!(!results_b.iter().any(|m| m.id == irrelevant_auto.id));
        assert!(!results_b.iter().any(|m| m.id == conversation1_mem.id));

        let results_a = svc
            .search_relevant_memories_for_conversation(
                Some("proj-zh"),
                Some("task-a"),
                "architecture token",
                10,
            )
            .expect("search task-a");
        assert!(results_a.iter().any(|m| m.id == conversation1_mem.id));
    }

    #[test]
    fn memory_dedup_contradiction_hit_tracking_dual_extraction_project_filter_and_tools_work() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = Arc::new(MemoryService::new(Arc::clone(&store)).expect("init memory service"));

        // 1. Dual user + assistant extraction & structured extractor fallback
        let dual = extract_memories_from_turn(
            "Remember that we prefer bun over npm.",
            "Decision: Use SQLite WAL mode for local state.",
        );
        assert_eq!(dual.len(), 2);
        assert!(dual.iter().any(|c| c.content.contains("bun over npm")));
        assert!(dual.iter().any(|c| c.content.contains("SQLite WAL mode")));

        let custom = extract_memories_from_turn_with_extractor(
            "ignored",
            "ignored",
            Some(&|_u, _a| {
                Ok(vec![ExtractedMemoryCandidate {
                    title: "Structured".into(),
                    content: "Structured fact".into(),
                    tags: vec!["structured".into()],
                }])
            }),
        );
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].title, "Structured");

        // 2. Similarity dedup & contradiction replacement
        let first = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-1".into()),
                conversation_id: None,
                title: "Package Manager".into(),
                content: "Always use npm for frontend workspace builds".into(),
                tags: vec!["node".into()],
                source: MemorySource::AutoExtracted,
            })
            .expect("save first");
        // Near-duplicate rephrasing merges into the same row
        let deduped = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-1".into()),
                conversation_id: None,
                title: "Build Tooling".into(),
                content: "Always use npm for frontend workspace builds!".into(),
                tags: vec!["node".into()],
                source: MemorySource::AutoExtracted,
            })
            .expect("save deduped");
        assert_eq!(deduped.id, first.id);
        assert_eq!(svc.list_memories_for_project("proj-1").unwrap().len(), 1);

        // Contradiction ("never use npm") supersedes the conflicting positive rule
        let superseded = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-1".into()),
                conversation_id: None,
                title: "Package Manager Constraint".into(),
                content: "Never use npm for frontend workspace builds".into(),
                tags: vec!["constraint".into()],
                source: MemorySource::Manual,
            })
            .expect("save contradiction");
        assert_eq!(superseded.id, first.id);
        let proj1_list = svc.list_memories_for_project("proj-1").unwrap();
        assert_eq!(proj1_list.len(), 1);
        assert!(proj1_list[0].content.contains("Never use npm"));

        // Global memory does not leak into list_memories_for_project
        svc.save_memory(SaveMemoryInput {
            id: None,
            scope: MemoryScope::Global,
            project_id: None,
            conversation_id: None,
            title: "Global note".into(),
            content: "Global preference".into(),
            tags: vec![],
            source: MemorySource::Manual,
        })
        .unwrap();
        assert_eq!(svc.list_memories_for_project("proj-1").unwrap().len(), 1);

        // 3. last_accessed_at & hit_count increment on retrieval
        let hits = svc
            .search_relevant_memories(Some("proj-1"), "frontend workspace builds", 5)
            .expect("search");
        assert_eq!(hits[0].id, first.id);
        assert_eq!(hits[0].hit_count, 1);
        assert!(hits[0].last_accessed_at.is_some());

        // 4. memory.update and memory.delete agent tools enforce project/conversation ownership
        use lilia_contracts::{
            AgentSessionBinding, AgentSessionRef, BindingId, ConversationId, ProductConversation,
            ProductRevision, Project, ProjectId,
        };
        let p1 = ProjectId::new("proj-1").unwrap();
        let p2 = ProjectId::new("proj-2").unwrap();
        store
            .create_project(Project::new(p1.clone(), "P1").unwrap())
            .unwrap();
        store
            .create_project(Project::new(p2.clone(), "P2").unwrap())
            .unwrap();
        let t1 = ConversationId::new("task-1").unwrap();
        let t2 = ConversationId::new("task-2").unwrap();
        store
            .create_conversation(ProductConversation::new(t1.clone(), p1.clone(), "T1").unwrap())
            .unwrap();
        store
            .create_conversation(ProductConversation::new(t2.clone(), p2.clone(), "T2").unwrap())
            .unwrap();
        store
            .record_binding(AgentSessionBinding {
                binding_id: BindingId::new("b-1").unwrap(),
                conversation_id: t1.clone(),
                agent_session: AgentSessionRef::new("sess-proj-1").unwrap(),
                profile_id: None,
                revision: ProductRevision::INITIAL,
            })
            .unwrap();
        store
            .record_binding(AgentSessionBinding {
                binding_id: BindingId::new("b-2").unwrap(),
                conversation_id: t2.clone(),
                agent_session: AgentSessionRef::new("sess-proj-2").unwrap(),
                profile_id: None,
                revision: ProductRevision::INITIAL,
            })
            .unwrap();

        let runner = MemoryToolsRunner::new(Arc::clone(&svc), Arc::clone(&store));

        // Cross-project update/delete MUST fail
        let cross_upd = runner
            .run_task(&Task::new(
                "t-cross-upd",
                MEMORY_TOOL_PROTOCOL,
                serde_json::to_value(AgentToolExecuteRequest {
                    call_id: Some("c-cross-u".into()),
                    name: MEMORY_UPDATE_TOOL_NAME.into(),
                    input: json!({ "id": first.id, "content": "hijacked" }),
                    session_id: Some("sess-proj-2".into()),
                    approval: None,
                    context: None,
                    permission_mode: mutsuki_agent_contracts::AgentPermissionMode::Ask,
                })
                .unwrap(),
            ))
            .expect("cross-project update returns error payload");
        assert!(cross_upd.output.unwrap()["error"]["message"].is_string());

        let cross_del = runner
            .run_task(&Task::new(
                "t-cross-del",
                MEMORY_TOOL_PROTOCOL,
                serde_json::to_value(AgentToolExecuteRequest {
                    call_id: Some("c-cross-d".into()),
                    name: MEMORY_DELETE_TOOL_NAME.into(),
                    input: json!({ "id": first.id }),
                    session_id: None,
                    approval: None,
                    context: None,
                    permission_mode: mutsuki_agent_contracts::AgentPermissionMode::Ask,
                })
                .unwrap(),
            ))
            .expect("unscoped delete returns error payload");
        assert!(cross_del.output.unwrap()["error"]["message"].is_string());

        // Same-project update & delete succeed
        let update_req = AgentToolExecuteRequest {
            call_id: Some("c-upd".into()),
            name: MEMORY_UPDATE_TOOL_NAME.into(),
            input: json!({ "id": first.id, "content": "Use pnpm for frontend workspace builds" }),
            session_id: Some("sess-proj-1".into()),
            approval: None,
            context: None,
            permission_mode: mutsuki_agent_contracts::AgentPermissionMode::Ask,
        };
        let upd_res = runner
            .run_task(&Task::new(
                "t-upd",
                MEMORY_TOOL_PROTOCOL,
                serde_json::to_value(update_req).unwrap(),
            ))
            .expect("update tool");
        assert_eq!(
            upd_res.output.unwrap()["output"]["updated"]["content"],
            "Use pnpm for frontend workspace builds"
        );

        let del_req = AgentToolExecuteRequest {
            call_id: Some("c-del".into()),
            name: MEMORY_DELETE_TOOL_NAME.into(),
            input: json!({ "id": first.id }),
            session_id: Some("sess-proj-1".into()),
            approval: None,
            context: None,
            permission_mode: mutsuki_agent_contracts::AgentPermissionMode::Ask,
        };
        let del_res = runner
            .run_task(&Task::new(
                "t-del",
                MEMORY_TOOL_PROTOCOL,
                serde_json::to_value(del_req).unwrap(),
            ))
            .expect("delete tool");
        assert_eq!(del_res.output.unwrap()["output"]["deleted"], json!(true));
        assert!(svc.get_memory(&first.id).unwrap().is_none());
    }

    #[test]
    fn memory_stopwords_project_uses_coexistence_note_that_drop_and_global_scope_clear_work() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = MemoryService::new(store).expect("init memory service");

        // 1. "This project uses SQLite" MUST NOT overwrite "This project uses Rust"
        let rust_mem = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-tech".into()),
                conversation_id: None,
                title: "Language".into(),
                content: "This project uses Rust".into(),
                tags: vec![],
                source: MemorySource::Manual,
            })
            .unwrap();
        let sqlite_mem = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-tech".into()),
                conversation_id: None,
                title: "Storage".into(),
                content: "This project uses SQLite".into(),
                tags: vec![],
                source: MemorySource::Manual,
            })
            .unwrap();
        assert_ne!(rust_mem.id, sqlite_mem.id);
        assert_eq!(svc.list_memories_for_project("proj-tech").unwrap().len(), 2);

        // 2. Stop words + < 2 content tokens do not falsely trigger contradiction overwrite
        let keep_alpha = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-stop".into()),
                conversation_id: None,
                title: "Rule A".into(),
                content: "Always use tracing for logging in the backend".into(),
                tags: vec![],
                source: MemorySource::Manual,
            })
            .unwrap();
        let unrelated_neg = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-stop".into()),
                conversation_id: None,
                title: "Rule B".into(),
                content: "Never use console for telemetry in the frontend".into(),
                tags: vec![],
                source: MemorySource::Manual,
            })
            .unwrap();
        assert_ne!(keep_alpha.id, unrelated_neg.id);

        // "instead of" also requires >= 2 non-stopword content tokens (shares only "logging")
        let unrelated_instead = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-stop".into()),
                conversation_id: None,
                title: "Console policy".into(),
                content: "Use structured logging instead of println".into(),
                tags: vec![],
                source: MemorySource::Manual,
            })
            .unwrap();
        assert_ne!(keep_alpha.id, unrelated_instead.id);

        // 3. Overly broad "note that " is NOT auto-extracted
        let extracted = extract_memories_from_turn(
            "Note that the server started on port 8080.",
            "Note that all tests finished.",
        );
        assert!(extracted.is_empty());

        // 4. Updating scope Project -> Global clears project_id so list_memories_for_project excludes it
        let promoted = svc
            .update_memory(&rust_mem.id, None, None, Some(MemoryScope::Global), None)
            .unwrap();
        assert_eq!(promoted.scope, MemoryScope::Global);
        assert_eq!(promoted.project_id, None);
        assert_eq!(promoted.conversation_id, None);
        assert!(
            !svc.list_memories_for_project("proj-tech")
                .unwrap()
                .iter()
                .any(|m| m.id == rust_mem.id)
        );
    }

    #[test]
    fn fts5_bm25_and_hit_count_recency_boost_rank_relevant_memories_higher() {
        let temp = tempfile::tempdir().expect("tempdir");
        let writer = lilia_storage::HomeWriter::acquire(
            &lilia_storage::LiliaDataPaths::from_home(temp.path()),
            lilia_storage::WriterRole::Command,
        )
        .unwrap();
        let store = Arc::new(SqliteProductStore::open(&writer).unwrap());
        let svc = MemoryService::new(store).unwrap();

        let alpha = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("p-fts".into()),
                conversation_id: None,
                title: "Database pooling strategy".into(),
                content: "Always reuse sqlite WAL connection pool across async workers".into(),
                tags: vec!["sqlite".into(), "pooling".into()],
                source: MemorySource::AutoExtracted,
            })
            .unwrap();
        let beta = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("p-fts".into()),
                conversation_id: None,
                title: "Database pooling convention".into(),
                content: "Keep sqlite WAL pool max connections bounded to eight".into(),
                tags: vec!["sqlite".into(), "pooling".into()],
                source: MemorySource::AutoExtracted,
            })
            .unwrap();
        let unrelated = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("p-fts".into()),
                conversation_id: None,
                title: "Font choice".into(),
                content: "Prefer JetBrains Mono in editor".into(),
                tags: vec!["ui".into()],
                source: MemorySource::AutoExtracted,
            })
            .unwrap();

        // Hit `beta` several times so hit_count + recency pushes it ahead of `alpha`.
        for _ in 0..4 {
            let _ = svc
                .search_relevant_memories(Some("p-fts"), "bounded eight connections", 1)
                .unwrap();
        }
        let ranked = svc
            .search_relevant_memories(Some("p-fts"), "sqlite WAL pooling", 5)
            .unwrap();
        assert!(ranked.iter().all(|r| r.id != unrelated.id));
        assert_eq!(ranked[0].id, beta.id);
        assert!(ranked.iter().any(|r| r.id == alpha.id));

        assert!(svc.delete_memory(&alpha.id).unwrap());
        let after_del = svc
            .search_relevant_memories(Some("p-fts"), "sqlite WAL pooling", 5)
            .unwrap();
        assert!(!after_del.iter().any(|r| r.id == alpha.id));
    }
}
