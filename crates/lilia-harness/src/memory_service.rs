use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use lilia_contracts::{
    Actor, AgentSessionRef, ConversationId, IdempotencyKey, MemoryContent, MemoryId, MemoryScope,
    MemoryState, ProductCommandMeta, ProductError, ProductMemory, ProjectId,
};
use lilia_product::{
    CommandError, MEMORY_MAX_CHARS, MemoryPlace, NewMemory, ProductCommand, ProductService,
    memory_words,
};
use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::{
    AgentError, AgentToolDescriptor, AgentToolExecuteRequest, AgentToolExecuteResult,
    ToolSideEffect, ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    ToolBuilder, orchestration_runner, result_event, task_payload, unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::HarnessError;
use crate::provided_memories::{feedback_score, scope_score};

/// Decides in a profile whether messages get memories. No plugin serves it: the memories are attached
/// to the message itself, so that the log tells which they are.
pub const MEMORY_CONTEXT_PROVIDER_ID: &str = "lilia.context.memory";
pub const MEMORY_TOOLS_PLUGIN_ID: &str = "lilia.plugin.memory";
pub const MEMORY_TOOLS_RUNNER_ID: &str = "lilia.plugin.memory.tools.runner";
pub const MEMORY_TOOL_PROTOCOL: &str = "lilia.memory.tool/execute@1";
pub const MEMORY_SAVE_TOOL_NAME: &str = "memory.save";
pub const MEMORY_SEARCH_TOOL_NAME: &str = "memory.search";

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

const DEFAULT_FOUND_MEMORIES: usize = 8;
const MAX_AUTO_EXTRACTED_PER_TURN: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedMemoryCandidate {
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
}

/// Finds memories for an agent and new ones in what it did. The memories themselves are in
/// [`ProductService`].
#[derive(Clone)]
pub struct MemoryService {
    product: Arc<ProductService>,
    structured_extractor: Arc<Mutex<Option<StructuredMemoryExtractor>>>,
}

impl MemoryService {
    pub fn new(product: Arc<ProductService>) -> Self {
        Self {
            product,
            structured_extractor: Arc::new(Mutex::new(None)),
        }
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

    /// The active memories that apply in a conversation, the last changed first. Those of other
    /// projects and conversations are never among them.
    pub(crate) fn applicable(
        &self,
        project_id: Option<&ProjectId>,
        conversation_id: Option<&ConversationId>,
    ) -> Result<Vec<ProductMemory>, HarnessError> {
        let mut memories = self.product.memories()?;
        memories.retain(|memory| {
            memory.state == MemoryState::Active
                && match memory.scope {
                    MemoryScope::Global => true,
                    MemoryScope::Project => {
                        project_id.is_some() && memory.project_id.as_ref() == project_id
                    }
                    MemoryScope::Conversation => {
                        conversation_id.is_some()
                            && memory.conversation_id.as_ref() == conversation_id
                    }
                }
        });
        Ok(memories)
    }

    /// Whether the memory that a source id in a log names is still active.
    pub(crate) fn is_active(&self, source_id: &str) -> bool {
        source_id
            .rsplit_once('@')
            .and_then(|(id, _)| MemoryId::new(id).ok())
            .and_then(|id| self.product.memory(&id).ok())
            .is_some_and(|memory| memory.state == MemoryState::Active)
    }

    /// Whether they could be counted does not matter to the turn.
    pub(crate) fn count_provided(&self, ids: &[MemoryId]) {
        if !ids.is_empty() {
            let _ = self.product.count_provided_memories(ids);
        }
    }

    /// What an agent finds that searches for `query`, the best first.
    pub fn search(
        &self,
        project_id: Option<&ProjectId>,
        conversation_id: Option<&ConversationId>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ProductMemory>, HarnessError> {
        let query_words = memory_words(query);
        let index_scores = self.index_scores(&query_words)?;
        let mut scored: Vec<(i64, ProductMemory)> = self
            .applicable(project_id, conversation_id)?
            .into_iter()
            .filter_map(|memory| {
                let content = &memory.content;
                let words = memory_words(&format!(
                    "{} {} {}",
                    content.title,
                    content.text,
                    content.tags.join(" ")
                ));
                let found = query_words.intersection(&words).count() as i64 * 25
                    + index_scores.get(memory.id.as_str()).copied().unwrap_or(0);
                (found > 0 || query_words.is_empty()).then(|| {
                    let score = found + scope_score(memory.scope) + feedback_score(&memory);
                    (score, memory)
                })
            })
            .collect();
        // Those that score alike stay in their order.
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.truncate(limit.max(1));
        Ok(scored.into_iter().map(|(_, memory)| memory).collect())
    }

    fn index_scores(
        &self,
        query_words: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, i64>, HarnessError> {
        let words: Vec<&str> = query_words.iter().take(12).map(String::as_str).collect();
        Ok(self
            .product
            .search_memories(&words, 64)?
            .into_iter()
            .map(|(id, rank)| {
                let boost = ((-rank).clamp(0.0, 20.0) * 5.0).round() as i64 + 10;
                (id.into_inner(), boost)
            })
            .collect())
    }

    /// Adds a memory in the name of an agent. Returns it, or the one that already says the same,
    /// and whether it is new.
    fn add(&self, actor: Actor, new: NewMemory) -> Result<(ProductMemory, bool), HarnessError> {
        let id = format!("memory-{}", Uuid::new_v4());
        let mut meta = ProductCommandMeta::create(id.clone(), IdempotencyKey::new(id)?)?;
        meta.actor = Some(actor);
        let outcome = self
            .product
            .execute(&meta, &ProductCommand::CreateMemory(new))
            .map_err(|error| match error {
                CommandError::Product(error) => HarnessError::Storage(error),
                other => HarnessError::Agent(other.to_string()),
            })?;
        let memory = outcome.memory().cloned();
        let memory = memory.expect("creating a memory leaves one");
        Ok((memory, !outcome.events.is_empty()))
    }

    /// Extracts durable user preferences/facts from a completed turn (using any registered
    /// structured extractor with heuristic fallback) and adds those that are new. What there is
    /// stays as it is, also if they contradict it. Candidates that cannot be stored are left out.
    pub fn extract_and_persist_from_turn(
        &self,
        actor: Actor,
        project_id: Option<&ProjectId>,
        conversation_id: Option<&ConversationId>,
        user_prompt: &str,
        assistant_reply: &str,
    ) -> Result<Vec<ProductMemory>, HarnessError> {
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
        let place = project_id.map_or(MemoryPlace::Global, |id| MemoryPlace::Project(id.clone()));
        let mut added = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let new = NewMemory {
                place: place.clone(),
                content: MemoryContent {
                    title: candidate.title,
                    text: candidate.content,
                    tags: candidate.tags,
                },
                always: false,
                source: conversation_id.cloned(),
                is_extracted: true,
            };
            match self.add(actor.clone(), new) {
                Ok((memory, is_new)) => added.extend(is_new.then_some(memory)),
                Err(HarnessError::Storage(ProductError::InvalidInput { .. })) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(added)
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
            if cleaned.len() < 6 || cleaned.chars().count() > MEMORY_MAX_CHARS {
                continue;
            }
            let key = cleaned.to_ascii_lowercase();
            if !seen_lower.insert(key) {
                continue;
            }
            out.push(ExtractedMemoryCandidate {
                title: build_memory_title(&cleaned),
                content: cleaned,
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

/// Returns the Mutsuki tool descriptors exposed for agent-driven memory management.
pub fn memory_tool_descriptors() -> Vec<AgentToolDescriptor> {
    let mut save = ToolBuilder::for_protocol::<MemoryToolProtocol>(
        MEMORY_SAVE_TOOL_NAME,
        "Save a durable cross-session memory (user preference, architectural decision, or verified repo convention); never store secrets or transient single-turn scratch notes. This only adds: saved memories can be changed or removed by the user alone, in the memory settings. When asked to forget or correct one, ask the user to do it there.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["title", "content"],
        "properties": {
            "title": { "type": "string", "description": "Short descriptive title for the memory." },
            "content": { "type": "string", "maxLength": MEMORY_MAX_CHARS, "description": "Concise durable fact, preference, or convention to remember." },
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

/// The project and the conversation of an agent session, if it belongs to one.
pub(crate) fn scope_of_session(
    store: &SqliteProductStore,
    session_id: &str,
) -> (Option<ProjectId>, Option<ConversationId>) {
    let Ok(Some(conversation_id)) = store.find_conversation_by_session(session_id) else {
        return (None, None);
    };
    let project_id = store
        .get_conversation(&conversation_id)
        .ok()
        .map(|conversation| conversation.project_id);
    (project_id, Some(conversation_id))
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

    fn save(
        &self,
        input: &Value,
        session_id: &str,
        project_id: Option<ProjectId>,
        conversation_id: Option<ConversationId>,
    ) -> Result<Value, HarnessError> {
        let text = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default();
        let scope = match input.get("scope").and_then(Value::as_str) {
            Some(scope) => MemoryScope::parse(scope),
            None if project_id.is_some() => MemoryScope::Project,
            None => MemoryScope::Global,
        };
        let outside = || HarnessError::Agent("this session belongs to no conversation".into());
        let place = match scope {
            MemoryScope::Global => MemoryPlace::Global,
            MemoryScope::Project => MemoryPlace::Project(project_id.ok_or_else(outside)?),
            MemoryScope::Conversation => {
                MemoryPlace::Conversation(conversation_id.clone().ok_or_else(outside)?)
            }
        };
        let tags = input.get("tags").and_then(Value::as_array);
        let new = NewMemory {
            place,
            content: MemoryContent {
                title: text("title").into(),
                text: text("content").into(),
                tags: tags
                    .into_iter()
                    .flatten()
                    .filter_map(|tag| tag.as_str().map(str::to_owned))
                    .collect(),
            },
            always: false,
            source: conversation_id,
            is_extracted: false,
        };
        let session = AgentSessionRef::new(session_id)?;
        let (memory, is_new) = self.service.add(Actor::Agent { session }, new)?;
        let mut answer = json!({ "saved": told(&memory) });
        if !is_new {
            answer["already_saved"] = json!(true);
            if memory.state != MemoryState::Active {
                answer["note"] = json!(
                    "The same memory already exists and is not active at the moment. Nothing was changed."
                );
            }
        }
        Ok(answer)
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != MEMORY_TOOL_PROTOCOL {
            return Err(unsupported_protocol(MEMORY_TOOLS_PLUGIN_ID, task));
        }
        let req: AgentToolExecuteRequest = task_payload(MEMORY_TOOLS_PLUGIN_ID, task)?;
        let session_id = req.session_id.as_deref().unwrap_or_default();
        let (project_id, conversation_id) = scope_of_session(&self.product_store, session_id);
        let outcome = match req.name.as_str() {
            MEMORY_SAVE_TOOL_NAME => self.save(&req.input, session_id, project_id, conversation_id),
            MEMORY_SEARCH_TOOL_NAME => {
                let query = req.input.get("query").and_then(Value::as_str).unwrap_or("");
                let limit = req
                    .input
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_FOUND_MEMORIES, |n| (n as usize).clamp(1, 20));
                self.service
                    .search(project_id.as_ref(), conversation_id.as_ref(), query, limit)
                    .map(|memories| {
                        let found: Vec<Value> = memories.iter().map(told).collect();
                        json!({ "memories": found, "count": found.len() })
                    })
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

/// What the agent gets to know of a memory.
fn told(memory: &ProductMemory) -> Value {
    json!({
        "id": memory.id,
        "scope": memory.scope,
        "title": memory.content.title,
        "content": memory.content.text,
        "tags": memory.content.tags,
    })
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

#[cfg(test)]
mod tests {
    use lilia_contracts::{
        AgentSessionBinding, BindingId, MemoryAuthor, MemoryFeedback, MemoryReason,
        ProductConversation, ProductRevision, Project, ProvidedMemory, TimelineRecalledMemory,
    };
    use lilia_product::{MemoryChange, MemoryPatch};
    use lilia_storage::ProductRepository;
    use mutsuki_agent_contracts::{AgentMessageContextInjection, ContextProvenance};

    use super::*;
    use crate::provided_memories::{
        ChosenMemory, MemoryQuestion, memory_injections, provided_memories,
    };

    /// Two projects with one conversation and session each, `p1`, `c1`, `s1` and so on.
    struct Bench {
        store: Arc<SqliteProductStore>,
        product: Arc<ProductService>,
        memories: Arc<MemoryService>,
    }

    fn project(id: &str) -> ProjectId {
        ProjectId::new(id).unwrap()
    }

    fn conversation(id: &str) -> ConversationId {
        ConversationId::new(id).unwrap()
    }

    fn texts(memories: &[ProductMemory]) -> Vec<&str> {
        memories
            .iter()
            .map(|memory| memory.content.text.as_str())
            .collect()
    }

    impl Bench {
        fn new() -> Self {
            let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
            for number in ["1", "2"] {
                let project = project(&format!("p{number}"));
                let conversation = conversation(&format!("c{number}"));
                store
                    .create_project(Project::new(project.clone(), number).unwrap())
                    .unwrap();
                store
                    .create_conversation(
                        ProductConversation::new(conversation.clone(), project, number).unwrap(),
                    )
                    .unwrap();
                store
                    .record_binding(AgentSessionBinding {
                        binding_id: BindingId::new(format!("b{number}")).unwrap(),
                        conversation_id: conversation,
                        agent_session: AgentSessionRef::new(format!("s{number}")).unwrap(),
                        profile_id: None,
                        revision: ProductRevision::INITIAL,
                    })
                    .unwrap();
            }
            let product = Arc::new(ProductService::new(store.clone()));
            Self {
                memories: Arc::new(MemoryService::new(product.clone())),
                product,
                store,
            }
        }

        fn execute(&self, command: ProductCommand, on: Option<&ProductMemory>) -> ProductMemory {
            let key = Uuid::new_v4().to_string();
            let mut meta =
                ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
            meta.actor = Some(Actor::User);
            meta.expected_revision = on.map(|memory| memory.revision.into());
            let outcome = self.product.execute(&meta, &command).unwrap();
            outcome.memory().unwrap().clone()
        }

        fn write(
            &self,
            place: MemoryPlace,
            title: &str,
            text: &str,
            always: bool,
        ) -> ProductMemory {
            let new = NewMemory {
                place,
                content: MemoryContent {
                    title: title.into(),
                    text: text.into(),
                    tags: Vec::new(),
                },
                always,
                source: None,
                is_extracted: false,
            };
            self.execute(ProductCommand::CreateMemory(new), None)
        }

        fn change(&self, memory: &ProductMemory, change: MemoryChange) -> ProductMemory {
            let id = memory.id.clone();
            self.execute(ProductCommand::ChangeMemory { id, change }, Some(memory))
        }

        fn choose(
            &self,
            number: &str,
            message: &str,
            first_sent_at: Option<i64>,
            rules: &[&str],
        ) -> Vec<ChosenMemory> {
            let (project, conversation) = (format!("p{number}"), format!("c{number}"));
            let question = MemoryQuestion {
                project_id: Some(&self::project(&project)),
                conversation_id: Some(&self::conversation(&conversation)),
                message,
                first_sent_at,
            };
            let rules = || rules.iter().map(|rule| (*rule).to_owned()).collect();
            self.memories.choose(&question, rules).unwrap()
        }

        fn chosen(&self, number: &str, message: &str) -> Vec<ProductMemory> {
            let chosen = self.choose(number, message, None, &[]);
            chosen.into_iter().map(|one| one.memory).collect()
        }

        fn extract(&self, prompt: &str) -> Vec<ProductMemory> {
            self.memories
                .extract_and_persist_from_turn(
                    Actor::Agent {
                        session: AgentSessionRef::new("s1").unwrap(),
                    },
                    Some(&project("p1")),
                    Some(&conversation("c1")),
                    prompt,
                    "",
                )
                .unwrap()
        }

        fn call(&self, session: Option<&str>, name: &str, input: Value) -> Value {
            let request = AgentToolExecuteRequest {
                call_id: Some("call".into()),
                name: name.into(),
                input,
                session_id: session.map(str::to_owned),
                approval: None,
                context: None,
                permission_mode: mutsuki_agent_contracts::AgentPermissionMode::Ask,
            };
            let task = Task::new(
                "task",
                MEMORY_TOOL_PROTOCOL,
                serde_json::to_value(request).unwrap(),
            );
            let runner = MemoryToolsRunner::new(self.memories.clone(), self.store.clone());
            runner.run_task(&task).unwrap().output.unwrap()
        }
    }

    #[test]
    fn a_conversation_gets_only_what_applies_there() {
        let bench = Bench::new();
        bench.write(MemoryPlace::Global, "a", "sqlite everywhere", true);
        bench.write(MemoryPlace::Project(project("p1")), "b", "sqlite one", true);
        bench.write(MemoryPlace::Project(project("p2")), "c", "sqlite two", true);
        let own = MemoryPlace::Conversation(conversation("c1"));
        bench.write(own, "d", "sqlite here", true);

        assert_eq!(
            texts(&bench.chosen("1", "sqlite")),
            ["sqlite here", "sqlite one", "sqlite everywhere"]
        );
        assert_eq!(
            texts(&bench.chosen("2", "sqlite")),
            ["sqlite two", "sqlite everywhere"]
        );
        let nowhere = bench.memories.search(None, None, "sqlite", 10).unwrap();
        assert_eq!(texts(&nowhere), ["sqlite everywhere"]);
    }

    #[test]
    fn a_memory_that_is_not_active_is_neither_chosen_nor_found_until_it_is_again() {
        let bench = Bench::new();
        let found = || {
            let search = bench.memories.search(None, None, "sqlite", 10);
            search.unwrap().len()
        };
        let memory = bench.write(MemoryPlace::Global, "Storage", "Use sqlite", true);
        for state in [MemoryState::Disabled, MemoryState::Archived] {
            let current = bench.product.memory(&memory.id).unwrap();
            let off = bench.change(&current, MemoryChange::SetState(state));
            assert!(bench.chosen("1", "sqlite").is_empty());
            assert!(bench.chosen("1", "").is_empty());
            assert_eq!(found(), 0);
            bench.change(&off, MemoryChange::SetState(MemoryState::Active));
            assert_eq!(bench.chosen("1", "sqlite").len(), 1);
            assert_eq!(found(), 1);
        }
    }

    #[test]
    fn what_does_not_always_apply_is_chosen_only_for_messages_about_it() {
        let bench = Bench::new();
        for (title, text) in [
            ("中文风格", "请使用中文编写所有架构文档"),
            ("Vacuum", "PostgreSQL tuning notes"),
            ("提交前检查", "推送之前先运行全部测试"),
            ("按钮颜色", "主要按钮用品牌蓝，危险操作用红色"),
            (
                "Desktop UI",
                "The desktop app is drawn with NanaUI, not with a web view",
            ),
        ] {
            bench.write(MemoryPlace::Global, title, text, false);
        }
        let titles = |message: &str| -> Vec<String> {
            let chosen = bench.chosen("1", message).into_iter();
            chosen.map(|memory| memory.content.title).collect()
        };
        for (message, expected) in [
            ("架构文档", vec!["中文风格"]),
            ("架构文档写好了吗？", vec!["中文风格"]),
            ("postgresql", vec!["Vacuum"]),
            ("Why is PostgreSQL slow after the import?", vec!["Vacuum"]),
            ("测试", vec!["提交前检查"]),
            ("跑测试", vec!["提交前检查"]),
            ("提交吧", vec!["提交前检查"]),
            ("这个按钮的颜色不对", vec!["按钮颜色"]),
            (
                "What UI stack and Rust edition do we use?",
                vec!["Desktop UI"],
            ),
            ("", vec![]),
            ("继续", vec![]),
            ("好的，就这样", vec![]),
            ("谢谢，看起来没问题", vec![]),
            ("帮我看一下这个问题怎么解决", vec![]),
            ("请使用我们之前说的", vec![]),
            ("把登录页的标题改短一点", vec![]),
            (
                "Can you fix the parser and add a check for empty input?",
                vec![],
            ),
            ("Please continue with the next step", vec![]),
        ] {
            assert_eq!(titles(message), expected, "{message}");
        }

        // A long text has a word or two in common with anything.
        let log = (0..80).map(|n| format!("module_{n}")).collect::<Vec<_>>();
        assert_eq!(titles(&format!("desktop {}", log.join(" "))), [""; 0]);
        assert_eq!(
            titles(&format!("NanaUI desktop view {}", log.join(" "))),
            ["Desktop UI"]
        );
    }

    #[test]
    fn what_always_applies_comes_first_and_at_most_eight_are_chosen() {
        let bench = Bench::new();
        for number in 0..6 {
            bench.write(
                MemoryPlace::Global,
                "Always",
                &format!("rule {number}"),
                true,
            );
            bench.write(
                MemoryPlace::Global,
                "Storage",
                &format!("note {number}"),
                false,
            );
        }
        let chosen = bench.choose("1", "storage", None, &[]);
        let reasons: Vec<_> = chosen.iter().map(|one| one.reason).collect();
        let expected = [
            [MemoryReason::Always; 6].as_slice(),
            &[MemoryReason::Matched; 2],
        ]
        .concat();
        assert_eq!(reasons, expected);
    }

    #[test]
    fn feedback_raises_a_memory_or_leaves_it_out_unless_it_fits_closely() {
        let bench = Bench::new();
        let write = |text| bench.write(MemoryPlace::Global, "Storage", text, false);
        let first = write("sqlite in wal mode");
        write("sqlite backups at night");
        let titles = || {
            let chosen = bench.chosen("1", "sqlite tuning");
            texts(&chosen).join(", ")
        };
        assert_eq!(bench.chosen("1", "sqlite tuning").len(), 2);
        let judge = |memory: &ProductMemory, feedback| {
            let current = bench.product.memory(&memory.id).unwrap();
            let patch = MemoryPatch {
                feedback: Some(feedback),
                ..MemoryPatch::default()
            };
            bench.change(&current, MemoryChange::Edit(patch))
        };
        judge(&first, MemoryFeedback::Useful);
        assert_eq!(titles(), "sqlite in wal mode, sqlite backups at night");

        judge(&first, MemoryFeedback::Useless);
        assert_eq!(titles(), "sqlite backups at night");
        let close = bench.chosen("1", "which wal storage for sqlite?");
        assert!(texts(&close).contains(&"sqlite in wal mode"));
        judge(&first, MemoryFeedback::None);
        assert_eq!(bench.chosen("1", "sqlite tuning").len(), 2);

        let always = bench.write(MemoryPlace::Global, "Tone", "short answers", true);
        judge(&always, MemoryFeedback::Useless);
        assert_eq!(texts(&bench.chosen("1", "hello")), ["short answers"]);
    }

    #[test]
    fn what_a_rule_file_says_in_the_same_words_is_left_out() {
        let bench = Bench::new();
        bench.write(MemoryPlace::Global, "a", "提交标题使用中文。", true);
        bench.write(MemoryPlace::Global, "b", "Run cargo test first", true);
        bench.write(MemoryPlace::Global, "c", "Use tabs", true);
        let rules = [
            "AGENTS.md excerpt:\n- 提交标题使用中文，正文简短",
            "RUN `cargo test`\nfirst!",
        ];
        let chosen = bench.choose("1", "x", None, &rules);
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].memory.content.text, "Use tabs");
    }

    #[test]
    fn what_an_agent_saved_since_a_message_is_not_used_to_answer_it_again() {
        let bench = Bench::new();
        let own = bench.write(MemoryPlace::Global, "Storage", "sqlite in wal mode", false);
        let sent_at = own.created_at;
        bench.extract("We prefer sqlite for storage.");
        assert_eq!(bench.chosen("1", "sqlite storage").len(), 2);
        let again = bench.choose("1", "sqlite storage", Some(sent_at), &[]);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].memory, own);
    }

    #[test]
    fn counting_what_was_provided_is_no_change_of_a_memory() {
        let bench = Bench::new();
        let memory = bench.write(MemoryPlace::Global, "Storage", "sqlite", true);
        let gone = MemoryId::new("gone").unwrap();
        bench.memories.count_provided(&[memory.id.clone(), gone]);
        bench.memories.search(None, None, "sqlite", 10).unwrap();
        bench.chosen("1", "sqlite");
        let counted = bench.product.memory(&memory.id).unwrap();
        assert_eq!(counted.provided_count, 1);
        assert!(counted.last_provided_at.is_some());
        assert_eq!(
            (counted.revision, counted.updated_at),
            (memory.revision, memory.updated_at)
        );
        // The user can still change it from what is on the screen.
        bench.change(&memory, MemoryChange::SetState(MemoryState::Disabled));
        assert_eq!(bench.product.memory(&memory.id).unwrap().provided_count, 1);
    }

    #[test]
    fn a_log_tells_which_memories_were_provided() {
        let bench = Bench::new();
        let place = MemoryPlace::Project(project("p1"));
        let title = "Storage (project): sqlite";
        let memory = bench.write(place, title, "Use wal\n- [global] no: title", true);
        let injections = memory_injections(&bench.choose("1", "hello", None, &[]));
        let read = |source_kind: &str, source_id: &str, text: &str| {
            let provenance = ContextProvenance::new("any", source_kind, source_id, "7");
            provided_memories(&provenance, text)
        };
        let of = |it: &AgentMessageContextInjection| read(&it.source_kind, &it.source_id, &it.text);
        assert_eq!(injections.len(), 3);
        assert_eq!(of(&injections[0]), []);
        assert_eq!(of(&injections[2]), []);
        let provided = ProvidedMemory {
            id: memory.id.clone(),
            version: 1,
            reason: MemoryReason::Always,
            text: memory.content.text,
        };
        assert_eq!(
            of(&injections[1]),
            [TimelineRecalledMemory {
                scope: "project".into(),
                title: title.into(),
                provided: Some(provided),
            }]
        );
        assert_eq!(read(&injections[1].source_kind, "", "damaged"), []);
    }

    #[test]
    fn extraction_adds_what_is_new_and_leaves_the_rest_alone() {
        let bench = Bench::new();
        let place = || MemoryPlace::Project(project("p1"));
        let rule = "Always use npm for frontend workspace builds";
        let npm = bench.write(place(), "Packages", rule, true);
        let off = bench.write(place(), "Trees", "Our stack uses retained trees", true);
        let off = bench.change(&off, MemoryChange::SetState(MemoryState::Disabled));

        let added = bench.extract("Never use npm for frontend workspace builds.");
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].origin, MemoryAuthor::AutoExtracted);
        assert!(!added[0].always);
        assert_eq!(added[0].project_id, Some(project("p1")));
        let versions = bench
            .product
            .memory_versions(&added[0].id, None, 10)
            .unwrap();
        assert_eq!(versions.items[0].conversation_id, Some(conversation("c1")));

        assert!(
            bench
                .extract("Never use npm for frontend workspace builds")
                .is_empty()
        );
        for known in [&format!("{rule}!"), "Our stack uses retained trees."] {
            assert_eq!(extract_memories_from_turn(known, "").len(), 1);
            assert!(bench.extract(known).is_empty(), "{known}");
        }
        let unchanged = |memory: &ProductMemory| {
            assert_eq!(&bench.product.memory(&memory.id).unwrap(), memory);
        };
        unchanged(&npm);
        unchanged(&off);
    }

    #[test]
    fn extraction_skips_what_cannot_be_stored_and_keeps_the_rest() {
        let bench = Bench::new();
        let long = format!("Always use {}.", "x".repeat(MEMORY_MAX_CHARS));
        let added = bench.extract(&format!("{long} Always use the linter."));
        assert_eq!(texts(&added), ["Always use the linter"]);

        let candidate = |title: &str, content: &str| ExtractedMemoryCandidate {
            title: title.into(),
            content: content.into(),
            tags: Vec::new(),
        };
        let found = [
            candidate("", "no title"),
            candidate("Long", &"y".repeat(MEMORY_MAX_CHARS + 1)),
            candidate("Good", "Structured fact"),
        ];
        bench
            .memories
            .set_structured_extractor(Some(Arc::new(move |_: &str, _: &str| Ok(found.to_vec()))));
        assert_eq!(texts(&bench.extract("anything")), ["Structured fact"]);
    }

    #[test]
    fn directives_of_both_sides_are_found_but_not_mere_notes() {
        let found = extract_memories_from_turn(
            "Remember that we prefer bun over npm.",
            "Decision: Use SQLite WAL mode for local state.",
        );
        assert_eq!(found.len(), 2);
        assert!(found[0].content.contains("bun over npm"));
        assert!(found[1].content.contains("SQLite WAL mode"));
        assert!(
            extract_memories_from_turn(
                "Note that the server started on port 8080.",
                "Note that all tests finished.",
            )
            .is_empty()
        );
    }

    #[test]
    fn an_agent_saves_only_for_its_own_conversation_and_only_new_things() {
        let bench = Bench::new();
        let save = |input: Value| bench.call(Some("s1"), MEMORY_SAVE_TOOL_NAME, input);
        let answer = save(json!({ "title": "Style", "content": "Short answers", "tags": ["a"] }));
        let id = answer["output"]["saved"]["id"].as_str().unwrap();
        let memory = bench.product.memory(&MemoryId::new(id).unwrap()).unwrap();
        assert_eq!(memory.project_id, Some(project("p1")));
        assert_eq!(memory.origin, MemoryAuthor::Agent);
        assert!(!memory.always);

        let own = save(json!({ "title": "T", "content": "Here", "scope": "conversation" }));
        let id = own["output"]["saved"]["id"].as_str().unwrap();
        let own = bench.product.memory(&MemoryId::new(id).unwrap()).unwrap();
        assert_eq!(own.conversation_id, Some(conversation("c1")));

        // Saving again what the user switched off does not switch it on.
        let off = bench.change(&memory, MemoryChange::SetState(MemoryState::Disabled));
        let again = save(json!({ "title": "Style", "content": "Short  answers" }));
        assert_eq!(again["output"]["saved"]["id"], memory.id.as_str());
        assert_eq!(again["output"]["already_saved"], true);
        assert!(again["output"]["note"].is_string());
        assert_eq!(bench.product.memory(&memory.id).unwrap(), off);

        let count = bench.product.memories().unwrap().len();
        let too_long = "z".repeat(MEMORY_MAX_CHARS + 1);
        let refused = save(json!({ "title": "Long", "content": too_long }));
        assert!(refused["error"]["message"].is_string());
        for session in [None, Some("unknown")] {
            let input = json!({ "title": "T", "content": "C", "scope": "project" });
            let refused = bench.call(session, MEMORY_SAVE_TOOL_NAME, input);
            assert!(refused["error"]["message"].is_string());
        }
        for gone in ["memory.update", "memory.delete"] {
            let input = json!({ "id": memory.id, "content": "taken over" });
            let refused = bench.call(Some("s1"), gone, input);
            assert!(refused["error"]["message"].is_string());
        }
        assert_eq!(bench.product.memories().unwrap().len(), count);
    }

    #[test]
    fn an_agent_finds_only_what_applies_in_its_conversation() {
        let bench = Bench::new();
        let place = |id| MemoryPlace::Project(project(id));
        bench.write(place("p1"), "Storage", "sqlite one", false);
        let theirs = bench.write(place("p2"), "Storage", "sqlite two", false);
        let find = || {
            let input = json!({ "query": "sqlite" });
            let answer = bench.call(Some("s1"), MEMORY_SEARCH_TOOL_NAME, input);
            let found = answer["output"]["memories"].as_array().unwrap().clone();
            found
                .iter()
                .map(|memory| memory["content"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(find(), ["sqlite one"]);
        let everywhere = MemoryPatch {
            place: Some(MemoryPlace::Global),
            ..MemoryPatch::default()
        };
        bench.change(&theirs, MemoryChange::Edit(everywhere));
        assert_eq!(find(), ["sqlite one", "sqlite two"]);
    }
}
