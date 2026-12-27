mod support;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_contracts::SubagentEndCause;
use lilia_harness::{
    AgentRunStatus, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode,
    PermissionDecisionKind, PermissionRule, PermissionRuleAction, SubagentApprovalQueue,
    TodoStatus,
};
use mutsuki_agent_contracts::{
    AgentEvent, AgentRole, ModelGenerateRequest, ProtocolError, ProtocolErrorClass,
    SubAgentRunStatus,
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

#[test]
fn a_subagent_does_not_write_a_file_the_user_edited_while_the_approval_waited() {
    for (label, is_saved) in [("unsaved", false), ("saved", true)] {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let file = workspace.path().canonicalize().unwrap().join("a.txt");
        std::fs::write(&file, "old").unwrap();
        let mut child_steps = 0;
        let mut parent_steps = 0;
        let adapter = ScriptedAdapter::with_script(move |request| {
            if is_child(request) {
                child_steps += 1;
                return if child_steps == 1 {
                    let input = json!({ "path": "a.txt", "content": "agent" });
                    tool_call("write", "workspace.write_file", input)
                } else {
                    text("child finished")
                };
            }
            parent_steps += 1;
            if parent_steps == 1 {
                let input = json!({ "prompt": "write", "role": "implementer" });
                tool_call("spawn", "subagent.spawn", input)
            } else {
                text("done")
            }
        });
        let runtime = open(home.path(), workspace.path(), &adapter);
        let queue = Arc::new(SubagentApprovalQueue::default());
        runtime.set_subagent_approval_broker(Some(queue.clone()));
        let conversation = runtime.create_conversation(None, "delegate").unwrap();
        std::thread::scope(|scope| {
            let turn = scope.spawn(|| {
                runtime
                    .run_conversation_prompt(&conversation.id, "go")
                    .unwrap();
            });
            let approval = (0..300)
                .find_map(|_| {
                    std::thread::sleep(Duration::from_millis(50));
                    queue.pending().into_iter().next()
                })
                .expect("the subagent asks");
            if is_saved {
                std::fs::write(&file, "user").unwrap();
            } else {
                runtime.set_unsaved_files([file.clone()].into());
            }
            queue.decide(approval.id, PermissionDecisionKind::Approved);
            turn.join().unwrap();
        });
        let content = std::fs::read_to_string(&file).unwrap();
        assert_eq!(content, if is_saved { "agent" } else { "old" }, "{label}");

        let checkpoints = runtime
            .list_conversation_checkpoints(&conversation.id)
            .unwrap();
        assert_eq!(checkpoints.is_empty(), !is_saved, "{label}");
        if is_saved {
            // Undoing keeps what the user saved during the wait.
            runtime
                .restore_conversation_checkpoint(&conversation.id, &checkpoints[0].turn_id)
                .unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "user");
        }
    }
}

#[test]
fn undoing_a_turn_covers_what_its_background_subagent_writes_after_the_turn_ended() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let file = workspace.path().join("a.txt");
    std::fs::write(&file, "old").unwrap();
    let mut child_steps = 0;
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            child_steps += 1;
            return if child_steps == 1 {
                let input = json!({ "path": "a.txt", "content": "agent" });
                tool_call("write", "workspace.write_file", input)
            } else {
                text("child finished")
            };
        }
        parent_steps += 1;
        if parent_steps == 1 {
            let input = json!({ "prompt": "write", "role": "implementer", "background": true });
            tool_call("spawn", "subagent.spawn", input)
        } else {
            text("done")
        }
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let queue = Arc::new(SubagentApprovalQueue::default());
    runtime.set_subagent_approval_broker(Some(queue.clone()));
    let conversation = runtime.create_conversation(None, "delegate").unwrap();
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| {
            runtime
                .run_conversation_prompt(&conversation.id, "go")
                .unwrap();
        });
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            assert!(
                (0..300).any(|_| {
                    std::thread::sleep(Duration::from_millis(50));
                    done()
                }),
                "{what}"
            );
        };
        wait_for("the subagent asks", &|| !queue.pending().is_empty());
        wait_for("the parent's run ends", &|| {
            runtime
                .conversation_messages(&conversation.id)
                .unwrap()
                .iter()
                .any(|message| message.content == "done")
        });
        std::thread::sleep(Duration::from_millis(500));
        queue.decide(queue.pending()[0].id, PermissionDecisionKind::Approved);
        turn.join().unwrap();
    });
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "agent");
    let checkpoints = runtime
        .list_conversation_checkpoints(&conversation.id)
        .unwrap();
    assert_eq!(checkpoints.len(), 1);
    runtime
        .restore_conversation_checkpoint(&conversation.id, &checkpoints[0].turn_id)
        .unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
}

#[test]
fn a_write_that_ends_after_its_subagent_was_stopped_can_be_undone() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let file = workspace.path().join("a.txt");
    // Large enough for the subagent to be stopped in the middle of the write.
    let old = format!("old{}", "x".repeat(4_000_000));
    std::fs::write(&file, &old).unwrap();
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            let input = json!({ "path": "a.txt", "old_text": "old", "new_text": "newer" });
            return tool_call("edit", "workspace.edit_file", input);
        }
        parent_steps += 1;
        if parent_steps == 1 {
            let input = json!({ "prompt": "edit", "role": "implementer" });
            tool_call("spawn", "subagent.spawn", input)
        } else {
            text("done")
        }
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "delegate").unwrap();
    runtime
        .set_conversation_lilia_permission_mode(&conversation.id, LiliaPermissionMode::Bypass)
        .unwrap();
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| runtime.run_conversation_prompt(&conversation.id, "go"));
        let begun = Instant::now();
        // The new content goes to a file beside the old one first.
        while std::fs::read_dir(workspace.path()).unwrap().count() == 1
            && std::fs::metadata(&file).unwrap().len() == old.len() as u64
        {
            assert!(begun.elapsed() < Duration::from_secs(20));
        }
        runtime.interrupt_conversation(&conversation.id).unwrap();
        assert!(turn.join().unwrap().is_err());
    });
    // The turn does not wait for the write.
    let checkpoints = (0..100)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            let found = runtime
                .list_conversation_checkpoints(&conversation.id)
                .unwrap();
            (!found.is_empty()).then_some(found)
        })
        .expect("the write can be undone");
    assert!(std::fs::read_to_string(&file).unwrap().starts_with("new"));
    runtime
        .restore_conversation_checkpoint(&conversation.id, &checkpoints[0].turn_id)
        .unwrap();
    assert!(std::fs::read_to_string(&file).unwrap() == old);
}

#[test]
fn stopping_one_subagent_leaves_the_others_and_the_turn_alone() {
    // A background subagent is stopped once the run that started it has ended.
    for background in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut parent_steps = 0;
        let adapter = ScriptedAdapter::with_script(move |request| {
            if is_child(request) {
                return if dump(request).contains("write the file") {
                    let input = json!({ "path": "a.txt", "content": "agent" });
                    tool_call("write", "workspace.write_file", input)
                } else {
                    text("OTHER FINDINGS")
                };
            }
            parent_steps += 1;
            if parent_steps == 1 {
                let tasks = json!([{ "prompt": "write the file" }, { "prompt": "look around" }]);
                let input = json!({ "tasks": tasks, "background": background });
                tool_call("spawn", "subagent.spawn", input)
            } else {
                text("first answer")
            }
        });
        let runtime = open(home.path(), workspace.path(), &adapter);
        let queue = Arc::new(SubagentApprovalQueue::default());
        runtime.set_subagent_approval_broker(Some(queue.clone()));
        let conversation = runtime.create_conversation(None, "delegate").unwrap();
        let stopped = std::thread::scope(|scope| {
            let turn = scope.spawn(|| runtime.run_conversation_prompt(&conversation.id, "go"));
            let is_ready = || {
                let answered = runtime
                    .conversation_messages(&conversation.id)
                    .unwrap()
                    .iter()
                    .any(|message| message.content == "first answer");
                let nodes = runtime.conversation_subagents(&conversation.id).unwrap();
                let finished = nodes
                    .iter()
                    .any(|node| node.status == SubAgentRunStatus::Completed);
                !queue.pending().is_empty() && finished && answered == background
            };
            assert!((0..300).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                is_ready()
            }));
            let stopped = runtime
                .conversation_subagents(&conversation.id)
                .unwrap()
                .into_iter()
                .find(|node| node.status == SubAgentRunStatus::Running)
                .unwrap()
                .subagent_id;
            assert!(runtime.abort_subagent(&conversation.id, &stopped).unwrap());
            assert!(!runtime.abort_subagent(&conversation.id, &stopped).unwrap());
            let result = turn.join().unwrap().unwrap();
            assert_eq!(result.status, AgentRunStatus::Completed);
            stopped
        });
        assert!(!workspace.path().join("a.txt").exists());
        let requests = adapter.requests();
        let last_parent = requests.iter().rev().find(|r| !is_child(r)).unwrap();
        assert!(dump(last_parent).contains("OTHER FINDINGS"));

        let statuses: Vec<SubAgentRunStatus> = runtime
            .conversation_events(&conversation.id)
            .unwrap()
            .into_iter()
            .filter_map(|event| match event.event {
                AgentEvent::SubAgentStatus { status, .. } if status.child_run_id == stopped => {
                    Some(status.status)
                }
                _ => None,
            })
            .collect();
        let cancelled = |status: &&SubAgentRunStatus| **status == SubAgentRunStatus::Cancelled;
        assert_eq!(statuses.iter().filter(cancelled).count(), 1);
        assert_eq!(statuses.last(), Some(&SubAgentRunStatus::Cancelled));
    }
}

#[test]
fn a_subagent_that_outlives_the_failed_turn_of_its_parent_is_not_running_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut child_steps = 0;
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            child_steps += 1;
            return if child_steps == 1 {
                let input = json!({ "path": "a.txt", "content": "agent" });
                tool_call("write", "workspace.write_file", input)
            } else {
                text("child finished")
            };
        }
        parent_steps += 1;
        if parent_steps == 1 {
            let input = json!({ "prompt": "write", "role": "implementer", "background": true });
            tool_call("spawn", "subagent.spawn", input)
        } else {
            Err(ProtocolError {
                code: "agent.adapter.http_status".into(),
                class: ProtocolErrorClass::NonRetryable,
                message: "refused".into(),
                retry_after_ms: None,
            })
        }
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let queue = Arc::new(SubagentApprovalQueue::default());
    runtime.set_subagent_approval_broker(Some(queue.clone()));
    let conversation = runtime.create_conversation(None, "delegate").unwrap();
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        assert!(
            (0..300).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                done()
            }),
            "{what}"
        );
    };
    let status = |runtime: &LiliaHarnessRuntime| {
        let nodes = runtime.conversation_subagents(&conversation.id).unwrap();
        nodes[0].status.clone()
    };

    let run = runtime.run_conversation_prompt(&conversation.id, "go");
    assert!(run.is_err() || run.unwrap().status == AgentRunStatus::Failed);
    wait_for("the subagent asks", &|| !queue.pending().is_empty());
    queue.decide(queue.pending()[0].id, PermissionDecisionKind::Approved);
    wait_for("the subagent ends", &|| {
        status(&runtime) == SubAgentRunStatus::Completed
    });
    wait_for("its end is stored", &|| {
        let events = runtime.conversation_events(&conversation.id).unwrap();
        events.iter().any(|event| {
            matches!(&event.event, AgentEvent::SubAgentStatus { status, .. }
                if status.status == SubAgentRunStatus::Completed)
        })
    });
    drop(runtime);

    let runtime = open(home.path(), workspace.path(), &adapter);
    assert_eq!(status(&runtime), SubAgentRunStatus::Completed);
}

#[test]
fn a_subagent_without_its_worktree_has_failed() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    // Without a commit there is nothing to make a worktree of.
    let made = Command::new("git")
        .args(["init", "-q"])
        .current_dir(workspace.path())
        .status();
    assert!(made.unwrap().success());
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |_| {
        parent_steps += 1;
        if parent_steps > 1 {
            return text("ok");
        }
        let input = json!({ "prompt": "look around", "isolate_worktree": true });
        tool_call("spawn", "subagent.spawn", input)
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "delegate").unwrap();

    runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();

    let node = runtime.conversation_subagents(&conversation.id).unwrap();
    assert_eq!(node[0].status, SubAgentRunStatus::Failed);
    assert_eq!(node[0].end_cause, Some(SubagentEndCause::Other));
    assert!(!runtime.has_working_subagent(&conversation.id));
}

#[test]
fn a_fork_shows_how_a_subagent_that_was_at_work_ended() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            std::thread::sleep(Duration::from_millis(50));
            return tool_call("list", "workspace.list_dir", json!({ "path": "." }));
        }
        parent_steps += 1;
        if parent_steps > 1 {
            return Err(ProtocolError {
                code: "agent.adapter.http_status".into(),
                class: ProtocolErrorClass::Authentication,
                message: "http 401 unauthorized".into(),
                retry_after_ms: None,
            });
        }
        let input = json!({ "prompt": "look around", "background": true, "max_steps": 100 });
        tool_call("spawn", "subagent.spawn", input)
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "delegate").unwrap();
    let _ = runtime.run_conversation_prompt(&conversation.id, "go");
    let shown = |runtime: &LiliaHarnessRuntime, id| {
        let node = runtime.conversation_subagents(id).unwrap().remove(0);
        (node.status, node.end_cause)
    };
    // A subagent is queued until its thread takes it up.
    let begun = Instant::now();
    while shown(&runtime, &conversation.id).0 == SubAgentRunStatus::Queued {
        assert!(begun.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(10));
    }
    let fork = runtime.fork_conversation(&conversation.id, None).unwrap();
    assert_eq!(shown(&runtime, &fork.id).0, SubAgentRunStatus::Running);
    let id = runtime.conversation_subagents(&fork.id).unwrap()[0]
        .subagent_id
        .clone();

    assert!(!runtime.abort_subagent(&fork.id, &id).unwrap());
    assert!(runtime.abort_subagent(&conversation.id, &id).unwrap());

    let stopped = (
        SubAgentRunStatus::Cancelled,
        Some(SubagentEndCause::Stopped),
    );
    assert_eq!(shown(&runtime, &fork.id), stopped);
    drop(runtime);
    support::wait_until_released(home.path());
    let runtime = open(home.path(), workspace.path(), &adapter);
    assert_eq!(shown(&runtime, &fork.id), stopped);
}

#[test]
fn stopping_a_turn_starts_no_waiting_command_of_its_subagents() {
    for _ in 0..8 {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut parent_steps = 0;
        let adapter = ScriptedAdapter::with_script(move |request| {
            if is_child(request) {
                let script = "touch ran-$$; sleep 30";
                let input = json!({ "program": "sh", "args": ["-c", script] });
                return tool_call("run", "terminal.exec", input);
            }
            parent_steps += 1;
            match parent_steps {
                1..=6 => {
                    let input =
                        json!({ "prompt": "work", "role": "implementer", "background": true });
                    tool_call("spawn", "subagent.spawn", input)
                }
                _ => text("waiting"),
            }
        });
        let runtime = open(home.path(), workspace.path(), &adapter);
        runtime
            .upsert_permission_rule(PermissionRule {
                id: "allow-sh".into(),
                tool: "terminal.exec".into(),
                command_prefix: Some("sh".into()),
                path_glob: None,
                action: PermissionRuleAction::Allow,
                enabled: true,
            })
            .unwrap();
        let conversation = runtime.create_conversation(None, "delegate").unwrap();
        runtime
            .set_conversation_lilia_permission_mode(&conversation.id, LiliaPermissionMode::Bypass)
            .unwrap();
        let ran = || std::fs::read_dir(workspace.path()).unwrap().count();
        std::thread::scope(|scope| {
            let turn = scope.spawn(|| runtime.run_conversation_prompt(&conversation.id, "go"));
            let begun = Instant::now();
            let children = || adapter.requests().iter().filter(|r| is_child(r)).count();
            while ran() == 0 || children() < 6 {
                assert!(begun.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(100));
            runtime.interrupt_conversation(&conversation.id).unwrap();
            let _ = turn.join().unwrap();
        });
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(ran(), 1);
    }
}
