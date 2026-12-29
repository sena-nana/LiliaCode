mod support;

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};

use lilia_contracts::{ConversationWorkspace, ConversationWorktree, ExpectedRevision};
use lilia_harness::{
    AgentRunStatus, ConversationId, ConversationRunState, HarnessError, LiliaHarnessOptions,
    LiliaHarnessRuntime, LiliaHomeReader, LiliaMode, PermissionDecision, PermissionDecisionKind,
    ProductConversation, SubagentSpawnRequest,
};
use lilia_plugin_remote::RemoteCommandHandler;
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_contracts::{ProtocolError, ProtocolErrorClass};
use serde_json::json;
use support::{FailingLogs, Reply, ScriptedAdapter, text, tool_call};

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

fn refused() -> Reply {
    Err(ProtocolError {
        code: "invalid_request".into(),
        class: ProtocolErrorClass::NonRetryable,
        message: "refused".into(),
        retry_after_ms: None,
    })
}

fn write_file() -> Reply {
    tool_call(
        "write",
        "workspace.write_file",
        json!({ "path": "note.txt", "content": "x" }),
    )
}

fn stored(runtime: &LiliaHarnessRuntime, id: &ConversationId) -> ProductConversation {
    runtime.product_store().get_conversation(id).unwrap()
}

fn state(runtime: &LiliaHarnessRuntime, id: &ConversationId) -> ConversationRunState {
    runtime.run_states().state(id)
}

fn phone_status(runtime: &LiliaHarnessRuntime, id: &ConversationId) -> String {
    let answer = runtime
        .remote_handler()
        .handle(
            "phone",
            json!({ "type": "tasks.get", "taskId": id.as_str() }),
        )
        .unwrap();
    answer["task"]["status"].as_str().unwrap().to_owned()
}

fn start_turn_and_crash(runtime: &LiliaHarnessRuntime, id: &ConversationId) {
    let session = runtime.ensure_conversation_session(id).unwrap();
    let event = serde_json::from_value(json!({
        "session_id": session.session_id,
        "sequence": session.next_event_sequence + 1,
        "event": { "type": "turn_state", "turn_id": "cut", "status": "running" },
    }))
    .unwrap();
    runtime
        .engine()
        .append_session_history(&session.session_id, Vec::new(), vec![event], false)
        .unwrap();
}

#[test]
fn a_finished_turn_reports_its_state_without_raising_the_revision() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("hello")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "Chat").unwrap();
    assert_eq!(phone_status(&runtime, &conversation.id), "draft");

    let states = Arc::clone(runtime.run_states());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (listened, id) = (Arc::clone(&seen), conversation.id.clone());
    let watched = Arc::clone(&states);
    states.set_listener(Some(Arc::new(move || {
        listened.lock().unwrap().push(watched.state(&id));
    })));
    runtime
        .run_conversation_prompt(&conversation.id, "hi")
        .unwrap();
    states.set_listener(None);

    assert_eq!(
        *seen.lock().unwrap(),
        [ConversationRunState::Running, ConversationRunState::Idle]
    );
    assert_eq!(phone_status(&runtime, &conversation.id), "done");
    assert_eq!(
        stored(&runtime, &conversation.id).revision,
        conversation.revision
    );
}

#[test]
fn an_interruption_stays_listed_across_restarts_until_the_user_continues() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("continued")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "Cut off").unwrap();
    start_turn_and_crash(&runtime, &conversation.id);
    drop(runtime);

    for _ in 0..2 {
        let runtime = open(home.path(), workspace.path(), &adapter);
        let listed = runtime.list_interrupted_conversations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, conversation.id);
        assert_eq!(
            state(&runtime, &conversation.id),
            ConversationRunState::Failed
        );
    }

    let runtime = open(home.path(), workspace.path(), &adapter);
    runtime
        .run_conversation_prompt(&conversation.id, "go on")
        .unwrap();
    assert!(runtime.list_interrupted_conversations().unwrap().is_empty());
    drop(runtime);
    let runtime = open(home.path(), workspace.path(), &adapter);
    assert!(runtime.list_interrupted_conversations().unwrap().is_empty());
    assert_eq!(
        state(&runtime, &conversation.id),
        ConversationRunState::Idle
    );
}

#[test]
fn a_pending_approval_survives_a_restart_and_a_late_decision_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![write_file(), text("written")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "Write").unwrap();
    let waiting = runtime
        .run_conversation_prompt(&conversation.id, "write")
        .unwrap();
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    drop(runtime);

    let runtime = open(home.path(), workspace.path(), &adapter);
    assert_eq!(
        state(&runtime, &conversation.id),
        ConversationRunState::WaitingUser
    );
    assert_eq!(phone_status(&runtime, &conversation.id), "waiting");
    assert!(runtime.list_interrupted_conversations().unwrap().is_empty());
    let request = runtime
        .conversation_pending_approvals(&conversation.id)
        .unwrap()
        .remove(0);
    let decide = |version| {
        runtime.submit_conversation_approval(
            &conversation.id,
            &request.request.turn_id,
            vec![PermissionDecision {
                session_id: request.request.session_id.clone(),
                turn_id: request.request.turn_id.clone(),
                action_id: request.request.action_id.clone(),
                version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
    };

    decide(request.request.version).unwrap();
    assert_eq!(
        state(&runtime, &conversation.id),
        ConversationRunState::Idle
    );

    assert!(decide(request.request.version).is_err());
    assert_eq!(
        state(&runtime, &conversation.id),
        ConversationRunState::Idle
    );
}

#[test]
fn a_failed_conversation_can_be_continued_from_the_phone() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![refused(), text("better")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "Fails").unwrap();
    assert!(
        runtime
            .run_conversation_prompt(&conversation.id, "hi")
            .is_err()
    );

    assert_eq!(
        state(&runtime, &conversation.id),
        ConversationRunState::Failed
    );
    assert_eq!(phone_status(&runtime, &conversation.id), "waiting");
    runtime
        .remote_handler()
        .handle(
            "phone",
            json!({ "type": "chat.send", "taskId": conversation.id.as_str(), "content": "again" }),
        )
        .unwrap();
    assert_eq!(phone_status(&runtime, &conversation.id), "done");
}

#[test]
fn the_reader_derives_each_status_from_the_session_log() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![refused(), write_file(), text("fine")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let create = |title| runtime.create_conversation(None, title).unwrap().id;
    let (failed, waiting, idle) = (create("Failed"), create("Waiting"), create("Idle"));
    let _ = runtime.run_conversation_prompt(&failed, "hi");
    runtime.run_conversation_prompt(&waiting, "hi").unwrap();
    runtime.run_conversation_prompt(&idle, "hi").unwrap();
    let unused = create("Unused");

    let reader = LiliaHomeReader::open(LiliaDataPaths::from_home(home.path())).unwrap();
    let conversations = reader.list_conversations().unwrap();
    for (id, status) in [
        (&failed, "waiting"),
        (&waiting, "waiting"),
        (&idle, "done"),
        (&unused, "draft"),
    ] {
        let conversation = conversations
            .iter()
            .find(|conversation| conversation.conversation.id == *id)
            .unwrap();
        assert_eq!(
            conversation.status, status,
            "{}",
            conversation.conversation.title
        );
    }
    assert_eq!(phone_status(&runtime, &unused), "draft");
}

#[test]
fn forking_during_a_turn_leaves_the_fork_at_rest_and_the_source_running() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (asked, on_asked) = mpsc::channel();
    let (answer, on_answer) = mpsc::channel::<()>();
    let adapter = ScriptedAdapter::with_script(move |_| {
        asked.send(()).unwrap();
        on_answer.recv().unwrap();
        text("finished")
    });
    let runtime = open(home.path(), workspace.path(), &adapter);
    let source = runtime.create_conversation(None, "Source").unwrap();

    let fork = std::thread::scope(|scope| {
        let turn = scope.spawn(|| runtime.run_conversation_prompt(&source.id, "hi"));
        on_asked.recv().unwrap();
        let fork = runtime.fork_conversation(&source.id, None).unwrap();
        assert_eq!(state(&runtime, &fork.id), ConversationRunState::Idle);
        assert_eq!(state(&runtime, &source.id), ConversationRunState::Running);
        answer.send(()).unwrap();
        let result = turn.join().unwrap().unwrap();
        assert_eq!(result.status, AgentRunStatus::Completed);
        fork
    });
    assert_eq!(state(&runtime, &source.id), ConversationRunState::Idle);
    let last = runtime
        .conversation_messages(&source.id)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(last.content, "finished");
    drop(runtime);

    let runtime = open(home.path(), workspace.path(), &adapter);
    assert!(runtime.list_interrupted_conversations().unwrap().is_empty());
    assert_eq!(state(&runtime, &fork.id), ConversationRunState::Idle);
}

#[test]
fn a_turn_counts_as_activity_without_conflicting_with_an_edit() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![write_file()]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let renamed = runtime.create_conversation(None, "First").unwrap();
    runtime.rename_conversation(&renamed.id, "Renamed").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let newer = runtime.create_conversation(None, "Newer").unwrap();
    let mut edit = stored(&runtime, &renamed.id);
    assert!(edit.updated_at < newer.updated_at);
    std::thread::sleep(std::time::Duration::from_millis(5));

    let result = runtime
        .run_conversation_prompt(&renamed.id, "write")
        .unwrap();
    assert_eq!(result.status, AgentRunStatus::WaitingApproval);

    assert!(stored(&runtime, &renamed.id).updated_at > newer.updated_at);
    let expected = ExpectedRevision::new(edit.revision.get()).unwrap();
    edit.title = "Edited meanwhile".into();
    runtime
        .product_store()
        .update_conversation(edit, expected)
        .unwrap();
}

#[test]
fn preparing_a_new_reply_drops_the_request_of_the_old_one() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("hello"), write_file()]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let conversation = runtime.create_conversation(None, "Write").unwrap();
    runtime
        .run_conversation_prompt(&conversation.id, "hi")
        .unwrap();
    runtime
        .run_conversation_prompt(&conversation.id, "write")
        .unwrap();
    assert_eq!(
        state(&runtime, &conversation.id),
        ConversationRunState::WaitingUser
    );

    runtime
        .prepare_regenerate_session(&conversation.id, None)
        .unwrap();

    assert_eq!(
        state(&runtime, &conversation.id),
        ConversationRunState::Idle
    );
    assert!(
        runtime
            .conversation_pending_approvals(&conversation.id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_conversation_that_cannot_be_marked_does_not_keep_the_home_from_opening() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![write_file(), text("continued")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let create = |title| runtime.create_conversation(None, title).unwrap().id;
    let (broken, cut, waiting) = (create("Broken"), create("Cut off"), create("Waiting"));
    runtime.run_conversation_prompt(&waiting, "write").unwrap();
    start_turn_and_crash(&runtime, &broken);
    start_turn_and_crash(&runtime, &cut);
    let broken_session = runtime
        .ensure_conversation_session(&broken)
        .unwrap()
        .session_id;
    drop(runtime);
    rusqlite::Connection::open(LiliaDataPaths::from_home(home.path()).product_db())
        .unwrap()
        .execute_batch(&format!(
            "CREATE TRIGGER refuse_marker BEFORE UPDATE ON conversations
             WHEN NEW.id = '{}' AND NEW.interrupted_at IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            broken.as_str()
        ))
        .unwrap();

    let runtime = open(home.path(), workspace.path(), &adapter);

    let failures = runtime.conversation_recovery_diagnostics();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].session_id.as_ref(), Some(&broken_session));
    assert_eq!(state(&runtime, &waiting), ConversationRunState::WaitingUser);
    assert_eq!(state(&runtime, &cut), ConversationRunState::Failed);
    let listed = runtime.list_interrupted_conversations().unwrap();
    assert_eq!(listed.iter().map(|t| &t.id).collect::<Vec<_>>(), [&cut]);
    assert_eq!(state(&runtime, &broken), ConversationRunState::Failed);
    runtime.run_conversation_prompt(&broken, "go on").unwrap();
    assert_eq!(state(&runtime, &broken), ConversationRunState::Idle);
}

#[test]
fn a_conversation_changes_its_workspace_only_before_the_first_message() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("hello")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let tree = tempfile::tempdir().unwrap();
    std::fs::create_dir(tree.path().join(".git")).unwrap();
    let directory = tree.path().display().to_string();
    let worktree = |branch: &str| {
        ConversationWorkspace::Worktree(ConversationWorktree {
            path: directory.clone(),
            directory: directory.clone(),
            project_directory: "/project".into(),
            branch: branch.into(),
            base_branch: "main".into(),
            base_commit: "0123abc".into(),
        })
    };
    let created = runtime.create_conversation(None, "Chat").unwrap();
    // Opening it creates a session, which is not a message.
    runtime.ensure_conversation_session(&created.id).unwrap();

    let chosen = runtime
        .set_conversation_workspace(&created.id, worktree("one"), created.revision.into())
        .unwrap();
    assert_eq!(chosen.workspace, worktree("one"));
    assert!(
        runtime
            .set_conversation_workspace(&created.id, worktree("two"), created.revision.into())
            .is_err(),
        "the revision is outdated"
    );

    runtime.run_conversation_prompt(&created.id, "hi").unwrap();
    let refuse = |runtime: &LiliaHarnessRuntime| {
        assert!(
            runtime
                .set_conversation_workspace(&created.id, worktree("two"), chosen.revision.into())
                .is_err()
        );
        assert_eq!(stored(runtime, &created.id).workspace, worktree("one"));
    };
    refuse(&runtime);
    drop(runtime);
    let runtime = open(home.path(), workspace.path(), &adapter);
    refuse(&runtime);

    let moved = runtime
        .product_store()
        .set_conversation_workspace(
            &created.id,
            ConversationWorkspace::ProjectDirectory,
            chosen.revision.into(),
        )
        .unwrap();
    assert_eq!(moved.workspace, ConversationWorkspace::ProjectDirectory);
}

#[test]
fn a_fork_remembers_the_conversation_it_came_from() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("hello")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let source = runtime.create_conversation(None, "Source").unwrap();
    runtime.run_conversation_prompt(&source.id, "hi").unwrap();

    let fork = runtime.fork_conversation(&source.id, None).unwrap();

    assert_eq!(stored(&runtime, &fork.id).forked_from, Some(source.id));
}

#[test]
fn a_conversation_with_an_unreadable_workspace_stays_listed_but_takes_no_turn() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("hello"), text("never sent")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let create = |title| runtime.create_conversation(None, title).unwrap().id;
    let (elsewhere, broken) = (create("Elsewhere"), create("Broken"));
    let archived = create("Archived");
    runtime.run_conversation_prompt(&elsewhere, "hi").unwrap();
    runtime
        .product_store()
        .set_conversation_archived(&archived, true)
        .unwrap();
    drop(runtime);
    rusqlite::Connection::open(LiliaDataPaths::from_home(home.path()).product_db())
        .unwrap()
        .execute_batch(&format!(
            r#"UPDATE conversations SET workspace_json = '{{"kind":"elsewhere"}}' WHERE id = '{}';
               UPDATE conversations SET revision = 0 WHERE id = '{}';"#,
            elsewhere.as_str(),
            broken.as_str()
        ))
        .unwrap();

    let runtime = open(home.path(), workspace.path(), &adapter);

    let listed = runtime.list_conversations().unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().any(|listed| listed.id == elsewhere));
    assert_eq!(runtime.conversation_messages(&elsewhere).unwrap().len(), 2);
    let refused = runtime
        .run_conversation_prompt(&elsewhere, "again")
        .unwrap_err();
    let refused = refused.to_string();
    let fork = runtime.fork_conversation(&elsewhere, None).unwrap_err();
    assert_eq!(fork.to_string(), refused);
    let request = SubagentSpawnRequest {
        prompt: Some("write".into()),
        ..Default::default()
    };
    let subagent = runtime.spawn_subagent(&elsewhere, request).unwrap_err();
    assert_eq!(subagent.to_string(), refused);
    assert_eq!(runtime.list_conversations().unwrap().len(), 2);
    runtime.fork_conversation(&archived, None).unwrap();
    let failures = runtime.conversation_recovery_diagnostics();
    assert_eq!(failures.len(), 1);
    assert!(failures[0].error.contains(broken.as_str()));
}

#[test]
fn renaming_and_other_changes_at_the_same_time_do_not_conflict() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), workspace.path(), &ScriptedAdapter::new(vec![]));
    let id = runtime.create_conversation(None, "First").unwrap().id;

    std::thread::scope(|scope| {
        scope.spawn(|| {
            for round in 0..50 {
                runtime
                    .rename_conversation(&id, &format!("Title {round}"))
                    .unwrap();
            }
        });
        for round in 0..50 {
            runtime
                .product_store()
                .set_conversation_pinned(&id, round % 2 == 0)
                .unwrap();
        }
    });

    let changed = stored(&runtime, &id);
    assert_eq!(changed.title, "Title 49");
    assert_eq!(changed.revision.get(), 101);
}

#[test]
fn a_turn_that_was_cut_off_is_marked_once_the_database_gives_its_history() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), workspace.path(), &adapter);
    let id = runtime.create_conversation(None, "Cut off").unwrap().id;
    start_turn_and_crash(&runtime, &id);
    drop(runtime);

    let failing = FailingLogs::new(home.path(), "next_event_sequence", "TRUE");
    let runtime = open(home.path(), workspace.path(), &adapter);
    assert_eq!(runtime.conversation_recovery_diagnostics().len(), 1);
    for _ in 0..2 {
        let refused = runtime.run_conversation_prompt(&id, "go on");
        assert!(matches!(refused, Err(HarnessError::Persistence(_))));
    }
    assert_eq!(runtime.list_interrupted_conversations().unwrap(), []);

    drop(failing);
    let logs = rusqlite::Connection::open(home.path().join("agent/sessions.sqlite3")).unwrap();
    let full_disk = ["INSERT", "UPDATE"].map(|change| {
        format!(
            "CREATE TRIGGER full_{change} BEFORE {change} ON agent_sessions
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;"
        )
    });
    logs.execute_batch(&full_disk.concat()).unwrap();
    for _ in 0..2 {
        let refused = runtime.conversation_messages(&id);
        assert!(matches!(refused, Err(HarnessError::Persistence(_))));
    }
    logs.execute_batch("DROP TRIGGER full_INSERT; DROP TRIGGER full_UPDATE;")
        .unwrap();
    runtime.conversation_messages(&id).unwrap();
    let interrupted = runtime.list_interrupted_conversations().unwrap();
    assert_eq!(interrupted.len(), 1);
    assert_eq!(state(&runtime, &id), ConversationRunState::Failed);
    runtime.run_conversation_prompt(&id, "go on").unwrap();
    assert_eq!(state(&runtime, &id), ConversationRunState::Idle);
}
