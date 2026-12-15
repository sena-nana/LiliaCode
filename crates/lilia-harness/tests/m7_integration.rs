use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use lilia_harness::{
    AgentContentPart, HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaProviderConfig, LiliaProviderProfile, ModelStreamEvent, ResourceAccess, ResourceId,
    ResourceLifetime, ResourceRef, ResourceSealState, ResourceSemantic, delete_provider_secret,
    is_local_keyless_endpoint, test_provider_connection,
};
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{AgentRole, AgentRunStatus, CredentialRef};
use serde_json::{Value, json};
use uuid::Uuid;

struct TestCredentialBroker;

impl CredentialBroker for TestCredentialBroker {
    fn resolve(&self, _credential: CredentialRef) -> CredentialFuture {
        Box::pin(async { CredentialValue::new("test-loopback-key") })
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

fn write_http_json_response(stream: &mut TcpStream, status_line: &str, body: &Value) {
    let payload = body.to_string();
    write!(
        stream,
        "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
    .expect("write HTTP response");
}

fn openai_provider(
    provider_id: &str,
    endpoint: String,
    model: &str,
    is_default: bool,
) -> LiliaProviderConfig {
    LiliaProviderConfig::OpenAi {
        provider_id: provider_id.to_owned(),
        endpoint,
        model: model.to_owned(),
        credential: CredentialRef {
            credential_id: "test-key".into(),
            revision: 1,
        },
        credentials: Arc::new(TestCredentialBroker),
        set_as_default: is_default,
    }
}

#[test]
fn dynamic_workspace_resolver_routes_each_task_to_its_own_project_directory() {
    let home = tempfile::tempdir().expect("temp home");
    let dir_a = tempfile::tempdir().expect("dir_a");
    let dir_b = tempfile::tempdir().expect("dir_b");
    std::fs::write(dir_a.path().join("alpha.txt"), "secret-alpha-content").expect("write alpha");
    std::fs::write(dir_b.path().join("beta.txt"), "secret-beta-content").expect("write beta");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        // Turn 1 (project A): tool call workspace.read_file alpha.txt -> final reply
        {
            let (mut s, _) = listener.accept().expect("accept 1");
            let _ = read_http_request(&mut s);
            write_http_json_response(
                &mut s,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_a",
                                "type": "function",
                                "function": {
                                    "name": "workspace.read_file",
                                    "arguments": "{\"path\":\"alpha.txt\"}"
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }),
            );
        }
        {
            let (mut s, _) = listener.accept().expect("accept 2");
            let req = read_http_request(&mut s).1;
            let messages = req["messages"].as_array().expect("messages");
            let tool_msg = messages
                .iter()
                .find(|m| m["role"] == "tool")
                .and_then(|m| m["content"].as_str())
                .expect("tool result");
            assert!(
                tool_msg.contains("secret-alpha-content"),
                "expected project A file content, got: {tool_msg}"
            );
            write_http_json_response(
                &mut s,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Read alpha ok" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 5, "total_tokens": 25 }
                }),
            );
        }
        // Turn 2 (project B): tool call workspace.read_file beta.txt -> final reply
        {
            let (mut s, _) = listener.accept().expect("accept 3");
            let _ = read_http_request(&mut s);
            write_http_json_response(
                &mut s,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-3",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_b",
                                "type": "function",
                                "function": {
                                    "name": "workspace.read_file",
                                    "arguments": "{\"path\":\"beta.txt\"}"
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }),
            );
        }
        {
            let (mut s, _) = listener.accept().expect("accept 4");
            let req = read_http_request(&mut s).1;
            let messages = req["messages"].as_array().expect("messages");
            let tool_msg = messages
                .iter()
                .find(|m| m["role"] == "tool")
                .and_then(|m| m["content"].as_str())
                .expect("tool result");
            assert!(
                tool_msg.contains("secret-beta-content"),
                "expected project B file content, got: {tool_msg}"
            );
            write_http_json_response(
                &mut s,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-4",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Read beta ok" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 5, "total_tokens": 25 }
                }),
            );
        }
    });

    // Boot WITHOUT any static workspace_root — TaskWorkspaceResolver must route dynamically!
    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: None,
            providers: vec![openai_provider(
                "test-openai",
                endpoint,
                "gpt-4o-mini",
                true,
            )],
            default_provider_id: Some("test-openai".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let proj_a = runtime
        .create_project("Project A", Some(&dir_a.path().display().to_string()))
        .expect("create proj A");
    let proj_b = runtime
        .create_project("Project B", Some(&dir_b.path().display().to_string()))
        .expect("create proj B");
    let task_a = runtime
        .create_task(Some(&proj_a.id), "Task #1")
        .expect("task A");
    let task_b = runtime
        .create_task(Some(&proj_b.id), "Task #2")
        .expect("task B");

    let res_a = runtime
        .run_task_prompt(&task_a.id, "Read alpha.txt from project A")
        .expect("run task A");
    assert_eq!(res_a.status, AgentRunStatus::Completed);

    let res_b = runtime
        .run_task_prompt(&task_b.id, "Read beta.txt from project B")
        .expect("run task B");
    assert_eq!(res_b.status, AgentRunStatus::Completed);

    // Also verify auto-title updated the default "Task #*" titles cleanly.
    let tasks = runtime.list_tasks().expect("list tasks");
    let updated_a = tasks.iter().find(|t| t.id == task_a.id).expect("find A");
    assert_eq!(updated_a.title, "Read alpha.txt from project A");

    server.join().expect("server thread");
}

#[test]
fn hot_provider_keyless_localhost_default_switch_delete_and_connection_test() {
    let home = tempfile::tempdir().expect("temp home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let server = thread::spawn(move || {
        // Expect 1 GET /v1/models connection probe + 1 POST /v1/chat/completions
        let (mut probe_stream, _) = listener.accept().expect("accept probe");
        let (headers, _) = read_http_request(&mut probe_stream);
        assert!(headers.starts_with("GET /v1/models"));
        write_http_json_response(
            &mut probe_stream,
            "HTTP/1.1 200 OK",
            &json!({ "object": "list", "data": [{ "id": "qwen2.5-coder:7b" }] }),
        );

        let (mut chat_stream, _) = listener.accept().expect("accept chat");
        let (_, body) = read_http_request(&mut chat_stream);
        assert_eq!(body["model"].as_str(), Some("qwen2.5-coder:7b"));
        write_http_json_response(
            &mut chat_stream,
            "HTTP/1.1 200 OK",
            &json!({
                "id": "chatcmpl-local",
                "object": "chat.completion",
                "model": "qwen2.5-coder:7b",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "Local Ollama hello" },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9 }
            }),
        );
    });

    assert!(is_local_keyless_endpoint(&endpoint));
    assert!(!is_local_keyless_endpoint("https://api.openai.com/v1"));

    // Boot with ZERO providers initially.
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard)
        .expect("open without providers");
    assert!(!runtime.has_registered_provider());

    let local_profile = LiliaProviderProfile {
        id: "ollama-local".into(),
        label: "Ollama 本地".into(),
        protocol_family: "openai.chat-completions".into(),
        endpoint: endpoint.clone(),
        model: "qwen2.5-coder:7b".into(),
        credential_key: String::new(),
        is_default: true,
        ..Default::default()
    };

    let probe = test_provider_connection(&local_profile, None).expect("probe connection");
    assert!(probe.ok, "probe should succeed: {probe:?}");
    assert_eq!(probe.status_code, Some(200));

    // Save keyless localhost provider: must hot-register into engine without restart!
    let saved = runtime
        .save_provider_profile(local_profile)
        .expect("save keyless local profile");
    assert_eq!(saved.len(), 1);
    assert!(runtime.has_registered_provider());

    let task = runtime
        .create_task(None, "Local test")
        .expect("create task");
    let result = runtime
        .run_task_prompt(&task.id, "Say hello")
        .expect("run local turn");
    assert_eq!(result.status, AgentRunStatus::Completed);
    let msgs = runtime.task_messages(&task.id).expect("messages");
    assert!(
        msgs.iter()
            .any(|m| m.role == AgentRole::Assistant && m.content == "Local Ollama hello")
    );

    // Also test secret write + cleanup with unique test-only keychain key, then delete provider profile.
    let test_key = format!("test.lilia.{}", Uuid::new_v4());
    let keyed_profile = LiliaProviderProfile {
        id: "test-cloud".into(),
        label: "Test Cloud".into(),
        protocol_family: "openai.chat-completions".into(),
        endpoint: "https://api.openai.com/v1".into(),
        model: "gpt-4o-mini".into(),
        credential_key: test_key.clone(),
        is_default: true,
        ..Default::default()
    };
    let _ = runtime
        .save_provider_profile_with_secret(keyed_profile, Some("sk-test-1234567890"))
        .expect("save keyed profile");
    let remaining = runtime
        .delete_provider_profile("test-cloud")
        .expect("delete keyed profile");
    let _ = delete_provider_secret(&test_key);
    assert_eq!(remaining.len(), 1);
    assert!(
        remaining[0].is_default,
        "ollama-local promoted back to default"
    );
    assert_eq!(
        runtime.engine().default_provider_id().as_deref(),
        Some("ollama-local")
    );

    server.join().expect("server thread");
}

#[test]
fn save_provider_profile_overwrites_secret_and_updates_models_without_reentering_secret() {
    if !lilia_platform::check_keyring_status().available {
        return;
    }
    struct ProviderSecretGuard(String);
    impl Drop for ProviderSecretGuard {
        fn drop(&mut self) {
            let _ = delete_provider_secret(&self.0);
        }
    }

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
    let test_key = format!("test.lilia.provider.{}", Uuid::new_v4());
    let _cleanup = ProviderSecretGuard(test_key.clone());

    let initial = LiliaProviderProfile {
        id: "opencode-go-test".into(),
        label: "OpenCode Go".into(),
        protocol_family: "openai.chat-completions".into(),
        endpoint: "https://opencode.ai/inference/go/openai/v1".into(),
        model: "deepseek-v4.1-flash".into(),
        credential_key: test_key.clone(),
        is_default: true,
        models: vec!["deepseek-v4.1-flash".into()],
        ..Default::default()
    };
    runtime
        .save_provider_profile_with_secret(initial.clone(), Some("sk-initial"))
        .expect("initial save");
    assert!(runtime.has_registered_provider());

    runtime
        .save_provider_profile_with_secret(initial.clone(), Some("sk-updated"))
        .expect("overwrite secret save");
    assert_eq!(
        lilia_harness::resolve_provider_credential(&test_key)
            .expect("resolve updated credential")
            .as_deref(),
        Some("sk-updated")
    );

    let mut updated_models = initial;
    updated_models.models.push("qwen4-max".into());
    let saved = runtime
        .save_provider_profile_with_secret(updated_models, None)
        .expect("update models without re-entering secret");
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].models,
        vec!["deepseek-v4.1-flash", "qwen4-max"]
    );
    assert!(runtime.has_registered_provider());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_save_provider_rotates_credential_key_when_existing_entry_owned_by_another_binary() {
    if !lilia_platform::check_keyring_status().available {
        return;
    }

    struct SeededAndRotatedGuard {
        seeded_key: String,
        rotated_key: Option<String>,
    }

    impl Drop for SeededAndRotatedGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("/usr/bin/security")
                .args([
                    "delete-generic-password",
                    "-s",
                    lilia_platform::DEFAULT_CREDENTIAL_SERVICE,
                    "-a",
                    &self.seeded_key,
                ])
                .output();
            if let Some(rotated) = self.rotated_key.as_deref() {
                let _ = delete_provider_secret(rotated);
            }
        }
    }

    let seeded_key = format!("test.lilia.crossbin.provider.{}", Uuid::new_v4());
    let mut guard = SeededAndRotatedGuard {
        seeded_key: seeded_key.clone(),
        rotated_key: None,
    };

    let status = std::process::Command::new("/usr/bin/security")
        .args([
            "add-generic-password",
            "-s",
            lilia_platform::DEFAULT_CREDENTIAL_SERVICE,
            "-a",
            &seeded_key,
            "-w",
            "old-secret",
        ])
        .status()
        .expect("run /usr/bin/security add-generic-password");
    assert!(status.success(), "failed to seed keychain entry");

    let home = tempfile::tempdir().expect("temp home");
    let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");

    let profile = LiliaProviderProfile {
        id: "opencode-go-test".into(),
        label: "OpenCode Go".into(),
        protocol_family: "openai.chat-completions".into(),
        endpoint: "https://opencode.ai/inference/go/openai/v1".into(),
        model: "deepseek-v4.1-flash".into(),
        credential_key: seeded_key.clone(),
        is_default: true,
        models: vec!["deepseek-v4.1-flash".into()],
        ..Default::default()
    };

    runtime
        .save_provider_profile_with_secret(profile.clone(), None)
        .expect("save metadata without re-entering secret");
    assert!(runtime.has_registered_provider());

    let saved = runtime
        .save_provider_profile_with_secret(profile, Some("sk-rotated-fresh"))
        .expect("save with new secret should rotate credential_key");
    let rotated = saved[0].credential_key.clone();
    guard.rotated_key = Some(rotated.clone());

    assert_ne!(rotated, seeded_key);
    assert!(
        rotated.starts_with("provider.opencode-go-test."),
        "unexpected rotated key: {rotated}"
    );
    assert_eq!(
        lilia_harness::resolve_provider_credential(&rotated)
            .expect("resolve rotated credential")
            .as_deref(),
        Some("sk-rotated-fresh")
    );
}

#[test]
fn streaming_sse_delivers_live_deltas_and_supports_interrupt_and_edit_regenerate() {
    let home = tempfile::tempdir().expect("temp home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind sse server");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_prompts_server = Arc::clone(&seen_prompts);
    let slow_req_received = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slow_req_received_srv = Arc::clone(&slow_req_received);

    let server = thread::spawn(move || {
        // Request 1: chunked SSE with reasoning + 2 content chunks
        {
            let (mut stream, _) = listener.accept().expect("accept sse 1");
            let (_, body) = read_http_request(&mut stream);
            assert_eq!(body["stream"].as_bool(), Some(true));
            let last_user = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "user")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_owned();
            seen_prompts_server.lock().unwrap().push(last_user);

            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let chunks = [
                json!({"choices":[{"index":0,"delta":{"reasoning_content":"Think step 1."},"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{"content":"Hello "},"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{"content":"Stream!"},"finish_reason":"stop"}], "usage":{"prompt_tokens":8,"completion_tokens":4,"total_tokens":12}}),
            ];
            for chunk in chunks {
                write!(stream, "data: {chunk}\n\n").unwrap();
                stream.flush().unwrap();
                thread::sleep(Duration::from_millis(15));
            }
            write!(stream, "data: [DONE]\n\n").unwrap();
            stream.flush().unwrap();
        }
        // Request 2 (regenerate): non-SSE JSON response
        {
            let (mut stream, _) = listener.accept().expect("accept regen 2");
            let (_, body) = read_http_request(&mut stream);
            let last_user = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "user")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_owned();
            seen_prompts_server.lock().unwrap().push(last_user);
            write_http_json_response(
                &mut stream,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-regen",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Regenerated reply" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 8, "completion_tokens": 3, "total_tokens": 11 }
                }),
            );
        }
        // Request 3 (edit user turn 0 and resend)
        {
            let (mut stream, _) = listener.accept().expect("accept edit 3");
            let (_, body) = read_http_request(&mut stream);
            let last_user = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "user")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_owned();
            seen_prompts_server.lock().unwrap().push(last_user);
            write_http_json_response(
                &mut stream,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-edit",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Edited branch reply" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 8, "completion_tokens": 3, "total_tokens": 11 }
                }),
            );
        }
        // Request 4 (slow turn that gets interrupted)
        {
            let (mut stream, _) = listener.accept().expect("accept slow 4");
            let _ = read_http_request(&mut stream);
            slow_req_received_srv.store(true, std::sync::atomic::Ordering::Release);
            thread::sleep(Duration::from_secs(2));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![openai_provider(
                "stream-provider",
                endpoint,
                "gpt-4o-mini",
                true,
            )],
            default_provider_id: Some("stream-provider".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let proj = runtime.create_project("Demo", None).expect("project");
    let task = runtime
        .create_task(Some(&proj.id), "Initial Title")
        .expect("task");
    let session = runtime.ensure_task_session(&task.id).expect("session");
    let stream_handle = runtime
        .subscribe_session_stream(&session.session_id)
        .expect("subscribe");

    let collected_reasoning = Arc::new(Mutex::new(String::new()));
    let collected_text = Arc::new(Mutex::new(String::new()));
    let stop_reader = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader_r = Arc::clone(&collected_reasoning);
    let reader_t = Arc::clone(&collected_text);
    let reader_stop = Arc::clone(&stop_reader);
    let reader = thread::spawn(move || {
        while !reader_stop.load(std::sync::atomic::Ordering::Acquire) {
            if let Some(ev) = stream_handle.live.recv_timeout(Duration::from_millis(10)) {
                match ev.event {
                    ModelStreamEvent::ReasoningDelta { text, .. } => {
                        reader_r.lock().unwrap().push_str(&text);
                    }
                    ModelStreamEvent::MessageDelta { text, .. } => {
                        reader_t.lock().unwrap().push_str(&text);
                    }
                    _ => {}
                }
            }
        }
        while let Some(ev) = stream_handle.live.try_recv() {
            match ev.event {
                ModelStreamEvent::ReasoningDelta { text, .. } => {
                    reader_r.lock().unwrap().push_str(&text);
                }
                ModelStreamEvent::MessageDelta { text, .. } => {
                    reader_t.lock().unwrap().push_str(&text);
                }
                _ => {}
            }
        }
    });

    let run1 = runtime
        .run_task_prompt(&task.id, "First prompt")
        .expect("run 1");
    stop_reader.store(true, std::sync::atomic::Ordering::Release);
    reader.join().expect("join reader");
    assert_eq!(run1.status, AgentRunStatus::Completed);
    assert_eq!(
        collected_reasoning.lock().unwrap().as_str(),
        "Think step 1."
    );
    assert_eq!(collected_text.lock().unwrap().as_str(), "Hello Stream!");

    // Regenerate last reply
    let run2 = runtime.regenerate_last_reply(&task.id).expect("regenerate");
    assert_eq!(run2.status, AgentRunStatus::Completed);
    let msgs2 = runtime.task_messages(&task.id).expect("msgs 2");
    assert!(msgs2.iter().any(|m| m.content == "Regenerated reply"));
    assert!(!msgs2.iter().any(|m| m.content == "Hello Stream!"));

    // Edit user turn 0 and resend
    let run3 = runtime
        .edit_and_resend_user_message(&task.id, 0, "Edited prompt")
        .expect("edit resend");
    assert_eq!(run3.status, AgentRunStatus::Completed);
    let msgs3 = runtime.task_messages(&task.id).expect("msgs 3");
    assert!(
        msgs3
            .iter()
            .any(|m| m.role == AgentRole::User && m.content == "Edited prompt")
    );
    assert!(!msgs3.iter().any(|m| m.content == "First prompt"));

    // Rename & delete lifecycle
    let renamed_p = runtime
        .rename_project(&proj.id, "Renamed Project")
        .expect("rename project");
    assert_eq!(renamed_p.name, "Renamed Project");
    let renamed_t = runtime
        .rename_task(&task.id, "Renamed Task")
        .expect("rename task");
    assert_eq!(renamed_t.title, "Renamed Task");

    // Interrupt slow turn deterministically once the server receives the in-flight HTTP request
    let executor = runtime.turn_executor();
    let tid_bg = task.id.clone();
    let bg_turn = thread::spawn(move || executor.run_task_prompt(&tid_bg, "Slow prompt"));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !slow_req_received.load(std::sync::atomic::Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for slow request to reach server"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let interrupted = runtime.interrupt_task(&task.id).expect("interrupt task");
    assert!(interrupted, "in-flight slow turn must be interrupted");
    let bg_res = bg_turn.join().expect("join slow turn");
    assert!(
        matches!(bg_res, Err(HarnessError::Cancelled { .. })),
        "interrupted turn must return HarnessError::Cancelled, got: {bg_res:?}"
    );

    runtime.delete_task(&task.id).expect("delete task");
    runtime.delete_project(&proj.id).expect("delete project");

    let prompts = seen_prompts.lock().unwrap().clone();
    assert_eq!(prompts[0], "First prompt");
    assert_eq!(prompts[1], "First prompt");
    assert_eq!(prompts[2], "Edited prompt");

    let _ = server.join();
}

#[test]
fn multi_turn_edit_and_resend_and_regenerate_specific_turn_preserve_prior_history_and_stream_live()
{
    let home = tempfile::tempdir().expect("temp home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_requests_server = Arc::clone(&seen_requests);

    let server = thread::spawn(move || {
        // 1) Turn 0
        {
            let (mut s, _) = listener.accept().expect("accept turn 0");
            let (_, body) = read_http_request(&mut s);
            seen_requests_server.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-t0",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Reply zero" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 3, "total_tokens": 13 }
                }),
            );
        }
        // 2) Turn 1
        {
            let (mut s, _) = listener.accept().expect("accept turn 1");
            let (_, body) = read_http_request(&mut s);
            seen_requests_server.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-t1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Reply one original" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 4, "total_tokens": 24 }
                }),
            );
        }
        // 3) Turn 2
        {
            let (mut s, _) = listener.accept().expect("accept turn 2");
            let (_, body) = read_http_request(&mut s);
            seen_requests_server.lock().unwrap().push(body);
            write_http_json_response(
                &mut s,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-t2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Reply two original" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 30, "completion_tokens": 4, "total_tokens": 34 }
                }),
            );
        }
        // 4) Edit Turn 1 (user_turn_index = 1) with live SSE streaming
        {
            let (mut s, _) = listener.accept().expect("accept edit turn 1");
            let (_, body) = read_http_request(&mut s);
            seen_requests_server.lock().unwrap().push(body);
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            for chunk in [
                json!({"choices":[{"index":0,"delta":{"reasoning_content":"Edit think."},"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{"content":"Edited "},"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{"content":"turn one!"},"finish_reason":"stop"}], "usage":{"prompt_tokens":18,"completion_tokens":4,"total_tokens":22}}),
            ] {
                write!(s, "data: {chunk}\n\n").unwrap();
                s.flush().unwrap();
                thread::sleep(Duration::from_millis(10));
            }
            write!(s, "data: [DONE]\n\n").unwrap();
            s.flush().unwrap();
        }
        // 5) Regenerate specific Turn 1 (user_turn_index = 1) with live SSE streaming
        {
            let (mut s, _) = listener.accept().expect("accept regen turn 1");
            let (_, body) = read_http_request(&mut s);
            seen_requests_server.lock().unwrap().push(body);
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            for chunk in [
                json!({"choices":[{"index":0,"delta":{"reasoning_content":"Regen think."},"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{"content":"Regen "},"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{"content":"turn one!"},"finish_reason":"stop"}], "usage":{"prompt_tokens":18,"completion_tokens":4,"total_tokens":22}}),
            ] {
                write!(s, "data: {chunk}\n\n").unwrap();
                s.flush().unwrap();
                thread::sleep(Duration::from_millis(10));
            }
            write!(s, "data: [DONE]\n\n").unwrap();
            s.flush().unwrap();
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![openai_provider(
                "stream-multi",
                endpoint,
                "gpt-4o-mini",
                true,
            )],
            default_provider_id: Some("stream-multi".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let task = runtime
        .create_task(None, "Multi-turn stream test")
        .expect("create task");
    let orig_session = runtime.ensure_task_session(&task.id).expect("session");
    let part = AgentContentPart::Document {
        resource: ResourceRef {
            ref_id: "res-doc-1".into(),
            resource_id: ResourceId {
                kind_id: "attachment".into(),
                slot_id: "doc-1".into(),
                generation: 1,
                version: 1,
            },
            semantic: ResourceSemantic::FrozenValue,
            provider_id: "lilia.desktop".into(),
            resource_kind: "attachment".into(),
            schema: "attachment@1".into(),
            version: 1,
            generation: 1,
            access: ResourceAccess::Inline,
            size_hint: Some(42),
            content_hash: None,
            lifetime: ResourceLifetime::Persistent,
            lease: None,
            seal_state: ResourceSealState::Sealed,
        },
        mime_type: "text/plain".into(),
        filename: Some("notes.txt".into()),
        size_bytes: Some(42),
        provenance: Some("composer".into()),
    };

    runtime
        .run_task_prompt_with_parts(&task.id, "Prompt zero", vec![part.clone()])
        .expect("turn 0");
    runtime
        .run_task_prompt(&task.id, "Prompt one original")
        .expect("turn 1");
    runtime
        .run_task_prompt(&task.id, "Prompt two original")
        .expect("turn 2");

    // Verify multimodal attachment persisted on turn 0 user message.
    let initial_msgs = runtime.task_messages(&task.id).expect("msgs");
    assert_eq!(initial_msgs[0].parts, vec![part]);

    // Phase 1 + Subscribe + Phase 2 for edit-and-resend at user_turn_index = 1 (>= 1!).
    let executor = runtime.turn_executor();
    let prepared_edit = executor
        .prepare_edit_session(&task.id, 1, "Prompt one edited")
        .expect("prepare edit");
    assert_ne!(prepared_edit.session_id, orig_session.session_id);
    assert_eq!(prepared_edit.user_turn_index, 1);
    let edit_stream = executor
        .subscribe_session_stream(&prepared_edit.session_id)
        .expect("subscribe edit stream");

    let edit_reasoning = Arc::new(Mutex::new(String::new()));
    let edit_text = Arc::new(Mutex::new(String::new()));
    let stop_edit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let r_buf = Arc::clone(&edit_reasoning);
    let t_buf = Arc::clone(&edit_text);
    let s_flag = Arc::clone(&stop_edit);
    let reader = thread::spawn(move || {
        while !s_flag.load(std::sync::atomic::Ordering::Acquire) {
            if let Some(ev) = edit_stream.live.recv_timeout(Duration::from_millis(10)) {
                match ev.event {
                    ModelStreamEvent::ReasoningDelta { text, .. } => {
                        r_buf.lock().unwrap().push_str(&text);
                    }
                    ModelStreamEvent::MessageDelta { text, .. } => {
                        t_buf.lock().unwrap().push_str(&text);
                    }
                    _ => {}
                }
            }
        }
        while let Some(ev) = edit_stream.live.try_recv() {
            match ev.event {
                ModelStreamEvent::ReasoningDelta { text, .. } => {
                    r_buf.lock().unwrap().push_str(&text);
                }
                ModelStreamEvent::MessageDelta { text, .. } => {
                    t_buf.lock().unwrap().push_str(&text);
                }
                _ => {}
            }
        }
    });

    let edit_res = executor
        .run_prepared_turn(&prepared_edit)
        .expect("run prepared edit");
    stop_edit.store(true, std::sync::atomic::Ordering::Release);
    reader.join().expect("join edit reader");
    assert_eq!(edit_res.status, AgentRunStatus::Completed);
    assert_eq!(edit_reasoning.lock().unwrap().as_str(), "Edit think.");
    assert_eq!(edit_text.lock().unwrap().as_str(), "Edited turn one!");

    // Phase 1 + Subscribe + Phase 2 for regenerate at specific user_turn_index = 1.
    let prepared_regen = executor
        .prepare_regenerate_session(&task.id, Some(1))
        .expect("prepare regen");
    assert_ne!(prepared_regen.session_id, prepared_edit.session_id);
    assert_eq!(prepared_regen.prompt, "Prompt one edited");
    let regen_stream = executor
        .subscribe_session_stream(&prepared_regen.session_id)
        .expect("subscribe regen stream");

    let regen_reasoning = Arc::new(Mutex::new(String::new()));
    let regen_text = Arc::new(Mutex::new(String::new()));
    let stop_regen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let r2 = Arc::clone(&regen_reasoning);
    let t2 = Arc::clone(&regen_text);
    let s2 = Arc::clone(&stop_regen);
    let reader2 = thread::spawn(move || {
        while !s2.load(std::sync::atomic::Ordering::Acquire) {
            if let Some(ev) = regen_stream.live.recv_timeout(Duration::from_millis(10)) {
                match ev.event {
                    ModelStreamEvent::ReasoningDelta { text, .. } => {
                        r2.lock().unwrap().push_str(&text);
                    }
                    ModelStreamEvent::MessageDelta { text, .. } => {
                        t2.lock().unwrap().push_str(&text);
                    }
                    _ => {}
                }
            }
        }
        while let Some(ev) = regen_stream.live.try_recv() {
            match ev.event {
                ModelStreamEvent::ReasoningDelta { text, .. } => {
                    r2.lock().unwrap().push_str(&text);
                }
                ModelStreamEvent::MessageDelta { text, .. } => {
                    t2.lock().unwrap().push_str(&text);
                }
                _ => {}
            }
        }
    });

    let regen_res = executor
        .run_prepared_turn(&prepared_regen)
        .expect("run prepared regen");
    stop_regen.store(true, std::sync::atomic::Ordering::Release);
    reader2.join().expect("join regen reader");
    assert_eq!(regen_res.status, AgentRunStatus::Completed);
    assert_eq!(regen_reasoning.lock().unwrap().as_str(), "Regen think.");
    assert_eq!(regen_text.lock().unwrap().as_str(), "Regen turn one!");

    server.join().expect("server thread");

    // Verify HTTP requests proved turn 0 survived (including multimodal part) while original turn 1 & turn 2 were forked away!
    let reqs = seen_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 5);
    let edit_msgs_json = reqs[3]["messages"].to_string();
    assert!(
        edit_msgs_json.contains("Prompt zero"),
        "expected turn 0 prompt preserved, got: {edit_msgs_json}"
    );
    assert!(
        edit_msgs_json.contains("notes.txt"),
        "expected turn 0 multimodal attachment preserved across fork, got: {edit_msgs_json}"
    );
    assert!(edit_msgs_json.contains("Reply zero"));
    assert!(edit_msgs_json.contains("Prompt one edited"));
    assert!(!edit_msgs_json.contains("Prompt one original"));
    assert!(!edit_msgs_json.contains("Prompt two original"));

    let regen_msgs_json = reqs[4]["messages"].to_string();
    assert!(regen_msgs_json.contains("Prompt zero"));
    assert!(regen_msgs_json.contains("Reply zero"));
    assert!(regen_msgs_json.contains("Prompt one edited"));
    assert!(!regen_msgs_json.contains("Edited turn one!"));
}

#[test]
fn mode_switch_on_existing_task_updates_tools_sent_in_http_requests_including_browser_from_minimal()
{
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let captured_tools: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_messages: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let tools_srv = Arc::clone(&captured_tools);
    let msgs_srv = Arc::clone(&captured_messages);

    let server = thread::spawn(move || {
        for reply in ["Minimal reply", "Code reply after switch"] {
            let (mut s, _) = listener.accept().expect("accept");
            let (_, body) = read_http_request(&mut s);
            let tool_names: Vec<String> = body["tools"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let msg_contents: Vec<String> = body["messages"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m["content"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            tools_srv.lock().unwrap().push(tool_names);
            msgs_srv.lock().unwrap().push(msg_contents);
            write_http_json_response(
                &mut s,
                "HTTP/1.1 200 OK",
                &json!({
                    "id": "chatcmpl-mode",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": reply },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17 }
                }),
            );
        }
    });

    // Boot in Minimal mode (previously skipped browser tools at boot and froze session.profile_id).
    let mut runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Minimal,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![openai_provider(
                "mode-provider",
                endpoint,
                "gpt-4o-mini",
                true,
            )],
            default_provider_id: Some("mode-provider".into()),
            ..Default::default()
        },
    )
    .expect("open minimal runtime");

    let task = runtime
        .create_task(None, "Mode switch existing task")
        .expect("create task");
    let run1 = runtime
        .run_task_prompt(&task.id, "First turn in minimal mode")
        .expect("run minimal turn");
    assert_eq!(run1.status, AgentRunStatus::Completed);

    // Switch mode on the SAME runtime, then continue the SAME existing task!
    runtime
        .switch_mode(LiliaMode::Code)
        .expect("switch to code mode");
    let run2 = runtime
        .run_task_prompt(&task.id, "Second turn in code mode")
        .expect("run code turn on existing task");
    assert_eq!(run2.status, AgentRunStatus::Completed);

    server.join().expect("server thread");

    let tool_lists = captured_tools.lock().unwrap().clone();
    assert_eq!(tool_lists.len(), 2);

    // Turn 1 (Minimal): only workspace.list_dir and workspace.read_file, no browser/coding/terminal/ptc.
    let minimal_tools = &tool_lists[0];
    assert!(minimal_tools.iter().any(|t| t == "workspace.read_file"));
    assert!(minimal_tools.iter().any(|t| t == "workspace.list_dir"));
    assert!(!minimal_tools.iter().any(|t| t.starts_with("browser.")));
    assert!(!minimal_tools.iter().any(|t| t.starts_with("coding.")));
    assert!(!minimal_tools.iter().any(|t| t == "terminal.exec"));
    assert!(!minimal_tools.iter().any(|t| t == "run_tool_program"));
    assert!(!minimal_tools.iter().any(|t| t == "workspace.write_file"));
    assert!(!minimal_tools.iter().any(|t| t == "submit_plan"));
    // Verify LiliaContextPrefixOrder deterministic sorted tool order in HTTP payload.
    let mut sorted_minimal = minimal_tools.clone();
    sorted_minimal.sort();
    assert_eq!(minimal_tools, &sorted_minimal);

    // Turn 2 (Code): existing task now receives Code + Browser + PTC + Terminal + Interaction tools!
    let code_tools = &tool_lists[1];
    for expected in [
        "ask_user",
        "submit_plan",
        "browser.act",
        "browser.navigate",
        "browser.observe",
        "coding.apply_patch",
        "coding.git_status",
        "run_tool_program",
        "terminal.exec",
        "workspace.write_file",
    ] {
        assert!(
            code_tools.iter().any(|t| t == expected),
            "expected `{expected}` after switching Minimal -> Code on existing task, got: {code_tools:?}"
        );
    }
    let mut sorted_code = code_tools.clone();
    sorted_code.sort();
    assert_eq!(code_tools, &sorted_code);

    // Verify Turn 1 transcript survived across the mode-switch profile rebind!
    let msgs2 = &captured_messages.lock().unwrap()[1];
    assert!(
        msgs2.iter().any(|c| c == "First turn in minimal mode"),
        "expected turn 1 user prompt preserved after mode switch, got: {msgs2:?}"
    );
    assert!(
        msgs2.iter().any(|c| c == "Minimal reply"),
        "expected turn 1 assistant reply preserved after mode switch, got: {msgs2:?}"
    );
}
