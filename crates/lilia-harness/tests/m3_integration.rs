mod support;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::thread;

use lilia_contracts::{
    Actor, AgentSessionRef, ArtifactId, AssetContent, AssetUsage, AssetVersion, DesignPrinciple,
    MilestoneId, ProductArtifact, ProductEntity, ProductMilestone, ProductRevision,
    ProductWorkflow, ProjectAsset, ProjectAssetId, WorkflowId,
};
use lilia_harness::{
    DelegationBudget, DelegationScope, DomainSummary, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaMode, LiliaProviderConfig, LiliaProviderProfile, SubAgentRunStatus,
    intersect_delegation_policy,
};
use lilia_plugin_terminal::{filter_environment, filtered_environment, is_secret_env_key};
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentMessage, AgentPermissionMode,
    AgentRunRequest, AgentRunStatus, AgentSessionAppendRequest, CredentialRef, PermissionDecision,
    PermissionDecisionKind, SubAgentStatusUpdate, ToolSideEffect,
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
        "pub struct HarnessWidget;\n\npub fn compute_delta(x: i32) -> i32 {\n    x + 1\n}\n",
    )
    .expect("write src/lib.rs");
    std::fs::write(root.join("AGENTS.md"), "# Rules\nCargo first.\n").expect("write AGENTS.md");
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial commit"]);
}

#[test]
fn m3_code_mode_mounts_coding_tools_and_executes_git_status_and_code_index() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    init_temp_git_repo(&workspace);

    // Create an unstaged edit and an untracked file so git_status & git_diff observe real changes.
    std::fs::write(
        workspace.join("src/lib.rs"),
        "pub struct HarnessWidget;\n\npub fn compute_delta(x: i32) -> i32 {\n    x + 2\n}\n",
    )
    .expect("modify src/lib.rs");
    std::fs::write(workspace.join("notes.md"), "# Notes\nUntracked note\n")
        .expect("write untracked notes.md");

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [
                        {
                            "id": "call-git-status",
                            "type": "function",
                            "function": {
                                "name": "coding.git_status",
                                "arguments": "{}"
                            }
                        },
                        {
                            "id": "call-code-index",
                            "type": "function",
                            "function": {
                                "name": "coding.code_index",
                                "arguments": "{\"query\":\"compute_delta\",\"path_prefix\":\"src\"}"
                            }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 15, "total_tokens": 45}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Git status and code index complete."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 40, "completion_tokens": 8, "total_tokens": 48}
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

    // Verify per-mode tool mounting boundaries.
    let minimal_tools: Vec<String> = runtime
        .engine()
        .tools_for_profile("lilia.profile.minimal")
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(!minimal_tools.iter().any(|t| t == "terminal.exec"));
    assert!(!minimal_tools.iter().any(|t| t.starts_with("coding.")));

    let standard_tools: Vec<String> = runtime
        .engine()
        .tools_for_profile("lilia.profile.standard")
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(standard_tools.iter().any(|t| t == "terminal.exec"));
    assert!(standard_tools.iter().any(|t| t == "coding.git_status"));
    assert!(standard_tools.iter().any(|t| t == "coding.git_diff"));
    assert!(
        standard_tools
            .iter()
            .any(|t| t == "coding.git_worktree_list")
    );
    assert!(standard_tools.iter().any(|t| t == "coding.apply_patch"));
    assert!(!standard_tools.iter().any(|t| t == "coding.code_index"));
    assert!(!standard_tools.iter().any(|t| t.starts_with("coding.lsp_")));

    let code_tools: Vec<String> = runtime
        .engine()
        .tools_for_profile("lilia.profile.code")
        .into_iter()
        .map(|t| t.name)
        .collect();
    for expected in [
        "coding.git_status",
        "coding.git_diff",
        "coding.git_worktree_list",
        "coding.code_index",
        "coding.apply_patch",
        "terminal.exec",
    ] {
        assert!(
            code_tools.iter().any(|t| t == expected),
            "expected tool `{expected}` in Code mode"
        );
    }

    let project = runtime
        .create_project("CodeRepo", Some(&workspace.display().to_string()))
        .expect("create project");
    let git_status = runtime
        .workspace_git_status(&project.id)
        .expect("workspace_git_status");
    assert!(git_status.is_git_repo);
    assert_eq!(git_status.unstaged, vec!["src/lib.rs"]);
    assert_eq!(git_status.untracked, vec!["notes.md"]);

    let git_diff = runtime
        .workspace_git_diff(&project.id)
        .expect("workspace_git_diff");
    assert!(git_diff.is_git_repo);
    assert_eq!(git_diff.files.len(), 1);
    assert_eq!(git_diff.files[0].path, "src/lib.rs");

    let conversation = runtime
        .create_conversation(Some(&project.id), "Inspect repo status & symbols")
        .expect("create task");
    let result = runtime
        .run_conversation_prompt(&conversation.id, "Check git status and index compute_delta")
        .expect("run task prompt");
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert!(result.events.iter().any(|env| {
        matches!(
            &env.event,
            AgentEvent::ContextInjected { provenance, text, .. }
                if provenance.provider_id == "lilia.context.coding" && text.contains("notes.md")
        )
    }));

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 2);
    let second_text = requests[1].to_string();
    assert!(
        second_text.contains("notes.md"),
        "coding.git_status output should reach second model step"
    );
    assert!(
        second_text.contains("compute_delta"),
        "coding.code_index output should reach second model step"
    );
}

#[test]
fn m3_terminal_exec_requires_approval_even_in_full_mode_and_strips_secret_env() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(workspace.join("AGENTS.md"), "# Rules\n").expect("AGENTS.md");

    let (program, args) = if cfg!(windows) {
        ("cmd", vec!["/C", "set"])
    } else {
        ("env", Vec::new())
    };
    let tool_args = json!({
        "program": program,
        "args": args,
    })
    .to_string();

    let (endpoint, server) = spawn_scripted_openai_server(vec![
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-term-1",
                        "type": "function",
                        "function": {
                            "name": "terminal.exec",
                            "arguments": tool_args
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
        }),
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Terminal command finished."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 6, "total_tokens": 36}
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

    let session = runtime
        .engine()
        .create_session("lilia.profile.standard", Some("Terminal Full Gate".into()))
        .expect("create session");

    let mut req = AgentRunRequest::new(
        "lilia.profile.standard",
        vec![AgentMessage::user("Inspect sanitized environment")],
    );
    req.session_id = Some(session.session_id.clone());
    req.turn_id = Some("turn-term-1".into());
    req.permission_mode = AgentPermissionMode::Full;

    // Even under AgentPermissionMode::Full, terminal.exec MUST pause for explicit approval.
    let waiting = runtime.engine().run_turn(req).expect("run turn");
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    assert_eq!(waiting.pending_approvals.len(), 1);
    let approval = &waiting.pending_approvals[0];
    assert_eq!(approval.tool, "terminal.exec");
    assert_eq!(approval.side_effect, ToolSideEffect::ExternalWrite);

    let completed = runtime
        .engine()
        .resolve_approval(
            &session.session_id,
            &approval.turn_id,
            vec![PermissionDecision {
                session_id: approval.session_id.clone(),
                turn_id: approval.turn_id.clone(),
                action_id: approval.action_id.clone(),
                version: approval.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .expect("resolve terminal approval");
    assert_eq!(completed.status, AgentRunStatus::Completed);

    // Verify secret filtering invariants both synthetically and in live environment.
    let filtered = filter_environment([
        ("PATH", "/usr/bin"),
        ("OPENAI_API_KEY", "sk-secret"),
        ("DEEPSEEK_API_KEY", "ds-secret"),
        ("ANTHROPIC_API_KEY", "ant-secret"),
        ("MY_SECRET_TOKEN", "tok-secret"),
        ("DB_PASSWORD", "pw-secret"),
    ]);
    assert_eq!(filtered.get("PATH").map(String::as_str), Some("/usr/bin"));
    assert_eq!(filtered.len(), 1);
    assert!(filtered_environment().keys().all(|k| !is_secret_env_key(k)));

    let requests = server.join().expect("server thread");
    assert_eq!(requests.len(), 2);
    let tool_msg = requests[1]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("tool output message");
    let tool_content = tool_msg["content"].as_str().expect("tool content str");
    let parsed_out: Value = serde_json::from_str(tool_content).expect("tool output json");
    assert_eq!(parsed_out["exit_code"], 0);
    let stdout = parsed_out["stdout"].as_str().unwrap_or_default();
    for line in stdout.lines() {
        if let Some((key, _)) = line.split_once('=') {
            assert!(
                !is_secret_env_key(key),
                "child process environment leaked secret-like variable `{key}`"
            );
        }
    }
}

#[test]
fn m3_subagent_delegation_policy_intersection_and_event_projection() {
    let parent_budget = DelegationBudget {
        max_context_tokens: Some(32_000),
        max_total_tokens: Some(50_000),
        max_cost_microunits: Some(5_000),
        deadline_unix_ms: Some(1_000_000),
        max_child_steps: Some(10),
    };
    let child_budget = DelegationBudget {
        max_context_tokens: Some(64_000),
        max_total_tokens: Some(12_000),
        max_cost_microunits: None,
        deadline_unix_ms: Some(2_000_000),
        max_child_steps: Some(4),
    };
    let parent_scope = DelegationScope {
        allowed_tools: vec![
            "workspace.read_file".into(),
            "coding.git_status".into(),
            "coding.code_index".into(),
        ],
        allowed_permissions: vec!["read".into()],
        inherit_conversation: true,
        inherit_knowledge: false,
    };
    let requested_scope = DelegationScope {
        allowed_tools: vec!["coding.code_index".into(), "terminal.exec".into()],
        allowed_permissions: vec!["read".into(), "process".into()],
        inherit_conversation: true,
        inherit_knowledge: true,
    };
    let (eff_budget, eff_scope) = intersect_delegation_policy(
        &parent_budget,
        &child_budget,
        &parent_scope,
        &requested_scope,
    );
    assert_eq!(eff_budget.max_context_tokens, Some(32_000));
    assert_eq!(eff_budget.max_total_tokens, Some(12_000));
    assert_eq!(eff_budget.max_cost_microunits, Some(5_000));
    assert_eq!(eff_budget.deadline_unix_ms, Some(1_000_000));
    assert_eq!(eff_budget.max_child_steps, Some(4));
    assert_eq!(eff_scope.allowed_tools, vec!["coding.code_index"]);
    assert_eq!(eff_scope.allowed_permissions, vec!["read"]);
    assert!(eff_scope.inherit_conversation);
    assert!(!eff_scope.inherit_knowledge);

    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = LiliaHarnessRuntime::open_in_dir(temp.path(), LiliaMode::Code).expect("open");
    let conversation = runtime
        .create_conversation(None, "Subagent projection task")
        .expect("create task");
    let session = runtime
        .ensure_conversation_session(&conversation.id)
        .expect("ensure session");

    let mut ev1 = AgentEventEnvelope {
        session_id: session.session_id.clone(),
        sequence: session.next_event_sequence + 1,
        meta: AgentEventMeta::new("evt-sub-1", "subagent started").with_turn("turn-sub-1"),
        event: AgentEvent::SubAgentStatus {
            turn_id: "turn-sub-1".into(),
            status: SubAgentStatusUpdate {
                child_run_id: "sub-reviewer".into(),
                status: SubAgentRunStatus::Running,
                summary: "Reviewing diff".into(),
                details: None,
            },
        },
    };
    ev1.meta.parent_event_id = Some("evt-parent-turn".into());

    let ev2 = AgentEventEnvelope {
        session_id: session.session_id.clone(),
        sequence: session.next_event_sequence + 2,
        meta: AgentEventMeta::new("evt-sub-2", "subagent finished").with_turn("turn-sub-1"),
        event: AgentEvent::SubAgentStatus {
            turn_id: "turn-sub-1".into(),
            status: SubAgentStatusUpdate {
                child_run_id: "sub-reviewer".into(),
                status: SubAgentRunStatus::Completed,
                summary: "Found 0 regressions".into(),
                details: None,
            },
        },
    };

    runtime
        .engine()
        .session_store()
        .append(AgentSessionAppendRequest {
            session_id: session.session_id.clone(),
            messages: Vec::new(),
            events: vec![ev1, ev2],
            advance_turn: false,
        })
        .expect("append subagent events");

    let nodes = runtime
        .conversation_subagents(&conversation.id)
        .expect("task_subagents");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].subagent_id, "sub-reviewer");
    assert_eq!(nodes[0].parent_event_id.as_deref(), Some("evt-parent-turn"));
    assert_eq!(nodes[0].status, SubAgentRunStatus::Completed);
    assert_eq!(nodes[0].summary, "Found 0 regressions");
    assert_eq!(nodes[0].event_count, 2);
}

#[test]
fn m3_providers_json_persistence_and_domain_summary_over_product_db() {
    support::use_in_memory_credentials();
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = LiliaHarnessRuntime::open_in_dir(temp.path(), LiliaMode::Standard).expect("open");

    assert_eq!(
        runtime.domain_summary().expect("empty summary"),
        DomainSummary::default()
    );
    assert!(
        runtime
            .list_provider_profiles()
            .expect("empty providers")
            .is_empty()
    );

    let first = LiliaProviderProfile {
        id: "openai-default".into(),
        label: "OpenAI Compatible".into(),
        protocol_family: "openai.chat-completions".into(),
        endpoint: "https://api.deepseek.com/v1".into(),
        model: "deepseek-chat".into(),
        credential_key: "provider.openai-default".into(),
        is_default: true,
        ..Default::default()
    };
    let saved = runtime
        .save_provider_profile(first.clone())
        .expect("save first profile");
    assert_eq!(saved, vec![first]);

    let second = LiliaProviderProfile {
        id: "anthropic-alt".into(),
        label: "Anthropic".into(),
        protocol_family: "anthropic.messages".into(),
        endpoint: "https://api.anthropic.com".into(),
        model: "claude-sonnet-4-20250514".into(),
        credential_key: "provider.anthropic-alt".into(),
        is_default: true,
        ..Default::default()
    };
    let saved = runtime
        .save_provider_profile(second)
        .expect("save second profile");
    assert_eq!(saved.len(), 2);
    assert!(!saved[0].is_default);
    assert!(saved[1].is_default);

    let providers_json =
        std::fs::read_to_string(temp.path().join("providers.json")).expect("providers.json exists");
    assert!(!providers_json.contains("api_key"));
    assert!(!providers_json.contains("sk-"));
    assert_eq!(
        runtime.list_provider_profiles().expect("list providers"),
        saved
    );

    // Populate real product.db entities and verify domain_summary().
    use lilia_storage::ProductRepository as _;
    let insert = |entity: ProductEntity| {
        // Nothing in the program creates these yet.
        runtime
            .product_store()
            .db()
            .lock()
            .execute(
                "INSERT INTO product_entities(kind, id, payload_json, revision)
                 VALUES (?1, ?2, ?3, 1)",
                rusqlite::params![
                    entity.kind().as_str(),
                    entity.id(),
                    serde_json::to_string(&entity).unwrap()
                ],
            )
            .unwrap();
    };
    let project = runtime.create_project("DomainProj", None).expect("project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "DomainTask")
        .expect("task");

    let milestone = ProductMilestone::new(
        MilestoneId::new("ms-m3").unwrap(),
        project.id.clone(),
        "M3 Tools",
    )
    .unwrap();
    insert(ProductEntity::Milestone(milestone));

    let mut workflow = ProductWorkflow::new(WorkflowId::new("wf-m3").unwrap(), "Verify").unwrap();
    workflow.publish();
    runtime
        .product_store()
        .create_workflow(workflow)
        .expect("create workflow");

    let asset = ProjectAsset {
        id: ProjectAssetId::new("asset-arch").unwrap(),
        project_id: project.id,
        usage: AssetUsage::Always,
        sort_order: 0,
        current: AssetVersion {
            number: 1,
            content: AssetContent::DesignPrinciple(DesignPrinciple {
                title: "V2 Harness".into(),
                text: "One way in".into(),
                ..Default::default()
            }),
            author: Actor::User,
            created_at: 1,
            restored_from: None,
        },
        revision: ProductRevision::INITIAL,
    };
    runtime
        .product_store()
        .transact(|tx| tx.insert_asset(&asset))
        .unwrap();

    let mut memory = ProductArtifact::new(
        ArtifactId::new("art-mem-1").unwrap(),
        conversation.id,
        AgentSessionRef::new("sess-mem-1").unwrap(),
        "memory:m3-rule",
        "text/plain",
    )
    .unwrap();
    memory.provenance = Some("memory.rule".into());
    insert(ProductEntity::Artifact(memory));

    let summary = runtime.domain_summary().expect("domain_summary");
    assert_eq!(summary.milestone_count, 1);
    assert_eq!(summary.workflow_count, 1);
    assert_eq!(summary.asset_count, 1);
    assert_eq!(summary.memory_count, 1);
    assert_eq!(summary.milestones[0].title, "M3 Tools");
    assert_eq!(summary.workflows[0].title, "Verify");
    assert_eq!(summary.memories[0].title, "memory:m3-rule");
}
