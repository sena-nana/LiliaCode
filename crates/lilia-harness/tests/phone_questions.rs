//! Questions and plans of an agent are answered on the phone, one question at a time.

mod support;

use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRunStatus, HarnessRemoteCommandHandler, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaMode, RemoteCommandHandler, cancel_interaction_resolution, show_hidden_characters,
};
use lilia_plugin_remote::RemoteError;
use mutsuki_agent_contracts::AgentRole;
use serde_json::{Value, json};
use support::{Reply, ScriptedAdapter, text, tool_call};

struct Fixture {
    _dirs: [tempfile::TempDir; 2],
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
    phone: Arc<HarnessRemoteCommandHandler>,
    conversation: ConversationId,
}

impl Fixture {
    fn new(replies: Vec<Reply>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let adapter = ScriptedAdapter::new(replies);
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
        .unwrap();
        let conversation = runtime.create_conversation(None, "chat").unwrap().id;
        Self {
            _dirs: [home, workspace],
            phone: runtime.remote_handler(),
            adapter,
            runtime,
            conversation,
        }
    }

    fn prompt(&self) {
        let result = self
            .runtime
            .run_conversation_prompt(&self.conversation, "go")
            .unwrap();
        assert_eq!(result.status, AgentRunStatus::WaitingInteraction);
    }

    fn shown(&self) -> Value {
        let request =
            json!({ "type": "interaction.pending.read", "taskId": self.conversation.as_str() });
        let mut list = self.phone.handle("phone", request).unwrap();
        list["interactions"][0].take()
    }

    fn answer(&self, shown: &Value, value: Value, notes: &str) -> Result<Value, RemoteError> {
        let question = &shown["payload"]["questions"][0]["id"];
        let answer = json!({ "questionId": question, "value": value, "notes": notes });
        let answers = json!({ question.as_str().unwrap(): answer });
        self.respond(shown, json!({ "answers": answers, "cancelled": false }))
    }

    fn respond(&self, shown: &Value, result: Value) -> Result<Value, RemoteError> {
        let request = json!({
            "type": "interaction.respond",
            "response": {
                "taskId": self.conversation.as_str(),
                "requestId": shown["requestId"],
                "result": result,
            }
        });
        self.phone.handle("phone", request)
    }

    fn last_request(&self) -> String {
        let requests = self.adapter.requests();
        serde_json::to_string(&requests.last().unwrap().request.messages).unwrap()
    }
}

fn two_questions() -> Reply {
    let questions = json!([
        { "id": "storage", "question": "Which storage?", "options": [
            { "label": "SQLite", "value": "sqlite-value" }, { "label": "JSON" }
        ] },
        { "id": "name", "question": "Which name?" }
    ]);
    tool_call("call_0", "ask_user", json!({ "questions": questions }))
}

#[test]
fn several_questions_are_answered_one_after_the_other() {
    let fixture = Fixture::new(vec![two_questions(), text("done")]);
    fixture.prompt();
    let first = fixture.shown();
    let next = fixture.answer(&first, json!("option-1"), "").unwrap();
    assert_eq!(next["status"], "waiting_interaction");

    let second = fixture.shown();
    assert_eq!(second["payload"]["questions"][0]["question"], "Which name?");
    // A late answer to the first question does not count as one to the second.
    fixture.answer(&first, json!("option-2"), "").unwrap_err();
    let empty = fixture
        .answer(&second, json!("unanswered"), "")
        .unwrap_err();
    assert!(empty.message.contains("Which name?"));
    assert_eq!(fixture.adapter.requests().len(), 1);

    let done = fixture.answer(&second, json!("other"), "atlas").unwrap();
    assert_eq!(done["status"], "completed");
    let seen = fixture.last_request();
    assert!(seen.contains("sqlite-value") && seen.contains("atlas"));
}

#[test]
fn first_answers_do_not_carry_over_to_another_request() {
    let fixture = Fixture::new(vec![two_questions(), two_questions(), text("done")]);
    fixture.prompt();
    let first = fixture.shown();
    fixture.answer(&first, json!("option-1"), "").unwrap();
    let pending = fixture
        .runtime
        .conversation_pending_interactions(&fixture.conversation)
        .unwrap()
        .remove(0);
    fixture
        .runtime
        .submit_conversation_interaction(
            &fixture.conversation,
            &pending.turn_id,
            vec![cancel_interaction_resolution(&pending, None)],
        )
        .unwrap();

    fixture.prompt();
    let shown = fixture.shown();
    assert_eq!(shown["payload"]["questions"][0]["id"], "storage");
    fixture.answer(&first, json!("option-1"), "").unwrap_err();
}

fn plan(plan: &str) -> Reply {
    let input = json!({ "title": "Plan", "plan": plan });
    tool_call("call_0", "submit_plan", input)
}

#[test]
fn a_plan_is_revised_and_then_approved() {
    let fixture = Fixture::new(vec![
        plan("first draft"),
        plan("second draft"),
        text("done"),
    ]);
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    runtime
        .set_conversation_plan_mode(conversation, true)
        .unwrap();
    fixture.prompt();
    let shown = fixture.shown();
    assert_eq!(shown["kind"], "plan_approval");
    assert_eq!(shown["payload"]["questions"][0]["question"], "first draft");
    fixture
        .answer(&shown, json!("revision_request"), "add tests")
        .unwrap();
    assert!(fixture.last_request().contains("add tests"));
    assert!(runtime.is_conversation_plan_mode(conversation));

    let shown = fixture.shown();
    assert_eq!(shown["payload"]["questions"][0]["question"], "second draft");
    let done = fixture.answer(&shown, json!("yes"), "").unwrap();
    assert_eq!(done["status"], "completed");
    assert!(!runtime.is_conversation_plan_mode(conversation));
}

#[test]
fn it_is_told_that_an_approved_plan_ended_the_plan_mode() {
    let fixture = Fixture::new(vec![plan("draft")]);
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    runtime
        .set_conversation_plan_mode(conversation, true)
        .unwrap();
    fixture.prompt();
    let (told, tells) = mpsc::channel();
    let listener = move || told.send(()).unwrap_or_default();
    runtime.run_states().set_listener(Some(Arc::new(listener)));
    fixture.adapter.set_script(move |_| {
        // Once for the run that goes on, once for the plan.
        for _ in 0..2 {
            tells.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        text("done")
    });
    let shown = fixture.shown();
    let done = fixture.answer(&shown, json!("yes"), "").unwrap();
    assert_eq!(done["status"], "completed");
}

#[test]
fn a_late_approval_does_not_touch_the_turn_that_revises_the_plan() {
    let fixture = Fixture::new(vec![plan("first draft")]);
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    runtime
        .set_conversation_plan_mode(conversation, true)
        .unwrap();
    fixture.prompt();
    let shown = fixture.shown();

    let (started, has_started) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    fixture.adapter.set_script(move |_| {
        started.send(()).unwrap();
        let _ = may_go_on.recv_timeout(Duration::from_secs(30));
        plan("second draft")
    });
    std::thread::scope(|scope| {
        let revision =
            scope.spawn(|| fixture.answer(&shown, json!("revision_request"), "add tests"));
        has_started.recv_timeout(Duration::from_secs(30)).unwrap();
        let late = fixture.answer(&shown, json!("yes"), "").unwrap_err();
        assert_eq!(late.message, "这个请求已经处理过了");
        assert!(runtime.is_conversation_plan_mode(conversation));
        drop(go_on);
        let revised = revision.join().unwrap().unwrap();
        assert_eq!(revised["status"], "waiting_interaction");
    });
    assert!(runtime.is_conversation_plan_mode(conversation));
}

#[test]
fn of_two_answers_to_a_plan_at_once_one_counts() {
    for second in ["yes", "revision_request"] {
        for _ in 0..8 {
            let fixture = Fixture::new(vec![plan("first draft"), text("done")]);
            let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
            runtime
                .set_conversation_plan_mode(conversation, true)
                .unwrap();
            fixture.prompt();
            let shown = fixture.shown();
            let together = Barrier::new(2);
            let answer = |value: &str| {
                together.wait();
                fixture.answer(&shown, json!(value), "note").is_ok()
            };
            let [approved, other] = std::thread::scope(|scope| {
                [
                    scope.spawn(|| answer("yes")),
                    scope.spawn(|| answer(second)),
                ]
                .map(|thread| thread.join().unwrap())
            });
            assert!(approved != other, "{approved} {other}");
            let stays = other && second != "yes";
            assert_eq!(runtime.is_conversation_plan_mode(conversation), stays);
            assert_eq!(fixture.adapter.requests().len(), 2);
        }
    }
}

#[test]
fn of_two_answers_to_a_first_question_at_once_one_counts() {
    for _ in 0..8 {
        let fixture = Fixture::new(vec![two_questions(), text("done")]);
        fixture.prompt();
        let first = fixture.shown();
        let together = Barrier::new(2);
        let answer = &|value: &str| {
            together.wait();
            fixture.answer(&first, json!(value), "").is_ok()
        };
        let [sqlite, json] = std::thread::scope(|scope| {
            ["option-1", "option-2"]
                .map(|value| scope.spawn(move || answer(value)))
                .map(|thread| thread.join().unwrap())
        });
        assert!(sqlite != json);
        fixture
            .answer(&fixture.shown(), json!("other"), "atlas")
            .unwrap();
        let requests = fixture.adapter.requests();
        let messages = &requests.last().unwrap().request.messages;
        let result = messages
            .iter()
            .rfind(|message| message.role == AgentRole::Tool)
            .unwrap();
        let given = serde_json::to_string(result).unwrap();
        assert_eq!(given.contains("sqlite-value"), sqlite, "{given}");
    }
}

#[test]
fn hidden_characters_of_a_question_are_shown_and_its_answer_stays_as_it_is() {
    let label = "⚠\u{fe0f} keep\u{202e}all";
    let questions = json!([{
        "id": "q", "question": "Which\u{200b}?", "options": [{ "label": label }]
    }]);
    let ask = tool_call("call_0", "ask_user", json!({ "questions": questions }));
    let fixture = Fixture::new(vec![ask, text("done")]);
    fixture.prompt();
    let shown = fixture.shown();
    let question = &shown["payload"]["questions"][0];
    assert_eq!(
        question["question"],
        show_hidden_characters("Which\u{200b}?")
    );
    assert_eq!(
        question["options"][0]["label"],
        "⚠\u{fe0f} keep\\u{202e}all"
    );
    fixture.answer(&shown, json!("option-1"), "").unwrap();
    assert!(fixture.last_request().contains(label));
}

#[test]
fn an_approval_that_never_reaches_the_agent_leaves_plan_mode_on() {
    let fixture = Fixture::new(vec![plan("draft"), text("done")]);
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    runtime
        .set_conversation_plan_mode(conversation, true)
        .unwrap();
    fixture.prompt();
    let shown = fixture.shown();
    let refuse = || {
        fixture.answer(&shown, json!("yes"), "").unwrap_err();
        assert!(runtime.is_conversation_plan_mode(conversation));
        assert_eq!(fixture.adapter.requests().len(), 1);
    };

    // The end of plan mode cannot be stored.
    let stored = fixture._dirs[0].path().join("agent/plan_modes.json");
    std::fs::remove_file(&stored).unwrap();
    std::fs::create_dir(&stored).unwrap();
    refuse();
    std::fs::remove_dir(&stored).unwrap();

    // The session cannot change to the mode that was chosen in the meantime.
    let sql = |statement: &str| {
        let db = runtime.product_store().db();
        db.lock().execute_batch(statement).unwrap();
    };
    sql("CREATE TRIGGER fail BEFORE INSERT ON agent_session_bindings
         BEGIN SELECT RAISE(ABORT, 'no'); END");
    let choose = |mode| {
        runtime
            .set_conversation_mode_override(conversation, mode)
            .unwrap();
    };
    choose(Some(LiliaMode::Minimal));
    refuse();
    choose(None);
    sql("DROP TRIGGER fail");

    fixture.answer(&shown, json!("yes"), "").unwrap();
    assert!(!runtime.is_conversation_plan_mode(conversation));
}
