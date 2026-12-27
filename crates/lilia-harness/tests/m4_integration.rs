mod support;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::thread;

use lilia_harness::{
    LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaProviderConfig, PtcExecutionResult,
    ReloadOptions, ScaffoldPluginRequest,
};
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{
    AgentEvent, AgentMessage, AgentRunRequest, AgentRunStatus, CredentialRef, PermissionDecision,
    PermissionDecisionKind, ToolSideEffect,
};
use mutsuki_runtime_host::{ScopeEventKind, ScopeState};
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

fn run_git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_temp_git_repo(root: &Path) {
    run_git(root, &["init"]);
    run_git(root, &["config", "user.name", "Lilia Test"]);
    run_git(root, &["config", "user.email", "lilia@example.com"]);
    std::fs::create_dir_all(root.join("src")).expect("create src");
    std::fs::write(
        root.join("src/lib.rs"),
        "pub struct BetaItem;\n\npub fn alpha_fn() -> i32 {\n    1\n}\n\npub fn alpha_helper() -> i32 {\n    2\n}\n",
    )
    .expect("write src/lib.rs");
    std::fs::write(root.join("AGENTS.md"), "# Rules\nCargo first.\n").expect("write AGENTS.md");
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial commit"]);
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

#[test]
fn m4_code_mode_runs_ptc_parallel_filter_project_and_rejects_unapproved_or_recursive() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    init_temp_git_repo(&workspace);

    let ptc_valid_program = json!({
        "steps": [
            {
                "kind": "parallel",
                "id": "gather",
                "calls": [
                    { "id": "dir", "tool": "workspace.list_dir", "input": { "path": "." } },
                    { "id": "syms", "tool": "coding.code_index", "input": { "path_prefix": "src" } }
                ]
            },
            {
                "kind": "filter",
                "id": "alpha_only",
                "from_step": "syms",
                "pointer": "/symbols",
                "field": "name",
                "contains": "alpha"
            },
            {
                "kind": "project",
                "id": "projected",
                "from_step": "alpha_only",
                "fields": ["name", "path", "line"],
                "limit": 5
            }
        ]
    })
    .to_string();

    let ptc_unapproved_write = json!({
        "steps": [
            {
                "kind": "call",
                "id": "write_try",
                "tool": "workspace.write_file",
                "input": { "path": "forbidden.txt", "content": "nope" }
            }
        ]
    })
    .to_string();

    let ptc_unapproved_exec = json!({
        "steps": [
            {
                "kind": "call",
                "id": "exec_try",
                "tool": "terminal.exec",
                "input": { "program": "echo", "args": ["nope"] }
            }
        ]
    })
    .to_string();

    let ptc_recursive = json!({
        "steps": [
            {
                "kind": "call",
                "id": "recurse_try",
                "tool": "run_tool_program",
                "input": { "steps": [] }
            }
        ]
    })
    .to_string();

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-ptc-ok",
                        "type": "function",
                        "function": {
                            "name": "run_tool_program",
                            "arguments": ptc_valid_program
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 12, "total_tokens": 42}
        }),
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [
                        {
                            "id": "call-ptc-write",
                            "type": "function",
                            "function": {
                                "name": "run_tool_program",
                                "arguments": ptc_unapproved_write
                            }
                        },
                        {
                            "id": "call-ptc-exec",
                            "type": "function",
                            "function": {
                                "name": "run_tool_program",
                                "arguments": ptc_unapproved_exec
                            }
                        },
                        {
                            "id": "call-ptc-recurse",
                            "type": "function",
                            "function": {
                                "name": "run_tool_program",
                                "arguments": ptc_recursive
                            }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 40, "completion_tokens": 18, "total_tokens": 58}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "PTC pipeline verified."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 50, "completion_tokens": 8, "total_tokens": 58}
        }),
    ]);

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.clone()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("lilia.provider.default".into()),
            ..Default::default()
        },
    )
    .expect("open runtime");

    assert!(runtime.plugins_dir().is_dir());
    assert!(runtime.ptc_artifacts_dir().is_dir());

    let project = runtime
        .create_project("PtcProject", Some(&workspace.display().to_string()))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Run PTC program")
        .expect("create task");
    let result = runtime
        .run_conversation_prompt(&conversation.id, "Index and filter alpha symbols via PTC")
        .expect("run task prompt");
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert!(
        !workspace.join("forbidden.txt").exists(),
        "unapproved workspace.write_file inside PTC must never write"
    );

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 3);

    let ptc_ok_json = tool_message_for_call(&requests[1], "call-ptc-ok");
    let ptc_res: PtcExecutionResult =
        serde_json::from_str(&ptc_ok_json).expect("decode PtcExecutionResult");
    assert_eq!(ptc_res.steps_executed, 3);
    assert_eq!(ptc_res.tool_calls_executed, 2);
    assert_eq!(ptc_res.parallel_batches, 1);
    let rows = ptc_res
        .final_output
        .as_array()
        .expect("projected array output");
    let names: Vec<&str> = rows.iter().filter_map(|row| row["name"].as_str()).collect();
    assert_eq!(names, vec!["alpha_fn", "alpha_helper"]);
    assert!(rows.iter().all(|row| row.get("kind").is_none()));

    let write_err = tool_message_for_call(&requests[2], "call-ptc-write");
    assert!(
        write_err.contains("agent.approval_required") || write_err.contains("approval"),
        "expected unapproved write rejection, got: {write_err}"
    );
    let exec_err = tool_message_for_call(&requests[2], "call-ptc-exec");
    assert!(
        exec_err.contains("agent.approval_required") || exec_err.contains("approval"),
        "expected unapproved terminal.exec rejection, got: {exec_err}"
    );
    let recurse_err = tool_message_for_call(&requests[2], "call-ptc-recurse");
    assert!(
        recurse_err.contains("ptc.recursion_blocked") || recurse_err.contains("recursive"),
        "expected recursive PTC rejection, got: {recurse_err}"
    );
}

#[test]
fn m4_creator_mode_inspects_scaffolds_validates_and_reloads_scopes_with_approval_gate() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(workspace.join("AGENTS.md"), "# Creator Mode\n").expect("AGENTS.md");

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-inspect",
                        "type": "function",
                        "function": {
                            "name": "creator.inspect_runtime",
                            "arguments": "{}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 25, "completion_tokens": 10, "total_tokens": 35}
        }),
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-scaffold",
                        "type": "function",
                        "function": {
                            "name": "creator.scaffold_plugin",
                            "arguments": "{\"plugin_id\":\"demo-user-plugin\",\"name\":\"Demo User Plugin\",\"description\":\"M4 creator test plugin\",\"tool_name\":\"demo.ping\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 15, "total_tokens": 45}
        }),
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-validate",
                        "type": "function",
                        "function": {
                            "name": "creator.validate_plugin",
                            "arguments": "{\"plugin_id\":\"demo-user-plugin\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 35, "completion_tokens": 12, "total_tokens": 47}
        }),
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-reload",
                        "type": "function",
                        "function": {
                            "name": "creator.reload_plan",
                            "arguments": "{\"plugin_id\":\"demo-user-plugin\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 40, "completion_tokens": 12, "total_tokens": 52}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "User plugin scaffolded, validated, and reloaded."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 45, "completion_tokens": 10, "total_tokens": 55}
        }),
    ]);

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Creator,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.clone()),
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("lilia.provider.default".into()),
            ..Default::default()
        },
    )
    .expect("open creator runtime");

    let session = runtime
        .engine()
        .create_session("lilia.profile.creator", Some("Creator Workflow".into()))
        .expect("create session");
    let mut req = AgentRunRequest::new(
        "lilia.profile.creator",
        vec![AgentMessage::user(
            "Inspect runtime, scaffold demo-user-plugin, validate, and reload",
        )],
    );
    req.session_id = Some(session.session_id.clone());
    req.turn_id = Some("turn-creator-1".into());

    // 1. Pauses for creator.scaffold_plugin approval.
    let waiting_scaffold = runtime.engine().run_turn(req).expect("run turn 1");
    assert_eq!(waiting_scaffold.status, AgentRunStatus::WaitingApproval);
    assert!(waiting_scaffold.events.iter().any(|env| {
        matches!(
            &env.event,
            AgentEvent::ContextInjected { provenance, text, .. }
                if provenance.provider_id == "lilia.context.plugins"
                    && text.contains("lilia.harness.root")
        )
    }));
    let scaffold_approval = &waiting_scaffold.pending_approvals[0];
    assert_eq!(scaffold_approval.tool, "creator.scaffold_plugin");
    assert_eq!(
        scaffold_approval.side_effect,
        ToolSideEffect::WorkspaceWrite
    );

    // 2. Approve scaffold -> validates -> pauses for creator.reload_plan approval.
    let waiting_reload = runtime
        .engine()
        .resolve_approval(
            &session.session_id,
            &scaffold_approval.turn_id,
            vec![PermissionDecision {
                session_id: scaffold_approval.session_id.clone(),
                turn_id: scaffold_approval.turn_id.clone(),
                action_id: scaffold_approval.action_id.clone(),
                version: scaffold_approval.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .expect("resolve scaffold approval");
    assert_eq!(waiting_reload.status, AgentRunStatus::WaitingApproval);
    let reload_approval = &waiting_reload.pending_approvals[0];
    assert_eq!(reload_approval.tool, "creator.reload_plan");

    // 3. Approving the reload does not allow the new plugin to run.
    let completed = runtime
        .engine()
        .resolve_approval(
            &session.session_id,
            &reload_approval.turn_id,
            vec![PermissionDecision {
                session_id: reload_approval.session_id.clone(),
                turn_id: reload_approval.turn_id.clone(),
                action_id: reload_approval.action_id.clone(),
                version: reload_approval.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .expect("resolve reload approval");
    assert_eq!(completed.status, AgentRunStatus::Completed);

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 5);
    let inspect_msg = tool_message_for_call(&requests[1], "call-inspect");
    assert!(inspect_msg.contains("\"active_mode\":\"creator\""));
    assert!(inspect_msg.contains("lilia.context.plugins"));
    let validate_msg = tool_message_for_call(&requests[3], "call-validate");
    assert!(validate_msg.contains("\"valid\":true"));
    let reload_msg = tool_message_for_call(&requests[4], "call-reload");
    assert!(reload_msg.contains("has not allowed"), "{reload_msg}");
    support::allow_plugin(&runtime, "demo-user-plugin");

    // Verify LiliaHarnessRuntime direct introspection and reload generation bump 1 -> 2.
    let listed = runtime.list_user_plugins().expect("list_user_plugins");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].plugin_id, "demo-user-plugin");
    assert!(listed[0].valid);

    let gen1_scope_id = runtime
        .scope_snapshots()
        .into_iter()
        .find(|s| s.plugin_id == "demo-user-plugin" && s.plugin_generation == 1)
        .expect("gen 1 snapshot present before reload")
        .scope_id
        .as_str()
        .to_owned();

    let receipt_2 = runtime
        .reload_user_plugin_live("demo-user-plugin", &ReloadOptions::default())
        .expect("reload gen 2");
    assert_eq!(receipt_2.generation, 2);
    assert!(receipt_2.previous_scope_disposed);
    assert_ne!(receipt_2.scope_id, gen1_scope_id);

    let introspection = runtime.inspect_runtime().expect("inspect_runtime");
    assert_eq!(introspection.active_mode, "creator");
    let active_demo: Vec<_> = introspection
        .scopes
        .iter()
        .filter(|s| s.plugin_id == "demo-user-plugin" && s.state == "Active")
        .collect();
    assert_eq!(active_demo.len(), 1);
    assert_eq!(active_demo[0].generation, 2);

    let snapshots = runtime.scope_snapshots();
    assert!(
        !snapshots
            .iter()
            .any(|s| s.scope_id.as_str() == gen1_scope_id),
        "disposed gen 1 scope must be retired from active snapshots"
    );
    assert!(
        runtime
            .scope_manager()
            .events_after(0)
            .into_iter()
            .any(|ev| {
                ev.scope_id.as_str() == gen1_scope_id
                    && matches!(
                        ev.kind,
                        ScopeEventKind::StateChanged {
                            to: ScopeState::Disposed,
                            ..
                        }
                    )
            }),
        "scope manager must record Disposed transition for gen 1"
    );

    // Also verify invalid plugin fails validation & reload with zero leaked scopes.
    let scaffold_bad = runtime
        .scaffold_user_plugin(ScaffoldPluginRequest::new(
            "bad-acl-plugin",
            "Bad ACL",
            "Contains forbidden ACL call",
        ))
        .expect("scaffold bad base");
    assert_eq!(scaffold_bad.plugin_id, "bad-acl-plugin");
    let bad_lib = runtime.plugins_dir().join("bad-acl-plugin/src/lib.rs");
    let orig = std::fs::read_to_string(&bad_lib).expect("read bad lib.rs");
    std::fs::write(
        &bad_lib,
        format!("{orig}\npub fn bad() {{ let _ = \"Set-Acl\"; }}\n"),
    )
    .expect("inject forbidden pattern");

    let bad_report = runtime
        .validate_user_plugin("bad-acl-plugin")
        .expect("validate bad plugin");
    assert!(!bad_report.valid);
    let before_scopes = runtime.scope_snapshots().len();
    let reload_err = runtime
        .reload_user_plugin_live("bad-acl-plugin", &ReloadOptions::default())
        .expect_err("invalid plugin must fail reload");
    assert!(reload_err.to_string().contains("validation failed"));
    assert_eq!(
        runtime.scope_snapshots().len(),
        before_scopes,
        "invalid plugin reload must leak zero scopes"
    );
}

#[test]
fn m4_standard_and_minimal_modes_exclude_ptc_and_creator_tools() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(&home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace),
            ..Default::default()
        },
    )
    .expect("open runtime");

    let tools_for = |profile_id: &str| -> Vec<String> {
        runtime
            .engine()
            .tools_for_profile(profile_id)
            .into_iter()
            .map(|t| t.name)
            .collect()
    };

    let minimal = tools_for("lilia.profile.minimal");
    assert!(!minimal.iter().any(|t| t == "run_tool_program"));
    assert!(!minimal.iter().any(|t| t.starts_with("creator.")));

    let standard = tools_for("lilia.profile.standard");
    assert!(!standard.iter().any(|t| t == "run_tool_program"));
    assert!(!standard.iter().any(|t| t.starts_with("creator.")));
    assert!(standard.iter().any(|t| t == "terminal.exec"));

    let code = tools_for("lilia.profile.code");
    assert!(code.iter().any(|t| t == "run_tool_program"));
    assert!(!code.iter().any(|t| t.starts_with("creator.")));

    let creator = tools_for("lilia.profile.creator");
    assert!(creator.iter().any(|t| t == "run_tool_program"));
    for expected in [
        "creator.inspect_runtime",
        "creator.validate_plugin",
        "creator.scaffold_plugin",
        "creator.reload_plan",
    ] {
        assert!(
            creator.iter().any(|t| t == expected),
            "expected `{expected}` in Creator mode"
        );
    }
    assert!(!creator.iter().any(|t| t == "cordis_inspect"));
    assert!(!creator.iter().any(|t| t == "plugin_manager"));
}
