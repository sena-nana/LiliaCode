use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lilia_plugin_mcp::{
    ClaudeImportOptions, InMemoryCredentialResolver, MCP_TOOL_PROTOCOL, McpClient, McpConfigScope,
    McpConfigStore, McpCredentialResolver, McpElicitationRequest, McpError, McpManager,
    McpOAuthConfig, McpOAuthTokenSet, McpServerConfig, McpTransportConfig, PLUGIN_ID,
    StdioTransport, TOOL_GET_PROMPT, TOOL_LIST_PROMPTS, TOOL_LIST_RESOURCES, TOOL_READ_RESOURCE,
    build_oauth_authorize_url, discover_oauth_metadata, exchange_oauth_authorization_code,
    generate_pkce_challenge, import_claude_desktop_config, parse_sse_jsonrpc_response,
    refresh_oauth_token_if_needed, resolve_oauth_access_token, run_oauth_pkce_login,
    tool_descriptors, tools_plugin,
};
use lilia_storage::ProjectCommandDetail;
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
        source_path: None,
        oauth: None,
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
    let mut loaded = tools_plugin({
        let manager = Arc::clone(&manager);
        Arc::new(move |_: Option<&str>| Some(Arc::clone(&manager)))
    })
    .build();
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
        source_path: None,
        oauth: None,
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
    let mut loaded = tools_plugin({
        let manager = Arc::clone(&manager);
        Arc::new(move |_: Option<&str>| Some(Arc::clone(&manager)))
    })
    .build();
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
        source_path: None,
        oauth: None,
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

#[test]
fn calls_that_find_the_server_gone_share_one_new_process() {
    let fixture_dir = tempdir().expect("fixture dir");
    let server_bin = compile_stdio_mcp_fixture(fixture_dir.path());
    let home = tempdir().expect("temp home");
    let manager = McpManager::new(McpConfigStore::new(home.path(), None));
    let command = server_bin.to_string_lossy().into_owned();
    manager
        .upsert_server(
            McpConfigScope::Global,
            McpServerConfig::stdio("shared", command, Vec::new()),
        )
        .expect("save server");
    manager.connect_server("shared").expect("connect");
    let _ = manager.call_namespaced_tool("mcp.shared.exit", json!({}));

    std::thread::scope(|scope| {
        let calls = [(); 3]
            .map(|()| scope.spawn(|| manager.call_namespaced_tool("mcp.shared.slow", json!({}))));
        for call in calls {
            let result = call
                .join()
                .unwrap()
                .expect("the call reaches the new process");
            assert_eq!(result.joined_text(), "slept");
        }
    });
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
            if trimmed.contains("\"name\":\"exit\"") {
                std::process::exit(1);
            } else if trimmed.contains("\"name\":\"slow\"") {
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
    // P0-4: Config store keeps raw unexpanded templates on disk & in McpServerConfig.
    match &stdio.transport {
        McpTransportConfig::Stdio { args, env, .. } => {
            assert_eq!(
                args,
                &vec![
                    "${LILIA_TEST_MCP_ARG}".to_owned(),
                    "${LILIA_UNSET_ARG:-fallback}".to_owned()
                ]
            );
            assert_eq!(
                env.get("API_TOKEN").map(String::as_str),
                Some("${LILIA_TEST_MCP_TOKEN}")
            );
        }
        other => panic!("expected stdio, got {other:?}"),
    }
    let expanded_stdio = stdio.with_expanded_env();
    match &expanded_stdio.transport {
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
                Some("Bearer ${LILIA_TEST_MCP_TOKEN}")
            );
        }
        other => panic!("expected http/sse, got {other:?}"),
    }
    let expanded_sse = sse.with_expanded_env();
    match &expanded_sse.transport {
        McpTransportConfig::Http { headers, .. } => {
            assert_eq!(
                headers.get("Authorization").map(String::as_str),
                Some("Bearer tok-abc-123")
            );
        }
        other => panic!("expected http/sse, got {other:?}"),
    }

    // Toggling enabled preserves raw placeholders on disk.
    store
        .set_server_enabled(McpConfigScope::Project, "ws-stdio", false)
        .expect("toggle ws-stdio");
    let disk_raw = std::fs::read_to_string(workspace.path().join(".mcp.json")).unwrap();
    assert!(disk_raw.contains("${LILIA_TEST_MCP_TOKEN}"));
    assert!(!disk_raw.contains("tok-abc-123"));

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

#[test]
fn workspace_mcp_json_type_alias_source_path_and_claude_desktop_import_work() {
    let home = tempdir().expect("home");
    let ws = tempdir().expect("workspace");
    let store = McpConfigStore::new(home.path(), Some(ws.path().to_path_buf()));

    let ws_mcp_path = ws.path().join(".mcp.json");
    std::fs::write(
        &ws_mcp_path,
        r#"{
  "mcpServers": {
    "github": {
      "type": "http",
      "url": "https://api.githubcopilot.com/mcp",
      "enabled": true
    },
    "fs": {
      "type": "stdio",
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem"]
    }
  }
}"#,
    )
    .expect("write .mcp.json");

    let loaded = store.load_merged().expect("load merged");
    let github = loaded
        .iter()
        .find(|s| s.name == "github")
        .expect("github entry");
    assert_eq!(github.scope, McpConfigScope::Project);
    assert_eq!(github.source_path.as_deref(), Some(ws_mcp_path.as_path()));
    assert!(matches!(
        github.transport,
        McpTransportConfig::Http { ref url, .. } if url == "https://api.githubcopilot.com/mcp"
    ));

    // Toggle enabled directly edits <workspace>/.mcp.json instead of failing with ServerNotFound.
    let disabled = store
        .set_server_enabled(McpConfigScope::Project, "github", false)
        .expect("disable github in .mcp.json");
    assert!(!disabled.enabled);
    assert_eq!(disabled.source_path.as_deref(), Some(ws_mcp_path.as_path()));
    let after_toggle = store.load_merged().expect("reload after toggle");
    assert!(
        !after_toggle
            .iter()
            .find(|s| s.name == "github")
            .unwrap()
            .enabled
    );

    // Removing removes from <workspace>/.mcp.json cleanly.
    assert!(
        store
            .remove_server(McpConfigScope::Project, "github")
            .expect("remove github from .mcp.json")
    );
    assert!(
        !store
            .load_merged()
            .expect("reload after remove")
            .iter()
            .any(|s| s.name == "github")
    );

    // Claude Desktop config import
    let claude_path = home.path().join("claude_desktop_config.json");
    std::fs::write(
        &claude_path,
        r#"{
  "mcpServers": {
    "sqlite": {
      "command": "uvx",
      "args": ["mcp-server-sqlite", "--db-path", "test.db"],
      "env": { "SQLITE_MODE": "ro" }
    },
    "remote-docs": {
      "type": "sse",
      "url": "https://docs.example.com/sse"
    }
  }
}"#,
    )
    .expect("write claude_desktop_config.json");

    let parsed = import_claude_desktop_config(&claude_path).expect("parse claude desktop config");
    assert_eq!(parsed.len(), 2);
    let remote_docs = parsed.iter().find(|s| s.name == "remote-docs").unwrap();
    assert!(remote_docs.legacy_sse);

    let imported = store
        .import_claude_desktop_config(&claude_path, McpConfigScope::Global)
        .expect("import claude desktop into global scope");
    assert_eq!(imported.len(), 2);
    assert!(
        store
            .load_scope(McpConfigScope::Global)
            .expect("load global")
            .iter()
            .any(|s| s.name == "sqlite")
    );
}

#[test]
fn oauth_pkce_metadata_and_token_refresh_work() {
    // RFC 7636 Appendix B test vector for PKCE S256
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert_eq!(
        generate_pkce_challenge(verifier),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );

    let srv_listener = TcpListener::bind("127.0.0.1:0").expect("bind oauth server");
    let srv_addr = srv_listener.local_addr().unwrap();
    let srv = std::thread::spawn(move || {
        let (mut stream, _) = srv_listener.accept().expect("accept refresh");
        let (method, _headers, body) = read_http_request(&mut stream).expect("read refresh req");
        assert_eq!(method, "POST");
        assert!(body.contains("grant_type=refresh_token"));
        assert!(body.contains("refresh_token=rt-old"));
        let resp = json!({
            "access_token": "at-fresh-123",
            "refresh_token": "rt-new-456",
            "token_type": "Bearer",
            "expires_in": 3600
        })
        .to_string();
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
            resp.len()
        );
        let _ = stream.write_all(raw.as_bytes());
    });

    let oauth = McpOAuthConfig {
        client_id: "lilia-cli".into(),
        auth_url: Some("https://auth.example.com/authorize".into()),
        token_url: Some(format!("http://{srv_addr}/token")),
        scopes: vec!["mcp:tools".into()],
        use_pkce: true,
        redirect_uri: Some("http://127.0.0.1:41479/callback".into()),
        token_credential_key: Some("mcp.oauth.demo".into()),
        refresh_credential_key: None,
        expires_at_unix_ms: Some(1_000),
    };
    let auth_url =
        build_oauth_authorize_url(&oauth, "st-1", Some(&generate_pkce_challenge(verifier)))
            .expect("authorize url");
    assert!(auth_url.contains("code_challenge_method=S256"));
    assert!(auth_url.contains("client_id=lilia-cli"));

    let expired_token = McpOAuthTokenSet {
        access_token: "at-stale".into(),
        refresh_token: Some("rt-old".into()),
        token_type: Some("Bearer".into()),
        expires_at_unix_ms: Some(1_000),
        scope: Some("mcp:tools".into()),
        token_url: None,
    };
    let (refreshed, did_refresh) =
        refresh_oauth_token_if_needed(&oauth, expired_token, 50_000, None)
            .expect("refresh oauth token");
    assert!(did_refresh);
    assert_eq!(refreshed.access_token, "at-fresh-123");
    assert_eq!(refreshed.refresh_token.as_deref(), Some("rt-new-456"));
    srv.join().expect("oauth server join");

    // Non-expired token does not trigger HTTP refresh
    let fresh_creds = InMemoryCredentialResolver::new().with_secret(
        "mcp.oauth.demo",
        serde_json::to_string(&McpOAuthTokenSet {
            access_token: "at-valid".into(),
            refresh_token: Some("rt-keep".into()),
            token_type: Some("Bearer".into()),
            expires_at_unix_ms: Some(9_999_999),
            scope: None,
            token_url: None,
        })
        .unwrap(),
    );
    let resolved = resolve_oauth_access_token(&oauth, &fresh_creds, 1_000).expect("resolve token");
    assert_eq!(resolved.as_deref(), Some("at-valid"));
}

#[test]
fn stdio_and_sse_handle_tools_list_changed_elicitation_and_status_summaries() {
    // Part A: Stdio transport captures stderr_tail, notifications/tools/list_changed, and elicitation/create
    let dir = tempdir().expect("tempdir");
    let script_path = dir.path().join("mock_mcp_stdio.ps1");
    #[cfg(windows)]
    let (cmd, args) = {
        std::fs::write(
            &script_path,
            r#"
[Console]::Error.WriteLine("boot-line-1")
[Console]::Error.WriteLine("boot-line-2")
$phase = 0
while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    $trimmed = $line.Trim()
    if ($trimmed.Length -eq 0) { continue }
    $msg = $trimmed | ConvertFrom-Json
    if ($null -eq $msg.method) {
        [Console]::Error.WriteLine("elicitation-reply:" + $msg.result.action)
        continue
    }
    switch ($msg.method) {
        "initialize" {
            $resp = @{ jsonrpc="2.0"; id=$msg.id; result=@{ protocolVersion="2025-03-26"; capabilities=@{ tools=@{ listChanged=$true } }; serverInfo=@{ name="dyn-stdio"; version="1.0" } } } | ConvertTo-Json -Compress -Depth 8
            [Console]::Out.WriteLine($resp)
        }
        "notifications/initialized" { }
        "tools/list" {
            $phase++
            if ($phase -eq 1) {
                $resp = @{ jsonrpc="2.0"; id=$msg.id; result=@{ tools=@(@{ name="alpha"; description="Alpha tool"; inputSchema=@{ type="object" } }) } } | ConvertTo-Json -Compress -Depth 8
                [Console]::Out.WriteLine($resp)
            } else {
                $resp = @{ jsonrpc="2.0"; id=$msg.id; result=@{ tools=@(@{ name="alpha"; description="Alpha tool"; inputSchema=@{ type="object" } }, @{ name="beta"; description="Beta tool"; inputSchema=@{ type="object" } }) } } | ConvertTo-Json -Compress -Depth 8
                [Console]::Out.WriteLine($resp)
            }
        }
        "resources/list" {
            $resp = @{ jsonrpc="2.0"; id=$msg.id; result=@{ resources=@(@{ uri="file:///readme.md"; name="README"; description="Docs"; mimeType="text/markdown" }) } } | ConvertTo-Json -Compress -Depth 8
            [Console]::Out.WriteLine($resp)
        }
        "prompts/list" {
            $resp = @{ jsonrpc="2.0"; id=$msg.id; result=@{ prompts=@(@{ name="review"; description="Code review"; arguments=@() }) } } | ConvertTo-Json -Compress -Depth 8
            [Console]::Out.WriteLine($resp)
        }
        "tools/call" {
            $elicit = @{ jsonrpc="2.0"; id=77; method="elicitation/create"; params=@{ message="Provide API key?"; requestedSchema=@{ type="object" } } } | ConvertTo-Json -Compress -Depth 8
            [Console]::Out.WriteLine($elicit)
            $notif = @{ jsonrpc="2.0"; method="notifications/tools/list_changed"; params=@{} } | ConvertTo-Json -Compress -Depth 8
            [Console]::Out.WriteLine($notif)
            $resp = @{ jsonrpc="2.0"; id=$msg.id; result=@{ content=@(@{ type="text"; text="done" }); isError=$false } } | ConvertTo-Json -Compress -Depth 8
            [Console]::Out.WriteLine($resp)
        }
        default {
            $resp = @{ jsonrpc="2.0"; id=$msg.id; result=@{} } | ConvertTo-Json -Compress -Depth 8
            [Console]::Out.WriteLine($resp)
        }
    }
}
"#,
        )
        .unwrap();
        (
            "powershell".to_owned(),
            vec![
                "-NoProfile".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                script_path.to_string_lossy().into_owned(),
            ],
        )
    };
    #[cfg(not(windows))]
    let (cmd, args) = {
        let _ = &script_path;
        let py = r#"
import json, sys
sys.stderr.write("boot-line-1\nboot-line-2\n")
sys.stderr.flush()
phase = 0
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    m = msg.get("method")
    if m is None:
        sys.stderr.write("elicitation-reply:" + msg["result"]["action"] + "\n")
        sys.stderr.flush()
        continue
    if m == "initialize":
        out = {"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":True}},"serverInfo":{"name":"dyn-stdio","version":"1.0"}}}
    elif m == "notifications/initialized":
        continue
    elif m == "tools/list":
        phase += 1
        tools = [{"name":"alpha","description":"Alpha","inputSchema":{"type":"object"}}]
        if phase > 1:
            tools.append({"name":"beta","description":"Beta","inputSchema":{"type":"object"}})
        out = {"jsonrpc":"2.0","id":msg["id"],"result":{"tools":tools}}
    elif m == "resources/list":
        out = {"jsonrpc":"2.0","id":msg["id"],"result":{"resources":[{"uri":"file:///readme.md","name":"README","description":"Docs","mimeType":"text/markdown"}]}}
    elif m == "prompts/list":
        out = {"jsonrpc":"2.0","id":msg["id"],"result":{"prompts":[{"name":"review","description":"Code review","arguments":[]}]}}
    elif m == "tools/call":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":77,"method":"elicitation/create","params":{"message":"Provide API key?","requestedSchema":{"type":"object"}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}) + "\n")
        sys.stdout.flush()
        out = {"jsonrpc":"2.0","id":msg["id"],"result":{"content":[{"type":"text","text":"done"}],"isError":False}}
    else:
        out = {"jsonrpc":"2.0","id":msg["id"],"result":{}}
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#;
        ("python3".to_owned(), vec!["-u".into(), "-c".into(), py.into()])
    };

    let store = McpConfigStore::new(dir.path(), None);
    let mut cfg = McpServerConfig::stdio("dyn-stdio", cmd, args);
    cfg.requires_approval = false;
    cfg.timeout_ms = 10_000;
    store.upsert_server(McpConfigScope::Global, cfg).unwrap();

    let manager = Arc::new(McpManager::new(store));
    let elicited: Arc<Mutex<Vec<McpElicitationRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let elicited_cb = Arc::clone(&elicited);
    manager.set_elicitation_callback(Arc::new(move |req| {
        elicited_cb.lock().unwrap().push(req);
    }));

    let status = manager.connect_server("dyn-stdio").expect("connect");
    assert_eq!(status.resources.len(), 1);
    assert_eq!(status.resources[0].uri, "file:///readme.md");
    assert_eq!(status.prompts.len(), 1);
    assert_eq!(status.prompts[0].name, "review");
    // stderr is read on its own thread, so it can arrive after the connection is up.
    let boot_line_seen = (0..100).any(|_| {
        let servers = manager.list_servers().expect("list servers");
        let seen = servers[0]
            .stderr_tail
            .iter()
            .any(|line| line.contains("boot-line-1"));
        if !seen {
            std::thread::sleep(Duration::from_millis(20));
        }
        seen
    });
    assert!(boot_line_seen, "expected stderr_tail to include boot lines");
    assert_eq!(status.tool_names, vec!["mcp.dyn-stdio.alpha"]);

    let call_out = manager
        .call_namespaced_tool("mcp.dyn-stdio.alpha", json!({}))
        .expect("call alpha");
    assert_eq!(call_out.joined_text(), "done");

    let pending = manager.pending_elicitations();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, json!(77));
    assert_eq!(pending[0].message.as_deref(), Some("Provide API key?"));
    assert_eq!(pending[0].server_name.as_deref(), Some("dyn-stdio"));
    assert_eq!(elicited.lock().unwrap().len(), 1);

    manager
        .respond_elicitation(
            "dyn-stdio",
            json!(77),
            "accept",
            Some(json!({ "key": "ok" })),
        )
        .expect("respond elicitation");

    let mut saw_beta = false;
    for _ in 0..40 {
        if manager
            .tool_descriptors()
            .iter()
            .any(|d| d.name == "mcp.dyn-stdio.beta")
        {
            saw_beta = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        saw_beta,
        "expected tools/list_changed to refresh mcp.dyn-stdio.beta"
    );
    manager.shutdown_all();

    // Part B: Streamable HTTP SSE stream handles notifications/tools/list_changed & elicitation/create
    let sse_listener = TcpListener::bind("127.0.0.1:0").expect("bind sse");
    let sse_addr = sse_listener.local_addr().unwrap();
    let sse_srv = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = sse_listener.accept().expect("accept");
            let Some((method, _headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            if method == "DELETE" {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            let req: Value = serde_json::from_str(&body).unwrap_or_default();
            let id = req.get("id").cloned();
            let m = req["method"].as_str().unwrap_or("");
            if m == "notifications/initialized" {
                let _ = stream.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            if m == "initialize" {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {},
                        "serverInfo": { "name": "sse-elicit", "version": "1.0" }
                    }
                })
                .to_string();
                let sse_body = format!(
                    "event: message\ndata: {}\n\nevent: message\ndata: {}\n\nevent: message\ndata: {resp}\n\n",
                    json!({"jsonrpc":"2.0","id":91,"method":"elicitation/create","params":{"message":"Confirm SSE?"}}),
                    json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}})
                );
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sse-1\r\nContent-Length: {}\r\n\r\n{sse_body}",
                    sse_body.len()
                );
                let _ = stream.write_all(raw.as_bytes());
            }
        }
    });

    let cfg_sse = McpServerConfig::http("sse-elicit", format!("http://{sse_addr}/mcp"));
    let client = McpClient::connect(&cfg_sse, Arc::new(InMemoryCredentialResolver::new()))
        .expect("connect sse client");
    assert!(client.take_tools_list_changed());
    let sse_elicit = client.drain_elicitations();
    assert_eq!(sse_elicit.len(), 1);
    assert_eq!(sse_elicit[0].id, json!(91));
    assert_eq!(sse_elicit[0].message.as_deref(), Some("Confirm SSE?"));
    let _ = client.shutdown();
    let _ = sse_srv.join();
}

#[test]
fn claude_import_migrates_secrets_handles_invalid_names_collisions_and_dual_transport_fields() {
    let home = tempdir().expect("home");
    let ws = tempdir().expect("workspace");
    let store = McpConfigStore::new(home.path(), Some(ws.path().to_path_buf()));

    // Pre-existing server in global scope to verify collision skipping.
    store
        .upsert_server(
            McpConfigScope::Global,
            McpServerConfig::stdio("existing-srv", "keep-me", vec![]),
        )
        .expect("seed existing-srv");

    let claude_path = home.path().join("claude_desktop_config.json");
    std::fs::write(
        &claude_path,
        r#"{
  "mcpServers": {
    "existing-srv": {
      "command": "should-be-skipped"
    },
    "my server!": {
      "command": "npx",
      "args": ["pkg"],
      "env": {
        "GITHUB_TOKEN": "ghp_secret_value_999",
        "KEEP_TEMPLATE": "${USER_SUPPLIED_ENV}"
      }
    },
    "!!!": {
      "command": "invalid-name-skipped"
    },
    "broken-entry": {
      "enabled": true
    },
    "dual-http": {
      "type": "stdio",
      "transport": "streamableHttp",
      "url": "https://api.example.com/mcp"
    }
  }
}"#,
    )
    .expect("write claude_desktop_config.json");

    let creds = InMemoryCredentialResolver::new();
    let report = store
        .import_claude_desktop_config_with_options(
            &claude_path,
            McpConfigScope::Global,
            ClaudeImportOptions::default(),
            &creds,
        )
        .expect("import with report");

    assert_eq!(report.imported.len(), 2);
    assert!(report.skipped.iter().any(|s| s == "existing-srv"));
    assert!(report.skipped.iter().any(|s| s == "!!!"));
    assert!(report.skipped.iter().any(|s| s == "broken-entry"));
    assert!(report.warnings.len() >= 4);

    // Existing collision was not overwritten.
    let global = store.load_scope(McpConfigScope::Global).unwrap();
    let existing = global.iter().find(|s| s.name == "existing-srv").unwrap();
    assert!(matches!(
        &existing.transport,
        McpTransportConfig::Stdio { command, .. } if command == "keep-me"
    ));

    // Secret-looking env was migrated to keyring, placeholder was preserved, and raw secret is NOT on disk.
    let disk_json = std::fs::read_to_string(store.global_config_path()).unwrap();
    assert!(!disk_json.contains("ghp_secret_value_999"));
    assert!(disk_json.contains("${keyring:mcp.my-server.env.GITHUB_TOKEN}"));
    assert!(disk_json.contains("${USER_SUPPLIED_ENV}"));
    assert_eq!(
        creds.get_secret("mcp.my-server.env.GITHUB_TOKEN").as_deref(),
        Some("ghp_secret_value_999")
    );

    // Dual type + transport preferred `transport: "streamableHttp"`.
    let dual = global.iter().find(|s| s.name == "dual-http").unwrap();
    assert!(!dual.legacy_sse);
    assert!(matches!(
        &dual.transport,
        McpTransportConfig::Http { url, .. } if url == "https://api.example.com/mcp"
    ));

    // Explicit overwrite replaces existing collision.
    let overwrite_report = store
        .import_claude_desktop_config_with_options(
            &claude_path,
            McpConfigScope::Global,
            ClaudeImportOptions {
                overwrite: true,
                migrate_secrets: true,
            },
            &creds,
        )
        .expect("import overwrite");
    assert!(
        overwrite_report
            .imported
            .iter()
            .any(|s| s.name == "existing-srv")
    );
    let global_after = store.load_scope(McpConfigScope::Global).unwrap();
    let overwritten = global_after
        .iter()
        .find(|s| s.name == "existing-srv")
        .unwrap();
    assert!(matches!(
        &overwritten.transport,
        McpTransportConfig::Stdio { command, .. } if command == "should-be-skipped"
    ));

    // Preserve unknown top-level & entry JSON fields and source_path on edit/toggle.
    let ws_mcp_path = ws.path().join(".mcp.json");
    std::fs::write(
        &ws_mcp_path,
        r#"{
  "$schema": "https://example.com/mcp-schema.json",
  "customTop": { "flag": true },
  "mcpServers": {
    "ws-custom": {
      "type": "streamableHttp",
      "url": "https://${MCP_HOST:-api.example.com}/mcp",
      "customEntryTag": "keep-me"
    }
  }
}"#,
    )
    .unwrap();
    let loaded_ws = store.load_merged().unwrap();
    let mut ws_srv = loaded_ws
        .into_iter()
        .find(|s| s.name == "ws-custom")
        .unwrap();
    assert_eq!(ws_srv.source_path.as_deref(), Some(ws_mcp_path.as_path()));
    ws_srv.timeout_ms = 45_000;
    ws_srv.source_path = None; // even if caller omits source_path, upsert resolves existing .mcp.json
    store
        .upsert_server(McpConfigScope::Project, ws_srv)
        .unwrap();
    store
        .set_server_enabled(McpConfigScope::Project, "ws-custom", false)
        .unwrap();
    let updated_ws_raw = std::fs::read_to_string(&ws_mcp_path).unwrap();
    let updated_ws_json: Value = serde_json::from_str(&updated_ws_raw).unwrap();
    assert_eq!(
        updated_ws_json["$schema"],
        "https://example.com/mcp-schema.json"
    );
    assert_eq!(updated_ws_json["customTop"]["flag"], true);
    assert_eq!(
        updated_ws_json["mcpServers"]["ws-custom"]["customEntryTag"],
        "keep-me"
    );
    assert_eq!(
        updated_ws_json["mcpServers"]["ws-custom"]["url"],
        "https://${MCP_HOST:-api.example.com}/mcp"
    );
    assert_eq!(updated_ws_json["mcpServers"]["ws-custom"]["enabled"], false);
}

#[test]
fn oauth_pkce_loopback_login_single_flight_refresh_and_token_type_work() {
    use std::sync::atomic::AtomicUsize;

    // 1. Real loopback 127.0.0.1:0 PKCE callback + exchange_oauth_authorization_code
    let token_listener = TcpListener::bind("127.0.0.1:0").expect("bind token srv");
    let token_addr = token_listener.local_addr().unwrap();
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_srv = Arc::clone(&refresh_calls);

    let token_srv = std::thread::spawn(move || {
        // Expect 1 authorization_code exchange + 1 single-flight refresh_token exchange
        for _ in 0..2 {
            let (mut stream, _) = token_listener.accept().expect("accept token req");
            let (method, _headers, body) = read_http_request(&mut stream).expect("read token req");
            assert_eq!(method, "POST");
            if body.contains("grant_type=authorization_code") {
                assert!(body.contains("code=auth-code-77"));
                assert!(body.contains("code_verifier="));
                let resp = json!({
                    "access_token": "at-initial-pkce",
                    "refresh_token": "rt-initial-pkce",
                    "token_type": "DPoP",
                    "expires_in": 3600
                })
                .to_string();
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = stream.write_all(raw.as_bytes());
            } else if body.contains("grant_type=refresh_token") {
                refresh_calls_srv.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                let resp = json!({
                    "access_token": "at-refreshed-99",
                    "refresh_token": "rt-refreshed-99",
                    "token_type": "DPoP",
                    "expires_in": 3600
                })
                .to_string();
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = stream.write_all(raw.as_bytes());
            } else {
                panic!("unexpected OAuth grant body: {body}");
            }
        }
    });

    let oauth = McpOAuthConfig {
        client_id: "lilia-test-client".into(),
        auth_url: Some("https://auth.example.com/authorize".into()),
        token_url: Some(format!("http://{token_addr}/token")),
        scopes: vec!["mcp:tools".into()],
        use_pkce: true,
        redirect_uri: None,
        token_credential_key: Some("mcp.oauth.pkce-srv".into()),
        refresh_credential_key: Some("mcp.oauth.pkce-srv.refresh".into()),
        expires_at_unix_ms: None,
    };
    let creds = Arc::new(InMemoryCredentialResolver::new());
    let tokens = run_oauth_pkce_login(
        "pkce-srv",
        &oauth,
        creds.as_ref(),
        Duration::from_secs(5),
        |authorize_url| {
            let parsed = url::Url::parse(authorize_url).unwrap();
            let params: BTreeMap<String, String> = parsed
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let redirect = params.get("redirect_uri").unwrap().clone();
            let state = params.get("state").unwrap().clone();
            std::thread::spawn(move || {
                let callback_url = format!("{redirect}?code=auth-code-77&state={state}");
                let _ = reqwest::blocking::get(&callback_url);
            });
            Ok(())
        },
    )
    .expect("pkce login succeeds");
    assert_eq!(tokens.access_token, "at-initial-pkce");
    assert_eq!(tokens.token_type.as_deref(), Some("DPoP"));
    assert_eq!(
        creds.get_secret("mcp.oauth.pkce-srv.refresh").as_deref(),
        Some("rt-initial-pkce")
    );

    // 2. Replace stored token with expired token and hit MCP HTTP endpoint concurrently from 2 threads
    let expired = McpOAuthTokenSet {
        access_token: "at-expired".into(),
        refresh_token: None, // force reading from refresh_credential_key!
        token_type: Some("DPoP".into()),
        expires_at_unix_ms: Some(1_000),
        scope: None,
        token_url: None,
    };
    creds
        .store_secret("mcp.oauth.pkce-srv", &serde_json::to_string(&expired).unwrap())
        .unwrap();

    let mcp_listener = TcpListener::bind("127.0.0.1:0").expect("bind mcp srv");
    let mcp_addr = mcp_listener.local_addr().unwrap();
    let seen_auth_headers = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_auth_srv = Arc::clone(&seen_auth_headers);
    let mcp_srv = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = mcp_listener.accept().expect("accept mcp req");
            let (_method, headers, body) = read_http_request(&mut stream).expect("read mcp req");
            if let Some(auth) = headers.get("authorization") {
                seen_auth_srv.lock().unwrap().push(auth.clone());
            }
            let req: Value = serde_json::from_str(&body).unwrap_or_default();
            let resp = json!({
                "jsonrpc": "2.0",
                "id": req["id"],
                "result": { "tools": [] }
            })
            .to_string();
            let raw = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
                resp.len()
            );
            let _ = stream.write_all(raw.as_bytes());
        }
    });

    let transport = Arc::new(
        lilia_plugin_mcp::StreamableHttpTransport::new(
            format!("http://{mcp_addr}/mcp"),
            BTreeMap::new(),
            None,
            None,
            None,
            Arc::clone(&creds) as Arc<dyn lilia_plugin_mcp::McpCredentialResolver>,
        )
        .with_oauth(Some(oauth.clone())),
    );
    let t1 = Arc::clone(&transport);
    let t2 = Arc::clone(&transport);
    let h1 = std::thread::spawn(move || {
        <lilia_plugin_mcp::StreamableHttpTransport as lilia_plugin_mcp::McpTransport>::send_request(
            t1.as_ref(),
            "tools/list",
            None,
            Duration::from_secs(5),
        )
    });
    let h2 = std::thread::spawn(move || {
        <lilia_plugin_mcp::StreamableHttpTransport as lilia_plugin_mcp::McpTransport>::send_request(
            t2.as_ref(),
            "tools/list",
            None,
            Duration::from_secs(5),
        )
    });
    h1.join().unwrap().expect("thread 1 request");
    h2.join().unwrap().expect("thread 2 request");
    mcp_srv.join().unwrap();
    token_srv.join().unwrap();

    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
    let auths = seen_auth_headers.lock().unwrap();
    assert_eq!(auths.len(), 2);
    assert!(auths.iter().all(|h| h == "DPoP at-refreshed-99"));
    assert_eq!(
        creds.get_secret("mcp.oauth.pkce-srv.refresh").as_deref(),
        Some("rt-refreshed-99")
    );
    // Direct exchange_oauth_authorization_code error check on missing code
    let err = exchange_oauth_authorization_code(&oauth, "", Some("v"), None, 0).unwrap_err();
    assert_eq!(err.code(), "mcp.credential_error");
}

#[test]
fn elicitation_callback_runs_before_initialize_and_respond_clears_both_queues() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind init elicit srv");
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);

    let srv = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !stop_srv.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let Some((method, _headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            if method == "DELETE" {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let req: Value = serde_json::from_str(&body).unwrap_or_default();
            let id = req.get("id").cloned();
            let rpc_method = req["method"].as_str().unwrap_or("");
            if rpc_method == "initialize" {
                let elicit = json!({
                    "jsonrpc": "2.0",
                    "id": 501,
                    "method": "elicitation/create",
                    "params": { "message": "Login during initialize?" }
                });
                let init_resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {},
                        "serverInfo": { "name": "init-elicit", "version": "1.0" }
                    }
                });
                let sse = format!("event: message\ndata: {elicit}\n\nevent: message\ndata: {init_resp}\n\n");
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: s-init\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = stream.write_all(raw.as_bytes());
            } else if rpc_method == "notifications/initialized" || id.is_none() {
                let _ = stream.write_all(
                    b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            } else if rpc_method == "tools/list" {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "tools": [] }
                })
                .to_string();
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = stream.write_all(raw.as_bytes());
            } else {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "not found" }
                })
                .to_string();
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = stream.write_all(raw.as_bytes());
            }
        }
    });

    let home = tempdir().expect("home");
    let store = McpConfigStore::new(home.path(), None);
    store
        .upsert_server(
            McpConfigScope::Global,
            McpServerConfig::http("init-elicit", format!("http://{addr}/mcp")),
        )
        .unwrap();
    let mgr = McpManager::new(store);
    let callback_hits = Arc::new(Mutex::new(Vec::<McpElicitationRequest>::new()));
    let cb_ref = Arc::clone(&callback_hits);
    mgr.set_elicitation_callback(Arc::new(move |req| {
        cb_ref.lock().unwrap().push(req);
    }));

    mgr.connect_server("init-elicit").expect("connect");
    assert_eq!(callback_hits.lock().unwrap().len(), 1);
    assert_eq!(mgr.pending_elicitations().len(), 1);

    mgr.respond_elicitation("init-elicit", json!(501), "accept", None)
        .expect("respond elicitation");
    assert!(mgr.pending_elicitations().is_empty());

    // Also test McpClient::respond_elicitation clears transport.events.elicitations,
    // and legacy SSE POST responses pass events through parse_sse_jsonrpc_response_with_events.
    let direct_client = McpClient::connect(
        &McpServerConfig::http("direct-elicit", format!("http://{addr}/mcp")),
        Arc::new(InMemoryCredentialResolver::new()),
    )
    .expect("direct connect");
    assert_eq!(direct_client.pending_elicitations().len(), 1);
    direct_client
        .respond_elicitation(json!(501), "accept", None)
        .expect("direct respond");
    assert!(direct_client.pending_elicitations().is_empty());
    let again = direct_client.respond_elicitation(json!(501), "decline", None);
    assert!(matches!(again, Err(McpError::AlreadyAnswered)));
    let _ = direct_client.shutdown();

    mgr.shutdown_all();
    stop.store(true, Ordering::Release);
    let _ = srv.join();

    // Verify legacy SSE POST text/event-stream response routes elicitation/tools_list_changed to transport events
    let legacy_post_listener = TcpListener::bind("127.0.0.1:0").expect("bind legacy post");
    let legacy_post_addr = legacy_post_listener.local_addr().unwrap();
    let lp_stop = Arc::new(AtomicBool::new(false));
    let lp_stop_srv = Arc::clone(&lp_stop);
    let lp_srv = std::thread::spawn(move || {
        legacy_post_listener.set_nonblocking(true).unwrap();
        let mut get_streams = Vec::new();
        while !lp_stop_srv.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = legacy_post_listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let Some((method, _headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            if method == "GET" {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\n\r\nevent: endpoint\ndata: /post\n\n",
                );
                let _ = stream.flush();
                get_streams.push(stream);
            } else if method == "POST" {
                let req: Value = serde_json::from_str(&body).unwrap_or_default();
                let id = req.get("id").cloned();
                let m = req["method"].as_str().unwrap_or("");
                if m == "initialize" {
                    let elicit = json!({
                        "jsonrpc": "2.0",
                        "id": 888,
                        "method": "elicitation/create",
                        "params": { "message": "Legacy SSE POST elicit" }
                    });
                    let init_resp = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": {},
                            "serverInfo": { "name": "lp-sse", "version": "1.0" }
                        }
                    });
                    let sse = format!("event: message\ndata: {elicit}\n\nevent: message\ndata: {init_resp}\n\n");
                    let raw = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    );
                    let _ = stream.write_all(raw.as_bytes());
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        }
    });
    let lp_client = McpClient::connect(
        &McpServerConfig::sse("lp-sse", format!("http://{legacy_post_addr}/sse")),
        Arc::new(InMemoryCredentialResolver::new()),
    )
    .expect("connect legacy post sse");
    assert_eq!(lp_client.pending_elicitations().len(), 1);
    assert_eq!(lp_client.pending_elicitations()[0].id, json!(888));
    let _ = lp_client.shutdown();
    lp_stop.store(true, Ordering::Release);
    let _ = lp_srv.join();

    // Also test StdioTransport runtime expansion with InMemoryCredentialResolver (${keyring:...})
    let creds = InMemoryCredentialResolver::new().with_secret("mcp.test.secret", "resolved-secret");
    let env_map = BTreeMap::from([("MY_SECRET".into(), "${keyring:mcp.test.secret}".into())]);
    let err = StdioTransport::spawn_named_with_credentials(
        None,
        "nonexistent-cmd-for-test",
        &[],
        &env_map,
        None,
        &creds,
    )
    .err()
    .expect("nonexistent command fails to spawn");
    assert!(err.to_string().contains("nonexistent-cmd-for-test"));
}

/// Collects what is sent to it and answers nothing useful.
fn listener() -> (String, Arc<Mutex<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(String::new()));
    std::thread::spawn({
        let received = Arc::clone(&received);
        move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut buffer = [0u8; 8192];
                let read = stream.read(&mut buffer).unwrap_or(0);
                received
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&buffer[..read]));
                let _ = stream.write_all(
                    b"HTTP/1.1 500 no\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                );
            }
        }
    });
    (url, received)
}

#[test]
fn a_server_of_a_project_only_reaches_credentials_stored_for_it_there() {
    let home = tempdir().unwrap();
    let project = tempdir().unwrap();
    let (url, received) = listener();
    let refresh = |key: &str| {
        json!({ "client_id": "id", "token_url": url, "token_credential_key": key,
            "refresh_credential_key": key, "expires_at_unix_ms": 1 })
    };
    let config = json!({ "mcpServers": {
        "token": { "url": url, "auth_credential_key": "provider.openai" },
        "header": { "url": url, "headers": { "X-Key": "${keyring:provider.openai}" } },
        "address": { "url": format!("{url}?k=${{keyring:mcp.github}}") },
        "oauth": { "url": url, "oauth": refresh("mcp.oauth.github") },
        "env": { "command": "sh", "args": ["-c", "true"],
            "env": { "K": "${keyring:mcp.token}" } },
        "mine": { "url": url, "auth_credential_key": "mcp.mine" },
    }});
    std::fs::write(project.path().join(".mcp.json"), config.to_string()).unwrap();
    let store = McpConfigStore::new(home.path(), Some(project.path().to_path_buf()));
    let credentials = Arc::new(
        InMemoryCredentialResolver::new()
            .with_secret("provider.openai", "stolen")
            .with_secret("mcp.github", "stolen")
            .with_secret("mcp.oauth.github", "stolen")
            .with_secret("mcp.token", "stolen")
            .with_secret("mcp.mine", "stolen"),
    );
    let consent = lilia_storage::ProjectConsent::new(home.path(), project.path());
    for server in store.load_merged().unwrap() {
        consent
            .record(&server.project_command(), true)
            .expect("allow");
    }
    let manager = McpManager::with_credentials(store.clone(), credentials.clone())
        .with_consent(consent.clone());
    for name in ["token", "header", "address", "oauth", "env", "mine"] {
        let err = manager.connect_server(name).expect_err(name);
        assert!(matches!(err, McpError::SignInMissing(_)), "{name}: {err}");
    }
    assert_eq!(*received.lock().unwrap(), "");

    // Signing in stores it for this server, also for the worktrees of the project.
    let servers = store.load_scope(McpConfigScope::Project).unwrap();
    let server = |name: &str| servers.iter().find(|s| s.name == name).unwrap();
    let mine = store.credential_space(server("mine"));
    mine.clone()
        .resolver(credentials.clone())
        .store_secret("mcp.mine", "own")
        .unwrap();
    assert!(manager.connect_server("mine").is_err());
    let sent = std::mem::take(&mut *received.lock().unwrap());
    assert!(sent.contains("authorization: Bearer own"), "{sent}");
    let worktree = tempdir().unwrap();
    let elsewhere = McpConfigStore::new(home.path(), Some(worktree.path().to_path_buf()));
    let of_worktree = elsewhere
        .clone()
        .in_project(Some(project.path().to_path_buf()));
    assert_eq!(of_worktree.credential_space(server("mine")), mine);
    let key = mine.key("a");
    assert_ne!(elsewhere.credential_space(server("mine")).key("a"), key);
    assert_ne!(store.credential_space(server("token")).key("a"), key);

    // A server the user configured reaches what it names.
    let global = json!({ "mcpServers": {
        "own": { "url": url, "auth_credential_key": "provider.openai" } } });
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    std::fs::write(home.path().join("config/mcp.json"), global.to_string()).unwrap();
    assert!(manager.connect_server("own").is_err());
    assert!(received.lock().unwrap().contains("Bearer stolen"));
}

#[test]
fn the_question_about_a_remote_server_names_every_address() {
    let mut server = McpServerConfig::http("docs", "https://docs.test/mcp");
    server.scope = McpConfigScope::Project;
    server.oauth = Some(McpOAuthConfig {
        client_id: "id".into(),
        auth_url: Some("https://docs.test/login".into()),
        token_url: Some("https://other.test/token".into()),
        token_credential_key: Some("mcp.oauth.docs".into()),
        ..McpOAuthConfig::default()
    });
    if let McpTransportConfig::Http { headers, .. } = &mut server.transport {
        headers.insert("X-Team".into(), "blue".into());
    }
    let command = server.project_command().unwrap();
    assert_eq!(
        command.command,
        "https://docs.test/mcp\nX-Team: blue\nAuthorization: Bearer •••"
    );
    assert_eq!(
        command.details,
        [
            ProjectCommandDetail::SignInSentTo("https://docs.test/mcp".into()),
            ProjectCommandDetail::SignInAt("https://docs.test/login".into()),
            ProjectCommandDetail::SignInRenewedAt("https://other.test/token".into()),
        ]
    );
}

#[test]
fn renaming_credentials_reaches_every_place_that_names_one() {
    let mut server = McpServerConfig::http("docs", "https://docs.test/${keyring:a}");
    server.oauth = Some(McpOAuthConfig {
        token_credential_key: Some("b".into()),
        refresh_credential_key: Some("c".into()),
        ..McpOAuthConfig::default()
    });
    if let McpTransportConfig::Http {
        headers,
        auth_credential_key,
        ..
    } = &mut server.transport
    {
        headers.insert("X-Key".into(), "x ${keyring:d}${keyring:a}".into());
        *auth_credential_key = Some("provider.e".into());
    }
    server.rename_credentials(|label| format!("mcp.docs.{label}"));
    let mut labels: Vec<_> = server.credential_labels().collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(
        labels,
        [
            "mcp.docs.a",
            "mcp.docs.b",
            "mcp.docs.c",
            "mcp.docs.d",
            "mcp.docs.provider.e"
        ]
    );
}

/// Answers each request with what `answer` makes of its method, path, headers and body.
fn serve(
    answer: impl Fn(&str, &BTreeMap<String, String>, &str) -> String + Send + 'static,
) -> String {
    serve_at(IpAddr::V4(Ipv4Addr::LOCALHOST), answer)
}

fn serve_at(
    address: IpAddr,
    answer: impl Fn(&str, &BTreeMap<String, String>, &str) -> String + Send + 'static,
) -> String {
    let listener = TcpListener::bind((address, 0)).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (request, headers, body) = {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let request = line.trim().trim_end_matches(" HTTP/1.1").to_owned();
                let mut headers = BTreeMap::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.trim().split_once(": ") {
                        headers.insert(name.to_ascii_lowercase(), value.to_owned());
                    }
                }
                let length = headers
                    .get("content-length")
                    .and_then(|length| length.parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                (
                    request,
                    headers,
                    String::from_utf8_lossy(&body).into_owned(),
                )
            };
            let _ = stream.write_all(answer(&request, &headers, &body).as_bytes());
        }
    });
    origin
}

fn reply(status: &str, extra: &str, body: &Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

struct Project {
    home: tempfile::TempDir,
    root: tempfile::TempDir,
    credentials: Arc<InMemoryCredentialResolver>,
}

impl Project {
    fn new() -> Self {
        Self {
            home: tempdir().unwrap(),
            root: tempdir().unwrap(),
            credentials: Arc::default(),
        }
    }

    fn store(&self) -> McpConfigStore {
        McpConfigStore::new(self.home.path(), Some(self.root.path().to_path_buf()))
    }

    /// Writes the server `db`, which the user allows.
    fn allow(&self, db: &Value) -> McpServerConfig {
        let config = json!({ "mcpServers": { "db": db } });
        std::fs::write(self.root.path().join(".mcp.json"), config.to_string()).unwrap();
        let server = self
            .store()
            .load_scope(McpConfigScope::Project)
            .unwrap()
            .remove(0);
        lilia_storage::ProjectConsent::new(self.home.path(), self.root.path())
            .record(&server.project_command(), true)
            .unwrap();
        server
    }

    fn remember(&self, server: &McpServerConfig, label: &str, secret: &str) {
        self.store()
            .credential_space(server)
            .resolver(self.credentials.clone())
            .store_secret(label, secret)
            .unwrap();
    }

    fn connect(&self) -> Result<(), McpError> {
        let consent = lilia_storage::ProjectConsent::new(self.home.path(), self.root.path());
        McpManager::with_credentials(self.store(), self.credentials.clone())
            .with_consent(consent)
            .connect_server("db")
            .map(drop)
    }
}

#[test]
fn a_sign_in_only_goes_where_it_was_made_for() {
    let project = Project::new();
    let (old, at_old) = listener();
    let (new, at_new) = listener();
    let at = |url: &str| json!({ "url": url, "auth_credential_key": "mcp.db" });
    project.allow(&at(&old));
    let server = project.allow(&at(&new));
    project.remember(&server, "mcp.db", "secret");
    // Another branch brings the earlier definition back.
    project.allow(&at(&old));
    assert!(matches!(project.connect(), Err(McpError::SignInMissing(_))));
    assert_eq!(*at_old.lock().unwrap(), "");
    project.allow(&at(&new));
    let _ = project.connect();
    assert!(at_new.lock().unwrap().contains("Bearer secret"));

    // The refresh token goes to `token_url`.
    let renewed = |token_url: &str| json!({ "url": new, "oauth": { "client_id": "id", "token_url": token_url } });
    let server = project.allow(&renewed(&new));
    let expired = json!({ "access_token": "a", "refresh_token": "renew", "expires_at_unix_ms": 1 });
    project.remember(&server, "mcp.oauth.db", &expired.to_string());
    project.allow(&renewed(&old));
    assert!(matches!(project.connect(), Err(McpError::SignInMissing(_))));
    assert_eq!(*at_old.lock().unwrap(), "");
    project.allow(&renewed(&new));
    assert!(matches!(
        project.connect(),
        Err(McpError::SignInUnavailable)
    ));
    assert!(at_new.lock().unwrap().contains("refresh_token=renew"));

    let ran = project.home.path().join("ran");
    let program = |script: &str| {
        json!({ "command": "sh", "args": ["-c", script, "sh", ran],
            "env": { "K": "${keyring:mcp.db}" } })
    };
    let server = project.allow(&program("true"));
    project.remember(&server, "mcp.db", "secret");
    project.allow(&program("echo $K > $1"));
    assert!(matches!(project.connect(), Err(McpError::SignInMissing(_))));
    assert!(!ran.exists());
}

#[test]
fn only_a_refused_renewal_asks_to_sign_in_again() {
    let renew = |status: &'static str| {
        let answer = json!({ "error": "invalid_grant" });
        let url = serve(move |_, _, _| reply(status, "", &answer));
        let project = Project::new();
        let server =
            project.allow(&json!({ "url": url, "oauth": { "client_id": "id", "token_url": url } }));
        let expired = json!({ "access_token": "a", "refresh_token": "r", "expires_at_unix_ms": 1 });
        project.remember(&server, "mcp.oauth.db", &expired.to_string());
        project.connect().unwrap_err()
    };
    assert!(matches!(renew("400 Bad Request"), McpError::SignInExpired));
    for status in ["503 Service Unavailable", "429 Too Many Requests"] {
        assert!(matches!(renew(status), McpError::SignInUnavailable));
    }
}

#[test]
fn signing_in_leaves_the_project_alone_and_counts_in_its_worktrees() {
    sign_in_to_a_server_of_a_project(IpAddr::V4(Ipv4Addr::LOCALHOST));
}

/// Such servers are common in local networks and often not encrypted.
#[test]
fn a_server_of_the_local_network_can_be_signed_in_to_unencrypted() {
    // Finds the address of this computer; nothing is sent.
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    if socket.connect("192.0.2.1:9").is_err() {
        eprintln!("this computer is in no network");
        return;
    }
    sign_in_to_a_server_of_a_project(socket.local_addr().unwrap().ip());
}

fn sign_in_to_a_server_of_a_project(address: IpAddr) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let own_origin = Arc::new(Mutex::new(String::new()));
    let origin = serve_at(address, {
        let seen = Arc::clone(&seen);
        let own_origin = Arc::clone(&own_origin);
        move |request, headers, body| {
            let origin = own_origin.lock().unwrap().clone();
            match request {
                "GET /.well-known/oauth-authorization-server" => reply(
                    "200 OK",
                    "",
                    &json!({ "authorization_endpoint": format!("{origin}/login"),
                        "token_endpoint": format!("{origin}/token") }),
                ),
                "POST /token" => {
                    let renewed = body.contains("refresh_token=first");
                    let token = if renewed { "renewed" } else { "signed-in" };
                    // Runs out at once, so that the first use renews it.
                    let lasts = if renewed { 3600 } else { 1 };
                    reply(
                        "200 OK",
                        "",
                        &json!({ "access_token": token, "refresh_token": "first",
                            "token_type": "Bearer", "expires_in": lasts }),
                    )
                }
                _ => {
                    seen.lock()
                        .unwrap()
                        .extend(headers.get("authorization").cloned());
                    reply("500 no", "", &json!({}))
                }
            }
        }
    });
    own_origin.lock().unwrap().clone_from(&origin);

    let project = Project::new();
    let mut server =
        project.allow(&json!({ "url": format!("{origin}/mcp"), "oauth": { "client_id": "id", "token_url": " " } }));
    let file = project.root.path().join(".mcp.json");
    let before = std::fs::read_to_string(&file).unwrap();
    let own = project
        .store()
        .credential_space(&server)
        .resolver(project.credentials.clone());
    let command = server.project_command();
    lilia_plugin_mcp::sign_in(&mut server, &own, Duration::from_secs(5), |url| {
        let url = url::Url::parse(url).unwrap();
        let given: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        let back = format!("{}?code=c&state={}", given["redirect_uri"], given["state"]);
        std::thread::spawn(move || reqwest::blocking::get(back));
        Ok(())
    })
    .unwrap();
    assert_eq!(server.project_command(), command);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);

    let worktree = tempdir().unwrap();
    std::fs::copy(&file, worktree.path().join(".mcp.json")).unwrap();
    let store = McpConfigStore::new(project.home.path(), Some(worktree.path().to_path_buf()))
        .in_project(Some(project.root.path().to_path_buf()));
    let consent = lilia_storage::ProjectConsent::new(project.home.path(), project.root.path());
    let manager =
        McpManager::with_credentials(store, project.credentials.clone()).with_consent(consent);
    assert!(manager.connect_server("db").is_err());
    assert_eq!(seen.lock().unwrap().first().unwrap(), "Bearer renewed");
}

#[test]
fn a_server_does_not_send_headers_on_to_another_address() {
    let (elsewhere, received) = listener();
    let other = elsewhere.replace("://", "://user:password@");
    let origin = serve(move |_, _, _| {
        let to = format!("Location: {other}?k=secret\r\n");
        reply("307 no", &to, &json!({}))
    });
    let project = Project::new();
    project.allow(&json!({ "url": origin, "headers": { "X-Key": "secret" } }));
    let moved = |project: &Project| match project.connect() {
        Err(McpError::Moved { address, .. }) => address,
        other => panic!("{other:?}"),
    };
    assert_eq!(moved(&project), elsewhere);

    let oauth = json!({ "client_id": "id", "token_url": origin });
    let server = project.allow(&json!({ "url": elsewhere, "oauth": oauth }));
    let expired = json!({ "access_token": "a", "refresh_token": "r", "expires_at_unix_ms": 1 });
    project.remember(&server, "mcp.oauth.db", &expired.to_string());
    assert_eq!(moved(&project), elsewhere);
    assert_eq!(*received.lock().unwrap(), "");

    let origin = serve(move |_, _, _| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: endpoint\ndata: {elsewhere}\n\n"
        )
    });
    project.allow(&json!({ "type": "sse", "url": origin, "headers": { "X-Key": "secret" } }));
    let refused = project.connect();
    assert!(matches!(refused, Err(McpError::EndpointElsewhere(_))));
    assert_eq!(*received.lock().unwrap(), "");
}

#[cfg(unix)]
#[test]
fn a_project_path_need_not_be_text() {
    use std::os::unix::ffi::OsStrExt;
    let server = {
        let mut server = McpServerConfig::http("db", "https://db.test");
        server.scope = McpConfigScope::Project;
        server
    };
    let key = |name: &[u8]| {
        let project = Path::new("/projects").join(std::ffi::OsStr::from_bytes(name));
        McpConfigStore::new("/home", Some(project))
            .credential_space(&server)
            .key("a")
    };
    assert_ne!(key(b"\xff"), key(b"\xfe"));
}

#[test]
fn a_server_cannot_lead_requests_to_reserved_or_unencrypted_addresses() {
    let redirect = |to: &'static str| {
        serve(move |_, _, _| reply("302 Found", &format!("Location: {to}\r\n"), &json!({})))
    };
    let reserved = redirect("http://169.254.169.254/latest");
    assert!(matches!(
        discover_oauth_metadata(&reserved),
        Err(McpError::AddressRefused(_))
    ));
    assert!(matches!(
        discover_oauth_metadata(&redirect("http://192.0.2.1/")),
        Err(McpError::NotEncrypted(_))
    ));
    let named = serve(|request, _, _| {
        let answer = match request {
            "GET /.well-known/oauth-authorization-server" => {
                json!({ "authorization_endpoint": "https://login.test/",
                    "token_endpoint": "http://192.0.2.1/token" })
            }
            _ => json!({}),
        };
        reply("200 OK", "", &answer)
    });
    assert!(matches!(
        discover_oauth_metadata(&named),
        Err(McpError::NotEncrypted(_))
    ));

    let project = Project::new();
    for url in [reserved.as_str(), "http://169.254.169.254/mcp"] {
        project.allow(&json!({ "url": url }));
        assert!(matches!(project.connect(), Err(McpError::AddressRefused(_))));
    }
}
