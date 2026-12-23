//! JSON that existing homes and scripts hold. Its keys must survive renames.

use lilia_harness::{
    AutomationRunRecord, AutomationRunStatus, AutomationSpec, ContextCompactionReport,
    LiliaPermissionMode, MemoryRecord, MemoryScope, MemorySource, PreparedConversationTurn,
    SaveAutomationInput, SaveMemoryInput,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

fn load<T: Serialize + DeserializeOwned>(stored: Value) -> T {
    let value: T = serde_json::from_value(stored.clone()).expect("stored JSON loads");
    assert_eq!(serde_json::to_value(&value).expect("serialize"), stored);
    value
}

#[test]
fn conversation_scoped_records_keep_their_json() {
    let spec: AutomationSpec = load(json!({
        "id": "auto-1",
        "name": "Nightly",
        "prompt": "Summarize",
        "interval_secs": 60,
        "cron_expr": "0 3 * * *",
        "timezone": "UTC",
        "permission_mode": "auto_edit",
        "cost_limit_cents": 150,
        "project_id": "project-1",
        "task_id": "task-1",
        "enabled": true,
        "version": 2,
        "last_run_at_ms": 10,
        "next_run_at_ms": 20
    }));
    assert_eq!(spec.project_id.as_deref(), Some("project-1"));
    assert_eq!(spec.conversation_id.as_deref(), Some("task-1"));
    assert_eq!(spec.permission_mode, Some(LiliaPermissionMode::AutoEdit));

    let input: SaveAutomationInput = load(json!({
        "id": "auto-1",
        "name": "Nightly",
        "prompt": "Summarize",
        "interval_secs": 60,
        "cron_expr": "0 3 * * *",
        "permission_mode": "bypass",
        "cost_limit_cents": 150,
        "project_id": "project-1",
        "task_id": "task-1",
        "enabled": false
    }));
    assert_eq!(input.conversation_id.as_deref(), Some("task-1"));

    let run: AutomationRunRecord = load(json!({
        "run_id": "run-1",
        "automation_id": "auto-1",
        "task_id": "task-1",
        "status": "waiting",
        "run_status": "waiting_approval",
        "started_at_ms": 1,
        "finished_at_ms": 2,
        "summary": "Waiting",
        "error": "none"
    }));
    assert_eq!(run.conversation_id.as_deref(), Some("task-1"));
    assert_eq!(run.run_status, AutomationRunStatus::WaitingApproval);

    let memory: MemoryRecord = load(json!({
        "id": "memory-1",
        "scope": "conversation",
        "project_id": "project-1",
        "task_id": "task-1",
        "title": "Style",
        "content": "Short answers",
        "tags": ["style"],
        "source": "auto_extracted",
        "created_at_ms": 1,
        "updated_at_ms": 2,
        "last_accessed_at": 3,
        "hit_count": 4
    }));
    assert_eq!(memory.scope, MemoryScope::Conversation);
    assert_eq!(
        serde_json::from_value::<MemoryScope>(json!("task")).unwrap(),
        MemoryScope::Conversation,
        "homes and scripts from before the split"
    );
    assert_eq!(memory.conversation_id.as_deref(), Some("task-1"));
    assert_eq!(memory.source, MemorySource::AutoExtracted);

    let input: SaveMemoryInput = load(json!({
        "id": "memory-1",
        "scope": "conversation",
        "project_id": "project-1",
        "task_id": "task-1",
        "title": "Style",
        "content": "Short answers",
        "tags": ["style"],
        "source": "manual"
    }));
    assert_eq!(input.conversation_id.as_deref(), Some("task-1"));

    let turn: PreparedConversationTurn = load(json!({
        "task_id": "task-1",
        "session_id": "session-1",
        "prompt": "Continue",
        "parts": [{ "kind": "text", "text": "Continue" }],
        "user_turn_index": 2
    }));
    assert_eq!(turn.conversation_id.as_str(), "task-1");
    assert_eq!(turn.parts.len(), 1);

    let report: ContextCompactionReport = load(json!({
        "task_id": "task-1",
        "source_session_id": "session-1",
        "compacted_session_id": "session-2",
        "compacted": true,
        "summarized_turns": 3,
        "preserved_turns": 2,
        "original_message_count": 10,
        "compacted_message_count": 5,
        "original_estimated_tokens": 1000,
        "compacted_estimated_tokens": 400,
        "summary": "Earlier work"
    }));
    assert_eq!(report.conversation_id.as_str(), "task-1");
    assert_eq!(report.compacted_session_id, "session-2");
}
