//! Product projection contracts for AgentKit events (#46 / #56).
//!
//! Timeline / Todo / Artifact / Pending rows here are product projections, not
//! Agent Runtime facts. Desktop SQLite may mirror timeline rows as a UI cache
//! only — never as the execution / recovery fact source.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};

use crate::{AgentSessionRef, TaskId};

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
    pub task_id: TaskId,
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

/// Stable keyset cursor for task timeline pagination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineProjectionCursor {
    pub sequence: u64,
    pub event_id: String,
}

/// One chronological task timeline page read from the product projection store.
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
    pub task_id: TaskId,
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
    pub task_id: TaskId,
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
    pub task_id: TaskId,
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
