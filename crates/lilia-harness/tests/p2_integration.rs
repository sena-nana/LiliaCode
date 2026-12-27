mod support;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use lilia_harness::{
    LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaProfileSpec, LiliaProviderConfig,
    SubAgentRunStatus, SubagentExecutionMode, SubagentSpawnRequest, SubagentTaskSpec,
    TOOL_GET_PROMPT, TOOL_LIST_PROMPTS, TOOL_LIST_RESOURCES, TOOL_READ_RESOURCE,
    ConversationAccessState, ConversationReadOnlyReason, is_mutating_tool_blocked_in_plan_mode,
};
use mutsuki_agent_adapter_api::{CredentialBroker, CredentialFuture, CredentialValue};
use mutsuki_agent_contracts::{AgentRunStatus, CredentialRef};
use serde_json::{Value, json};

struct TestCredentialBroker;

impl CredentialBroker for TestCredentialBroker {
    fn resolve(&self, _credential: CredentialRef) -> CredentialFuture {
        Box::pin(async { CredentialValue::new("test-p2-key") })
    }
}

fn openai_provider(endpoint: String) -> LiliaProviderConfig {
    LiliaProviderConfig::OpenAi {
        provider_id: "p2-provider".to_owned(),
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

fn git_cmd(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn p2_code_checkpoint_records_first_touch_across_write_and_patch_and_restores_atomically() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    fs::create_dir_all(workspace.path().join("src")).expect("create src");
    fs::write(
        workspace.path().join("src/app.rs"),
        "pub fn ver() -> u32 { 0 }\n",
    )
    .expect("seed app.rs");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let server = thread::spawn(move || {
        // Step 1: write_file mutates src/app.rs (v0 -> v1)
        {
            let (mut s, _) = listener.accept().expect("accept 1");
            let _ = read_http_request(&mut s);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-ckpt-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_w1",
                                "type": "function",
                                "function": {
                                    "name": "workspace.write_file",
                                    "arguments": json!({
                                        "path": "src/app.rs",
                                        "content": "pub fn ver() -> u32 { 1 }\n"
                                    }).to_string()
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 15, "total_tokens": 35 }
                }),
            );
        }
        // Step 2: write_file creates src/created.rs
        {
            let (mut s, _) = listener.accept().expect("accept 2");
            let _ = read_http_request(&mut s);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-ckpt-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_w2",
                                "type": "function",
                                "function": {
                                    "name": "workspace.write_file",
                                    "arguments": json!({
                                        "path": "src/created.rs",
                                        "content": "pub const CREATED: bool = true;\n"
                                    }).to_string()
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 22, "completion_tokens": 15, "total_tokens": 37 }
                }),
            );
        }
        // Step 3: apply_patch mutates src/app.rs a SECOND time in the SAME turn (v1 -> v2)
        {
            let (mut s, _) = listener.accept().expect("accept 3");
            let _ = read_http_request(&mut s);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-ckpt-3",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_p1",
                                "type": "function",
                                "function": {
                                    "name": "coding.apply_patch",
                                    "arguments": json!({
                                        "path": "src/app.rs",
                                        "search": "ver() -> u32 { 1 }",
                                        "replace": "ver() -> u32 { 2 }"
                                    }).to_string()
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 25, "completion_tokens": 15, "total_tokens": 40 }
                }),
            );
        }
        // Step 4: final response
        {
            let (mut s, _) = listener.accept().expect("accept 4");
            let _ = read_http_request(&mut s);
            write_http_json_response(
                &mut s,
                &json!({
                    "id": "chatcmpl-ckpt-4",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "Updated app.rs to v2 and added created.rs." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 30, "completion_tokens": 10, "total_tokens": 40 }
                }),
            );
        }
    });

    let mut runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("p2-provider".into()),
            ..LiliaHarnessOptions::default()
        },
    )
    .expect("open runtime");

    let ws_str = workspace.path().display().to_string();
    let project = runtime
        .create_project("CheckpointProj", Some(&ws_str))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Checkpoint rewind test")
        .expect("create task");
    runtime
        .allow_tool_for_session(&conversation.id, "workspace.write_file")
        .expect("allow write_file");
    runtime
        .allow_tool_for_session(&conversation.id, "coding.apply_patch")
        .expect("allow apply_patch");

    let run = runtime
        .run_conversation_prompt(&conversation.id, "Bump version and create file")
        .expect("run turn");
    assert_eq!(run.status, AgentRunStatus::Completed);
    server.join().expect("mock server");

    // Verify files were mutated twice during turn 1
    assert_eq!(
        fs::read_to_string(workspace.path().join("src/app.rs")).expect("read app.rs"),
        "pub fn ver() -> u32 { 2 }\n"
    );
    assert!(workspace.path().join("src/created.rs").exists());

    // Checkpoints must be queryable via both runtime & turn_executor
    let ckpts = runtime
        .list_conversation_checkpoints(&conversation.id)
        .expect("list checkpoints");
    assert_eq!(ckpts.len(), 1);
    assert_eq!(ckpts[0].files, vec!["src/app.rs", "src/created.rs"]);
    let turn_id = ckpts[0].turn_id.clone();

    // Switching mode (which rebinds session profile) must preserve rewindable checkpoints
    runtime
        .switch_mode(LiliaMode::Standard)
        .expect("switch mode");
    let _ = runtime
        .ensure_conversation_session(&conversation.id)
        .expect("rebind session");
    let executor = runtime.turn_executor();
    let ckpts_after_rebind = executor
        .list_conversation_checkpoints(&conversation.id)
        .expect("list after rebind");
    assert_eq!(ckpts_after_rebind.len(), 1);
    assert_eq!(ckpts_after_rebind[0].turn_id, turn_id);

    // Restore via LiliaTurnExecutor: must rewind src/app.rs to v0 (not v1!) and remove src/created.rs
    let restored = executor
        .restore_conversation_checkpoint(&conversation.id, &turn_id)
        .expect("restore checkpoint");
    assert_eq!(restored.turn_id, turn_id);
    assert_eq!(restored.restored_files, vec!["src/app.rs"]);
    assert_eq!(restored.removed_files, vec!["src/created.rs"]);
    assert_eq!(
        fs::read_to_string(workspace.path().join("src/app.rs")).expect("read restored app.rs"),
        "pub fn ver() -> u32 { 0 }\n"
    );
    assert!(!workspace.path().join("src/created.rs").exists());
}

#[test]
fn p2_parallel_writing_subagents_isolate_in_git_worktrees_without_racing_main_workspace() {
    let home = tempfile::tempdir().expect("temp home");
    let repo = tempfile::tempdir().expect("temp git repo");
    git_cmd(repo.path(), &["init"]);
    git_cmd(repo.path(), &["config", "user.name", "Lilia Test"]);
    git_cmd(repo.path(), &["config", "user.email", "test@lilia.local"]);
    fs::write(repo.path().join("shared.txt"), "base-content\n").expect("write shared.txt");
    git_cmd(repo.path(), &["add", "shared.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "Initial commit"]);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    // Handle 3 parallel children concurrently:
    // - WRITER_A: writes shared.txt = "writer-A\n" and creates a.txt
    // - WRITER_B: writes shared.txt = "writer-B\n" and creates b.txt
    // - READER_C: reads shared.txt without modifying anything (worktree must auto-cleanup!)
    let server = thread::spawn(move || {
        // Total requests: 2 steps per writer (4) + 2 steps for reader (2) = 6 requests
        for _ in 0..6 {
            let (mut s, _) = listener.accept().expect("accept");
            let (_, body) = read_http_request(&mut s);
            let msgs = body["messages"].as_array().expect("messages array");
            let user_prompt = msgs
                .iter()
                .find(|m| m["role"] == "user")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("");
            let has_tool_result = msgs.iter().any(|m| m["role"] == "tool");

            let resp = if user_prompt.contains("WRITER_A") {
                if !has_tool_result {
                    json!({
                        "id": "chatcmpl-wa-1",
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [
                                    {
                                        "id": "call_wa_shared",
                                        "type": "function",
                                        "function": {
                                            "name": "workspace.write_file",
                                            "arguments": json!({
                                                "path": "shared.txt",
                                                "content": "writer-A\n"
                                            }).to_string()
                                        }
                                    },
                                    {
                                        "id": "call_wa_only",
                                        "type": "function",
                                        "function": {
                                            "name": "workspace.write_file",
                                            "arguments": json!({
                                                "path": "only_a.txt",
                                                "content": "hello from A\n"
                                            }).to_string()
                                        }
                                    }
                                ]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20 }
                    })
                } else {
                    json!({
                        "id": "chatcmpl-wa-2",
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "WRITER_A_DONE" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                    })
                }
            } else if user_prompt.contains("WRITER_B") {
                if !has_tool_result {
                    json!({
                        "id": "chatcmpl-wb-1",
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [
                                    {
                                        "id": "call_wb_shared",
                                        "type": "function",
                                        "function": {
                                            "name": "workspace.write_file",
                                            "arguments": json!({
                                                "path": "shared.txt",
                                                "content": "writer-B\n"
                                            }).to_string()
                                        }
                                    },
                                    {
                                        "id": "call_wb_only",
                                        "type": "function",
                                        "function": {
                                            "name": "workspace.write_file",
                                            "arguments": json!({
                                                "path": "only_b.txt",
                                                "content": "hello from B\n"
                                            }).to_string()
                                        }
                                    }
                                ]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20 }
                    })
                } else {
                    json!({
                        "id": "chatcmpl-wb-2",
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "WRITER_B_DONE" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                    })
                }
            } else if !has_tool_result {
                json!({
                    "id": "chatcmpl-rc-1",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_rc_read",
                                "type": "function",
                                "function": {
                                    "name": "workspace.read_file",
                                    "arguments": json!({ "path": "shared.txt" }).to_string()
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20 }
                })
            } else {
                json!({
                    "id": "chatcmpl-rc-2",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "READER_C_DONE" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                })
            };

            write_http_json_response(&mut s, &resp);
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("p2-provider".into()),
            ..LiliaHarnessOptions::default()
        },
    )
    .expect("open runtime");

    let repo_str = repo.path().display().to_string();
    let project = runtime
        .create_project("WorktreeProj", Some(&repo_str))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Parallel worktree subagents")
        .expect("create task");

    let result = runtime
        .spawn_subagent(
            &conversation.id,
            SubagentSpawnRequest {
                mode: SubagentExecutionMode::Parallel,
                prompt: None,
                role: None,
                tasks: vec![
                    SubagentTaskSpec {
                        prompt: "WRITER_A".into(),
                        title: None,
                        role: Some("writer-a".into()),
                        allowed_tools: vec![
                            "workspace.write_file".into(),
                            "workspace.read_file".into(),
                        ],
                        max_steps: Some(3),
                        max_total_tokens: Some(8_000),
                        read_only: false,
                        inherit_conversation: false,
                        isolate_worktree: false,
                    },
                    SubagentTaskSpec {
                        prompt: "WRITER_B".into(),
                        title: None,
                        role: Some("writer-b".into()),
                        allowed_tools: vec![
                            "workspace.write_file".into(),
                            "workspace.read_file".into(),
                        ],
                        max_steps: Some(3),
                        max_total_tokens: Some(8_000),
                        read_only: false,
                        inherit_conversation: false,
                        isolate_worktree: false,
                    },
                    SubagentTaskSpec {
                        prompt: "READER_C".into(),
                        title: None,
                        role: Some("clean-worker".into()),
                        allowed_tools: vec![
                            "workspace.write_file".into(),
                            "workspace.read_file".into(),
                        ],
                        max_steps: Some(3),
                        max_total_tokens: Some(8_000),
                        read_only: false,
                        inherit_conversation: false,
                        isolate_worktree: true,
                    },
                ],
                allowed_tools: Vec::new(),
                max_steps: None,
                max_total_tokens: None,
                read_only: false,
                inherit_conversation: false,
                isolate_worktree: false,
                ..Default::default()
            },
        )
        .expect("parallel worktree spawn");

    server.join().expect("mock server");

    assert_eq!(result.mode, SubagentExecutionMode::Parallel);
    assert_eq!(result.runs.len(), 3);
    assert!(
        result
            .runs
            .iter()
            .all(|run| run.status == SubAgentRunStatus::Completed),
        "all subagents must complete: {:?}",
        result.runs
    );

    // Main workspace must be completely untouched — zero race or clobbering!
    assert_eq!(
        fs::read_to_string(repo.path().join("shared.txt")).expect("read main shared.txt"),
        "base-content\n"
    );
    assert!(!repo.path().join("only_a.txt").exists());
    assert!(!repo.path().join("only_b.txt").exists());

    // Writer A and Writer B each preserved their own isolated worktree with independent changes
    let run_a = result
        .runs
        .iter()
        .find(|r| r.role == "writer-a")
        .expect("writer-a");
    let wt_a = run_a
        .worktree_path
        .as_deref()
        .expect("writer-a worktree preserved");
    assert_eq!(
        fs::read_to_string(Path::new(wt_a).join("shared.txt")).expect("wt_a shared.txt"),
        "writer-A\n"
    );
    assert!(Path::new(wt_a).join("only_a.txt").exists());
    assert!(!Path::new(wt_a).join("only_b.txt").exists());
    assert!(
        run_a
            .worktree_diff_summary
            .as_deref()
            .is_some_and(|s| s.contains("shared.txt") && s.contains("only_a.txt"))
    );

    let run_b = result
        .runs
        .iter()
        .find(|r| r.role == "writer-b")
        .expect("writer-b");
    let wt_b = run_b
        .worktree_path
        .as_deref()
        .expect("writer-b worktree preserved");
    assert_ne!(wt_a, wt_b);
    assert_eq!(
        fs::read_to_string(Path::new(wt_b).join("shared.txt")).expect("wt_b shared.txt"),
        "writer-B\n"
    );
    assert!(Path::new(wt_b).join("only_b.txt").exists());
    assert!(!Path::new(wt_b).join("only_a.txt").exists());

    // Clean worker made no modifications -> worktree must be automatically removed!
    let run_c = result
        .runs
        .iter()
        .find(|r| r.role == "clean-worker")
        .expect("clean-worker");
    assert!(run_c.worktree_path.is_none());
    assert!(run_c.worktree_diff_summary.is_none());
    let cleaned_wt_dir = home.path().join("worktrees").join(&run_c.subagent_id);
    assert!(
        !cleaned_wt_dir.exists(),
        "unmodified worktree must be removed: {}",
        cleaned_wt_dir.display()
    );
}

#[test]
fn p2_aborted_worktree_subagent_cleans_up_isolated_worktree() {
    let home = tempfile::tempdir().expect("temp home");
    let repo = tempfile::tempdir().expect("temp git repo");
    git_cmd(repo.path(), &["init"]);
    git_cmd(repo.path(), &["config", "user.name", "Lilia Test"]);
    git_cmd(repo.path(), &["config", "user.email", "test@lilia.local"]);
    fs::write(repo.path().join("file.txt"), "initial\n").expect("write file.txt");
    git_cmd(repo.path(), &["add", "file.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "Initial"]);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let reached = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let reached_srv = Arc::clone(&reached);
    let release_srv = Arc::clone(&release);

    let server = thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        let _ = read_http_request(&mut s);
        reached_srv.store(true, Ordering::SeqCst);
        for _ in 0..200 {
            if release_srv.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Code,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("p2-provider".into()),
            ..LiliaHarnessOptions::default()
        },
    )
    .expect("open runtime");

    let repo_str = repo.path().display().to_string();
    let project = runtime
        .create_project("AbortWorktreeProj", Some(&repo_str))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Abort worktree test")
        .expect("create task");

    let executor = runtime.turn_executor();
    let conversation_id_bg = conversation.id.clone();
    let handle = thread::spawn(move || {
        executor.spawn_subagent(
            &conversation_id_bg,
            SubagentSpawnRequest {
                mode: SubagentExecutionMode::AgentAsTool,
                prompt: Some("SLOW_ABORT_WORKTREE".into()),
                role: Some("abort-worker".into()),
                isolate_worktree: true,
                ..SubagentSpawnRequest::default()
            },
        )
    });

    for _ in 0..200 {
        if reached.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(reached.load(Ordering::SeqCst), "child reached mock server");

    let nodes = runtime
        .conversation_subagents(&conversation.id)
        .expect("subagents");
    let running = nodes
        .iter()
        .find(|n| {
            matches!(
                n.status,
                SubAgentRunStatus::Queued | SubAgentRunStatus::Running
            )
        })
        .expect("active subagent");
    let sub_id = running.subagent_id.clone();
    assert!(
        home.path().join("worktrees").join(&sub_id).exists(),
        "isolated worktree should exist while running"
    );

    assert!(
        runtime
            .abort_subagent(&conversation.id, &sub_id)
            .expect("abort subagent")
    );
    release.store(true, Ordering::SeqCst);

    let outcome = handle.join().expect("join thread").expect("spawn result");
    let _ = server.join();
    assert_eq!(outcome.runs.len(), 1);
    assert_eq!(outcome.runs[0].status, SubAgentRunStatus::Cancelled);
    assert!(outcome.runs[0].worktree_path.is_none());
    assert!(
        !home.path().join("worktrees").join(&sub_id).exists(),
        "aborted subagent worktree must be cleaned up"
    );
}

#[test]
fn p2_workspace_file_ops_mcp_allowlist_browser_and_remote_hmac() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");

    // 1. MCP list_resources/list_prompts/read_resource/get_prompt, workspace file ops, and runtime Plan Mode gating
    for mode in [LiliaMode::Standard, LiliaMode::Code, LiliaMode::Creator] {
        let spec = LiliaProfileSpec::default_for_mode(mode);
        let compiled = spec
            .compile_agent_profile_with_dynamic_tools(&[], &[])
            .expect("compile profile");
        let mcp_tools: Vec<&str> = compiled
            .plugins
            .iter()
            .flat_map(|p| p.tools.iter().map(String::as_str))
            .filter(|t| t.starts_with("mcp."))
            .collect();
        let mcp_builtins = lilia_plugin_mcp::builtin_tool_descriptors();
        for expected_mcp in [
            TOOL_LIST_RESOURCES,
            TOOL_LIST_PROMPTS,
            TOOL_READ_RESOURCE,
            TOOL_GET_PROMPT,
        ] {
            assert!(
                mcp_tools.contains(&expected_mcp),
                "{mode:?} missing {expected_mcp}: {mcp_tools:?}"
            );
            let desc = mcp_builtins
                .iter()
                .find(|d| d.name == expected_mcp)
                .expect("built-in MCP descriptor");
            assert!(
                !is_mutating_tool_blocked_in_plan_mode(expected_mcp, Some(desc)),
                "read-only MCP resource/prompt tool `{expected_mcp}` must remain allowed in Plan Mode"
            );
        }

        let ws_tools: Vec<&str> = compiled
            .plugins
            .iter()
            .filter(|p| p.plugin_id == "lilia.plugin.workspace")
            .flat_map(|p| p.tools.iter().map(String::as_str))
            .collect();
        let ws_descriptors = lilia_plugin_workspace::tool_descriptors();
        for expected_ws in [
            "workspace.edit_file",
            "workspace.delete_file",
            "workspace.rename_path",
            "workspace.create_dir",
        ] {
            assert!(
                ws_tools.contains(&expected_ws),
                "{mode:?} missing workspace tool `{expected_ws}`: {ws_tools:?}"
            );
            let desc = ws_descriptors
                .iter()
                .find(|d| d.name == expected_ws)
                .expect("workspace descriptor");
            assert!(
                is_mutating_tool_blocked_in_plan_mode(expected_ws, Some(desc)),
                "workspace tool `{expected_ws}` must be blocked at runtime in Plan Mode"
            );
        }
    }
    let creator_compiled = LiliaProfileSpec::default_for_mode(LiliaMode::Creator)
        .compile_agent_profile_with_dynamic_tools(&[], &[])
        .expect("creator profile");
    let creator_tools: Vec<&str> = creator_compiled
        .plugins
        .iter()
        .filter(|p| p.plugin_id == "lilia.plugin.creator")
        .flat_map(|p| p.tools.iter().map(String::as_str))
        .collect();
    for expected_creator in ["creator.unload_plugin", "creator.delete_plugin"] {
        assert!(
            creator_tools.contains(&expected_creator),
            "Creator normal mode missing {expected_creator}: {creator_tools:?}"
        );
    }
    let minimal = LiliaProfileSpec::default_for_mode(LiliaMode::Minimal)
        .compile_agent_profile()
        .expect("minimal profile");
    assert!(
        !minimal
            .plugins
            .iter()
            .flat_map(|p| p.tools.iter())
            .any(|t| {
                matches!(
                    t.as_str(),
                    TOOL_LIST_RESOURCES | TOOL_LIST_PROMPTS | TOOL_READ_RESOURCE | TOOL_GET_PROMPT
                )
            })
    );

    // 2. Workspace create_dir / rename_path / delete_dir on both runtime and turn_executor
    let runtime =
        LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("open runtime");
    let executor = runtime.turn_executor();
    let ws_str = workspace.path().display().to_string();
    let project = runtime
        .create_project("FileOpsProj", Some(&ws_str))
        .expect("create project");

    let created = runtime
        .workspace_create_dir(&project.id, "nested/sub")
        .expect("create_dir");
    assert!(created.is_dir());
    fs::write(workspace.path().join("nested/sub/note.txt"), "hello").expect("write note");

    let renamed = executor
        .workspace_rename_path(&project.id, "nested/sub/note.txt", "nested/sub/renamed.txt")
        .expect("rename_path");
    assert!(renamed.is_file());
    assert!(!workspace.path().join("nested/sub/note.txt").exists());

    // Refuse non-recursive delete of non-empty dir and refuse deleting workspace root `.`
    assert!(
        runtime
            .workspace_delete_dir(&project.id, "nested/sub", false)
            .is_err()
    );
    assert!(
        runtime
            .workspace_delete_dir(&project.id, ".", true)
            .is_err()
    );
    assert!(
        runtime
            .workspace_create_dir(&project.id, "../escape")
            .is_err()
    );

    executor
        .workspace_delete_dir(&project.id, "nested", true)
        .expect("recursive delete_dir");
    assert!(!workspace.path().join("nested").exists());

    // 3. Browser visible window defaults to headless (false) on runtime & executor
    assert!(!runtime.browser_is_visible_window());
    assert!(!executor.browser_is_visible_window());

    // 4. Remote HMAC requirement toggles cleanly and persists across runtime reopen
    assert!(runtime.remote_require_hmac());
    runtime
        .remote_set_require_hmac(false)
        .expect("disable require_hmac");
    assert!(!runtime.remote_require_hmac());
    assert!(!runtime.remote_status().expect("remote status").require_hmac);
    drop((runtime, executor));

    let reopened =
        LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Code).expect("reopen runtime");
    assert!(!reopened.remote_require_hmac());
    reopened
        .remote_set_require_hmac(true)
        .expect("enable require_hmac");
    assert!(reopened.remote_require_hmac());
}

#[test]
fn archived_conversation_blocks_prompt_edit_regenerate_and_compact_but_allows_fork_and_restore() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());

    let server = thread::spawn(move || {
        for idx in 0..3 {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_http_request(&mut stream);
            let resp = json!({
                "id": format!("chatcmpl-arch-{idx}"),
                "object": "chat.completion",
                "model": "gpt-4o-mini",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": format!("reply-{idx}") },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
            });
            let body = serde_json::to_string(&resp).expect("serialize");
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(http.as_bytes()).expect("write response");
        }
    });

    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![openai_provider(endpoint)],
            default_provider_id: Some("p2-provider".into()),
            ..LiliaHarnessOptions::default()
        },
    )
    .expect("open runtime");
    let project = runtime
        .create_project("Archive Guard Proj", Some(workspace.path().to_str().unwrap()))
        .expect("create project");
    let conversation = runtime
        .create_conversation(Some(&project.id), "Guarded Task")
        .expect("create task");

    let first = runtime
        .run_conversation_prompt(&conversation.id, "First active turn")
        .expect("active task prompt succeeds");
    assert_eq!(first.status, AgentRunStatus::Completed);

    runtime
        .product_store()
        .set_conversation_archived(&conversation.id, true)
        .expect("archive task");

    assert!(
        runtime
            .run_conversation_prompt(&conversation.id, "Should be rejected while archived")
            .is_err(),
        "run_task_prompt must reject archived tasks"
    );
    assert!(
        runtime
            .turn_executor()
            .prepare_regenerate_session(&conversation.id, Some(0))
            .is_err(),
        "prepare_regenerate_session must reject archived tasks"
    );
    assert!(
        runtime
            .turn_executor()
            .prepare_edit_session(&conversation.id, 0, "Edited while archived")
            .is_err(),
        "prepare_edit_session must reject archived tasks"
    );
    assert!(
        runtime
            .compact_conversation_session(&conversation.id)
            .is_err(),
        "compact_task_session must reject archived tasks"
    );
    assert!(
        runtime
            .set_conversation_plan_mode(&conversation.id, true)
            .is_err(),
        "set_task_plan_mode must reject archived tasks"
    );
    assert!(
        runtime
            .turn_executor()
            .restore_conversation_checkpoint(&conversation.id, "turn-1")
            .is_err(),
        "restore_task_checkpoint must reject archived tasks"
    );
    assert_eq!(
        runtime
            .conversation_access_state(&conversation.id)
            .expect("access state"),
        ConversationAccessState::ReadOnly(ConversationReadOnlyReason::ConversationArchived)
    );

    let forked = runtime
        .fork_conversation(&conversation.id, None)
        .expect("forking an archived task must still succeed");
    assert!(!forked.archived, "forked task must be active (unarchived)");

    runtime
        .product_store()
        .set_conversation_archived(&conversation.id, false)
        .expect("unarchive task");
    let resumed = runtime
        .run_conversation_prompt(&conversation.id, "Resumed after unarchive")
        .expect("unarchived task prompt must succeed again");
    assert_eq!(resumed.status, AgentRunStatus::Completed);

    let mut archived_project = runtime
        .product_store()
        .get_project(&project.id)
        .expect("get project");
    archived_project.archive = lilia_contracts::ProjectArchiveState::Archived;
    archived_project.revision = archived_project.revision.next();
    runtime
        .product_store()
        .upsert_project(&archived_project)
        .expect("archive project");
    assert_eq!(
        runtime.conversation_access_state(&conversation.id).expect("project archived state"),
        ConversationAccessState::ReadOnly(ConversationReadOnlyReason::ProjectArchived)
    );
    assert!(
        runtime
            .run_conversation_prompt(
                &conversation.id,
                "Should be rejected while parent project archived"
            )
            .is_err(),
        "run_task_prompt must reject tasks under archived project"
    );

    archived_project.archive = lilia_contracts::ProjectArchiveState::Active;
    archived_project.revision = archived_project.revision.next();
    runtime
        .product_store()
        .upsert_project(&archived_project)
        .expect("unarchive project");
    let after_project_restore = runtime
        .run_conversation_prompt(&conversation.id, "Resumed after project unarchive")
        .expect("prompt must succeed after unarchiving project");
    assert_eq!(after_project_restore.status, AgentRunStatus::Completed);

    server.join().expect("mock server");
}
