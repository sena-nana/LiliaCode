mod support;

use std::path::Path;
use std::sync::Arc;

use lilia_contracts::{AgentSessionBinding, AgentSessionRef, BindingId, ProductRevision};
use lilia_harness::{
    ConversationId, ConversationRunState, HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaMode,
};
use lilia_storage::LiliaDataPaths;
use serde_json::json;
use support::{ScriptedAdapter, text};

/// The start skips sessions of subagents that cannot be read and refuses others.
const DAMAGED: &str = "sess-subagent-damaged";

fn open(home: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace),
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn bind(runtime: &LiliaHarnessRuntime, chat: &ConversationId, session: &str) {
    runtime
        .product_store()
        .replace_binding_for_conversation(AgentSessionBinding {
            binding_id: BindingId::new("bind-test").unwrap(),
            conversation_id: chat.clone(),
            agent_session: AgentSessionRef::new(session).unwrap(),
            profile_id: None,
            revision: ProductRevision::INITIAL,
        })
        .unwrap();
}

fn bound(runtime: &LiliaHarnessRuntime, chat: &ConversationId) -> String {
    let store = runtime.product_store();
    let bindings = store.list_bindings_for_conversation(chat).unwrap();
    assert_eq!(bindings.len(), 1);
    bindings[0].agent_session.as_str().to_owned()
}

fn logs(home: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(home.join("agent/sessions.sqlite3")).unwrap()
}

#[test]
fn nothing_takes_the_place_of_a_history_that_cannot_be_read() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), &adapter);
    let chat = runtime.create_conversation(None, "Damaged").unwrap().id;
    let other = runtime.create_conversation(None, "Other").unwrap().id;
    bind(&runtime, &chat, DAMAGED);
    logs(home.path())
        .execute(
            "INSERT INTO agent_sessions(session_id, profile_id, payload_json) VALUES (?1, '', '{')",
            [DAMAGED],
        )
        .unwrap();
    let refuses = |runtime: &LiliaHarnessRuntime| {
        let unreadable = |error| matches!(error, HarnessError::HistoryUnreadable);
        assert!(unreadable(
            runtime.run_conversation_prompt(&chat, "go on").unwrap_err()
        ));
        assert!(unreadable(
            runtime.ensure_conversation_session(&chat).unwrap_err()
        ));
        assert!(unreadable(
            runtime.conversation_messages(&chat).unwrap_err()
        ));
        assert_eq!(bound(runtime, &chat), DAMAGED);
        let row: String = logs(home.path())
            .query_row(
                "SELECT payload_json FROM agent_sessions WHERE session_id = ?1",
                [DAMAGED],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(row, "{");
    };
    refuses(&runtime);
    drop(runtime);

    let runtime = open(home.path(), &adapter);

    let failures = runtime.conversation_recovery_diagnostics();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].session_id.as_deref(), Some(DAMAGED));
    let state = runtime.run_states().state(&chat);
    assert_eq!(state, ConversationRunState::Failed);
    refuses(&runtime);
    assert!(adapter.requests().is_empty());
    runtime.run_conversation_prompt(&other, "hi").unwrap();
    assert_eq!(runtime.conversation_messages(&other).unwrap().len(), 2);
}

#[test]
fn a_conversation_whose_session_is_gone_gets_a_new_one() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), &adapter);
    let chat = runtime.create_conversation(None, "Chat").unwrap().id;
    bind(&runtime, &chat, "sess-gone");

    runtime.run_conversation_prompt(&chat, "hi").unwrap();

    assert_ne!(bound(&runtime, &chat), "sess-gone");
    assert_eq!(runtime.conversation_messages(&chat).unwrap().len(), 2);
}

#[test]
fn imported_messages_that_cannot_be_read_now_are_not_given_up() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), &adapter);
    let chat = runtime.create_conversation(None, "Imported").unwrap().id;
    let products = LiliaDataPaths::from_home(home.path()).product_db();
    let products = rusqlite::Connection::open(products).unwrap();
    let imported = json!({
        "id": "m1", "conversationId": chat.as_str(), "role": "user", "content": "from before",
    });
    let insert = "INSERT INTO product_entities(kind, id, payload_json, revision)
                  VALUES ('legacy_message', 'm1', CAST(?1 AS BLOB), 1)";
    products.execute(insert, [imported.to_string()]).unwrap();

    runtime.run_conversation_prompt(&chat, "hi").unwrap_err();

    let repair = "UPDATE product_entities SET payload_json = CAST(payload_json AS TEXT)
                  WHERE kind = 'legacy_message'";
    products.execute(repair, []).unwrap();
    runtime.run_conversation_prompt(&chat, "hi").unwrap();
    let messages = runtime.conversation_messages(&chat).unwrap();
    assert_eq!(messages[0].content, "from before");
}
