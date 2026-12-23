mod support;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use lilia_harness::{
    AndroidEndpoint, BrowserBackend, BrowserBackendOutcome, BrowserControl, BrowserError,
    BrowserHostDecision, BrowserHostRequestKind, BrowserOperation, BrowserPage, BrowserScope,
    BrowserState, BrowserTarget, ConversationId, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaMode, LiliaProviderConfig, LiliaProviderProfile, PROTOCOL_VERSION, PairDeviceInput,
    ProjectId, RemoteDispatchEnvelope, is_opaque_browser_resource_ref, redact_url,
};
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{
    AgentEvent, AgentMessage, AgentRunRequest, AgentRunStatus, CredentialRef, PermissionDecision,
    PermissionDecisionKind, ToolSideEffect,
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

fn tool_message_for_call(request: &Value, call_id: &str) -> String {
    request["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .find(|msg| msg["role"] == "tool" && msg["tool_call_id"] == call_id)
        .and_then(|msg| msg["content"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("missing tool output for `{call_id}` in {request}"))
}

struct TestBrowserBackend {
    pages: Mutex<BTreeMap<BrowserScope, BrowserPage>>,
    next_screenshot_bytes: Mutex<Option<Vec<u8>>>,
    next_host_requests: Mutex<Vec<BrowserHostRequestKind>>,
}

impl TestBrowserBackend {
    fn new() -> Self {
        Self {
            pages: Mutex::new(BTreeMap::new()),
            next_screenshot_bytes: Mutex::new(None),
            next_host_requests: Mutex::new(Vec::new()),
        }
    }

    fn set_next_screenshot_bytes(&self, bytes: Vec<u8>) {
        *self.next_screenshot_bytes.lock().expect("screenshot mutex") = Some(bytes);
    }

    fn queue_host_request(&self, kind: BrowserHostRequestKind) {
        self.next_host_requests
            .lock()
            .expect("host requests mutex")
            .push(kind);
    }
}

impl BrowserBackend for TestBrowserBackend {
    fn backend_name(&self) -> &'static str {
        "test-websurface"
    }

    fn is_available(&self) -> bool {
        true
    }

    fn open_scope(&self, scope: &BrowserScope) -> Result<BrowserPage, BrowserError> {
        let mut pages = self.pages.lock().expect("pages mutex");
        let page = pages.entry(scope.clone()).or_insert_with(|| BrowserPage {
            url: "about:blank".to_owned(),
            title: "Blank".to_owned(),
            targets: vec![BrowserTarget {
                id: "btn-login".to_owned(),
                role: "button".to_owned(),
                name: "Sign In".to_owned(),
            }],
            screenshot_artifact: None,
            screenshot_bytes: None,
        });
        Ok(page.clone())
    }

    fn execute(
        &self,
        scope: &BrowserScope,
        op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let mut pages = self.pages.lock().expect("pages mutex");
        let page = pages.entry(scope.clone()).or_insert_with(|| BrowserPage {
            url: "about:blank".to_owned(),
            title: "Blank".to_owned(),
            targets: Vec::new(),
            screenshot_artifact: None,
            screenshot_bytes: None,
        });

        match op {
            BrowserOperation::Observe => {}
            BrowserOperation::Navigate { url } => {
                page.url = url.clone();
                page.title = format!("Navigated to {}", redact_url(url));
                page.targets = vec![BrowserTarget {
                    id: "cta-continue".to_owned(),
                    role: "button".to_owned(),
                    name: "Continue".to_owned(),
                }];
            }
            BrowserOperation::Back => {
                page.url = "https://example.test/back".to_owned();
            }
            BrowserOperation::Forward => {
                page.url = "https://example.test/forward".to_owned();
            }
            BrowserOperation::Reload => {
                page.title = format!("{} (reloaded)", page.title);
            }
            BrowserOperation::Click { target } => {
                page.title = format!("Clicked {target}");
            }
            BrowserOperation::Type { target, .. } => {
                page.title = format!("Typed into {target}");
            }
            BrowserOperation::Scroll { x, y } => {
                page.title = format!("Scrolled {x},{y}");
            }
            BrowserOperation::Screenshot => {
                let bytes = self
                    .next_screenshot_bytes
                    .lock()
                    .expect("screenshot mutex")
                    .take()
                    .unwrap_or_else(|| b"\x89PNG\r\n\x1a\nTEST_PNG_BYTES".to_vec());
                page.screenshot_bytes = Some(bytes);
            }
        }

        let host_requests = self
            .next_host_requests
            .lock()
            .expect("host requests mutex")
            .drain(..)
            .collect();
        Ok(BrowserBackendOutcome::with_host_requests(
            page.clone(),
            host_requests,
        ))
    }

    fn close_scope(&self, scope: &BrowserScope) -> Result<(), BrowserError> {
        self.pages.lock().expect("pages mutex").remove(scope);
        Ok(())
    }
}

#[test]
fn m5_minimal_omits_browser_while_standard_code_and_creator_mount_browser_plugin_and_context() {
    let temp = tempfile::tempdir().expect("tempdir");

    // Minimal mode omits browser capability, tools, and context provider.
    let minimal_home = temp.path().join("minimal-home");
    let minimal_ws = temp.path().join("minimal-ws");
    std::fs::create_dir_all(&minimal_ws).expect("create minimal ws");
    let mut minimal_rt = LiliaHarnessRuntime::open_with_options(
        support::writer(&minimal_home),
        LiliaMode::Minimal,
        LiliaHarnessOptions {
            workspace_root: Some(minimal_ws),
            ..Default::default()
        },
    )
    .expect("open minimal runtime");
    assert!(!minimal_rt.capabilities().enable_browser);
    let minimal_tools: Vec<String> = minimal_rt
        .engine()
        .tools_for_profile("lilia.profile.minimal")
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(!minimal_tools.iter().any(|t| t.starts_with("browser.")));
    assert!(
        !minimal_rt
            .active_profile()
            .context
            .provider_ids
            .iter()
            .any(|p| p == "lilia.context.browser")
    );
    assert!(
        !minimal_rt
            .active_profile()
            .plugins
            .iter()
            .any(|p| p.plugin_id == "lilia.plugin.browser")
    );
    // Switching from Minimal -> Standard must immediately enable browser tools without rebooting.
    minimal_rt
        .switch_mode(LiliaMode::Standard)
        .expect("switch minimal -> standard");
    let upgraded_tools: Vec<String> = minimal_rt
        .engine()
        .tools_for_profile("lilia.profile.standard")
        .into_iter()
        .map(|t| t.name)
        .collect();
    for expected in ["browser.observe", "browser.navigate", "browser.act"] {
        assert!(
            upgraded_tools.iter().any(|t| t == expected),
            "switching Minimal -> Standard must expose `{expected}`"
        );
    }

    // Standard, Code, and Creator all enable browser and mount lilia.plugin.browser + lilia.context.browser.
    for mode in [LiliaMode::Standard, LiliaMode::Code, LiliaMode::Creator] {
        let home = temp.path().join(format!("{}-home", mode.as_str()));
        let ws = temp.path().join(format!("{}-ws", mode.as_str()));
        std::fs::create_dir_all(&ws).expect("create ws");
        let rt = LiliaHarnessRuntime::open_with_options(
            support::writer(&home),
            mode,
            LiliaHarnessOptions {
                workspace_root: Some(ws),
                ..Default::default()
            },
        )
        .expect("open mode runtime");
        assert!(rt.capabilities().enable_browser);
        assert!(
            rt.active_profile()
                .plugins
                .iter()
                .any(|p| p.plugin_id == "lilia.plugin.browser"),
            "{} must mount lilia.plugin.browser",
            mode.as_str()
        );
        assert!(
            rt.engine()
                .mounted_context_providers()
                .iter()
                .any(|p| p == "lilia.context.browser"),
            "{} must mount lilia.context.browser",
            mode.as_str()
        );

        let profile_tools: Vec<String> = rt
            .engine()
            .tools_for_profile(&format!("lilia.profile.{}", mode.as_str()))
            .into_iter()
            .map(|t| t.name)
            .collect();
        for expected in ["browser.observe", "browser.navigate", "browser.act"] {
            assert!(
                profile_tools.iter().any(|t| t == expected),
                "{} missing tool `{expected}`",
                mode.as_str()
            );
        }
    }
}

#[test]
fn m5_production_default_browser_backend_fails_loud_without_fake_pages() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let scope = BrowserScope {
        project_id: ProjectId::new("proj-unavail").expect("project id"),
        conversation_id: ConversationId::new("task-unavail").expect("task id"),
        tab_id: "tab-main".to_owned(),
    };

    let scope_arg = json!({
        "scope": {
            "projectId": scope.project_id.as_str(),
            "taskId": scope.conversation_id.as_str(),
            "tabId": scope.tab_id,
        }
    })
    .to_string();

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-obs-unavail",
                        "type": "function",
                        "function": {
                            "name": "browser.observe",
                            "arguments": scope_arg
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Browser is unavailable."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 25, "completion_tokens": 6, "total_tokens": 31}
        }),
    ]);

    // Explicitly inject UnavailableBrowserBackend to verify the unavailable fallback fails loud
    // without fabricating pages. (Production default uses BrowserSessionManager::native_or_unavailable.)
    // Also intentionally omit workspace_root so lilia.context.browser is the primary context provider binding!
    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("lilia.provider.default".into()),
            browser_backend: Some(Arc::new(lilia_harness::UnavailableBrowserBackend)),
            ..Default::default()
        },
    )
    .expect("open runtime");

    assert!(!runtime.browser_available());
    assert_eq!(runtime.browser_backend_name(), "unavailable");
    assert!(runtime.browser_states().is_empty());

    let err = runtime
        .browser_sessions()
        .observe(&scope)
        .expect_err("default unavailable browser backend must fail loud");
    assert!(matches!(err, BrowserError::Unavailable(_)));
    assert_eq!(err.code(), "agent.provider_unavailable");

    let session = runtime
        .engine()
        .create_session("lilia.profile.standard", Some("Unavailable Browser".into()))
        .expect("create session");
    let mut req = AgentRunRequest::new(
        "lilia.profile.standard",
        vec![AgentMessage::user("Observe browser tab")],
    );
    req.session_id = Some(session.session_id.clone());
    req.turn_id = Some("turn-unavail-1".into());
    let run = runtime.engine().run_turn(req).expect("run turn");
    assert_eq!(run.status, AgentRunStatus::Completed);
    assert!(run.events.iter().any(|env| {
        matches!(
            &env.event,
            AgentEvent::ContextInjected { provenance, text, .. }
                if provenance.provider_id == "lilia.context.browser"
                    && text.contains("unavailable")
        )
    }));

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 2);
    let tool_err = tool_message_for_call(&requests[1], "call-obs-unavail");
    assert!(
        tool_err.contains("agent.provider_unavailable"),
        "expected agent.provider_unavailable in tool error, got: {tool_err}"
    );
    assert!(runtime.browser_states().is_empty());
}

#[test]
fn m5_browser_observe_navigate_takeover_resume_and_screenshot_materialization() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(workspace.join("AGENTS.md"), "# Browser Test\n").expect("write AGENTS.md");

    let backend = Arc::new(TestBrowserBackend::new());
    let png_bytes = b"\x89PNG\r\n\x1a\nM5_SCREENSHOT_PAYLOAD".to_vec();
    backend.set_next_screenshot_bytes(png_bytes.clone());

    let scope = BrowserScope {
        project_id: ProjectId::new("proj-browser").expect("project id"),
        conversation_id: ConversationId::new("task-browser").expect("task id"),
        tab_id: "tab-1".to_owned(),
    };
    let scope_payload = json!({
        "projectId": scope.project_id.as_str(),
        "taskId": scope.conversation_id.as_str(),
        "tabId": scope.tab_id,
    });

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        // 1. Model calls browser.observe (ExternalRead -> executes without approval)
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-obs-1",
                        "type": "function",
                        "function": {
                            "name": "browser.observe",
                            "arguments": json!({ "scope": scope_payload }).to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
        }),
        // 2. Model calls browser.navigate (ExternalWrite -> pauses for WaitingApproval)
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-nav-1",
                        "type": "function",
                        "function": {
                            "name": "browser.navigate",
                            "arguments": json!({
                                "scope": scope_payload,
                                "url": "https://alice:secret@example.test/dashboard?token=tok123#frag"
                            }).to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 12, "total_tokens": 42}
        }),
        // 3. Model completes turn after approval
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Navigated to dashboard."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 40, "completion_tokens": 8, "total_tokens": 48}
        }),
        // 4. Turn 2 (while Human takeover is active): model calls browser.observe -> blocked with human_control_active
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-obs-blocked",
                        "type": "function",
                        "function": {
                            "name": "browser.observe",
                            "arguments": json!({ "scope": scope_payload }).to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Blocked during human takeover."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 24, "completion_tokens": 6, "total_tokens": 30}
        }),
        // 5. Turn 3 (after explicit human resume): model calls browser.act screenshot -> pauses for approval -> materializes PNG
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-shot-1",
                        "type": "function",
                        "function": {
                            "name": "browser.act",
                            "arguments": json!({
                                "scope": scope_payload,
                                "action": "screenshot"
                            }).to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 28, "completion_tokens": 10, "total_tokens": 38}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Screenshot captured."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 36, "completion_tokens": 6, "total_tokens": 42}
        }),
    ]);

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("lilia.provider.default".into()),
            browser_backend: Some(Arc::clone(&backend) as Arc<dyn BrowserBackend>),
            ..Default::default()
        },
    )
    .expect("open runtime");

    assert!(runtime.browser_available());
    assert_eq!(runtime.browser_backend_name(), "test-websurface");

    let session = runtime
        .engine()
        .create_session("lilia.profile.standard", Some("Browser E2E".into()))
        .expect("create session");

    // Turn 1: browser.observe succeeds, then browser.navigate pauses for approval.
    let mut req1 = AgentRunRequest::new(
        "lilia.profile.standard",
        vec![AgentMessage::user("Observe and navigate")],
    );
    req1.session_id = Some(session.session_id.clone());
    req1.turn_id = Some("turn-browser-1".into());
    let waiting = runtime.engine().run_turn(req1).expect("run turn 1");
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    assert_eq!(waiting.pending_approvals.len(), 1);
    let nav_approval = &waiting.pending_approvals[0];
    assert_eq!(nav_approval.tool, "browser.navigate");
    assert_eq!(nav_approval.side_effect, ToolSideEffect::ExternalWrite);

    let completed1 = runtime
        .engine()
        .resolve_approval(
            &session.session_id,
            &nav_approval.turn_id,
            vec![PermissionDecision {
                session_id: nav_approval.session_id.clone(),
                turn_id: nav_approval.turn_id.clone(),
                action_id: nav_approval.action_id.clone(),
                version: nav_approval.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .expect("resolve nav approval");
    assert_eq!(completed1.status, AgentRunStatus::Completed);

    let states_after_nav = runtime.browser_states();
    assert_eq!(states_after_nav.len(), 1);
    assert_eq!(states_after_nav[0].control, BrowserControl::Agent);
    assert_eq!(states_after_nav[0].page_version, 2);

    // Human takeover blocks subsequent Agent calls.
    let taken_over = runtime
        .browser_human_takeover(&scope)
        .expect("human takeover");
    assert_eq!(taken_over.control, BrowserControl::Human);

    let mut req2 = AgentRunRequest::new(
        "lilia.profile.standard",
        vec![AgentMessage::user("Observe while human controls tab")],
    );
    req2.session_id = Some(session.session_id.clone());
    req2.turn_id = Some("turn-browser-2".into());
    let blocked_turn = runtime.engine().run_turn(req2).expect("run turn 2");
    assert_eq!(blocked_turn.status, AgentRunStatus::Completed);

    // Explicit human resume restores Agent control.
    let resumed = runtime.browser_human_resume(&scope).expect("human resume");
    assert_eq!(resumed.control, BrowserControl::Agent);

    // Queue a host download request so we also exercise pending_host_requests + decide_host_request.
    backend.queue_host_request(BrowserHostRequestKind::Download {
        suggested_filename: "export.csv".into(),
    });

    // Turn 3: screenshot under resumed Agent control.
    let mut req3 = AgentRunRequest::new(
        "lilia.profile.standard",
        vec![AgentMessage::user("Take screenshot")],
    );
    req3.session_id = Some(session.session_id.clone());
    req3.turn_id = Some("turn-browser-3".into());
    let waiting_shot = runtime.engine().run_turn(req3).expect("run turn 3");
    assert_eq!(waiting_shot.status, AgentRunStatus::WaitingApproval);
    let shot_approval = &waiting_shot.pending_approvals[0];
    assert_eq!(shot_approval.tool, "browser.act");

    let completed3 = runtime
        .engine()
        .resolve_approval(
            &session.session_id,
            &shot_approval.turn_id,
            vec![PermissionDecision {
                session_id: shot_approval.session_id.clone(),
                turn_id: shot_approval.turn_id.clone(),
                action_id: shot_approval.action_id.clone(),
                version: shot_approval.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .expect("resolve screenshot approval");
    assert_eq!(completed3.status, AgentRunStatus::Completed);

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 7);

    // Verify Human takeover blocked tool call cleanly.
    let blocked_msg = tool_message_for_call(&requests[4], "call-obs-blocked");
    assert!(
        blocked_msg.contains("browser.human_control_active"),
        "expected browser.human_control_active, got: {blocked_msg}"
    );

    // Verify screenshot materialized under $LILIA_HOME/artifacts/browser/ with opaque ref & stripped bytes.
    let shot_msg = tool_message_for_call(&requests[6], "call-shot-1");
    let shot_state: BrowserState = serde_json::from_str(&shot_msg).expect("decode BrowserState");
    assert!(shot_state.page.screenshot_bytes.is_none());
    let artifact_ref = shot_state
        .page
        .screenshot_artifact
        .as_deref()
        .expect("opaque screenshot_artifact present");
    assert!(is_opaque_browser_resource_ref(artifact_ref));
    assert!(artifact_ref.starts_with("resource://browser/screenshots/"));
    assert!(artifact_ref.ends_with(".png"));
    assert!(!shot_msg.contains(&home.to_string_lossy().to_string()));

    let resolved_path = runtime
        .browser_sessions()
        .artifacts()
        .resolve_screenshot_path(artifact_ref)
        .expect("resolve screenshot path");
    assert!(resolved_path.starts_with(runtime.browser_artifacts_dir()));
    assert_eq!(std::fs::read(&resolved_path).expect("read png"), png_bytes);

    // Verify host request decision and scope close.
    let pending_host = runtime.browser_pending_host_requests();
    assert_eq!(pending_host.len(), 1);
    let receipt = runtime
        .browser_decide_host_request(pending_host[0].id, BrowserHostDecision::Reject)
        .expect("decide host request");
    assert_eq!(receipt.request.id, pending_host[0].id);
    assert!(runtime.browser_pending_host_requests().is_empty());

    runtime
        .browser_close_scope(&scope)
        .expect("close browser scope");
    assert!(runtime.browser_states().is_empty());
}

#[test]
fn m5_remote_control_lifecycle_and_http_bridge_end_to_end() {
    support::use_in_memory_credentials();
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let (endpoint, model_server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-remote-write",
                        "type": "function",
                        "function": {
                            "name": "workspace.write_file",
                            "arguments": "{\"path\":\"remote_note.txt\",\"content\":\"remote-approved\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 18, "completion_tokens": 10, "total_tokens": 28}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Remote note saved."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 24, "completion_tokens": 6, "total_tokens": 30}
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
    .expect("open runtime");

    // Seed real product data & non-secret provider profile.
    runtime
        .save_provider_profile(LiliaProviderProfile {
            id: "deepseek-main".into(),
            label: "DeepSeek".into(),
            protocol_family: "openai.chat-completions".into(),
            endpoint: "https://api.deepseek.com/v1".into(),
            model: "deepseek-chat".into(),
            credential_key: "provider.deepseek".into(),
            is_default: true,
            ..Default::default()
        })
        .expect("save provider profile");
    let project = runtime
        .create_project("RemoteProj", Some(&workspace.display().to_string()))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Remote Orchestrated Task")
        .expect("create task");

    // Configure remote host and start local HTTP bridge.
    let initial_status = runtime.remote_status().expect("initial remote status");
    assert!(!initial_status.host_enabled);
    assert_eq!(initial_status.state, "disabled");

    runtime
        .remote_set_host_enabled(true)
        .expect("enable remote host");
    runtime
        .remote_set_pc_name("LiliaDesk")
        .expect("set pc name");
    runtime
        .remote_set_keep_awake_enabled(true)
        .expect("set keep awake");

    let bridge = runtime
        .start_local_remote_bridge()
        .expect("start loopback remote bridge");
    let base_url = bridge.bridge_url();
    let client = reqwest::blocking::Client::new();

    // 1. GET /status -> ready
    let status_res: Value = client
        .get(format!("{base_url}/status"))
        .send()
        .expect("GET /status")
        .json()
        .expect("status json");
    assert_eq!(status_res["ok"], json!(true));
    assert_eq!(status_res["status"]["hostEnabled"], json!(true));
    assert_eq!(status_res["status"]["state"], json!("ready"));
    assert_eq!(status_res["status"]["pcName"], json!("LiliaDesk"));

    // 2. start_pairing -> POST /pair
    let ticket = runtime
        .remote_start_pairing(&base_url)
        .expect("start pairing");
    let pair_resp = client
        .post(format!("{base_url}/pair"))
        .json(&PairDeviceInput {
            ticket_id: ticket.ticket_id,
            challenge: ticket.challenge,
            device_name: "Pixel 9".into(),
            protocol_version: PROTOCOL_VERSION,
            android_endpoint: AndroidEndpoint {
                endpoint_id: "android-pixel-9".into(),
                relay_url: None,
                direct_addresses: Vec::new(),
            },
        })
        .send()
        .expect("POST /pair");
    assert_eq!(pair_resp.status().as_u16(), 200);
    let pair_json: Value = pair_resp.json().expect("pair json");
    assert_eq!(pair_json["ok"], json!(true));
    assert_eq!(pair_json["device"]["deviceId"], json!("android-pixel-9"));
    let auth_token = pair_json["authToken"]
        .as_str()
        .expect("pair authToken")
        .to_owned();

    let dispatch = |req_id: &str, request: Value| -> (u16, Value) {
        let body = serde_json::to_vec(&RemoteDispatchEnvelope {
            id: req_id.to_owned(),
            protocol_version: PROTOCOL_VERSION,
            sent_at: 1_710_000_000_000,
            device_id: "android-pixel-9".into(),
            request,
        })
        .expect("dispatch body");
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis() as u64;
        let resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .header("X-Lilia-Timestamp", timestamp.to_string())
            .header(
                "X-Lilia-Signature",
                lilia_plugin_remote::sign_remote_request(&auth_token, timestamp, &body),
            )
            .body(body)
            .send()
            .expect("POST /dispatch");
        let code = resp.status().as_u16();
        let body: Value = resp.json().expect("dispatch json");
        (code, body)
    };

    // 3. Authenticated POST /dispatch: tasks.list
    let (code, tasks_list) = dispatch("d-1", json!({ "type": "tasks.list", "limit": 20 }));
    assert_eq!(code, 200);
    assert_eq!(tasks_list["ok"], json!(true));
    assert_eq!(tasks_list["payload"]["type"], json!("tasks.list"));
    assert_eq!(
        tasks_list["payload"]["tasks"][0]["taskId"],
        json!(conversation.id.as_str())
    );
    assert_eq!(
        tasks_list["payload"]["tasks"][0]["projectName"],
        json!("RemoteProj")
    );

    // 4. tasks.get & connection.resume
    let (code, task_get) = dispatch(
        "d-2",
        json!({ "type": "tasks.get", "taskId": conversation.id.as_str() }),
    );
    assert_eq!(code, 200);
    assert_eq!(
        task_get["payload"]["task"]["title"],
        json!("Remote Orchestrated Task")
    );

    let (code, resume_res) = dispatch(
        "d-3",
        json!({ "type": "connection.resume", "androidEndpointId": "android-pixel-9" }),
    );
    assert_eq!(code, 200);
    assert_eq!(resume_res["payload"]["accepted"], json!(true));

    // 5. provider.status.read
    let (code, provider_status) = dispatch("d-4", json!({ "type": "provider.status.read" }));
    assert_eq!(code, 200);
    assert_eq!(provider_status["payload"]["type"], json!("provider.status"));
    assert_eq!(provider_status["payload"]["ready"], json!(true));
    assert_eq!(
        provider_status["payload"]["backend"],
        json!("openai.chat-completions")
    );

    // 6. harness.status & harness.mode.switch
    let (code, harness_status) = dispatch("d-5", json!({ "type": "harness.status" }));
    assert_eq!(code, 200);
    assert_eq!(harness_status["payload"]["activeMode"], json!("standard"));
    assert_eq!(harness_status["payload"]["taskCount"], json!(1));
    assert_eq!(harness_status["payload"]["projectCount"], json!(2));

    let (code, mode_switch) = dispatch(
        "d-6",
        json!({ "type": "harness.mode.switch", "mode": "code" }),
    );
    assert_eq!(code, 200);
    assert_eq!(mode_switch["payload"]["activeMode"], json!("code"));
    assert_eq!(runtime.active_mode(), LiliaMode::Code);

    // 7. chat.send -> pauses for approval -> interaction.pending.read -> interaction.respond -> timeline & trajectory
    let (code, chat_res) = dispatch(
        "d-7",
        json!({
            "type": "chat.send",
            "taskId": conversation.id.as_str(),
            "content": "Write remote_note.txt"
        }),
    );
    assert_eq!(code, 200);
    assert_eq!(chat_res["payload"]["status"], json!("waiting_approval"));

    let (code, pending_res) = dispatch(
        "d-8",
        json!({ "type": "interaction.pending.read", "taskId": conversation.id.as_str() }),
    );
    assert_eq!(code, 200);
    let interactions = pending_res["payload"]["interactions"]
        .as_array()
        .expect("interactions array");
    assert_eq!(interactions.len(), 1);
    let req_id = interactions[0]["requestId"]
        .as_str()
        .expect("requestId")
        .to_owned();

    let (code, respond_res) = dispatch(
        "d-9",
        json!({
            "type": "interaction.respond",
            "response": {
                "taskId": conversation.id.as_str(),
                "requestId": req_id,
                "kind": "permission_approval",
                "result": { "action": "approve" }
            }
        }),
    );
    assert_eq!(code, 200);
    assert_eq!(respond_res["payload"]["status"], json!("completed"));
    assert_eq!(
        std::fs::read_to_string(workspace.join("remote_note.txt")).expect("read remote_note.txt"),
        "remote-approved"
    );

    let (code, snapshot_res) = dispatch(
        "d-10",
        json!({ "type": "timeline.snapshot", "taskId": conversation.id.as_str(), "limit": 20 }),
    );
    assert_eq!(code, 200);
    let snapshot_events = snapshot_res["payload"]["events"]
        .as_array()
        .expect("timeline events");
    assert!(!snapshot_events.is_empty());
    let first_event_id = snapshot_events[0]["id"].as_str().expect("first event id");

    let (code, subscribe_res) = dispatch(
        "d-11",
        json!({
            "type": "timeline.subscribe",
            "taskId": conversation.id.as_str(),
            "afterEventId": first_event_id
        }),
    );
    assert_eq!(code, 200);
    assert!(
        subscribe_res["payload"]["events"]
            .as_array()
            .expect("subscribed events")
            .len()
            < snapshot_events.len()
    );

    let (code, traj_res) = dispatch(
        "d-12",
        json!({ "type": "harness.trajectory.read", "taskId": conversation.id.as_str() }),
    );
    assert_eq!(code, 200);
    assert!(
        traj_res["payload"]["trajectory"]["total_events"]
            .as_u64()
            .expect("total_events")
            > 0
    );

    let (code, subagents_res) = dispatch(
        "d-13",
        json!({ "type": "harness.subagents.read", "taskId": conversation.id.as_str() }),
    );
    assert_eq!(code, 200);
    assert!(subagents_res["payload"]["subagents"].is_array());

    // 8. revoke_device -> subsequent dispatch rejected with 403 forbidden
    runtime
        .remote_revoke_device("android-pixel-9")
        .expect("revoke device");
    let (code, rejected_res) = dispatch("d-14", json!({ "type": "tasks.list" }));
    assert_eq!(code, 403);
    assert_eq!(rejected_res["ok"], json!(false));
    assert_eq!(rejected_res["error"]["code"], json!("forbidden"));

    bridge.shutdown();
    let model_requests = model_server.join().expect("model server");
    assert_eq!(model_requests.len(), 2);
}
