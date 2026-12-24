//! Questions and plans of an agent are answered on the phone, one question at a time.

mod support;

use std::sync::Arc;

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRunStatus, HarnessRemoteCommandHandler, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaMode, RemoteCommandHandler, cancel_interaction_resolution,
};
use lilia_plugin_remote::RemoteError;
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

#[test]
fn a_plan_is_revised_and_then_approved() {
    let plan = |plan: &str| {
        tool_call(
            "call_0",
            "submit_plan",
            json!({ "title": "Plan", "plan": plan }),
        )
    };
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
