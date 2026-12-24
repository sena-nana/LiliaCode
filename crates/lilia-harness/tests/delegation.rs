mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use lilia_harness::{
    AgentRunStatus, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, PermissionDecisionKind,
    SubagentApprovalQueue, TodoStatus,
};
use mutsuki_agent_contracts::{AgentRole, ModelGenerateRequest};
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

fn dump(request: &ModelGenerateRequest) -> String {
    serde_json::to_string(&request.request.messages).unwrap()
}

fn is_child(request: &ModelGenerateRequest) -> bool {
    dump(request).contains("child subagent")
}

fn last_user(request: &ModelGenerateRequest) -> String {
    request
        .request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == AgentRole::User)
        .map(|message| message.content.clone())
        .unwrap_or_default()
}

#[test]
fn background_subagent_runs_beside_its_parent_and_reports_before_the_turn_ends() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            return text("CHILD FINDINGS");
        }
        parent_steps += 1;
        match parent_steps {
            1 => tool_call(
                "spawn",
                "subagent.spawn",
                json!({ "prompt": "look around", "background": true }),
            ),
            2 => text("working on something else"),
            _ => text("all done"),
        }
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "delegate").unwrap();

    let result = runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();

    assert_eq!(result.status, AgentRunStatus::Completed);
    let requests = adapter.requests();
    let last_parent = requests.iter().rev().find(|r| !is_child(r)).unwrap();
    assert!(last_user(last_parent).contains("CHILD FINDINGS"));
    assert!(
        result
            .messages
            .iter()
            .any(|message| message.content.contains("all done"))
    );
}

#[test]
fn a_finished_subagent_continues_with_its_earlier_context() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            return if last_user(request).contains("second question") {
                text("SECOND ANSWER")
            } else {
                text("FIRST ANSWER")
            };
        }
        parent_steps += 1;
        match parent_steps {
            1 => tool_call(
                "spawn",
                "subagent.spawn",
                json!({ "prompt": "first question" }),
            ),
            2 => {
                let history = dump(request);
                let start = history.find("sub-1-").expect("subagent id in tool result");
                let id: String = history[start..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
                tool_call(
                    "message",
                    "subagent.send_message",
                    json!({ "subagent_id": id, "message": "second question" }),
                )
            }
            3 => tool_call("wait", "subagent.wait", json!({ "timeout_seconds": 30 })),
            _ => text("done"),
        }
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "delegate").unwrap();

    runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();

    let requests = adapter.requests();
    let follow_up = requests
        .iter()
        .find(|r| is_child(r) && last_user(r).contains("second question"))
        .expect("follow-up reached a child");
    assert!(dump(follow_up).contains("first question"));
    assert!(dump(follow_up).contains("FIRST ANSWER"));
    let parent_after_wait = requests.iter().rev().find(|r| !is_child(r)).unwrap();
    assert!(dump(parent_after_wait).contains("SECOND ANSWER"));
}

fn write_through_subagent(decision: PermissionDecisionKind) -> (bool, String) {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut parent_steps = 0;
    let mut child_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            child_steps += 1;
            return if child_steps == 1 {
                tool_call(
                    "write",
                    "workspace.write_file",
                    json!({ "path": "note.txt", "content": "hello" }),
                )
            } else {
                text("child finished")
            };
        }
        parent_steps += 1;
        if parent_steps == 1 {
            tool_call(
                "spawn",
                "subagent.spawn",
                json!({ "prompt": "write a note", "role": "implementer" }),
            )
        } else {
            text("done")
        }
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let queue = Arc::new(SubagentApprovalQueue::default());
    runtime.set_subagent_approval_broker(Some(queue.clone()));
    let user = std::thread::spawn(move || {
        for _ in 0..300 {
            if let Some(approval) = queue.pending().first() {
                assert!(queue.decide(approval.id, decision));
                assert!(queue.pending().is_empty());
                return approval.request.tool.clone();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        String::new()
    });
    let conversation = runtime.create_conversation(None, "delegate").unwrap();
    runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();
    (
        workspace.path().join("note.txt").exists(),
        user.join().unwrap(),
    )
}

#[test]
fn the_user_decides_whether_a_subagent_may_write() {
    let approved = write_through_subagent(PermissionDecisionKind::Approved);
    assert_eq!(approved, (true, "workspace.write_file".to_owned()));
    let rejected = write_through_subagent(PermissionDecisionKind::Rejected);
    assert_eq!(rejected, (false, "workspace.write_file".to_owned()));
}

#[test]
fn todo_list_survives_a_restart_and_reaches_the_next_turn() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![
        tool_call(
            "todo",
            "todo.write",
            json!({ "todos": [
                { "content": "read the code", "status": "completed" },
                { "content": "fix the bug", "status": "in_progress" }
            ]}),
        ),
        text("ok"),
    ]);
    let conversation_id = {
        let runtime = open(home.path(), workspace.path(), &adapter);
        let conversation = runtime.create_conversation(None, "plan").unwrap();
        runtime
            .run_conversation_prompt(&conversation.id, "go")
            .unwrap();
        conversation.id
    };

    let runtime = open(home.path(), workspace.path(), &adapter);
    let todos = runtime.conversation_todos(&conversation_id);
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[1].status, TodoStatus::InProgress);

    runtime
        .run_conversation_prompt(&conversation_id, "continue")
        .unwrap();
    let request = adapter.requests().pop().unwrap();
    assert!(dump(&request).contains("- [~] fix the bug"));
}

#[test]
fn a_session_grant_for_the_terminal_does_not_let_a_subagent_delete_files() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("keep.txt"), "x").unwrap();
    let run = |program: &str, args: &[&str]| {
        let input = json!({ "program": program, "args": args });
        tool_call(program, "terminal.exec", input)
    };
    let mut child_steps = 0;
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            child_steps += 1;
            return match child_steps {
                1 => run("touch", &["made.txt"]),
                2 => run("rm", &["-rf", "keep.txt"]),
                _ => text("child finished"),
            };
        }
        parent_steps += 1;
        if parent_steps == 1 {
            let input = json!({ "prompt": "clean up", "role": "implementer" });
            tool_call("spawn", "subagent.spawn", input)
        } else {
            text("done")
        }
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let queue = Arc::new(SubagentApprovalQueue::default());
    runtime.set_subagent_approval_broker(Some(queue.clone()));
    let user = std::thread::spawn(move || {
        for _ in 0..300 {
            if let Some(approval) = queue.pending().first() {
                queue.decide(approval.id, PermissionDecisionKind::Rejected);
                return approval.input["program"].clone();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        json!(null)
    });
    let conversation = runtime.create_conversation(None, "delegate").unwrap();
    runtime
        .allow_tool_for_session(&conversation.id, "terminal.exec")
        .unwrap();
    runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();
    assert_eq!(user.join().unwrap(), "rm");
    assert!(workspace.path().join("made.txt").exists());
    assert!(workspace.path().join("keep.txt").exists());
}
