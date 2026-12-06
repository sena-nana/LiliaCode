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
  task_id TEXT,
  title TEXT NOT NULL,
  content TEXT NOT NULL,
  tags_json TEXT NOT NULL DEFAULT '[]',
  source TEXT NOT NULL DEFAULT 'manual',
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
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
    Task,
}

impl MemoryScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Task => "task",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project" => Self::Project,
            "task" => Self::Task,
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
    pub task_id: Option<String>,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub source: MemorySource,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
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
    pub task_id: Option<String>,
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
}

impl MemoryService {
    pub fn new(product_store: Arc<SqliteProductStore>) -> Result<Self, HarnessError> {
        {
            let db = product_store.db();
            let guard = db.lock();
            guard
                .execute_batch(MEMORIES_SCHEMA)
                .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        }
        Ok(Self { product_store })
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
                "SELECT id, scope, project_id, task_id, title, content, tags_json, source, created_at_ms, updated_at_ms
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

    pub fn get_memory(&self, id: &str) -> Result<Option<MemoryRecord>, HarnessError> {
        let target = id.trim();
        if target.is_empty() {
            return Ok(None);
        }
        let db = self.product_store.db();
        let guard = db.lock();
        guard
            .query_row(
                "SELECT id, scope, project_id, task_id, title, content, tags_json, source, created_at_ms, updated_at_ms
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
        let task_id = input
            .task_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let scope = match input.scope {
            MemoryScope::Project if project_id.is_none() => MemoryScope::Global,
            MemoryScope::Task if task_id.is_none() => {
                if project_id.is_some() {
                    MemoryScope::Project
                } else {
                    MemoryScope::Global
                }
            }
            other => other,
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

        // Reuse existing row on explicit ID or exact normalized (scope, project_id, title) match
        // so repeated auto-extractions or updates stay idempotent.
        let existing: Option<(String, u64)> = if let Some(ref id) = explicit_id {
            guard
                .query_row(
                    "SELECT id, created_at_ms FROM product_memories WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64)),
                )
                .optional()
                .map_err(|err| HarnessError::Persistence(err.to_string()))?
        } else {
            guard
                .query_row(
                    "SELECT id, created_at_ms FROM product_memories
                     WHERE scope = ?1
                       AND COALESCE(project_id, '') = COALESCE(?2, '')
                       AND (scope != 'task' OR COALESCE(task_id, '') = COALESCE(?4, ''))
                       AND lower(title) = lower(?3)
                     LIMIT 1",
                    params![
                        scope.as_str(),
                        project_id.as_deref(),
                        title,
                        task_id.as_deref()
                    ],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64)),
                )
                .optional()
                .map_err(|err| HarnessError::Persistence(err.to_string()))?
        };

        let (id, created_at_ms) = match existing {
            Some((existing_id, created_at)) => (existing_id, created_at),
            None => (
                explicit_id.unwrap_or_else(|| format!("mem-{}", Uuid::new_v4())),
                now_ms,
            ),
        };

        guard
            .execute(
                "INSERT INTO product_memories
                   (id, scope, project_id, task_id, title, content, tags_json, source, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                   scope = excluded.scope,
                   project_id = excluded.project_id,
                   task_id = excluded.task_id,
                   title = excluded.title,
                   content = excluded.content,
                   tags_json = excluded.tags_json,
                   source = excluded.source,
                   updated_at_ms = excluded.updated_at_ms",
                params![
                    id,
                    scope.as_str(),
                    project_id.as_deref(),
                    task_id.as_deref(),
                    title,
                    content,
                    tags_json,
                    input.source.as_str(),
                    created_at_ms as i64,
                    now_ms as i64,
                ],
            )
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;

        Ok(MemoryRecord {
            id,
            scope,
            project_id,
            task_id,
            title,
            content,
            tags,
            source: input.source,
            created_at_ms,
            updated_at_ms: now_ms,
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
        self.search_relevant_memories_for_task(project_id, None, query, limit)
    }

    /// Selects the highest-signal memories eligible for a specific task (`Global` + matching
    /// `Project` + matching `Task`), ensuring `MemoryScope::Task` never leaks across tasks.
    pub fn search_relevant_memories_for_task(
        &self,
        project_id: Option<&str>,
        task_id: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.search_relevant_memories_with_min_score(
            project_id,
            task_id,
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
        task_id: Option<&str>,
        query: &str,
        limit: usize,
        min_score: i64,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        let limit = limit.max(1);
        let all = self.list_memories(None, None)?;
        let query_tokens = tokenize(query);

        let mut scored: Vec<(i64, u64, MemoryRecord)> = all
            .into_iter()
            .filter(|rec| match rec.scope {
                MemoryScope::Global => true,
                MemoryScope::Project => {
                    project_id.is_some_and(|pid| rec.project_id.as_deref() == Some(pid))
                }
                MemoryScope::Task => {
                    task_id.is_some_and(|tid| rec.task_id.as_deref() == Some(tid))
                        && (rec.project_id.is_none()
                            || project_id.is_some_and(|pid| rec.project_id.as_deref() == Some(pid)))
                }
            })
            .filter_map(|rec| {
                let mut score: i64 = match rec.scope {
                    MemoryScope::Task => 15,
                    MemoryScope::Project => 10,
                    MemoryScope::Global => 5,
                };
                if rec.source == MemorySource::Manual {
                    score += 10;
                }
                if !query_tokens.is_empty() {
                    let haystack = format!("{} {} {}", rec.title, rec.content, rec.tags.join(" "));
                    let mem_tokens = tokenize(&haystack);
                    let overlap = query_tokens.intersection(&mem_tokens).count() as i64;
                    score += overlap * 25;
                    if score < min_score {
                        return None;
                    }
                }
                Some((score, rec.updated_at_ms, rec))
            })
            .collect();

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.id.cmp(&b.2.id))
        });

        Ok(scored.into_iter().take(limit).map(|(_, _, r)| r).collect())
    }

    /// Extracts durable user preferences/facts from a completed turn and persists them.
    pub fn extract_and_persist_from_turn(
        &self,
        project_id: Option<&str>,
        task_id: Option<&str>,
        user_prompt: &str,
        assistant_reply: &str,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        let candidates = extract_memories_from_turn(user_prompt, assistant_reply);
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
                task_id: task_id.map(str::to_owned),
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

/// Deterministic post-turn extractor detecting durable user preferences, conventions, and explicit
/// "remember" instructions without requiring an extra model round-trip.
pub fn extract_memories_from_turn(
    user_prompt: &str,
    _assistant_reply: &str,
) -> Vec<ExtractedMemoryCandidate> {
    let mut out = Vec::new();
    let mut seen_lower = BTreeSet::new();

    for raw_sentence in split_candidate_sentences(user_prompt) {
        let trimmed = raw_sentence.trim();
        if trimmed.len() < 8 {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let Some((tag, content)) = match_memory_directive(trimmed, &lower) else {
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
            break;
        }
    }

    out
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
        ("note that ", "preference"),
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
                || *prefix == "note that "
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
        task_id: row.get(3)?,
        title: row.get(4)?,
        content: row.get(5)?,
        tags,
        source: MemorySource::parse(&row.get::<_, String>(7)?),
        created_at_ms: row.get::<_, i64>(8)?.max(0) as u64,
        updated_at_ms: row.get::<_, i64>(9)?.max(0) as u64,
    })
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
        "Save or update a durable memory (user preference, project convention, or architecture note) for future turns.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["title", "content"],
        "properties": {
            "title": { "type": "string", "description": "Short descriptive title for the memory." },
            "content": { "type": "string", "description": "Concise durable fact, preference, or convention to remember." },
            "scope": { "type": "string", "enum": ["global", "project", "task"] },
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
        "Search saved global and project memories relevant to a query.",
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

    vec![save, search]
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
        let Ok(Some(task_id)) = self.product_store.find_task_id_by_session(sid) else {
            return (None, None);
        };
        let project_id = self
            .product_store
            .get_task(&task_id)
            .ok()
            .and_then(|task| task.project_id.map(|pid| pid.as_str().to_owned()));
        (project_id, Some(task_id.as_str().to_owned()))
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != MEMORY_TOOL_PROTOCOL {
            return Err(unsupported_protocol(MEMORY_TOOLS_PLUGIN_ID, task));
        }
        let req: AgentToolExecuteRequest = task_payload(MEMORY_TOOLS_PLUGIN_ID, task)?;
        let (project_id, task_id) = self.resolve_session_scope(req.session_id.as_deref());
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
                        task_id,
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
                        task_id.as_deref(),
                        query,
                        limit,
                        TOOL_SEARCH_MIN_RELEVANCE_SCORE,
                    )
                    .map(|memories| json!({ "memories": memories, "count": memories.len() }))
            }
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
        let Some(task_id) = self
            .product_store
            .find_task_id_by_session(session_id)
            .ok()
            .flatten()
        else {
            return (None, None);
        };
        let project_id = self
            .product_store
            .get_task(&task_id)
            .ok()
            .and_then(|task| task.project_id.map(|pid| pid.as_str().to_owned()));
        (project_id, Some(task_id.as_str().to_owned()))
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

        let (project_id, task_id) = self.resolve_scope_for_session(&request.session_id);
        let query = self.resolve_query(&request);
        let source_version = request
            .input
            .get("source_version")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("1");

        let memories = self
            .service
            .search_relevant_memories_for_task(
                project_id.as_deref(),
                task_id.as_deref(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_service_crud_relevance_and_auto_extraction_work() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = MemoryService::new(store).expect("init memory service");

        let m1 = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Global,
                project_id: None,
                task_id: None,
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
                task_id: None,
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
            task_id: None,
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
            task_id: None,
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
    fn cjk_tokenizer_task_scoping_and_relevance_cutoff_work() {
        let store = Arc::new(SqliteProductStore::open_in_memory().expect("open store"));
        let svc = MemoryService::new(store).expect("init memory service");

        let zh = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Project,
                project_id: Some("proj-zh".into()),
                task_id: None,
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
                task_id: None,
                title: "Unrelated setting".into(),
                content: "PostgreSQL vacuum tuning notes".into(),
                tags: vec!["postgres".into()],
                source: MemorySource::AutoExtracted,
            })
            .expect("save unrelated");
        let task1_mem = svc
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Task,
                project_id: Some("proj-zh".into()),
                task_id: Some("task-a".into()),
                title: "Task A secret".into(),
                content: "Architecture token for task A only".into(),
                tags: Vec::new(),
                source: MemorySource::Manual,
            })
            .expect("save task1");

        // CJK bigram query matches zh memory, filters out irrelevant auto memory, and blocks task-a leakage to task-b.
        let results_b = svc
            .search_relevant_memories_for_task(Some("proj-zh"), Some("task-b"), "架构文档", 10)
            .expect("search task-b");
        assert!(results_b.iter().any(|m| m.id == zh.id));
        assert!(!results_b.iter().any(|m| m.id == irrelevant_auto.id));
        assert!(!results_b.iter().any(|m| m.id == task1_mem.id));

        let results_a = svc
            .search_relevant_memories_for_task(
                Some("proj-zh"),
                Some("task-a"),
                "architecture token",
                10,
            )
            .expect("search task-a");
        assert!(results_a.iter().any(|m| m.id == task1_mem.id));
    }
}
