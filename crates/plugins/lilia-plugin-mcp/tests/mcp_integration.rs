use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lilia_plugin_mcp::{
    InMemoryCredentialResolver, MCP_TOOL_PROTOCOL, McpConfigScope, McpConfigStore, McpError,
    McpManager, McpServerConfig, McpTransportConfig, PLUGIN_ID, TOOL_GET_PROMPT, TOOL_LIST_PROMPTS,
    TOOL_LIST_RESOURCES, TOOL_READ_RESOURCE, parse_sse_jsonrpc_response, tool_descriptors,
    tools_plugin,
};
use mutsuki_agent_contracts::{
    AgentPermissionMode, AgentToolApproval, AgentToolExecuteRequest, PermissionDecision,
    PermissionDecisionKind, PermissionRequest, ToolSideEffect, ToolTargetPayloadMode,
};
use mutsuki_runtime_contracts::{
    BatchEntry, BatchPayload, DispatchLane, OrderingRequirement, RunnerContext, RunnerResult, Task,
    WorkBatch, WorkResourcePlan,
};
use serde_json::{Value, json};
use tempfile::tempdir;

fn work_batch(runner_id: &str, task: Task) -> WorkBatch {
    WorkBatch {
        batch_id: format!("batch-{}", task.task_id).into(),
        tick_id: "tick-1".into(),
        batch_key: runner_id.into(),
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
    }
}

fn run_single_task(
    runner: &mut Box<dyn mutsuki_runtime_sdk::Runner>,
    task: Task,
) -> mutsuki_runtime_sdk::RuntimeResult<RunnerResult> {
    let runner_id = runner.descriptor().runner_id.to_string();
    let batch = work_batch(&runner_id, task);
    let ctx = RunnerContext::new(
        1,
        1,
        "executor-1",
        None::<mutsuki_runtime_contracts::TaskLeaseId>,
        "invoke-1",
    );
    let completion = runner.run_batch(ctx, batch).expect("run_batch succeeds");
    let entry = completion
        .results
        .into_iter()
        .next()
        .expect("single task completion");
    match (entry.result, entry.error) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => Err(mutsuki_runtime_sdk::RuntimeFailure::new(error)),
        other => panic!("unexpected completion state: {other:?}"),
    }
}

fn external_write_approval(
    tool: &str,
    session_id: &str,
    turn_id: &str,
    call_id: &str,
    version: u64,
    decision: PermissionDecisionKind,
) -> AgentToolApproval {
    AgentToolApproval {
        request: PermissionRequest {
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            action_id: call_id.to_owned(),
            tool: tool.to_owned(),
            side_effect: ToolSideEffect::ExternalWrite,
            summary: format!("Execute MCP tool {tool}"),
            version,
        },
        decision: PermissionDecision {
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            action_id: call_id.to_owned(),
            version,
            decision,
        },
    }
}

#[test]
fn config_store_merges_global_and_project_overrides_and_supports_crud() {
    let home = tempdir().expect("home tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    let store = McpConfigStore::new(home.path(), Some(workspace.path().to_path_buf()));

    let mut global_a = McpServerConfig::http("docs", "https://global.example.com/mcp");
    global_a.timeout_ms = 12_000;
    let global_b = McpServerConfig::stdio("local-fs", "echo", vec!["hello".into()]);
    store
        .upsert_server(McpConfigScope::Global, global_a)
        .expect("upsert global docs");
    store
        .upsert_server(McpConfigScope::Global, global_b)
        .expect("upsert global local-fs");

    assert!(store.global_config_path().exists());

    // Project overrides `docs` URL and adds `repo-only`.
    let mut project_override = McpServerConfig::http("docs", "https://project.example.com/mcp");
    project_override.timeout_ms = 25_000;
    store
        .upsert_server(McpConfigScope::Project, project_override)
        .expect("upsert project override");
    let project_extra = McpServerConfig::stdio("repo-only", "my-mcp", vec![]);
    let merged = store
        .upsert_server(McpConfigScope::Project, project_extra)
        .expect("upsert project extra");

    assert!(store.project_config_path().unwrap().exists());
    assert_eq!(merged.len(), 3);
    let docs = merged.iter().find(|s| s.name == "docs").expect("docs");
    assert_eq!(docs.scope, McpConfigScope::Project);
    assert_eq!(docs.timeout_ms, 25_000);
    assert!(matches!(
        &docs.transport,
        McpTransportConfig::Http { url, .. } if url == "https://project.example.com/mcp"
    ));

    // Disable & re-enable
    let disabled = store
        .set_server_enabled(McpConfigScope::Global, "local-fs", false)
        .expect("disable local-fs");
    assert!(!disabled.enabled);

    // Remove project override -> global `docs` resurfaces cleanly.
    assert!(
        store
            .remove_server(McpConfigScope::Project, "docs")
            .expect("remove project docs")
    );
    let after_remove = store.load_merged().expect("load merged");
    let docs_after = after_remove
        .iter()
        .find(|s| s.name == "docs")
        .expect("global docs back");
    assert_eq!(docs_after.scope, McpConfigScope::Global);
    assert_eq!(docs_after.timeout_ms, 12_000);

    // Reject raw API secret in auth_credential_key
    let mut bad = McpServerConfig::http("bad-auth", "https://api.example.com/mcp");
    if let McpTransportConfig::Http {
        auth_credential_key,
        ..
    } = &mut bad.transport
    {
        *auth_credential_key = Some("sk-raw-secret-never-allowed".into());
    }
    let err = store
        .upsert_server(McpConfigScope::Global, bad)
        .unwrap_err();
    assert_eq!(err.code(), "mcp.credential_error");
}

#[test]
fn sse_parser_ignores_comments_and_notifications_and_matches_id() {
    let sse = concat!(
        ": keepalive\n",
        "event: message\n",
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":50}}\n",
        "\n",
        "event: message\n",
        "data: {\"jsonrpc\":\"2.0\",\n",
        "data: \"id\":7,\"result\":{\"ok\":true}}\n",
        "\n",
    );
    let resp = parse_sse_jsonrpc_response(sse, 7).expect("parse sse");
    assert_eq!(resp.id, Some(json!(7)));
    assert_eq!(resp.result, Some(json!({ "ok": true })));
}

#[test]
fn loopback_http_sse_mcp_server_end_to_end_and_mutsuki_approval_gating() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    listener
        .set_nonblocking(true)
        .expect("set nonblocking listener");

    let stop = Arc::new(AtomicBool::new(false));
    let observed_headers = Arc::new(Mutex::new(Vec::<(String, BTreeMap<String, String>)>::new()));
    let delete_received = Arc::new(AtomicBool::new(false));

    let server_stop = Arc::clone(&stop);
    let server_headers = Arc::clone(&observed_headers);
    let server_delete = Arc::clone(&delete_received);

    let server_thread = std::thread::spawn(move || {
        while !server_stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    if let Some((method, headers, body)) = read_http_request(&mut stream) {
                        server_headers
                            .lock()
                            .unwrap()
                            .push((method.clone(), headers.clone()));

                        if method == "DELETE" {
                            server_delete.store(true, Ordering::Release);
                            let resp = "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes());
                            continue;
                        }

                        // Verify auth token on every POST
                        if headers.get("authorization").map(String::as_str)
                            != Some("Bearer secret-mcp-token-99")
                        {
                            let body = r#"{"error":"unauthorized"}"#;
                            let resp = format!(
                                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            continue;
                        }

                        let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                        let rpc_method = req["method"].as_str().unwrap_or("");
                        let id = req.get("id").cloned();

                        if id.is_none() {
                            // Notification (notifications/initialized)
                            let resp = "HTTP/1.1 202 Accepted\r\nMcp-Session-Id: sess-http-42\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes());
                            continue;
                        }

                        let id_val = id.unwrap();
                        match rpc_method {
                            "initialize" => {
                                let payload = json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {
                                        "protocolVersion": "2025-03-26",
                                        "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                                        "serverInfo": { "name": "loopback-sse-mcp", "version": "1.2.3" }
                                    }
                                })
                                .to_string();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-http-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                            "tools/list" => {
                                // Respond over real SSE with an interleaved notification before result.
                                assert_eq!(
                                    headers.get("mcp-session-id").map(String::as_str),
                                    Some("sess-http-42")
                                );
                                let notif = json!({
                                    "jsonrpc": "2.0",
                                    "method": "notifications/message",
                                    "params": { "level": "info", "data": "listing tools" }
                                });
                                let result = json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {
                                        "tools": [
                                            {
                                                "name": "add_numbers",
                                                "description": "Add two integers",
                                                "inputSchema": {
                                                    "type": "object",
                                                    "required": ["a", "b"],
                                                    "properties": {
                                                        "a": { "type": "integer" },
                                                        "b": { "type": "integer" }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                });
                                let sse = format!(
                                    ": stream start\nevent: message\ndata: {notif}\n\nevent: message\ndata: {result}\n\n"
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-http-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    sse.len(),
                                    sse
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                            "tools/call" => {
                                let args = &req["params"]["arguments"];
                                let sum = args["a"].as_i64().unwrap_or(0)
                                    + args["b"].as_i64().unwrap_or(0);
                                let payload = json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {
                                        "content": [{ "type": "text", "text": format!("sum={sum}") }],
                                        "structuredContent": { "sum": sum },
                                        "isError": false
                                    }
                                })
                                .to_string();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-http-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                            "resources/list" => {
                                let payload = json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {
                                        "resources": [{
                                            "uri": "mem://guide",
                                            "name": "Guide",
                                            "mimeType": "text/markdown"
                                        }]
                                    }
                                })
                                .to_string();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                            "resources/read" => {
                                let uri = req["params"]["uri"].as_str().unwrap_or("");
                                let payload = json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {
                                        "contents": [{
                                            "uri": uri,
                                            "mimeType": "text/markdown",
                                            "text": format!("# Resource {uri}\nhello from resource")
                                        }]
                                    }
                                })
                                .to_string();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                            "prompts/list" => {
                                let result = json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {
                                        "prompts": [{
                                            "name": "summarize",
                                            "description": "Summarize topic",
                                            "arguments": [{ "name": "topic", "required": true }]
                                        }]
                                    }
                                });
                                let sse = format!("data: {result}\n\n");
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    sse.len(),
                                    sse
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                            "prompts/get" => {
                                let name = req["params"]["name"].as_str().unwrap_or("");
                                let topic = req["params"]["arguments"]["topic"]
                                    .as_str()
                                    .unwrap_or("default");
                                let payload = json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {
                                        "description": format!("Prompt {name}"),
                                        "messages": [{
                                            "role": "user",
                                            "content": {
                                                "type": "text",
                                                "text": format!("Please summarize {topic}")
                                            }
                                        }]
                                    }
                                })
                                .to_string();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                            other => {
                                let payload = json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "error": { "code": -32601, "message": format!("unknown method {other}") }
                                })
                                .to_string();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let home = tempdir().expect("home tempdir");
    let store = McpConfigStore::new(home.path(), None);
    let mut headers = BTreeMap::new();
    headers.insert("X-Client".into(), "LiliaCode-Test".into());
    let server_cfg = McpServerConfig {
        name: "remote-sse".into(),
        transport: McpTransportConfig::Http {
            url: format!("http://{addr}/mcp"),
            headers,
            auth_credential_key: Some("mcp.remote-sse.token".into()),
            auth_header: None,
            auth_scheme: None,
        },
        enabled: true,
        timeout_ms: 5_000,
        requires_approval: true,
        scope: McpConfigScope::Global,
        legacy_sse: false,
    };
    store
        .upsert_server(McpConfigScope::Global, server_cfg)
        .expect("save http mcp server");

    let creds = Arc::new(
        InMemoryCredentialResolver::new()
            .with_secret("mcp.remote-sse.token", "secret-mcp-token-99"),
    );
    let manager = Arc::new(McpManager::with_credentials(store, creds));
    let status = manager
        .connect_server("remote-sse")
        .expect("connect http/sse mcp server");
    assert!(status.connected);
    assert_eq!(status.tool_names, vec!["mcp.remote-sse.add_numbers"]);
    assert_eq!(status.resource_count, 1);
    assert_eq!(status.prompt_count, 1);
    assert_eq!(
        status.server_info.as_ref().map(|i| i.name.as_str()),
        Some("loopback-sse-mcp")
    );

    // Check resources/list, resources/read, prompts/list, and prompts/get directly
    let resources = manager
        .list_resources("remote-sse")
        .expect("list_resources");
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].uri, "mem://guide");

    let resource_read = manager
        .read_resource("remote-sse", "mem://guide")
        .expect("read_resource");
    assert_eq!(
        resource_read["contents"][0]["text"],
        "# Resource mem://guide\nhello from resource"
    );

    let prompts = manager.list_prompts("remote-sse").expect("list_prompts");
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].name, "summarize");

    let prompt_get = manager
        .get_prompt("remote-sse", "summarize", Some(json!({ "topic": "rust" })))
        .expect("get_prompt");
    assert_eq!(prompt_get["description"], "Prompt summarize");
    assert_eq!(
        prompt_get["messages"][0]["content"]["text"],
        "Please summarize rust"
    );

    // Check Mutsuki descriptor properties (server tool + built-in read_resource, get_prompt, list_resources, list_prompts)
    let descriptors = tool_descriptors(&manager);
    assert_eq!(descriptors.len(), 5);
    assert_eq!(descriptors[0].name, "mcp.remote-sse.add_numbers");
    assert_eq!(descriptors[0].side_effect, ToolSideEffect::ExternalWrite);
    assert!(descriptors[0].requires_approval);
    assert_eq!(
        descriptors[0].target_payload_mode,
        ToolTargetPayloadMode::ExecutionRequest
    );
    assert_eq!(descriptors[0].target_protocol_id, MCP_TOOL_PROTOCOL);
    assert_eq!(descriptors[1].name, TOOL_READ_RESOURCE);
    assert_eq!(descriptors[1].side_effect, ToolSideEffect::ExternalRead);
    assert!(!descriptors[1].requires_approval);
    assert_eq!(descriptors[2].name, TOOL_GET_PROMPT);
    assert_eq!(descriptors[2].side_effect, ToolSideEffect::ExternalRead);
    assert!(!descriptors[2].requires_approval);
    assert_eq!(descriptors[3].name, TOOL_LIST_RESOURCES);
    assert_eq!(descriptors[3].side_effect, ToolSideEffect::ExternalRead);
    assert!(!descriptors[3].requires_approval);
    assert_eq!(descriptors[4].name, TOOL_LIST_PROMPTS);
    assert_eq!(descriptors[4].side_effect, ToolSideEffect::ExternalRead);
    assert!(!descriptors[4].requires_approval);

    // Execute via Mutsuki Runner plugin bridge
    let mut loaded = tools_plugin(Arc::clone(&manager)).build();
    assert_eq!(loaded.manifest.plugin_id.as_str(), PLUGIN_ID);
    let mut runner = loaded.runners.pop().expect("mcp runner");

    // 1. Unapproved blocked
    let unapproved = AgentToolExecuteRequest {
        call_id: Some("call-1".into()),
        name: "mcp.remote-sse.add_numbers".into(),
        input: json!({ "a": 19, "b": 23 }),
        session_id: Some("sess-1".into()),
        approval: None,
        context: None,
        permission_mode: AgentPermissionMode::Ask,
    };
    let err = run_single_task(
        &mut runner,
        Task::new(
            "t-unapproved",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(unapproved).unwrap(),
        ),
    )
    .unwrap_err();
    assert_eq!(err.error().code, "agent.approval_required");

    // 2. ReadOnly blocked even with approval
    let readonly = AgentToolExecuteRequest {
        call_id: Some("call-2".into()),
        name: "mcp.remote-sse.add_numbers".into(),
        input: json!({ "a": 19, "b": 23 }),
        session_id: Some("sess-1".into()),
        approval: Some(external_write_approval(
            "mcp.remote-sse.add_numbers",
            "sess-1",
            "turn-1",
            "call-2",
            1,
            PermissionDecisionKind::Approved,
        )),
        context: None,
        permission_mode: AgentPermissionMode::ReadOnly,
    };
    let err = run_single_task(
        &mut runner,
        Task::new(
            "t-readonly",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(readonly).unwrap(),
        ),
    )
    .unwrap_err();
    assert_eq!(err.error().code, "agent.permission.read_only");

    // 3. Approved succeeds
    let approved = AgentToolExecuteRequest {
        call_id: Some("call-3".into()),
        name: "mcp.remote-sse.add_numbers".into(),
        input: json!({ "a": 19, "b": 23 }),
        session_id: Some("sess-1".into()),
        approval: Some(external_write_approval(
            "mcp.remote-sse.add_numbers",
            "sess-1",
            "turn-1",
            "call-3",
            2,
            PermissionDecisionKind::Approved,
        )),
        context: None,
        permission_mode: AgentPermissionMode::Ask,
    };
    let res = run_single_task(
        &mut runner,
        Task::new(
            "t-approved",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(approved).unwrap(),
        ),
    )
    .expect("approved MCP call succeeds");
    let out = res.output.expect("output");
    assert_eq!(out["server"], "remote-sse");
    assert_eq!(out["tool"], "add_numbers");
    assert_eq!(out["is_error"], false);
    assert_eq!(out["text"], "sum=42");
    assert_eq!(out["structured_content"]["sum"], 42);

    // 4. Built-in read-only mcp.read_resource & mcp.get_prompt succeed in ReadOnly without approval
    let read_res_req = AgentToolExecuteRequest {
        call_id: Some("call-read-res".into()),
        name: TOOL_READ_RESOURCE.into(),
        input: json!({ "server": "remote-sse", "uri": "mem://guide" }),
        session_id: Some("sess-1".into()),
        approval: None,
        context: None,
        permission_mode: AgentPermissionMode::ReadOnly,
    };
    let read_res = run_single_task(
        &mut runner,
        Task::new(
            "t-read-res",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(read_res_req).unwrap(),
        ),
    )
    .expect("mcp.read_resource succeeds without approval in ReadOnly");
    let read_out = read_res.output.expect("read_resource output");
    assert_eq!(read_out["server"], "remote-sse");
    assert_eq!(read_out["uri"], "mem://guide");
    assert_eq!(
        read_out["contents"][0]["text"],
        "# Resource mem://guide\nhello from resource"
    );

    let get_prompt_req = AgentToolExecuteRequest {
        call_id: Some("call-get-prompt".into()),
        name: TOOL_GET_PROMPT.into(),
        input: json!({
            "server": "remote-sse",
            "name": "summarize",
            "arguments": { "topic": "mcp" }
        }),
        session_id: Some("sess-1".into()),
        approval: None,
        context: None,
        permission_mode: AgentPermissionMode::ReadOnly,
    };
    let prompt_res = run_single_task(
        &mut runner,
        Task::new(
            "t-get-prompt",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(get_prompt_req).unwrap(),
        ),
    )
    .expect("mcp.get_prompt succeeds without approval in ReadOnly");
    let prompt_out = prompt_res.output.expect("get_prompt output");
    assert_eq!(prompt_out["server"], "remote-sse");
    assert_eq!(prompt_out["name"], "summarize");
    assert_eq!(
        prompt_out["messages"][0]["content"]["text"],
        "Please summarize mcp"
    );

    let list_res_req = AgentToolExecuteRequest {
        call_id: Some("call-list-res".into()),
        name: TOOL_LIST_RESOURCES.into(),
        input: json!({ "server": "remote-sse" }),
        session_id: Some("sess-1".into()),
        approval: None,
        context: None,
        permission_mode: AgentPermissionMode::ReadOnly,
    };
    let list_res = run_single_task(
        &mut runner,
        Task::new(
            "t-list-res",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(list_res_req).unwrap(),
        ),
    )
    .expect("mcp.list_resources succeeds");
    let list_res_out = list_res.output.expect("list_resources output");
    assert_eq!(list_res_out["resources"][0]["uri"], "mem://guide");

    let list_prompts_req = AgentToolExecuteRequest {
        call_id: Some("call-list-prompts".into()),
        name: TOOL_LIST_PROMPTS.into(),
        input: json!({ "server": "remote-sse" }),
        session_id: Some("sess-1".into()),
        approval: None,
        context: None,
        permission_mode: AgentPermissionMode::ReadOnly,
    };
    let list_prompts = run_single_task(
        &mut runner,
        Task::new(
            "t-list-prompts",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(list_prompts_req).unwrap(),
        ),
    )
    .expect("mcp.list_prompts succeeds");
    let list_prompts_out = list_prompts.output.expect("list_prompts output");
    assert_eq!(list_prompts_out["prompts"][0]["name"], "summarize");

    // 5. Missing call_id must be rejected even when approval is supplied
    let missing_call_id = AgentToolExecuteRequest {
        call_id: None,
        name: "mcp.remote-sse.add_numbers".into(),
        input: json!({ "a": 1, "b": 2 }),
        session_id: Some("sess-1".into()),
        approval: Some(external_write_approval(
            "mcp.remote-sse.add_numbers",
            "sess-1",
            "turn-1",
            "call-missing",
            3,
            PermissionDecisionKind::Approved,
        )),
        context: None,
        permission_mode: AgentPermissionMode::Ask,
    };
    let err = run_single_task(
        &mut runner,
        Task::new(
            "t-missing-call-id",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(missing_call_id).unwrap(),
        ),
    )
    .unwrap_err();
    assert_eq!(err.error().code, "agent.approval.invalid_binding");

    // Shutdown sends HTTP DELETE with Mcp-Session-Id
    manager.disconnect_server("remote-sse").expect("disconnect");
    assert!(delete_received.load(Ordering::Acquire));

    // Verify custom header was sent
    let recorded = observed_headers.lock().unwrap();
    assert!(recorded.iter().any(
        |(m, h)| m == "POST" && h.get("x-client").map(String::as_str) == Some("LiliaCode-Test")
    ));

    stop.store(true, Ordering::Release);
    let _ = server_thread.join();
}

#[test]
fn real_stdio_child_process_mcp_server_end_to_end() {
    let fixture_dir = tempdir().expect("fixture tempdir");
    let server_bin = compile_stdio_mcp_fixture(fixture_dir.path());

    let home = tempdir().expect("home tempdir");
    let store = McpConfigStore::new(home.path(), None);
    let mut env = BTreeMap::new();
    env.insert("LILIA_MCP_ALLOWED".into(), "visible-value".into());
    let server_cfg = McpServerConfig {
        name: "local-stdio".into(),
        transport: McpTransportConfig::Stdio {
            command: server_bin.to_string_lossy().into_owned(),
            args: Vec::new(),
            env,
            cwd: None,
        },
        enabled: true,
        timeout_ms: 4_000,
        requires_approval: true,
        scope: McpConfigScope::Global,
        legacy_sse: false,
    };
    store
        .upsert_server(McpConfigScope::Global, server_cfg)
        .expect("save stdio server");

    let manager = Arc::new(McpManager::new(store));
    let status = manager
        .connect_server("local-stdio")
        .expect("connect real stdio mcp server");
    assert!(status.connected);
    assert_eq!(
        status.server_info.as_ref().map(|i| i.name.as_str()),
        Some("rust-stdio-fixture")
    );
    assert!(
        status
            .tool_names
            .contains(&"mcp.local-stdio.echo".to_owned())
    );
    assert!(
        status
            .tool_names
            .contains(&"mcp.local-stdio.check_env".to_owned())
    );
    assert!(
        status
            .tool_names
            .contains(&"mcp.local-stdio.slow".to_owned())
    );
    assert_eq!(status.resource_count, 1);
    assert_eq!(status.prompt_count, 1);

    // Call echo tool through Mutsuki Runner with approval
    let mut loaded = tools_plugin(Arc::clone(&manager)).build();
    let mut runner = loaded.runners.pop().expect("runner");
    let req = AgentToolExecuteRequest {
        call_id: Some("stdio-call-1".into()),
        name: "mcp.local-stdio.echo".into(),
        input: json!({ "message": "hello-stdio" }),
        session_id: Some("sess-stdio".into()),
        approval: Some(external_write_approval(
            "mcp.local-stdio.echo",
            "sess-stdio",
            "turn-1",
            "stdio-call-1",
            1,
            PermissionDecisionKind::Approved,
        )),
        context: None,
        permission_mode: AgentPermissionMode::Ask,
    };
    let res = run_single_task(
        &mut runner,
        Task::new(
            "t-stdio-echo",
            MCP_TOOL_PROTOCOL,
            serde_json::to_value(req).unwrap(),
        ),
    )
    .expect("stdio echo succeeds");
    assert_eq!(res.output.expect("out")["text"], "echo:hello-stdio");

    // Verify configured env var arrived cleanly and host secret keys are filtered out
    let env_res = manager
        .call_namespaced_tool("mcp.local-stdio.check_env", json!({}))
        .expect("check_env succeeds");
    assert_eq!(env_res.joined_text(), "LILIA_MCP_ALLOWED=visible-value");

    let mut overrides = BTreeMap::new();
    overrides.insert("EXPLICIT_MCP_VAR".into(), "ok".into());
    let filtered = lilia_plugin_mcp::filtered_stdio_environment(&overrides);
    assert_eq!(
        filtered.get("EXPLICIT_MCP_VAR").map(String::as_str),
        Some("ok")
    );
    assert!(
        filtered
            .keys()
            .all(|k| !k.to_ascii_uppercase().contains("API_KEY")
                && !k.to_ascii_uppercase().contains("SECRET")
                && !k.to_ascii_uppercase().starts_with("OPENAI_"))
    );

    // Verify resources/list, resources/read, prompts/list, and prompts/get over stdio
    let resources = manager
        .list_resources("local-stdio")
        .expect("stdio resources");
    assert_eq!(resources[0].uri, "file:///fixture.txt");
    let stdio_resource = manager
        .read_resource("local-stdio", "file:///fixture.txt")
        .expect("stdio read_resource");
    assert_eq!(stdio_resource["contents"][0]["text"], "fixture-body");

    let prompts = manager.list_prompts("local-stdio").expect("stdio prompts");
    assert_eq!(prompts[0].name, "greet");
    let stdio_prompt = manager
        .get_prompt("local-stdio", "greet", None)
        .expect("stdio get_prompt");
    assert_eq!(
        stdio_prompt["messages"][0]["content"]["text"],
        "hello-prompt"
    );

    // Verify timeout enforcement on slow tool (set short timeout server)
    let short_cfg = McpServerConfig {
        name: "local-slow".into(),
        transport: McpTransportConfig::Stdio {
            command: server_bin.to_string_lossy().into_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
        },
        enabled: true,
        timeout_ms: 250,
        requires_approval: false,
        scope: McpConfigScope::Global,
        legacy_sse: false,
    };
    manager
        .upsert_server(McpConfigScope::Global, short_cfg)
        .expect("upsert short timeout server");
    manager
        .connect_server("local-slow")
        .expect("connect slow server");
    let timeout_err = manager
        .call_namespaced_tool("mcp.local-slow.slow", json!({}))
        .unwrap_err();
    assert!(
        matches!(timeout_err, McpError::Timeout { .. }),
        "expected Timeout, got {timeout_err:?}"
    );

    manager.shutdown_all();
}

fn compile_stdio_mcp_fixture(dir: &Path) -> PathBuf {
    let src_path = dir.join("mcp_stdio_fixture.rs");
    let bin_name = if cfg!(windows) {
        "mcp_stdio_fixture.exe"
    } else {
        "mcp_stdio_fixture"
    };
    let bin_path = dir.join(bin_name);
    let source = r#"
use std::io::{self, BufRead, Write};
use std::thread;
use std::time::Duration;

fn extract_id(line: &str) -> Option<String> {
    let key = "\"id\":";
    let start = line.find(key)? + key.len();
    let rest = line[start..].trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    if end == 0 { None } else { Some(rest[..end].to_owned()) }
}

fn extract_str_field(line: &str, field: &str) -> Option<String> {
    let key = format!("\"{field}\":\"");
    let start = line.find(&key)? + key.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let Some(id) = extract_id(trimmed) else { continue };
        let response = if trimmed.contains("\"method\":\"initialize\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{{\"tools\":{{}},\"resources\":{{}},\"prompts\":{{}}}},\"serverInfo\":{{\"name\":\"rust-stdio-fixture\",\"version\":\"0.1.0\"}}}}}}"
            )
        } else if trimmed.contains("\"method\":\"tools/list\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"tools\":[{{\"name\":\"echo\",\"description\":\"Echo message\",\"inputSchema\":{{\"type\":\"object\"}}}},{{\"name\":\"check_env\",\"description\":\"Check env\",\"inputSchema\":{{\"type\":\"object\"}}}},{{\"name\":\"slow\",\"description\":\"Sleep\",\"inputSchema\":{{\"type\":\"object\"}}}}]}}}}"
            )
        } else if trimmed.contains("\"method\":\"resources/list\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"resources\":[{{\"uri\":\"file:///fixture.txt\",\"name\":\"fixture\",\"mimeType\":\"text/plain\"}}]}}}}"
            )
        } else if trimmed.contains("\"method\":\"resources/read\"") {
            let uri = extract_str_field(trimmed, "uri").unwrap_or_default();
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"contents\":[{{\"uri\":\"{uri}\",\"mimeType\":\"text/plain\",\"text\":\"fixture-body\"}}]}}}}"
            )
        } else if trimmed.contains("\"method\":\"prompts/list\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"prompts\":[{{\"name\":\"greet\",\"description\":\"Greeting prompt\",\"arguments\":[]}}]}}}}"
            )
        } else if trimmed.contains("\"method\":\"prompts/get\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"description\":\"Greeting prompt\",\"messages\":[{{\"role\":\"user\",\"content\":{{\"type\":\"text\",\"text\":\"hello-prompt\"}}}}]}}}}"
            )
        } else if trimmed.contains("\"method\":\"tools/call\"") {
            if trimmed.contains("\"name\":\"slow\"") {
                thread::sleep(Duration::from_millis(1200));
                format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"slept\"}}],\"isError\":false}}}}")
            } else if trimmed.contains("\"name\":\"check_env\"") {
                let val = std::env::var("LILIA_MCP_ALLOWED").unwrap_or_else(|_| "MISSING".into());
                format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"LILIA_MCP_ALLOWED={val}\"}}],\"isError\":false}}}}")
            } else {
                let msg = extract_str_field(trimmed, "message").unwrap_or_default();
                format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"echo:{msg}\"}}],\"isError\":false}}}}")
            }
        } else {
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}")
        };
        let _ = writeln!(stdout, "{response}");
        let _ = stdout.flush();
    }
}
"#;
    std::fs::write(&src_path, source).expect("write fixture rs");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let output = Command::new(&rustc)
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke rustc for stdio fixture");
    assert!(
        output.status.success(),
        "rustc failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    bin_path
}

fn read_http_request(
    stream: &mut std::net::TcpStream,
) -> Option<(String, BTreeMap<String, String>, String)> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).ok()? == 0 {
        return None;
    }
    let method = request_line.split_whitespace().next()?.to_owned();
    let mut headers = BTreeMap::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }
    let mut body_bytes = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body_bytes).ok()?;
    }
    let body = String::from_utf8_lossy(&body_bytes).into_owned();
    Some((method, headers, body))
}

#[test]
fn read_only_hint_annotation_classifies_mcp_tool_as_external_read() {
    use lilia_plugin_mcp::{McpToolDefinition, descriptor_for_mcp_tool};

    let read_tool = McpToolDefinition {
        name: "search_docs".into(),
        description: Some("Read-only doc search".into()),
        input_schema: json!({ "type": "object", "properties": {} }),
        annotations: Some(json!({ "readOnlyHint": true })),
    };
    let read_desc = descriptor_for_mcp_tool("docs", &read_tool, true);
    assert_eq!(read_desc.side_effect, ToolSideEffect::ExternalRead);
    assert!(!read_desc.requires_approval);

    let write_tool = McpToolDefinition {
        name: "create_issue".into(),
        description: Some("Mutating issue creation".into()),
        input_schema: json!({ "type": "object", "properties": {} }),
        annotations: Some(json!({ "readOnlyHint": false })),
    };
    let write_desc = descriptor_for_mcp_tool("docs", &write_tool, true);
    assert_eq!(write_desc.side_effect, ToolSideEffect::ExternalWrite);
    assert!(write_desc.requires_approval);
}

#[test]
fn workspace_dot_mcp_json_and_env_var_expansion_work() {
    let home = tempdir().expect("home");
    let workspace = tempdir().expect("workspace");
    unsafe {
        std::env::set_var("LILIA_TEST_MCP_TOKEN", "tok-abc-123");
        std::env::set_var("LILIA_TEST_MCP_ARG", "--verbose");
    }
    std::fs::write(
        workspace.path().join(".mcp.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "ws-stdio": {
                    "command": "echo-mcp",
                    "args": ["${LILIA_TEST_MCP_ARG}", "${LILIA_UNSET_ARG:-fallback}"],
                    "env": {
                        "API_TOKEN": "${LILIA_TEST_MCP_TOKEN}"
                    }
                },
                "ws-sse": {
                    "transport": "sse",
                    "url": "https://mcp.example.com/sse",
                    "headers": {
                        "Authorization": "Bearer ${LILIA_TEST_MCP_TOKEN}"
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let store = McpConfigStore::new(home.path(), Some(workspace.path().to_path_buf()));
    let servers = store.load_merged().expect("load merged with .mcp.json");
    assert_eq!(servers.len(), 2);

    let stdio = servers.iter().find(|s| s.name == "ws-stdio").unwrap();
    match &stdio.transport {
        McpTransportConfig::Stdio { args, env, .. } => {
            assert_eq!(args, &vec!["--verbose".to_owned(), "fallback".to_owned()]);
            assert_eq!(
                env.get("API_TOKEN").map(String::as_str),
                Some("tok-abc-123")
            );
        }
        other => panic!("expected stdio, got {other:?}"),
    }

    let sse = servers.iter().find(|s| s.name == "ws-sse").unwrap();
    assert!(sse.legacy_sse);
    match &sse.transport {
        McpTransportConfig::Http { headers, .. } => {
            assert_eq!(
                headers.get("Authorization").map(String::as_str),
                Some("Bearer tok-abc-123")
            );
        }
        other => panic!("expected http/sse, got {other:?}"),
    }

    unsafe {
        std::env::remove_var("LILIA_TEST_MCP_TOKEN");
        std::env::remove_var("LILIA_TEST_MCP_ARG");
    }
}

#[test]
fn legacy_get_sse_transport_and_session_expiry_404_reinitialize_work() {
    // Part A: legacy GET /sse -> event: endpoint -> POST 202 + SSE event: message response
    let sse_listener = TcpListener::bind("127.0.0.1:0").expect("bind legacy sse");
    let sse_addr = sse_listener.local_addr().unwrap();
    let sse_stop = Arc::new(AtomicBool::new(false));
    let sse_stop_srv = Arc::clone(&sse_stop);
    let sse_tx_holder: Arc<Mutex<Option<std::sync::mpsc::Sender<String>>>> =
        Arc::new(Mutex::new(None));
    let sse_tx_holder_srv = Arc::clone(&sse_tx_holder);

    let sse_srv = std::thread::spawn(move || {
        sse_listener.set_nonblocking(true).unwrap();
        while !sse_stop_srv.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = sse_listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let Some((method, _headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            if method == "GET" {
                let (tx, rx) = std::sync::mpsc::channel::<String>();
                *sse_tx_holder_srv.lock().unwrap() = Some(tx);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\n\r\nevent: endpoint\ndata: /messages?sid=legacy1\n\n",
                );
                let _ = stream.flush();
                let stop_stream = Arc::clone(&sse_stop_srv);
                std::thread::spawn(move || {
                    while !stop_stream.load(Ordering::Acquire) {
                        match rx.recv_timeout(Duration::from_millis(50)) {
                            Ok(event_payload) => {
                                let msg = format!("event: message\ndata: {event_payload}\n\n");
                                if stream.write_all(msg.as_bytes()).is_err() {
                                    break;
                                }
                                let _ = stream.flush();
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(_) => break,
                        }
                    }
                });
            } else if method == "POST" {
                let _ = stream.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n");
                let _ = stream.flush();
                if let Ok(req) = serde_json::from_str::<Value>(&body)
                    && let Some(id) = req.get("id").and_then(Value::as_u64)
                {
                    let method_name = req["method"].as_str().unwrap_or("");
                    let result = match method_name {
                        "initialize" => json!({
                            "protocolVersion": "2025-03-26",
                            "capabilities": {},
                            "serverInfo": { "name": "legacy-sse-srv", "version": "1.0" }
                        }),
                        "tools/list" => json!({
                            "tools": [{ "name": "ping", "description": "Ping", "inputSchema": { "type": "object" } }]
                        }),
                        "tools/call" => json!({
                            "content": [{ "type": "text", "text": "pong-sse" }],
                            "isError": false
                        }),
                        _ => json!({}),
                    };
                    let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
                    if let Some(tx) = sse_tx_holder_srv.lock().unwrap().as_ref() {
                        let _ = tx.send(resp);
                    }
                }
            }
        }
    });

    let home = tempdir().expect("home");
    let store = McpConfigStore::new(home.path(), None);
    let sse_cfg =
        McpServerConfig::sse("legacy-sse", format!("http://{sse_addr}/sse")).with_legacy_sse(true);
    let mut sse_cfg = sse_cfg;
    sse_cfg.requires_approval = false;
    store
        .upsert_server(McpConfigScope::Global, sse_cfg)
        .unwrap();
    let mgr = Arc::new(McpManager::new(store));
    let status = mgr
        .connect_server("legacy-sse")
        .expect("connect legacy sse");
    assert_eq!(status.transport_kind, "sse");
    assert_eq!(status.tool_names, vec!["mcp.legacy-sse.ping"]);
    let res = mgr
        .call_namespaced_tool("mcp.legacy-sse.ping", json!({}))
        .expect("call tool over legacy sse");
    assert_eq!(res.joined_text(), "pong-sse");
    sse_stop.store(true, Ordering::Release);
    let _ = sse_srv.join();

    // Part B: HTTP 404/410 session expiry automatically re-initializes and retries
    let exp_listener = TcpListener::bind("127.0.0.1:0").expect("bind expiry srv");
    let exp_addr = exp_listener.local_addr().unwrap();
    let exp_stop = Arc::new(AtomicBool::new(false));
    let exp_stop_srv = Arc::clone(&exp_stop);
    let init_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let init_count_srv = Arc::clone(&init_count);

    let exp_srv = std::thread::spawn(move || {
        exp_listener.set_nonblocking(true).unwrap();
        while !exp_stop_srv.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = exp_listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let Some((method, headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            if method != "POST" {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            let req: Value = serde_json::from_str(&body).unwrap_or_default();
            let method_name = req["method"].as_str().unwrap_or("");
            let id = req.get("id").cloned();
            if method_name == "initialize" {
                let n = init_count_srv.fetch_add(1, Ordering::Relaxed) + 1;
                let sid = format!("sess-gen-{n}");
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {},
                        "serverInfo": { "name": "expiry-srv", "version": "1.0" }
                    }
                })
                .to_string();
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: {sid}\r\nContent-Length: {}\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = stream.write_all(raw.as_bytes());
                continue;
            }
            if method_name == "notifications/initialized" {
                let _ = stream.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            let sid = headers
                .get("mcp-session-id")
                .map(String::as_str)
                .unwrap_or("");
            if method_name == "tools/call" && sid == "sess-gen-1" {
                // Simulate expired session with HTTP 404
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 15\r\n\r\nsession expired",
                );
                continue;
            }
            let result = match method_name {
                "tools/list" => json!({
                    "tools": [{ "name": "echo", "description": "Echo", "inputSchema": { "type": "object" } }]
                }),
                "tools/call" => json!({
                    "content": [{ "type": "text", "text": format!("ok-after-reinit:{sid}") }],
                    "isError": false
                }),
                _ => json!({}),
            };
            let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            let raw = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
                resp.len()
            );
            let _ = stream.write_all(raw.as_bytes());
        }
    });

    let home2 = tempdir().expect("home2");
    let store2 = McpConfigStore::new(home2.path(), None);
    let mut exp_cfg = McpServerConfig::http("expiry", format!("http://{exp_addr}/mcp"));
    exp_cfg.requires_approval = false;
    store2
        .upsert_server(McpConfigScope::Global, exp_cfg)
        .unwrap();
    let mgr2 = Arc::new(McpManager::new(store2));
    mgr2.connect_server("expiry").expect("connect expiry");
    let call_res = mgr2
        .call_namespaced_tool("mcp.expiry.echo", json!({}))
        .expect("call recovers from 404 session expiry");
    assert_eq!(call_res.joined_text(), "ok-after-reinit:sess-gen-2");
    assert_eq!(init_count.load(Ordering::Relaxed), 2);
    exp_stop.store(true, Ordering::Release);
    let _ = exp_srv.join();
}
