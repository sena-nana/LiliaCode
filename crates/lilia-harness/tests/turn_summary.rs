#![cfg(unix)]

mod support;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_harness::{
    CheckKind, CheckOutcome, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, ProductConversation, TestCount, TurnSummary, estimate_usage_cost_usd,
};
use mutsuki_agent_contracts::{
    AgentUsage, PermissionDecision, PermissionDecisionKind, ProtocolError, ProtocolErrorClass,
};
use serde_json::json;
use support::{Reply, ScriptedAdapter, text, tool_call};

const PRICED_MODEL: &str = "deepseek-chat";

struct Fixture {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
}

fn open(
    home: &Path,
    workspace: &Path,
    adapter: &Arc<ScriptedAdapter>,
    model: &str,
) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.to_path_buf()),
            providers: vec![adapter.config("scripted", model)],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open harness")
}

impl Fixture {
    fn new() -> Self {
        Self::with_model(PRICED_MODEL)
    }

    fn with_model(model: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(workspace.path())
                .status()
                .unwrap()
                .success()
        );
        write(workspace.path(), ".gitignore", "build/\n");
        write(workspace.path(), "a.txt", "one\ntwo\nthree\n");
        // Stands in for a test runner: `./pytest <exit code> <summary line>`.
        write(
            workspace.path(),
            "pytest",
            "#!/bin/sh\necho \"$2\"\nexit $1\n",
        );
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            workspace.path().join("pytest"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let adapter = ScriptedAdapter::new(vec![text("ok")]);
        let runtime = open(home.path(), workspace.path(), &adapter, model);
        Self {
            home,
            workspace,
            adapter,
            runtime,
        }
    }

    fn conversation(&self, mode: LiliaPermissionMode) -> ProductConversation {
        let conversation = self.runtime.create_conversation(None, "summary").unwrap();
        self.runtime
            .set_conversation_lilia_permission_mode(&conversation.id, mode)
            .unwrap();
        conversation
    }

    fn script(&self, replies: Vec<Reply>) {
        let mut replies = replies.into_iter();
        self.adapter
            .set_script(move |_| replies.next().unwrap_or_else(|| text("done")));
    }

    fn turn(&self, conversation: &ProductConversation, replies: Vec<Reply>) {
        self.script(replies);
        self.runtime
            .run_conversation_prompt(&conversation.id, "go")
            .expect("run turn");
    }

    /// Runs one turn in a new conversation and returns what it left behind.
    fn single_turn(&self, replies: Vec<Reply>) -> TurnSummary {
        let conversation = self.conversation(LiliaPermissionMode::Bypass);
        self.turn(&conversation, replies);
        self.only_summary(&conversation)
    }

    fn only_summary(&self, conversation: &ProductConversation) -> TurnSummary {
        let mut summaries = self.runtime.turn_summaries(&conversation.id).unwrap();
        assert_eq!(summaries.len(), 1);
        summaries.pop_first().unwrap().1
    }
}

fn write(root: &Path, path: &str, content: &str) {
    std::fs::write(root.join(path), content).unwrap();
}

fn write_call(path: &str, content: &str) -> Reply {
    tool_call(
        &format!("write-{path}"),
        "workspace.write_file",
        json!({ "path": path, "content": content }),
    )
}

fn shell_call(id: &str, script: &str) -> Reply {
    tool_call(
        id,
        "terminal.exec",
        json!({ "program": "sh", "args": ["-c", script] }),
    )
}

#[test]
fn a_summary_needs_a_change_or_a_command() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(LiliaPermissionMode::Bypass);
    fixture.turn(&conversation, Vec::new());
    assert!(
        fixture
            .runtime
            .turn_summaries(&conversation.id)
            .unwrap()
            .is_empty()
    );

    let summary = fixture.single_turn(vec![shell_call("list", "ls")]);
    assert_eq!((summary.files_changed, summary.checks.len()), (0, 0));
}

#[test]
fn changes_todos_and_cost_of_the_turn_are_recorded() {
    let fixture = Fixture::new();
    let summary = fixture.single_turn(vec![
        write_call("a.txt", "one\nTWO\nthree\nfour\n"),
        write_call("new.txt", "hello\n"),
        shell_call("ignored", "mkdir -p build && echo x > build/out"),
        tool_call(
            "todo",
            "todo.write",
            json!({ "todos": [
                { "content": "done already", "status": "completed" },
                { "content": "still open", "status": "in_progress" },
            ] }),
        ),
    ]);
    assert_eq!(
        (
            summary.files_changed,
            summary.added_lines,
            summary.removed_lines
        ),
        (2, 3, 1)
    );
    assert_eq!(summary.unfinished_todos, ["still open"]);
    assert!(summary.cost_usd.is_some_and(|cost| cost > 0.0));

    let unpriced = Fixture::with_model("private-model");
    let summary = unpriced.single_turn(vec![write_call("a.txt", "x\n")]);
    assert_eq!(summary.cost_usd, None);
}

#[test]
fn the_cost_of_a_turn_has_every_step_of_its_subagents_on_the_model_they_used() {
    let fixture = Fixture::new();
    let model = "claude-sonnet-4-6";
    let conversation = fixture.conversation(LiliaPermissionMode::Bypass);
    fixture
        .runtime
        .set_conversation_model_override(&conversation.id, Some(model))
        .unwrap();
    fixture.turn(
        &conversation,
        vec![
            tool_call("spawn", "subagent.spawn", json!({ "prompt": "look" })),
            tool_call("look", "workspace.list_dir", json!({ "path": "." })),
            text("seen"),
            write_call("a.txt", "x\n"),
        ],
    );
    assert_eq!(fixture.adapter.requests().len(), 5);

    let cost = fixture.only_summary(&conversation).cost_usd.unwrap();
    let used = AgentUsage::new(3 * 12 + 2 * 10, 3 * 6 + 2 * 5);
    let expected = estimate_usage_cost_usd(Some(model), &used);
    assert!((cost - expected).abs() < 1e-9, "{cost} is not {expected}");
}

#[test]
fn a_turn_that_went_on_with_another_model_costs_what_both_did() {
    let fixture = Fixture::new();
    let (first, second) = ("claude-sonnet-4-6", "claude-opus-4-6");
    let conversation = fixture.conversation(LiliaPermissionMode::Ask);
    let id = &conversation.id;
    let use_model = |model| {
        fixture
            .runtime
            .set_conversation_model_override(id, Some(model))
            .unwrap();
    };
    use_model(first);
    fixture.turn(&conversation, vec![write_call("a.txt", "x\n")]);
    use_model(second);
    let waiting = fixture
        .runtime
        .conversation_pending_approvals(id)
        .unwrap()
        .remove(0);
    let decision = waiting.decision(PermissionDecisionKind::Approved);
    fixture
        .runtime
        .submit_conversation_approval(id, &waiting.request.turn_id, vec![decision])
        .unwrap();

    let cost = fixture.only_summary(&conversation).cost_usd.unwrap();
    let expected = estimate_usage_cost_usd(Some(first), &AgentUsage::new(12, 6))
        + estimate_usage_cost_usd(Some(second), &AgentUsage::new(10, 5));
    assert!((cost - expected).abs() < 1e-9, "{cost} is not {expected}");
}

#[test]
fn the_result_stays_fixed_when_a_later_turn_or_a_restart_follows() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(LiliaPermissionMode::Bypass);
    fixture.turn(&conversation, vec![write_call("a.txt", "one\n")]);
    let first = fixture.only_summary(&conversation);
    fixture.turn(
        &conversation,
        vec![write_call("a.txt", "one\ntwo\nthree\n")],
    );
    write(fixture.workspace.path(), "a.txt", "changed by hand\n");

    let Fixture {
        home,
        workspace,
        adapter,
        runtime,
    } = fixture;
    let before = runtime.turn_summaries(&conversation.id).unwrap();
    drop(runtime);
    let reopened = open(home.path(), workspace.path(), &adapter, PRICED_MODEL);
    let after = reopened.turn_summaries(&conversation.id).unwrap();
    assert_eq!(after, before);
    assert_eq!(after[&first.turn_id], first);
    assert_eq!((first.added_lines, first.removed_lines), (0, 2));
}

#[test]
fn results_come_from_exit_codes_and_a_failure_stays_visible() {
    let fixture = Fixture::new();
    let summary = fixture.single_turn(vec![
        shell_call("fail", "./pytest 1 '1 failed, 3 passed in 0.1s'"),
        shell_call("pass", "cd . && ./pytest 0 '4 passed in 0.1s'"),
        shell_call("hidden", "./pytest 1 '9 passed in 0.1s' || true"),
        tool_call(
            "missing",
            "terminal.exec",
            json!({ "program": "./missing/pytest", "args": [] }),
        ),
        text("All tests pass."),
    ]);
    let results: Vec<_> = summary
        .checks
        .iter()
        .map(|check| (check.kind, check.outcome, check.count))
        .collect();
    let count = |passed, failed| Some(TestCount { passed, failed });
    assert_eq!(
        results,
        [
            (CheckKind::Tests, CheckOutcome::Failed, count(3, 1)),
            (CheckKind::Tests, CheckOutcome::Passed, count(4, 0)),
            (CheckKind::Tests, CheckOutcome::Unknown, None),
        ]
    );
}

#[test]
fn a_repeated_command_reports_its_newest_result() {
    let fixture = Fixture::new();
    let run = |id| shell_call(id, ". ./code; ./pytest $CODE");
    let summary = fixture.single_turn(vec![
        write_call("code", "CODE=1\n"),
        run("first"),
        write_call("code", "CODE=0\n"),
        run("second"),
    ]);
    assert_eq!(summary.checks.len(), 1);
    assert_eq!(summary.checks[0].outcome, CheckOutcome::Passed);
}

#[test]
fn failed_and_interrupted_turns_keep_what_they_did() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(LiliaPermissionMode::Bypass);
    fixture.script(vec![
        write_call("a.txt", "one\n"),
        Err(ProtocolError {
            code: "model.rejected".into(),
            message: "rejected".into(),
            class: ProtocolErrorClass::NonRetryable,
            retry_after_ms: None,
        }),
    ]);
    assert!(
        fixture
            .runtime
            .run_conversation_prompt(&conversation.id, "go")
            .is_err()
    );
    let failed = fixture.only_summary(&conversation);
    assert_eq!((failed.files_changed, failed.cost_usd), (1, None));

    let conversation = fixture.conversation(LiliaPermissionMode::Bypass);
    fixture.script(vec![shell_call(
        "slow",
        "touch started && sleep 30 && ./pytest 0",
    )]);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| {
            fixture
                .runtime
                .run_conversation_prompt(&conversation.id, "go")
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while !fixture.workspace.path().join("started").exists() {
            assert!(Instant::now() < deadline, "the command did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        fixture
            .runtime
            .interrupt_conversation(&conversation.id)
            .unwrap();
        let _ = turn.join().unwrap();
    });
    let interrupted = fixture.only_summary(&conversation);
    assert_eq!(interrupted.checks.len(), 1);
    assert_eq!(interrupted.checks[0].outcome, CheckOutcome::Unfinished);
    assert_eq!(interrupted.cost_usd, None);
}

#[test]
fn a_turn_that_waits_for_approval_is_summed_up_once_it_ends() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(LiliaPermissionMode::Ask);
    fixture.turn(
        &conversation,
        vec![shell_call("ask", "./pytest 0 '4 passed in 0.1s'")],
    );
    assert!(
        fixture
            .runtime
            .turn_summaries(&conversation.id)
            .unwrap()
            .is_empty()
    );
    let pending = fixture
        .runtime
        .conversation_pending_approvals(&conversation.id)
        .unwrap();
    fixture
        .runtime
        .submit_conversation_approval(
            &conversation.id,
            &pending[0].request.turn_id,
            vec![PermissionDecision {
                session_id: pending[0].request.session_id.clone(),
                turn_id: pending[0].request.turn_id.clone(),
                action_id: pending[0].request.action_id.clone(),
                version: pending[0].request.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .unwrap();
    let summary = fixture.only_summary(&conversation);
    assert_eq!(summary.checks[0].outcome, CheckOutcome::Passed);
}

#[test]
fn subagent_work_counts_for_the_parent_turn() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(LiliaPermissionMode::Bypass);
    let mut parent = vec![tool_call(
        "spawn",
        "subagent.spawn",
        json!({ "tasks": [{ "prompt": "write the file" }] }),
    )]
    .into_iter();
    let mut child = vec![
        write_call("child.txt", "from child\n"),
        shell_call("child-test", "./pytest 1 '1 failed in 0.1s'"),
    ]
    .into_iter();
    fixture.adapter.set_script(move |request| {
        let messages = serde_json::to_string(&request.request.messages).unwrap();
        let next = if messages.contains("child subagent") {
            child.next()
        } else {
            parent.next()
        };
        next.unwrap_or_else(|| text("done"))
    });
    fixture
        .runtime
        .run_conversation_prompt(&conversation.id, "go")
        .expect("run turn");
    let summary = fixture.only_summary(&conversation);
    assert_eq!((summary.files_changed, summary.added_lines), (1, 1));
    assert_eq!(summary.checks[0].outcome, CheckOutcome::Failed);
}

#[test]
fn a_fork_takes_along_only_the_turns_it_contains() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation(LiliaPermissionMode::Bypass);
    fixture.turn(&conversation, vec![shell_call("one", "./pytest 0")]);
    let first = fixture.only_summary(&conversation);
    fixture.turn(&conversation, vec![write_call("a.txt", "one\n")]);
    let fork = fixture
        .runtime
        .fork_conversation(&conversation.id, Some(0))
        .unwrap();
    assert_eq!(fixture.only_summary(&fork), first);
}
