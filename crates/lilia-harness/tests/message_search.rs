mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use lilia_harness::{
    ConversationId, FoundMessage, FoundMessages, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaMode, LiliaPermissionMode, MessageSearch, TextQuery,
};
use serde_json::json;
use support::{ScriptedAdapter, text, tool_call};

fn open(home: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    std::fs::create_dir_all(home.join("work")).unwrap();
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(home.join("work")),
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn chat(runtime: &LiliaHarnessRuntime, title: &str, prompts: &[&str]) -> ConversationId {
    let id = runtime.create_conversation(None, title).unwrap().id;
    runtime
        .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Bypass)
        .unwrap();
    say(runtime, &id, prompts);
    id
}

fn say(runtime: &LiliaHarnessRuntime, id: &ConversationId, prompts: &[&str]) {
    for prompt in prompts {
        runtime.run_conversation_prompt(id, prompt).unwrap();
    }
}

fn search(search: &MessageSearch, text: &str) -> BTreeMap<String, FoundMessages> {
    let query = TextQuery::new(text).unwrap();
    search.search(&query, || true).unwrap().unwrap()
}

fn all(found: &FoundMessages) -> Vec<FoundMessage> {
    found.first(usize::MAX, 20, 20)
}

/// The timeline entry with this id.
fn shown(runtime: &LiliaHarnessRuntime, id: &ConversationId, entry: &str) -> String {
    let events = runtime.conversation_timeline_projection(id).unwrap();
    let event = events.into_iter().find(|event| event.id.as_str() == entry);
    event.unwrap().payload["markdown"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn every_message_with_the_text_is_found_where_the_timeline_shows_it() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![
        tool_call(
            "exec",
            "terminal.exec",
            json!({ "program": "echo", "args": ["写入锁"] }),
        ),
        text("先取得写入锁，再打开数据库"),
        text("好的"),
    ]);
    let runtime = open(home.path(), &adapter);
    let one = chat(&runtime, "one", &["为什么还要拿写入锁？", "继续"]);
    let other = chat(&runtime, "other", &["写入锁是什么"]);
    let archived = chat(&runtime, "archived", &["写入锁"]);
    runtime
        .product_store()
        .set_conversation_archived(&archived, true)
        .unwrap();

    let searches = runtime.message_search();
    let hits = search(&searches, " 写入锁 ");
    assert_eq!(
        hits.keys().collect::<Vec<_>>(),
        {
            let mut expected = [one.as_str(), other.as_str()];
            expected.sort_unstable();
            expected
        },
        "without the archived one"
    );
    let found = all(&hits[one.as_str()]);
    assert_eq!(hits[one.as_str()].count(), 2, "not the output of a command");
    assert_eq!(
        found.iter().map(|hit| hit.from_user).collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(found[1].excerpt.before, "先取得");
    for hit in &found {
        assert!(shown(&runtime, &one, &hit.id).contains("写入锁"));
    }

    // What is said later is found as well, and what was read stays right.
    say(&runtime, &one, &["再说一次写入锁"]);
    assert_eq!(search(&searches, "写入锁")[one.as_str()].count(), 3);
    assert_eq!(search(&searches, "继续")[one.as_str()].count(), 1);
}

#[test]
fn a_search_that_is_no_longer_wanted_stops() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    for _ in 0..3 {
        chat(&runtime, "chat", &["go"]);
    }
    let asked = AtomicUsize::new(0);
    let query = TextQuery::new("go").unwrap();
    let hits = runtime
        .message_search()
        .search(&query, || asked.fetch_add(1, Ordering::Relaxed) == 0)
        .unwrap();
    assert!(hits.is_none());
}

#[test]
fn a_fork_knows_the_last_turn_it_copied() {
    let home = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    let source = chat(&runtime, "source", &["one", "two", "three", "four"]);
    assert_eq!(runtime.last_copied_turn(&source).unwrap(), None);
    std::thread::sleep(Duration::from_millis(5));
    let fork = runtime.fork_conversation(&source, Some(2)).unwrap().id;
    // What the user said in the last turn that was copied.
    let last_copied = || {
        let turn = runtime.last_copied_turn(&fork).unwrap()?;
        let events = runtime.conversation_timeline_projection(&fork).unwrap();
        let said = events.iter().find(|event| {
            event.kind == "user_message" && event.turn_id.as_deref() == Some(turn.as_str())
        });
        Some(
            said.unwrap().payload["markdown"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    };
    assert_eq!(last_copied().as_deref(), Some("three"));

    say(&runtime, &fork, &["own"]);
    assert_eq!(last_copied().as_deref(), Some("three"));
    runtime.regenerate_last_reply(&fork).unwrap();
    assert_eq!(last_copied().as_deref(), Some("three"));
    // The second message is sent again, and all after it are gone.
    runtime.regenerate_from_user_turn(&fork, 1).unwrap();
    assert_eq!(last_copied().as_deref(), Some("one"));

    say(&runtime, &fork, &["own 1", "own 2", "own 3"]);
    assert!(
        runtime
            .compact_conversation_session(&fork)
            .unwrap()
            .compacted
    );
    assert_eq!(last_copied(), None, "only the summary is left of it");

    let fork = runtime.fork_conversation(&source, None).unwrap().id;
    assert!(
        runtime
            .compact_conversation_session(&fork)
            .unwrap()
            .compacted
    );
    let turn = runtime.last_copied_turn(&fork).unwrap();
    let events = runtime.conversation_timeline_projection(&fork).unwrap();
    assert!(turn.is_some());
    assert_eq!(events.last().unwrap().turn_id, turn);
}

#[test]
fn another_answer_does_not_run_the_commands_of_the_first_again() {
    let home = tempfile::tempdir().unwrap();
    let log = home.path().join("work/log.txt");
    let append = |line: &str| {
        tool_call(
            line,
            "terminal.exec",
            json!({ "program": "sh", "args": ["-c", format!("echo {line} >> log.txt")] }),
        )
    };
    let adapter = ScriptedAdapter::new(vec![
        append("first"),
        text("wrote first"),
        append("second"),
        text("wrote second"),
        text("another answer"),
    ]);
    let runtime = open(home.path(), &adapter);
    let id = chat(&runtime, "chat", &["one", "two"]);
    let ran = "first\nsecond\n";
    assert_eq!(std::fs::read_to_string(&log).unwrap(), ran);

    runtime.regenerate_last_reply(&id).unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), ran);
    // The model still sees what the earlier turn did.
    let requests = adapter.requests();
    let asked = serde_json::to_string(&requests.last().unwrap().request.messages).unwrap();
    assert!(asked.contains("wrote first") && !asked.contains("wrote second"));

    runtime.regenerate_from_user_turn(&id, 0).unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), ran);
}
