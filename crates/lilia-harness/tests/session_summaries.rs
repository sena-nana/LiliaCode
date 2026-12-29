mod support;

use std::path::Path;
use std::sync::Arc;

use lilia_harness::{
    ConversationId, ConversationRunState, HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaMode,
};
use serde_json::json;
use support::{ScriptedAdapter, text};

fn open(home: &Path) -> LiliaHarnessRuntime {
    let adapter: Arc<ScriptedAdapter> = ScriptedAdapter::with_script(|_| text("ok"));
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn chat_with_turn(runtime: &LiliaHarnessRuntime) -> ConversationId {
    let id = runtime.create_conversation(None, "Chat").unwrap().id;
    runtime.run_conversation_prompt(&id, "hi").unwrap();
    id
}

/// Every turn uses 15 of them.
fn tokens(runtime: &LiliaHarnessRuntime) -> u64 {
    runtime.global_usage_stats().unwrap().total_tokens
}

/// Changes the stored logs and summaries behind the back of an open runtime.
fn change(home: &Path, statements: &str) {
    rusqlite::Connection::open(home.join("agent/sessions.sqlite3"))
        .unwrap()
        .execute_batch(statements)
        .unwrap();
}

#[test]
fn a_summary_that_is_older_than_its_history_is_made_again() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path());
    let id = chat_with_turn(&runtime);
    assert_eq!(tokens(&runtime), 15);
    change(
        home.path(),
        "CREATE TABLE old AS SELECT * FROM session_summaries;",
    );
    runtime.run_conversation_prompt(&id, "hi").unwrap();
    drop(runtime);
    let put_back =
        "DELETE FROM session_summaries; INSERT INTO session_summaries SELECT * FROM old;";
    change(home.path(), put_back);

    assert_eq!(tokens(&open(home.path())), 30);
    // The same number of events, but not the same ones.
    let runtime = open(home.path());
    runtime.run_conversation_prompt(&id, "hi").unwrap();
    drop(runtime);
    let put_back = "UPDATE session_summaries SET summary_json = (SELECT summary_json FROM old),
        next_event_sequence = (SELECT next_event_sequence FROM agent_sessions);";
    change(home.path(), put_back);
    assert_eq!(tokens(&open(home.path())), 45);
}

#[test]
fn a_summary_that_cannot_be_used_is_made_again() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path());
    chat_with_turn(&runtime);
    assert_eq!(tokens(&runtime), 15);
    drop(runtime);

    for damage in [
        "UPDATE session_summaries SET summary_json = '{';",
        "UPDATE session_summaries SET summary_json = '{}', version = version - 1;",
        "DROP TABLE session_summaries;",
    ] {
        change(home.path(), damage);
        assert_eq!(tokens(&open(home.path())), 15, "{damage}");
    }
}

#[test]
fn a_turn_that_an_exit_cut_off_after_the_summary_is_marked() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path());
    let id = chat_with_turn(&runtime);
    assert_eq!(tokens(&runtime), 15);
    let session = runtime.ensure_conversation_session(&id).unwrap();
    let begun = serde_json::from_value(json!({
        "session_id": session.session_id,
        "sequence": session.next_event_sequence + 1,
        "event": { "type": "turn_state", "turn_id": "cut", "status": "running" },
    }))
    .unwrap();
    runtime
        .engine()
        .append_session_history(&session.session_id, Vec::new(), vec![begun], false)
        .unwrap();
    drop(runtime);

    // The second start finds a summary of what the first one read.
    for _ in 0..2 {
        let runtime = open(home.path());
        let interrupted = runtime.list_interrupted_conversations().unwrap();
        assert_eq!(
            interrupted.iter().map(|one| &one.id).collect::<Vec<_>>(),
            [&id]
        );
        assert_eq!(
            runtime.run_states().state(&id),
            ConversationRunState::Failed
        );
    }
}

#[test]
fn usage_is_known_although_the_history_got_damaged() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path());
    let id = chat_with_turn(&runtime);
    assert_eq!(tokens(&runtime), 15);
    drop(runtime);
    change(home.path(), "UPDATE agent_sessions SET payload_json = '{';");

    let runtime = open(home.path());

    assert_eq!(tokens(&runtime), 15);
    let refused = runtime.conversation_messages(&id).unwrap_err();
    assert!(matches!(refused, HarnessError::HistoryUnreadable));
}

#[test]
fn a_history_that_another_program_stored_again_is_counted_again() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path());
    chat_with_turn(&runtime);
    assert_eq!(tokens(&runtime), 15);
    let as_many_events = "UPDATE agent_sessions SET updated_at = updated_at + 1,
        payload_json = json_set(payload_json, '$.events', json('[]'));";
    change(home.path(), as_many_events);

    assert_eq!(tokens(&runtime), 0);
}
