mod support;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use lilia_contracts::{Actor, IdempotencyKey, MemoryAuthor, ProductCommandMeta};
use lilia_harness::{
    LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaProfileSpec, LiliaProviderConfig,
    ProductWorkflowRunStatus, ReloadOptions, SaveAutomationInput, ScaffoldPluginRequest,
    SubAgentRunStatus, SubagentExecutionMode, SubagentSpawnRequest, SubagentTaskSpec,
    UserPluginKind,
};
use lilia_product::{MemoryChange, MemoryPatch, MemoryPlace, ProductCommand};
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{AgentRunStatus, CredentialRef};
use rusqlite::Connection;
use serde_json::{Value, json};

struct TestCredentialBroker;

impl CredentialBroker for TestCredentialBroker {
    fn resolve(&self, _credential: CredentialRef) -> CredentialFuture {
        Box::pin(async { CredentialValue::new("test-m10-key") })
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
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
}

fn openai_provider(endpoint: String) -> LiliaProviderConfig {
    LiliaProviderConfig::OpenAi {
        provider_id: "m10-provider".to_owned(),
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

fn request_messages_text(body: &Value) -> String {
    body["messages"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|m| m.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[test]
fn m10_subagent_agent_as_tool_parallel_delegation_scope_and_abort() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);
    let slow_child_received = Arc::new(AtomicBool::new(false));
    let slow_child_received_srv = Arc::clone(&slow_child_received);
    let release_slow_child = Arc::new(AtomicBool::new(false));
    let release_slow_child_srv = Arc::clone(&release_slow_child);

    // Handle up to 6 model calls:
    // 1. Parent Turn 1 Step 1 -> calls `subagent.spawn` (agent_as_tool, allowed_tools: [workspace.read_file, subagent.spawn])
    // 2. Child 1 (agent_as_tool) -> returns child answer
    // 3. Parent Turn 1 Step 2 -> receives child answer, completes
    // 4 & 5. Parallel spawn (2 concurrent children) -> both complete
    // 6. Slow child for abort_subagent test -> signals `slow_child_received` and waits until cancelled/released
    let server = thread::spawn(move || {
        for _ in 0..6 {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let seen_clone = Arc::clone(&seen_srv);
            let slow_rx = Arc::clone(&slow_child_received_srv);
            let slow_rel = Arc::clone(&release_slow_child_srv);
            thread::spawn(move || {
                let (_, body) = read_http_request(&mut s);
                let text = request_messages_text(&body);
                seen_clone.lock().unwrap().push(body.clone());

                if text.contains("SLOW_CHILD_ABORT_PROBE") {
                    slow_rx.store(true, Ordering::SeqCst);
                    for _ in 0..200 {
                        if slow_rel.load(Ordering::SeqCst) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(15));
                    }
                    write_http_json_response(
                        &mut s,
                        &json!({
                            "id": "chatcmpl-slow",
                            "object": "chat.completion",
                            "model": "gpt-4o-mini",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "slow finished" },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                        }),
                    );
                    return;
                }

                if text.contains("CHILD_PARALLEL_A") {
                    write_http_json_response(
                        &mut s,
                        &json!({
                            "id": "chatcmpl-par-a",
                            "object": "chat.completion",
                            "model": "gpt-4o-mini",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "PARALLEL_RESULT_A" },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17 }
                        }),
                    );
                    return;
                }

                if text.contains("CHILD_PARALLEL_B") {
                    write_http_json_response(
                        &mut s,
                        &json!({
                            "id": "chatcmpl-par-b",
                            "object": "chat.completion",
                            "model": "gpt-4o-mini",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "PARALLEL_RESULT_B" },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17 }
                        }),
                    );
                    return;
                }

                if text.contains("SUBAGENT_REVIEW_PROMPT") && !text.contains("DELEGATE_FROM_PARENT")
                {
                    write_http_json_response(
                        &mut s,
                        &json!({
                            "id": "chatcmpl-child-1",
                            "object": "chat.completion",
                            "model": "gpt-4o-mini",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "CHILD_REVIEW_OK" },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 15, "completion_tokens": 6, "total_tokens": 21 }
                        }),
                    );
                    return;
                }

                if text.contains("CHILD_REVIEW_OK") {
                    write_http_json_response(
                        &mut s,
                        &json!({
                            "id": "chatcmpl-parent-2",
                            "object": "chat.completion",
                            "model": "gpt-4o-mini",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "Parent integrated CHILD_REVIEW_OK." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 30, "completion_tokens": 8, "total_tokens": 38 }
                        }),
                    );
                    return;
                }

                // Parent Turn 1 Step 1 -> invoke `subagent.spawn` as tool
                let args = json!({
                    "mode": "agent_as_tool",
                    "role": "reviewer",
                    "prompt": "SUBAGENT_REVIEW_PROMPT",
                    "allowed_tools": ["workspace.read_file", "subagent.spawn"],
                    "max_steps": 3,
                    "read_only": true
                })
                .to_string();
                write_http_json_response(
                    &mut s,
                    &json!({
                        "id": "chatcmpl-parent-1",
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [{
                                    "id": "call_sub_1",
                                    "type": "function",
                                    "function": {
                                        "name": "subagent.spawn",
                                        "arguments": args
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30 }
                    }),
                );
            });
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m10-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let conversation = runtime
        .create_conversation(None, "M10 Subagent E2E")
        .expect("create task");

    // 1. AgentAsTool via real LLM tool call `subagent.spawn`
    let parent_run = runtime
        .run_conversation_prompt(&conversation.id, "DELEGATE_FROM_PARENT")
        .expect("run parent turn");
    assert_eq!(parent_run.status, AgentRunStatus::Completed);
    assert!(
        parent_run
            .messages
            .iter()
            .any(|m| m.content.contains("Parent integrated CHILD_REVIEW_OK"))
    );

    // Verify child tool scope intersection: `workspace.read_file` kept, `subagent.spawn` & `terminal.exec` stripped!
    let reqs = seen_requests.lock().unwrap().clone();
    let child_req = reqs
        .iter()
        .find(|r| {
            let txt = request_messages_text(r);
            txt.contains("SUBAGENT_REVIEW_PROMPT") && !txt.contains("DELEGATE_FROM_PARENT")
        })
        .expect("child HTTP request observed");
    let child_tools = extract_tool_names(child_req);
    assert!(
        child_tools.iter().any(|t| t == "workspace.read_file"),
        "expected workspace.read_file in child tools, got: {child_tools:?}"
    );
    assert!(
        !child_tools.iter().any(|t| t == "subagent.spawn"),
        "subagent.spawn must be stripped to prevent recursion: {child_tools:?}"
    );
    assert!(
        !child_tools.iter().any(|t| t == "terminal.exec"),
        "terminal.exec must be excluded by scope intersection: {child_tools:?}"
    );

    // Parent session must project the completed subagent node via `AgentEvent::SubAgentStatus`!
    let subagents = runtime
        .conversation_subagents(&conversation.id)
        .expect("task subagents");
    assert_eq!(subagents.len(), 1);
    assert_eq!(subagents[0].status, SubAgentRunStatus::Completed);
    assert!(subagents[0].summary.contains("CHILD_REVIEW_OK"));

    // 2. Parallel subagent fan-out
    let parallel_res = runtime
        .spawn_subagent(
            &conversation.id,
            SubagentSpawnRequest {
                mode: SubagentExecutionMode::Parallel,
                prompt: None,
                role: None,
                tasks: vec![
                    SubagentTaskSpec {
                        prompt: "CHILD_PARALLEL_A".into(),
                        title: None,
                        role: Some("analyst-a".into()),
                        allowed_tools: vec!["workspace.read_file".into()],
                        max_steps: Some(2),
                        max_total_tokens: Some(4_000),
                        read_only: true,
                        inherit_conversation: false,
                        isolate_worktree: false,
                    },
                    SubagentTaskSpec {
                        prompt: "CHILD_PARALLEL_B".into(),
                        title: None,
                        role: Some("analyst-b".into()),
                        allowed_tools: vec!["workspace.read_file".into()],
                        max_steps: Some(2),
                        max_total_tokens: Some(4_000),
                        read_only: true,
                        inherit_conversation: false,
                        isolate_worktree: false,
                    },
                ],
                allowed_tools: Vec::new(),
                max_steps: None,
                max_total_tokens: None,
                read_only: true,
                inherit_conversation: false,
                isolate_worktree: false,
                ..Default::default()
            },
        )
        .expect("parallel spawn");
    assert_eq!(parallel_res.mode, SubagentExecutionMode::Parallel);
    assert_eq!(parallel_res.runs.len(), 2);
    assert!(
        parallel_res
            .runs
            .iter()
            .all(|r| r.status == SubAgentRunStatus::Completed)
    );
    assert!(
        parallel_res
            .runs
            .iter()
            .any(|r| r.output.contains("PARALLEL_RESULT_A"))
    );
    assert!(
        parallel_res
            .runs
            .iter()
            .any(|r| r.output.contains("PARALLEL_RESULT_B"))
    );

    // 3. Live `abort_subagent` on a running slow child
    let executor = runtime.turn_executor();
    let conversation_id_bg = conversation.id.clone();
    let slow_handle = thread::spawn(move || {
        executor.spawn_subagent(
            &conversation_id_bg,
            SubagentSpawnRequest {
                mode: SubagentExecutionMode::AgentAsTool,
                prompt: Some("SLOW_CHILD_ABORT_PROBE".into()),
                role: Some("slow-worker".into()),
                tasks: Vec::new(),
                allowed_tools: vec!["workspace.read_file".into()],
                max_steps: Some(2),
                max_total_tokens: None,
                read_only: true,
                inherit_conversation: false,
                isolate_worktree: false,
                ..Default::default()
            },
        )
    });

    for _ in 0..200 {
        if slow_child_received.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        slow_child_received.load(Ordering::SeqCst),
        "slow child request should reach loopback server"
    );

    let active_nodes = runtime
        .conversation_subagents(&conversation.id)
        .expect("subagents while slow");
    let running_id = active_nodes
        .iter()
        .find(|n| {
            matches!(
                n.status,
                SubAgentRunStatus::Queued | SubAgentRunStatus::Running
            )
        })
        .map(|n| n.subagent_id.clone())
        .expect("expected active running subagent");

    assert!(
        runtime
            .abort_subagent(&conversation.id, &running_id)
            .expect("abort subagent"),
        "abort_subagent must return true for active child"
    );
    release_slow_child.store(true, Ordering::SeqCst);

    let aborted_res = slow_handle
        .join()
        .expect("join slow thread")
        .expect("spawn_subagent returns Cancelled outcome");
    assert_eq!(aborted_res.runs.len(), 1);
    assert_eq!(aborted_res.runs[0].status, SubAgentRunStatus::Cancelled);

    let final_nodes = runtime
        .conversation_subagents(&conversation.id)
        .expect("final subagents");
    let cancelled_node = final_nodes
        .iter()
        .find(|n| n.subagent_id == running_id)
        .expect("cancelled node present");
    assert_eq!(cancelled_node.status, SubAgentRunStatus::Cancelled);

    server.join().expect("server thread");
}

#[test]
fn m10_memory_auto_extraction_crud_and_context_provider_injection() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_requests);
    let server = thread::spawn(move || {
        for idx in 0..2 {
            let (mut s, _) = listener.accept().expect("accept");
            let (_, body) = read_http_request(&mut s);
            seen_srv.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": format!("chatcmpl-mem-{idx}"),
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": format!("Ack turn {idx}") },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 18, "completion_tokens": 5, "total_tokens": 23 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m10-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let project = runtime
        .create_project("Memory Project", Some(&ws.path().to_string_lossy()))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Memory E2E")
        .expect("create task");

    support::save_memory(
        &runtime,
        MemoryPlace::Global,
        "Coding Style",
        "MANUAL_MEMORY_TOKEN_RUST2024",
    );

    // Turn 1: explicit directive triggers post-turn auto-extraction into product.db
    let run1 = runtime
        .run_conversation_prompt(
            &conversation.id,
            "Remember that we use AUTO_MEMORY_TOKEN_NANAUI for desktop UI.",
        )
        .expect("turn 1");
    assert_eq!(run1.status, AgentRunStatus::Completed);

    let memories = runtime.product_service().memories().unwrap();
    let found = memories
        .iter()
        .find(|memory| memory.content.text.contains("AUTO_MEMORY_TOKEN_NANAUI"))
        .expect("a memory from the turn");
    assert_eq!(found.origin, MemoryAuthor::AutoExtracted);
    assert_eq!(found.project_id.as_ref(), Some(&project.id));
    let versions = runtime
        .product_service()
        .memory_versions(&found.id, None, 10)
        .unwrap();
    assert_eq!(
        versions.items[0].conversation_id.as_ref(),
        Some(&conversation.id)
    );

    // Turn 2: `lilia.context.memory` must inject BOTH manual & auto-extracted memories into the HTTP model request!
    let run2 = runtime
        .run_conversation_prompt(
            &conversation.id,
            "What UI stack and Rust edition do we use?",
        )
        .expect("turn 2");
    assert_eq!(run2.status, AgentRunStatus::Completed);

    server.join().expect("server thread");

    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    let req2_text = request_messages_text(&reqs[1]);
    assert!(
        req2_text.contains("MANUAL_MEMORY_TOKEN_RUST2024"),
        "expected manual memory injected into Turn 2 HTTP request: {req2_text}"
    );
    assert!(
        req2_text.contains("AUTO_MEMORY_TOKEN_NANAUI"),
        "expected auto-extracted memory injected into Turn 2 HTTP request: {req2_text}"
    );
}

/// Answers every request with a text of its own and returns the requests as they came in.
fn answering_server(count: usize) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        (0..count)
            .map(|number| {
                let (mut stream, _) = listener.accept().expect("accept");
                let (_, body) = read_http_request(&mut stream);
                let answer = json!({ "role": "assistant", "content": format!("Answer {number}") });
                write_http_json_response(
                    &mut stream,
                    &json!({
                        "id": format!("chatcmpl-{number}"),
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{ "index": 0, "message": answer, "finish_reason": "stop" }],
                        "usage": { "prompt_tokens": 18, "completion_tokens": 5, "total_tokens": 23 }
                    }),
                );
                body
            })
            .collect()
    });
    (endpoint, server)
}

#[test]
fn memories_are_sent_with_their_message_and_not_again() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    std::fs::write(ws.path().join("AGENTS.md"), "RULES_OF_THE_PROJECT").unwrap();
    let (endpoint, server) = answering_server(3);
    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m10-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");
    let project = runtime
        .create_project("P", Some(&ws.path().to_string_lossy()))
        .unwrap();
    let conversation = runtime.create_conversation(Some(&project.id), "C").unwrap();
    for word in ["postgresql", "wgpu"] {
        let memory =
            support::save_memory(&runtime, MemoryPlace::Global, word, &format!("ON_{word}"));
        let key = IdempotencyKey::new(word).unwrap();
        let mut meta = ProductCommandMeta::create(word, key).unwrap();
        meta.actor = Some(Actor::User);
        meta.expected_revision = Some(memory.revision.into());
        let patch = MemoryPatch {
            always: Some(false),
            ..MemoryPatch::default()
        };
        let change = MemoryChange::Edit(patch);
        let command = ProductCommand::ChangeMemory {
            id: memory.id,
            change,
        };
        let service = runtime.product_service();
        service.execute(&meta, &command).unwrap();
    }
    for prompt in ["first PostgreSQL", "second WGPU", "third"] {
        let run = runtime.run_conversation_prompt(&conversation.id, prompt);
        assert_eq!(run.unwrap().status, AgentRunStatus::Completed);
    }
    let requests = server.join().expect("server thread");
    let given = |word: &str| -> Vec<bool> {
        let texts = requests.iter().map(request_messages_text);
        texts.map(|text| text.contains(word)).collect()
    };
    assert_eq!(given("ON_postgresql"), [true, false, false]);
    assert_eq!(given("ON_wgpu"), [false, true, false]);

    // Each request begins with the fixed context and all finished turns of the one before, so that
    // the provider can reuse them.
    let messages = |request: &Value| request["messages"].as_array().unwrap().clone();
    for (number, pair) in requests.windows(2).enumerate() {
        let (before, after) = (messages(&pair[0]), messages(&pair[1]));
        let mut pairs = before.iter().zip(&after);
        let first_changed = pairs.position(|(one, other)| one != other).unwrap();
        let of_turns = before[..first_changed]
            .iter()
            .filter(|message| message["role"] != "system");
        assert_eq!(of_turns.count(), number * 2);
        assert_eq!(after[first_changed]["role"], "user");
    }
}

#[test]
fn m10_automation_crud_toggle_run_now_and_tick_due_persists_workflow_runs() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let server = thread::spawn(move || {
        for idx in 0..2 {
            let (mut s, _) = listener.accept().expect("accept");
            let (_, _body) = read_http_request(&mut s);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": format!("chatcmpl-auto-{idx}"),
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": format!("AUTOMATION_SUMMARY_{idx}") },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 14, "completion_tokens": 5, "total_tokens": 19 }
                }),
            );
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("m10-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let saved = runtime
        .save_automation(SaveAutomationInput {
            id: Some("auto-check".into()),
            name: "Daily Status Check".into(),
            prompt: "Report workspace health".into(),
            interval_secs: 3600,
            enabled: true,
            ..Default::default()
        })
        .expect("save automation");
    assert_eq!(runtime.list_automations().expect("list").len(), 1);
    assert!(saved.enabled);

    // Tick immediately executes due automation and persists a Completed run.
    let ticked = support::run_due(&runtime);
    assert_eq!(ticked.len(), 1);
    assert_eq!(ticked[0].status, ProductWorkflowRunStatus::Completed);
    assert_eq!(ticked[0].summary, "AUTOMATION_SUMMARY_0");

    // Immediate second tick does NOT re-fire because interval is 3600s.
    assert!(support::run_due(&runtime).is_empty());

    // Explicit `run_automation_now` runs immediately on demand.
    let manual_run = runtime.run_automation_now("auto-check").expect("run now");
    assert_eq!(manual_run.status, ProductWorkflowRunStatus::Completed);
    assert_eq!(manual_run.summary, "AUTOMATION_SUMMARY_1");

    let runs = runtime
        .list_automation_runs(Some("auto-check"))
        .expect("list runs");
    assert_eq!(runs.len(), 2);

    let toggled = runtime
        .toggle_automation("auto-check", false)
        .expect("disable");
    assert!(!toggled.enabled);
    assert!(runtime.delete_automation("auto-check").expect("delete"));
    assert!(runtime.list_automations().expect("list empty").is_empty());

    server.join().expect("server thread");
}

#[test]
fn m10_legacy_import_custom_profiles_and_creator_live_reload_profile_sync() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let legacy_dir = tempfile::tempdir().expect("legacy dir");
    let legacy_db_path = legacy_dir.path().join("lilia.db");

    // 1. Create a realistic legacy SQLite DB and verify preview + idempotent import + untouched bytes.
    {
        let conn = Connection::open(&legacy_db_path).expect("create legacy db");
        conn.execute_batch(
            "CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, workspace_path TEXT);
             CREATE TABLE tasks (id TEXT PRIMARY KEY, project_id TEXT, title TEXT NOT NULL, status TEXT);
             INSERT INTO projects VALUES ('leg-p1', 'Legacy Project', 'G:/LegacyRepo');
             INSERT INTO tasks VALUES ('leg-t1', 'leg-p1', 'Imported Task One', 'open');",
        )
        .expect("seed legacy db");
    }
    let before_bytes = std::fs::read(&legacy_db_path).expect("read legacy bytes");

    let mut runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Creator,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let preview = runtime
        .preview_legacy_import(&legacy_db_path)
        .expect("preview legacy import");
    assert_eq!(preview.counts.projects, 1);
    assert_eq!(preview.counts.tasks, 1);

    let report = runtime
        .execute_legacy_import(&legacy_db_path)
        .expect("execute legacy import");
    assert_eq!(report.imported.projects, 1);
    assert_eq!(report.imported.tasks, 1);

    let runs = runtime.list_migration_runs().expect("list migration runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "completed");

    let after_bytes = std::fs::read(&legacy_db_path).expect("re-read legacy bytes");
    assert_eq!(
        before_bytes, after_bytes,
        "legacy DB must never be modified during read-only import"
    );

    // 2. Named custom profiles CRUD + safe-name validation
    let mut custom = LiliaProfileSpec::default_for_mode(LiliaMode::Code);
    custom
        .system_instructions
        .push("Always verify security boundaries.".into());
    runtime
        .save_custom_profile("sec-auditor", &custom)
        .expect("save custom profile");
    assert!(runtime.save_custom_profile("../escape", &custom).is_err());
    let loaded = runtime
        .load_custom_profile("sec-auditor")
        .expect("load custom profile");
    assert_eq!(loaded.profile_id, "lilia.profile.custom.sec-auditor");
    assert_eq!(
        runtime
            .list_custom_profiles()
            .expect("list custom profiles")
            .len(),
        1
    );
    assert!(
        runtime
            .delete_custom_profile("sec-auditor")
            .expect("delete custom profile")
    );

    // 3. Creator live-reloaded user plugin tools appear in Creator, Standard, and Code
    //    profiles (so installed plugins work in daily modes), while Minimal stays isolated.
    let scaffold_req =
        ScaffoldPluginRequest::new("live-echo", "Live Echo", "Runnable test process plugin")
            .with_tool_name("live.echo")
            .with_kind(UserPluginKind::Process);
    runtime
        .scaffold_user_plugin(scaffold_req)
        .expect("scaffold process plugin");
    support::allow_plugin(&runtime, "live-echo");
    let receipt = runtime
        .reload_user_plugin_live("live-echo", &ReloadOptions::default())
        .expect("live reload process plugin");
    assert_eq!(receipt.generation, 2);
    assert!(receipt.live_process_attached);

    for profile_id in [
        "lilia.profile.creator",
        "lilia.profile.standard",
        "lilia.profile.code",
    ] {
        let profile_tools: Vec<String> = runtime
            .engine()
            .tools_for_profile(profile_id)
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert!(
            profile_tools.iter().any(|t| t == "live.echo"),
            "Profile `{profile_id}` must expose live-reloaded user plugin tool `live.echo`, got: {profile_tools:?}"
        );
    }
    let minimal_tools: Vec<String> = runtime
        .engine()
        .tools_for_profile("lilia.profile.minimal")
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(
        !minimal_tools.iter().any(|t| t == "live.echo"),
        "Minimal profile must NOT expose Creator user plugin tools"
    );

    // 4. Production default browser uses native_or_unavailable (reports "chromium-cdp" or "unavailable", never panics).
    assert!(matches!(
        runtime.browser_backend_name(),
        "chromium-cdp" | "unavailable"
    ));

    runtime.creator_plugin_runtime().shutdown_all();
}

#[test]
fn legacy_import_populates_memories_automations_and_hydrates_conversation_messages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("lilia-home");
    let legacy_db = dir.path().join("legacy.db");

    let conn = Connection::open(&legacy_db).expect("create legacy db");
    conn.execute_batch(
        r#"
        CREATE TABLE projects (
            id TEXT PRIMARY KEY, name TEXT NOT NULL, workspace_path TEXT,
            pinned INTEGER, sort_order INTEGER, status TEXT
        );
        CREATE TABLE tasks (
            id TEXT PRIMARY KEY, project_id TEXT, title TEXT NOT NULL,
            description TEXT, status TEXT, priority TEXT,
            legacy_backend TEXT, legacy_session_id TEXT, created_at INTEGER, updated_at INTEGER
        );
        CREATE TABLE messages (
            id TEXT PRIMARY KEY, conversation_id TEXT, task_id TEXT,
            role TEXT, content TEXT, created_at INTEGER
        );
        CREATE TABLE memories (
            id TEXT PRIMARY KEY, scope TEXT, key TEXT, content TEXT,
            project_id TEXT, created_at INTEGER
        );
        CREATE TABLE automations (
            id TEXT PRIMARY KEY, name TEXT NOT NULL, enabled INTEGER,
            schedule TEXT, prompt TEXT, project_id TEXT
        );
        INSERT INTO projects VALUES ('proj-leg', 'Legacy App', NULL, 0, 0, 'active');
        INSERT INTO tasks VALUES ('task-leg', 'proj-leg', 'Imported Task', NULL, 'waiting', 'normal', 'codex', 's-1', 1700000000, 1700000010);
        INSERT INTO messages VALUES ('m1', NULL, 'task-leg', 'user', 'Previous question', 1700000001);
        INSERT INTO messages VALUES ('m2', NULL, 'task-leg', 'assistant', 'Previous answer', 1700000002);
        INSERT INTO memories VALUES ('mem-leg', 'project', 'conventions', 'Use strict clippy', 'proj-leg', 1700000003);
        INSERT INTO automations VALUES ('auto-leg', 'Every 5m', 1, '5m', 'Check status', 'proj-leg');
        "#,
    )
    .expect("seed legacy db");
    drop(conn);

    let runtime = LiliaHarnessRuntime::open(support::writer(&home), LiliaMode::Standard)
        .expect("open runtime");
    let report = runtime
        .execute_legacy_import(&legacy_db)
        .expect("execute legacy import");
    assert_eq!(report.imported.memories, 1);
    assert_eq!(report.imported.automations, 1);
    assert_eq!(report.imported.messages, 2);

    // 1. Memory visible
    let memories = runtime.product_service().memories().expect("list memories");
    assert_eq!(memories.len(), 1);
    assert_eq!(memories[0].content.title, "conventions");
    assert_eq!(memories[0].content.text, "Use strict clippy");
    assert_eq!(memories[0].origin, MemoryAuthor::Imported);
    assert_eq!(
        memories[0].project_id.as_ref().map(|id| id.as_str()),
        Some("proj-leg")
    );

    // 2. Automation keeps interval_secs=300 and project_id='proj-leg'
    let automations = runtime.list_automations().expect("list automations");
    let auto = automations
        .iter()
        .find(|a| a.id == "auto-leg")
        .expect("imported automation exists");
    assert_eq!(auto.interval_secs, 300);
    assert_eq!(auto.project_id.as_deref(), Some("proj-leg"));
    assert_eq!(auto.prompt, "Check status");

    // 3. Imported conversation session hydrates legacy messages
    let conversation_id = lilia_contracts::ConversationId::new("task-leg").expect("task id");
    let session = runtime
        .conversation_bridge()
        .ensure_conversation_session(&conversation_id)
        .expect("ensure imported task session");
    assert_eq!(session.messages.len(), 2);
    assert_eq!(session.messages[0].content, "Previous question");
    assert_eq!(session.messages[1].content, "Previous answer");
}

#[test]
fn ptc_parallel_executes_concurrently_and_boot_autoconnects_mcp_servers() {
    use lilia_harness::{McpConfigScope, McpServerConfig};

    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let paths = LiliaDataPaths::from_home(home.path());

    // Pre-seed an enabled MCP server BEFORE runtime boot to verify boot auto-connect.
    let mcp_listener = TcpListener::bind("127.0.0.1:0").expect("bind mcp listener");
    let mcp_url = format!("http://{}/mcp", mcp_listener.local_addr().unwrap());
    let mcp_stop = Arc::new(AtomicBool::new(false));
    let mcp_stop_srv = Arc::clone(&mcp_stop);
    let _ = mcp_listener.set_nonblocking(true);
    let mcp_server = thread::spawn(move || {
        while !mcp_stop_srv.load(Ordering::Relaxed) {
            match mcp_listener.accept() {
                Ok((mut stream, _)) => {
                    thread::spawn(move || {
                        let _ = stream.set_nonblocking(false);
                        let (_, body) = read_http_request(&mut stream);
                        let id = body.get("id").cloned().unwrap_or(Value::Null);
                        let method = body
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        match method {
                            "initialize" => write_http_json_response(
                                &mut stream,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "protocolVersion": "2024-11-05",
                                        "serverInfo": { "name": "slowmcp", "version": "1.0" },
                                        "capabilities": { "tools": {} }
                                    }
                                }),
                            ),
                            "notifications/initialized" => write_http_json_response(
                                &mut stream,
                                &json!({ "jsonrpc": "2.0", "result": {} }),
                            ),
                            "tools/list" => write_http_json_response(
                                &mut stream,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "tools": [{
                                            "name": "slow_echo",
                                            "description": "Sleeps 250ms and echoes value",
                                            "inputSchema": {
                                                "type": "object",
                                                "properties": { "val": { "type": "string" } },
                                                "required": ["val"]
                                            }
                                        }]
                                    }
                                }),
                            ),
                            "tools/call" => {
                                thread::sleep(Duration::from_millis(250));
                                let val = body["params"]["arguments"]["val"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned();
                                write_http_json_response(
                                    &mut stream,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {
                                            "content": [{ "type": "text", "text": format!("echo:{val}") }]
                                        }
                                    }),
                                );
                            }
                            _ => write_http_json_response(
                                &mut stream,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                            ),
                        }
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    std::fs::write(workspace.path().join("one.txt"), "alpha-one").expect("write one.txt");
    std::fs::write(workspace.path().join("two.txt"), "beta-two").expect("write two.txt");

    let model_listener = TcpListener::bind("127.0.0.1:0").expect("bind model listener");
    let model_endpoint = format!("http://{}/v1", model_listener.local_addr().unwrap());
    let model_server = thread::spawn(move || {
        // Turn 1: model issues `run_tool_program` running two `workspace.read_file` calls via tools.parallel
        let (mut s1, _) = model_listener.accept().expect("accept req 1");
        let (_, _req1) = read_http_request(&mut s1);
        let script = r#"
let results = tools.parallel([
    { tool: "workspace.read_file", input: { path: "one.txt" } },
    { tool: "workspace.read_file", input: { path: "two.txt" } }
]);
return results;
"#;
        write_http_json_response(
            &mut s1,
            &json!({
                "id": "chatcmpl-ptc-1",
                "object": "chat.completion",
                "model": "gpt-4o-mini",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": "call_ptc_parallel",
                            "type": "function",
                            "function": {
                                "name": "run_tool_program",
                                "arguments": json!({ "script": script }).to_string()
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20 }
            }),
        );

        let (mut s2, _) = model_listener.accept().expect("accept req 2");
        let (_, req2) = read_http_request(&mut s2);
        let tool_msg_content = req2["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .find(|m| m["role"] == "tool")
            .and_then(|m| m["content"].as_str())
            .expect("tool result message");
        let parsed_tool_out: Value =
            serde_json::from_str(tool_msg_content).expect("valid JSON tool output");
        assert_eq!(parsed_tool_out["parallel_batches"], json!(1));
        assert_eq!(parsed_tool_out["tool_calls_executed"], json!(2));
        let serialized_out = parsed_tool_out["final_output"].to_string();
        assert!(
            serialized_out.contains("alpha-one") && serialized_out.contains("beta-two"),
            "expected both parallel file contents in tool output, got: {parsed_tool_out}"
        );
        write_http_json_response(
            &mut s2,
            &json!({
                "id": "chatcmpl-ptc-2",
                "object": "chat.completion",
                "model": "gpt-4o-mini",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": format!("Parallel ok: {}", req2["messages"].as_array().map_or(0, |a| a.len())) },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 6, "total_tokens": 16 }
            }),
        );

        // Turn 2: Code-mode PTC script attempting creator.inspect_runtime must be denied by profile allowlist
        let (mut s3, _) = model_listener.accept().expect("accept req 3");
        let (_, _req3) = read_http_request(&mut s3);
        write_http_json_response(
            &mut s3,
            &json!({
                "id": "chatcmpl-ptc-3",
                "object": "chat.completion",
                "model": "gpt-4o-mini",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": "call_ptc_forbidden_creator",
                            "type": "function",
                            "function": {
                                "name": "run_tool_program",
                                "arguments": json!({ "script": "return tools.creator.inspect_runtime({});" }).to_string()
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20 }
            }),
        );

        let (mut s4, _) = model_listener.accept().expect("accept req 4");
        let (_, req4) = read_http_request(&mut s4);
        let deny_msgs = req4["messages"].to_string();
        assert!(
            deny_msgs.contains("not allowed in the active profile"),
            "expected Code-mode profile allowlist rejection for creator.inspect_runtime, got: {deny_msgs}"
        );
        write_http_json_response(
            &mut s4,
            &json!({
                "id": "chatcmpl-ptc-4",
                "object": "chat.completion",
                "model": "gpt-4o-mini",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "Denied as expected" },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 6, "total_tokens": 16 }
            }),
        );
    });

    {
        let seed_store = lilia_harness::McpConfigStore::from_data_paths(
            &paths,
            Some(workspace.path().to_path_buf()),
        );
        seed_store
            .upsert_server(
                McpConfigScope::Project,
                McpServerConfig::http("slowmcp", &mcp_url),
            )
            .expect("seed mcp config");
        let seeded = seed_store.load_scope(McpConfigScope::Project).unwrap();
        lilia_storage::ProjectConsent::new(paths.home(), workspace.path())
            .record(&seeded[0].project_command(), true)
            .expect("allow the project server");
    }

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(paths.home()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.path().to_path_buf()),
            providers: vec![openai_provider(model_endpoint)],
            default_provider_id: Some("m10-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    // Verify boot auto-connected `slowmcp` without manual `connect_mcp_server`.
    let statuses = runtime
        .window_settings()
        .list_mcp_servers()
        .expect("list mcp servers");
    assert!(
        statuses.iter().any(|s| s.name == "slowmcp" && s.connected),
        "expected slowmcp auto-connected at boot, got: {statuses:?}"
    );

    let project = runtime
        .create_project("PTC Parallel", Some(&workspace.path().to_string_lossy()))
        .expect("project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Parallel Test")
        .expect("task");
    let res = runtime
        .run_conversation_prompt(
            &conversation.id,
            "Run two workspace.read_file calls in parallel",
        )
        .expect("run task");
    assert_eq!(res.status, AgentRunStatus::Completed);

    let res_deny = runtime
        .run_conversation_prompt(
            &conversation.id,
            "Attempt creator.inspect_runtime in Code mode",
        )
        .expect("run deny check task");
    assert_eq!(res_deny.status, AgentRunStatus::Completed);

    // Also verify true wall-clock parallelism of tools.parallel with 250ms async calls (< 475ms, >= 200ms).
    struct SlowReadDispatcher;
    impl lilia_plugin_ptc::PtcToolDispatcher for SlowReadDispatcher {
        fn call_tool<'a>(
            &'a self,
            _descriptor: &'a mutsuki_agent_contracts::AgentToolDescriptor,
            request: mutsuki_agent_contracts::AgentToolExecuteRequest,
        ) -> lilia_plugin_ptc::PtcDispatchFuture<'a> {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                Ok(json!({ "echo": request.input["val"] }))
            })
        }
    }
    let reg = mutsuki_agent_services::ToolRegistry::default();
    reg.register(mutsuki_agent_contracts::AgentToolDescriptor {
        side_effect: mutsuki_agent_contracts::ToolSideEffect::WorkspaceRead,
        requires_approval: false,
        ..mutsuki_agent_contracts::AgentToolDescriptor::new(
            "slow.echo",
            "test.slow/echo@1",
            "Slow read echo",
        )
    })
    .expect("register slow.echo");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");
    let started = std::time::Instant::now();
    let parallel_res = rt
        .block_on(lilia_plugin_ptc::evaluate_script(
            &lilia_plugin_ptc::PtcScriptProgram {
                script: r#"return tools.parallel([
                    { tool: "slow.echo", input: { val: "one" } },
                    { tool: "slow.echo", input: { val: "two" } }
                ]);"#
                    .to_owned(),
                max_steps: None,
                max_parallel_calls: None,
                max_output_bytes: None,
                timeout_ms: None,
            },
            &reg,
            &SlowReadDispatcher,
            &lilia_plugin_ptc::PtcPluginConfig::new(),
            &lilia_plugin_ptc::PtcEvalOptions::default(),
        ))
        .expect("parallel evaluate_script");
    let elapsed = started.elapsed();
    assert_eq!(parallel_res.parallel_batches, 1);
    assert_eq!(parallel_res.tool_calls_executed, 2);
    assert!(
        elapsed >= Duration::from_millis(200) && elapsed < Duration::from_millis(475),
        "expected parallel batch in [200ms, 475ms), elapsed={elapsed:?}"
    );

    mcp_stop.store(true, Ordering::Release);
    model_server.join().expect("model server");
    mcp_server.join().expect("mcp server");
}
