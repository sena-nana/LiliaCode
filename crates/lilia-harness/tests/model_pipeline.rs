mod support;

use std::path::Path;

use lilia_contracts::WorkflowRunId;
use lilia_harness::{
    AgentRunStatus, ContextCompactionOptions, HookRule, HookScope, LiliaHarnessOptions,
    LiliaHarnessRuntime, LiliaMode, LiliaProviderConfig, PermissionDecision,
    PermissionDecisionKind, ProductWorkflowRunStatus, SaveAutomationInput, SubagentSpawnRequest,
};
use mutsuki_agent_contracts::{
    AgentContentPart, AgentRole, AgentToolCall, AgentUsage, ProtocolError, ProtocolErrorClass,
};
use serde_json::json;
use support::{Reply, ScriptedAdapter, reply, text, tool_call};

fn rate_limited() -> Reply {
    Err(ProtocolError {
        code: "agent.adapter.http_status".into(),
        class: ProtocolErrorClass::RateLimited,
        message: "model endpoint returned HTTP 429".into(),
        retry_after_ms: None,
    })
}

fn refused() -> Reply {
    Err(ProtocolError {
        code: "agent.model.bad_request".into(),
        class: ProtocolErrorClass::NonRetryable,
        message: "refused".into(),
        retry_after_ms: None,
    })
}

fn open(
    home: &Path,
    workspace: Option<&Path>,
    providers: Vec<LiliaProviderConfig>,
) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: workspace.map(Path::to_path_buf),
            providers,
            default_provider_id: Some("primary".into()),
            ..Default::default()
        },
    )
    .expect("open runtime")
}

#[test]
fn unavailable_provider_hands_the_request_to_its_fallback() {
    let home = tempfile::tempdir().expect("home");
    let primary = ScriptedAdapter::new(vec![rate_limited()]);
    let backup = ScriptedAdapter::new(vec![text("answered by backup")]);
    let runtime = open(
        home.path(),
        None,
        vec![
            primary.config("primary", "model-a"),
            backup.config("backup", "model-b"),
        ],
    );
    runtime
        .engine()
        .set_provider_fallback("primary", Some("backup"));
    // A cycle must not loop once both providers fail.
    runtime
        .engine()
        .set_provider_fallback("backup", Some("primary"));

    let conversation = runtime.create_conversation(None, "Fallback").expect("task");
    let run = runtime
        .run_conversation_prompt(&conversation.id, "hello")
        .expect("run");
    assert_eq!(run.status, AgentRunStatus::Completed);
    assert_eq!(primary.requests().len(), 1);
    assert_eq!(backup.requests()[0].request.model, "model-b");

    backup.set_script(|_| rate_limited());
    runtime
        .run_conversation_prompt(&conversation.id, "again")
        .expect_err("both providers are down");
}

#[test]
fn cost_limit_blocks_requests_until_it_is_raised() {
    let home = tempfile::tempdir().expect("home");
    let expensive = reply("ok", Vec::new(), AgentUsage::new(1_000_000, 0));
    let adapter = ScriptedAdapter::new(vec![expensive]);
    let conversation_id = {
        let runtime = open(
            home.path(),
            None,
            vec![adapter.config("primary", "claude-sonnet-4")],
        );
        let conversation = runtime.create_conversation(None, "Budget").expect("task");
        runtime
            .set_conversation_cost_limit_usd(&conversation.id, Some(2.0))
            .expect("limit");
        runtime
            .run_conversation_prompt(&conversation.id, "first")
            .expect("within the limit");
        runtime
            .run_conversation_prompt(&conversation.id, "second")
            .expect_err("limit reached");
        assert_eq!(adapter.requests().len(), 1);
        conversation.id
    };

    // Both the limit and the earlier spend survive a restart.
    let runtime = open(
        home.path(),
        None,
        vec![adapter.config("primary", "claude-sonnet-4")],
    );
    runtime
        .run_conversation_prompt(&conversation_id, "third")
        .expect_err("still over the limit");
    runtime
        .set_conversation_cost_limit_usd(&conversation_id, Some(50.0))
        .expect("raise");
    runtime
        .run_conversation_prompt(&conversation_id, "fourth")
        .expect("raised limit");
    assert_eq!(adapter.requests().len(), 2);
}

const MILLION: AgentUsage = AgentUsage {
    input_tokens: 1_000_000,
    output_tokens: 0,
    total_tokens: 1_000_000,
    cache_read_tokens: 0,
    cache_creation_tokens: 0,
};

/// Every request costs $3.
fn open_expensive(home: &Path, adapter: &std::sync::Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    let providers = vec![adapter.config("primary", "claude-sonnet-4")];
    open(home, Some(&home.join("work")), providers)
}

fn expensive_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("home");
    std::fs::create_dir(home.path().join("work")).expect("workspace");
    home
}

fn expensive_call(id: &str, name: &str, input: serde_json::Value) -> Reply {
    let call = AgentToolCall {
        call_id: id.into(),
        name: name.into(),
        input,
    };
    reply("", vec![call], MILLION)
}

#[test]
fn a_turn_that_waited_for_approval_counts_once_towards_the_limit() {
    let home = expensive_home();
    let write = json!({ "path": "note.txt", "content": "x" });
    let adapter = ScriptedAdapter::new(vec![
        expensive_call("write", "workspace.write_file", write),
        reply("done", Vec::new(), MILLION),
    ]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    runtime
        .set_conversation_cost_limit_usd(&id, Some(7.0))
        .unwrap();
    runtime.run_conversation_prompt(&id, "go").unwrap();
    let waiting = runtime
        .conversation_pending_approvals(&id)
        .unwrap()
        .remove(0);
    let decision = waiting.decision(PermissionDecisionKind::Approved);
    runtime
        .submit_conversation_approval(&id, &waiting.request.turn_id, vec![decision])
        .unwrap();
    drop(runtime);

    let runtime = open_expensive(home.path(), &adapter);
    runtime
        .run_conversation_prompt(&id, "go")
        .expect("$6 are spent");
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$9 are spent");
}

#[test]
fn replaced_replies_still_count_towards_the_limit_and_copied_ones_do_not() {
    let home = expensive_home();
    let adapter = ScriptedAdapter::new(vec![reply("done", Vec::new(), MILLION)]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    runtime.regenerate_last_reply(&id).unwrap();
    let fork = runtime.fork_conversation(&id, None).unwrap().id;
    for (id, limit) in [(&id, 5.0), (&fork, 2.0)] {
        runtime
            .set_conversation_cost_limit_usd(id, Some(limit))
            .unwrap();
    }
    drop(runtime);

    let runtime = open_expensive(home.path(), &adapter);
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$6 are spent");
    runtime
        .run_conversation_prompt(&fork, "go")
        .expect("the fork spent nothing");
    runtime
        .run_conversation_prompt(&fork, "go")
        .expect_err("$3 are spent");
}

#[test]
fn a_subagent_adds_to_what_was_spent_before_a_restart() {
    let home = expensive_home();
    let adapter = ScriptedAdapter::new(vec![reply("done", Vec::new(), MILLION)]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    runtime
        .set_conversation_cost_limit_usd(&id, Some(5.0))
        .unwrap();
    runtime.run_conversation_prompt(&id, "go").unwrap();
    drop(runtime);

    let runtime = open_expensive(home.path(), &adapter);
    let request = SubagentSpawnRequest {
        prompt: Some("look".into()),
        ..Default::default()
    };
    runtime.spawn_subagent(&id, request).unwrap();
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$6 are spent");
    assert_eq!(adapter.requests().len(), 2);
}

#[test]
fn a_subagent_stays_within_the_limit_when_its_conversation_is_compacted() {
    let home = expensive_home();
    let adapter = ScriptedAdapter::new(vec![text("done")]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    for _ in 0..4 {
        runtime.run_conversation_prompt(&id, "go").unwrap();
    }
    runtime
        .set_conversation_cost_limit_usd(&id, Some(2.0))
        .unwrap();
    let before = adapter.requests().len();
    let (started, runs) = std::sync::mpsc::channel();
    let (go_on, compacted) = std::sync::mpsc::channel::<()>();
    adapter.set_script(move |_| {
        let _ = started.send(());
        let _ = compacted.recv();
        expensive_call("look", "workspace.list_dir", json!({ "path": "." }))
    });

    std::thread::scope(|scope| {
        scope.spawn(|| {
            let request = SubagentSpawnRequest {
                prompt: Some("look".into()),
                max_steps: Some(3),
                ..Default::default()
            };
            runtime.spawn_subagent(&id, request)
        });
        runs.recv().unwrap();
        let options = ContextCompactionOptions {
            use_model_summary: false,
            ..Default::default()
        };
        let report = runtime
            .compact_conversation_session_with_options(&id, options)
            .unwrap();
        assert!(report.compacted);
        drop(go_on);
    });

    assert_eq!(adapter.requests().len() - before, 1);
}

#[test]
fn spending_that_cannot_be_read_stops_only_runs_with_a_limit() {
    let home = expensive_home();
    // Costs $3 without filling the context, which would be compacted.
    let long_answer = AgentUsage::new(0, 200_000);
    let adapter = ScriptedAdapter::new(vec![reply("done", Vec::new(), long_answer)]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    let replaced = runtime.ensure_conversation_session(&id).unwrap().session_id;
    runtime.regenerate_last_reply(&id).unwrap();
    drop(runtime);

    let db = rusqlite::Connection::open(home.path().join("agent/sessions.sqlite3")).unwrap();
    let edit = |change: &str| {
        let update = format!(
            "UPDATE agent_sessions SET payload_json = {change} WHERE session_id = '{replaced}'"
        );
        assert_eq!(db.execute(&update, []).unwrap(), 1);
    };
    edit("'?' || payload_json");
    db.execute("DELETE FROM session_summaries", []).unwrap();
    let runtime = open_expensive(home.path(), &adapter);
    let limit = |limit| {
        runtime
            .set_conversation_cost_limit_usd(&id, Some(limit))
            .unwrap();
    };
    runtime
        .run_conversation_prompt(&id, "go")
        .expect("no limit is set");
    limit(50.0);
    let error = runtime.run_conversation_prompt(&id, "go").unwrap_err();
    assert!(
        error.to_string().contains("取消费用上限后可以继续"),
        "{error}"
    );
    assert_eq!(adapter.requests().len(), 3);

    edit("substr(payload_json, 2)");
    limit(9.0);
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$9 are spent");
    limit(9.5);
    runtime
        .run_conversation_prompt(&id, "go")
        .expect("$9 are spent");
}

#[test]
fn a_run_without_a_provider_does_not_reset_what_was_spent() {
    let home = expensive_home();
    let adapter = ScriptedAdapter::new(vec![reply("done", Vec::new(), MILLION)]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    runtime
        .set_conversation_cost_limit_usd(&id, Some(2.0))
        .unwrap();
    drop(runtime);
    // Logs of older versions have a price only once there is a provider.
    support::forget_answering_models(home.path());

    let runtime = open(home.path(), None, Vec::new());
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("there is no provider");
    let engine = runtime.engine();
    engine
        .upsert_provider(adapter.config("primary", "claude-sonnet-4"))
        .unwrap();
    engine.set_default_provider("primary").unwrap();
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$3 are spent");
    assert_eq!(adapter.requests().len(), 1);
}

#[test]
fn another_model_does_not_change_what_was_spent() {
    let home = expensive_home();
    let adapter = ScriptedAdapter::new(vec![reply("done", Vec::new(), MILLION)]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    drop(runtime);

    // Cheaper, without a price, and more expensive.
    for model in ["deepseek-chat", "house-model", "claude-opus-4-6"] {
        let runtime = open_expensive(home.path(), &adapter);
        runtime
            .set_conversation_model_override(&id, Some(model))
            .unwrap();
        runtime
            .set_conversation_cost_limit_usd(&id, Some(3.0))
            .unwrap();
        runtime
            .run_conversation_prompt(&id, "go")
            .expect_err("$3 are spent");
    }
    let runtime = open_expensive(home.path(), &adapter);
    runtime
        .set_conversation_cost_limit_usd(&id, Some(3.5))
        .unwrap();
    runtime
        .run_conversation_prompt(&id, "go")
        .expect("only $3 are spent");
}

#[test]
fn a_turn_that_the_limit_stopped_still_counts_after_a_restart() {
    let home = expensive_home();
    let look = || expensive_call("look", "workspace.list_dir", json!({ "path": "." }));
    let adapter = ScriptedAdapter::with_script(move |_| look());
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    runtime
        .set_conversation_cost_limit_usd(&id, Some(5.0))
        .unwrap();
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$6 are spent");
    drop(runtime);

    let runtime = open_expensive(home.path(), &adapter);
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$6 are spent");
    assert_eq!(adapter.requests().len(), 2);
}

#[test]
fn a_turn_that_fails_after_an_approval_counts_what_it_used_since() {
    let home = expensive_home();
    let write = json!({ "path": "note.txt", "content": "x" });
    let adapter = ScriptedAdapter::new(vec![
        expensive_call("write", "workspace.write_file", write),
        expensive_call("look", "workspace.list_dir", json!({ "path": "." })),
        refused(),
    ]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    runtime.run_conversation_prompt(&id, "go").unwrap();
    let waiting = runtime
        .conversation_pending_approvals(&id)
        .unwrap()
        .remove(0);
    let decision = waiting.decision(PermissionDecisionKind::Approved);
    runtime
        .submit_conversation_approval(&id, &waiting.request.turn_id, vec![decision])
        .unwrap_err();
    drop(runtime);

    adapter.set_script(|_| text("done"));
    let runtime = open_expensive(home.path(), &adapter);
    let run_with_limit = |limit| {
        runtime
            .set_conversation_cost_limit_usd(&id, Some(limit))
            .unwrap();
        runtime.run_conversation_prompt(&id, "go")
    };
    run_with_limit(6.0).expect_err("$6 are spent");
    run_with_limit(6.1).expect("only $6 are spent");
}

#[test]
fn a_cancelled_turn_still_counts_after_a_restart() {
    let home = expensive_home();
    let adapter = ScriptedAdapter::new(vec![text("done")]);
    let runtime = std::sync::Arc::new(open_expensive(home.path(), &adapter));
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    let (weak, chat) = (std::sync::Arc::downgrade(&runtime), id.clone());
    let mut asked = 0;
    adapter.set_script(move |_| {
        asked += 1;
        if asked == 1 {
            return expensive_call("look", "workspace.list_dir", json!({ "path": "." }));
        }
        let runtime = weak.upgrade().unwrap();
        runtime.interrupt_conversation(&chat).unwrap();
        refused()
    });
    let error = runtime.run_conversation_prompt(&id, "go").unwrap_err();
    assert!(
        matches!(error, lilia_harness::HarnessError::Cancelled { .. }),
        "{error}"
    );
    // Waits for the script, which holds the runtime.
    adapter.set_script(|_| text("done"));
    drop(runtime);
    support::wait_until_released(home.path());

    let runtime = open_expensive(home.path(), &adapter);
    runtime
        .set_conversation_cost_limit_usd(&id, Some(3.0))
        .unwrap();
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$3 are spent");
}

#[test]
fn summaries_for_compaction_count_towards_the_limit() {
    let home = expensive_home();
    // Costs $3 without filling the context, which would be compacted.
    let long_answer = AgentUsage::new(0, 200_000);
    let adapter = ScriptedAdapter::new(vec![reply("done", Vec::new(), long_answer)]);
    let runtime = open_expensive(home.path(), &adapter);
    let id = runtime.create_conversation(None, "Budget").unwrap().id;
    let limit = |runtime: &LiliaHarnessRuntime, limit| {
        runtime
            .set_conversation_cost_limit_usd(&id, Some(limit))
            .unwrap();
    };
    for _ in 0..3 {
        runtime.run_conversation_prompt(&id, "go").unwrap();
    }
    limit(&runtime, 9.0);
    let options = ContextCompactionOptions {
        keep_recent_turns: 1,
        ..Default::default()
    };
    let error = runtime
        .compact_conversation_session_with_options(&id, options.clone())
        .unwrap_err();
    assert!(error.to_string().contains("费用上限"), "{error}");
    assert_eq!(adapter.requests().len(), 3);

    limit(&runtime, 12.0);
    let report = runtime
        .compact_conversation_session_with_options(&id, options)
        .unwrap();
    assert!(report.compacted);
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$12 are spent");
    drop(runtime);

    let runtime = open_expensive(home.path(), &adapter);
    runtime
        .run_conversation_prompt(&id, "go")
        .expect_err("$12 are spent");
    limit(&runtime, 12.5);
    runtime
        .run_conversation_prompt(&id, "go")
        .expect("only $12 are spent");
}

#[test]
fn image_files_read_by_the_agent_reach_only_models_that_accept_images() {
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(
        workspace.path().join("shot.png"),
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR",
    )
    .expect("png");
    for (model, expects_image) in [("gpt-4o", true), ("deepseek-chat", false)] {
        let home = tempfile::tempdir().expect("home");
        let adapter = ScriptedAdapter::new(vec![
            tool_call(
                "call-1",
                "workspace.read_file",
                json!({ "path": "shot.png" }),
            ),
            text("seen"),
        ]);
        let runtime = open(
            home.path(),
            Some(workspace.path()),
            vec![adapter.config("primary", model)],
        );
        let conversation = runtime.create_conversation(None, "Vision").expect("task");
        runtime
            .run_conversation_prompt(&conversation.id, "look")
            .expect("run");
        let requests = adapter.requests();
        let messages = &requests[1].request.messages;
        let tool_index = messages
            .iter()
            .position(|message| message.role == AgentRole::Tool)
            .expect("tool result");
        let follows_with_image = messages.get(tool_index + 1).is_some_and(|message| {
            message.role == AgentRole::User
                && message
                    .parts
                    .iter()
                    .any(|part| matches!(part, AgentContentPart::Image { .. }))
        });
        assert_eq!(follows_with_image, expects_image, "{model}");
    }
}

#[test]
fn mode_override_applies_to_one_conversation_only() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(
        home.path(),
        Some(workspace.path()),
        vec![adapter.config("primary", "model-a")],
    );
    let pinned = runtime.create_conversation(None, "Pinned").expect("task");
    let plain = runtime.create_conversation(None, "Plain").expect("task");
    runtime
        .set_conversation_mode_override(&pinned.id, Some(LiliaMode::Minimal))
        .expect("override");
    runtime
        .run_conversation_prompt(&pinned.id, "hi")
        .expect("pinned");
    runtime
        .run_conversation_prompt(&plain.id, "hi")
        .expect("plain");
    runtime
        .set_conversation_mode_override(&pinned.id, None)
        .expect("clear");
    runtime
        .run_conversation_prompt(&pinned.id, "hi")
        .expect("cleared");

    let can_write: Vec<bool> = adapter
        .requests()
        .iter()
        .map(|request| {
            request
                .tools
                .iter()
                .any(|tool| tool.name == "workspace.write_file")
        })
        .collect();
    assert_eq!(can_write, vec![false, true, true]);
}

#[cfg(unix)]
#[test]
fn stop_hook_feedback_continues_a_turn_resumed_from_approval() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let marker = workspace.path().join("asked");
    let adapter = ScriptedAdapter::new(vec![
        tool_call(
            "call-1",
            "workspace.write_file",
            json!({ "path": "a.txt", "content": "a" }),
        ),
        text("done too early"),
        text("finished the rest"),
    ]);
    let runtime = open(
        home.path(),
        Some(workspace.path()),
        vec![adapter.config("primary", "model-a")],
    );
    let script = format!(
        r#"if [ -e '{0}' ]; then echo '{{}}'; else touch '{0}'; echo '{{"decision":"deny","reason":"tests still missing"}}'; fi"#,
        marker.display()
    );
    let rule: HookRule = serde_json::from_value(json!({
        "id": "keep-going",
        "event": "Stop",
        "command": "sh",
        "args": ["-c", script],
    }))
    .expect("rule");
    runtime
        .window_settings()
        .upsert_hook(HookScope::Global, rule)
        .expect("save hook");

    let conversation = runtime
        .create_conversation(None, "Stop hook")
        .expect("task");
    let waiting = runtime
        .run_conversation_prompt(&conversation.id, "write")
        .expect("run");
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    let pending = &waiting.pending_approvals[0];
    let resumed = runtime
        .submit_conversation_approval(
            &conversation.id,
            &pending.turn_id,
            vec![PermissionDecision {
                session_id: pending.session_id.clone(),
                turn_id: pending.turn_id.clone(),
                action_id: pending.action_id.clone(),
                version: pending.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .expect("resume");
    assert_eq!(resumed.status, AgentRunStatus::Completed);
    let requests = adapter.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[2]
            .request
            .messages
            .iter()
            .any(|message| message.content.contains("tests still missing"))
    );
}

#[test]
fn automation_cost_limit_applies_to_each_run_separately() {
    let home = tempfile::tempdir().expect("home");
    let adapter = ScriptedAdapter::with_script(|_| {
        reply(
            "",
            vec![AgentToolCall {
                call_id: "todo".into(),
                name: "todo.write".into(),
                input: json!({ "todos": [] }),
            }],
            AgentUsage::new(1_000_000, 0),
        )
    });
    let runtime = open(
        home.path(),
        None,
        vec![adapter.config("primary", "claude-sonnet-4")],
    );
    let conversation = runtime.create_conversation(None, "Nightly").expect("task");
    let automation = runtime
        .save_automation(SaveAutomationInput {
            name: "nightly".into(),
            prompt: "loop".into(),
            interval_secs: 3_600,
            conversation_id: Some(conversation.id.as_str().into()),
            cost_limit_cents: Some(500),
            enabled: true,
            ..Default::default()
        })
        .expect("automation");

    for run in 1..=2 {
        let record = runtime.run_automation_now(&automation.id).expect("run");
        assert_eq!(record.status, ProductWorkflowRunStatus::Waiting);
        // Every request costs $3, so the second one crosses the $5 limit.
        assert_eq!(adapter.requests().len(), run * 2);
        let run = WorkflowRunId::new(record.run_id).expect("run id");
        runtime.turn_executor().cancel_run(&run).expect("end");
    }
}

#[test]
fn a_context_that_no_summary_makes_smaller_loses_no_message() {
    let home = tempfile::tempdir().expect("home");
    let large = reply("done", Vec::new(), AgentUsage::new(1_000_000, 5));
    let adapter = ScriptedAdapter::new(vec![large]);
    let runtime = open(
        home.path(),
        None,
        vec![adapter.config("primary", "scripted-model")],
    );
    let conversation = runtime.create_conversation(None, "Large").expect("task").id;
    let say = |prompt: &str| {
        let run = runtime.run_conversation_prompt(&conversation, prompt);
        assert_eq!(run.expect("run").status, AgentRunStatus::Completed);
        let messages = runtime.conversation_messages(&conversation);
        let messages = messages.expect("messages").into_iter();
        messages
            .filter(|message| matches!(message.role, AgentRole::User | AgentRole::Assistant))
            .map(|message| message.content)
            .collect::<Vec<_>>()
    };
    let mut expected = Vec::new();
    for number in 0..5 {
        let prompt = format!("question {number}");
        expected.extend([prompt.clone(), "done".to_owned()]);
        assert_eq!(say(&prompt), expected);
    }
}
