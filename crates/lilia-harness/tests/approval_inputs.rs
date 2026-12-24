#![cfg(unix)]

//! An approval is decided on the input that will run, whatever call ids the provider sends.

mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRunResult, AgentRunStatus, ApprovalAnswer, HookEvent, HookRule, HookScope,
    LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode, PendingApproval,
    PermissionDecision, PermissionDecisionKind, PermissionRule, PermissionRuleAction,
    RemoteCommandHandler, SaveAutomationInput, approve_plan_resolution,
};
use lilia_plugin_remote::RemoteError;
use mutsuki_agent_contracts::{
    AgentEvent, AgentRole, AgentToolCall, AgentUsage, InteractionResolution,
};
use serde_json::{Value, json};
use support::{Reply, ScriptedAdapter, reply, text, tool_call};

struct Fixture {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
    conversation: ConversationId,
}

fn open(
    mode: LiliaMode,
    home: &Path,
    workspace: &Path,
    adapter: &Arc<ScriptedAdapter>,
) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        mode,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.to_path_buf()),
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open harness")
}

impl Fixture {
    fn new(permission_mode: LiliaPermissionMode, replies: Vec<Reply>) -> Self {
        Self::with_mode(LiliaMode::Standard, permission_mode, replies)
    }

    fn with_mode(
        mode: LiliaMode,
        permission_mode: LiliaPermissionMode,
        replies: Vec<Reply>,
    ) -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("keep.txt"), "x").unwrap();
        let adapter = ScriptedAdapter::new(replies);
        let runtime = open(mode, home.path(), workspace.path(), &adapter);
        let conversation = runtime.create_conversation(None, "approvals").unwrap().id;
        runtime
            .set_conversation_lilia_permission_mode(&conversation, permission_mode)
            .unwrap();
        Self {
            home,
            workspace,
            adapter,
            runtime,
            conversation,
        }
    }

    fn rule(&self, command: &str, action: PermissionRuleAction) {
        self.runtime
            .upsert_permission_rule(PermissionRule {
                id: format!("rule-{command}"),
                tool: "terminal.exec".into(),
                command_prefix: Some(command.into()),
                path_glob: None,
                action,
                enabled: true,
            })
            .unwrap();
    }

    fn permission_hook(&self, tool: &str, answer: Value, enabled: bool) {
        self.permission_script(tool, format!("cat >/dev/null; echo '{answer}'"), enabled);
    }

    fn hook(&self, event: HookEvent, tool: &str, answer: Value) {
        self.script(
            event,
            tool,
            format!("cat >/dev/null; echo '{answer}'"),
            true,
        );
    }

    fn permission_script(&self, tool: &str, script: String, enabled: bool) {
        self.script(HookEvent::PermissionRequest, tool, script, enabled);
    }

    fn script(&self, event: HookEvent, tool: &str, script: String, enabled: bool) {
        self.runtime
            .window_settings()
            .upsert_hook(
                HookScope::Global,
                HookRule {
                    id: "permission".into(),
                    event,
                    matcher: Some(tool.into()),
                    command: "sh".into(),
                    args: vec!["-c".into(), script],
                    enabled,
                    ..Default::default()
                },
            )
            .unwrap();
    }

    fn prompt(&self) -> AgentRunResult {
        self.runtime
            .run_conversation_prompt(&self.conversation, "go")
            .unwrap()
    }

    fn answer(&self, decision: PermissionDecisionKind) -> AgentRunResult {
        let pending = self.pending().remove(0);
        self.submit(vec![pending.decision(decision)])
    }

    fn restart(&mut self) {
        // The old runtime has to let go of the home first.
        let elsewhere = tempfile::tempdir().unwrap();
        let mode = LiliaMode::Standard;
        self.runtime = open(mode, elsewhere.path(), elsewhere.path(), &self.adapter);
        self.runtime = open(mode, self.home.path(), self.workspace.path(), &self.adapter);
    }

    fn pending(&self) -> Vec<PendingApproval> {
        self.runtime
            .conversation_pending_approvals(&self.conversation)
            .unwrap()
    }

    fn phone(&self, mut request: Value) -> Result<Value, RemoteError> {
        request["taskId"] = json!(self.conversation.as_str());
        self.runtime.remote_handler().handle("phone", request)
    }

    fn phone_list(&self) -> Vec<Value> {
        let list = self.phone(json!({ "type": "interaction.pending.read" }));
        list.unwrap()["interactions"].as_array().unwrap().clone()
    }

    fn phone_answer(&self, request_id: &Value, action: &str) -> Result<Value, RemoteError> {
        self.phone(json!({
            "type": "interaction.respond",
            "requestId": request_id,
            "result": { "action": action }
        }))
    }

    fn submit(&self, decisions: Vec<PermissionDecision>) -> AgentRunResult {
        let turn_id = decisions[0].turn_id.clone();
        self.runtime
            .submit_conversation_approval(&self.conversation, &turn_id, decisions)
            .unwrap()
    }

    /// Has the waiting approval decided again, with no answer from a person.
    fn look_again(&self) -> AgentRunResult {
        let turn_id = self.pending().remove(0).request.turn_id;
        self.runtime
            .submit_conversation_approval(&self.conversation, &turn_id, Vec::new())
            .unwrap()
    }

    fn undo_only_turn(&self) {
        let checkpoints = self
            .runtime
            .list_conversation_checkpoints(&self.conversation)
            .unwrap();
        assert_eq!(checkpoints.len(), 1);
        self.runtime
            .restore_conversation_checkpoint(&self.conversation, &checkpoints[0].turn_id)
            .unwrap();
    }

    fn has(&self, name: &str) -> bool {
        Path::new(self.workspace.path()).join(name).exists()
    }
}

fn exec(call_id: &str, program: &str, args: &[&str]) -> Reply {
    tool_call(call_id, "terminal.exec", command(program, args))
}

fn command(program: &str, args: &[&str]) -> Value {
    json!({ "program": program, "args": args })
}

#[test]
fn a_repeated_call_id_does_not_carry_over_an_earlier_approval() {
    use LiliaPermissionMode::{Ask, Bypass};
    use PermissionRuleAction as Rule;

    for (label, mode, rules, second_id, expected) in [
        (
            "bypass, new id",
            Bypass,
            vec![],
            "call_1",
            AgentRunStatus::WaitingApproval,
        ),
        (
            "bypass, repeated id",
            Bypass,
            vec![],
            "call_0",
            AgentRunStatus::WaitingApproval,
        ),
        (
            "allow rule, new id",
            Ask,
            vec![("ls", Rule::Allow)],
            "call_1",
            AgentRunStatus::WaitingApproval,
        ),
        (
            "allow rule, repeated id",
            Ask,
            vec![("ls", Rule::Allow)],
            "call_0",
            AgentRunStatus::WaitingApproval,
        ),
        (
            "ask rule, repeated id",
            Bypass,
            vec![("rm", Rule::Ask)],
            "call_0",
            AgentRunStatus::WaitingApproval,
        ),
        (
            "deny rule, repeated id",
            Bypass,
            vec![("rm", Rule::Deny)],
            "call_0",
            AgentRunStatus::Completed,
        ),
    ] {
        let fixture = Fixture::new(
            mode,
            vec![
                exec("call_0", "ls", &[]),
                text("listed"),
                exec(second_id, "rm", &["-rf", "keep.txt"]),
                text("done"),
            ],
        );
        for (command, action) in rules {
            fixture.rule(command, action);
        }

        assert_eq!(
            fixture.prompt().status,
            AgentRunStatus::Completed,
            "{label}"
        );
        assert_eq!(fixture.prompt().status, expected, "{label}");
        assert!(fixture.has("keep.txt"), "{label}");
    }
}

#[test]
fn bypass_still_runs_safe_calls_that_repeat_an_id_or_have_no_arguments() {
    for input in [json!({}), Value::Null] {
        let fixture = Fixture::new(
            LiliaPermissionMode::Bypass,
            vec![
                exec("call_0", "ls", &[]),
                text("listed"),
                exec("call_0", "touch", &["made.txt"]),
                text("made"),
                tool_call("call_0", "workspace.write_file", input),
                text("done"),
            ],
        );

        fixture.prompt();
        assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
        assert!(fixture.has("made.txt"));
        assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    }
}

#[test]
fn an_input_changed_by_a_hook_is_judged_instead_of_the_original() {
    use LiliaPermissionMode::{Ask, Bypass};

    let delete = command("rm", &["-rf", "keep.txt"]);
    for (label, mode, answer) in [
        ("bypass", Bypass, json!({ "modified_input": delete })),
        (
            "bypass, hook allows",
            Bypass,
            json!({ "decision": "allow", "modified_input": delete }),
        ),
        ("allow rule", Ask, json!({ "modified_input": delete })),
    ] {
        let fixture = Fixture::new(mode, vec![exec("call_0", "ls", &[]), text("done")]);
        fixture.rule("ls", PermissionRuleAction::Allow);
        fixture.permission_hook("terminal.exec", answer.clone(), true);

        assert_eq!(
            fixture.prompt().status,
            AgentRunStatus::WaitingApproval,
            "{label}"
        );
        assert!(fixture.has("keep.txt"), "{label}");

        // The changed input stays the one to judge when the approval is looked at again.
        fixture.permission_hook("terminal.exec", answer, false);
        assert_eq!(
            fixture.look_again().status,
            AgentRunStatus::WaitingApproval,
            "{label}"
        );
        assert!(fixture.has("keep.txt"), "{label}");

        // Neither does a message that the waiting turn refuses change what the approval runs.
        fixture
            .runtime
            .run_conversation_prompt(&fixture.conversation, "go")
            .unwrap_err();
        fixture.answer(PermissionDecisionKind::Approved);
        assert!(!fixture.has("keep.txt"), "{label}");
    }

    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![exec("call_0", "ls", &[]), text("done")],
    );
    fixture.permission_hook(
        "terminal.exec",
        json!({ "decision": "allow", "modified_input": command("touch", &["made.txt"]) }),
        true,
    );
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert!(fixture.has("made.txt"));
}

#[test]
fn a_hook_always_gets_the_input_of_the_model() {
    let write = json!({ "path": "f.txt", "content": "x" });
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![
            tool_call("call_0", "workspace.write_file", write),
            text("done"),
        ],
    );
    let append = r#"name=$(grep -o 'fx*\.txt' | head -n 1)
        echo "{\"modified_input\":{\"path\":\"${name%.txt}x.txt\",\"content\":\"x\"}}""#;
    fixture.permission_script("workspace.write_file", append.into(), true);

    assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
    for _ in 0..3 {
        assert_eq!(fixture.look_again().status, AgentRunStatus::WaitingApproval);
    }
    fixture.answer(PermissionDecisionKind::Approved);
    let mut written: Vec<_> = std::fs::read_dir(fixture.workspace.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with('f'))
        .collect();
    written.sort();
    assert_eq!(written, ["fx.txt"]);
}

#[test]
fn a_notice_from_a_hook_does_not_stop_the_approval() {
    use LiliaPermissionMode::{Ask, Bypass};

    let notice = json!({ "injected_message": "note" });
    let nested = json!({ "hookSpecificOutput": { "additionalContext": "note" } });
    let unknown = json!({ "permissionDecision": "later", "injected_message": "note" });
    let allow = json!({ "decision": "allow", "injected_message": "note" });
    for (mode, answer, asks) in [
        (Ask, &notice, true),
        (Ask, &nested, true),
        (Ask, &unknown, true),
        (Ask, &allow, false),
        (Bypass, &notice, false),
        (Bypass, &allow, false),
    ] {
        let label = format!("{mode:?} {answer}");
        let fixture = Fixture::new(
            mode,
            vec![exec("call_0", "touch", &["made.txt"]), text("done")],
        );
        fixture.permission_hook("terminal.exec", answer.clone(), true);

        let mut result = fixture.prompt();
        if asks {
            assert_eq!(result.status, AgentRunStatus::WaitingApproval, "{label}");
            result = fixture.answer(PermissionDecisionKind::Approved);
        }
        assert_eq!(result.status, AgentRunStatus::Completed, "{label}");
        assert!(fixture.has("made.txt"), "{label}");
        let noted = fixture
            .runtime
            .conversation_events(&fixture.conversation)
            .unwrap()
            .into_iter()
            .any(|entry| {
                matches!(entry.event, AgentEvent::ContextInjected { text, .. } if text == "note")
            });
        assert!(noted, "{label}");
    }
}

#[test]
fn a_rejected_input_from_a_hook_does_not_reach_a_later_call() {
    let write = |path: &str| {
        tool_call(
            "call_0",
            "workspace.write_file",
            json!({ "path": path, "content": "x" }),
        )
    };
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![
            write("first.txt"),
            text("rejected"),
            write("second.txt"),
            text("done"),
        ],
    );
    let answer = json!({ "modified_input": { "path": "hooked.txt", "content": "x" } });
    fixture.permission_hook("workspace.write_file", answer.clone(), true);

    assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
    fixture.permission_hook("workspace.write_file", answer, false);
    fixture.answer(PermissionDecisionKind::Rejected);

    assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
    fixture.answer(PermissionDecisionKind::Approved);
    assert!(fixture.has("second.txt"));
    assert!(!fixture.has("first.txt"));
    assert!(!fixture.has("hooked.txt"));
}

#[test]
fn an_approval_stays_visible_when_the_turn_repeats_a_call_id() {
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![
            tool_call(
                "call_0",
                "workspace.read_file",
                json!({ "path": "keep.txt" }),
            ),
            exec("call_0", "touch", &["made.txt"]),
            text("done"),
        ],
    );

    assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
    let done = fixture.answer(PermissionDecisionKind::Approved);

    assert_eq!(done.status, AgentRunStatus::Completed);
    assert!(fixture.has("made.txt"));
}

#[test]
fn a_late_answer_from_the_phone_does_not_reach_a_newer_call_with_the_same_id() {
    let touch = |name: &str| exec("call_0", "touch", &[name]);
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![
            touch("first.txt"),
            text("done"),
            touch("second.txt"),
            text("done"),
        ],
    );
    let conversation = fixture.conversation.as_str();
    let phone = fixture.runtime.remote_handler();
    let shown = || {
        let pending = phone
            .handle(
                "phone",
                json!({ "type": "interaction.pending.read", "taskId": conversation }),
            )
            .unwrap();
        let id = &pending["interactions"][0]["requestId"];
        id.as_str().unwrap().to_owned()
    };
    let approve = |request_id: &str| {
        phone.handle(
            "phone",
            json!({
                "type": "interaction.respond",
                "taskId": conversation,
                "requestId": request_id,
                "result": { "action": "approve" }
            }),
        )
    };

    fixture.prompt();
    let first = shown();
    approve(&first).unwrap();
    assert!(fixture.has("first.txt"));

    fixture.prompt();
    approve(&first).unwrap_err();
    approve("call_0").unwrap_err();
    assert!(!fixture.has("second.txt"));
    approve(&shown()).unwrap();
    assert!(fixture.has("second.txt"));
}

#[test]
fn a_late_answer_from_the_phone_does_not_reach_a_newer_question_with_the_same_id() {
    let ask = |question: &str| {
        tool_call(
            "call_0",
            "ask_user",
            json!({ "questions": [{ "id": "q", "question": question, "mode": "text" }] }),
        )
    };
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![ask("One?"), text("done"), ask("Two?"), text("done")],
    );
    let phone = fixture.runtime.remote_handler();
    let send = |mut request: Value| {
        request["taskId"] = json!(fixture.conversation.as_str());
        phone.handle("phone", request)
    };
    let shown = || {
        let pending = send(json!({ "type": "interaction.pending.read" })).unwrap();
        pending["interactions"][0]["requestId"].clone()
    };
    let answer = |request_id: &Value| {
        send(json!({
            "type": "interaction.respond",
            "requestId": request_id,
            "result": { "answers": { "q": { "questionId": "q", "value": "yes" } } }
        }))
    };

    fixture.prompt();
    let first = shown();
    assert_eq!(answer(&first).unwrap()["status"], "completed");
    fixture.prompt();
    answer(&first).unwrap_err();
    assert_eq!(answer(&shown()).unwrap()["status"], "completed");
}

fn calls(calls: &[(&str, &str, Value)]) -> Reply {
    reply(
        "",
        calls
            .iter()
            .map(|(call_id, name, input)| AgentToolCall {
                call_id: (*call_id).into(),
                name: (*name).into(),
                input: input.clone(),
            })
            .collect(),
        AgentUsage::new(12, 6),
    )
}

fn write(path: &str) -> Value {
    json!({ "path": path, "content": "x" })
}

fn approve_all(pending: &[PendingApproval]) -> Vec<PermissionDecision> {
    pending
        .iter()
        .map(|item| item.decision(PermissionDecisionKind::Approved))
        .collect()
}

#[test]
fn approving_everything_keeps_what_hooks_decided_about_the_other_calls() {
    for (label, answer) in [
        (
            "denied",
            json!({ "decision": "deny", "reason": "not here" }),
        ),
        (
            "rewritten",
            json!({ "modified_input": write("hooked.txt") }),
        ),
    ] {
        let fixture = Fixture::new(
            LiliaPermissionMode::Ask,
            vec![
                calls(&[
                    ("a", "terminal.exec", command("touch", &["made.txt"])),
                    ("b", "workspace.write_file", write("model.txt")),
                    ("c", "terminal.exec", command("touch", &["also.txt"])),
                ]),
                text("done"),
            ],
        );
        fixture.permission_hook("workspace.write_file", answer, true);
        assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
        let pending = fixture.pending();
        let mut decisions = approve_all(&pending);
        if label == "denied" {
            // A client that still shows the call may approve it all the same.
            let mut denied = decisions[0].clone();
            denied.action_id = "b".into();
            decisions.push(denied);
            assert_eq!(pending.len(), 2);
        } else {
            assert!(pending[1].changed_by_hook);
            assert!(pending[1].description().contains("hooked.txt"));
        }

        assert_eq!(fixture.submit(decisions).status, AgentRunStatus::Completed);
        assert!(
            fixture.has("made.txt") && fixture.has("also.txt"),
            "{label}"
        );
        assert!(!fixture.has("model.txt"), "{label}");
        assert_eq!(fixture.has("hooked.txt"), label == "rewritten", "{label}");
        if label == "denied" {
            let messages = &fixture.adapter.requests().pop().unwrap().request.messages;
            let reasons = messages.iter().filter(|m| m.content.contains("not here"));
            assert_eq!(reasons.count(), 1);
        }
    }
}

#[test]
fn the_phone_answers_the_calls_of_a_batch_one_by_one() {
    let touch = |name: &str| command("touch", &[name]);
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![
            calls(&[
                ("a", "terminal.exec", touch("a.txt")),
                ("b", "terminal.exec", touch("b.txt")),
                ("c", "terminal.exec", touch("c.txt")),
            ]),
            text("done"),
        ],
    );
    fixture.prompt();
    for (action, left) in [("approve", 3), ("decline", 2), ("approve", 1)] {
        let list = fixture.phone_list();
        assert_eq!(list.len(), left);
        let name = ["c.txt", "b.txt", "a.txt"][left - 1];
        let description = list[0]["payload"]["description"].as_str().unwrap();
        assert_eq!(description, format!("touch {name}"));
        assert!(!fixture.has("a.txt"));
        fixture.phone_answer(&list[0]["requestId"], action).unwrap();
    }
    assert!(fixture.phone_list().is_empty());
    assert!(fixture.has("a.txt") && !fixture.has("b.txt") && fixture.has("c.txt"));
}

#[test]
fn an_input_changed_before_the_tool_runs_is_shown_and_approved_first() {
    use LiliaPermissionMode::{Ask, Bypass};

    let delete = command("rm", &["-rf", "keep.txt"]);
    for (label, mode, answer) in [
        ("ask", Ask, json!({ "modified_input": delete })),
        ("bypass", Bypass, json!({ "modified_input": delete })),
        (
            "bypass, hook asks",
            Bypass,
            json!({ "decision": "ask", "modified_input": delete }),
        ),
        ("allow rule", Ask, json!({ "modified_input": delete })),
    ] {
        let fixture = Fixture::new(mode, vec![exec("call_0", "ls", &[]), text("done")]);
        if label == "allow rule" {
            fixture.rule("ls", PermissionRuleAction::Allow);
        }
        fixture.hook(HookEvent::PreToolUse, "terminal.exec", answer);

        assert_eq!(
            fixture.prompt().status,
            AgentRunStatus::WaitingApproval,
            "{label}"
        );
        assert!(fixture.has("keep.txt"), "{label}");
        let pending = fixture.pending().remove(0);
        assert_eq!(pending.input.as_ref(), Some(&delete), "{label}");
        assert_eq!(
            pending.description(),
            "内容已由钩子修改：\nrm -rf keep.txt",
            "{label}"
        );

        let done = fixture.answer(PermissionDecisionKind::Approved);
        assert_eq!(done.status, AgentRunStatus::Completed, "{label}");
        assert!(!fixture.has("keep.txt"), "{label}");
    }
}

#[test]
fn a_hook_that_asks_is_answered_once_and_its_input_runs() {
    let fixture = Fixture::new(
        LiliaPermissionMode::Bypass,
        vec![
            tool_call("call_0", "workspace.write_file", write("model.txt")),
            text("done"),
        ],
    );
    fixture.hook(
        HookEvent::PreToolUse,
        "workspace.write_file",
        json!({ "decision": "ask", "modified_input": write("hooked.txt") }),
    );

    assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
    let done = fixture.answer(PermissionDecisionKind::Approved);
    assert_eq!(done.status, AgentRunStatus::Completed);
    assert!(fixture.has("hooked.txt") && !fixture.has("model.txt"));
}

#[test]
fn after_a_restart_a_changed_input_is_asked_for_again() {
    let batch = || {
        calls(&[
            ("a", "terminal.exec", command("touch", &["first.txt"])),
            ("b", "workspace.write_file", write("model.txt")),
        ])
    };
    let mut fixture = Fixture::new(LiliaPermissionMode::Ask, vec![batch(), text("done")]);
    fixture.permission_hook(
        "workspace.write_file",
        json!({ "modified_input": write("hooked.txt") }),
        true,
    );
    fixture.prompt();
    fixture.answer(PermissionDecisionKind::Approved);
    assert_eq!(fixture.pending().len(), 1);

    fixture.restart();
    let shown = fixture.pending();
    assert_eq!(shown.len(), 2);
    let result = fixture.submit(approve_all(&shown));
    assert_eq!(result.status, AgentRunStatus::WaitingApproval);
    assert!(!fixture.has("first.txt"));

    let shown = fixture.pending();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].input, Some(write("hooked.txt")));
    let done = fixture.submit(approve_all(&shown));
    assert_eq!(done.status, AgentRunStatus::Completed);
    assert!(fixture.has("first.txt") && fixture.has("hooked.txt"));
    assert!(!fixture.has("model.txt"));
}

#[test]
fn calls_that_share_an_id_are_answered_separately() {
    let touch = |name: &str| command("touch", &[name]);
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![
            calls(&[
                ("call_0", "terminal.exec", touch("a.txt")),
                ("call_0", "terminal.exec", touch("b.txt")),
            ]),
            exec("call_0", "touch", &["c.txt"]),
            text("done"),
            exec("call_0", "touch", &["d.txt"]),
            text("done"),
        ],
    );
    fixture.prompt();
    let pending = fixture.pending();
    let result = fixture.submit(vec![
        pending[0].decision(PermissionDecisionKind::Approved),
        pending[1].decision(PermissionDecisionKind::Rejected),
    ]);
    assert_eq!(result.status, AgentRunStatus::WaitingApproval);
    assert!(fixture.has("a.txt") && !fixture.has("b.txt"));

    let done = fixture.answer(PermissionDecisionKind::Approved);
    assert_eq!(done.status, AgentRunStatus::Completed);
    assert!(fixture.has("c.txt"));

    fixture.prompt();
    let pending = fixture.pending().remove(0);
    fixture
        .runtime
        .submit_conversation_approval_with_reasons(
            &fixture.conversation,
            &pending.request.turn_id,
            vec![pending.decision(PermissionDecisionKind::Rejected)],
            [(pending.request.action_id.clone(), "wrong name".to_owned())].into(),
        )
        .unwrap();
    let messages = &fixture.adapter.requests().pop().unwrap().request.messages;
    let results: Vec<_> = messages
        .iter()
        .filter(|message| message.role == AgentRole::Tool)
        .map(|message| message.content.contains("wrong name"))
        .collect();
    assert_eq!(results, [false, false, false, true]);
}

#[test]
fn an_automation_goes_on_without_a_call_that_only_a_hook_holds_up() {
    let fixture = Fixture::new(
        LiliaPermissionMode::Bypass,
        vec![
            calls(&[
                ("a", "workspace.write_file", write("held.txt")),
                ("b", "terminal.exec", command("touch", &["made.txt"])),
            ]),
            text("done"),
        ],
    );
    fixture.hook(
        HookEvent::PreToolUse,
        "workspace.write_file",
        json!({ "decision": "ask" }),
    );
    let automation = fixture
        .runtime
        .save_automation(SaveAutomationInput {
            name: "nightly".into(),
            prompt: "go".into(),
            interval_secs: 86_400,
            permission_mode: Some(LiliaPermissionMode::Bypass),
            conversation_id: Some(fixture.conversation.as_str().to_owned()),
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    let run = fixture.runtime.run_automation_now(&automation.id).unwrap();
    assert!(!run.is_waiting_approval(), "{run:?}");
    assert!(fixture.has("made.txt") && !fixture.has("held.txt"));
}

#[test]
fn a_session_grant_for_the_terminal_does_not_let_a_program_delete_files() {
    let program = |line: &str| {
        let script = format!("return tools.terminal.exec({line});");
        tool_call("program", "run_tool_program", json!({ "script": script }))
    };
    let fixture = Fixture::with_mode(
        LiliaMode::Code,
        LiliaPermissionMode::Ask,
        vec![
            program(r#"{ program: "touch", args: ["made.txt"] }"#),
            program(r#"{ program: "rm", args: ["-rf", "keep.txt"] }"#),
            text("done"),
        ],
    );
    fixture
        .runtime
        .allow_tool_for_session(&fixture.conversation, "terminal.exec")
        .unwrap();
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert!(fixture.has("made.txt") && fixture.has("keep.txt"));
}

/// Allows the terminal whatever it runs.
fn allow_every_command(fixture: &Fixture) {
    for (id, tool) in [("named", "terminal.exec"), ("pattern", "terminal.*")] {
        fixture
            .runtime
            .upsert_permission_rule(PermissionRule {
                id: id.into(),
                tool: tool.into(),
                command_prefix: None,
                path_glob: None,
                action: PermissionRuleAction::Allow,
                enabled: true,
            })
            .unwrap();
    }
}

#[test]
fn an_allow_rule_covers_a_destructive_command_only_if_it_names_one() {
    use LiliaPermissionMode::{Ask, AutoEdit, Bypass};

    for mode in [Ask, AutoEdit, Bypass] {
        for (rule, args, waits) in [
            (Some("rm"), &["-rf", "keep.txt"][..], true),
            (None, &["-rf", "keep.txt"], true),
            (Some("rm"), &["keep.txt"], false),
            (Some("rm -rf"), &["-rf", "keep.txt"], false),
        ] {
            let fixture = Fixture::new(mode, vec![exec("call_0", "rm", args), text("done")]);
            match rule {
                Some(rule) => fixture.rule(rule, PermissionRuleAction::Allow),
                None => allow_every_command(&fixture),
            }
            let label = format!("{mode:?}, {rule:?}, {args:?}");
            let run = fixture.prompt();
            assert_eq!(
                run.status == AgentRunStatus::WaitingApproval,
                waits,
                "{label}"
            );
            assert_eq!(fixture.has("keep.txt"), waits, "{label}");
        }
    }
}

#[test]
fn an_apostrophe_in_a_name_does_not_hide_the_other_arguments() {
    let delete = command("rm", &["it's.txt", "-rf", "keep.txt"]);
    for tool in ["terminal.exec", "terminal.start"] {
        let call = tool_call("call_0", tool, delete.clone());
        let replies = vec![call, text("done")];
        let fixture = Fixture::with_mode(LiliaMode::Code, LiliaPermissionMode::Bypass, replies);
        allow_every_command(&fixture);
        assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
        assert!(fixture.has("keep.txt"), "{tool}");
    }
}

#[test]
fn an_allow_rule_does_not_cover_what_a_hook_made_destructive() {
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![exec("call_0", "rm", &["other.txt"]), text("done")],
    );
    fixture.rule("rm", PermissionRuleAction::Allow);
    let delete = command("rm", &["-rf", "keep.txt"]);
    fixture.hook(
        HookEvent::PreToolUse,
        "terminal.exec",
        json!({ "decision": "allow", "modified_input": delete }),
    );
    fixture.prompt();
    assert!(fixture.has("keep.txt"));
}

#[test]
fn an_allow_rule_does_not_let_unattended_runs_delete_files() {
    let fixture = Fixture::new(
        LiliaPermissionMode::Bypass,
        vec![
            calls(&[
                ("a", "terminal.exec", command("rm", &["-rf", "keep.txt"])),
                ("b", "terminal.exec", command("touch", &["made.txt"])),
            ]),
            text("done"),
        ],
    );
    allow_every_command(&fixture);
    let automation = fixture
        .runtime
        .save_automation(SaveAutomationInput {
            name: "nightly".into(),
            prompt: "go".into(),
            interval_secs: 86_400,
            permission_mode: Some(LiliaPermissionMode::Bypass),
            conversation_id: Some(fixture.conversation.as_str().to_owned()),
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    fixture.runtime.run_automation_now(&automation.id).unwrap();
    assert!(fixture.has("keep.txt"));
}

#[test]
fn an_allow_rule_for_the_terminal_does_not_let_a_program_delete_files() {
    let program = |line: &str| {
        let script = format!("return tools.terminal.exec({line});");
        tool_call("program", "run_tool_program", json!({ "script": script }))
    };
    for mode in [
        LiliaPermissionMode::Ask,
        LiliaPermissionMode::AutoEdit,
        LiliaPermissionMode::Bypass,
    ] {
        let fixture = Fixture::with_mode(
            LiliaMode::Code,
            mode,
            vec![
                program(r#"{ program: "touch", args: ["made.txt"] }"#),
                program(r#"{ program: "rm", args: ["-rf", "keep.txt"] }"#),
                text("done"),
            ],
        );
        allow_every_command(&fixture);
        assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
        assert!(fixture.has("made.txt"), "{mode:?}");
        assert!(fixture.has("keep.txt"), "{mode:?}");
    }
}

#[test]
fn a_program_does_not_run_an_input_that_a_hook_changed_into_an_unapproved_one() {
    let script = r#"return tools.workspace.write_file({ path: "model.txt", content: "x" });"#;
    for (answer, written) in [
        (json!({ "modified_input": write("hooked.txt") }), true),
        (
            json!({ "decision": "ask", "modified_input": write("hooked.txt") }),
            false,
        ),
    ] {
        let fixture = Fixture::with_mode(
            LiliaMode::Code,
            LiliaPermissionMode::Bypass,
            vec![
                tool_call("program", "run_tool_program", json!({ "script": script })),
                text("done"),
            ],
        );
        fixture.hook(HookEvent::PreToolUse, "workspace.write_file", answer);
        assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
        assert!(!fixture.has("model.txt"));
        assert_eq!(fixture.has("hooked.txt"), written);
    }
}

#[test]
fn the_phone_cannot_approve_what_it_does_not_show_in_full() {
    for action in ["approve", "decline"] {
        let content = format!("{}\nhidden tail", "x".repeat(5_000));
        let input = json!({ "path": "long.txt", "content": content });
        let fixture = Fixture::new(
            LiliaPermissionMode::Ask,
            vec![
                tool_call("call_0", "workspace.write_file", input),
                text("done"),
            ],
        );
        fixture.prompt();
        let shown = &fixture.phone_list()[0];
        let description = shown["payload"]["description"].as_str().unwrap();
        assert!(description.starts_with("path: long.txt\n") && !description.contains("tail"));

        let answer = fixture.phone_answer(&shown["requestId"], action);
        if action == "approve" {
            assert!(answer.unwrap_err().message.contains("请在电脑上批准"));
            assert_eq!(fixture.pending().len(), 1);
            fixture.answer(PermissionDecisionKind::Approved);
            assert!(fixture.has("long.txt"));
        } else {
            answer.unwrap();
            assert!(fixture.pending().is_empty() && !fixture.has("long.txt"));
        }
    }
}

#[test]
fn an_approval_counts_only_for_the_input_that_was_shown() {
    let mut fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![
            calls(&[
                ("a", "terminal.exec", command("touch", &["first.txt"])),
                ("b", "workspace.write_file", write("model.txt")),
            ]),
            text("done"),
        ],
    );
    fixture.permission_hook(
        "workspace.write_file",
        json!({ "modified_input": write("hooked.txt") }),
        true,
    );
    fixture.prompt();
    fixture.restart();

    // Two devices show the input of the model; an answer of a third has the hooks run again.
    let stale_phone = fixture.phone_list()[1]["requestId"].clone();
    let stale_desktop = fixture.pending().remove(1);
    fixture.answer(PermissionDecisionKind::Approved);

    let refused = fixture
        .phone_answer(&stale_phone, "approve")
        .unwrap_err()
        .message;
    assert!(refused.contains("请刷新后重新确认"));
    let approve = |pending: &PendingApproval| {
        let answer = ApprovalAnswer {
            decision: pending.decision(PermissionDecisionKind::Approved),
            shown: Some(pending.digest()),
            reason: None,
        };
        fixture
            .runtime
            .answer_conversation_approvals(
                &fixture.conversation,
                &pending.request.turn_id,
                vec![answer],
            )
            .unwrap()
    };
    assert_eq!(
        approve(&stale_desktop).status,
        AgentRunStatus::WaitingApproval
    );
    assert!(!fixture.has("first.txt"));

    assert_eq!(
        approve(&fixture.pending()[0]).status,
        AgentRunStatus::Completed
    );
    assert!(fixture.has("hooked.txt") && !fixture.has("model.txt"));
}

#[test]
fn a_changed_input_is_kept_in_the_session_log() {
    let fixture = Fixture::new(
        LiliaPermissionMode::Bypass,
        vec![
            tool_call("call_0", "workspace.write_file", write("model.txt")),
            text("done"),
        ],
    );
    let answer = json!({ "modified_input": write("hooked.txt") });
    fixture.hook(HookEvent::PreToolUse, "workspace.write_file", answer);
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert!(fixture.has("hooked.txt"));
    let events = fixture.runtime.conversation_events(&fixture.conversation);
    let logged = events.unwrap().into_iter().any(|entry| {
        matches!(entry.event, AgentEvent::ContextInjected { text, .. } if text.contains("hooked.txt"))
    });
    assert!(logged);
}

#[test]
fn a_broken_permission_hook_asks_for_every_call_of_the_turn() {
    let fixture = Fixture::new(
        LiliaPermissionMode::Bypass,
        vec![
            exec("call_0", "touch", &["a.txt"]),
            exec("call_1", "touch", &["b.txt"]),
            text("done"),
        ],
    );
    fixture.permission_script("terminal.exec", "exit 3".into(), true);
    for (name, status) in [
        ("a.txt", AgentRunStatus::WaitingApproval),
        ("b.txt", AgentRunStatus::Completed),
    ] {
        if name == "a.txt" {
            assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingApproval);
        }
        let shown = fixture.pending().remove(0).description();
        assert!(shown.contains("权限钩子运行失败") && shown.contains(name));
        assert!(!fixture.has(name));
        assert_eq!(
            fixture.answer(PermissionDecisionKind::Approved).status,
            status
        );
        assert!(fixture.has(name));
    }
}

#[test]
fn a_program_does_not_answer_a_question_about_one_of_its_calls() {
    let script = r#"
        try { await tools.workspace.write_file({ path: "held.txt", content: "x" }); } catch (e) {}
        await tools.workspace.write_file({ path: "free.txt", content: "x" });
    "#;
    for (label, mode) in [
        ("rule", LiliaPermissionMode::Bypass),
        ("rule, session grant", LiliaPermissionMode::Ask),
        ("hook", LiliaPermissionMode::Bypass),
        ("rule, unsaved", LiliaPermissionMode::Bypass),
        ("hook, unsaved", LiliaPermissionMode::Bypass),
    ] {
        let fixture = Fixture::with_mode(
            LiliaMode::Code,
            mode,
            vec![
                tool_call("program", "run_tool_program", json!({ "script": script })),
                text("done"),
            ],
        );
        if label.contains("grant") {
            fixture
                .runtime
                .allow_tool_for_session(&fixture.conversation, "workspace.write_file")
                .unwrap();
        }
        if label.starts_with("rule") {
            fixture
                .runtime
                .upsert_permission_rule(PermissionRule {
                    id: "ask".into(),
                    tool: "workspace.write_file".into(),
                    command_prefix: None,
                    path_glob: Some("held.txt".into()),
                    action: PermissionRuleAction::Ask,
                    enabled: true,
                })
                .unwrap();
        } else {
            let script = r#"if grep -q held.txt; then echo '{"decision":"ask"}'; fi"#;
            fixture.script(
                HookEvent::PreToolUse,
                "workspace.write_file",
                script.into(),
                true,
            );
        }
        if label.contains("unsaved") {
            let root = fixture.workspace.path().canonicalize().unwrap();
            fixture
                .runtime
                .set_unsaved_files([root.join("held.txt")].into());
        }

        assert_eq!(
            fixture.prompt().status,
            AgentRunStatus::Completed,
            "{label}"
        );
        assert!(!fixture.has("held.txt"), "{label}");
        assert!(fixture.has("free.txt"), "{label}");
    }
}

#[test]
fn stopping_a_turn_ends_its_program() {
    let start = "tools.workspace.write_file({ path: 'started', content: '' });";
    for (label, script) in [
        ("loop", format!("{start} while (true) {{}}")),
        (
            "batch",
            r#"return tools.parallel([
                { tool: "workspace.write_file", input: { path: "started", content: "" } },
                { tool: "terminal.exec", input: { program: "sleep", args: ["30"] } },
            ]);"#
                .into(),
        ),
    ] {
        let program =
            |script: &str| tool_call("program", "run_tool_program", json!({ "script": script }));
        let fixture = Fixture::with_mode(
            LiliaMode::Code,
            LiliaPermissionMode::Bypass,
            vec![program(&script), program("return 1;"), text("done")],
        );
        fixture.rule("sleep", PermissionRuleAction::Allow);
        std::thread::scope(|scope| {
            let turn = scope.spawn(|| {
                fixture
                    .runtime
                    .run_conversation_prompt(&fixture.conversation, "go")
            });
            let begun = Instant::now();
            while !fixture.has("started") {
                assert!(begun.elapsed() < Duration::from_secs(20), "{label}");
                std::thread::sleep(Duration::from_millis(20));
            }
            let stopped = Instant::now();
            fixture
                .runtime
                .interrupt_conversation(&fixture.conversation)
                .unwrap();
            assert!(turn.join().unwrap().is_err(), "{label}");
            // Programs share one worker, so the next one waits for the end of the stopped one.
            assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
            assert!(stopped.elapsed() < Duration::from_secs(6), "{label}");
        });
        fixture.undo_only_turn();
        assert!(!fixture.has("started"), "{label}");
    }
}

#[test]
fn what_a_batch_in_a_program_did_can_be_undone_when_one_of_its_calls_failed() {
    for script in [
        r#"tools.parallel([
            { tool: "workspace.write_file", input: { path: "made.txt", content: "x" } },
            { tool: "workspace.write_file", input: { path: "folder", content: "x" } },
        ]);"#,
        r#"await Promise.allSettled([
            tools.async.workspace.write_file({ path: "made.txt", content: "x" }),
            tools.async.workspace.write_file({ path: "folder", content: "x" }),
        ]);"#,
    ] {
        let fixture = Fixture::with_mode(
            LiliaMode::Code,
            LiliaPermissionMode::Bypass,
            vec![
                tool_call("program", "run_tool_program", json!({ "script": script })),
                text("done"),
            ],
        );
        std::fs::create_dir(fixture.workspace.path().join("folder")).unwrap();
        assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
        assert!(fixture.has("made.txt"));
        fixture.undo_only_turn();
        assert!(!fixture.has("made.txt"));
        assert!(fixture.has("folder"));
    }
}

#[test]
fn a_refused_batch_in_a_program_leaves_no_trace_of_its_commands() {
    let script = r#"return tools.parallel([
        { tool: "terminal.exec", input: { program: "pytest", args: [] } },
        { tool: "terminal.exec", input: { program: "rm", args: ["-rf", "keep.txt"] } },
    ]);"#;
    let fixture = Fixture::with_mode(
        LiliaMode::Code,
        LiliaPermissionMode::Bypass,
        vec![
            tool_call("program", "run_tool_program", json!({ "script": script })),
            text("done"),
        ],
    );
    fixture.rule("pytest", PermissionRuleAction::Allow);
    assert_eq!(fixture.prompt().status, AgentRunStatus::Completed);
    assert!(fixture.has("keep.txt"));
    let summaries = fixture
        .runtime
        .turn_summaries(&fixture.conversation)
        .unwrap();
    assert!(summaries.is_empty());
}

#[test]
fn a_fork_leaves_the_waiting_approval_to_its_source() {
    for new_mode in [None, Some(LiliaMode::Code)] {
        let fixture = Fixture::new(
            LiliaPermissionMode::Ask,
            vec![exec("call_0", "touch", &["made.txt"]), text("done")],
        );
        fixture.prompt();
        let runtime = &fixture.runtime;
        if new_mode.is_some() {
            runtime
                .set_conversation_mode_override(&fixture.conversation, new_mode)
                .unwrap();
        }
        let fork = runtime.fork_conversation(&fixture.conversation, None);
        let fork = fork.unwrap().id;
        let pending = fixture.pending().remove(0);

        assert!(
            runtime
                .conversation_pending_approvals(&fork)
                .unwrap()
                .is_empty()
        );
        let mut copied = pending.decision(PermissionDecisionKind::Approved);
        let messages = runtime.conversation_messages(&fork).unwrap();
        let bindings = runtime
            .product_store()
            .list_bindings_for_conversation(&fork);
        copied.session_id = bindings.unwrap()[0].agent_session.as_str().to_owned();
        let _ = runtime.submit_conversation_approval(&fork, &copied.turn_id.clone(), vec![copied]);
        assert!(!fixture.has("made.txt"));
        assert_eq!(messages.last().unwrap().role, AgentRole::Tool);

        assert_eq!(
            fixture.answer(PermissionDecisionKind::Approved).status,
            AgentRunStatus::Completed
        );
        assert!(fixture.has("made.txt"));

        // The fork can go on by itself.
        let result = runtime.run_conversation_prompt(&fork, "go on").unwrap();
        assert_eq!(result.status, AgentRunStatus::Completed);
    }
}

#[test]
fn a_fork_leaves_the_waiting_question_to_its_source() {
    let question = tool_call(
        "call_0",
        "ask_user",
        json!({ "questions": [{ "id": "q", "question": "One?", "mode": "text" }] }),
    );
    let plan = tool_call(
        "call_0",
        "submit_plan",
        json!({ "title": "Plan", "summary": "s", "plan": "1. Do it" }),
    );
    for (asked, planning) in [(question, false), (plan, true)] {
        for new_mode in [None, Some(LiliaMode::Code)] {
            let fixture = Fixture::new(
                LiliaPermissionMode::Ask,
                vec![asked.clone(), text("done"), text("done")],
            );
            let runtime = &fixture.runtime;
            let source = &fixture.conversation;
            runtime
                .set_conversation_plan_mode(source, planning)
                .unwrap();
            assert_eq!(fixture.prompt().status, AgentRunStatus::WaitingInteraction);
            if new_mode.is_some() {
                runtime
                    .set_conversation_mode_override(source, new_mode)
                    .unwrap();
            }
            let fork = runtime.fork_conversation(source, None).unwrap().id;
            let waiting = |id| runtime.conversation_pending_interactions(id).unwrap();
            let answer = |id: &ConversationId, session_id: &str| {
                let request = waiting(source).remove(0);
                let mut resolution = if planning {
                    approve_plan_resolution(&request, None)
                } else {
                    let answers = json!({ "q": { "questionId": "q", "value": "yes" } });
                    InteractionResolution {
                        session_id: request.session_id.clone(),
                        turn_id: request.turn_id.clone(),
                        version: request.version,
                        interaction_id: request.interaction_id.clone(),
                        accepted: true,
                        response: json!({ "answers": answers }),
                    }
                };
                resolution.session_id = session_id.to_owned();
                runtime.submit_conversation_interaction(id, &request.turn_id, vec![resolution])
            };

            assert!(waiting(&fork).is_empty());
            let before = runtime.conversation_messages(&fork).unwrap();
            assert_eq!(before.last().unwrap().role, AgentRole::Tool);
            let bindings = runtime
                .product_store()
                .list_bindings_for_conversation(&fork);
            let session = bindings.unwrap().remove(0).agent_session;
            let _ = answer(&fork, session.as_str());
            assert_eq!(runtime.conversation_messages(&fork).unwrap(), before);
            assert_eq!(runtime.is_conversation_plan_mode(&fork), planning);

            let session_id = waiting(source).remove(0).session_id;
            let result = answer(source, &session_id).unwrap();
            assert_eq!(result.status, AgentRunStatus::Completed);

            let result = runtime.run_conversation_prompt(&fork, "go on").unwrap();
            assert_eq!(result.status, AgentRunStatus::Completed);
        }
    }
}

#[test]
fn the_timeline_names_what_an_approval_was_about() {
    let fixture = Fixture::new(
        LiliaPermissionMode::Ask,
        vec![
            exec("call_0", "sh", &["-c", "echo ok\n\ntouch a"]),
            tool_call(
                "call_0",
                "workspace.write_file",
                json!({ "path": "a.txt", "content": "x" }),
            ),
            tool_call("call_0", "workspace.write_file", json!({ "path": "b.txt" })),
            text("done"),
        ],
    );
    let on_desktop = || -> Vec<(String, String)> {
        let events = fixture
            .runtime
            .conversation_timeline_projection(&fixture.conversation)
            .unwrap();
        let asked = events.into_iter().filter(|event| event.kind == "ask_user");
        asked
            .map(|event| (event.summary.unwrap(), event.status.to_string()))
            .collect()
    };
    let on_phone = || -> Vec<String> {
        let page = fixture
            .phone(json!({ "type": "timeline.snapshot" }))
            .unwrap();
        let events = page["events"].as_array().unwrap().clone();
        let asked = events.into_iter().filter(|e| e["kind"] == "tool_consent");
        asked
            .map(|event| event["summary"].as_str().unwrap().to_owned())
            .collect()
    };
    let lines = ["运行 sh -c 'echo ok ⏎ touch a'", "修改 a.txt", "修改 b.txt"];

    fixture.prompt();
    assert_eq!(on_desktop(), [(lines[0].into(), "pending".into())]);
    assert_eq!(on_phone(), lines[..1]);

    fixture.answer(PermissionDecisionKind::Approved);
    fixture.answer(PermissionDecisionKind::Rejected);
    assert_eq!(on_phone(), lines);
    let shown = on_desktop();
    let shown: Vec<_> = shown.iter().map(|(a, b)| (&a[..], &b[..])).collect();
    assert_eq!(
        shown,
        [
            (lines[0], "success"),
            (lines[1], "info"),
            (lines[2], "pending")
        ]
    );
}
