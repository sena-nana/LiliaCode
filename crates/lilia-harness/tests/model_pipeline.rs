mod support;

use std::path::Path;

use lilia_harness::{
    AgentRunStatus, HookRule, HookScope, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaProviderConfig, PermissionDecision, PermissionDecisionKind, ProductWorkflowRunStatus,
    SaveAutomationInput,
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
        assert_eq!(record.status, ProductWorkflowRunStatus::Failed);
        // Every request costs $3, so the second one crosses the $5 limit.
        assert_eq!(adapter.requests().len(), run * 2);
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
