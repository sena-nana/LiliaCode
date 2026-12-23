mod support;

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};

use lilia_contracts::{ExpectedRevision, ProductEntity};
use lilia_harness::{
    AgentRunStatus, ConversationRunState, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaHomeReader, LiliaMode, PermissionDecision, PermissionDecisionKind, ProductTask,
    ProductTaskStatus, TaskId,
};
use lilia_plugin_remote::RemoteCommandHandler;
use lilia_storage::{LiliaDataPaths, ProductRepository};
use mutsuki_agent_contracts::{ProtocolError, ProtocolErrorClass};
use serde_json::json;
use support::{Reply, ScriptedAdapter, text, tool_call};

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

fn stored(runtime: &LiliaHarnessRuntime, id: &TaskId) -> ProductTask {
    runtime.product_store().get_task(id).unwrap()
}

fn state(runtime: &LiliaHarnessRuntime, id: &TaskId) -> ConversationRunState {
    runtime.run_states().state(id)
}

fn phone_status(runtime: &LiliaHarnessRuntime, id: &TaskId) -> String {
    let answer = runtime
        .remote_handler()
        .handle(
            "phone",
            json!({ "type": "tasks.get", "taskId": id.as_str() }),
        )
        .unwrap();
    answer["task"]["status"].as_str().unwrap().to_owned()
}

fn start_turn_and_crash(runtime: &LiliaHarnessRuntime, id: &TaskId) {
    let session = runtime.ensure_task_session(id).unwrap();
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
fn a_finished_turn_reports_its_state_without_changing_the_stored_status() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("hello")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let task = runtime.create_task(None, "Chat").unwrap();
    assert_eq!(phone_status(&runtime, &task.id), "draft");

    let states = Arc::clone(runtime.run_states());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (listened, id) = (Arc::clone(&seen), task.id.clone());
    let watched = Arc::clone(&states);
    states.set_listener(Some(Arc::new(move || {
        listened.lock().unwrap().push(watched.state(&id));
    })));
    runtime.run_task_prompt(&task.id, "hi").unwrap();
    states.set_listener(None);

    assert_eq!(
        *seen.lock().unwrap(),
        [ConversationRunState::Running, ConversationRunState::Idle]
    );
    assert_eq!(phone_status(&runtime, &task.id), "done");
    let after = stored(&runtime, &task.id);
    assert_eq!(after.status, ProductTaskStatus::Draft);
    assert_eq!(after.revision, task.revision);
}

#[test]
fn an_interruption_stays_listed_across_restarts_until_the_user_continues() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("continued")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let task = runtime.create_task(None, "Cut off").unwrap();
    start_turn_and_crash(&runtime, &task.id);
    drop(runtime);

    for _ in 0..2 {
        let runtime = open(home.path(), workspace.path(), &adapter);
        let listed = runtime.list_interrupted_tasks().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, task.id);
        assert_eq!(state(&runtime, &task.id), ConversationRunState::Failed);
    }

    let runtime = open(home.path(), workspace.path(), &adapter);
    runtime.run_task_prompt(&task.id, "go on").unwrap();
    assert!(runtime.list_interrupted_tasks().unwrap().is_empty());
    drop(runtime);
    let runtime = open(home.path(), workspace.path(), &adapter);
    assert!(runtime.list_interrupted_tasks().unwrap().is_empty());
    assert_eq!(state(&runtime, &task.id), ConversationRunState::Idle);
}

#[test]
fn a_pending_approval_survives_a_restart_and_a_late_decision_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![write_file(), text("written")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let task = runtime.create_task(None, "Write").unwrap();
    let waiting = runtime.run_task_prompt(&task.id, "write").unwrap();
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    drop(runtime);

    let runtime = open(home.path(), workspace.path(), &adapter);
    assert_eq!(state(&runtime, &task.id), ConversationRunState::WaitingUser);
    assert_eq!(phone_status(&runtime, &task.id), "waiting");
    assert!(runtime.list_interrupted_tasks().unwrap().is_empty());
    let request = runtime.task_pending_approvals(&task.id).unwrap().remove(0);
    let decide = |version| {
        runtime.submit_task_approval(
            &task.id,
            &request.turn_id,
            vec![PermissionDecision {
                session_id: request.session_id.clone(),
                turn_id: request.turn_id.clone(),
                action_id: request.action_id.clone(),
                version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
    };

    decide(request.version).unwrap();
    assert_eq!(state(&runtime, &task.id), ConversationRunState::Idle);

    assert!(decide(request.version).is_err());
    assert_eq!(state(&runtime, &task.id), ConversationRunState::Idle);
}

#[test]
fn a_failed_conversation_can_be_continued_from_the_phone() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![refused(), text("better")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let task = runtime.create_task(None, "Fails").unwrap();
    assert!(runtime.run_task_prompt(&task.id, "hi").is_err());

    assert_eq!(state(&runtime, &task.id), ConversationRunState::Failed);
    assert_eq!(phone_status(&runtime, &task.id), "waiting");
    runtime
        .remote_handler()
        .handle(
            "phone",
            json!({ "type": "chat.send", "taskId": task.id.as_str(), "content": "again" }),
        )
        .unwrap();
    assert_eq!(phone_status(&runtime, &task.id), "done");
}

#[test]
fn the_reader_derives_each_status_from_the_session_log() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![refused(), write_file(), text("fine")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let create = |title| runtime.create_task(None, title).unwrap().id;
    let (failed, waiting, idle) = (create("Failed"), create("Waiting"), create("Idle"));
    let _ = runtime.run_task_prompt(&failed, "hi");
    runtime.run_task_prompt(&waiting, "hi").unwrap();
    runtime.run_task_prompt(&idle, "hi").unwrap();
    // What an older build left behind for a conversation nobody used.
    let mut stale = stored(&runtime, &create("Unused"));
    stale.status = ProductTaskStatus::Running;
    runtime.product_store().upsert_task(&stale).unwrap();

    let reader = LiliaHomeReader::open(LiliaDataPaths::from_home(home.path())).unwrap();
    let tasks = reader.list_tasks().unwrap();
    for (id, status) in [
        (&failed, ProductTaskStatus::Waiting),
        (&waiting, ProductTaskStatus::Waiting),
        (&idle, ProductTaskStatus::Done),
        (&stale.id, ProductTaskStatus::Draft),
    ] {
        let task = tasks.iter().find(|task| task.id == *id).unwrap();
        assert_eq!(task.status, status, "{}", task.title);
    }
    assert_eq!(phone_status(&runtime, &stale.id), "draft");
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
    let source = runtime.create_task(None, "Source").unwrap();

    let fork = std::thread::scope(|scope| {
        let turn = scope.spawn(|| runtime.run_task_prompt(&source.id, "hi"));
        on_asked.recv().unwrap();
        let fork = runtime.fork_task(&source.id, None).unwrap();
        assert_eq!(state(&runtime, &fork.id), ConversationRunState::Idle);
        assert_eq!(state(&runtime, &source.id), ConversationRunState::Running);
        answer.send(()).unwrap();
        let result = turn.join().unwrap().unwrap();
        assert_eq!(result.status, AgentRunStatus::Completed);
        fork
    });
    assert_eq!(state(&runtime, &source.id), ConversationRunState::Idle);
    let last = runtime.task_messages(&source.id).unwrap().pop().unwrap();
    assert_eq!(last.content, "finished");
    drop(runtime);

    let runtime = open(home.path(), workspace.path(), &adapter);
    assert!(runtime.list_interrupted_tasks().unwrap().is_empty());
    assert_eq!(state(&runtime, &fork.id), ConversationRunState::Idle);
}

#[test]
fn a_turn_counts_as_activity_without_conflicting_with_an_edit() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![write_file()]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let renamed = runtime.create_task(None, "First").unwrap();
    runtime.rename_task(&renamed.id, "Renamed").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let newer = runtime.create_task(None, "Newer").unwrap();
    let mut edit = stored(&runtime, &renamed.id);
    assert!(edit.updated_at < newer.updated_at);
    std::thread::sleep(std::time::Duration::from_millis(5));

    let result = runtime.run_task_prompt(&renamed.id, "write").unwrap();
    assert_eq!(result.status, AgentRunStatus::WaitingApproval);

    assert!(stored(&runtime, &renamed.id).updated_at > newer.updated_at);
    let expected = ExpectedRevision::new(edit.revision.get()).unwrap();
    edit.title = "Edited meanwhile".into();
    runtime
        .product_store()
        .update_entity(ProductEntity::Task(edit), expected)
        .unwrap();
}

#[test]
fn preparing_a_new_reply_drops_the_request_of_the_old_one() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("hello"), write_file()]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let task = runtime.create_task(None, "Write").unwrap();
    runtime.run_task_prompt(&task.id, "hi").unwrap();
    runtime.run_task_prompt(&task.id, "write").unwrap();
    assert_eq!(state(&runtime, &task.id), ConversationRunState::WaitingUser);

    runtime.prepare_regenerate_session(&task.id, None).unwrap();

    assert_eq!(state(&runtime, &task.id), ConversationRunState::Idle);
    assert!(runtime.task_pending_approvals(&task.id).unwrap().is_empty());
}

#[test]
fn a_conversation_that_cannot_be_marked_does_not_keep_the_home_from_opening() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![write_file(), text("continued")]);
    let runtime = open(home.path(), workspace.path(), &adapter);
    let create = |title| runtime.create_task(None, title).unwrap().id;
    let (broken, cut, waiting) = (create("Broken"), create("Cut off"), create("Waiting"));
    runtime.run_task_prompt(&waiting, "write").unwrap();
    start_turn_and_crash(&runtime, &broken);
    start_turn_and_crash(&runtime, &cut);
    let broken_session = runtime.ensure_task_session(&broken).unwrap().session_id;
    drop(runtime);
    rusqlite::Connection::open(LiliaDataPaths::from_home(home.path()).product_db())
        .unwrap()
        .execute_batch(&format!(
            "CREATE TRIGGER refuse_marker BEFORE UPDATE ON tasks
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
    let listed = runtime.list_interrupted_tasks().unwrap();
    assert_eq!(listed.iter().map(|t| &t.id).collect::<Vec<_>>(), [&cut]);
    assert_eq!(state(&runtime, &broken), ConversationRunState::Failed);
    runtime.run_task_prompt(&broken, "go on").unwrap();
    assert_eq!(state(&runtime, &broken), ConversationRunState::Idle);
}
