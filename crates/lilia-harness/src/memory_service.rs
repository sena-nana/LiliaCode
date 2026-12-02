use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentError, ContextItemRef, ContextPriority,
    ContextProvenance, ContextProviderRequest, ContextProviderResult,
};
use mutsuki_agent_sdk::{
    AgentContextProviderCollectProtocol, orchestration_runner, runtime_failure, task_payload,
    unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, DomainEvent, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{PluginBuilder, Runner, RuntimeResult, map_work_batch_entries};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::HarnessError;

pub const MEMORY_CONTEXT_PLUGIN_ID: &str = "lilia.plugin.memory.context";
pub const MEMORY_CONTEXT_PROVIDER_ID: &str = "lilia.context.memory";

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
                       AND lower(title) = lower(?3)
                     LIMIT 1",
                    params![scope.as_str(), project_id.as_deref(), title],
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

    /// Selects the highest-signal memories eligible for a turn (`Global` + matching `Project`).
    pub fn search_relevant_memories(
        &self,
        project_id: Option<&str>,
        query: &str,
        limit: usize,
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
                    project_id.is_some_and(|pid| rec.project_id.as_deref() == Some(pid))
                }
            })
            .map(|rec| {
                let mut score: i64 = match rec.scope {
                    MemoryScope::Project => 20,
                    MemoryScope::Global => 10,
                    MemoryScope::Task => 5,
                };
                if rec.source == MemorySource::Manual {
                    score += 5;
                }
                if !query_tokens.is_empty() {
                    let haystack = format!("{} {} {}", rec.title, rec.content, rec.tags.join(" "));
                    let mem_tokens = tokenize(&haystack);
                    let overlap = query_tokens.intersection(&mem_tokens).count() as i64;
                    score += overlap * 25;
                }
                (score, rec.updated_at_ms, rec)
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
    ];
    for (prefix, tag) in EN_EXPLICIT {
        if let Some(pos) = lower.find(prefix) {
            let slice = if *prefix == "remember that "
                || *prefix == "please remember that "
                || *prefix == "remember: "
                || *prefix == "please remember: "
                || *prefix == "remember "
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

fn tokenize(text: &str) -> BTreeSet<String> {
    text.split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '-')
        .map(|tok| tok.trim().to_ascii_lowercase())
        .filter(|tok| tok.chars().count() >= 2)
        .collect()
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

/// Builds the Mutsuki context provider plugin `lilia.context.memory`.
pub fn memory_context_plugin(
    service: Arc<MemoryService>,
    product_store: Arc<SqliteProductStore>,
) -> PluginBuilder {
    PluginBuilder::new(MEMORY_CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(MemoryContextRunner::new(service, product_store)))
}

pub struct MemoryContextRunner {
    descriptor: RunnerDescriptor,
    service: Arc<MemoryService>,
    product_store: Arc<SqliteProductStore>,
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
        }
    }

    fn resolve_project_id_for_session(&self, session_id: &str) -> Option<String> {
        let task_id = self
            .product_store
            .find_task_id_by_session(session_id)
            .ok()??;
        let task = self.product_store.get_task(&task_id).ok()?;
        task.project_id.map(|pid| pid.as_str().to_owned())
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

        let project_id = self.resolve_project_id_for_session(&request.session_id);
        let query = request
            .input
            .get("query")
            .or_else(|| request.input.get("prompt"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let source_version = request
            .input
            .get("source_version")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("1");

        let memories = self
            .service
            .search_relevant_memories(project_id.as_deref(), query, MAX_INJECTED_MEMORIES)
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
}
