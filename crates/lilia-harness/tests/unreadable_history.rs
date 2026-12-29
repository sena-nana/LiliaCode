mod support;

use std::path::Path;
use std::sync::Arc;

use lilia_contracts::{AgentSessionBinding, AgentSessionRef, BindingId, ProductRevision};
use lilia_harness::{
    ConversationAccessState, ConversationId, ConversationReadOnlyReason, ConversationRunState,
    HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaHomeReader, LiliaMode,
};
use lilia_storage::LiliaDataPaths;
use serde_json::json;
use support::{FailingLogs, ScriptedAdapter, damage_database, text};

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

fn stored(home: &Path, session: &str) -> String {
    let query = "SELECT payload_json FROM agent_sessions WHERE session_id = ?1";
    logs(home)
        .query_row(query, [session], |row| row.get(0))
        .unwrap()
}

/// Cuts the end off, as a write that was not finished does.
fn damage(home: &Path, session: &str) -> String {
    let logs = logs(home);
    let cut = "UPDATE agent_sessions SET payload_json = substr(payload_json, 1, 200)
               WHERE session_id = ?1";
    logs.execute(cut, [session]).unwrap();
    stored(home, session)
}

#[test]
fn a_history_that_cannot_be_read_is_kept_and_harms_no_other_conversation() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), &adapter);
    let [damaged, other] = ["Damaged", "Other"].map(|title| {
        let id = runtime.create_conversation(None, title).unwrap().id;
        runtime.run_conversation_prompt(&id, "hi").unwrap();
        id
    });
    let session = bound(&runtime, &damaged);
    drop(runtime);
    let bytes = damage(home.path(), &session);

    for _ in 0..2 {
        let runtime = open(home.path(), &adapter);
        let failures = runtime.conversation_recovery_diagnostics();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(failures[0].session_id.as_ref(), Some(&session));
        let listed = runtime.list_conversations().unwrap();
        assert!(listed.iter().any(|listed| listed.id == damaged));
        let state = runtime.run_states().state(&damaged);
        assert_eq!(state, ConversationRunState::Failed);
        assert_eq!(
            runtime.unreadable_conversations(),
            std::slice::from_ref(&damaged)
        );
        assert_eq!(
            runtime.conversation_access_state(&damaged).unwrap(),
            ConversationAccessState::ReadOnly(ConversationReadOnlyReason::HistoryUnreadable)
        );

        let refusals = [
            runtime.conversation_messages(&damaged).err(),
            runtime.ensure_conversation_session(&damaged).err(),
            runtime.run_conversation_prompt(&damaged, "go on").err(),
            runtime.fork_conversation(&damaged, None).err(),
        ];
        for refusal in refusals {
            assert!(
                matches!(refusal, Some(HarnessError::HistoryUnreadable)),
                "{refusal:?}"
            );
        }
        runtime.run_conversation_prompt(&other, "hi").unwrap();
        assert_eq!(bound(&runtime, &damaged), session);
        assert_eq!(stored(home.path(), &session), bytes);
        let reader = LiliaHomeReader::open(LiliaDataPaths::from_home(home.path())).unwrap();
        let reported = reader.list_conversations().unwrap();
        let status = |id: &ConversationId| {
            let one = reported.iter().find(|one| one.conversation.id == *id);
            one.unwrap().status
        };
        assert_eq!((status(&damaged), status(&other)), ("waiting", "done"));
    }

    let runtime = open(home.path(), &adapter);
    assert_eq!(runtime.conversation_messages(&other).unwrap().len(), 6);
    runtime.delete_conversation(&damaged).unwrap();
    let left = runtime.list_conversations().unwrap();
    assert_eq!(left.iter().map(|one| &one.id).collect::<Vec<_>>(), [&other]);
    drop(runtime);
    let runtime = open(home.path(), &adapter);
    assert_eq!(runtime.conversation_recovery_diagnostics(), []);
}

#[test]
fn a_history_that_the_database_does_not_give_now_is_not_damaged() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), &adapter);
    let [chat, damaged] = ["Chat", "Damaged"].map(|title| {
        let id = runtime.create_conversation(None, title).unwrap().id;
        runtime.run_conversation_prompt(&id, "hi").unwrap();
        id
    });
    let session = bound(&runtime, &damaged);
    drop(runtime);
    damage(home.path(), &session);
    let runtime = open(home.path(), &adapter);

    let failing = FailingLogs::new(home.path(), "payload_json", "TRUE");
    let errors = [
        runtime.conversation_messages(&chat).err(),
        runtime.run_conversation_prompt(&chat, "go on").err(),
        runtime.fork_conversation(&chat, None).err(),
    ];
    for error in errors {
        assert!(
            matches!(error, Some(HarnessError::Persistence(_))),
            "{error:?}"
        );
    }
    runtime.conversation_messages(&damaged).unwrap_err();
    assert_eq!(runtime.unreadable_conversations(), [damaged]);
    let access = runtime.conversation_access_state(&chat).unwrap();
    assert_eq!(access, ConversationAccessState::Writable);

    drop(failing);
    runtime.run_conversation_prompt(&chat, "go on").unwrap();
    assert_eq!(runtime.conversation_messages(&chat).unwrap().len(), 4);
}

#[test]
fn a_damaged_database_is_told_from_one_that_fails_for_a_while() {
    let home = tempfile::tempdir().unwrap();
    let long = "0123456789".repeat(5_000);
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), &adapter);
    let [chat, other] = [long.as_str(), "hi"].map(|prompt| {
        let id = runtime.create_conversation(None, "Chat").unwrap().id;
        runtime.run_conversation_prompt(&id, prompt).unwrap();
        id
    });
    drop(runtime);
    damage_database(home.path());

    let runtime = open(home.path(), &adapter);

    for refused in [
        runtime.conversation_messages(&chat).err(),
        runtime.run_conversation_prompt(&chat, "go on").err(),
    ] {
        assert!(
            matches!(refused, Some(HarnessError::DatabaseDamaged)),
            "{refused:?}"
        );
    }
    assert_eq!(runtime.unreadable_conversations(), []);
    assert_eq!(runtime.conversation_messages(&other).unwrap().len(), 2);
}

#[test]
fn a_history_that_is_damaged_while_the_program_runs_is_kept() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), &adapter);
    let chat = runtime.create_conversation(None, "Damaged").unwrap().id;
    runtime.run_conversation_prompt(&chat, "hi").unwrap();
    drop(runtime);
    let runtime = open(home.path(), &adapter);
    let session = bound(&runtime, &chat);
    let bytes = damage(home.path(), &session);

    let refused = runtime.run_conversation_prompt(&chat, "go on").unwrap_err();

    assert!(matches!(refused, HarnessError::HistoryUnreadable));
    assert_eq!(bound(&runtime, &chat), session);
    assert_eq!(stored(home.path(), &session), bytes);
}

#[test]
fn a_history_that_belongs_to_another_conversation_is_not_continued() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("ok"));
    let runtime = open(home.path(), &adapter);
    let [mixed_up, healthy] = ["Mixed up", "Healthy"].map(|title| {
        let id = runtime.create_conversation(None, title).unwrap().id;
        runtime.run_conversation_prompt(&id, "hi").unwrap();
        id
    });
    let [session, other] = [&mixed_up, &healthy].map(|id| bound(&runtime, id));
    drop(runtime);
    let bytes = stored(home.path(), &other);
    let mix_up = "UPDATE agent_sessions SET payload_json = ?2 WHERE session_id = ?1";
    let mix_up = logs(home.path()).execute(mix_up, [&session, &bytes]);
    assert_eq!(mix_up.unwrap(), 1);

    let runtime = open(home.path(), &adapter);
    let refused = runtime.run_conversation_prompt(&mixed_up, "go on");

    assert!(matches!(refused, Err(HarnessError::HistoryUnreadable)));
    assert_eq!(stored(home.path(), &other), bytes);
    runtime.run_conversation_prompt(&healthy, "go on").unwrap();
    assert_eq!(runtime.conversation_messages(&healthy).unwrap().len(), 4);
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
