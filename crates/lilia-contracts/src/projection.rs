//! Product projection contracts for AgentKit events (#46 / #56).
//!
//! Timeline / Todo / Artifact / Pending rows here are product projections, not
//! Agent Runtime facts. Desktop SQLite may mirror timeline rows as a UI cache
//! only — never as the execution / recovery fact source.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};

use crate::{AgentSessionRef, ConversationId, MemoryId};

/// Checked-in timeline normalization & display contract.
pub const TIMELINE_CONTRACT_JSON: &str = include_str!("../contracts/timeline-contract.json");

/// Product timeline projection store id (payload / diagnostics).
pub const PRODUCT_TIMELINE_STORE_ID: &str = "lilia-storage";

/// Marker value: Desktop SQLite row is a rebuildable UI cache of product projection.
pub const TIMELINE_UI_CACHE_KIND: &str = "desktop-sqlite-ui-cache";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineDisplayLimits {
    pub title: usize,
    pub summary: usize,
    pub detail: usize,
    pub inline: usize,
    pub short: usize,
    pub tiny: usize,
    pub one_line: usize,
    pub error_summary: usize,
    pub todo_item: usize,
    pub todo_step: usize,
    pub path_preview: usize,
    pub ask_user_header: usize,
    pub ask_user_question_preview: usize,
    pub allowed_prompt: usize,
    pub plan_text: usize,
    pub command_inline_threshold: usize,
    pub file_change_path: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelinePayloadPolicy {
    pub max_depth: usize,
    pub reserved_keys: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineContract {
    pub agent_timeline_running_statuses: Vec<String>,
    pub agent_timeline_terminal_statuses: Vec<String>,
    pub timeline_status_aliases: BTreeMap<String, String>,
    pub default_timeline_status: String,
    pub agent_timeline_action_kind_by_event_kind: BTreeMap<String, String>,
    pub agent_timeline_tool_window_kinds: Vec<String>,
    pub display_text_limits: TimelineDisplayLimits,
    pub payload: TimelinePayloadPolicy,
}

pub fn timeline_contract() -> &'static TimelineContract {
    static CONTRACT: OnceLock<TimelineContract> = OnceLock::new();
    CONTRACT.get_or_init(|| {
        serde_json::from_str(TIMELINE_CONTRACT_JSON).expect("timeline-contract.json must be valid")
    })
}

/// Normalizes a raw status string per `timeline-contract.json` aliases and defaults.
pub fn normalize_timeline_status(status: &str) -> String {
    let contract = timeline_contract();
    let trimmed = status.trim();
    if trimmed.is_empty() {
        return contract.default_timeline_status.clone();
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(mapped) = contract.timeline_status_aliases.get(&lower) {
        return mapped.clone();
    }
    lower
}

pub fn is_running_timeline_status(status: &str) -> bool {
    let lower = status.trim().to_ascii_lowercase();
    timeline_contract()
        .agent_timeline_running_statuses
        .iter()
        .any(|s| s == &lower)
}

pub fn is_terminal_timeline_status(status: &str) -> bool {
    let lower = status.trim().to_ascii_lowercase();
    timeline_contract()
        .agent_timeline_terminal_statuses
        .iter()
        .any(|s| s == &lower)
}

pub fn timeline_action_kind_for_event(kind: &str) -> Option<&'static str> {
    timeline_contract()
        .agent_timeline_action_kind_by_event_kind
        .get(kind.trim())
        .map(String::as_str)
}

pub fn is_tool_window_kind(kind: &str) -> bool {
    let trimmed = kind.trim();
    timeline_contract()
        .agent_timeline_tool_window_kinds
        .iter()
        .any(|k| k == trimmed)
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, appending `…` when clipped.
pub fn truncate_timeline_text(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Strips `payload.reservedKeys` and bounds recursion to `payload.maxDepth` per `timeline-contract.json`.
pub fn sanitize_timeline_payload(value: JsonValue) -> JsonValue {
    let policy = &timeline_contract().payload;
    sanitize_value_depth(value, 0, policy.max_depth, &policy.reserved_keys)
}

fn sanitize_value_depth(
    value: JsonValue,
    depth: usize,
    max_depth: usize,
    reserved_keys: &[String],
) -> JsonValue {
    if depth >= max_depth {
        return match value {
            JsonValue::Null | JsonValue::Bool(_) | JsonValue::Number(_) | JsonValue::String(_) => {
                value
            }
            JsonValue::Array(arr) => JsonValue::String(format!("[{} items]", arr.len())),
            JsonValue::Object(obj) => JsonValue::String(format!("{{{} keys}}", obj.len())),
        };
    }
    match value {
        JsonValue::Array(arr) => JsonValue::Array(
            arr.into_iter()
                .map(|item| sanitize_value_depth(item, depth + 1, max_depth, reserved_keys))
                .collect(),
        ),
        JsonValue::Object(obj) => {
            let mut filtered = Map::new();
            for (k, v) in obj {
                if reserved_keys.iter().any(|rk| rk == &k) {
                    continue;
                }
                filtered.insert(
                    k,
                    sanitize_value_depth(v, depth + 1, max_depth, reserved_keys),
                );
            }
            JsonValue::Object(filtered)
        }
        scalar => scalar,
    }
}

/// Product-facing approval decision (Core/Client never import AgentKit wire DTOs).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductApprovalDecision {
    pub session_id: String,
    pub turn_id: String,
    pub action_id: String,
    pub version: u64,
    /// `true` = approve and execute tool; `false` = deny and stop tool.
    pub approved: bool,
}

/// Stable product projection identity derived from AgentKit session + sequence.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectionEventId(String);

impl ProjectionEventId {
    pub fn from_session_sequence(session_id: &str, sequence: u64) -> Self {
        Self(format!("{session_id}:{sequence}"))
    }

    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Product timeline projection row. Does not embed Agent Runtime private state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineProjectionEvent {
    pub id: ProjectionEventId,
    #[serde(rename = "taskId")]
    pub conversation_id: ConversationId,
    pub agent_session: AgentSessionRef,
    pub sequence: u64,
    pub turn_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub title: String,
    pub summary: Option<String>,
    pub payload: JsonValue,
    /// True when this row was produced by replaying AgentKit events.
    pub projected: bool,
}

/// Classified semantic kind for timeline process steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineStepKind {
    Thinking,
    Run,
    Read,
    Edit,
    Search,
    Web,
    Agent,
    Plan,
    Todo,
    Ask,
    Tool,
    FileChange,
    Context,
    /// The design principles a turn worked with.
    Principles,
    Usage,
    Status,
    Error,
    #[default]
    Note,
}

impl TimelineStepKind {
    pub fn classify(kind: &str, tool: Option<&str>, status: &str) -> Self {
        let step = match kind {
            "reasoning" | "thinking" => Self::Thinking,
            "command" | "terminal" => Self::Run,
            "subagent" => Self::Agent,
            "plan" => Self::Plan,
            "todo_list" | "todo" => Self::Todo,
            "file_change" => Self::FileChange,
            "coding" => tool.map(Self::from_tool).unwrap_or(Self::Edit),
            "workspace" | "context" | "icl" | "memory" | "rules" | "skills" => Self::Context,
            "browser" | "web" | "web_search" | "web_fetch" => Self::Web,
            "usage" => Self::Usage,
            "turn_state" | "cancelled" | "status" => Self::Status,
            "question" | "ask_user" | "interaction" | "approval" => Self::Ask,
            "tool" | "tool_call" | "tool_result" | "ptc" | "creator" => {
                tool.map(Self::from_tool).unwrap_or(Self::Tool)
            }
            "error" | "failed" => Self::Error,
            _ => Self::Note,
        };
        if normalize_timeline_status(status) == "error" && step == Self::Note {
            Self::Error
        } else {
            step
        }
    }

    pub fn from_tool(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        let has = |needles: &[&str]| {
            words
                .iter()
                .any(|word| needles.iter().any(|needle| word.starts_with(needle)))
        };
        if has(&["delegate", "subagent", "agent"]) {
            Self::Agent
        } else if has(&["todo"]) {
            Self::Todo
        } else if has(&["plan"]) {
            Self::Plan
        } else if has(&["ask", "question", "elicit", "approval", "interaction"]) {
            Self::Ask
        } else if has(&["context", "memory", "skill", "rule"]) {
            Self::Context
        } else if has(&["fetch", "web", "browser", "url", "http"]) {
            Self::Web
        } else if has(&["edit", "write", "patch", "replace", "create", "apply"]) {
            Self::Edit
        } else if has(&["grep", "glob", "search", "find", "list", "ls"]) {
            Self::Search
        } else if has(&["read", "view", "open", "cat"]) {
            Self::Read
        } else if has(&["bash", "shell", "exec", "command", "run", "terminal"]) {
            Self::Run
        } else {
            Self::Tool
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Thinking => "思考",
            Self::Run => "运行",
            Self::Read => "读取",
            Self::Edit => "修改",
            Self::Search => "搜索",
            Self::Web => "抓取网页",
            Self::Agent => "调用子代理",
            Self::Plan => "制定计划",
            Self::Todo => "更新待办",
            Self::Ask => "提问",
            Self::Tool => "调用工具",
            Self::FileChange => "修改文件",
            Self::Context => "上下文",
            Self::Principles => "设计原则",
            Self::Usage => "用量",
            Self::Status => "执行状态",
            Self::Error => "发生错误",
            Self::Note => "事件",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thinking => "thinking",
            Self::Run => "run",
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Search => "search",
            Self::Web => "web",
            Self::Agent => "agent",
            Self::Plan => "plan",
            Self::Todo => "todo",
            Self::Ask => "ask",
            Self::Tool => "tool",
            Self::FileChange => "file_change",
            Self::Context => "context",
            Self::Principles => "principles",
            Self::Usage => "usage",
            Self::Status => "status",
            Self::Error => "error",
            Self::Note => "note",
        }
    }

    pub fn from_key(value: &str) -> Self {
        match value {
            "thinking" => Self::Thinking,
            "run" => Self::Run,
            "read" => Self::Read,
            "edit" => Self::Edit,
            "search" => Self::Search,
            "web" => Self::Web,
            "agent" => Self::Agent,
            "plan" => Self::Plan,
            "todo" => Self::Todo,
            "ask" => Self::Ask,
            "tool" => Self::Tool,
            "file_change" => Self::FileChange,
            "context" => Self::Context,
            "principles" => Self::Principles,
            "usage" => Self::Usage,
            "status" => Self::Status,
            "error" => Self::Error,
            _ => Self::Note,
        }
    }

    /// Maps this step kind onto `timeline-contract.json` event/tool window kind keys.
    pub fn contract_kind(self) -> &'static str {
        match self {
            Self::Thinking => "thinking",
            Self::Run => "command",
            Self::Read => "file_read",
            Self::Edit | Self::FileChange => "file_change",
            Self::Search => "search",
            Self::Web => "web_fetch",
            Self::Agent => "subagent",
            Self::Plan => "plan",
            Self::Todo => "todo_list",
            Self::Ask => "ask_user",
            Self::Tool => "tool",
            Self::Context | Self::Principles => "context",
            Self::Usage => "usage",
            Self::Status => "status",
            Self::Error => "error",
            Self::Note => "note",
        }
    }

    /// Process steps fold into a group when consecutive; the others stay standalone.
    pub fn is_process(self) -> bool {
        !matches!(self, Self::Error | Self::Ask | Self::Principles)
    }
}

/// High-level timeline entry role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimelineRole {
    User,
    Reply,
    Step(TimelineStepKind),
    Group,
}

impl TimelineRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Reply => "reply",
            Self::Step(_) => "step",
            Self::Group => "group",
        }
    }

    pub fn step_kind(self) -> Option<TimelineStepKind> {
        match self {
            Self::Step(kind) => Some(kind),
            _ => None,
        }
    }

    pub fn from_parts(role_kind: &str, step_kind: &str) -> Self {
        match role_kind {
            "user" => Self::User,
            "reply" => Self::Reply,
            "group" => Self::Group,
            _ => Self::Step(TimelineStepKind::from_key(step_kind)),
        }
    }

    pub fn is_step(self) -> bool {
        matches!(self, Self::Step(_) | Self::Group)
    }

    pub fn is_user(self) -> bool {
        matches!(self, Self::User)
    }

    pub fn is_reply(self) -> bool {
        matches!(self, Self::Reply)
    }
}

/// Execution/display tone of a timeline entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineTone {
    #[default]
    Settled,
    Running,
    Waiting,
    Failed,
}

impl TimelineTone {
    pub fn from_status(status: &str) -> Self {
        match status {
            "running" | "started" | "in_progress" | "streaming" | "starting" => Self::Running,
            "pending" | "requires_action" | "waiting" | "waiting_approval" | "queued" => {
                Self::Waiting
            }
            "failed" | "error" | "cancelled" | "interrupted" => Self::Failed,
            _ => Self::Settled,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Settled => "settled",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Failed => "failed",
        }
    }

    pub fn from_key(value: &str) -> Self {
        match value {
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "failed" => Self::Failed,
            _ => Self::Settled,
        }
    }
}

/// A memory that a turn was given, as it was then.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineRecalledMemory {
    pub scope: String,
    pub title: String,
    /// `None` in logs of older versions, which do not name the memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provided: Option<ProvidedMemory>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvidedMemory {
    pub id: MemoryId,
    pub version: u32,
    pub reason: MemoryReason,
    pub text: String,
}

/// Why a turn was given a memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryReason {
    Always,
    /// It has words in common with the message.
    Matched,
}

/// A design principle that a turn worked with, as it was then.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineUsedPrinciple {
    pub title: String,
    pub version: u32,
}

/// A file of the user's editor that was sent along with a message.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineAttachedFile {
    pub path: String,
    /// First and last selected line, counted from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<(u32, u32)>,
    /// The unsaved changes of the file were included.
    #[serde(default)]
    pub unsaved: bool,
    /// Something of the file was too long to include.
    #[serde(default)]
    pub omitted: bool,
    /// The unsaved changes could not be told, because the saved file is binary or unreadable.
    #[serde(default)]
    pub unreadable: bool,
}

/// Strongly typed display payload embedded in [`TimelineProjectionEvent::payload`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineDisplayPayload {
    pub role: TimelineRole,
    pub tone: TimelineTone,
    pub detail: String,
    pub markdown: String,
    pub can_expand: bool,
    pub can_retry: bool,
    pub can_copy: bool,
    pub can_branch: bool,
    pub key_node: bool,
    pub user_turn_index: Option<usize>,
    pub recalled_memories: Vec<TimelineRecalledMemory>,
    pub used_principles: Vec<TimelineUsedPrinciple>,
    pub attached_files: Vec<TimelineAttachedFile>,
}

impl TimelineDisplayPayload {
    /// Serializes display fields into the canonical camelCase JSON payload object.
    pub fn to_json_object(&self) -> Map<String, JsonValue> {
        let mut payload = Map::new();
        payload.insert(
            String::from("role"),
            JsonValue::String(self.role.as_str().to_owned()),
        );
        if let Some(step_kind) = self.role.step_kind() {
            payload.insert(
                String::from("stepKind"),
                JsonValue::String(step_kind.as_str().to_owned()),
            );
        }
        payload.insert(
            String::from("tone"),
            JsonValue::String(self.tone.as_str().to_owned()),
        );
        if !self.detail.is_empty() || self.role.is_step() {
            payload.insert(
                String::from("detail"),
                JsonValue::String(self.detail.clone()),
            );
        }
        payload.insert(
            String::from("markdown"),
            JsonValue::String(self.markdown.clone()),
        );
        payload.insert(String::from("canExpand"), JsonValue::Bool(self.can_expand));
        payload.insert(String::from("canRetry"), JsonValue::Bool(self.can_retry));
        payload.insert(String::from("canCopy"), JsonValue::Bool(self.can_copy));
        payload.insert(String::from("canBranch"), JsonValue::Bool(self.can_branch));
        payload.insert(String::from("keyNode"), JsonValue::Bool(self.key_node));
        if let Some(turn_idx) = self.user_turn_index {
            payload.insert(String::from("userTurnIndex"), JsonValue::from(turn_idx));
        }
        if !self.recalled_memories.is_empty() {
            payload.insert(
                String::from("recalledMemories"),
                serde_json::to_value(&self.recalled_memories)
                    .unwrap_or(JsonValue::Array(Vec::new())),
            );
        }
        if !self.used_principles.is_empty() {
            payload.insert(
                String::from("usedPrinciples"),
                serde_json::to_value(&self.used_principles).unwrap_or(JsonValue::Array(Vec::new())),
            );
        }
        if !self.attached_files.is_empty() {
            payload.insert(
                String::from("attachedFiles"),
                serde_json::to_value(&self.attached_files).unwrap_or(JsonValue::Array(Vec::new())),
            );
        }
        payload
    }

    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(self.to_json_object())
    }

    /// Parses strongly typed display payload from a [`TimelineProjectionEvent`],
    /// preserving legacy fallback derivation rules when optional keys are absent.
    pub fn from_projection_event(event: &TimelineProjectionEvent) -> Self {
        let payload = event.payload.as_object();
        let payload_str = |key: &str| {
            payload
                .and_then(|map| map.get(key))
                .and_then(|val| val.as_str())
        };
        let payload_bool = |key: &str| {
            payload
                .and_then(|map| map.get(key))
                .and_then(|val| val.as_bool())
        };
        let role_kind = payload_str("role").unwrap_or(match event.kind.as_str() {
            "user_message" => "user",
            "assistant_message" => "reply",
            _ => "step",
        });
        let step_kind = payload_str("stepKind").unwrap_or("");
        let role = TimelineRole::from_parts(role_kind, step_kind);
        let tone = payload_str("tone")
            .map(TimelineTone::from_key)
            .unwrap_or_else(|| TimelineTone::from_status(&event.status));
        let detail = payload_str("detail")
            .map(str::to_owned)
            .unwrap_or_else(|| event.summary.clone().unwrap_or_default());
        let markdown = payload_str("markdown").unwrap_or("").to_owned();
        let has_body = !markdown.trim().is_empty();
        let can_expand = payload_bool("canExpand").unwrap_or(false);
        let is_error_step = role == TimelineRole::Step(TimelineStepKind::Error);
        let is_user_row = role.is_user();
        let can_retry =
            (!is_user_row && payload_bool("canRetry").unwrap_or(false)) || is_error_step;
        let can_copy = payload_bool("canCopy").unwrap_or(has_body);
        let can_branch = payload_bool("canBranch").unwrap_or(false);
        let key_node = payload_bool("keyNode")
            .unwrap_or(matches!(role, TimelineRole::User | TimelineRole::Reply));
        let user_turn_index = payload
            .and_then(|map| map.get("userTurnIndex"))
            .and_then(|val| val.as_u64())
            .map(|idx| idx as usize);
        let recalled_memories = payload
            .and_then(|map| map.get("recalledMemories"))
            .and_then(|val| val.as_array())
            .into_iter()
            .flatten()
            .filter_map(|item| serde_json::from_value(item.clone()).ok())
            .collect();
        let used_principles = payload
            .and_then(|map| map.get("usedPrinciples"))
            .and_then(|val| serde_json::from_value(val.clone()).ok())
            .unwrap_or_default();
        let attached_files = payload
            .and_then(|map| map.get("attachedFiles"))
            .and_then(|val| serde_json::from_value(val.clone()).ok())
            .unwrap_or_default();

        Self {
            role,
            tone,
            detail,
            markdown,
            can_expand,
            can_retry,
            can_copy,
            can_branch,
            key_node,
            user_turn_index,
            recalled_memories,
            used_principles,
            attached_files,
        }
    }
}

/// Stable keyset cursor for conversation timeline pagination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineProjectionCursor {
    pub sequence: u64,
    pub event_id: String,
}

/// One chronological conversation timeline page read from the product projection store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineProjectionPage {
    pub events: Vec<TimelineProjectionEvent>,
    pub before_cursor: Option<TimelineProjectionCursor>,
    pub has_more_before: bool,
}

/// Artifact product projection (refs + metadata only; no unbounded blobs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactProjection {
    pub id: String,
    #[serde(rename = "taskId")]
    pub conversation_id: ConversationId,
    pub agent_session: AgentSessionRef,
    pub sequence: u64,
    pub turn_id: Option<String>,
    pub artifact_id: String,
    pub media_type: String,
    pub summary: String,
    pub kind: Option<String>,
    pub size_bytes: Option<u64>,
    pub content_hash: Option<String>,
    /// ResourceRef / materialized path JSON — never large content bodies.
    pub content_ref: Option<JsonValue>,
    pub provenance: Option<String>,
    pub status: String,
}

/// Agent Todo list projection (run checklist; not Product Task).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoProjection {
    pub id: String,
    #[serde(rename = "taskId")]
    pub conversation_id: ConversationId,
    pub agent_session: AgentSessionRef,
    pub sequence: u64,
    pub turn_id: Option<String>,
    pub todo_id: String,
    pub revision: u64,
    pub items: JsonValue,
}

/// Pending interaction / approval product projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingProjectionStatus {
    Open,
    Resolved,
    Expired,
    Cancelled,
    Stale,
}

/// Pending approval/question/plan-decision projection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingProjection {
    pub id: String,
    #[serde(rename = "taskId")]
    pub conversation_id: ConversationId,
    pub agent_session: AgentSessionRef,
    pub sequence: u64,
    pub turn_id: Option<String>,
    pub request_id: String,
    pub kind: String,
    pub status: PendingProjectionStatus,
    pub prompt: Option<String>,
    pub action_revision: Option<u64>,
    pub payload: JsonValue,
}

/// Application command produced by the integration projector (no DB writes).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TimelineProjectionCommand {
    UpsertTimelineEvent {
        event: TimelineProjectionEvent,
    },
    UpsertArtifact {
        artifact: ArtifactProjection,
    },
    UpsertTodo {
        todo: TodoProjection,
    },
    UpsertPending {
        pending: PendingProjection,
    },
    ResolvePending {
        session_id: String,
        request_id: String,
        status: PendingProjectionStatus,
        sequence: u64,
        response: JsonValue,
    },
    SkipUnknown {
        session_id: String,
        sequence: u64,
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn timeline_contract_normalizes_statuses_and_sanitizes_payload() {
        let contract = timeline_contract();
        assert_eq!(contract.display_text_limits.title, 200);
        assert_eq!(normalize_timeline_status("completed"), "success");
        assert_eq!(normalize_timeline_status("failed"), "error");
        assert_eq!(normalize_timeline_status("in_progress"), "running");
        assert_eq!(normalize_timeline_status(""), "info");
        assert!(is_running_timeline_status("running"));
        assert!(is_terminal_timeline_status("completed"));
        assert_eq!(
            timeline_action_kind_for_event("plan"),
            Some("plan_approval")
        );
        assert!(is_tool_window_kind("command"));

        let sanitized = sanitize_timeline_payload(json!({
            "taskId": "secret-reserved",
            "thinking": "strip-me",
            "nested": { "a": { "b": { "c": { "d": { "e": "too-deep" } } } } },
            "ok": true
        }));
        assert!(sanitized.get("taskId").is_none());
        assert!(sanitized.get("thinking").is_none());
        assert_eq!(sanitized["ok"], true);
    }
}
