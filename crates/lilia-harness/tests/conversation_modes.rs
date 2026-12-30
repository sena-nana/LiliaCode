//! What is chosen for one conversation changes no other.

mod support;

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRunStatus, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaHomeEditor, LiliaMode,
    LiliaPermissionMode, PermissionDecisionKind, ReasoningEffort, RemoteCommandHandler,
};
use serde_json::json;
use support::{Reply, ScriptedAdapter, text, tool_call};

fn open(home: &std::path::Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    let options = LiliaHarnessOptions {
        workspace_root: Some(home.join("workspace")),
        providers: vec![adapter.config("scripted", "scripted-model")],
        default_provider_id: Some("scripted".into()),
        ..Default::default()
    };
    LiliaHarnessRuntime::open_with_options(support::writer(home), LiliaMode::Code, options).unwrap()
}

fn write(path: &str) -> Reply {
    let input = json!({ "path": path, "content": "made" });
    tool_call(path, "workspace.write_file", input)
}

#[test]
fn a_mode_chosen_elsewhere_reaches_no_conversation_there_is() {
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    for chosen_before in [None, Some(Ask), Some(ReadOnly)] {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("workspace")).unwrap();
        let editor = LiliaHomeEditor::open(&support::writer(home.path())).unwrap();
        let from_command_line = editor.create_conversation(None, "cli").unwrap().id;
        drop(editor);
        let runtime = open(home.path(), &ScriptedAdapter::with_script(|_| text("done")));
        if let Some(mode) = chosen_before {
            runtime.set_global_lilia_permission_mode(mode).unwrap();
        }
        let shown = chosen_before.unwrap_or(Ask);

        let created = runtime.create_conversation(None, "created").unwrap().id;
        let forked = runtime.fork_conversation(&created, None).unwrap().id;
        let asked = json!({ "type": "project.create_task", "title": "phone" });
        let made = runtime.remote_handler().handle("phone", asked).unwrap();
        let from_phone = made["task"]["id"].as_str().unwrap();
        let from_phone = ConversationId::new(from_phone).unwrap();
        let conversations = [created, forked, from_phone];

        runtime.set_global_lilia_permission_mode(Bypass).unwrap();
        runtime
            .set_default_reasoning_effort(ReasoningEffort::High)
            .unwrap();
        let later = runtime.create_conversation(None, "later").unwrap().id;
        // That one was there before anything was chosen.
        let mode = runtime.conversation_lilia_permission_mode(&from_command_line);
        assert_eq!(mode, Ask);
        for conversation in &conversations {
            let mode = runtime.conversation_lilia_permission_mode(conversation);
            assert_eq!(mode, shown);
            let effort = runtime.conversation_reasoning_effort(conversation);
            assert_eq!(effort, ReasoningEffort::Auto);
        }
        let fork = runtime.fork_conversation(&conversations[0], None).unwrap();
        let mode = runtime.conversation_lilia_permission_mode(&fork.id);
        assert_eq!(mode, shown);
        let effort = runtime.conversation_reasoning_effort(&fork.id);
        assert_eq!(effort, ReasoningEffort::Auto);

        runtime.set_global_lilia_permission_mode(Ask).unwrap();
        let mode = runtime.conversation_lilia_permission_mode(&later);
        assert_eq!(mode, Bypass);
    }
}

#[test]
fn a_conversation_whose_mode_cannot_be_kept_is_not_made() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("workspace")).unwrap();
    let runtime = open(home.path(), &ScriptedAdapter::with_script(|_| text("done")));
    runtime
        .set_global_lilia_permission_mode(LiliaPermissionMode::Ask)
        .unwrap();
    let source = runtime.create_conversation(None, "source").unwrap().id;
    let before = runtime.list_conversations().unwrap();
    let file = home.path().join("agent/permission_modes.json");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(runtime.create_conversation(None, "new").is_err());
    assert!(runtime.fork_conversation(&source, None).is_err());
    assert_eq!(runtime.list_conversations().unwrap(), before);
}

#[test]
fn a_turn_at_work_keeps_its_mode_when_another_conversation_changes_its_own() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let (asked, is_asked) = channel();
    let (go_on, may_go_on) = channel::<()>();
    let mut step = 0;
    let adapter = ScriptedAdapter::with_script(move |_| {
        step += 1;
        match step {
            1 => {
                asked.send(()).unwrap();
                may_go_on.recv_timeout(Duration::from_secs(60)).unwrap();
                write("first.txt")
            }
            2 => write("second.txt"),
            _ => text("done"),
        }
    });
    let runtime = open(home.path(), &adapter);
    let [one, other] = ["one", "other"].map(|title| {
        let made = runtime.create_conversation(None, title);
        made.unwrap().id
    });
    let raise = |mode| {
        // As the window does it.
        runtime.set_global_lilia_permission_mode(mode).unwrap();
        let set = runtime.set_conversation_lilia_permission_mode(&other, mode);
        set.unwrap();
    };
    let result = std::thread::scope(|scope| {
        let turn = scope.spawn(|| runtime.run_conversation_prompt(&one, "go"));
        is_asked.recv_timeout(Duration::from_secs(60)).unwrap();
        raise(LiliaPermissionMode::Bypass);
        go_on.send(()).unwrap();
        turn.join().unwrap().unwrap()
    });
    assert_eq!(result.status, AgentRunStatus::WaitingApproval);
    assert!(!workspace.join("first.txt").exists());

    raise(LiliaPermissionMode::AutoEdit);
    let pending = runtime.conversation_pending_approvals(&one).unwrap();
    let turn = pending[0].request.turn_id.clone();
    let approved = vec![pending[0].decision(PermissionDecisionKind::Approved)];
    runtime
        .submit_conversation_approval(&one, &turn, approved)
        .unwrap();
    assert!(workspace.join("first.txt").exists());
    assert!(!workspace.join("second.txt").exists());
    let pending = runtime.conversation_pending_approvals(&one).unwrap();
    assert_eq!(pending.len(), 1);
}
