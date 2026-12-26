//! The plugins as the host loads them.

use std::sync::Arc;

use lilia_contracts::{ConversationId, Project, ProjectId};
use lilia_plugin_project::{
    CONTEXT_PROVIDER_ID, TASK_TOOL_PROTOCOL, TaskScope, TaskTools, context_plugin, tools_plugin,
};
use lilia_product::ProductService;
use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentPermissionMode, AgentToolExecuteRequest,
    ContextProviderRequest, ContextProviderResult,
};
use mutsuki_runtime_contracts::{
    BatchEntry, BatchPayload, DispatchLane, OrderingRequirement, RunnerContext, RunnerResult, Task,
    TaskLeaseId, WorkBatch, WorkResourcePlan,
};
use mutsuki_runtime_sdk::PluginBuilder;
use serde_json::{Value, json};

fn run(plugin: PluginBuilder, protocol: &str, payload: Value) -> RunnerResult {
    let mut runner = plugin.build().runners.pop().unwrap();
    let task = Task::new("task-1", protocol, payload);
    let batch = WorkBatch {
        batch_id: "batch-1".into(),
        tick_id: "tick-1".into(),
        batch_key: runner.descriptor().runner_id.to_string().into(),
        entries: vec![BatchEntry {
            entry_id: task.task_id.as_str().into(),
            task_id: task.task_id.clone(),
            trace_id: None,
            parent_id: None,
            payload_index: 0,
            resource_requirement_indices: Vec::new(),
            cancel_index: Some(0),
            deadline_tick: None,
            priority: 0,
            lane: DispatchLane::Normal,
            ordering: OrderingRequirement::None,
        }],
        payload: BatchPayload::from_local_tasks(vec![task]),
        resource_plan: WorkResourcePlan::empty(),
        task_leases: Vec::new(),
    };
    let context = RunnerContext::new(1, 1, "executor-1", None::<TaskLeaseId>, "invoke-1");
    let mut done = runner.run_batch(context, batch).unwrap();
    done.results.pop().unwrap().result.unwrap()
}

#[test]
fn tools_and_context_answer_through_their_runners() {
    let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
    let project = ProjectId::new("p-1").unwrap();
    store
        .upsert_project(&Project::new(project.clone(), "Project").unwrap())
        .unwrap();
    let scope = TaskScope {
        project_id: project,
        conversation_id: ConversationId::new("c-1").unwrap(),
        task_id: None,
    };
    let tools = TaskTools {
        service: Arc::new(ProductService::new(store)),
        scopes: Arc::new(move |_: &str| Ok(Some(scope.clone()))),
        commits: Arc::new(|_| None),
    };

    let request = AgentToolExecuteRequest {
        call_id: Some("call-1".into()),
        name: "task.list".into(),
        input: json!({}),
        session_id: Some("session-1".into()),
        approval: None,
        context: None,
        permission_mode: AgentPermissionMode::Ask,
    };
    let listed = run(
        tools_plugin(tools.clone()),
        TASK_TOOL_PROTOCOL,
        serde_json::to_value(request).unwrap(),
    );
    assert_eq!(listed.events[0].payload["total"], 0);

    let request = ContextProviderRequest {
        session_id: "session-1".into(),
        turn_id: "turn-1".into(),
        provider_id: CONTEXT_PROVIDER_ID.into(),
        input: Value::Null,
        query: None,
    };
    let collected = run(
        context_plugin(tools),
        AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
        serde_json::to_value(request).unwrap(),
    );
    let output: ContextProviderResult = serde_json::from_value(collected.output.unwrap()).unwrap();
    assert_eq!(output.provider_id, CONTEXT_PROVIDER_ID);
    assert_eq!(collected.events[0].payload["items"], json!([]));
}
