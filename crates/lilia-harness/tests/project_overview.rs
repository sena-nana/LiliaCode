mod support;

use std::path::Path;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::LocalDate;
use lilia_harness::{
    ConversationId, ConversationUsage, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaProviderConfig, PermissionDecisionKind, ProductConversation, ProjectUsage,
    SaveAutomationInput, SubagentSpawnRequest, UsageRange, estimate_usage_cost_usd,
};
use lilia_product::{Attention, AttentionReason, AttentionSubject};
use mutsuki_agent_contracts::{AgentEvent, AgentUsage, ProtocolError, ProtocolErrorClass};
use serde_json::json;
use support::{Reply, ScriptedAdapter, reply, text, tool_call};

const PRICED: &str = "claude-sonnet-4-6";
const DAY_MS: i64 = 86_400_000;

fn open(home: &Path, providers: Vec<LiliaProviderConfig>) -> LiliaHarnessRuntime {
    let default_provider_id = (!providers.is_empty()).then(|| "scripted".into());
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(home.join("work")),
            providers,
            default_provider_id,
            ..Default::default()
        },
    )
    .expect("open harness")
}

fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("work")).unwrap();
    home
}

fn open_with(home: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    open(home, vec![adapter.config("scripted", PRICED)])
}

fn chat(runtime: &LiliaHarnessRuntime, title: &str) -> ProductConversation {
    runtime.create_conversation(None, title).unwrap()
}

fn attention(runtime: &LiliaHarnessRuntime) -> Vec<Attention> {
    let project = runtime.list_projects().unwrap()[0].id.clone();
    let today = LocalDate::new(2026, 12, 24).unwrap();
    runtime
        .project_overview(&project, today, Vec::new())
        .unwrap()
        .attention
}

fn usage(runtime: &LiliaHarnessRuntime, range: UsageRange) -> ProjectUsage {
    let project = runtime.list_projects().unwrap()[0].id.clone();
    runtime
        .project_usage_reader()
        .read(&project, range)
        .unwrap()
}

fn used(runtime: &LiliaHarnessRuntime, id: &ConversationId) -> Option<ConversationUsage> {
    let mut usage = usage(runtime, UsageRange::All).conversations;
    usage.retain(|used| &used.conversation_id == id);
    usage.pop()
}

fn tokens(runtime: &LiliaHarnessRuntime, id: &ConversationId) -> u64 {
    used(runtime, id).map_or(0, |used| used.tokens)
}

/// What the home card says: tokens of all time and of the last week.
fn counted_globally(runtime: &LiliaHarnessRuntime) -> (u64, u64) {
    let stats = runtime.global_usage_stats().unwrap();
    (stats.total_tokens, stats.range_7d.total_tokens)
}

fn write_call(id: &str) -> Reply {
    let file = json!({ "path": "note.txt", "content": "x" });
    tool_call(id, "workspace.write_file", file)
}

fn approve(runtime: &LiliaHarnessRuntime, id: &ConversationId) -> Result<(), String> {
    let waiting = runtime
        .conversation_pending_approvals(id)
        .unwrap()
        .remove(0);
    let decision = waiting.decision(PermissionDecisionKind::Approved);
    runtime
        .submit_conversation_approval(id, &waiting.request.turn_id, vec![decision])
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn spawn(runtime: &LiliaHarnessRuntime, id: &ConversationId, role: Option<&str>) {
    let request = SubagentSpawnRequest {
        prompt: Some("look".into()),
        role: role.map(str::to_owned),
        ..Default::default()
    };
    runtime.spawn_subagent(id, request).unwrap();
}

fn sessions_db(home: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(home.join("agent/sessions.sqlite3")).unwrap()
}

/// Changes the stored logs of the subagents. No runtime may be open.
fn edit_subagent_logs(home: &Path, edit: impl Fn(&mut serde_json::Value)) {
    let db = sessions_db(home);
    let mut rows = db
        .prepare("SELECT session_id, payload_json FROM agent_sessions WHERE session_id LIKE 'sess-subagent-%'")
        .unwrap();
    let rows: Vec<(String, String)> = rows
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(!rows.is_empty());
    for (id, payload) in rows {
        let mut session: serde_json::Value = serde_json::from_str(&payload).unwrap();
        for envelope in session["events"].as_array_mut().unwrap() {
            edit(envelope);
        }
        db.execute(
            "UPDATE agent_sessions SET payload_json = ?2 WHERE session_id = ?1",
            [id, session.to_string()],
        )
        .unwrap();
    }
    db.execute("DELETE FROM session_summaries", []).unwrap();
}

fn now_ms() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_millis() as i64
}

/// Records usage as a turn at `at_ms` would have done.
fn record(runtime: &LiliaHarnessRuntime, id: &ConversationId, at_ms: i64, tokens: u64) {
    let session = runtime.ensure_conversation_session(id).unwrap();
    let turn = format!("turn-{at_ms}");
    let events = [
        json!({ "type": "step_state", "turn_id": turn, "step_index": 0, "status": "model_completed" }),
        json!({ "type": "usage", "turn_id": turn, "usage": AgentUsage::new(tokens, 0) }),
        json!({ "type": "turn_state", "turn_id": turn, "status": "completed" }),
    ];
    let events = events.into_iter().enumerate().map(|(index, event)| {
        let sequence = session.next_event_sequence + 1 + index as u64;
        let meta = json!({
            "event_id": format!("{turn}:{index}"), "summary": "", "timestamp_unix_ms": at_ms
        });
        serde_json::from_value(json!({
            "session_id": session.session_id, "sequence": sequence, "meta": meta, "event": event,
        }))
        .unwrap()
    });
    runtime
        .engine()
        .append_session_history(&session.session_id, Vec::new(), events.collect(), false)
        .unwrap();
}

fn refused() -> Reply {
    Err(ProtocolError {
        code: "invalid_request".into(),
        class: ProtocolErrorClass::NonRetryable,
        message: "the service\nrefused".into(),
        retry_after_ms: None,
    })
}

/// Another provider takes over.
fn refused_for_now() -> Reply {
    Err(ProtocolError {
        code: "agent.adapter.http_status".into(),
        class: ProtocolErrorClass::RateLimited,
        message: "busy".into(),
        retry_after_ms: None,
    })
}

fn sql(runtime: &LiliaHarnessRuntime, statement: &str) {
    let db = runtime.product_store().db();
    db.lock().execute_batch(statement).unwrap();
}

#[test]
fn conversations_say_what_they_wait_for() {
    let home = home();
    let write = json!({ "path": "note.txt", "content": "x" });
    let ask = json!({ "questions": [{ "id": "q", "question": "Which storage?" }] });
    let adapter = ScriptedAdapter::new(vec![
        tool_call("call-1", "workspace.write_file", write),
        tool_call("call-2", "ask_user", ask),
        text("done"),
    ]);
    let runtime = open_with(home.path(), &adapter);
    let [approves, asks, done, archived] = ["approves", "asks", "done", "archived"].map(|title| {
        let conversation = chat(&runtime, title);
        if title != "archived" {
            runtime
                .run_conversation_prompt(&conversation.id, "go")
                .unwrap();
        }
        conversation.id
    });
    adapter.set_script(|_| refused());
    runtime
        .run_conversation_prompt(&archived, "go")
        .unwrap_err();
    assert_eq!(attention(&runtime).len(), 3);
    runtime
        .product_store()
        .set_conversation_archived(&archived, true)
        .unwrap();

    let found = attention(&runtime);

    let subject = |id: &ConversationId| AttentionSubject::Conversation(id.clone());
    let subjects: Vec<_> = found.iter().map(|item| item.subject.clone()).collect();
    assert_eq!(subjects, [subject(&asks), subject(&approves)]);
    assert!(!subjects.contains(&subject(&done)));
    let AttentionReason::Question(question) = &found[0].reason else {
        panic!("{found:?}");
    };
    assert!(question.contains("Which storage?"), "{question}");
    let AttentionReason::Approval { tool, text, more } = &found[1].reason else {
        panic!("{found:?}");
    };
    assert_eq!((tool.as_str(), *more), ("workspace.write_file", 0));
    assert!(text.contains("note.txt") && !text.contains('\n'), "{text}");
    assert!((now_ms() - found[1].since.unwrap()).abs() < 60_000);
}

#[test]
fn a_failed_request_reads_the_same_for_a_conversation_as_for_a_run() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| refused_for_now());
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    runtime.run_conversation_prompt(&id, "go").unwrap_err();
    let automation = SaveAutomationInput {
        id: Some("nightly".into()),
        name: "nightly".into(),
        prompt: "go".into(),
        ..Default::default()
    };
    runtime.save_automation(automation).unwrap();
    let run = runtime.run_automation_now("nightly").unwrap();

    let found = attention(&runtime);
    let of_chat = found
        .iter()
        .find(|item| item.subject == AttentionSubject::Conversation(id.clone()));
    let AttentionReason::Failed(Some(reason)) = &of_chat.unwrap().reason else {
        panic!("{found:?}");
    };
    assert_eq!(Some(&reason.message), run.error.as_ref());
}

#[test]
fn a_failure_is_news_until_the_user_saw_it_or_the_conversation_ran_again() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| refused());
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    let revision = |runtime: &LiliaHarnessRuntime| {
        let stored = runtime.product_store().get_conversation(&id).unwrap();
        stored.revision
    };
    let before = revision(&runtime);
    let fail = |runtime: &LiliaHarnessRuntime| {
        runtime.run_conversation_prompt(&id, "go").unwrap_err();
    };
    fail(&runtime);
    let found = attention(&runtime);
    let AttentionReason::Failed(Some(reason)) = &found[0].reason else {
        panic!("{found:?}");
    };
    assert!(reason.message.contains("the service refused"), "{reason:?}");

    drop(runtime);
    let runtime = open_with(home.path(), &adapter);
    assert_eq!(attention(&runtime), found);

    runtime.mark_failure_seen(&id).unwrap();
    assert!(attention(&runtime).is_empty());
    drop(runtime);
    let runtime = open_with(home.path(), &adapter);
    assert!(attention(&runtime).is_empty());

    fail(&runtime);
    assert_eq!(attention(&runtime).len(), 1);
    adapter.set_script(|_| text("done"));
    runtime.run_conversation_prompt(&id, "go").unwrap();
    assert!(attention(&runtime).is_empty());
    assert_eq!(revision(&runtime), before);
}

#[test]
fn a_run_that_was_cut_off_is_news_even_if_the_failure_before_was_seen() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| refused());
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    runtime.run_conversation_prompt(&id, "go").unwrap_err();
    runtime.mark_failure_seen(&id).unwrap();
    let session = runtime.ensure_conversation_session(&id).unwrap();
    let running = serde_json::from_value(json!({
        "session_id": session.session_id,
        "sequence": session.next_event_sequence + 1,
        "event": { "type": "turn_state", "turn_id": "cut", "status": "running" },
    }));
    runtime
        .engine()
        .append_session_history(
            &session.session_id,
            Vec::new(),
            vec![running.unwrap()],
            false,
        )
        .unwrap();
    drop(runtime);

    let runtime = open_with(home.path(), &adapter);

    assert_eq!(attention(&runtime)[0].reason, AttentionReason::Interrupted);
}

#[test]
fn tokens_count_once_and_where_they_were_spent() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let source = chat(&runtime, "source").id;
    for _ in 0..3 {
        runtime.run_conversation_prompt(&source, "go").unwrap();
    }
    assert_eq!(tokens(&runtime, &source), 45);

    let fork = runtime.fork_conversation(&source, None).unwrap().id;
    assert_eq!(used(&runtime, &fork), None);
    runtime.run_conversation_prompt(&fork, "go").unwrap();
    assert_eq!(tokens(&runtime, &fork), 15);

    // The reply that is replaced was paid for as well, also that of the first turn.
    runtime.regenerate_last_reply(&source).unwrap();
    assert_eq!(tokens(&runtime, &source), 60);
    runtime.regenerate_from_user_turn(&source, 0).unwrap();
    runtime.run_conversation_prompt(&source, "go").unwrap();
    runtime.run_conversation_prompt(&source, "go").unwrap();
    assert_eq!(tokens(&runtime, &source), 105);

    let report = runtime.compact_conversation_session(&source).unwrap();
    assert!(report.compacted);
    assert_eq!(tokens(&runtime, &source), 120);
    // Conversations that were compacted before replaced sessions were kept track of.
    sql(&runtime, "DELETE FROM replaced_agent_sessions;");
    assert_eq!(tokens(&runtime, &source), 60);

    let total = usage(&runtime, UsageRange::All);
    assert_eq!(total.tokens, 75);
    assert_eq!((total.unpriced, total.incomplete), (0, 0));
    assert!(total.cost_usd.unwrap() > 0.0);

    // What the fork copied does not become its own.
    runtime.delete_conversation(&source).unwrap();
    assert_eq!(usage(&runtime, UsageRange::All).tokens, 15);
}

#[test]
fn usage_belongs_to_the_day_it_happened() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    sql(&runtime, "UPDATE conversations SET created_at = 1;");
    let now = now_ms();
    for (days_ago, tokens) in [(0, 1), (6, 10), (7, 100), (29, 1_000), (30, 10_000)] {
        record(&runtime, &id, now - days_ago * DAY_MS, tokens);
    }
    let in_range = |range| {
        let usage = usage(&runtime, range);
        (usage.tokens, usage.incomplete)
    };
    assert_eq!(in_range(UsageRange::Today), (1, 0));
    assert_eq!(in_range(UsageRange::Last7Days), (11, 0));
    assert_eq!(in_range(UsageRange::Last30Days), (1_111, 0));
    assert_eq!(in_range(UsageRange::All), (11_111, 0));

    // When it happened is not known, so it is only said that something is missing.
    record(&runtime, &id, 0, 100_000);
    assert_eq!(in_range(UsageRange::Today), (1, 1));
    assert_eq!(in_range(UsageRange::All), (111_111, 0));
}

#[test]
fn missing_prices_and_missing_usage_are_marked() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let [priced, unpriced, silent, broken] =
        ["priced", "unpriced", "silent", "broken"].map(|title| chat(&runtime, title).id);
    runtime
        .set_conversation_model_override(&unpriced, Some("house-model"))
        .unwrap();
    for id in [&priced, &unpriced, &broken] {
        runtime.run_conversation_prompt(id, "go").unwrap();
    }
    adapter.set_script(|_| reply("done", Vec::new(), AgentUsage::default()));
    runtime.run_conversation_prompt(&silent, "go").unwrap();
    let session = runtime.ensure_conversation_session(&broken).unwrap();
    let sessions = home.path().join("agent/sessions.sqlite3");
    rusqlite::Connection::open(sessions)
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET payload_json = '{' WHERE session_id = ?1",
            [&session.session_id],
        )
        .unwrap();

    let usage = usage(&runtime, UsageRange::Today);

    let mut rows: Vec<_> = usage
        .conversations
        .iter()
        .map(|row| {
            let cost_known = row.cost_usd.is_some();
            (row.title.as_str(), row.tokens, cost_known, row.incomplete)
        })
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            ("broken", 0, false, true),
            ("priced", 15, true, false),
            ("silent", 0, false, true),
            ("unpriced", 15, false, false),
        ]
    );
    let totals = (usage.tokens, usage.unpriced, usage.incomplete);
    assert_eq!(totals, (30, 1, 2));
    let priced = usage.conversations.iter().find_map(|row| row.cost_usd);
    assert_eq!(usage.cost_usd, priced);
}

#[test]
fn without_a_model_the_overview_still_shows_what_is_there() {
    let home = home();
    let runtime = open(home.path(), Vec::new());
    assert!(attention(&runtime).is_empty());
    assert_eq!(usage(&runtime, UsageRange::All), ProjectUsage::default());

    let id = chat(&runtime, "chat").id;
    record(&runtime, &id, now_ms(), 5);

    let usage = usage(&runtime, UsageRange::Today);
    assert_eq!((usage.tokens, usage.cost_usd, usage.unpriced), (5, None, 1));
}

#[test]
fn a_conversation_pays_for_its_subagents() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    // Every step of a subagent reports only what it used itself.
    let mut replies = vec![
        text("done"),
        tool_call("call-1", "workspace.list_dir", json!({ "path": "." })),
    ];
    adapter.set_script(move |_| replies.pop().unwrap());
    spawn(&runtime, &id, None);
    let today = usage(&runtime, UsageRange::Today);
    assert_eq!((today.tokens, today.incomplete), (48, 0));
    assert_eq!(tokens(&runtime, &id), 48);
    assert_eq!(counted_globally(&runtime), (48, 48));

    // As older versions recorded it.
    drop(runtime);
    edit_subagent_logs(home.path(), |event| {
        event["meta"]["timestamp_unix_ms"] = json!(0)
    });
    let runtime = open_with(home.path(), &adapter);
    let today = usage(&runtime, UsageRange::Today);
    assert_eq!((today.tokens, today.incomplete), (15, 1));
    let all = usage(&runtime, UsageRange::All);
    assert_eq!((all.tokens, all.incomplete), (48, 0));
}

#[test]
fn a_turn_that_waited_for_the_user_counts_once() {
    let home = home();
    let adapter = ScriptedAdapter::new(vec![write_call("a"), write_call("b"), text("done")]);
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    assert_eq!(tokens(&runtime, &id), 18);
    approve(&runtime, &id).unwrap();
    assert_eq!(tokens(&runtime, &id), 36);
    approve(&runtime, &id).unwrap();

    let chat = used(&runtime, &id).unwrap();
    assert_eq!((chat.tokens, chat.incomplete), (51, false));
    let view = runtime.conversation_trajectory(&id).unwrap();
    assert_eq!(view.total_tokens(), 51);
    let shown = view.total_cost_usd().unwrap();
    assert!((shown - chat.cost_usd.unwrap()).abs() < 1e-9, "{shown}");
    assert_eq!(counted_globally(&runtime), (51, 51));

    runtime.fork_conversation(&id, None).unwrap();
    runtime.compact_conversation_session(&id).unwrap();
    assert_eq!(usage(&runtime, UsageRange::All).tokens, 51);
    let stats = runtime.global_usage_stats().unwrap();
    assert_eq!((stats.total_tokens, stats.total_sessions), (51, 1));

    runtime.delete_conversation(&id).unwrap();
    assert_eq!(counted_globally(&runtime), (51, 51));
}

#[test]
fn what_a_resumed_turn_used_belongs_to_the_day_it_resumed() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    sql(&runtime, "UPDATE conversations SET created_at = 1;");
    let session = runtime.ensure_conversation_session(&id).unwrap();
    let reports = [(now_ms() - 10 * DAY_MS, 100), (now_ms(), 130)];
    let events = reports.iter().enumerate().map(|(index, (at_ms, tokens))| {
        serde_json::from_value(json!({
            "session_id": session.session_id,
            "sequence": session.next_event_sequence + 1 + index as u64,
            "meta": { "event_id": format!("report-{index}"), "timestamp_unix_ms": at_ms },
            "event": { "type": "usage", "turn_id": "turn", "usage": AgentUsage::new(*tokens, 0) },
        }))
        .unwrap()
    });
    runtime
        .engine()
        .append_session_history(&session.session_id, Vec::new(), events.collect(), false)
        .unwrap();

    assert_eq!(usage(&runtime, UsageRange::Today).tokens, 30);
    assert_eq!(usage(&runtime, UsageRange::All).tokens, 130);
    assert_eq!(counted_globally(&runtime), (130, 30));
}

#[test]
fn a_subagent_that_runs_during_a_fork_counts_only_where_it_was_started() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let source = chat(&runtime, "source").id;
    runtime.run_conversation_prompt(&source, "go").unwrap();
    let (started, runs) = mpsc::channel();
    let (go_on, forked) = mpsc::channel();
    adapter.set_script(move |_| {
        started.send(()).unwrap();
        forked.recv().unwrap();
        text("done")
    });

    let fork = std::thread::scope(|scope| {
        scope.spawn(|| spawn(&runtime, &source, None));
        runs.recv().unwrap();
        let fork = runtime.fork_conversation(&source, None).unwrap().id;
        go_on.send(()).unwrap();
        fork
    });
    assert_eq!(tokens(&runtime, &source), 30);
    assert_eq!(used(&runtime, &fork), None);

    adapter.set_script(|_| text("done"));
    spawn(&runtime, &fork, None);
    assert_eq!(tokens(&runtime, &source), 30);
    assert_eq!(tokens(&runtime, &fork), 15);
    assert_eq!(usage(&runtime, UsageRange::Today).tokens, 45);
    assert_eq!(counted_globally(&runtime), (45, 45));
}

#[test]
fn subagents_cost_what_the_model_they_ran_on_costs() {
    let home = home();
    let agents = home.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    for (name, model) in [
        ("own", PRICED),
        ("house", "house-model"),
        ("same", "inherit"),
    ] {
        let agent = format!("---\nname: {name}\nmodel: {model}\n---\nLook.");
        std::fs::write(agents.join(format!("{name}.md")), agent).unwrap();
    }
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let chat_on = |model: Option<&str>| {
        let id = chat(&runtime, "chat").id;
        runtime.set_conversation_model_override(&id, model).unwrap();
        runtime.run_conversation_prompt(&id, "go").unwrap();
        id
    };
    let cost =
        |runtime: &LiliaHarnessRuntime, id: &ConversationId| used(runtime, id).unwrap().cost_usd;
    let is_about = |cost: Option<f64>, expected: f64| {
        let cost = cost.unwrap();
        assert!((cost - expected).abs() < 1e-9, "{cost} is not {expected}");
    };
    let priced = cost(&runtime, &chat_on(None)).unwrap();
    let chat = chat_on(Some("deepseek-chat"));
    let other = cost(&runtime, &chat).unwrap();
    assert!((priced - other).abs() > 1e-9);

    spawn(&runtime, &chat, None);
    spawn(&runtime, &chat, Some("same"));
    is_about(cost(&runtime, &chat), 3.0 * other);
    spawn(&runtime, &chat, Some("own"));
    is_about(cost(&runtime, &chat), 3.0 * other + priced);
    let view = runtime.conversation_trajectory(&chat).unwrap();
    is_about(view.total_cost_usd(), 3.0 * other + priced);
    let stats = runtime.global_usage_stats().unwrap();
    is_about(Some(stats.estimated_cost_usd), 3.0 * other + 2.0 * priced);

    let unknown = chat_on(None);
    spawn(&runtime, &unknown, Some("house"));
    assert_eq!(cost(&runtime, &unknown), None);
    let view = runtime.conversation_trajectory(&unknown).unwrap();
    assert_eq!(view.total_cost_usd(), None);
    let house = chat_on(Some("house-model"));
    let view = runtime.conversation_trajectory(&house).unwrap();
    assert_eq!(view.total_cost_usd(), None);

    // Older versions did not record the model: that of a custom agent stays unknown.
    let old = chat_on(Some("deepseek-chat"));
    spawn(&runtime, &old, Some("explorer"));
    drop(runtime);
    edit_subagent_logs(home.path(), |event| {
        event["event"].as_object_mut().unwrap().remove("metadata");
    });
    support::forget_answering_models(home.path());
    let runtime = open_with(home.path(), &adapter);
    is_about(cost(&runtime, &old), 2.0 * other);
    assert_eq!(cost(&runtime, &chat), None);
}

#[test]
fn turns_that_did_not_complete_count_once() {
    let home = home();
    let look = |id| tool_call(id, "workspace.list_dir", json!({ "path": "." }));
    let adapter = ScriptedAdapter::new(vec![look("a"), refused()]);
    let runtime = Arc::new(open_with(home.path(), &adapter));
    let price =
        |answers: f64| answers * estimate_usage_cost_usd(Some(PRICED), &AgentUsage::new(12, 6));
    let expect = |id: &ConversationId, answers: u8, total: u8| {
        let chat = used(&runtime, id).unwrap();
        assert_eq!(
            (chat.tokens, chat.incomplete),
            (18 * u64::from(answers), false)
        );
        let view = runtime.conversation_trajectory(id).unwrap();
        assert_eq!(view.total_tokens(), chat.tokens);
        for cost in [chat.cost_usd, view.total_cost_usd()] {
            let cost = cost.unwrap();
            assert!((cost - price(answers.into())).abs() < 1e-9, "{cost}");
        }
        let total = 18 * u64::from(total);
        assert_eq!(usage(&runtime, UsageRange::Today).tokens, total);
        assert_eq!(counted_globally(&runtime), (total, total));
    };

    let failed = chat(&runtime, "failed").id;
    runtime.run_conversation_prompt(&failed, "go").unwrap_err();
    expect(&failed, 1, 1);

    let mut replies = vec![write_call("b"), look("c"), refused()].into_iter();
    adapter.set_script(move |_| replies.next().unwrap());
    let resumed = chat(&runtime, "resumed").id;
    runtime.run_conversation_prompt(&resumed, "go").unwrap();
    approve(&runtime, &resumed).unwrap_err();
    expect(&resumed, 2, 3);

    let cancelled = chat(&runtime, "cancelled").id;
    let (weak, id) = (Arc::downgrade(&runtime), cancelled.clone());
    let mut first = Some(look("d"));
    adapter.set_script(move |_| {
        first.take().unwrap_or_else(|| {
            weak.upgrade().unwrap().interrupt_conversation(&id).unwrap();
            refused()
        })
    });
    runtime
        .run_conversation_prompt(&cancelled, "go")
        .unwrap_err();
    expect(&cancelled, 1, 4);

    // A fork copies what was spent before it.
    let fork = runtime.fork_conversation(&failed, None).unwrap().id;
    assert_eq!(used(&runtime, &fork), None);
    assert_eq!(counted_globally(&runtime), (72, 72));
}

#[test]
fn a_turn_whose_log_was_changed_by_others_ends_and_counts() {
    let home = home();
    let adapter = ScriptedAdapter::new(vec![text("done")]);
    let runtime = Arc::new(open_with(home.path(), &adapter));
    let id = chat(&runtime, "chat").id;
    let (weak, chat) = (Arc::downgrade(&runtime), id.clone());
    adapter.set_script(move |_| {
        record(&weak.upgrade().unwrap(), &chat, now_ms(), 100);
        text("done")
    });
    runtime.run_conversation_prompt(&id, "go").unwrap_err();

    let session = runtime.ensure_conversation_session(&id).unwrap();
    let states = session.events.iter().filter_map(|it| match &it.event {
        AgentEvent::TurnState { status, .. } => Some(status.as_str()),
        _ => None,
    });
    assert_eq!(
        states.collect::<Vec<_>>(),
        ["running", "completed", "failed"]
    );
    let chat = used(&runtime, &id).unwrap();
    assert_eq!((chat.tokens, chat.incomplete), (115, false));
}

#[test]
fn a_fork_during_a_turn_does_not_take_what_the_turn_used() {
    let home = home();
    let look = tool_call("look", "workspace.list_dir", json!({ "path": "." }));
    let adapter = ScriptedAdapter::new(vec![look.clone()]);
    let runtime = Arc::new(open_with(home.path(), &adapter));
    let id = chat(&runtime, "chat").id;
    let forks = Arc::new(OnceLock::new());
    let (weak, source) = (Arc::downgrade(&runtime), id.clone());
    let (mut first, made) = (Some(look), Arc::clone(&forks));
    adapter.set_script(move |_| {
        first.take().unwrap_or_else(|| {
            let runtime = weak.upgrade().unwrap();
            let fork = runtime.fork_conversation(&source, None).unwrap().id;
            made.set(fork).unwrap();
            refused()
        })
    });
    runtime.run_conversation_prompt(&id, "go").unwrap_err();

    assert_eq!(used(&runtime, forks.get().unwrap()), None);
    assert_eq!(tokens(&runtime, &id), 18);
    assert_eq!(counted_globally(&runtime), (18, 18));
}

#[test]
fn a_summary_counts_although_the_compaction_failed() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    for _ in 0..4 {
        runtime.run_conversation_prompt(&id, "go").unwrap();
    }
    let db = sessions_db(home.path());
    db.execute_batch(
        "CREATE TRIGGER full BEFORE INSERT ON agent_sessions
         WHEN NEW.session_id LIKE 'sess-compact-%'
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )
    .unwrap();
    runtime.compact_conversation_session(&id).unwrap_err();
    assert_eq!(tokens(&runtime, &id), 75);
    assert_eq!(counted_globally(&runtime), (75, 75));

    db.execute_batch("DROP TRIGGER full;").unwrap();
    runtime.run_conversation_prompt(&id, "go").unwrap();
    assert!(runtime.compact_conversation_session(&id).unwrap().compacted);
    assert_eq!(tokens(&runtime, &id), 105);
    assert_eq!(counted_globally(&runtime), (105, 105));
}

#[test]
fn every_answer_counts_once_after_a_subagent_a_fork_and_a_compaction() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let mut runtime = open_with(home.path(), &adapter);
    let source = chat(&runtime, "source").id;
    runtime
        .set_conversation_model_override(&source, Some("deepseek-chat"))
        .unwrap();
    for _ in 0..4 {
        runtime.run_conversation_prompt(&source, "go").unwrap();
    }
    spawn(&runtime, &source, None);
    let fork = runtime.fork_conversation(&source, None).unwrap().id;
    runtime.run_conversation_prompt(&fork, "go").unwrap();
    let report = runtime.compact_conversation_session(&source).unwrap();
    assert!(report.compacted);
    runtime.run_conversation_prompt(&source, "go").unwrap();

    let requests = adapter.requests().len() as u64;
    assert_eq!(requests, 8);
    for _ in 0..2 {
        let stats = runtime.global_usage_stats().unwrap();
        assert_eq!(stats.total_tokens, 15 * requests);
        // Those of six turns and of the subagent.
        assert_eq!(stats.total_messages, 14);
        let models: Vec<_> = stats.models.iter().map(|model| &model.model_id).collect();
        assert_eq!(models, ["deepseek-chat"]);
        drop(runtime);
        runtime = open_with(home.path(), &adapter);
    }
}

#[test]
fn an_answer_counts_although_its_subagent_was_cancelled() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = Arc::new(open_with(home.path(), &adapter));
    let id = chat(&runtime, "chat").id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    let (weak, chat) = (Arc::downgrade(&runtime), id.clone());
    adapter.set_script(move |_| {
        let runtime = weak.upgrade().unwrap();
        let running = runtime.conversation_subagents(&chat).unwrap().remove(0);
        assert!(runtime.abort_subagent(&chat, &running.subagent_id).unwrap());
        text("done")
    });
    let request = SubagentSpawnRequest {
        prompt: Some("look".into()),
        ..Default::default()
    };
    let _ = runtime.spawn_subagent(&id, request);
    assert_eq!(adapter.requests().len(), 2);
    assert_eq!(tokens(&runtime, &id), 30);
}

#[test]
fn usage_that_was_lost_after_the_user_answered_is_marked() {
    let home = home();
    let adapter = ScriptedAdapter::new(vec![write_call("a"), refused()]);
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    assert!(!used(&runtime, &id).unwrap().incomplete);
    approve(&runtime, &id).unwrap_err();

    for range in [UsageRange::Today, UsageRange::All] {
        let usage = usage(&runtime, range);
        assert_eq!((usage.tokens, usage.incomplete), (18, 1));
    }
}

#[test]
fn a_failure_cannot_be_seen_before_it_happened() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = Arc::new(open_with(home.path(), &adapter));
    let id = chat(&runtime, "chat").id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    let opened = Arc::new(OnceLock::new());
    let (weak, viewed) = (Arc::downgrade(&runtime), Arc::clone(&opened));
    let chat = id.clone();
    adapter.set_script(move |_| {
        let result = weak.upgrade().unwrap().mark_failure_seen(&chat);
        viewed.set(result.is_ok()).unwrap();
        refused()
    });
    runtime.run_conversation_prompt(&id, "go").unwrap_err();

    assert_eq!(opened.get(), Some(&true));
    assert_eq!(attention(&runtime).len(), 1);
    runtime.mark_failure_seen(&id).unwrap();
    assert!(attention(&runtime).is_empty());
}

#[test]
fn a_failure_that_left_no_trace_does_not_show_an_older_error() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| refused());
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    runtime.run_conversation_prompt(&id, "go").unwrap_err();
    let before = attention(&runtime).remove(0);
    assert!(matches!(before.reason, AttentionReason::Failed(Some(_))));
    std::thread::sleep(std::time::Duration::from_millis(5));

    let db = sessions_db(home.path());
    db.execute_batch(
        "CREATE TRIGGER full BEFORE UPDATE ON agent_sessions
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )
    .unwrap();
    runtime.run_conversation_prompt(&id, "go").unwrap_err();

    let after = attention(&runtime).remove(0);
    assert_eq!(after.reason, AttentionReason::Failed(None));
    assert!(after.since > before.since);
}

#[test]
fn a_conversation_whose_question_cannot_be_read_still_waits() {
    let home = home();
    let adapter = ScriptedAdapter::new(vec![write_call("a")]);
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "a\u{202e}b\nc").id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    sql(&runtime, "DELETE FROM agent_session_bindings;");

    let found = attention(&runtime).remove(0);
    let AttentionReason::Question(text) = found.reason else {
        panic!("{found:?}");
    };
    assert!(!text.is_empty());
    assert_eq!(found.title, "ab c");
}

#[test]
fn the_home_card_prices_replaced_sessions_like_their_conversation() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let id = chat(&runtime, "chat").id;
    let model = Some("deepseek-chat");
    runtime.set_conversation_model_override(&id, model).unwrap();
    let card = || {
        let stats = runtime.global_usage_stats().unwrap();
        let models: Vec<_> = stats.models.into_iter().map(|it| it.model_id).collect();
        (stats.total_tokens, stats.estimated_cost_usd, models)
    };
    let expect = |replies: u32| {
        let (tokens, cost, models) = card();
        assert_eq!(tokens, u64::from(replies) * 15);
        assert_eq!(models, ["deepseek-chat"]);
        let project = usage(&runtime, UsageRange::All).cost_usd.unwrap();
        assert!((cost - project).abs() < 1e-9, "{cost} is not {project}");
    };
    for _ in 0..4 {
        runtime.run_conversation_prompt(&id, "go").unwrap();
    }
    expect(4);
    runtime.regenerate_last_reply(&id).unwrap();
    expect(5);
    // The summary is an answer as well.
    assert!(runtime.compact_conversation_session(&id).unwrap().compacted);
    expect(6);
    let before = card();

    // A fork without the model names the compacted session as well.
    let fork = runtime.fork_conversation(&id, None).unwrap().id;
    runtime
        .set_conversation_model_override(&fork, None)
        .unwrap();
    assert_eq!(card(), before);

    // Conversations that were compacted before replaced sessions were kept track of.
    sql(
        &runtime,
        "DELETE FROM replaced_agent_sessions WHERE agent_session NOT IN (
             SELECT agent_session FROM replaced_agent_sessions ORDER BY rowid LIMIT 1);",
    );
    assert_eq!(card(), before);
}

#[test]
fn a_fork_whose_log_has_no_times_is_marked() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let runtime = open_with(home.path(), &adapter);
    let source = chat(&runtime, "source").id;
    runtime.run_conversation_prompt(&source, "go").unwrap();
    let fork = runtime.fork_conversation(&source, None).unwrap().id;
    assert_eq!(used(&runtime, &fork), None);
    record(&runtime, &fork, 0, 5);

    let used = used(&runtime, &fork).unwrap();
    assert_eq!((used.tokens, used.incomplete), (0, true));
}

#[test]
fn every_answer_keeps_the_price_of_the_model_that_gave_it() {
    let home = home();
    let adapter = ScriptedAdapter::with_script(|_| text("done"));
    let backup = ScriptedAdapter::with_script(|_| text("done"));
    let other = "deepseek-chat";
    let reopen = || {
        let providers = vec![
            adapter.config("scripted", PRICED),
            backup.config("backup", other),
        ];
        let runtime = open(home.path(), providers);
        runtime
            .engine()
            .set_provider_fallback("scripted", Some("backup"));
        runtime
    };
    let runtime = reopen();
    let price = |model, input, output| {
        estimate_usage_cost_usd(Some(model), &AgentUsage::new(input, output))
    };
    let expect = |runtime: &LiliaHarnessRuntime, expected: f64| {
        let project = usage(runtime, UsageRange::All).cost_usd.unwrap();
        let card = runtime.global_usage_stats().unwrap().estimated_cost_usd;
        for cost in [project, card] {
            assert!((cost - expected).abs() < 1e-9, "{cost} is not {expected}");
        }
    };
    let (reply, other_reply) = (price(PRICED, 10, 5), price(other, 10, 5));
    let id = chat(&runtime, "chat").id;
    for _ in 0..2 {
        runtime.run_conversation_prompt(&id, "go").unwrap();
    }

    // The provider fails in the middle of a turn, then for a subagent.
    let mut answers = vec![write_call("a"), refused_for_now()].into_iter();
    adapter.set_script(move |_| answers.next().unwrap_or_else(refused_for_now));
    runtime.run_conversation_prompt(&id, "go").unwrap();
    approve(&runtime, &id).unwrap();
    spawn(&runtime, &id, None);
    let total = 2.0 * reply + price(PRICED, 12, 6) + 2.0 * other_reply;
    expect(&runtime, total);
    let view = runtime.conversation_trajectory(&id).unwrap();
    assert!((view.total_cost_usd().unwrap() - total).abs() < 1e-9);

    adapter.set_script(|_| text("done"));
    runtime
        .set_conversation_model_override(&id, Some("claude-opus-4-6"))
        .unwrap();
    expect(&runtime, total);
    runtime.regenerate_last_reply(&id).unwrap();
    // The reply and the summary.
    let total = total + 2.0 * price("claude-opus-4-6", 10, 5);
    assert!(runtime.compact_conversation_session(&id).unwrap().compacted);
    let fork = runtime.fork_conversation(&id, None).unwrap().id;
    runtime
        .set_conversation_model_override(&fork, Some(other))
        .unwrap();
    expect(&runtime, total);
    drop(runtime);

    let runtime = reopen();
    expect(&runtime, total);
    let kept = chat(&runtime, "kept").id;
    runtime.run_conversation_prompt(&kept, "go").unwrap();
    runtime.delete_conversation(&id).unwrap();
    runtime.delete_conversation(&fork).unwrap();
    let card = runtime.global_usage_stats().unwrap().estimated_cost_usd;
    assert!((card - total - reply).abs() < 1e-9, "{card}");
}
