#![cfg(unix)]

//! An approval is decided on the input that will run, whatever call ids the provider sends.

mod support;

use std::path::Path;
use std::sync::Arc;

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRunResult, AgentRunStatus, HookEvent, HookRule, HookScope, LiliaHarnessOptions,
    LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode, PermissionDecision,
    PermissionDecisionKind, PermissionRule, PermissionRuleAction, RemoteCommandHandler,
};
use mutsuki_agent_contracts::AgentEvent;
use serde_json::{Value, json};
use support::{Reply, ScriptedAdapter, text, tool_call};

struct Fixture {
    _home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    runtime: LiliaHarnessRuntime,
    conversation: ConversationId,
}

impl Fixture {
    fn new(mode: LiliaPermissionMode, replies: Vec<Reply>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("keep.txt"), "x").unwrap();
        let adapter: Arc<ScriptedAdapter> = ScriptedAdapter::new(replies);
        let runtime = LiliaHarnessRuntime::open_with_options(
            support::writer(home.path()),
            LiliaMode::Standard,
            LiliaHarnessOptions {
                workspace_root: Some(workspace.path().to_path_buf()),
                providers: vec![adapter.config("scripted", "scripted-model")],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open harness");
        let conversation = runtime.create_conversation(None, "approvals").unwrap().id;
        runtime
            .set_conversation_lilia_permission_mode(&conversation, mode)
            .unwrap();
        Self {
            _home: home,
            workspace,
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

    fn permission_script(&self, tool: &str, script: String, enabled: bool) {
        self.runtime
            .upsert_hook(
                HookScope::Global,
                HookRule {
                    id: "permission".into(),
                    event: HookEvent::PermissionRequest,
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
        let request = self
            .runtime
            .conversation_pending_approvals(&self.conversation)
            .unwrap()
            .remove(0);
        self.runtime
            .submit_conversation_approval(
                &self.conversation,
                &request.turn_id,
                vec![PermissionDecision {
                    session_id: request.session_id,
                    turn_id: request.turn_id.clone(),
                    action_id: request.action_id,
                    version: request.version,
                    decision,
                }],
            )
            .unwrap()
    }

    /// Has the waiting approval decided again, with no answer from a person.
    fn look_again(&self) -> AgentRunResult {
        let pending = self
            .runtime
            .conversation_pending_approvals(&self.conversation)
            .unwrap();
        self.runtime
            .submit_conversation_approval(&self.conversation, &pending[0].turn_id, Vec::new())
            .unwrap()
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
