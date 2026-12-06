use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use lilia_harness::{
    AgentPermissionMode, AgentRunStatus, ApprovalDenialPolicy, BrowserBackend,
    BrowserBackendOutcome, BrowserError, BrowserMouseButton, BrowserOperation, BrowserPage,
    BrowserPointerEventKind, BrowserScope, BrowserSurfaceKeyInput, BrowserSurfacePointerInput,
    BrowserSurfaceWheelInput, CheckpointFileAction, ContextInjectionPlacement, HookEvent,
    HookMatcherKind, HookRule, HookScope, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, LiliaProfileSpec, LiliaProviderConfig, MEMORY_CONTEXT_PROVIDER_ID,
    MEMORY_SAVE_TOOL_NAME, MEMORY_SEARCH_TOOL_NAME, MemoryScope, MemorySource, PermissionDecision,
    PermissionDecisionKind, PermissionRule, PermissionRuleAction, ProductWorkflowRunStatus,
    ProjectId, ReasoningEffort, SaveAutomationInput, SaveMemoryInput, SubagentExecutionMode,
    SubagentSpawnRequest, TaskId,
};
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_adapter_api::{
    CredentialBroker, CredentialFuture, CredentialValue, ModelAdapterFuture, ModelProtocolAdapter,
    ModelStreamFuture, ModelStreamSink,
};
use mutsuki_agent_contracts::{
    AgentContext, AgentEvent, AgentMessage, AgentModelGenerateResult, AgentModelStopReason,
    AgentRole, AgentToolCall, AgentUsage, ContextInjection, ContextProvenance, CredentialRef,
    ModelCapability, ModelGenerateRequest, ModelProtocolAdapterDescriptor, ProtocolError,
    ProtocolErrorClass, ProviderInstanceDescriptor, is_trailing_context_message,
};
use serde_json::{Value, json};

struct TestCredentials;

impl CredentialBroker for TestCredentials {
    fn resolve(&self, _credential: CredentialRef) -> CredentialFuture {
        Box::pin(async { CredentialValue::new("test-harness-key") })
    }
}

fn read_http_request(stream: &mut TcpStream) -> Value {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let count = stream.read(&mut chunk).expect("read request chunk");
        assert!(count > 0, "client closed before request completed");
        bytes.extend_from_slice(&chunk[..count]);
        let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let header_text = String::from_utf8_lossy(&bytes[..header_end]).to_ascii_lowercase();
        let content_length = header_text
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map(str::trim)
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let body_start = header_end + 4;
        if bytes.len() >= body_start + content_length {
            return if content_length == 0 {
                Value::Null
            } else {
                serde_json::from_slice(&bytes[body_start..body_start + content_length])
                    .expect("valid JSON body")
            };
        }
    }
}

fn write_http_json(stream: &mut TcpStream, status: &str, body: &Value) {
    let payload = body.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
}

#[test]
fn anthropic_provider_sends_generous_max_tokens_instead_of_1024_fallback() {
    let home = tempfile::tempdir().expect("temp home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let endpoint = format!("http://{}", listener.local_addr().unwrap());

    let seen_max_tokens = Arc::new(Mutex::new(None::<u64>));
    let seen_srv = Arc::clone(&seen_max_tokens);
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let body = read_http_request(&mut stream);
        *seen_srv.lock().unwrap() = body["max_tokens"].as_u64();
        write_http_json(
            &mut stream,
            "200 OK",
            &json!({
                "id": "msg_test_1",
                "type": "message",
                "role": "assistant",
                "model": "claude-sonnet-4-20250514",
                "content": [{ "type": "text", "text": "Anthropic reply ok" }],
                "stop_reason": "end_turn",
                "usage": { "input_tokens": 20, "output_tokens": 8 }
            }),
        );
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![LiliaProviderConfig::Anthropic {
                provider_id: "anthropic-test".into(),
                endpoint,
                model: "claude-sonnet-4-20250514".into(),
                credential: CredentialRef {
                    credential_id: "anthropic-key".into(),
                    revision: 1,
                },
                credentials: Arc::new(TestCredentials),
                set_as_default: true,
            }],
            default_provider_id: Some("anthropic-test".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let task = runtime
        .create_task(None, "Anthropic Max Tokens")
        .expect("task");
    let run = runtime
        .run_task_prompt(&task.id, "Say hello")
        .expect("run turn");
    assert_eq!(run.status, AgentRunStatus::Completed);
    let _ = server.join();

    let observed = *seen_max_tokens.lock().unwrap();
    assert!(
        observed.is_some_and(|n| n >= 8_192),
        "expected Anthropic max_tokens >= 8192 (never 1024 fallback), got: {observed:?}"
    );
}

struct ScriptedAdapter {
    descriptor: ModelProtocolAdapterDescriptor,
    responses: Arc<Mutex<Vec<Result<AgentModelGenerateResult, ProtocolError>>>>,
    calls: Arc<AtomicUsize>,
    seen_requests: Arc<Mutex<Vec<ModelGenerateRequest>>>,
}

impl ScriptedAdapter {
    fn new(responses: Vec<Result<AgentModelGenerateResult, ProtocolError>>) -> Self {
        Self {
            descriptor: ModelProtocolAdapterDescriptor {
                adapter_id: "scripted-test".into(),
                protocol: "scripted.test".into(),
                version: "1".into(),
                runner_id: "scripted.test.runner".into(),
                capability: ModelCapability::default(),
            },
            responses: Arc::new(Mutex::new(responses)),
            calls: Arc::new(AtomicUsize::new(0)),
            seen_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn provider_config(self: &Arc<Self>) -> LiliaProviderConfig {
        let mut models = BTreeMap::new();
        models.insert("scripted-model".into(), ModelCapability::default());
        LiliaProviderConfig::Adapter {
            descriptor: ProviderInstanceDescriptor {
                provider_id: "scripted".into(),
                adapter_id: self.descriptor.adapter_id.clone(),
                endpoint: "http://127.0.0.1:0".into(),
                credential: CredentialRef {
                    credential_id: "k".into(),
                    revision: 1,
                },
                models,
                headers: BTreeMap::new(),
                compatibility: BTreeMap::new(),
                remote_execution_allowed: false,
            },
            adapter: Arc::clone(self) as Arc<dyn ModelProtocolAdapter>,
            set_as_default: true,
        }
    }
}

impl ModelProtocolAdapter for ScriptedAdapter {
    fn descriptor(&self) -> &ModelProtocolAdapterDescriptor {
        &self.descriptor
    }

    fn generate(
        &self,
        _provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
    ) -> ModelAdapterFuture {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen_requests.lock().unwrap().push(request);
        let next = self.responses.lock().unwrap().remove(0);
        Box::pin(async move { next })
    }

    fn stream(
        &self,
        _provider: ProviderInstanceDescriptor,
        _request: ModelGenerateRequest,
    ) -> ModelStreamFuture {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn stream_with_sink(
        &self,
        provider: ProviderInstanceDescriptor,
        request: ModelGenerateRequest,
        _sink: ModelStreamSink,
    ) -> ModelAdapterFuture {
        self.generate(provider, request)
    }
}

fn text_result(text: &str) -> Result<AgentModelGenerateResult, ProtocolError> {
    Ok(AgentModelGenerateResult {
        message: AgentMessage::assistant(text),
        reasoning: None,
        stop_reason: AgentModelStopReason::Stop,
        tool_calls: Vec::new(),
        usage: AgentUsage::new(10, 5),
        cost_microunits: 0,
        raw: None,
        output_resource: None,
    })
}

fn tool_call_result(
    call_id: &str,
    name: &str,
    input: Value,
) -> Result<AgentModelGenerateResult, ProtocolError> {
    Ok(AgentModelGenerateResult {
        message: AgentMessage::assistant(""),
        reasoning: None,
        stop_reason: AgentModelStopReason::ToolCalls,
        tool_calls: vec![AgentToolCall {
            call_id: call_id.into(),
            name: name.into(),
            input,
        }],
        usage: AgentUsage::new(12, 6),
        cost_microunits: 0,
        raw: None,
        output_resource: None,
    })
}

#[test]
fn permission_mode_persists_plan_mode_overrides_and_session_allow_auto_approves() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");

    let adapter = Arc::new(ScriptedAdapter::new(vec![
        // Turn 1 (Ask mode): calls workspace.write_file -> pauses for approval
        tool_call_result(
            "call-w1",
            "workspace.write_file",
            json!({ "path": "a.txt", "content": "hello" }),
        ),
        // Turn 2 (after allow_tool_for_session): calls workspace.write_file -> auto-approves!
        tool_call_result(
            "call-w2",
            "workspace.write_file",
            json!({ "path": "b.txt", "content": "world" }),
        ),
        text_result("Wrote b.txt automatically"),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let task = runtime.create_task(None, "Perm Mode Test").expect("task");
    assert_eq!(
        runtime.task_permission_mode(&task.id),
        AgentPermissionMode::Ask
    );

    // 1. Persisted permission mode + Plan Mode precedence.
    runtime
        .set_task_permission_mode(&task.id, AgentPermissionMode::Full)
        .expect("set full");
    assert_eq!(
        runtime.task_permission_mode(&task.id),
        AgentPermissionMode::Full
    );
    runtime
        .set_task_plan_mode(&task.id, true)
        .expect("enable plan mode");
    // Plan Mode overrides effective permission mode without erasing the user's configured mode.
    assert_eq!(
        runtime.task_permission_mode(&task.id),
        AgentPermissionMode::Full
    );
    runtime
        .set_task_plan_mode(&task.id, false)
        .expect("disable plan mode");
    runtime
        .set_task_permission_mode(&task.id, AgentPermissionMode::Ask)
        .expect("back to ask");

    // 2. In Ask mode without session allow, workspace.write_file requires approval.
    let run1 = runtime
        .run_task_prompt(&task.id, "Write a.txt")
        .expect("run1");
    assert_eq!(run1.status, AgentRunStatus::WaitingApproval);
    assert_eq!(run1.pending_approvals.len(), 1);
    assert_eq!(run1.pending_approvals[0].tool, "workspace.write_file");

    // 3. Allow `workspace.write_file` for session on a fresh task -> auto-approves seamlessly!
    let task2 = runtime
        .create_task(None, "Session Allow Test")
        .expect("task2");
    runtime
        .allow_tool_for_session(&task2.id, "workspace.write_file")
        .expect("allow tool");
    assert_eq!(
        runtime.session_allowed_tools(&task2.id),
        vec!["workspace.write_file"]
    );
    let run2 = runtime
        .run_task_prompt(&task2.id, "Write b.txt")
        .expect("run2");
    assert_eq!(run2.status, AgentRunStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(ws.path().join("b.txt")).expect("b.txt written"),
        "world"
    );
}

#[test]
fn transient_429_retries_and_context_overflow_auto_compacts_and_recovers() {
    let home = tempfile::tempdir().expect("temp home");
    let adapter = Arc::new(ScriptedAdapter::new(vec![
        // Turn 1: HTTP 429 once -> succeeds on retry
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::RateLimited,
            message: "model endpoint returned HTTP 429".into(),
            retry_after_ms: None,
        }),
        text_result("Recovered after 429"),
        // Turn 2: normal turn to create multi-turn history
        text_result("Second turn ok"),
        // Turn 3: context_length_exceeded -> auto-compacts (with semantic model summary) and retries once!
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::NonRetryable,
            message: "context_length_exceeded: maximum context length reached".into(),
            retry_after_ms: None,
        }),
        text_result("Semantic summary of Turn 1"),
        text_result("Recovered after auto-compaction"),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Minimal,
        LiliaHarnessOptions {
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let task = runtime.create_task(None, "Retry & Compact").expect("task");

    let r1 = runtime.run_task_prompt(&task.id, "Turn 1").expect("turn 1");
    assert_eq!(r1.status, AgentRunStatus::Completed);
    assert!(
        r1.messages
            .iter()
            .any(|m| m.content.contains("Recovered after 429"))
    );
    // Verify 429 retry did NOT duplicate UserMessage in persisted messages or events.
    let msgs_after_r1 = runtime.task_messages(&task.id).expect("messages after r1");
    let user_msgs_after_r1: Vec<&str> = msgs_after_r1
        .iter()
        .filter(|m| m.role == lilia_harness::AgentRole::User)
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(
        user_msgs_after_r1,
        vec!["Turn 1"],
        "429 retry must not duplicate user messages"
    );
    let events_after_r1 = runtime.task_events(&task.id).expect("events after r1");
    let user_event_count_r1 = events_after_r1
        .iter()
        .filter(|e| matches!(e.event, lilia_harness::AgentEvent::UserMessage { .. }))
        .count();
    assert_eq!(
        user_event_count_r1, 1,
        "429 retry must not leave duplicate UserMessage events in timeline"
    );

    let r2 = runtime.run_task_prompt(&task.id, "Turn 2").expect("turn 2");
    assert_eq!(r2.status, AgentRunStatus::Completed);

    let r3 = runtime.run_task_prompt(&task.id, "Turn 3").expect("turn 3");
    assert_eq!(r3.status, AgentRunStatus::Completed);
    assert!(
        r3.messages
            .iter()
            .any(|m| m.content.contains("Recovered after auto-compaction"))
    );
    // After overflow compaction (keep_recent_turns=1 keeps Turn 2) + Turn 3 retry,
    // there must be exactly 2 User messages and 2 UserMessage events (Turn 2, Turn 3).
    let msgs_after_r3 = runtime.task_messages(&task.id).expect("messages after r3");
    let user_msgs_after_r3: Vec<&str> = msgs_after_r3
        .iter()
        .filter(|m| m.role == lilia_harness::AgentRole::User)
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(
        user_msgs_after_r3,
        vec!["Turn 2", "Turn 3"],
        "overflow auto-compact retry must preserve Turn 2 and send Turn 3 exactly once"
    );
    let events_after_r3 = runtime.task_events(&task.id).expect("events after r3");
    let user_event_count_r3 = events_after_r3
        .iter()
        .filter(|e| matches!(e.event, lilia_harness::AgentEvent::UserMessage { .. }))
        .count();
    assert_eq!(
        user_event_count_r3, 2,
        "overflow auto-compact retry must not leave duplicate UserMessage events"
    );
    assert!(
        msgs_after_r3
            .iter()
            .any(|m| m.content.contains("Semantic summary of Turn 1")),
        "auto-compaction must use model semantic summary when provider is registered"
    );
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 6);
}

#[test]
fn unbound_task_does_not_leak_another_projects_active_workspace() {
    let home = tempfile::tempdir().expect("temp home");
    let proj_a_ws = tempfile::tempdir().expect("project a ws");
    std::fs::write(proj_a_ws.path().join("secret.txt"), "project-a-secret").unwrap();

    let adapter = Arc::new(ScriptedAdapter::new(vec![
        tool_call_result(
            "call-read-1",
            "workspace.read_file",
            json!({ "path": "secret.txt" }),
        ),
        text_result("Done checking"),
    ]));

    // Boot WITHOUT static workspace_root (matching Desktop multi-project mode).
    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: None,
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let _proj_a = runtime
        .create_project("ProjA", Some(&proj_a_ws.path().display().to_string()))
        .expect("create proj a");
    runtime.set_active_workspace_root(Some(proj_a_ws.path().to_path_buf()));

    // Create an explicitly unbound task (`project_id: None`).
    let unbound_task = runtime
        .create_task(None, "Unbound Chat")
        .expect("unbound task");
    let run = runtime
        .run_task_prompt(&unbound_task.id, "Try reading secret.txt")
        .expect("run unbound task");
    assert_eq!(run.status, AgentRunStatus::Completed);
    // The tool message must NOT contain project A's secret file contents!
    let tool_contents: String = run
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !tool_contents.contains("project-a-secret"),
        "unbound task must never leak another project's active workspace: {tool_contents}"
    );
}

#[test]
fn memory_context_runner_uses_live_user_prompt_for_relevance_ranking() {
    let home = tempfile::tempdir().expect("temp home");
    let adapter = Arc::new(ScriptedAdapter::new(vec![text_result("Checked memories")]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    // Save 10 memories: #1 matches "quantum_flux_capacitor", #2..#10 are newer unrelated fillers.
    runtime
        .save_memory(SaveMemoryInput {
            id: None,
            scope: MemoryScope::Global,
            project_id: None,
            task_id: None,
            title: "Quantum Flux Capacitor".into(),
            content: "Always calibrate quantum_flux_capacitor to 1.21 gigawatts".into(),
            tags: vec!["quantum_flux_capacitor".into()],
            source: MemorySource::Manual,
        })
        .expect("save target memory");
    for i in 0..10 {
        runtime
            .save_memory(SaveMemoryInput {
                id: None,
                scope: MemoryScope::Global,
                project_id: None,
                task_id: None,
                title: format!("Unrelated filler {i}"),
                content: format!("Generic note number {i} about lunches and meetings"),
                tags: vec!["filler".into()],
                source: MemorySource::Manual,
            })
            .expect("save filler memory");
    }

    let task = runtime.create_task(None, "Memory Query").expect("task");
    let run = runtime
        .run_task_prompt(&task.id, "How should I configure quantum_flux_capacitor?")
        .expect("run");
    assert_eq!(run.status, AgentRunStatus::Completed);

    let seen = adapter.seen_requests.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let combined_system: String = seen[0]
        .request
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined_system.contains("1.21 gigawatts"),
        "MemoryContextRunner must rank query-relevant memory into top 8 using live prompt, got: {combined_system}"
    );
    // Also verify memory tools are exposed in Standard profile.
    let std_tools: Vec<String> = runtime
        .engine()
        .tools_for_profile("lilia.profile.standard")
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(std_tools.iter().any(|t| t == MEMORY_SAVE_TOOL_NAME));
    assert!(std_tools.iter().any(|t| t == MEMORY_SEARCH_TOOL_NAME));
}

#[test]
fn automation_waiting_approval_is_marked_failed_not_completed() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let adapter = Arc::new(ScriptedAdapter::new(vec![tool_call_result(
        "call-auto-write",
        "workspace.write_file",
        json!({ "path": "auto.txt", "content": "needs approval" }),
    )]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let spec = runtime
        .save_automation(SaveAutomationInput {
            id: Some("auto-needs-approval".into()),
            name: "Write Attempt".into(),
            prompt: "Write auto.txt".into(),
            interval_secs: 60,
            enabled: true,
            ..Default::default()
        })
        .expect("save automation");

    let record = runtime
        .run_automation_now(&spec.id)
        .expect("run automation now");
    assert_eq!(
        record.status,
        ProductWorkflowRunStatus::Failed,
        "WaitingApproval automation MUST NOT be marked Completed"
    );
    assert!(
        record
            .error
            .as_deref()
            .is_some_and(|e| e.contains("需要人工审批")),
        "expected clear approval pause message, got: {:?}",
        record.error
    );
    assert!(
        record.task_id.is_some(),
        "task_id should be preserved on WaitingApproval automation run"
    );
}

#[test]
fn post_tool_use_hook_injected_message_is_surfaced_in_tool_output() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    std::fs::write(ws.path().join("sample.txt"), "hello hook").unwrap();

    let adapter = Arc::new(ScriptedAdapter::new(vec![
        tool_call_result(
            "call-r1",
            "workspace.read_file",
            json!({ "path": "sample.txt" }),
        ),
        text_result("Saw hook notice"),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    // Register a PostToolUse hook script that emits clean JSON `injected_message` on stdout.
    #[cfg(windows)]
    let (cmd, args) = {
        let script = home.path().join("post_hook.cmd");
        std::fs::write(
            &script,
            "@echo off\r\necho {\"decision\":\"allow\",\"injected_message\":\"HOOK_REMINDER_42\"}\r\n",
        )
        .expect("write hook cmd");
        (script.display().to_string(), Vec::new())
    };
    #[cfg(not(windows))]
    let (cmd, args) = (
        "sh".to_owned(),
        vec![
            "-c".to_owned(),
            r#"printf '{"decision":"allow","injected_message":"HOOK_REMINDER_42"}'"#.to_owned(),
        ],
    );

    runtime
        .upsert_hook(
            HookScope::Global,
            HookRule {
                id: "post-read-notice".into(),
                event: HookEvent::PostToolUse,
                matcher: Some("workspace.read_file".into()),
                matcher_kind: HookMatcherKind::Exact,
                command: cmd,
                args,
                timeout_ms: 5_000,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Global,
            },
        )
        .expect("upsert hook");

    let task = runtime.create_task(None, "Hook Inject Test").expect("task");
    let run = runtime
        .run_task_prompt(&task.id, "Read sample.txt")
        .expect("run");
    assert_eq!(run.status, AgentRunStatus::Completed);

    let seen = adapter.seen_requests.lock().unwrap();
    assert!(seen.len() >= 2);
    let step2_payload: String = seen[1]
        .request
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        step2_payload.contains("HOOK_REMINDER_42"),
        "PostToolUse injected_message must be surfaced to the model in tool output, got: {step2_payload}"
    );
}

#[test]
fn context_cache_orders_static_providers_ahead_of_dynamic_and_exposes_workspace_glob() {
    let code_spec = LiliaProfileSpec::default_for_mode(LiliaMode::Code);
    let providers = &code_spec.enabled_context_providers;
    let ws_idx = providers
        .iter()
        .position(|p| p == "lilia.context.workspace")
        .expect("workspace provider");
    let skills_idx = providers
        .iter()
        .position(|p| p == "lilia.context.skills")
        .expect("skills provider");
    let mem_idx = providers
        .iter()
        .position(|p| p == MEMORY_CONTEXT_PROVIDER_ID)
        .expect("memory provider");
    let coding_idx = providers
        .iter()
        .position(|p| p == "lilia.context.coding")
        .expect("coding provider");
    let browser_idx = providers
        .iter()
        .position(|p| p == "lilia.context.browser")
        .expect("browser provider");
    assert!(
        ws_idx < skills_idx
            && skills_idx < mem_idx
            && mem_idx < coding_idx
            && coding_idx < browser_idx
    );

    let compiled = code_spec.compile_agent_profile().expect("compile code");
    let ws_plugin = compiled
        .plugins
        .iter()
        .find(|p| p.plugin_id == "lilia.plugin.workspace")
        .expect("workspace plugin");
    assert!(ws_plugin.tools.iter().any(|t| t == "workspace.glob"));
}

#[test]
fn remote_mode_switch_configures_both_base_and_plan_profiles() {
    let home = tempfile::tempdir().expect("temp home");
    let runtime =
        LiliaHarnessRuntime::open(LiliaDataPaths::from_home(home.path()), LiliaMode::Minimal)
            .expect("open runtime");

    let remote_status = runtime
        .remote_set_host_enabled(true)
        .expect("enable remote");
    assert!(remote_status.host_enabled);
    let pairing = runtime
        .remote_start_pairing("http://127.0.0.1:41478")
        .expect("start pairing");
    let paired = runtime
        .remote_pair_device(lilia_harness::PairDeviceInput {
            ticket_id: pairing.ticket_id,
            challenge: pairing.challenge,
            device_name: "Test Phone".into(),
            protocol_version: lilia_harness::PROTOCOL_VERSION,
            android_endpoint: lilia_harness::AndroidEndpoint {
                endpoint_id: "android-mode-test".into(),
                relay_url: None,
                direct_addresses: Vec::new(),
            },
        })
        .expect("pair device");

    let resp = runtime
        .remote_dispatch_envelope(lilia_harness::RemoteDispatchEnvelope {
            id: "req-mode-1".into(),
            protocol_version: lilia_harness::PROTOCOL_VERSION,
            sent_at: 1_700_000_000_000,
            device_id: paired.device_id,
            request: json!({
                "type": "harness.mode.switch",
                "mode": "code",
            }),
        })
        .expect("dispatch mode switch");
    assert_eq!(resp["activeMode"], "code");

    // Verify `.plan` profile is configured and exposes read-only coding + workspace.glob tools.
    let plan_tools: Vec<String> = runtime
        .engine()
        .tools_for_profile("lilia.profile.code.plan")
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(plan_tools.iter().any(|t| t == "workspace.read_file"));
    assert!(!plan_tools.iter().any(|t| t == "workspace.write_file"));
}

#[test]
fn volatile_context_providers_emit_trailing_placement_and_preserve_prompt_prefix() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp workspace");
    std::fs::write(ws.path().join("AGENTS.md"), "STATIC_WORKSPACE_RULE_99\n").expect("write rules");

    // Initialize a git repo so lilia.context.coding produces live git status context.
    let git_init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(ws.path())
        .status()
        .expect("git init");
    assert!(git_init.success());

    let adapter = Arc::new(ScriptedAdapter::new(vec![
        text_result("Turn 1 complete"),
        text_result("Turn 2 complete"),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    runtime
        .save_memory(SaveMemoryInput {
            id: None,
            scope: MemoryScope::Global,
            project_id: None,
            task_id: None,
            title: "Prefix cache rule".into(),
            content: "VOLATILE_MEMORY_MARKER_77".into(),
            tags: vec!["cache".into()],
            source: MemorySource::Manual,
        })
        .expect("save memory");

    let project = runtime
        .create_project("CacheTest", Some(&ws.path().display().to_string()))
        .expect("project");
    let task = runtime
        .create_task(Some(&project.id), "Prefix Cache Task")
        .expect("task");

    let run1 = runtime
        .run_task_prompt(&task.id, "First turn cache prompt")
        .expect("run 1");
    assert_eq!(run1.status, AgentRunStatus::Completed);

    // Mutate workspace untracked file between turns so coding git status changes dynamically.
    std::fs::write(ws.path().join("dirty.txt"), "untracked").expect("write dirty");

    let run2 = runtime
        .run_task_prompt(&task.id, "Second turn cache prompt")
        .expect("run 2");
    assert_eq!(run2.status, AgentRunStatus::Completed);

    // Inspect ContextInjected events emitted in Turn 2 to confirm provider placements.
    let events = runtime.task_events(&task.id).expect("task events");
    let mut provider_placements = BTreeMap::new();
    for env in &events {
        if let lilia_harness::AgentEvent::ContextInjected {
            provenance,
            placement,
            ..
        } = &env.event
        {
            provider_placements.insert(provenance.provider_id.clone(), *placement);
        }
    }
    assert_eq!(
        provider_placements.get("lilia.context.workspace"),
        Some(&ContextInjectionPlacement::Prefix)
    );
    assert_eq!(
        provider_placements.get("lilia.context.skills"),
        Some(&ContextInjectionPlacement::Prefix)
    );
    assert_eq!(
        provider_placements.get("lilia.context.coding"),
        Some(&ContextInjectionPlacement::Trailing)
    );
    assert_eq!(
        provider_placements.get("lilia.context.browser"),
        Some(&ContextInjectionPlacement::Trailing)
    );
    assert_eq!(
        provider_placements.get(MEMORY_CONTEXT_PROVIDER_ID),
        Some(&ContextInjectionPlacement::Trailing)
    );

    // Verify Turn 2 model request actually places static Prefix context BEFORE Turn 1 transcript
    // and volatile Trailing context AFTER Turn 1 transcript (preserving prefix cache!).
    let seen = adapter.seen_requests.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let turn2_msgs = &seen[1].request.messages;
    let ws_idx = turn2_msgs
        .iter()
        .position(|m| m.role == AgentRole::System && m.content.contains("STATIC_WORKSPACE_RULE_99"))
        .expect("workspace prefix system message");
    let turn1_user_idx = turn2_msgs
        .iter()
        .position(|m| m.role == AgentRole::User && m.content.contains("First turn cache prompt"))
        .expect("turn 1 user message");
    let turn1_asst_idx = turn2_msgs
        .iter()
        .position(|m| m.role == AgentRole::Assistant && m.content.contains("Turn 1 complete"))
        .expect("turn 1 assistant message");
    let coding_idx = turn2_msgs
        .iter()
        .position(|m| m.role == AgentRole::System && m.content.contains("Git repository status:"))
        .expect("coding trailing system message");
    let memory_idx = turn2_msgs
        .iter()
        .position(|m| {
            m.role == AgentRole::System && m.content.contains("VOLATILE_MEMORY_MARKER_77")
        })
        .expect("memory trailing system message");
    let browser_idx = turn2_msgs
        .iter()
        .position(|m| m.role == AgentRole::System && m.content.contains("Browser capability:"))
        .expect("browser trailing system message");
    let turn2_user_idx = turn2_msgs
        .iter()
        .position(|m| m.role == AgentRole::User && m.content.contains("Second turn cache prompt"))
        .expect("turn 2 user message");

    assert!(
        ws_idx < turn1_user_idx,
        "workspace rules must precede transcript"
    );
    assert!(turn1_user_idx < turn1_asst_idx);
    assert!(
        turn1_asst_idx < coding_idx && coding_idx < turn2_user_idx,
        "coding git status must be trailing after prior transcript (turn1_asst={turn1_asst_idx}, coding={coding_idx}, turn2_user={turn2_user_idx})"
    );
    assert!(
        turn1_asst_idx < memory_idx && memory_idx < turn2_user_idx,
        "memory context must be trailing after prior transcript"
    );
    assert!(
        turn1_asst_idx < browser_idx && browser_idx < turn2_user_idx,
        "browser context must be trailing after prior transcript"
    );
    assert!(is_trailing_context_message(&turn2_msgs[coding_idx]));
    assert!(is_trailing_context_message(&turn2_msgs[memory_idx]));
    assert!(is_trailing_context_message(&turn2_msgs[browser_idx]));

    // Also verify AgentContext::model_messages() directly with Prefix + Trailing injections.
    let direct_ctx = AgentContext {
        profile_id: "lilia.profile.code".into(),
        messages: vec![
            AgentMessage::user("Earlier user"),
            AgentMessage::assistant("Earlier assistant"),
            AgentMessage::user("Current user"),
        ],
        tools: Vec::new(),
        memories: Vec::new(),
        rendered_prompt: None,
        injections: vec![
            ContextInjection::new(
                "Workspace static",
                ContextProvenance::new("lilia.context.workspace", "provider", "ws", "1"),
            ),
            ContextInjection::trailing(
                "Coding volatile",
                ContextProvenance::new("lilia.context.coding", "provider", "git", "1"),
            ),
        ],
        context_plan: None,
        preparation_usage: Default::default(),
        preparation_cost_microunits: 0,
    };
    let projected = direct_ctx.model_messages();
    assert_eq!(projected[0].content, "Workspace static");
    assert_eq!(projected[1].content, "Earlier user");
    assert_eq!(projected[2].content, "Earlier assistant");
    assert_eq!(projected[3].content, "Coding volatile");
    assert_eq!(projected[4].content, "Current user");
}

#[test]
fn approval_denial_continue_with_tool_error_lets_model_pivot_and_complete() {
    for mode in LiliaMode::ALL {
        let profile = LiliaProfileSpec::default_for_mode(mode)
            .compile_agent_profile()
            .expect("compile profile");
        assert_eq!(
            profile.approval_denial_policy,
            ApprovalDenialPolicy::ContinueWithToolError
        );
    }

    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let adapter = Arc::new(ScriptedAdapter::new(vec![
        tool_call_result(
            "call-deny-1",
            "workspace.write_file",
            json!({ "path": "forbidden.txt", "content": "should not be written" }),
        ),
        text_result("Okay, I will not write forbidden.txt and will keep everything read-only."),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let task = runtime
        .create_task(None, "Non-fatal Approval Denial")
        .expect("task");
    let waiting = runtime
        .run_task_prompt(&task.id, "Write forbidden.txt")
        .expect("waiting run");
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    assert_eq!(waiting.pending_approvals.len(), 1);
    let req = &waiting.pending_approvals[0];

    let resumed = runtime
        .submit_task_approval(
            &task.id,
            &req.turn_id,
            vec![PermissionDecision {
                session_id: req.session_id.clone(),
                turn_id: req.turn_id.clone(),
                action_id: req.action_id.clone(),
                version: req.version,
                decision: PermissionDecisionKind::Rejected,
            }],
        )
        .expect("submit rejection");
    assert_eq!(resumed.status, AgentRunStatus::Completed);
    assert!(!ws.path().join("forbidden.txt").exists());
    assert!(
        resumed
            .messages
            .iter()
            .any(|m| m.role == AgentRole::Assistant && m.content.contains("read-only"))
    );

    let seen = adapter.seen_requests.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let step2_text: String = seen[1]
        .request
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        step2_text.contains("agent.approval.denied"),
        "expected tool error with agent.approval.denied in model context, got: {step2_text}"
    );
}

struct RecordingSurfaceBrowserBackend {
    events: Mutex<Vec<String>>,
}

impl RecordingSurfaceBrowserBackend {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn page(&self, title: String) -> BrowserPage {
        BrowserPage {
            url: "https://example.test/surface".into(),
            title,
            targets: Vec::new(),
            screenshot_artifact: None,
            screenshot_bytes: Some(b"\x89PNG\r\n\x1a\nHARNESSSURFACE".to_vec()),
        }
    }
}

impl BrowserBackend for RecordingSurfaceBrowserBackend {
    fn backend_name(&self) -> &'static str {
        "recording-surface-mock"
    }

    fn is_available(&self) -> bool {
        true
    }

    fn open_scope(&self, _scope: &BrowserScope) -> Result<BrowserPage, BrowserError> {
        Ok(self.page("Opened".into()))
    }

    fn execute(
        &self,
        _scope: &BrowserScope,
        _op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Ok(BrowserBackendOutcome::new(self.page("Executed".into())))
    }

    fn dispatch_surface_pointer(
        &self,
        _scope: &BrowserScope,
        input: &BrowserSurfacePointerInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        self.events.lock().unwrap().push(format!(
            "pointer:{:?}:{:.2},{:.2}",
            input.kind, input.u, input.v
        ));
        Ok(BrowserBackendOutcome::new(self.page("Pointer".into())))
    }

    fn dispatch_surface_wheel(
        &self,
        _scope: &BrowserScope,
        input: &BrowserSurfaceWheelInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        self.events
            .lock()
            .unwrap()
            .push(format!("wheel:{:.1},{:.1}", input.delta_x, input.delta_y));
        Ok(BrowserBackendOutcome::new(self.page("Wheel".into())))
    }

    fn dispatch_surface_key(
        &self,
        _scope: &BrowserScope,
        input: &BrowserSurfaceKeyInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        self.events
            .lock()
            .unwrap()
            .push(format!("key:{}", input.key));
        Ok(BrowserBackendOutcome::new(self.page("Key".into())))
    }

    fn dispatch_surface_text(
        &self,
        _scope: &BrowserScope,
        text: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        self.events.lock().unwrap().push(format!("text:{text}"));
        Ok(BrowserBackendOutcome::new(self.page("Text".into())))
    }

    fn close_scope(&self, _scope: &BrowserScope) -> Result<(), BrowserError> {
        Ok(())
    }
}

#[test]
fn harness_runtime_and_turn_executor_dispatch_interactive_browser_surface_inputs() {
    let home = tempfile::tempdir().expect("temp home");
    let backend = Arc::new(RecordingSurfaceBrowserBackend::new());
    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            browser_backend: Some(Arc::clone(&backend) as Arc<dyn BrowserBackend>),
            ..Default::default()
        },
    )
    .expect("open runtime");
    let executor = runtime.turn_executor();

    let scope = BrowserScope {
        project_id: ProjectId::new("proj-surface").expect("project id"),
        task_id: TaskId::new("task-surface").expect("task id"),
        tab_id: "tab-1".into(),
    };

    let s1 = runtime
        .browser_host_pointer(
            &scope,
            BrowserSurfacePointerInput {
                u: 0.25,
                v: 0.75,
                button: BrowserMouseButton::Left,
                kind: BrowserPointerEventKind::Down,
                click_count: 1,
            },
        )
        .expect("runtime pointer");
    assert_eq!(s1.page.title, "Pointer");

    let s2 = executor
        .browser_host_wheel(
            &scope,
            BrowserSurfaceWheelInput {
                u: 0.5,
                v: 0.5,
                delta_x: 0.0,
                delta_y: -60.0,
            },
        )
        .expect("executor wheel");
    assert_eq!(s2.page.title, "Wheel");
    assert_eq!(s2.page_version, s1.page_version + 1);

    let s3 = runtime
        .browser_host_key(
            &scope,
            BrowserSurfaceKeyInput {
                key: "Tab".into(),
                shift: false,
                ctrl: false,
                alt: false,
                meta: false,
            },
        )
        .expect("runtime key");
    assert_eq!(s3.page.title, "Key");

    let s4 = executor
        .browser_host_text(&scope, "LiliaCode")
        .expect("executor text");
    assert_eq!(s4.page.title, "Text");
    assert_eq!(s4.page_version, s3.page_version + 1);

    assert_eq!(
        backend.events(),
        vec![
            "pointer:Down:0.25,0.75",
            "wheel:0.0,-60.0",
            "key:Tab",
            "text:LiliaCode",
        ]
    );
}

#[test]
fn custom_profile_honors_deepseek_models_provider_instance_id_and_delete_resets_runtime() {
    let home = tempfile::tempdir().expect("temp home");
    let default_adapter = Arc::new(ScriptedAdapter::new(vec![text_result("from-default")]));
    let custom_adapter = Arc::new(ScriptedAdapter::new(vec![text_result("from-custom")]));

    let mut default_models = BTreeMap::new();
    default_models.insert("gpt-4o".into(), ModelCapability::default());
    let default_cfg = LiliaProviderConfig::Adapter {
        descriptor: ProviderInstanceDescriptor {
            provider_id: "openai-main".into(),
            adapter_id: default_adapter.descriptor.adapter_id.clone(),
            endpoint: "http://127.0.0.1:0".into(),
            credential: CredentialRef {
                credential_id: "k1".into(),
                revision: 1,
            },
            models: default_models,
            headers: BTreeMap::new(),
            compatibility: BTreeMap::new(),
            remote_execution_allowed: false,
        },
        adapter: Arc::clone(&default_adapter) as Arc<dyn ModelProtocolAdapter>,
        set_as_default: true,
    };

    let mut custom_models = BTreeMap::new();
    custom_models.insert("deepseek-reasoner".into(), ModelCapability::default());
    custom_models.insert("deepseek-chat".into(), ModelCapability::default());
    let custom_cfg = LiliaProviderConfig::Adapter {
        descriptor: ProviderInstanceDescriptor {
            provider_id: "deepseek-alt".into(),
            adapter_id: custom_adapter.descriptor.adapter_id.clone(),
            endpoint: "http://127.0.0.1:0".into(),
            credential: CredentialRef {
                credential_id: "k2".into(),
                revision: 1,
            },
            models: custom_models,
            headers: BTreeMap::new(),
            compatibility: BTreeMap::new(),
            remote_execution_allowed: false,
        },
        adapter: Arc::clone(&custom_adapter) as Arc<dyn ModelProtocolAdapter>,
        set_as_default: false,
    };

    let mut runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![default_cfg, custom_cfg],
            default_provider_id: Some("openai-main".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let mut custom_spec = LiliaProfileSpec::default_for_mode(LiliaMode::Code);
    custom_spec.provider_instance_id = "deepseek-alt".into();
    custom_spec.model_id = "deepseek-reasoner".into();
    runtime
        .save_custom_profile("reasoner", &custom_spec)
        .expect("save custom profile");
    let activated = runtime
        .activate_custom_profile("reasoner")
        .expect("activate custom");

    assert_eq!(
        runtime
            .engine()
            .effective_provider_for_profile(&activated.profile_id)
            .as_deref(),
        Some("deepseek-alt")
    );
    assert_eq!(
        runtime
            .engine()
            .effective_model_for_profile(&activated.profile_id)
            .as_deref(),
        Some("deepseek-reasoner")
    );
    // Built-in untouched standard profile still defers to active default provider + gpt-4o.
    assert_eq!(
        runtime
            .engine()
            .effective_model_for_profile("lilia.profile.standard")
            .as_deref(),
        Some("gpt-4o")
    );

    assert!(runtime.delete_custom_profile("reasoner").expect("delete"));
    assert_eq!(runtime.active_mode(), LiliaMode::Standard);
    assert_eq!(
        runtime.active_profile().profile_id,
        "lilia.profile.standard"
    );
}

#[test]
fn task_model_override_reasoning_effort_bypass_rules_and_telemetry_work() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let adapter = Arc::new(ScriptedAdapter::new(vec![
        tool_call_result(
            "call-env",
            "workspace.write_file",
            json!({ "path": ".env.local", "content": "SECRET=1" }),
        ),
        tool_call_result(
            "call-cmd",
            "terminal.exec",
            json!({ "command": "echo bypass-ok" }),
        ),
        text_result("Completed with bypass and telemetry"),
    ]));

    let mut models = BTreeMap::new();
    models.insert("scripted-model".into(), ModelCapability::default());
    models.insert("gpt-4o".into(), ModelCapability::default());
    let provider = LiliaProviderConfig::Adapter {
        descriptor: ProviderInstanceDescriptor {
            provider_id: "scripted".into(),
            adapter_id: adapter.descriptor.adapter_id.clone(),
            endpoint: "http://127.0.0.1:0".into(),
            credential: CredentialRef {
                credential_id: "k".into(),
                revision: 1,
            },
            models,
            headers: BTreeMap::new(),
            compatibility: BTreeMap::new(),
            remote_execution_allowed: false,
        },
        adapter: Arc::clone(&adapter) as Arc<dyn ModelProtocolAdapter>,
        set_as_default: true,
    };

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![provider],
            ..Default::default()
        },
    )
    .expect("open runtime");

    runtime
        .upsert_permission_rule(PermissionRule {
            id: "deny-env".into(),
            tool: "workspace.*".into(),
            command_prefix: None,
            path_glob: Some("**/.env*".into()),
            action: PermissionRuleAction::Deny,
            enabled: true,
        })
        .expect("add deny rule");

    let proj = runtime
        .create_project("Test", Some(&ws.path().display().to_string()))
        .expect("project");
    let task = runtime
        .create_task(Some(&proj.id), "Overrides")
        .expect("task");

    runtime
        .set_task_model_override(&task.id, Some("gpt-4o"))
        .expect("model override");
    runtime
        .set_task_reasoning_effort(&task.id, ReasoningEffort::High)
        .expect("reasoning effort");
    runtime
        .set_task_lilia_permission_mode(&task.id, LiliaPermissionMode::Bypass)
        .expect("bypass mode");

    let res = runtime
        .run_task_prompt(&task.id, "Run bypass test")
        .expect("run turn");
    assert_eq!(res.status, AgentRunStatus::Completed);
    assert!(
        !ws.path().join(".env.local").exists(),
        ".env.local write MUST be blocked by durable permission rule even in Bypass mode"
    );

    let seen = adapter.seen_requests.lock().unwrap();
    assert_eq!(seen[0].request.model, "gpt-4o");
    assert_eq!(
        seen[0]
            .request
            .metadata
            .as_ref()
            .and_then(|m| m["reasoningEffort"].as_str()),
        Some("high")
    );

    let traj = runtime.task_trajectory(&task.id).expect("trajectory");
    assert_eq!(traj.model_id.as_deref(), Some("gpt-4o"));
    assert!(traj.estimated_cost_usd.is_some());
    assert!(traj.context_window.is_some());
}

#[test]
fn side_effecting_write_blocks_retry_replay_on_transient_error() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let adapter = Arc::new(ScriptedAdapter::new(vec![
        tool_call_result(
            "call-write-once",
            "workspace.write_file",
            json!({ "path": "side_effect.txt", "content": "written once" }),
        ),
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::RateLimited,
            message: "http 503 service unavailable".into(),
            retry_after_ms: None,
        }),
        text_result("should not replay"),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            ..Default::default()
        },
    )
    .expect("open runtime");
    let proj = runtime
        .create_project("SideEffect", Some(&ws.path().display().to_string()))
        .expect("proj");
    let task = runtime
        .create_task(Some(&proj.id), "No Double Apply")
        .expect("task");
    runtime
        .set_task_permission_mode(&task.id, AgentPermissionMode::Full)
        .expect("full mode");

    let err = runtime
        .run_task_prompt(&task.id, "Write once")
        .expect_err("must surface 503 without replaying committed write");
    assert!(err.to_string().contains("503"));
    assert_eq!(
        adapter.calls.load(Ordering::SeqCst),
        2,
        "must NOT replay entire turn after workspace.write_file succeeded"
    );
    assert_eq!(
        std::fs::read_to_string(ws.path().join("side_effect.txt")).unwrap(),
        "written once"
    );
}

#[test]
fn mid_tool_cancellation_closes_unresolved_calls_so_next_turn_succeeds() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");

    struct SlowCancelAdapter {
        descriptor: ModelProtocolAdapterDescriptor,
        step: AtomicUsize,
        started_tx: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>,
    }
    impl ModelProtocolAdapter for SlowCancelAdapter {
        fn descriptor(&self) -> &ModelProtocolAdapterDescriptor {
            &self.descriptor
        }
        fn generate(
            &self,
            _provider: ProviderInstanceDescriptor,
            _request: ModelGenerateRequest,
        ) -> ModelAdapterFuture {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // Step 0 asks for terminal.exec running a slow sleep command so interrupt_task
                // hits mid-tool while ToolCallStarted is persisted without ToolCallCompleted.
                return Box::pin(async {
                    tool_call_result(
                        "call-slow",
                        "terminal.exec",
                        json!({ "command": "ping -n 5 127.0.0.1" }),
                    )
                });
            }
            Box::pin(async { text_result("Recovered cleanly on next turn") })
        }
        fn stream(
            &self,
            _provider: ProviderInstanceDescriptor,
            _request: ModelGenerateRequest,
        ) -> ModelStreamFuture {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn stream_with_sink(
            &self,
            provider: ProviderInstanceDescriptor,
            request: ModelGenerateRequest,
            _sink: ModelStreamSink,
        ) -> ModelAdapterFuture {
            if let Some(tx) = self.started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            self.generate(provider, request)
        }
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let adapter = Arc::new(SlowCancelAdapter {
        descriptor: ModelProtocolAdapterDescriptor {
            adapter_id: "slow-cancel".into(),
            protocol: "scripted.test".into(),
            version: "1".into(),
            runner_id: "scripted.test.runner".into(),
            capability: ModelCapability::default(),
        },
        step: AtomicUsize::new(0),
        started_tx: Arc::new(Mutex::new(Some(tx))),
    });
    let mut models = BTreeMap::new();
    models.insert("scripted-model".into(), ModelCapability::default());
    let cfg = LiliaProviderConfig::Adapter {
        descriptor: ProviderInstanceDescriptor {
            provider_id: "scripted".into(),
            adapter_id: adapter.descriptor.adapter_id.clone(),
            endpoint: "http://127.0.0.1:0".into(),
            credential: CredentialRef {
                credential_id: "k".into(),
                revision: 1,
            },
            models,
            headers: BTreeMap::new(),
            compatibility: BTreeMap::new(),
            remote_execution_allowed: false,
        },
        adapter: Arc::clone(&adapter) as Arc<dyn ModelProtocolAdapter>,
        set_as_default: true,
    };

    let runtime = Arc::new(
        LiliaHarnessRuntime::open_with_options(
            LiliaDataPaths::from_home(home.path()),
            LiliaMode::Code,
            LiliaHarnessOptions {
                workspace_root: Some(ws.path().to_path_buf()),
                providers: vec![cfg],
                ..Default::default()
            },
        )
        .expect("open runtime"),
    );
    let proj = runtime
        .create_project("Cancel", Some(&ws.path().display().to_string()))
        .expect("proj");
    let task = runtime
        .create_task(Some(&proj.id), "Cancel mid tool")
        .expect("task");
    runtime
        .set_task_lilia_permission_mode(&task.id, LiliaPermissionMode::Bypass)
        .expect("bypass");

    let rt_bg = Arc::clone(&runtime);
    let task_bg = task.id.clone();
    let handle = thread::spawn(move || rt_bg.run_task_prompt(&task_bg, "Run slow cmd"));
    let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
    // Give Mutsuki time to enter `terminal.exec` mid-tool, then interrupt.
    thread::sleep(std::time::Duration::from_millis(250));
    let _ = runtime.interrupt_task(&task.id);
    let first_res = handle.join().expect("join turn");
    assert!(
        matches!(
            first_res,
            Err(lilia_harness::HarnessError::Cancelled { .. })
                | Ok(lilia_harness::AgentRunResult {
                    status: AgentRunStatus::Cancelled | AgentRunStatus::Completed,
                    ..
                })
        ),
        "unexpected first turn result: {first_res:?}"
    );

    // Next turn on the SAME task MUST NOT fail with `agent.tool.recovery_messages_not_allowed`.
    let second = runtime
        .run_task_prompt(&task.id, "Continue after cancel")
        .expect("next turn after cancel must succeed");
    assert_eq!(second.status, AgentRunStatus::Completed);
}

#[test]
fn cascading_checkpoint_restore_with_conversation_rewind_and_bypass_automation_work() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    std::fs::write(ws.path().join("doc.txt"), "v0\n").expect("seed doc");

    let adapter = Arc::new(ScriptedAdapter::new(vec![
        tool_call_result(
            "c1",
            "workspace.write_file",
            json!({ "path": "doc.txt", "content": "v1\n" }),
        ),
        text_result("Turn 1 updated doc"),
        tool_call_result(
            "c2",
            "workspace.write_file",
            json!({ "path": "doc.txt", "content": "v2\n" }),
        ),
        tool_call_result(
            "c3",
            "workspace.write_file",
            json!({ "path": "extra.txt", "content": "created in t2\n" }),
        ),
        text_result("Turn 2 updated doc and extra"),
        tool_call_result(
            "c4",
            "workspace.write_file",
            json!({ "path": "auto.txt", "content": "ok\n" }),
        ),
        text_result("Automation finished unattended"),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            ..Default::default()
        },
    )
    .expect("open runtime");
    let proj = runtime
        .create_project("Checkpoints", Some(&ws.path().display().to_string()))
        .expect("proj");
    let task = runtime
        .create_task(Some(&proj.id), "Rewind test")
        .expect("task");
    runtime
        .set_task_permission_mode(&task.id, AgentPermissionMode::Full)
        .expect("full");

    runtime
        .run_task_prompt(&task.id, "Edit doc v1")
        .expect("turn 1");
    runtime
        .run_task_prompt(&task.id, "Edit doc v2 and add extra")
        .expect("turn 2");

    let cps = runtime.list_task_checkpoints(&task.id).expect("list cps");
    assert_eq!(cps.len(), 2);
    let preview = runtime
        .preview_task_checkpoint_restore(&task.id, &cps[0].turn_id)
        .expect("preview");
    assert_eq!(preview.reverted_turns.len(), 2);
    assert!(
        preview
            .files
            .iter()
            .any(|f| f.path == "doc.txt" && f.action == CheckpointFileAction::Restore)
    );
    assert!(
        preview
            .files
            .iter()
            .any(|f| f.path == "extra.txt" && f.action == CheckpointFileAction::Remove)
    );

    let restored = runtime
        .restore_task_checkpoint_with_options(&task.id, &cps[0].turn_id, true)
        .expect("restore + rewind");
    assert_eq!(restored.reverted_turns.len(), 2);
    assert_eq!(
        std::fs::read_to_string(ws.path().join("doc.txt")).unwrap(),
        "v0\n"
    );
    assert!(!ws.path().join("extra.txt").exists());
    assert!(
        runtime.task_messages(&task.id).unwrap().is_empty(),
        "conversation rewound back to before turn 1"
    );

    // Unattended automation with cron + Bypass permission completes writes without WaitingApproval.
    let spec = runtime
        .save_automation(
            SaveAutomationInput {
                id: Some("auto-cron-bypass".into()),
                name: "Unattended Writer".into(),
                prompt: "Write auto.txt".into(),
                interval_secs: 60,
                project_id: Some(proj.id.as_str().to_owned()),
                enabled: true,
                ..Default::default()
            }
            .with_cron_expr("*/15 * * * *")
            .with_permission_mode(LiliaPermissionMode::Bypass),
        )
        .expect("save auto");
    let auto_run = runtime
        .run_automation_now(&spec.id)
        .expect("run automation");
    assert_eq!(auto_run.status, ProductWorkflowRunStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(ws.path().join("auto.txt")).unwrap(),
        "ok\n"
    );
}

fn write_json_hook_command(
    dir: &std::path::Path,
    name: &str,
    json_body: &str,
) -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        let script = dir.join(format!("{name}.cmd"));
        std::fs::write(&script, format!("@echo off\r\necho {json_body}\r\n"))
            .expect("write cmd hook");
        (script.display().to_string(), Vec::new())
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        let escaped = json_body.replace('\'', "'\\''");
        (
            "sh".to_owned(),
            vec!["-c".to_owned(), format!("printf '%s\\n' '{escaped}'")],
        )
    }
}

#[test]
fn post_tool_use_failure_hook_fires_on_tool_error_and_surfaces_injected_message() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    let marker = home.path().join("post_failure_ran.marker");

    let adapter = Arc::new(ScriptedAdapter::new(vec![
        tool_call_result(
            "call-fail-1",
            "workspace.read_file",
            json!({ "path": "missing_file.txt" }),
        ),
        text_result("Handled missing file"),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    #[cfg(windows)]
    let (cmd, args) = {
        let script = home.path().join("post_failure_hook.cmd");
        std::fs::write(
            &script,
            format!(
                "@echo off\r\necho ran> \"{}\"\r\necho {{\"decision\":\"allow\",\"injected_message\":\"FAILURE_RECOVERY_HINT_99\"}}\r\n",
                marker.display()
            ),
        )
        .expect("write failure hook cmd");
        (script.display().to_string(), Vec::new())
    };
    #[cfg(not(windows))]
    let (cmd, args) = (
        "sh".to_owned(),
        vec![
            "-c".to_owned(),
            format!(
                "printf 'ran' > '{}' && printf '%s\\n' '{{\"decision\":\"allow\",\"injected_message\":\"FAILURE_RECOVERY_HINT_99\"}}'",
                marker.display()
            ),
        ],
    );

    runtime
        .upsert_hook(
            HookScope::Global,
            HookRule {
                id: "post-failure-notice".into(),
                event: HookEvent::PostToolUseFailure,
                matcher: Some("workspace.read_file".into()),
                matcher_kind: HookMatcherKind::Exact,
                command: cmd,
                args,
                timeout_ms: 5_000,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Global,
            },
        )
        .expect("upsert PostToolUseFailure hook");

    let task = runtime
        .create_task(None, "PostToolUseFailure Hook Test")
        .expect("task");
    let run = runtime
        .run_task_prompt(&task.id, "Read missing_file.txt")
        .expect("run");
    assert_eq!(run.status, AgentRunStatus::Completed);
    assert!(
        marker.exists(),
        "PostToolUseFailure hook script must execute when tool fails"
    );

    let seen = adapter.seen_requests.lock().unwrap();
    assert!(seen.len() >= 2);
    let step2_payload: String = seen[1]
        .request
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        step2_payload.contains("FAILURE_RECOVERY_HINT_99"),
        "PostToolUseFailure injected_message must be surfaced in error tool output, got: {step2_payload}"
    );
}

#[test]
fn scoped_hook_message_buffer_isolates_subagent_hooks_from_unrelated_ptc_runs() {
    let home = tempfile::tempdir().expect("temp home");
    let ws = tempfile::tempdir().expect("temp ws");
    std::fs::write(ws.path().join("note.txt"), "hello subagent").unwrap();

    // Scripted turns:
    // Turn 1 (subagent): calls workspace.read_file (triggers PostToolUse hook) -> completes.
    // Turn 2 (parent PTC): calls run_tool_program with workspace.list_dir (no hook on list_dir) -> completes.
    let adapter = Arc::new(ScriptedAdapter::new(vec![
        tool_call_result(
            "call-sub-read",
            "workspace.read_file",
            json!({ "path": "note.txt" }),
        ),
        text_result("Subagent finished reading"),
        tool_call_result(
            "call-ptc-1",
            "run_tool_program",
            json!({
                "script": r#"return tools.workspace.list_dir({ path: "." });"#
            }),
        ),
        text_result("PTC finished"),
    ]));

    let runtime = LiliaHarnessRuntime::open_with_options(
        LiliaDataPaths::from_home(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(ws.path().to_path_buf()),
            providers: vec![adapter.provider_config()],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let (cmd, args) = write_json_hook_command(
        home.path(),
        "subagent_read_hook",
        r#"{"decision":"allow","injected_message":"SUBAGENT_ONLY_NOTICE_73"}"#,
    );
    runtime
        .upsert_hook(
            HookScope::Global,
            HookRule {
                id: "read-only-notice".into(),
                event: HookEvent::PostToolUse,
                matcher: Some("workspace.read_file".into()),
                matcher_kind: HookMatcherKind::Exact,
                command: cmd,
                args,
                timeout_ms: 5_000,
                enabled: true,
                env: BTreeMap::new(),
                cwd: None,
                scope: HookScope::Global,
            },
        )
        .expect("upsert PostToolUse hook");

    let task = runtime
        .create_task(None, "Scoped Hook Buffer Isolation")
        .expect("task");

    let subagent_res = runtime
        .spawn_subagent(
            &task.id,
            SubagentSpawnRequest {
                mode: SubagentExecutionMode::AgentAsTool,
                prompt: Some("Read note.txt".into()),
                role: Some("reader".into()),
                tasks: Vec::new(),
                allowed_tools: Vec::new(),
                max_steps: Some(4),
                max_total_tokens: None,
                read_only: false,
                inherit_conversation: false,
                isolate_worktree: false,
            },
        )
        .expect("spawn subagent");
    assert_eq!(subagent_res.runs.len(), 1);

    let ptc_run = runtime
        .run_task_prompt(&task.id, "List directory via PTC")
        .expect("run PTC task");
    assert_eq!(ptc_run.status, AgentRunStatus::Completed);

    let seen = adapter.seen_requests.lock().unwrap();
    // Request index 3 is the step after `run_tool_program` returns its tool output to the model.
    let ptc_followup_payload: String = seen
        .last()
        .expect("final model request")
        .request
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !ptc_followup_payload.contains("SUBAGENT_ONLY_NOTICE_73"),
        "subagent tool hook injected_message must NOT leak into unrelated run_tool_program output, got: {ptc_followup_payload}"
    );
}

#[test]
fn session_start_hook_injects_context_and_deny_blocks_session_creation() {
    // 1. Allow + injected_message is persisted into session and sent to model on turn 1.
    {
        let home = tempfile::tempdir().expect("temp home");
        let ws = tempfile::tempdir().expect("temp ws");
        let adapter = Arc::new(ScriptedAdapter::new(vec![text_result("Booted ok")]));
        let runtime = LiliaHarnessRuntime::open_with_options(
            LiliaDataPaths::from_home(home.path()),
            LiliaMode::Standard,
            LiliaHarnessOptions {
                workspace_root: Some(ws.path().to_path_buf()),
                providers: vec![adapter.provider_config()],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open runtime");

        let (cmd, args) = write_json_hook_command(
            home.path(),
            "session_start_allow",
            r#"{"decision":"allow","injected_message":"SESSION_BOOT_CONTEXT_77"}"#,
        );
        runtime
            .upsert_hook(
                HookScope::Global,
                HookRule {
                    id: "session-start-context".into(),
                    event: HookEvent::SessionStart,
                    matcher: None,
                    matcher_kind: HookMatcherKind::Glob,
                    command: cmd,
                    args,
                    timeout_ms: 5_000,
                    enabled: true,
                    env: BTreeMap::new(),
                    cwd: None,
                    scope: HookScope::Global,
                },
            )
            .expect("upsert SessionStart hook");

        let task = runtime
            .create_task(None, "SessionStart Inject Test")
            .expect("task");
        let run = runtime
            .run_task_prompt(&task.id, "Hello")
            .expect("run task");
        assert_eq!(run.status, AgentRunStatus::Completed);

        let seen = adapter.seen_requests.lock().unwrap();
        let req0_text: String = seen[0]
            .request
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            req0_text.contains("SESSION_BOOT_CONTEXT_77"),
            "SessionStart injected_message must be included in initial model request, got: {req0_text}"
        );

        let events = runtime.task_events(&task.id).expect("task events");
        assert!(
            events.iter().any(|env| matches!(
                &env.event,
                AgentEvent::ContextInjected { text, .. } if text == "SESSION_BOOT_CONTEXT_77"
            )),
            "SessionStart injected_message must be recorded as ContextInjected event"
        );
    }

    // 2. Deny + reason + injected_message blocks session start cleanly without binding.
    {
        let home = tempfile::tempdir().expect("temp home");
        let ws = tempfile::tempdir().expect("temp ws");
        let adapter = Arc::new(ScriptedAdapter::new(vec![text_result("Should not run")]));
        let runtime = LiliaHarnessRuntime::open_with_options(
            LiliaDataPaths::from_home(home.path()),
            LiliaMode::Standard,
            LiliaHarnessOptions {
                workspace_root: Some(ws.path().to_path_buf()),
                providers: vec![adapter.provider_config()],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open runtime");

        let (cmd, args) = write_json_hook_command(
            home.path(),
            "session_start_deny",
            r#"{"decision":"deny","reason":"workspace policy blocked","injected_message":"CONTACT_ADMIN"}"#,
        );
        runtime
            .upsert_hook(
                HookScope::Global,
                HookRule {
                    id: "session-start-deny".into(),
                    event: HookEvent::SessionStart,
                    matcher: None,
                    matcher_kind: HookMatcherKind::Glob,
                    command: cmd,
                    args,
                    timeout_ms: 5_000,
                    enabled: true,
                    env: BTreeMap::new(),
                    cwd: None,
                    scope: HookScope::Global,
                },
            )
            .expect("upsert SessionStart deny hook");

        let task = runtime
            .create_task(None, "SessionStart Deny Test")
            .expect("task");
        let err = runtime
            .run_task_prompt(&task.id, "Hello")
            .expect_err("SessionStart Deny must fail run_task_prompt");
        let msg = err.to_string();
        assert!(
            msg.contains("workspace policy blocked") && msg.contains("CONTACT_ADMIN"),
            "SessionStart Deny error should surface reason and injected_message, got: {msg}"
        );
        assert!(
            runtime.task_messages(&task.id).unwrap().is_empty(),
            "denied SessionStart must not bind a session to the task"
        );
    }
}

#[test]
fn turn_end_hook_consumes_injected_messages_decision_and_reason() {
    // 1. Allow + injected_message is appended to result.messages and session ContextInjected events.
    {
        let home = tempfile::tempdir().expect("temp home");
        let ws = tempfile::tempdir().expect("temp ws");
        let adapter = Arc::new(ScriptedAdapter::new(vec![text_result("Turn finished")]));
        let runtime = LiliaHarnessRuntime::open_with_options(
            LiliaDataPaths::from_home(home.path()),
            LiliaMode::Standard,
            LiliaHarnessOptions {
                workspace_root: Some(ws.path().to_path_buf()),
                providers: vec![adapter.provider_config()],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open runtime");

        let (cmd, args) = write_json_hook_command(
            home.path(),
            "turn_end_allow",
            r#"{"decision":"allow","injected_message":"TURN_AUDIT_COMPLETE_88"}"#,
        );
        runtime
            .upsert_hook(
                HookScope::Global,
                HookRule {
                    id: "turn-end-audit".into(),
                    event: HookEvent::TurnEnd,
                    matcher: None,
                    matcher_kind: HookMatcherKind::Glob,
                    command: cmd,
                    args,
                    timeout_ms: 5_000,
                    enabled: true,
                    env: BTreeMap::new(),
                    cwd: None,
                    scope: HookScope::Global,
                },
            )
            .expect("upsert TurnEnd hook");

        let task = runtime
            .create_task(None, "TurnEnd Inject Test")
            .expect("task");
        let run = runtime
            .run_task_prompt(&task.id, "Finish work")
            .expect("run task");
        assert_eq!(run.status, AgentRunStatus::Completed);
        assert!(
            run.messages
                .iter()
                .any(|m| m.role == AgentRole::System && m.content == "TURN_AUDIT_COMPLETE_88"),
            "TurnEnd injected_message must be surfaced in AgentRunResult.messages"
        );
        let events = runtime.task_events(&task.id).expect("task events");
        assert!(
            events.iter().any(|env| matches!(
                &env.event,
                AgentEvent::ContextInjected { text, .. } if text == "TURN_AUDIT_COMPLETE_88"
            )),
            "TurnEnd injected_message must be recorded as ContextInjected event"
        );
    }

    // 2. Deny + reason + injected_message surfaces failure from TurnEnd.
    {
        let home = tempfile::tempdir().expect("temp home");
        let ws = tempfile::tempdir().expect("temp ws");
        let adapter = Arc::new(ScriptedAdapter::new(vec![text_result("Turn finished")]));
        let runtime = LiliaHarnessRuntime::open_with_options(
            LiliaDataPaths::from_home(home.path()),
            LiliaMode::Standard,
            LiliaHarnessOptions {
                workspace_root: Some(ws.path().to_path_buf()),
                providers: vec![adapter.provider_config()],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open runtime");

        let (cmd, args) = write_json_hook_command(
            home.path(),
            "turn_end_deny",
            r#"{"decision":"deny","reason":"missing verification","injected_message":"RUN_TESTS"}"#,
        );
        runtime
            .upsert_hook(
                HookScope::Global,
                HookRule {
                    id: "turn-end-deny".into(),
                    event: HookEvent::TurnEnd,
                    matcher: None,
                    matcher_kind: HookMatcherKind::Glob,
                    command: cmd,
                    args,
                    timeout_ms: 5_000,
                    enabled: true,
                    env: BTreeMap::new(),
                    cwd: None,
                    scope: HookScope::Global,
                },
            )
            .expect("upsert TurnEnd deny hook");

        let task = runtime
            .create_task(None, "TurnEnd Deny Test")
            .expect("task");
        let err = runtime
            .run_task_prompt(&task.id, "Finish work")
            .expect_err("TurnEnd Deny must surface error");
        let msg = err.to_string();
        assert!(
            msg.contains("missing verification") && msg.contains("RUN_TESTS"),
            "TurnEnd Deny error should include reason and injected_message, got: {msg}"
        );
    }
}

#[test]
fn ptc_propagates_session_allowed_tools_and_auto_edit_writes_with_checkpoints() {
    // 1. AutoEdit mode propagates WorkspaceWrite approvals into PTC and captures checkpoints on workspace.edit_file.
    {
        let home = tempfile::tempdir().expect("temp home");
        let ws = tempfile::tempdir().expect("temp ws");
        std::fs::write(ws.path().join("target.txt"), "before line\n").expect("seed target");

        let adapter = Arc::new(ScriptedAdapter::new(vec![
            tool_call_result(
                "call-ptc-edit",
                "run_tool_program",
                json!({
                    "script": r#"return tools.workspace.edit_file({ path: "target.txt", old_text: "before line", new_text: "after line" });"#
                }),
            ),
            text_result("Edited via PTC"),
        ]));
        let runtime = LiliaHarnessRuntime::open_with_options(
            LiliaDataPaths::from_home(home.path()),
            LiliaMode::Code,
            LiliaHarnessOptions {
                workspace_root: Some(ws.path().to_path_buf()),
                providers: vec![adapter.provider_config()],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open runtime");

        let task = runtime
            .create_task(None, "PTC AutoEdit Test")
            .expect("create task");
        runtime
            .set_task_lilia_permission_mode(&task.id, LiliaPermissionMode::AutoEdit)
            .expect("set AutoEdit");

        let run = runtime
            .run_task_prompt(&task.id, "Edit target.txt via PTC")
            .expect("run task");
        assert_eq!(run.status, AgentRunStatus::Completed);
        assert_eq!(
            std::fs::read_to_string(ws.path().join("target.txt")).expect("read edited"),
            "after line\n"
        );
        let checkpoints = runtime
            .list_task_checkpoints(&task.id)
            .expect("list checkpoints");
        assert!(
            !checkpoints.is_empty(),
            "PTC workspace.edit_file must capture a rewind checkpoint"
        );
    }

    // 2. Ask mode blocks write in PTC unless session-allowed, after which write succeeds without ApprovalRequired.
    {
        let home = tempfile::tempdir().expect("temp home");
        let ws = tempfile::tempdir().expect("temp ws");

        let adapter = Arc::new(ScriptedAdapter::new(vec![
            tool_call_result(
                "call-ptc-write-ask",
                "run_tool_program",
                json!({
                    "script": r#"return tools.workspace.write_file({ path: "note.txt", content: "session allowed" });"#
                }),
            ),
            text_result("Written after session allow"),
        ]));
        let runtime = LiliaHarnessRuntime::open_with_options(
            LiliaDataPaths::from_home(home.path()),
            LiliaMode::Code,
            LiliaHarnessOptions {
                workspace_root: Some(ws.path().to_path_buf()),
                providers: vec![adapter.provider_config()],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open runtime");

        let task = runtime
            .create_task(None, "PTC Session Allow Test")
            .expect("create task");
        runtime
            .set_task_lilia_permission_mode(&task.id, LiliaPermissionMode::Ask)
            .expect("set Ask");
        runtime
            .allow_tool_for_session(&task.id, "workspace.write_file")
            .expect("allow workspace.write_file for session");

        let run = runtime
            .run_task_prompt(&task.id, "Write note.txt via PTC")
            .expect("run task");
        assert_eq!(run.status, AgentRunStatus::Completed);
        assert_eq!(
            std::fs::read_to_string(ws.path().join("note.txt")).expect("read note"),
            "session allowed"
        );
    }

    // 3. Unconditional PermissionRuleAction::Allow propagates into PTC even in Ask mode without session allow.
    {
        let home = tempfile::tempdir().expect("temp home");
        let ws = tempfile::tempdir().expect("temp ws");

        let adapter = Arc::new(ScriptedAdapter::new(vec![
            tool_call_result(
                "call-ptc-write-rule",
                "run_tool_program",
                json!({
                    "script": r#"return tools.workspace.write_file({ path: "rule.txt", content: "rule allowed" });"#
                }),
            ),
            text_result("Written via durable rule"),
        ]));
        let runtime = LiliaHarnessRuntime::open_with_options(
            LiliaDataPaths::from_home(home.path()),
            LiliaMode::Code,
            LiliaHarnessOptions {
                workspace_root: Some(ws.path().to_path_buf()),
                providers: vec![adapter.provider_config()],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open runtime");

        runtime
            .upsert_permission_rule(PermissionRule {
                id: "allow-ws-write".into(),
                tool: "workspace.write_file".into(),
                command_prefix: None,
                path_glob: None,
                action: PermissionRuleAction::Allow,
                enabled: true,
            })
            .expect("upsert allow rule");

        let task = runtime
            .create_task(None, "PTC Durable Rule Test")
            .expect("create task");
        runtime
            .set_task_lilia_permission_mode(&task.id, LiliaPermissionMode::Ask)
            .expect("set Ask");

        let run = runtime
            .run_task_prompt(&task.id, "Write rule.txt via PTC")
            .expect("run task");
        assert_eq!(run.status, AgentRunStatus::Completed);
        assert_eq!(
            std::fs::read_to_string(ws.path().join("rule.txt")).expect("read rule file"),
            "rule allowed"
        );
    }
}
