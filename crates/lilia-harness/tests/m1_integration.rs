mod support;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use lilia_harness::{
    AgentRole, HarnessError, LiliaAgentEngine, LiliaAgentEngineConfig, LiliaHarnessOptions,
    LiliaHarnessRuntime, LiliaMode, LiliaProfileSpec, LiliaProviderConfig, LiliaTrajectoryView,
    load_profile_spec, save_profile_spec,
};
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{
    AgentContentPart, AgentEvent, AgentMessage, AgentRunRequest, AgentRunStatus, CredentialRef,
    PermissionDecision, PermissionDecisionKind, ResourceRef,
};
use serde_json::{Value, json};

struct TestCredentialBroker;

impl CredentialBroker for TestCredentialBroker {
    fn resolve(&self, _credential: CredentialRef) -> CredentialFuture {
        Box::pin(async { CredentialValue::new("test-loopback-key") })
    }
}

fn read_http_json_request(stream: &mut TcpStream) -> Value {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let count = stream.read(&mut chunk).expect("read request chunk");
        assert!(count > 0, "client closed before request completed");
        bytes.extend_from_slice(&chunk[..count]);
        let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]).to_ascii_lowercase();
        let content_length = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map(str::trim)
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let body_start = header_end + 4;
        if bytes.len() >= body_start + content_length {
            return serde_json::from_slice(&bytes[body_start..body_start + content_length])
                .expect("valid JSON request body");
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

fn spawn_scripted_openai_server(responses: Vec<Value>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback server");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut recorded_requests = Vec::with_capacity(responses.len());
        for response in responses {
            let (mut stream, _) = listener.accept().expect("accept model request");
            let request = read_http_json_request(&mut stream);
            recorded_requests.push(request);
            write_http_json_response(&mut stream, &response);
        }
        recorded_requests
    });
    (endpoint, handle)
}

fn openai_provider(endpoint: String) -> LiliaProviderConfig {
    LiliaProviderConfig::OpenAi {
        provider_id: "lilia.provider.default".into(),
        endpoint,
        model: "deepseek-chat".into(),
        credential: CredentialRef {
            credential_id: "test-key".into(),
            revision: 1,
        },
        credentials: Arc::new(TestCredentialBroker),
        set_as_default: true,
    }
}

fn anthropic_provider(endpoint: String) -> LiliaProviderConfig {
    LiliaProviderConfig::Anthropic {
        provider_id: "lilia.provider.anthropic".into(),
        endpoint,
        model: "claude-sonnet-4-20250514".into(),
        credential: CredentialRef {
            credential_id: "test-key".into(),
            revision: 1,
        },
        credentials: Arc::new(TestCredentialBroker),
        set_as_default: true,
    }
}

#[test]
fn m1_standard_and_minimal_turns_emit_context_and_reconstruct_trajectory() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(
        workspace.join("AGENTS.md"),
        "# Workspace Rules\nCargo first.\n",
    )
    .expect("write AGENTS.md");
    std::fs::write(workspace.join("README.md"), "LiliaCode v2\n").expect("write README.md");

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Standard mode reply."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 18, "completion_tokens": 6, "total_tokens": 24}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Minimal mode reply."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14}
        }),
    ]);

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.clone()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("lilia.provider.default".into()),
            ..Default::default()
        },
    )
    .expect("open harness runtime");

    let std_session = runtime
        .engine()
        .create_session("lilia.profile.standard", Some("Standard Turn".into()))
        .expect("create standard session");
    let mut std_req = AgentRunRequest::new(
        "lilia.profile.standard",
        vec![AgentMessage::user("Summarize workspace rules.")],
    );
    std_req.session_id = Some(std_session.session_id.clone());
    std_req.turn_id = Some("turn-std-1".into());

    let std_res = runtime
        .engine()
        .run_turn(std_req)
        .expect("run standard turn");
    assert_eq!(std_res.status, AgentRunStatus::Completed);
    assert!(std_res.events.iter().any(|env| {
        matches!(
            &env.event,
            AgentEvent::ContextInjected { provenance, text, .. }
                if provenance.provider_id == "lilia.context.workspace"
                    && text.contains("AGENTS.md")
        )
    }));

    let persisted_std = runtime
        .engine()
        .get_session(&std_session.session_id)
        .expect("get persisted standard session");
    let reconstructed = LiliaTrajectoryView::reconstruct_model_messages(
        &persisted_std.events,
        "turn-std-1",
        &[AgentMessage::user("Summarize workspace rules.")],
    );
    assert!(
        reconstructed
            .iter()
            .any(|msg| msg.role == AgentRole::System && msg.content.contains("AGENTS.md")),
        "derived model messages should reconstruct ContextInjected prefix"
    );
    let view = runtime
        .engine()
        .trajectory(&std_session.session_id)
        .expect("trajectory");
    assert!(view.total_events >= 4);
    assert!(view.groups.iter().any(|g| {
        g.provenance
            .as_ref()
            .is_some_and(|p| p.provider_id == "lilia.context.workspace")
    }));
    assert!(view.groups.iter().any(|g| g.source_kind == "user"));
    assert!(view.groups.iter().any(|g| g.source_kind == "assistant"));

    // Minimal mode runs cleanly without workspace context injection.
    let min_session = runtime
        .engine()
        .create_session("lilia.profile.minimal", Some("Minimal Turn".into()))
        .expect("create minimal session");
    let mut min_req = AgentRunRequest::new(
        "lilia.profile.minimal",
        vec![AgentMessage::user("Say hello.")],
    );
    min_req.session_id = Some(min_session.session_id.clone());
    min_req.turn_id = Some("turn-min-1".into());
    let min_res = runtime
        .engine()
        .run_turn(min_req)
        .expect("run minimal turn");
    assert_eq!(min_res.status, AgentRunStatus::Completed);
    assert!(!min_res.events.iter().any(|env| {
        matches!(
            &env.event,
            AgentEvent::ContextInjected { provenance, .. }
                if provenance.provider_id == "lilia.context.workspace"
        )
    }));

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 2);
    let has_std_sys = requests[0]["messages"].as_array().is_some_and(|msgs| {
        msgs.iter().any(|msg| {
            msg["role"] == "system"
                && msg["content"]
                    .as_str()
                    .is_some_and(|text| text.contains("AGENTS.md"))
        })
    });
    assert!(has_std_sys);
}

#[test]
fn m1_non_blocking_approval_writes_only_when_approved_and_continues_on_rejection() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        // Turn 1: model requests workspace.write_file -> pauses in WaitingApproval
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-write-1",
                        "type": "function",
                        "function": {
                            "name": "workspace.write_file",
                            "arguments": "{\"path\":\"notes/approved.txt\",\"content\":\"written-via-approval\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
        }),
        // Turn 1 resumed after approval: model finishes
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "File written cleanly."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 25, "completion_tokens": 5, "total_tokens": 30}
        }),
        // Turn 2 (rejection flow): model requests workspace.write_file -> pauses in WaitingApproval
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-write-2",
                        "type": "function",
                        "function": {
                            "name": "workspace.write_file",
                            "arguments": "{\"path\":\"notes/rejected.txt\",\"content\":\"must-not-exist\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
        }),
        // Turn 2 resumed after rejection (ContinueWithToolError): model pivots cleanly
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Understood, skipping file write as requested."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 28, "completion_tokens": 9, "total_tokens": 37}
        }),
    ]);

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.clone()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("lilia.provider.default".into()),
            ..Default::default()
        },
    )
    .expect("open harness");

    let project = runtime
        .create_project("Demo", Some(&workspace.display().to_string()))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Write approved file")
        .expect("create task");

    let waiting = runtime
        .run_conversation_prompt(&conversation.id, "Create notes/approved.txt")
        .expect("run task prompt");
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    assert_eq!(waiting.pending_approvals.len(), 1);
    let approval_req = &waiting.pending_approvals[0];
    assert_eq!(approval_req.tool, "workspace.write_file");
    assert!(
        !workspace.join("notes/approved.txt").exists(),
        "file must not be written before approval"
    );
    assert_eq!(
        runtime
            .conversation_pending_approvals(&conversation.id)
            .expect("pending")
            .len(),
        1
    );

    let completed = runtime
        .submit_conversation_approval(
            &conversation.id,
            &approval_req.turn_id,
            vec![PermissionDecision {
                session_id: approval_req.session_id.clone(),
                turn_id: approval_req.turn_id.clone(),
                action_id: approval_req.action_id.clone(),
                version: approval_req.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .expect("submit approval");
    assert_eq!(completed.status, AgentRunStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(workspace.join("notes/approved.txt")).expect("written file"),
        "written-via-approval"
    );
    assert_eq!(
        runtime
            .conversation_pending_approvals(&conversation.id)
            .expect("pending cleared")
            .len(),
        0
    );
    assert_eq!(
        runtime.run_states().state(&conversation.id),
        lilia_harness::ConversationRunState::Idle
    );

    // Rejection flow
    let reject_conversation = runtime
        .create_conversation(Some(&project.id), "Write rejected file")
        .expect("create reject task");
    let waiting_reject = runtime
        .run_conversation_prompt(&reject_conversation.id, "Create notes/rejected.txt")
        .expect("run reject prompt");
    assert_eq!(waiting_reject.status, AgentRunStatus::WaitingApproval);
    let reject_req = &waiting_reject.pending_approvals[0];
    let rejected = runtime
        .submit_conversation_approval(
            &reject_conversation.id,
            &reject_req.turn_id,
            vec![PermissionDecision {
                session_id: reject_req.session_id.clone(),
                turn_id: reject_req.turn_id.clone(),
                action_id: reject_req.action_id.clone(),
                version: reject_req.version,
                decision: PermissionDecisionKind::Rejected,
            }],
        )
        .expect("submit rejection");
    assert_eq!(rejected.status, AgentRunStatus::Completed);
    assert!(!workspace.join("notes/rejected.txt").exists());
    assert_eq!(
        runtime
            .conversation_pending_approvals(&reject_conversation.id)
            .expect("pending cleared after rejection")
            .len(),
        0
    );

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 4);
    let fourth_payload = requests[3]["messages"].to_string();
    assert!(
        fourth_payload.contains("agent.approval.denied"),
        "expected denied tool error fed back to model, got: {fourth_payload}"
    );
}

#[test]
fn m1_sessions_persist_across_engine_reopen_and_support_fork_and_profile_overrides() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let paths = LiliaDataPaths::from_home(&home);

    // Profile override round-trip
    let mut custom_spec = LiliaProfileSpec::default_for_mode(LiliaMode::Standard);
    custom_spec
        .system_instructions
        .push("Always verify Rust crates with cargo.".into());
    let override_path = save_profile_spec(&paths, &custom_spec).expect("save profile override");
    assert!(
        override_path.ends_with("profiles\\standard.json")
            || override_path.ends_with("profiles/standard.json")
    );
    let loaded_spec = load_profile_spec(&paths, LiliaMode::Standard).expect("load override");
    assert_eq!(loaded_spec, custom_spec);

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Persisted turn 1."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 12, "completion_tokens": 4, "total_tokens": 16}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Resumed after reopen."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 16, "completion_tokens": 5, "total_tokens": 21}
        }),
    ]);

    let session_id = {
        let writer = support::writer(&home);
        let mut engine_cfg = LiliaAgentEngineConfig::new(&writer);
        engine_cfg.workspace_root = Some(workspace.clone());
        engine_cfg.providers = vec![openai_provider(endpoint.clone())];
        engine_cfg.default_provider_id = Some("lilia.provider.default".into());
        let engine = LiliaAgentEngine::boot(engine_cfg).expect("boot engine 1");

        let session = engine
            .create_session("lilia.profile.standard", Some("Durable Session".into()))
            .expect("create session");
        let mut req = AgentRunRequest::new(
            "lilia.profile.standard",
            vec![AgentMessage::user("First persistent message")],
        );
        req.session_id = Some(session.session_id.clone());
        req.turn_id = Some("turn-1".into());
        let res = engine.run_turn(req).expect("run turn 1");
        assert_eq!(res.status, AgentRunStatus::Completed);
        session.session_id
    };

    assert!(home.join("agent/sessions.sqlite3").exists());

    // Reopen fresh engine pointing to the same sessions.sqlite3
    let writer = support::writer(&home);
    let mut reopen_cfg = LiliaAgentEngineConfig::new(&writer);
    reopen_cfg.workspace_root = Some(workspace);
    reopen_cfg.providers = vec![openai_provider(endpoint)];
    reopen_cfg.default_provider_id = Some("lilia.provider.default".into());
    let reopened = LiliaAgentEngine::boot(reopen_cfg).expect("reopen engine 2");

    let loaded = reopened
        .get_session(&session_id)
        .expect("load persisted session");
    assert_eq!(loaded.turn_count, 1);
    assert_eq!(loaded.messages[0].content, "First persistent message");

    let mut req2 = AgentRunRequest::new(
        "lilia.profile.standard",
        vec![AgentMessage::user("Second message after restart")],
    );
    req2.session_id = Some(session_id.clone());
    req2.turn_id = Some("turn-2".into());
    let res2 = reopened.run_turn(req2).expect("run turn 2");
    assert_eq!(res2.status, AgentRunStatus::Completed);

    let forked = reopened
        .fork_session(
            &session_id,
            "forked-at-turn-1",
            Some(loaded.next_event_sequence),
        )
        .expect("fork session at turn 1 boundary");
    assert_eq!(forked.session_id, "forked-at-turn-1");
    assert_eq!(forked.turn_count, 1);
    assert_eq!(forked.next_event_sequence, loaded.next_event_sequence);

    let full_fork = reopened
        .fork_session(&session_id, "forked-full", None)
        .expect("fork full session");
    assert_eq!(full_fork.session_id, "forked-full");
    assert_eq!(full_fork.turn_count, 2);

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 2);
}

#[test]
fn m1_read_only_workspace_tool_executes_without_approval_and_profile_override_applies() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(workspace.join("hello.txt"), "sandboxed-hello").expect("write hello.txt");

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-read-1",
                        "type": "function",
                        "function": {
                            "name": "workspace.read_file",
                            "arguments": "{\"path\":\"hello.txt\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 15, "completion_tokens": 8, "total_tokens": 23}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Read sandboxed-hello."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 22, "completion_tokens": 5, "total_tokens": 27}
        }),
    ]);

    let mut runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Minimal,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.clone()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("lilia.provider.default".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let mut code_spec = LiliaProfileSpec::default_for_mode(LiliaMode::Code);
    code_spec
        .system_instructions
        .push("Custom Code Mode Instruction.".into());
    runtime
        .save_profile_override(code_spec.clone())
        .expect("save override");
    runtime
        .switch_mode(LiliaMode::Code)
        .expect("switch to code");
    assert_eq!(runtime.active_profile_spec(), &code_spec);
    assert!(
        runtime
            .active_profile()
            .system_instructions
            .iter()
            .any(|s| s == "Custom Code Mode Instruction.")
    );

    let project = runtime
        .create_project("ReadProj", Some(&workspace.display().to_string()))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Read hello.txt")
        .expect("create task");
    let empty_traj = runtime
        .conversation_trajectory(&conversation.id)
        .expect("unbound trajectory");
    assert_eq!(empty_traj.total_events, 0);
    assert_eq!(empty_traj.pending_approval_count(), 0);

    let res = runtime
        .run_conversation_prompt(&conversation.id, "Read hello.txt")
        .expect("run read prompt");
    assert_eq!(res.status, AgentRunStatus::Completed);
    let traj = runtime
        .conversation_trajectory(&conversation.id)
        .expect("bound trajectory");
    assert!(traj.total_events > 0);
    assert_eq!(traj.pending_approval_count(), 0);

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 2);
    let second_req_text = requests[1].to_string();
    assert!(
        second_req_text.contains("sandboxed-hello"),
        "tool output from workspace.read_file should reach second model step"
    );
}

#[test]
fn production_runtime_fails_loud_when_no_provider_is_registered() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = LiliaHarnessRuntime::open_in_dir(temp.path(), LiliaMode::Standard)
        .expect("open runtime without providers");
    assert!(!runtime.has_registered_provider());
    let conversation = runtime
        .create_conversation(None, "Unconfigured provider check")
        .expect("create task");
    assert!(
        runtime
            .conversation_messages(&conversation.id)
            .expect("unbound task messages")
            .is_empty()
    );
    let err = runtime
        .run_conversation_prompt(&conversation.id, "Hello")
        .expect_err("must fail loud without fake provider");
    assert!(matches!(err, HarnessError::MessageRefused(_)));
    assert!(err.to_string().contains("provider_unavailable"));
}

#[test]
fn v2_openai_cache_policy_propagates_key_tool_order_and_surfaces_cache_metrics() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(workspace.join("AGENTS.md"), "# Rules\nCache first.\n").expect("AGENTS.md");

    let (endpoint, server) = spawn_scripted_openai_server(vec![json!({
        "choices": [{
            "message": {"role": "assistant", "content": "OpenAI cached reply."},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 200,
            "completion_tokens": 50,
            "total_tokens": 250,
            "prompt_cache_hit_tokens": 150,
            "prompt_cache_miss_tokens": 50
        }
    })]);

    let mut cache_descriptor =
        mutsuki_agent_adapter_openai::OpenAiCompatibleAdapter::default_descriptor();
    let cap = cache_descriptor.capability.clone();
    let cache_adapter: Arc<dyn mutsuki_agent_adapter_api::ModelProtocolAdapter> = Arc::new(
        mutsuki_agent_adapter_openai::OpenAiCompatibleAdapter::new(
            cache_descriptor.clone(),
            Arc::new(TestCredentialBroker),
        )
        .expect("openai adapter"),
    );
    cache_descriptor.capability = cap.clone();
    let provider_cfg = LiliaProviderConfig::Adapter {
        descriptor: mutsuki_agent_contracts::ProviderInstanceDescriptor {
            provider_id: "lilia.provider.default".into(),
            adapter_id: cache_descriptor.adapter_id,
            endpoint,
            credential: CredentialRef {
                credential_id: "test-key".into(),
                revision: 1,
            },
            models: std::collections::BTreeMap::from([("gpt-4o".into(), cap)]),
            headers: std::collections::BTreeMap::new(),
            compatibility: std::collections::BTreeMap::from([
                ("supports_prompt_cache_key".into(), json!(true)),
            ]),
            remote_execution_allowed: false,
        },
        adapter: cache_adapter,
        set_as_default: true,
    };

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.clone()),
            providers: vec![provider_cfg],
            default_provider_id: Some("lilia.provider.default".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");
    assert!(runtime.has_registered_provider());

    let project = runtime
        .create_project("CacheOpenAI", Some(&workspace.display().to_string()))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Verify OpenAI cache policy")
        .expect("create task");
    assert!(
        runtime
            .conversation_messages(&conversation.id)
            .expect("unbound messages")
            .is_empty()
    );

    let run = runtime
        .run_conversation_prompt(&conversation.id, "Check prefix caching")
        .expect("run task prompt");
    assert_eq!(run.status, AgentRunStatus::Completed);

    let session = runtime
        .ensure_conversation_session(&conversation.id)
        .expect("bound task session");
    let messages = runtime
        .conversation_messages(&conversation.id)
        .expect("task messages");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, AgentRole::User);
    assert_eq!(messages[0].content, "Check prefix caching");
    assert_eq!(messages[1].role, AgentRole::Assistant);
    assert_eq!(messages[1].content, "OpenAI cached reply.");

    let traj = runtime
        .conversation_trajectory(&conversation.id)
        .expect("task trajectory");
    assert_eq!(traj.total_tokens(), 250);
    assert_eq!(traj.cache_read_tokens(), 150);
    assert_eq!(traj.cache_creation_tokens(), 50);
    assert_eq!(traj.cache_hit_ratio(), Some(0.75));
    assert_eq!(traj.metrics.usage.input_tokens, 200);
    assert_eq!(traj.metrics.usage.output_tokens, 50);

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(
        req["prompt_cache_key"].as_str(),
        Some(format!("lilia:code:{}", session.session_id).as_str())
    );
    let tool_names: Vec<&str> = req["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|entry| entry["function"]["name"].as_str().expect("tool name"))
        .collect();
    let mut sorted_names = tool_names.clone();
    sorted_names.sort_unstable();
    assert_eq!(tool_names, sorted_names);
    assert!(!tool_names.is_empty());
}

#[test]
fn v2_anthropic_cache_policy_emits_ephemeral_breakpoints_tool_order_and_cache_metrics() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(workspace.join("AGENTS.md"), "# Rules\nAnthropic cache.\n").expect("AGENTS.md");

    let (endpoint, server) = spawn_scripted_openai_server(vec![json!({
        "id": "msg_cache_1",
        "type": "message",
        "role": "assistant",
        "content": [{"type": "text", "text": "Anthropic cached reply."}],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": 300,
            "output_tokens": 40,
            "cache_read_input_tokens": 240,
            "cache_creation_input_tokens": 60
        }
    })]);

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Creator,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.clone()),
            providers: vec![anthropic_provider(endpoint)],
            default_provider_id: Some("lilia.provider.anthropic".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");
    assert!(runtime.has_registered_provider());

    let project = runtime
        .create_project("CacheAnthropic", Some(&workspace.display().to_string()))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Verify Anthropic cache policy")
        .expect("create task");
    let run = runtime
        .run_conversation_prompt(&conversation.id, "Check ephemeral breakpoints")
        .expect("run task prompt");
    assert_eq!(run.status, AgentRunStatus::Completed);

    let traj = runtime
        .conversation_trajectory(&conversation.id)
        .expect("task trajectory");
    assert_eq!(traj.total_tokens(), 340);
    assert_eq!(traj.cache_read_tokens(), 240);
    assert_eq!(traj.cache_creation_tokens(), 60);
    assert_eq!(traj.cache_hit_ratio(), Some(0.8));

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    let system_blocks = req["system"].as_array().expect("system array blocks");
    assert!(!system_blocks.is_empty());
    assert_eq!(
        system_blocks.last().unwrap()["cache_control"],
        json!({"type": "ephemeral"})
    );

    let tools = req["tools"].as_array().expect("tools array");
    assert!(!tools.is_empty());
    assert_eq!(
        tools.last().unwrap()["cache_control"],
        json!({"type": "ephemeral"})
    );
    let tool_names: Vec<&str> = tools
        .iter()
        .map(|entry| entry["name"].as_str().expect("tool name"))
        .collect();
    let mut sorted_names = tool_names.clone();
    sorted_names.sort_unstable();
    assert_eq!(tool_names, sorted_names);
}

#[test]
fn v2_empty_tool_profile_sends_zero_tools_without_boot_fallback() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let (endpoint, server) = spawn_scripted_openai_server(vec![json!({
        "choices": [{
            "message": {"role": "assistant", "content": "Reply without tools."},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 12, "completion_tokens": 4, "total_tokens": 16}
    })]);

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Minimal,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.clone()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("lilia.provider.default".into()),
            ..Default::default()
        },
    )
    .expect("open minimal runtime");

    let mut no_tools_profile = LiliaProfileSpec::default_for_mode(LiliaMode::Minimal)
        .compile_agent_profile()
        .expect("compile minimal profile");
    no_tools_profile.profile_id = "lilia.profile.no_tools".into();
    no_tools_profile.plugins.truncate(1);
    no_tools_profile.plugins[0].tools = vec!["lilia.test.unregistered_tool".into()];
    runtime
        .engine()
        .configure_profile(&no_tools_profile)
        .expect("configure empty-tool profile");
    assert!(
        runtime
            .engine()
            .tools_for_profile("lilia.profile.no_tools")
            .is_empty()
    );

    let session = runtime
        .engine()
        .create_session("lilia.profile.no_tools", Some("No Tools Turn".into()))
        .expect("create empty-tool session");
    let mut req =
        AgentRunRequest::new("lilia.profile.no_tools", vec![AgentMessage::user("Say ok")]);
    req.session_id = Some(session.session_id);
    req.turn_id = Some("turn-no-tools-1".into());
    let run = runtime.engine().run_turn(req).expect("run empty-tool turn");
    assert_eq!(run.status, AgentRunStatus::Completed);

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].get("tools").is_none()
            || requests[0]["tools"].as_array().is_some_and(Vec::is_empty),
        "empty-tool profile must not leak boot tools: {:?}",
        requests[0].get("tools")
    );
}

#[test]
fn v2_multimodal_mmap_image_delivers_base64_to_openai_and_anthropic() {
    let temp = tempfile::tempdir().expect("tempdir");
    let png_path = temp.path().join("sample.png");
    std::fs::write(&png_path, b"\x89PNG\r\n\x1a\n").expect("write png");

    let mmap_image = |ref_id: &str| -> AgentContentPart {
        let resource: ResourceRef = serde_json::from_value(json!({
            "ref_id": ref_id,
            "resource_id": {"kind_id": "attachment", "slot_id": ref_id, "generation": 1, "version": 1},
            "semantic": "frozen_value",
            "provider_id": "lilia.media",
            "resource_kind": "attachment",
            "schema": "bytes",
            "version": 1,
            "generation": 1,
            "access": {
                "type": "mmap_file",
                "path": png_path.to_string_lossy(),
                "offset": 0,
                "len": 0,
                "readonly": true
            },
            "size_hint": 8,
            "content_hash": null,
            "lifetime": "persistent",
            "lease": null,
            "seal_state": "sealed"
        }))
        .expect("construct MmapFile ResourceRef");
        AgentContentPart::Image {
            resource,
            mime_type: "image/png".into(),
            width: Some(1),
            height: Some(1),
            size_bytes: Some(8),
            provenance: None,
        }
    };

    // OpenAI loopback verification
    {
        let home = temp.path().join("home-openai");
        let workspace = temp.path().join("ws-openai");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let (endpoint, server) = spawn_scripted_openai_server(vec![json!({
            "choices": [{
                "message": {"role": "assistant", "content": "PNG received."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 3, "total_tokens": 13}
        })]);
        let runtime = LiliaHarnessRuntime::open_with_options(
            support::writer(&home),
            LiliaMode::Minimal,
            LiliaHarnessOptions {
                workspace_root: Some(workspace.clone()),
                providers: vec![openai_provider(endpoint)],
                default_provider_id: Some("lilia.provider.default".into()),
                ..Default::default()
            },
        )
        .expect("open openai runtime");
        let project = runtime
            .create_project("ImgOpenAI", Some(&workspace.display().to_string()))
            .expect("create project");
        let conversation = runtime
            .create_conversation(Some(&project.id), "Inspect image")
            .expect("create task");
        let run = runtime
            .run_conversation_prompt_with_parts(
                &conversation.id,
                "inspect image",
                vec![mmap_image("img-openai")],
            )
            .expect("run openai image task");
        assert_eq!(run.status, AgentRunStatus::Completed);

        let requests = server.join().expect("server thread");
        let user_msg = requests[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .expect("user message");
        let parts = user_msg["content"].as_array().expect("multipart content");
        assert!(
            parts.iter().any(|part| {
                part["type"] == "image_url"
                    && part["image_url"]["url"] == "data:image/png;base64,iVBORw0KGgo="
            }),
            "expected base64 PNG data URI in OpenAI request, got {parts:?}"
        );
    }

    // Anthropic loopback verification
    {
        let home = temp.path().join("home-anthropic");
        let workspace = temp.path().join("ws-anthropic");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let (endpoint, server) = spawn_scripted_openai_server(vec![json!({
            "id": "msg_img_1",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "PNG seen."}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 3}
        })]);
        let runtime = LiliaHarnessRuntime::open_with_options(
            support::writer(&home),
            LiliaMode::Minimal,
            LiliaHarnessOptions {
                workspace_root: Some(workspace.clone()),
                providers: vec![anthropic_provider(endpoint)],
                default_provider_id: Some("lilia.provider.anthropic".into()),
                ..Default::default()
            },
        )
        .expect("open anthropic runtime");
        let project = runtime
            .create_project("ImgAnthropic", Some(&workspace.display().to_string()))
            .expect("create project");
        let conversation = runtime
            .create_conversation(Some(&project.id), "Inspect image")
            .expect("create task");
        let run = runtime
            .run_conversation_prompt_with_parts(
                &conversation.id,
                "inspect image",
                vec![mmap_image("img-anthropic")],
            )
            .expect("run anthropic image task");
        assert_eq!(run.status, AgentRunStatus::Completed);

        let requests = server.join().expect("server thread");
        let user_msg = requests[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .expect("user message");
        let parts = user_msg["content"].as_array().expect("multipart content");
        assert!(
            parts.iter().any(|part| {
                part["type"] == "image"
                    && part["source"]["type"] == "base64"
                    && part["source"]["media_type"] == "image/png"
                    && part["source"]["data"] == "iVBORw0KGgo="
            }),
            "expected base64 PNG block in Anthropic request, got {parts:?}"
        );
    }
}

#[test]
fn a_home_stays_owned_while_anything_from_its_runtime_can_still_write() {
    fn keep<T: Send + 'static>(value: T) -> Box<dyn std::any::Any + Send> {
        Box::new(value)
    }
    type Take = fn(&LiliaHarnessRuntime) -> Box<dyn std::any::Any + Send>;
    let handles: [(&str, Take); 4] = [
        ("turn executor", |runtime| keep(runtime.turn_executor())),
        ("remote handler", |runtime| keep(runtime.remote_handler())),
        ("database handle", |runtime| keep(runtime.product_store().db())),
        ("nothing", |_| keep(())),
    ];
    for (name, take) in handles {
        let home = tempfile::tempdir().expect("temp home");
        let paths = lilia_storage::LiliaDataPaths::from_home(home.path());
        let runtime =
            LiliaHarnessRuntime::open(support::writer(home.path()), LiliaMode::Standard)
                .expect("open runtime");
        let handle = take(&runtime);
        drop(runtime);

        let other = || {
            lilia_storage::HomeWriter::acquire_within(
                &paths,
                lilia_storage::WriterRole::Service,
                std::time::Duration::from_millis(500),
            )
        };
        assert_eq!(other().is_ok(), name == "nothing", "{name}");
        drop(handle);
        other().unwrap_or_else(|err| panic!("{name} kept the home after it was dropped: {err}"));
    }
}

#[test]
fn an_engine_owns_the_home_whose_sessions_it_writes() {
    let home = tempfile::tempdir().expect("temp home");
    let paths = lilia_storage::LiliaDataPaths::from_home(home.path());
    let acquire =
        || lilia_storage::HomeWriter::acquire(&paths, lilia_storage::WriterRole::Service);

    let engine = LiliaAgentEngine::boot(LiliaAgentEngineConfig::new(&support::writer(home.path())))
        .expect("boot engine");
    assert!(acquire().is_err());
    drop(engine);
    acquire().expect("the engine released the home");
}
