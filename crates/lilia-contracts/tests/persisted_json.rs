//! JSON that installed clients send and existing homes store. Its keys must survive renames.

use lilia_contracts::{
    AutomationSignalEnvelope, BrowserTabRestoration, ChatContextUsage, ChatConversationReference,
    MemoryTurnInjection,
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
    assert_eq!(tab.scope.task_id.as_str(), "task-1");
    assert_eq!(tab.scope.tab_id, "tab-1");

    let reference: ChatConversationReference = load(json!({
        "taskId": "task-1",
        "title": "Design",
        "route": "/projects/project-1/tasks/task-1",
        "projectId": "project-1",
        "projectName": "Lilia"
    }));
    assert_eq!(reference.task_id, "task-1");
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
    assert_eq!(usage.task_id, "task-1");

    let injection: MemoryTurnInjection = load(json!({
        "taskId": "task-1",
        "turnId": "turn-1",
        "turnSequence": 3,
        "memoryIds": ["memory-1"],
        "baseline": "memory-0"
    }));
    assert_eq!(injection.task_id, "task-1");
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
    assert_eq!(signal.task_id.as_deref(), Some("task-1"));
    assert_eq!(signal.automation_run_id.as_deref(), Some("run-1"));
}
