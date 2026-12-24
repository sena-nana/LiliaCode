mod support;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use lilia_harness::{
    AskUserAnswer, ContextCompactionOptions, HookEvent, HookMatcherKind, HookRule, HookScope,
    InteractionKind, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaProfileSpec,
    LiliaProviderConfig, McpConfigScope, McpServerConfig, PermissionDecision,
    PermissionDecisionKind, TerminalStreamKind, WebSearchConfig, WebSearchProviderKind,
    approve_plan_resolution, build_ask_user_resolution, cancel_interaction_resolution,
    parse_ask_user_form, parse_plan_submission, plan_mode_active_reminder,
    plan_mode_approved_reminder, reject_plan_with_feedback_resolution,
};
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{AgentRole, AgentRunStatus, CredentialRef};
use serde_json::{Value, json};

struct TestCredentialBroker;

impl CredentialBroker for TestCredentialBroker {
    fn resolve(&self, _credential: CredentialRef) -> CredentialFuture {
        Box::pin(async { CredentialValue::new("test-m8-key") })
    }
}

fn read_http_request(stream: &mut TcpStream) -> (String, Value) {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let count = stream.read(&mut chunk).expect("read request chunk");
        assert!(count > 0, "client closed before request completed");
        bytes.extend_from_slice(&chunk[..count]);
        let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let header_text = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
        let headers_lower = header_text.to_ascii_lowercase();
        let content_length = headers_lower
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map(str::trim)
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let body_start = header_end + 4;
        if bytes.len() >= body_start + content_length {
            let body = if content_length == 0 {
                Value::Null
            } else {
                serde_json::from_slice(&bytes[body_start..body_start + content_length])
                    .expect("valid JSON request body")
            };
            return (header_text, body);
        }
    }
}

fn write_http_json_response(stream: &mut TcpStream, body: &Value) {
    let payload = body.to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
    .expect("write HTTP response");
}

fn openai_provider(endpoint: String) -> LiliaProviderConfig {
    LiliaProviderConfig::OpenAi {
        provider_id: "m8-provider".to_owned(),
        endpoint,
        model: "gpt-4o-mini".to_owned(),
        credential: CredentialRef {
            credential_id: "test-key".into(),
            revision: 1,
        },
        credentials: Arc::new(TestCredentialBroker),
        set_as_default: true,
    }
}

fn extract_tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn m8_ask_user_structured_questions_multi_select_free_text_and_cancel() {
    let home = tempfile::tempdir().expect("temp home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);

    let server = thread::spawn(move || {
        // Turn 1 Step 1: Model calls `ask_user` with multi-select + single-select + free-text questions
        {
            let (mut s, _) = listener.accept().expect("accept 1");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            let args = json!({
                "prompt": "Need architecture preferences",
                "questions": [
                    {
                        "id": "db",
                        "question": "Which database?",
                        "options": [
                            { "label": "SQLite", "description": "Embedded single-file", "value": "sqlite" },
                            { "label": "Postgres", "value": "postgres" }
                        ],
                        "multi_select": false,
                        "allow_free_text": true
                    },
                    {
                        "id": "telemetry",
                        "question": "Which telemetry sinks?",
                        "options": [
                            { "label": "Metrics", "value": "metrics" },
                            { "label": "Tracing", "value": "tracing" }
                        ],
                        "multi_select": true,
                        "allow_free_text": false
                    }
                ]
            })
            .to_string();
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-ask-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_ask_1",
                                "type": "function",
                                "function": {
                                    "name": "ask_user",
                                    "arguments": args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 15, "completion_tokens": 12, "total_tokens": 27 }
                }),
            );
        }
        // Turn 1 Step 2: Resumed after user answers `ask_user`
        {
            let (mut s, _) = listener.accept().expect("accept 2");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-ask-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Configured SQLite with WAL + metrics & tracing." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 30, "completion_tokens": 10, "total_tokens": 40 }
                }),
            );
        }
        // Turn 2 Step 1: Another `ask_user` that the user cancels
        {
            let (mut s, _) = listener.accept().expect("accept 3");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            let args = json!({
                "questions": [{
                    "id": "confirm",
                    "question": "Proceed with deployment?",
                    "options": [{ "label": "Yes", "value": "yes" }]
                }]
            })
            .to_string();
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-ask-3",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_ask_2",
                                "type": "function",
                                "function": {
                                    "name": "ask_user",
                                    "arguments": args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 15, "completion_tokens": 8, "total_tokens": 23 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let conversation = runtime
        .create_conversation(None, "AskUser E2E")
        .expect("create task");

    let run1 = runtime
        .run_conversation_prompt(&conversation.id, "Set up persistence and telemetry")
        .expect("run 1");
    assert_eq!(run1.status, AgentRunStatus::WaitingInteraction);

    let pending = runtime
        .conversation_pending_interactions(&conversation.id)
        .expect("pending interactions");
    assert_eq!(pending.len(), 1);
    let req = &pending[0];
    assert_eq!(req.kind, InteractionKind::Clarification);
    assert_eq!(req.source_tool.as_deref(), Some("ask_user"));

    let form = parse_ask_user_form(req).expect("parse ask_user form");
    assert_eq!(form.questions.len(), 2);
    assert!(!form.questions[0].multi_select);
    assert!(form.questions[0].allow_free_text);
    assert!(form.questions[1].multi_select);
    assert!(!form.questions[1].allow_free_text);

    let resolution = build_ask_user_resolution(
        req,
        vec![
            AskUserAnswer {
                question_id: "db".into(),
                selected_options: vec!["sqlite".into()],
                free_text: Some("enable WAL mode".into()),
            },
            AskUserAnswer {
                question_id: "telemetry".into(),
                selected_options: vec!["metrics".into(), "tracing".into()],
                free_text: None,
            },
        ],
    );

    let resumed = runtime
        .submit_conversation_interaction(&conversation.id, &req.turn_id, vec![resolution])
        .expect("submit interaction");
    assert_eq!(resumed.status, AgentRunStatus::Completed);
    assert!(
        runtime
            .conversation_pending_interactions(&conversation.id)
            .expect("pending cleared")
            .is_empty()
    );

    // Turn 2: cancel interaction cleanly.
    let run2 = runtime
        .run_conversation_prompt(&conversation.id, "Deploy now")
        .expect("run 2");
    assert_eq!(run2.status, AgentRunStatus::WaitingInteraction);
    let pending2 = runtime
        .conversation_pending_interactions(&conversation.id)
        .expect("pending 2");
    assert_eq!(pending2.len(), 1);
    let cancel_res = cancel_interaction_resolution(&pending2[0], Some("not ready".into()));
    let cancelled = runtime
        .submit_conversation_interaction(&conversation.id, &pending2[0].turn_id, vec![cancel_res])
        .expect("cancel interaction");
    assert_eq!(cancelled.status, AgentRunStatus::Cancelled);
    assert!(
        runtime
            .conversation_pending_interactions(&conversation.id)
            .expect("pending 2 cleared")
            .is_empty()
    );

    server.join().expect("server thread");

    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    assert!(extract_tool_names(&reqs[0]).iter().any(|t| t == "ask_user"));
    let tool_reply = reqs[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .and_then(|m| m["content"].as_str())
        .expect("tool reply in resumed request");
    assert!(tool_reply.contains("sqlite"));
    assert!(tool_reply.contains("enable WAL mode"));
    assert!(tool_reply.contains("metrics"));
    assert!(tool_reply.contains("tracing"));
}

#[test]
fn m8_plan_mode_restricts_writes_handles_revision_feedback_and_exits_on_approval() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    std::fs::write(ws.path().join("lib.rs"), "pub fn alpha() -> i32 { 1 }").expect("write file");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);

    let server = thread::spawn(move || {
        // Step 1 (Plan Mode): Model reads lib.rs (read-only tool allowed in Plan Mode)
        {
            let (mut s, _) = listener.accept().expect("accept 1");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-plan-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_read_1",
                                "type": "function",
                                "function": {
                                    "name": "workspace.read_file",
                                    "arguments": "{\"path\":\"lib.rs\"}"
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 15, "completion_tokens": 8, "total_tokens": 23 }
                }),
            );
        }
        // Step 2 (Plan Mode): Model submits initial plan via `submit_plan`
        {
            let (mut s, _) = listener.accept().expect("accept 2");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            let args = json!({
                "title": "Add beta function",
                "summary": "Extend lib.rs with beta()",
                "plan": "1. Add pub fn beta() to lib.rs",
                "steps": [{ "id": "s1", "title": "Add beta()" }],
                "risks": ["None"]
            })
            .to_string();
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-plan-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_plan_v1",
                                "type": "function",
                                "function": {
                                    "name": "submit_plan",
                                    "arguments": args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 25, "completion_tokens": 15, "total_tokens": 40 }
                }),
            );
        }
        // Step 3 (Still Plan Mode after reject-with-feedback): Model submits revised plan
        {
            let (mut s, _) = listener.accept().expect("accept 3");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            let args = json!({
                "title": "Add beta function with unit tests",
                "summary": "Extend lib.rs and add unit tests",
                "plan": "1. Add pub fn beta()\n2. Add unit test test_beta",
                "steps": [
                    { "id": "s1", "title": "Add beta()" },
                    { "id": "s2", "title": "Add unit test" }
                ]
            })
            .to_string();
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-plan-3",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_plan_v2",
                                "type": "function",
                                "function": {
                                    "name": "submit_plan",
                                    "arguments": args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 35, "completion_tokens": 18, "total_tokens": 53 }
                }),
            );
        }
        // Step 4 (Plan Mode EXITED after approval!): Model now sees write tools and completes
        {
            let (mut s, _) = listener.accept().expect("accept 4");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-plan-4",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Plan approved; proceeding with execution." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 45, "completion_tokens": 10, "total_tokens": 55 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let conversation = runtime
        .create_conversation(None, "Plan Mode E2E")
        .expect("create task");
    assert!(!runtime.is_conversation_plan_mode(&conversation.id));
    runtime
        .set_conversation_plan_mode(&conversation.id, true)
        .expect("enable plan mode");
    assert!(runtime.is_conversation_plan_mode(&conversation.id));

    let run1 = runtime
        .run_conversation_prompt(&conversation.id, "Plan adding beta() to lib.rs")
        .expect("run plan turn");
    assert_eq!(run1.status, AgentRunStatus::WaitingInteraction);
    assert!(runtime.is_conversation_plan_mode(&conversation.id));

    let pending1 = runtime
        .conversation_pending_interactions(&conversation.id)
        .expect("pending plan 1");
    assert_eq!(pending1.len(), 1);
    assert_eq!(pending1[0].kind, InteractionKind::PlanConfirm);
    let plan1 = parse_plan_submission(&pending1[0]).expect("parse plan 1");
    assert_eq!(plan1.title, "Add beta function");
    assert_eq!(plan1.steps.len(), 1);

    // Reject with feedback -> stays in Plan Mode and model revises plan!
    let revise_res =
        reject_plan_with_feedback_resolution(&pending1[0], "Please include unit tests");
    let run2 = runtime
        .submit_conversation_interaction(&conversation.id, &pending1[0].turn_id, vec![revise_res])
        .expect("submit revision feedback");
    assert_eq!(run2.status, AgentRunStatus::WaitingInteraction);
    assert!(
        runtime.is_conversation_plan_mode(&conversation.id),
        "reject with feedback must keep Plan Mode active"
    );

    let pending2 = runtime
        .conversation_pending_interactions(&conversation.id)
        .expect("pending plan 2");
    assert_eq!(pending2.len(), 1);
    let plan2 = parse_plan_submission(&pending2[0]).expect("parse plan 2");
    assert_eq!(plan2.title, "Add beta function with unit tests");
    assert_eq!(plan2.steps.len(), 2);

    // Approve plan -> exits Plan Mode and unlocks full Code mode mutating tools!
    let approve_res = approve_plan_resolution(&pending2[0], Some("Looks great".into()));
    let run3 = runtime
        .submit_conversation_interaction(&conversation.id, &pending2[0].turn_id, vec![approve_res])
        .expect("approve plan");
    assert_eq!(run3.status, AgentRunStatus::Completed);
    assert!(
        !runtime.is_conversation_plan_mode(&conversation.id),
        "approving plan must exit Plan Mode"
    );

    server.join().expect("server thread");

    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 4);

    // Zero-cache-bust Plan Mode: identical tool schema list in Plan Mode and post-approval.
    assert_eq!(reqs[0]["tools"], reqs[2]["tools"]);
    assert_eq!(reqs[0]["tools"], reqs[3]["tools"]);
    for req_idx in [0, 2, 3] {
        let tools = extract_tool_names(&reqs[req_idx]);
        for expected in [
            "workspace.read_file",
            "workspace.write_file",
            "coding.apply_patch",
            "terminal.exec",
            "run_tool_program",
            "ask_user",
            "submit_plan",
        ] {
            assert!(
                tools.iter().any(|t| t == expected),
                "request {req_idx} must expose `{expected}` to preserve static KV-cache prefix, got: {tools:?}"
            );
        }
    }

    // Static Prefix messages (before any Trailing context / user turn) must be byte-identical
    // across Plan Mode and post-approval requests, with NO Plan Mode reminder in the static prefix.
    let prefix_messages = |req: &Value| -> Vec<Value> {
        req["messages"]
            .as_array()
            .unwrap()
            .iter()
            .take_while(|m| {
                if m["role"] != "system" {
                    return false;
                }
                let text = m["content"].as_str().unwrap_or_default();
                !text.contains("PLAN MODE ACTIVE")
                    && !text.contains("Workspace directory snapshot")
                    && !text.contains("Workspace context:")
            })
            .cloned()
            .collect()
    };
    let prefix_0 = prefix_messages(&reqs[0]);
    let prefix_3 = prefix_messages(&reqs[3]);
    assert!(
        !prefix_0.is_empty(),
        "expected static prefix system messages"
    );
    assert_eq!(
        prefix_0, prefix_3,
        "static prefix system messages must remain byte-identical across Plan Mode transitions"
    );
    let prefix_0_str = Value::Array(prefix_0).to_string();
    assert!(
        !prefix_0_str.contains(plan_mode_active_reminder()),
        "Plan Mode reminder must be injected in Trailing context, not static Prefix"
    );

    // Plan Mode active reminder appears in Trailing system messages while Plan Mode is active.
    let trailing_system_text = |req: &Value| -> String {
        req["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "system")
            .filter_map(|m| m["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        trailing_system_text(&reqs[0]).contains(plan_mode_active_reminder()),
        "expected active Plan Mode reminder in reqs[0]"
    );
    assert!(
        trailing_system_text(&reqs[2]).contains(plan_mode_active_reminder()),
        "expected active Plan Mode reminder in reqs[2]"
    );

    // Verify revision feedback arrived in Request 3.
    let req3_str = reqs[2].to_string();
    assert!(req3_str.contains("Please include unit tests"));

    // Verify plan approval unlocked execution via `submit_plan` tool result `system_reminder`.
    let approved_reminder = reqs[3]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool" && m["name"] == "submit_plan")
        .filter_map(|m| m["content"].as_str())
        .filter_map(|raw| serde_json::from_str::<Value>(raw).ok())
        .find_map(|parsed| {
            parsed
                .get("system_reminder")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    assert_eq!(
        approved_reminder.as_deref(),
        Some(plan_mode_approved_reminder()),
        "expected approved Plan Mode reminder inside submit_plan tool result"
    );
}

#[test]
fn m8_plan_mode_blocks_mutating_tools_at_runtime_and_allows_after_approval() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp workspace");
    std::fs::write(ws.path().join("lib.rs"), "pub fn alpha() -> i32 { 1 }\n").expect("seed lib.rs");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);

    let server = thread::spawn(move || {
        // 1. Model attempts mutating workspace.write_file while Plan Mode is active -> runtime must deny.
        {
            let (mut s, _) = listener.accept().expect("accept 1");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            let args = json!({ "path": "blocked.txt", "content": "should not exist" }).to_string();
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-pm-block-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_blocked_write",
                                "type": "function",
                                "function": {
                                    "name": "workspace.write_file",
                                    "arguments": args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28 }
                }),
            );
        }
        // 2. Model receives denial error and calls `submit_plan`.
        {
            let (mut s, _) = listener.accept().expect("accept 2");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            let args = json!({
                "title": "Write allowed.txt",
                "summary": "Create allowed.txt after approval",
                "plan": "1. Create allowed.txt",
                "steps": [{ "id": "s1", "title": "Write allowed.txt" }]
            })
            .to_string();
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-pm-block-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_submit_plan",
                                "type": "function",
                                "function": {
                                    "name": "submit_plan",
                                    "arguments": args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 30, "completion_tokens": 12, "total_tokens": 42 }
                }),
            );
        }
        // 3. After plan approval, model writes `allowed.txt` via workspace.write_file.
        {
            let (mut s, _) = listener.accept().expect("accept 3");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            let args = json!({ "path": "allowed.txt", "content": "approved write" }).to_string();
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-pm-block-3",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_allowed_write",
                                "type": "function",
                                "function": {
                                    "name": "workspace.write_file",
                                    "arguments": args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 40, "completion_tokens": 10, "total_tokens": 50 }
                }),
            );
        }
        // 4. Final text completion after allowed write succeeds.
        {
            let (mut s, _) = listener.accept().expect("accept 4");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-pm-block-4",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Wrote allowed.txt after approval." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 45, "completion_tokens": 8, "total_tokens": 53 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let conversation = runtime
        .create_conversation(None, "Plan Mode Runtime Guard")
        .expect("create task");
    runtime
        .set_conversation_plan_mode(&conversation.id, true)
        .expect("enable plan mode");

    let run1 = runtime
        .run_conversation_prompt(&conversation.id, "Create allowed.txt after planning")
        .expect("run plan turn");
    assert_eq!(run1.status, AgentRunStatus::WaitingInteraction);
    assert!(
        !ws.path().join("blocked.txt").exists(),
        "Plan Mode runtime guard must block workspace.write_file from writing blocked.txt"
    );

    let pending = runtime
        .conversation_pending_interactions(&conversation.id)
        .expect("pending plan");
    assert_eq!(pending.len(), 1);
    let approve_res = approve_plan_resolution(&pending[0], Some("Proceed".into()));
    let run2 = runtime
        .submit_conversation_interaction(&conversation.id, &pending[0].turn_id, vec![approve_res])
        .expect("approve plan");
    assert_eq!(run2.status, AgentRunStatus::WaitingApproval);
    assert!(!runtime.is_conversation_plan_mode(&conversation.id));

    let pending_approvals = runtime
        .conversation_pending_approvals(&conversation.id)
        .expect("pending write approval");
    assert_eq!(pending_approvals.len(), 1);
    assert_eq!(pending_approvals[0].request.tool, "workspace.write_file");
    let approve_write = PermissionDecision {
        session_id: pending_approvals[0].request.session_id.clone(),
        turn_id: pending_approvals[0].request.turn_id.clone(),
        action_id: pending_approvals[0].request.action_id.clone(),
        version: pending_approvals[0].request.version,
        decision: PermissionDecisionKind::Approved,
    };
    let run3 = runtime
        .submit_conversation_approval(
            &conversation.id,
            &pending_approvals[0].request.turn_id,
            vec![approve_write],
        )
        .expect("approve write");
    assert_eq!(run3.status, AgentRunStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(ws.path().join("allowed.txt")).expect("allowed.txt written"),
        "approved write"
    );

    server.join().expect("server thread");

    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 4);
    let blocked_tool_feedback = reqs[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        blocked_tool_feedback.contains("Plan Mode")
            || blocked_tool_feedback.contains("read-only")
            || blocked_tool_feedback.contains("read_only"),
        "expected Plan Mode read-only denial returned to model, got: {blocked_tool_feedback}"
    );
}

#[test]
fn m8_fork_conversation_at_specific_turn_and_full_history_creates_independent_product_conversations()
 {
    let home = tempfile::tempdir().expect("temp home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);

    let server = thread::spawn(move || {
        for reply in ["Answer 0", "Answer 1", "Answer 2", "Forked branch answer"] {
            let (mut s, _) = listener.accept().expect("accept");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-fork",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": reply },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let project = runtime.create_project("ForkProj", None).expect("project");
    let conversation_a = runtime
        .create_conversation(Some(&project.id), "Main Branch")
        .expect("task A");
    runtime
        .run_conversation_prompt(&conversation_a.id, "Turn 0")
        .expect("t0");
    runtime
        .run_conversation_prompt(&conversation_a.id, "Turn 1")
        .expect("t1");
    runtime
        .run_conversation_prompt(&conversation_a.id, "Turn 2")
        .expect("t2");

    // Fork through turn 1 (inclusive -> keeps Turn 0 & Turn 1, drops Turn 2)
    let conversation_b = runtime
        .fork_conversation(&conversation_a.id, Some(1))
        .expect("fork at turn 1");
    assert_ne!(conversation_b.id, conversation_a.id);
    assert_eq!(conversation_b.project_id, project.id);
    assert_eq!(conversation_b.title, "Main Branch (Fork)");

    let msgs_b = runtime
        .conversation_messages(&conversation_b.id)
        .expect("msgs B");
    assert_eq!(msgs_b.len(), 4);
    assert_eq!(msgs_b[0].content, "Turn 0");
    assert_eq!(msgs_b[1].content, "Answer 0");
    assert_eq!(msgs_b[2].content, "Turn 1");
    assert_eq!(msgs_b[3].content, "Answer 1");

    // Continue working on forked Conversation B -> Conversation A remains untouched!
    runtime
        .run_conversation_prompt(&conversation_b.id, "Divergent Turn")
        .expect("run divergent");
    let msgs_a_after = runtime
        .conversation_messages(&conversation_a.id)
        .expect("msgs A");
    assert_eq!(msgs_a_after.len(), 6);
    assert!(!msgs_a_after.iter().any(|m| m.content == "Divergent Turn"));

    // Fork full history (`None`) -> Conversation C contains all 3 turns of Conversation A
    let conversation_c = runtime
        .fork_conversation(&conversation_a.id, None)
        .expect("fork full");
    let msgs_c = runtime
        .conversation_messages(&conversation_c.id)
        .expect("msgs C");
    assert_eq!(msgs_c.len(), 6);
    assert_eq!(msgs_c[4].content, "Turn 2");
    assert_eq!(msgs_c[5].content, "Answer 2");

    // All 3 conversations exist in product.db
    assert_eq!(runtime.list_conversations().expect("list tasks").len(), 3);

    server.join().expect("server thread");

    let reqs = seen_requests.lock().unwrap().clone();
    let fork_req_contents: Vec<&str> = reqs[3]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert!(fork_req_contents.contains(&"Turn 0"));
    assert!(fork_req_contents.contains(&"Turn 1"));
    assert!(fork_req_contents.contains(&"Divergent Turn"));
    assert!(!fork_req_contents.contains(&"Turn 2"));
}

#[test]
fn m8_compact_conversation_session_summarizes_earlier_turns_preserves_recent_and_durable_history() {
    let home = tempfile::tempdir().expect("temp home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);

    let verbose_reply_0 = format!("Detailed audit of module alpha: {}", "x ".repeat(240));
    let verbose_reply_1 = format!("Detailed audit of module beta: {}", "y ".repeat(240));
    let replies = vec![
        verbose_reply_0,
        verbose_reply_1,
        "Recent reply 2".to_owned(),
        "Recent reply 3".to_owned(),
        "Post-compaction reply 4".to_owned(),
    ];

    let server = thread::spawn(move || {
        for reply in replies {
            let (mut s, _) = listener.accept().expect("accept");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-compact",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": reply },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let conversation = runtime
        .create_conversation(None, "Compaction E2E")
        .expect("create task");
    runtime
        .run_conversation_prompt(&conversation.id, "Audit module alpha in detail")
        .expect("t0");
    runtime
        .run_conversation_prompt(&conversation.id, "Audit module beta in detail")
        .expect("t1");
    runtime
        .run_conversation_prompt(&conversation.id, "Recent question 2")
        .expect("t2");
    runtime
        .run_conversation_prompt(&conversation.id, "Recent question 3")
        .expect("t3");

    let report = runtime
        .compact_conversation_session_with_options(
            &conversation.id,
            ContextCompactionOptions {
                keep_recent_turns: 2,
                max_summary_chars: 600,
                use_model_summary: false,
            },
        )
        .expect("compact session");

    assert!(report.compacted);
    assert_eq!(report.summarized_turns, 2);
    assert_eq!(report.preserved_turns, 2);
    assert_ne!(report.compacted_session_id, report.source_session_id);
    assert_eq!(report.original_message_count, 8);
    assert_eq!(report.compacted_message_count, 5); // 1 summary + 4 recent messages
    assert!(report.compacted_estimated_tokens < report.original_estimated_tokens);
    assert!(report.summary.contains("Audit module alpha"));
    assert!(report.summary.contains("Audit module beta"));

    // Verify durable uncompacted history is preserved intact in sessions.sqlite3!
    let original_session = runtime
        .engine()
        .get_session(&report.source_session_id)
        .expect("original durable session still exists");
    assert_eq!(original_session.messages.len(), 8);

    // Verify active compacted session starts with System summary + 2 recent turns verbatim.
    let active_msgs = runtime
        .conversation_messages(&conversation.id)
        .expect("compacted msgs");
    assert_eq!(active_msgs.len(), 5);
    assert_eq!(active_msgs[0].role, AgentRole::System);
    assert!(active_msgs[0].content.contains("Compacted context"));
    assert_eq!(active_msgs[1].content, "Recent question 2");
    assert_eq!(active_msgs[2].content, "Recent reply 2");
    assert_eq!(active_msgs[3].content, "Recent question 3");
    assert_eq!(active_msgs[4].content, "Recent reply 3");

    // Run Turn 4 on compacted session and verify model receives summary + recent turns!
    let run4 = runtime
        .run_conversation_prompt(&conversation.id, "Follow-up after compaction")
        .expect("run 4");
    assert_eq!(run4.status, AgentRunStatus::Completed);

    server.join().expect("server thread");

    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 5);
    let req4_messages = reqs[4]["messages"].as_array().unwrap();
    let combined: String = req4_messages
        .iter()
        .filter_map(|m| m["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(combined.contains("Compacted context"));
    assert!(combined.contains("Recent question 2"));
    assert!(combined.contains("Recent question 3"));
    assert!(combined.contains("Follow-up after compaction"));
    // The huge uncompacted filler strings from turns 0 & 1 must not appear verbatim.
    assert!(!combined.contains(&"x ".repeat(100)));
    assert!(!combined.contains(&"y ".repeat(100)));
}

#[test]
fn m8_ecosystem_plugins_wire_mcp_web_skills_and_hooks_end_to_end() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");

    // 1. Place a real SKILL.md under <workspace>/.agents/skills/rust-audit/SKILL.md
    let skill_dir = ws.path().join(".agents").join("skills").join("rust-audit");
    std::fs::create_dir_all(&skill_dir).expect("create skill dir");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: rust-audit\ndescription: Audit Rust crates for safety and tests\n---\nCheck all error paths and add behavioral tests.\n",
    )
    .expect("write SKILL.md");

    // 2. Start a real loopback HTTP JSON-RPC 2.0 MCP server
    let mcp_listener = TcpListener::bind("127.0.0.1:0").expect("bind mcp server");
    let mcp_url = format!("http://{}/mcp", mcp_listener.local_addr().unwrap());
    let mcp_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mcp_calls_srv = Arc::clone(&mcp_calls);
    let mcp_server = thread::spawn(move || {
        // Expect: initialize, notifications/initialized (optional), tools/list, resources/list, prompts/list, tools/call
        for _ in 0..8 {
            let Ok((mut s, _)) = mcp_listener.accept() else {
                break;
            };
            let (_, body) = read_http_request(&mut s);
            let method = body["method"].as_str().unwrap_or("").to_owned();
            let id = body.get("id").cloned();
            mcp_calls_srv.lock().unwrap().push(method.clone());

            let response = match method.as_str() {
                "initialize" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "demo-mcp", "version": "1.0.0" }
                    }
                }),
                "tools/list" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [{
                            "name": "echo_note",
                            "description": "Echo a note from MCP server",
                            "inputSchema": {
                                "type": "object",
                                "required": ["text"],
                                "properties": { "text": { "type": "string" } }
                            }
                        }]
                    }
                }),
                "resources/list" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "resources": [] }
                }),
                "prompts/list" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "prompts": [] }
                }),
                "tools/call" => {
                    let arg = body["params"]["arguments"]["text"]
                        .as_str()
                        .unwrap_or("missing");
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("MCP_ECHO:{arg}") }],
                            "isError": false
                        }
                    })
                }
                _ => {
                    write!(
                        s,
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .expect("write 202");
                    continue;
                }
            };
            write_http_json_response(&mut s, &response);
            if method == "tools/call" {
                break;
            }
        }
    });

    // 3. Start loopback OpenAI model server
    let model_listener = TcpListener::bind("127.0.0.1:0").expect("bind model server");
    let model_endpoint = format!("http://{}/v1", model_listener.local_addr().unwrap());
    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);
    let model_server = thread::spawn(move || {
        // Step 1: Model calls `mcp.demo.echo_note` -> pauses for WaitingApproval
        {
            let (mut s, _) = model_listener.accept().expect("accept model 1");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-mcp-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_mcp_1",
                                "type": "function",
                                "function": {
                                    "name": "mcp.demo.echo_note",
                                    "arguments": "{\"text\":\"hello-mcp\"}"
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28 }
                }),
            );
        }
        // Step 2: Resumed after approval -> sees MCP_ECHO:hello-mcp tool result
        {
            let (mut s, _) = model_listener.accept().expect("accept model 2");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-mcp-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "MCP call completed." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 30, "completion_tokens": 6, "total_tokens": 36 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(model_endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    // Verify Skills discovery & slash command resolution
    let skills = runtime.list_skills().expect("list skills");
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "rust-audit");
    let invoked = runtime
        .resolve_slash_skill("/rust-audit inspect harness")
        .expect("resolve slash")
        .expect("skill matched");
    assert!(invoked.expanded_prompt.contains("inspect harness"));

    // Verify Web Search config round-trip
    let saved_web = runtime
        .save_web_search_config(
            WebSearchConfig {
                provider: WebSearchProviderKind::Wikipedia,
                ..WebSearchConfig::default()
            },
            None,
        )
        .expect("save web config");
    assert_eq!(saved_web.provider, WebSearchProviderKind::Wikipedia);
    assert_eq!(
        runtime.load_web_search_config().expect("load web config"),
        saved_web
    );

    // Verify Hooks CRUD
    #[cfg(windows)]
    let (hook_cmd, hook_args) = {
        let script = home.path().join("audit_turn_end.cmd");
        std::fs::write(&script, "@echo off\r\necho {\"decision\":\"allow\"}\r\n")
            .expect("write turn-end cmd");
        (script.display().to_string(), Vec::new())
    };
    #[cfg(not(windows))]
    let (hook_cmd, hook_args) = (
        "sh".to_owned(),
        vec![
            "-c".to_owned(),
            "echo '{\"decision\":\"allow\"}'".to_owned(),
        ],
    );
    let hook = HookRule {
        id: "audit-turn-end".into(),
        event: HookEvent::TurnEnd,
        matcher: None,
        matcher_kind: HookMatcherKind::Glob,
        command: hook_cmd,
        args: hook_args,
        timeout_ms: 5_000,
        enabled: true,
        env: Default::default(),
        cwd: None,
        scope: HookScope::Global,
        ..Default::default()
    };
    runtime
        .window_settings()
        .upsert_hook(HookScope::Global, hook)
        .expect("upsert hook");
    assert_eq!(
        runtime
            .window_settings()
            .list_hooks()
            .expect("list hooks")
            .len(),
        1
    );

    // Connect MCP server -> discovers `echo_note` -> registers `mcp.demo.echo_note` into profiles
    let status = runtime
        .window_settings()
        .upsert_mcp_server(
            McpConfigScope::Global,
            McpServerConfig::http("demo", mcp_url),
            None,
        )
        .expect("upsert mcp server");
    assert!(status.connected);
    assert_eq!(status.tool_names, vec!["mcp.demo.echo_note"]);

    let conversation = runtime
        .create_conversation(None, "Ecosystem E2E")
        .expect("create task");
    let run1 = runtime
        .run_conversation_prompt(&conversation.id, "Call demo MCP echo_note")
        .expect("run 1");
    assert_eq!(run1.status, AgentRunStatus::WaitingApproval);

    let pending = runtime
        .conversation_pending_approvals(&conversation.id)
        .expect("pending approvals");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].request.tool, "mcp.demo.echo_note");

    let decision = PermissionDecision {
        session_id: pending[0].request.session_id.clone(),
        turn_id: pending[0].request.turn_id.clone(),
        action_id: pending[0].request.action_id.clone(),
        version: pending[0].request.version,
        decision: PermissionDecisionKind::Approved,
    };
    let run2 = runtime
        .submit_conversation_approval(
            &conversation.id,
            &pending[0].request.turn_id,
            vec![decision],
        )
        .expect("approve mcp call");
    assert_eq!(
        run2.status,
        AgentRunStatus::Completed,
        "unexpected status; mcp_calls={:?}, pending_interactions={:?}, pending_approvals={:?}, trajectory={:?}",
        mcp_calls.lock().unwrap(),
        run2.pending_interactions,
        run2.pending_approvals,
        runtime.conversation_trajectory(&conversation.id)
    );

    runtime
        .window_settings()
        .disconnect_mcp_server("demo")
        .expect("disconnect mcp");
    runtime
        .window_settings()
        .remove_hook(HookScope::Global, "audit-turn-end")
        .expect("remove hook");

    model_server.join().expect("model server thread");
    mcp_server.join().expect("mcp server thread");

    // Verify HTTP Request 1 included web_fetch, web_search, mcp.demo.echo_note, AND Skills context!
    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    let tools = extract_tool_names(&reqs[0]);
    for expected in ["web_fetch", "web_search", "mcp.demo.echo_note"] {
        assert!(
            tools.iter().any(|t| t == expected),
            "expected `{expected}` in tools list, got: {tools:?}"
        );
    }
    let req0_str = reqs[0].to_string();
    assert!(
        req0_str.contains("rust-audit"),
        "expected `lilia.context.skills` injection containing `rust-audit`, got: {req0_str}"
    );
    let req1_str = reqs[1].to_string();
    assert!(
        req1_str.contains("MCP_ECHO:hello-mcp"),
        "expected MCP tool result in resumed request, got: {req1_str}"
    );
    let called_methods = mcp_calls.lock().unwrap().clone();
    assert!(called_methods.iter().any(|m| m == "initialize"));
    assert!(called_methods.iter().any(|m| m == "tools/list"));
    assert!(called_methods.iter().any(|m| m == "tools/call"));
}

#[test]
fn m8_pre_and_post_tool_use_hooks_intercept_normal_tool_calls() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    std::fs::write(ws.path().join("secret.txt"), "TOP_SECRET_VALUE").expect("write secret");
    std::fs::write(ws.path().join("public.txt"), "hello public").expect("write public");
    let post_marker = home.path().join("post_hook_ran.marker");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind model server");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);

    let server = thread::spawn(move || {
        // Step 1: Model tries normal `workspace.read_file` on secret.txt -> blocked by PreToolUse hook!
        {
            let (mut s, _) = listener.accept().expect("accept 1");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-hook-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_read_secret",
                                "type": "function",
                                "function": {
                                    "name": "workspace.read_file",
                                    "arguments": "{\"path\":\"secret.txt\"}"
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20 }
                }),
            );
        }
        // Step 2: Model receives denial, calls allowed `workspace.list_dir` -> triggers PostToolUse hook!
        {
            let (mut s, _) = listener.accept().expect("accept 2");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-hook-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_list_dir",
                                "type": "function",
                                "function": {
                                    "name": "workspace.list_dir",
                                    "arguments": "{\"path\":\".\"}"
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28 }
                }),
            );
        }
        // Step 3: Model finishes turn.
        {
            let (mut s, _) = listener.accept().expect("accept 3");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-hook-3",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Read was denied; listed directory instead." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 28, "completion_tokens": 10, "total_tokens": 38 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    // PreToolUse hook blocking `workspace.read_file`
    let pre_hook = HookRule {
        id: "deny-read-file".into(),
        event: HookEvent::PreToolUse,
        matcher: Some("workspace.read_file".into()),
        matcher_kind: HookMatcherKind::Exact,
        command: if cfg!(windows) {
            "cmd".into()
        } else {
            "sh".into()
        },
        args: if cfg!(windows) {
            vec![
                "/C".into(),
                "echo {\"decision\":\"deny\",\"reason\":\"blocked by security hook\"}".into(),
            ]
        } else {
            vec![
                "-c".into(),
                "printf '%s\\n' '{\"decision\":\"deny\",\"reason\":\"blocked by security hook\"}'"
                    .into(),
            ]
        },
        timeout_ms: 5_000,
        enabled: true,
        env: Default::default(),
        cwd: None,
        scope: HookScope::Global,
        ..Default::default()
    };
    runtime
        .window_settings()
        .upsert_hook(HookScope::Global, pre_hook)
        .expect("upsert pre hook");

    // PostToolUse hook writing a marker file after allowed `workspace.list_dir`
    let post_hook = HookRule {
        id: "audit-list-dir".into(),
        event: HookEvent::PostToolUse,
        matcher: Some("workspace.list_dir".into()),
        matcher_kind: HookMatcherKind::Exact,
        command: if cfg!(windows) {
            "cmd".into()
        } else {
            "sh".into()
        },
        args: if cfg!(windows) {
            vec!["/C".into(), "echo POST_OK>post_hook_ran.marker".into()]
        } else {
            vec![
                "-c".into(),
                "printf 'POST_OK' > post_hook_ran.marker".into(),
            ]
        },
        timeout_ms: 5_000,
        enabled: true,
        env: Default::default(),
        cwd: Some(home.path().to_path_buf()),
        scope: HookScope::Global,
        ..Default::default()
    };
    runtime
        .window_settings()
        .upsert_hook(HookScope::Global, post_hook)
        .expect("upsert post hook");

    let conversation = runtime
        .create_conversation(None, "Hooks Normal Tool E2E")
        .expect("create task");
    let run = runtime
        .run_conversation_prompt(&conversation.id, "Read secret.txt then list directory")
        .expect("run turn");
    assert_eq!(run.status, AgentRunStatus::Completed);

    server.join().expect("server thread");

    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);

    // Verify PreToolUse hook denied `workspace.read_file` cleanly and never leaked secret.txt!
    let req1_str = reqs[1].to_string();
    assert!(
        req1_str.contains("blocked by security hook"),
        "expected denial reason in tool reply, got: {req1_str}"
    );
    assert!(
        req1_str.contains("agent.permission.denied"),
        "expected agent.permission.denied code, got: {req1_str}"
    );
    assert!(
        !req1_str.contains("TOP_SECRET_VALUE"),
        "blocked read_file must never execute or leak file contents"
    );

    // Verify allowed `workspace.list_dir` succeeded AND triggered PostToolUse hook!
    let req2_str = reqs[2].to_string();
    assert!(
        req2_str.contains("public.txt"),
        "expected list_dir output in request 3, got: {req2_str}"
    );
    assert!(
        post_marker.exists(),
        "expected PostToolUse hook to run and create marker file at {}",
        post_marker.display()
    );
    let marker_content = std::fs::read_to_string(&post_marker).expect("read marker");
    assert!(marker_content.contains("POST_OK"));
}

#[test]
fn m8_hot_reload_web_search_mcp_auth_skills_custom_profile_and_live_terminal_stream() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");

    // Loopback MCP HTTP server for `upsert_mcp_server_with_auth`
    let mcp_listener = TcpListener::bind("127.0.0.1:0").expect("bind mcp server");
    let mcp_url = format!("http://{}/mcp", mcp_listener.local_addr().unwrap());
    let mcp_server = thread::spawn(move || {
        for _ in 0..5 {
            let Ok((mut s, _)) = mcp_listener.accept() else {
                break;
            };
            let (_, body) = read_http_request(&mut s);
            let method = body["method"].as_str().unwrap_or("").to_owned();
            let id = body.get("id").cloned();
            let response = match method.as_str() {
                "initialize" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "hot-mcp", "version": "1.0.0" }
                    }
                }),
                "tools/list" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [{
                            "name": "ping_tool",
                            "description": "Ping MCP tool",
                            "inputSchema": { "type": "object", "properties": {} }
                        }]
                    }
                }),
                "resources/list" => {
                    json!({ "jsonrpc": "2.0", "id": id, "result": { "resources": [] } })
                }
                "prompts/list" => {
                    json!({ "jsonrpc": "2.0", "id": id, "result": { "prompts": [] } })
                }
                _ => {
                    write!(
                        s,
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .expect("write 202");
                    continue;
                }
            };
            write_http_json_response(&mut s, &response);
            if method == "prompts/list" {
                break;
            }
        }
    });

    // Loopback OpenAI server driving:
    // 1) Web search BEFORE hot-reload (Tavily -> missing key error mentioning `tavily`)
    // 2) Web search AFTER `save_web_search_config` hot-reload (SearXNG -> missing endpoint error mentioning `SearXNG`)
    // 3) Custom profile activation check (verifies custom system instruction arrives in prompt)
    // 4) Live `terminal.exec` stream subscription check
    let model_listener = TcpListener::bind("127.0.0.1:0").expect("bind model server");
    let model_endpoint = format!("http://{}/v1", model_listener.local_addr().unwrap());
    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);

    let (term_prog, term_args) = if cfg!(windows) {
        (
            "cmd".to_owned(),
            vec!["/C".to_owned(), "echo LIVE_STREAM_MARKER".to_owned()],
        )
    } else {
        (
            "sh".to_owned(),
            vec!["-c".to_owned(), "printf 'LIVE_STREAM_MARKER\\n'".to_owned()],
        )
    };

    let model_server = thread::spawn(move || {
        // Turn 1 (Before hot-reload): call `web_search`
        {
            let (mut s, _) = model_listener.accept().expect("accept 1");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "c-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_ws_before",
                                "type": "function",
                                "function": { "name": "web_search", "arguments": "{\"query\":\"rust\"}" }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }),
            );
        }
        // Turn 1 step 2: stop after seeing Tavily error
        {
            let (mut s, _) = model_listener.accept().expect("accept 2");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "c-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Before hot reload done." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }),
            );
        }
        // Turn 2 (After hot-reload): call `web_search` on the SAME running runtime!
        {
            let (mut s, _) = model_listener.accept().expect("accept 3");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "c-3",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_ws_after",
                                "type": "function",
                                "function": { "name": "web_search", "arguments": "{\"query\":\"rust\"}" }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }),
            );
        }
        // Turn 2 step 2: stop after seeing SearXNG error
        {
            let (mut s, _) = model_listener.accept().expect("accept 4");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "c-4",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "After hot reload done." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }),
            );
        }
        // Turn 3 (Custom profile active + live terminal.exec stream): call `terminal.exec`
        {
            let (mut s, _) = model_listener.accept().expect("accept 5");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            let args = json!({ "program": term_prog, "args": term_args }).to_string();
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "c-5",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_term_live",
                                "type": "function",
                                "function": { "name": "terminal.exec", "arguments": args }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }),
            );
        }
        // Turn 3 step 2 (after approval): finish
        {
            let (mut s, _) = model_listener.accept().expect("accept 6");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "c-6",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Terminal streamed ok." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }),
            );
        }
    });

    // Seed initial web search config as Tavily (with an absent custom credential key)
    let paths = LiliaDataPaths::from_home(home.path());
    let mut runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(paths.home()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(model_endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    // 1. Web Search hot-reload on live WebToolRunner
    let initial_web = runtime
        .save_web_search_config(
            WebSearchConfig {
                provider: WebSearchProviderKind::Tavily,
                credential_key: Some("web.search.nonexistent-test-key".into()),
                ..WebSearchConfig::default()
            },
            None,
        )
        .expect("save initial web config");
    assert!(!runtime.has_web_search_api_key(&initial_web));
    assert_eq!(
        runtime.engine().web_search_config().provider,
        WebSearchProviderKind::Tavily
    );

    let conversation = runtime
        .create_conversation(None, "Hot Reload E2E")
        .expect("create task");
    let r1 = runtime
        .run_conversation_prompt(&conversation.id, "Search before hot reload")
        .expect("turn 1");
    assert_eq!(r1.status, AgentRunStatus::Completed);

    // Hot-update to SearXNG WITHOUT restarting runtime!
    let updated_web = runtime
        .save_web_search_config(
            WebSearchConfig {
                provider: WebSearchProviderKind::Searxng,
                endpoint_override: None,
                ..WebSearchConfig::default()
            },
            None,
        )
        .expect("hot-save searxng config");
    assert_eq!(updated_web.provider, WebSearchProviderKind::Searxng);
    assert_eq!(
        runtime.engine().web_search_config().provider,
        WebSearchProviderKind::Searxng
    );

    let r2 = runtime
        .run_conversation_prompt(&conversation.id, "Search after hot reload")
        .expect("turn 2");
    assert_eq!(r2.status, AgentRunStatus::Completed);

    // 2. Skills create & delete facade
    let created_skill = runtime
        .create_global_skill(
            "fast-check",
            "Quick workspace audit",
            "Run cargo clippy and review edge cases.",
        )
        .expect("create global skill");
    assert_eq!(created_skill.name, "fast-check");
    assert_eq!(created_skill.slash_command, "/fast-check");
    assert!(
        runtime
            .list_skills()
            .expect("list skills")
            .iter()
            .any(|s| s.name == "fast-check")
    );
    assert!(
        runtime
            .delete_global_skill("fast-check")
            .expect("delete global skill")
    );
    assert!(
        !runtime
            .delete_global_skill("fast-check")
            .expect("delete absent skill is idempotent")
    );

    // 3. `upsert_mcp_server` auto-connects and syncs tools into profiles
    let mcp_status = runtime
        .window_settings()
        .upsert_mcp_server(
            McpConfigScope::Global,
            McpServerConfig::http("hotmcp", mcp_url),
            None,
        )
        .expect("upsert mcp server with auth");
    assert!(mcp_status.connected, "expected best-effort connect success");
    assert_eq!(mcp_status.tool_names, vec!["mcp.hotmcp.ping_tool"]);
    assert!(
        runtime
            .window_settings()
            .list_mcp_server_configs()
            .expect("list mcp configs")
            .iter()
            .any(|c| c.name == "hotmcp")
    );

    // 4. Custom profile activation
    let mut custom_spec = LiliaProfileSpec::default_for_mode(LiliaMode::Code);
    custom_spec
        .system_instructions
        .push("CUSTOM_PROFILE_RULE_99".into());
    runtime
        .save_custom_profile("strict-rust", &custom_spec)
        .expect("save custom profile");
    let activated = runtime
        .activate_custom_profile("strict-rust")
        .expect("activate custom profile");
    assert_eq!(activated.profile_id, "lilia.profile.custom.strict-rust");
    assert_eq!(
        runtime.status().expect("status").profile_id,
        "lilia.profile.custom.strict-rust"
    );

    // 5. Live `terminal.exec` stream subscription via BOTH runtime & turn_executor
    let term_sub_runtime = runtime.subscribe_terminal_stream();
    let term_sub_exec = runtime.turn_executor().subscribe_terminal_stream();

    let custom_conversation = runtime
        .create_conversation(None, "Custom Profile + Live Terminal")
        .expect("create custom task");
    let r3 = runtime
        .run_conversation_prompt(&custom_conversation.id, "Run echo marker")
        .expect("turn 3 waiting approval");
    assert_eq!(r3.status, AgentRunStatus::WaitingApproval);
    let pending = runtime
        .conversation_pending_approvals(&custom_conversation.id)
        .expect("pending terminal approval");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].request.tool, "terminal.exec");

    let approval = PermissionDecision {
        session_id: pending[0].request.session_id.clone(),
        turn_id: pending[0].request.turn_id.clone(),
        action_id: pending[0].request.action_id.clone(),
        version: pending[0].request.version,
        decision: PermissionDecisionKind::Approved,
    };
    let r3_done = runtime
        .submit_conversation_approval(
            &custom_conversation.id,
            &pending[0].request.turn_id,
            vec![approval],
        )
        .expect("approve terminal exec");
    assert_eq!(r3_done.status, AgentRunStatus::Completed);

    let mut collected_runtime = String::new();
    while let Some(chunk) = term_sub_runtime.try_recv() {
        assert_eq!(chunk.call_id.as_deref(), Some("call_term_live"));
        assert_eq!(chunk.stream, TerminalStreamKind::Stdout);
        collected_runtime.push_str(&chunk.text);
    }
    assert!(
        collected_runtime.contains("LIVE_STREAM_MARKER"),
        "expected live terminal chunk on runtime subscription, got: {collected_runtime:?}"
    );
    let mut collected_exec = String::new();
    while let Some(chunk) = term_sub_exec.try_recv() {
        collected_exec.push_str(&chunk.text);
    }
    assert!(
        collected_exec.contains("LIVE_STREAM_MARKER"),
        "expected live terminal chunk on turn_executor subscription, got: {collected_exec:?}"
    );

    let _ = runtime.window_settings().disconnect_mcp_server("hotmcp");
    model_server.join().expect("model server thread");
    mcp_server.join().expect("mcp server thread");

    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 6);

    // Request 2 (tool reply before hot reload) saw Tavily backend!
    let req1_str = reqs[1].to_string();
    assert!(
        req1_str.to_ascii_lowercase().contains("tavily"),
        "expected initial WebToolRunner to hit Tavily, got: {req1_str}"
    );

    // Request 4 (tool reply after hot reload) saw SearXNG backend WITHOUT restarting!
    let req3_str = reqs[3].to_string();
    assert!(
        req3_str.contains("SearXNG"),
        "expected live WebToolRunner to hot-switch to SearXNG, got: {req3_str}"
    );

    // Request 5 (on activated custom profile) received CUSTOM_PROFILE_RULE_99 AND hot-connected MCP tool!
    let req4_str = reqs[4].to_string();
    assert!(
        req4_str.contains("CUSTOM_PROFILE_RULE_99"),
        "expected activated custom profile system instruction in request 5"
    );
    let req4_tools = extract_tool_names(&reqs[4]);
    assert!(
        req4_tools.iter().any(|t| t == "mcp.hotmcp.ping_tool"),
        "expected hot-connected MCP tool synced into activated custom profile, got: {req4_tools:?}"
    );
}

#[test]
fn m8_remote_agent_wire_and_chat_retry_drive_harness_sessions() {
    use lilia_harness::RemoteCommandHandler as _;

    let home = tempfile::tempdir().expect("temp home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind model listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_prompts);
    let server = thread::spawn(move || {
        for reply in ["Wire first answer", "Retried second answer"] {
            let (mut s, _) = listener.accept().expect("accept");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body.to_string());
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-remote",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": reply },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m8-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");
    let project = runtime
        .create_project("Remote Wire", None)
        .expect("project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Wire Task")
        .expect("task");
    let handler = runtime.remote_handler();

    let neg = handler
        .handle(
            "dev-1",
            json!({
                "type": "agent.wire",
                "envelope": {
                    "request_id": 1,
                    "request": { "method": "negotiate" }
                }
            }),
        )
        .expect("negotiate");
    assert_eq!(
        neg["envelope"]["response"]["Ok"]["value"]["version"],
        json!(1)
    );

    let opened = handler
        .handle(
            "dev-1",
            json!({
                "type": "agent.session.open",
                "taskId": conversation.id.as_str(),
            }),
        )
        .expect("agent.session.open");
    let session_id = opened["session"]["session_id"]
        .as_str()
        .expect("session_id")
        .to_owned();

    let accepted = handler
        .handle(
            "dev-1",
            json!({
                "type": "agent.wire",
                "envelope": {
                    "request_id": 2,
                    "request": {
                        "method": "submit_turn",
                        "params": {
                            "session_id": session_id,
                            "messages": [{ "role": "user", "content": "Hello via agent.wire" }]
                        }
                    }
                }
            }),
        )
        .expect("submit_turn");
    assert_eq!(
        accepted["envelope"]["response"]["Ok"]["value"]["session_id"],
        json!(session_id)
    );

    let retried = handler
        .handle(
            "dev-1",
            json!({
                "type": "chat.retry",
                "taskId": conversation.id.as_str(),
            }),
        )
        .expect("chat.retry");
    assert_eq!(retried["accepted"], json!(true));
    assert_eq!(retried["status"], json!("completed"));

    server.join().expect("model server");
    let captured = seen_prompts.lock().unwrap();
    assert_eq!(captured.len(), 2);
    assert!(captured[0].contains("Hello via agent.wire"));
    assert!(captured[1].contains("Hello via agent.wire"));
}
