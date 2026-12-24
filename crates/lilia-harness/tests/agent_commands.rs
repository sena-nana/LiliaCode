#![cfg(unix)]

mod support;

use std::path::Path;
use std::sync::Arc;

use lilia_harness::{
    AgentRunStatus, CommandIsolationPrefs, HookConfigStore, HookDecisionKind, HookEngine,
    HookEvent, HookRule, HookScope, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, isolation_support,
};
use serde_json::json;
use support::{ScriptedAdapter, text, tool_call};

fn open(home: &Path, workspace: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.to_path_buf()),
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open harness")
}

#[test]
fn bypass_mode_still_asks_before_starting_a_destructive_process() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("keep.txt"), "x").unwrap();
    let adapter = ScriptedAdapter::new(vec![
        tool_call(
            "start",
            "terminal.start",
            json!({ "program": "rm", "args": ["-rf", "keep.txt"] }),
        ),
        text("done"),
    ]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "bypass").unwrap();
    runtime
        .set_conversation_lilia_permission_mode(&conversation.id, LiliaPermissionMode::Bypass)
        .unwrap();

    let result = runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();

    assert_eq!(result.status, AgentRunStatus::WaitingApproval);
    assert!(workspace.path().join("keep.txt").exists());
}

#[test]
fn started_process_belongs_to_the_conversation_and_ends_with_it() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![
        tool_call(
            "start",
            "terminal.start",
            json!({ "program": "sleep", "args": ["60"], "wait_ms": 0 }),
        ),
        text("done"),
    ]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "server").unwrap();
    let waiting = runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    let request = runtime
        .conversation_pending_approvals(&conversation.id)
        .unwrap()
        .remove(0);
    runtime
        .submit_conversation_approval(
            &conversation.id,
            &request.request.turn_id,
            vec![lilia_harness::PermissionDecision {
                session_id: request.request.session_id.clone(),
                turn_id: request.request.turn_id.clone(),
                action_id: request.request.action_id.clone(),
                version: request.request.version,
                decision: lilia_harness::PermissionDecisionKind::Approved,
            }],
        )
        .unwrap();

    let processes = runtime.agent_processes().list_all();
    assert_eq!(processes.len(), 1);
    assert!(processes[0].running);
    assert_eq!(
        processes[0].session_id.as_deref(),
        Some(conversation.id.as_str())
    );

    runtime.delete_conversation(&conversation.id).unwrap();
    assert!(runtime.agent_processes().list_all().is_empty());
}

#[test]
fn hooks_for_terminal_exec_also_guard_started_processes() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    runtime
        .window_settings()
        .upsert_hook(
            HookScope::Global,
            HookRule {
                id: "no-commands".into(),
                event: HookEvent::PreToolUse,
                matcher: Some("terminal.exec".into()),
                command: "sh".into(),
                args: vec!["-c".into(), "exit 2".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let hooks = HookConfigStore::new(home.path(), Some(workspace.path().to_path_buf()));
    let engine = HookEngine::from_store(&hooks, None).unwrap();

    for (tool, expected) in [
        ("terminal.start", HookDecisionKind::Deny),
        ("terminal.write", HookDecisionKind::Deny),
        ("terminal.read", HookDecisionKind::Allow),
    ] {
        let outcome = engine
            .run_pre_tool_use(None, None, tool, json!({}))
            .unwrap();
        assert_eq!(outcome.decision, expected, "{tool}");
    }
}

#[test]
fn command_isolation_choice_survives_a_restart_and_binds_agent_commands() {
    if !isolation_support().is_available() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::Builder::new()
        .prefix("outside")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let target = outside.path().join("escaped.txt");
    let command = format!("echo in > inside.txt; echo out > {}", target.display());
    let adapter = ScriptedAdapter::new(vec![
        tool_call(
            "exec",
            "terminal.exec",
            json!({ "program": "sh", "args": ["-c", command] }),
        ),
        text("done"),
    ]);
    open(home.path(), workspace.path(), &adapter)
        .set_command_isolation(CommandIsolationPrefs {
            enabled: true,
            ..Default::default()
        })
        .unwrap();

    let runtime = open(home.path(), workspace.path(), &adapter);
    assert!(runtime.command_isolation().enabled);
    let conversation = runtime.create_conversation(None, "isolated").unwrap();
    runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();
    let request = runtime
        .conversation_pending_approvals(&conversation.id)
        .unwrap()
        .remove(0);
    runtime
        .submit_conversation_approval(
            &conversation.id,
            &request.request.turn_id,
            vec![lilia_harness::PermissionDecision {
                session_id: request.request.session_id.clone(),
                turn_id: request.request.turn_id.clone(),
                action_id: request.request.action_id.clone(),
                version: request.request.version,
                decision: lilia_harness::PermissionDecisionKind::Approved,
            }],
        )
        .unwrap();

    assert!(workspace.path().join("inside.txt").exists());
    assert!(!target.exists());
}
