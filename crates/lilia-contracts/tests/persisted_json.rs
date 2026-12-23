//! JSON that installed clients send and existing homes store. Its keys must survive renames.

use lilia_contracts::{
    AgentDebugObservation, ArtifactProjection, AutomationSignalEnvelope, BrowserTabRestoration,
    ChatContextUsage, ChatConversationReference, MemoryTurnInjection, PendingProjection,
    TimelineProjectionEvent, TodoProjection,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

fn load<T: Serialize + DeserializeOwned>(stored: Value) -> T {
    let value: T = serde_json::from_value(stored.clone()).expect("stored JSON loads");
    assert_eq!(serde_json::to_value(&value).expect("serialize"), stored);
    value
}

#[test]
fn conversation_scoped_contracts_keep_their_json() {
    let tab: BrowserTabRestoration = load(json!({
        "scope": { "projectId": "project-1", "taskId": "task-1", "tabId": "tab-1" },
        "url": "https://example.test/"
    }));
    assert_eq!(tab.scope.project_id.as_str(), "project-1");
    assert_eq!(tab.scope.conversation_id.as_str(), "task-1");
    assert_eq!(tab.scope.tab_id, "tab-1");

    let reference: ChatConversationReference = load(json!({
        "taskId": "task-1",
        "title": "Design",
        "route": "/projects/project-1/tasks/task-1",
        "projectId": "project-1",
        "projectName": "Lilia"
    }));
    assert_eq!(reference.conversation_id, "task-1");
    assert_eq!(reference.project_id.as_deref(), Some("project-1"));

    let usage: ChatContextUsage = load(json!({
        "taskId": "task-1",
        "backend": "native-agentkit",
        "usedTokens": 4096,
        "limitTokens": 8192,
        "usedPercent": 50.0,
        "source": "native-agentkit",
        "updatedAt": 100,
        "unavailableReason": "offline"
    }));
    assert_eq!(usage.conversation_id, "task-1");

    let injection: MemoryTurnInjection = load(json!({
        "taskId": "task-1",
        "turnId": "turn-1",
        "turnSequence": 3,
        "memoryIds": ["memory-1"],
        "baseline": "memory-0"
    }));
    assert_eq!(injection.conversation_id, "task-1");
    assert_eq!(injection.turn_id, "turn-1");

    let signal: AutomationSignalEnvelope = load(json!({
        "id": "signal-1",
        "kind": "agentEvent",
        "projectId": "project-1",
        "taskId": "task-1",
        "backend": "native-agentkit",
        "eventKind": "turnCompleted",
        "automationRunId": "run-1",
        "payload": { "ok": true },
        "createdAt": 1
    }));
    assert_eq!(signal.conversation_id.as_deref(), Some("task-1"));
    assert_eq!(signal.automation_run_id.as_deref(), Some("run-1"));
}

#[test]
fn projections_keep_their_json() {
    let event: TimelineProjectionEvent = load(json!({
        "id": "event-1",
        "taskId": "task-1",
        "agentSession": "session-1",
        "sequence": 3,
        "turnId": "turn-1",
        "kind": "message",
        "status": "completed",
        "title": "Reply",
        "summary": "Done",
        "payload": { "text": "Done" },
        "projected": true
    }));
    assert_eq!(event.conversation_id.as_str(), "task-1");

    let artifact: ArtifactProjection = load(json!({
        "id": "artifact-row-1",
        "taskId": "task-1",
        "agentSession": "session-1",
        "sequence": 4,
        "turnId": "turn-1",
        "artifactId": "artifact-1",
        "mediaType": "image/png",
        "summary": "Screenshot",
        "kind": "image",
        "sizeBytes": 10,
        "contentHash": "abc",
        "contentRef": { "path": "a.png" },
        "provenance": "tool",
        "status": "available"
    }));
    assert_eq!(artifact.conversation_id.as_str(), "task-1");

    let todo: TodoProjection = load(json!({
        "id": "todo-row-1",
        "taskId": "task-1",
        "agentSession": "session-1",
        "sequence": 5,
        "turnId": "turn-1",
        "todoId": "todo-1",
        "revision": 2,
        "items": [{ "content": "Step" }]
    }));
    assert_eq!(todo.conversation_id.as_str(), "task-1");

    let pending: PendingProjection = load(json!({
        "id": "pending-row-1",
        "taskId": "task-1",
        "agentSession": "session-1",
        "sequence": 6,
        "turnId": "turn-1",
        "requestId": "request-1",
        "kind": "approval",
        "status": "open",
        "prompt": "Run it?",
        "actionRevision": 1,
        "payload": { "tool": "terminal.exec" }
    }));
    assert_eq!(pending.conversation_id.as_str(), "task-1");
}

#[test]
fn debug_observations_keep_their_json() {
    let mut stored = serde_json::to_value(AgentDebugObservation::default()).unwrap();
    stored["activeTaskId"] = json!("task-1");
    stored["taskCount"] = json!(2);
    let observation: AgentDebugObservation = load(stored);
    assert_eq!(observation.active_conversation_id, "task-1");
    assert_eq!(observation.task_count, 2);
}
