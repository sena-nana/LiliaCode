#![cfg(unix)]

//! Runs of one conversation that meet each other.

mod support;

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRole, AgentRunStatus, ConversationRunState, HarnessError, HookEvent, HookRule, HookScope,
    LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaModelLimits, LiliaPermissionMode,
    LiliaProviderConfig, RemoteCommandHandler, RemoteError, SaveAutomationInput, new_turn_id,
};
use mutsuki_agent_contracts::{
    AgentContentPart, ModelGenerateRequest, ProtocolError, ProtocolErrorClass,
};
use serde_json::{Value, json};
use support::{Reply, ScriptedAdapter, text, tool_call};

/// So long another run gets to come in between, which it must not.
const A_WHILE: Duration = Duration::from_millis(300);

struct Fixture {
    _dirs: [tempfile::TempDir; 2],
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
    conversation: ConversationId,
}

impl Fixture {
    fn new() -> Self {
        Self::with_providers(|adapter| vec![adapter.config("scripted", "scripted-model")])
    }

    fn with_providers(
        providers: impl FnOnce(&Arc<ScriptedAdapter>) -> Vec<LiliaProviderConfig>,
    ) -> Self {
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let adapter = ScriptedAdapter::with_script(|_| text("done"));
        let options = LiliaHarnessOptions {
            workspace_root: Some(dirs[1].path().to_path_buf()),
            providers: providers(&adapter),
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        };
        let writer = support::writer(dirs[0].path());
        let runtime =
            LiliaHarnessRuntime::open_with_options(writer, LiliaMode::Code, options).unwrap();
        let conversation = runtime.create_conversation(None, "turns").unwrap().id;
        Self {
            _dirs: dirs,
            adapter,
            runtime,
            conversation,
        }
    }

    fn say(&self, prompt: &str) {
        let run = self
            .runtime
            .run_conversation_prompt(&self.conversation, prompt);
        assert_eq!(run.unwrap().status, AgentRunStatus::Completed);
    }

    /// The model says when it is asked, and gives the answer `held` once it is told to. After that
    /// it is always done at once.
    fn hold_answer(&self, held: Reply) -> (Receiver<()>, Sender<()>) {
        let (asked, is_asked) = channel();
        let (go_on, may_go_on) = channel::<()>();
        let mut held = Some(held);
        self.adapter.set_script(move |_| match held.take() {
            Some(held) => {
                asked.send(()).unwrap();
                may_go_on.recv().unwrap();
                held
            }
            None => text("done"),
        });
        (is_asked, go_on)
    }

    fn messages(&self) -> Vec<String> {
        let messages = self.runtime.conversation_messages(&self.conversation);
        let messages = messages.unwrap().into_iter();
        messages
            .filter(|message| matches!(message.role, AgentRole::User | AgentRole::Assistant))
            .map(|message| message.content)
            .collect()
    }
}

#[test]
fn an_automation_that_waits_changes_nothing_for_the_turn_before_it() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    let ask = LiliaPermissionMode::Ask;
    let set = runtime.set_conversation_lilia_permission_mode(conversation, ask);
    set.unwrap();
    let automation = SaveAutomationInput {
        id: Some("nightly".into()),
        name: "nightly".into(),
        prompt: "go".into(),
        interval_secs: 3_600,
        permission_mode: Some(LiliaPermissionMode::Bypass),
        conversation_id: Some(conversation.as_str().to_owned()),
        enabled: true,
        ..Default::default()
    };
    runtime.save_automation(automation).unwrap();
    fixture.say("one");
    let edit = runtime.prepare_edit_session(conversation, 0, "touch it");
    let of_user = edit.unwrap();
    let input = json!({ "program": "touch", "args": ["made"] });
    let mut call = Some(tool_call("call", "terminal.exec", input));
    let script = move |_: &_| call.take().unwrap_or_else(|| text("done"));
    fixture.adapter.set_script(script);
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let automation = scope.spawn(move || executor.run_automation_now("nightly"));
        std::thread::sleep(A_WHILE);
        assert!(!automation.is_finished());
        let of_user = runtime.run_prepared_turn(of_user).unwrap();
        assert_eq!(of_user.status, AgentRunStatus::WaitingApproval);
        let _ = automation.join().unwrap();
    });
    let mode = runtime.conversation_lilia_permission_mode(conversation);
    assert_eq!(mode, ask);
    let pending = runtime.conversation_pending_approvals(conversation);
    assert_eq!(pending.unwrap().len(), 1);
}

#[test]
fn compacting_waits_for_the_run_and_keeps_its_answer() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    for number in 0..4 {
        fixture.say(&format!("question {number}"));
    }
    let (is_asked, go_on) = fixture.hold_answer(text("the answer"));
    let report = std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let run =
            scope.spawn(move || executor.run_conversation_prompt(conversation, "the question"));
        is_asked.recv().unwrap();
        let executor = runtime.turn_executor();
        let compaction = scope.spawn(move || executor.compact_conversation_session(conversation));
        std::thread::sleep(A_WHILE);
        go_on.send(()).unwrap();
        run.join().unwrap().unwrap();
        compaction.join().unwrap().unwrap()
    });
    assert!(report.compacted);
    let messages = fixture.messages();
    assert_eq!(
        messages[messages.len() - 2..],
        ["the question", "the answer"]
    );
}

#[test]
fn nothing_runs_between_the_two_halves_of_a_regeneration() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    fixture.say("one");
    fixture.say("two");
    let prepared = runtime
        .prepare_edit_session(conversation, 1, "two, edited")
        .unwrap();
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let other = scope.spawn(move || executor.run_conversation_prompt(conversation, "three"));
        std::thread::sleep(A_WHILE);
        assert!(!other.is_finished());
        runtime.run_prepared_turn(prepared).unwrap();
        other.join().unwrap().unwrap();
    });
    let expected = ["one", "done", "two, edited", "done", "three", "done"];
    assert_eq!(fixture.messages(), expected);

    // One that is given up holds up nobody.
    drop(
        runtime
            .prepare_regenerate_session(conversation, None)
            .unwrap(),
    );
    fixture.say("three again");
    assert_eq!(fixture.messages().len(), 6);
}

#[test]
fn answers_that_came_while_a_regeneration_waited_are_not_dropped() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    fixture.say("one");
    let executor = runtime.turn_executor();
    let dropped = &executor.dropped_answers(conversation, 0).unwrap();
    let (is_asked, go_on) = fixture.hold_answer(text("news"));
    std::thread::scope(|scope| {
        let running = runtime.turn_executor();
        let run = scope.spawn(move || running.run_conversation_prompt(conversation, "two"));
        is_asked.recv().unwrap();
        let regeneration = scope.spawn(move || {
            let prepared = executor.prepare_regenerate_dropping(conversation, 0, dropped);
            prepared.map(|_| ())
        });
        std::thread::sleep(A_WHILE);
        go_on.send(()).unwrap();
        run.join().unwrap().unwrap();
        regeneration.join().unwrap().unwrap_err();
    });
    assert_eq!(fixture.messages(), ["one", "done", "two", "news"]);
}

#[test]
fn a_conversation_stays_running_between_two_of_its_runs() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    let (is_asked, go_on) = fixture.hold_answer(text("done"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let states = runtime.run_states();
    states.set_listener(Some(Arc::new({
        let (states, seen, id) = (Arc::downgrade(states), seen.clone(), conversation.clone());
        move || {
            seen.lock()
                .unwrap()
                .push(states.upgrade().unwrap().state(&id))
        }
    })));
    std::thread::scope(|scope| {
        let mut runs = Vec::new();
        for prompt in ["one", "two"] {
            let executor = runtime.turn_executor();
            runs.push(scope.spawn(move || executor.run_conversation_prompt(conversation, prompt)));
            if prompt == "one" {
                is_asked.recv().unwrap();
            }
        }
        std::thread::sleep(A_WHILE);
        go_on.send(()).unwrap();
        for run in runs {
            run.join().unwrap().unwrap();
        }
    });
    states.set_listener(None);
    let expected = [ConversationRunState::Running, ConversationRunState::Idle];
    assert_eq!(*seen.lock().unwrap(), expected);
}

#[test]
fn what_a_hook_asked_for_is_no_message_of_the_user_after_a_stop() {
    let fixture = Fixture::new();
    let hook = HookRule {
        id: "goes-on".into(),
        event: HookEvent::Stop,
        command: "sh".into(),
        args: vec!["-c".into(), "cat >/dev/null; echo more >&2; exit 2".into()],
        ..Default::default()
    };
    let settings = fixture.runtime.window_settings();
    settings.upsert_hook(HookScope::Global, hook).unwrap();
    let (failed, fails) = channel();
    let mut answers = 0;
    fixture.adapter.set_script(move |_| {
        answers += 1;
        if answers == 1 {
            return text("done");
        }
        failed.send(()).unwrap();
        unavailable()
    });
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let run = scope.spawn(move || executor.run_conversation_prompt(conversation, "go"));
        fails.recv().unwrap();
        // It pauses before it tries again.
        std::thread::sleep(Duration::from_millis(200));
        runtime.interrupt_conversation(conversation).unwrap();
        assert!(run.join().unwrap().unwrap_err().is_cancelled());
    });
    assert_eq!(fixture.messages(), ["go", "done"]);
}

const ANSWER_FIRST: &str = "请先答复等待中的请求";

impl Fixture {
    /// A command that has to be approved.
    fn command(&self) -> Reply {
        let ask = LiliaPermissionMode::Ask;
        let set = self
            .runtime
            .set_conversation_lilia_permission_mode(&self.conversation, ask);
        set.unwrap();
        let input = json!({ "program": "touch", "args": ["made"] });
        tool_call("call", "terminal.exec", input)
    }

    fn phone(&self, mut request: Value) -> Result<Value, RemoteError> {
        request["taskId"] = json!(self.conversation.as_str());
        self.runtime.remote_handler().handle("phone", request)
    }

    /// As the phone app sends its messages.
    fn submit(&self, turn_id: &str, message: &str) -> Result<Value, RemoteError> {
        let opened = self.phone(json!({ "type": "agent.session.open" }))?;
        let params = json!({
            "session_id": opened["session"]["session_id"],
            "turn_id": turn_id,
            "messages": [{ "role": "user", "content": message }],
        });
        let request = json!({ "method": "submit_turn", "params": params });
        self.phone(json!({ "type": "agent.wire", "envelope": { "request": request } }))
    }

    fn answer(&self) {
        let pending = self
            .phone(json!({ "type": "interaction.pending.read" }))
            .unwrap();
        let pending = &pending["interactions"][0];
        let result = match pending["kind"].as_str() {
            Some("permission_approval") => json!({ "action": "approve" }),
            _ => json!({ "answers": { "q": { "questionId": "q", "value": "yes" } } }),
        };
        let response = json!({
            "taskId": self.conversation.as_str(),
            "requestId": pending["requestId"],
            "kind": pending["kind"],
            "result": result,
        });
        let answered = self.phone(json!({ "type": "interaction.respond", "response": response }));
        assert_eq!(answered.unwrap()["status"], json!("completed"));
    }

    fn events(&self) -> usize {
        let events = self.runtime.conversation_events(&self.conversation);
        events.unwrap().len()
    }

    fn state(&self) -> ConversationRunState {
        self.runtime.run_states().state(&self.conversation)
    }
}

#[test]
fn a_message_during_a_wait_is_refused_untouched_and_can_be_sent_after_the_answer() {
    let fixture = Fixture::new();
    let mut calls = Some(fixture.command());
    let script = move |_: &_| calls.take().unwrap_or_else(|| text("done"));
    fixture.adapter.set_script(script);
    let first = json!({ "type": "chat.send", "content": "touch it" });
    let first = fixture.phone(first).unwrap();
    assert_eq!(first["status"], json!("waiting_approval"));

    let events = fixture.events();
    let send = json!({ "type": "chat.send", "content": "and more", "turnId": "phone-1" });
    for refused in [
        fixture.phone(send.clone()),
        fixture.submit("phone-1", "and more"),
    ] {
        assert_eq!(refused.unwrap_err().message, ANSWER_FIRST);
    }
    assert_eq!(fixture.events(), events);
    assert_eq!(fixture.state(), ConversationRunState::WaitingUser);

    fixture.answer();
    assert_eq!(fixture.phone(send).unwrap()["status"], json!("completed"));
    assert_eq!(
        fixture.messages(),
        ["touch it", "", "done", "and more", "done"]
    );
}

#[test]
fn a_message_behind_a_run_that_begins_to_wait_is_refused() {
    let fixture = Fixture::new();
    let (is_asked, go_on) = fixture.hold_answer(fixture.command());
    std::thread::scope(|scope| {
        let first = scope.spawn(|| fixture.submit("phone-1", "touch it"));
        is_asked.recv().unwrap();
        let second = scope.spawn(|| fixture.submit("phone-2", "and more"));
        std::thread::sleep(A_WHILE);
        assert!(!second.is_finished());
        go_on.send(()).unwrap();
        first.join().unwrap().unwrap();
        let refused = second.join().unwrap().unwrap_err();
        assert_eq!(refused.message, ANSWER_FIRST);
    });
    assert_eq!(fixture.state(), ConversationRunState::WaitingUser);
    fixture.answer();
    fixture.submit("phone-2", "and more").unwrap();
    assert_eq!(
        fixture.messages(),
        ["touch it", "", "done", "and more", "done"]
    );
}

#[test]
fn a_message_that_the_phone_sends_again_is_taken_once() {
    let fixture = Fixture::new();
    let (is_asked, go_on) = fixture.hold_answer(text("done"));
    std::thread::scope(|scope| {
        let first = scope.spawn(|| fixture.submit("phone-1", "one"));
        is_asked.recv().unwrap();
        // The first one is still at work.
        fixture.submit("phone-1", "one").unwrap();
        let behind = [(); 2].map(|()| scope.spawn(|| fixture.submit("phone-2", "two")));
        std::thread::sleep(A_WHILE);
        go_on.send(()).unwrap();
        first.join().unwrap().unwrap();
        for sent in behind {
            sent.join().unwrap().unwrap();
        }
    });
    let expected = ["one", "done", "two", "done"];
    assert_eq!(fixture.messages(), expected);
}

fn unavailable() -> Reply {
    Err(ProtocolError {
        code: "agent.adapter.http_status".into(),
        class: ProtocolErrorClass::RateLimited,
        message: "http 503 service unavailable".into(),
        retry_after_ms: None,
    })
}

#[test]
fn a_message_keeps_its_name_whatever_turn_answers_it() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    let send_again = || {
        let asked = fixture.adapter.requests().len();
        fixture.submit("phone-1", "one").unwrap();
        assert_eq!(fixture.adapter.requests().len(), asked);
    };
    let is_named = || {
        let snapshot = json!({ "type": "timeline.snapshot", "direction": "latest" });
        let timeline = fixture.phone(snapshot).unwrap();
        let events = timeline["events"].as_array().unwrap().iter();
        let names = events.filter_map(|event| event["payload"]["messageId"].as_str());
        names.filter(|name| *name == "phone-1").count() == 1
    };
    let mut failures = 1;
    fixture.adapter.set_script(move |_| {
        if failures > 0 {
            failures -= 1;
            return unavailable();
        }
        text("done")
    });
    fixture.submit("phone-1", "one").unwrap();
    assert_eq!(fixture.adapter.requests().len(), 2);
    send_again();
    assert!(is_named());

    for _ in 0..2 {
        runtime.regenerate_last_reply(conversation).unwrap();
        send_again();
        assert!(is_named());
    }
    assert_eq!(fixture.messages(), ["one", "done"]);
    let other = fixture.submit("phone-1", "something else").unwrap_err();
    assert_eq!(other.code, RemoteError::invalid_request("").code);
    assert_eq!(fixture.messages(), ["one", "done"]);

    for round in 0..2 {
        for number in 0..4 {
            fixture.say(&format!("question {round} {number}"));
        }
        let compacted = runtime.compact_conversation_session(conversation);
        assert!(compacted.unwrap().compacted);
        assert!(!is_named());
        send_again();
    }
}

#[test]
fn the_prompt_of_a_run_is_known_by_its_own_turn_only() {
    let fixture = Fixture::new();
    let mut failures = 1;
    fixture.adapter.set_script(move |_| {
        if failures > 0 {
            failures -= 1;
            return unavailable();
        }
        text("done")
    });
    let input = SaveAutomationInput {
        id: Some("nightly".into()),
        name: "nightly".into(),
        prompt: "nightly".into(),
        conversation_id: Some(fixture.conversation.as_str().to_owned()),
        interval_secs: 60,
        enabled: true,
        ..Default::default()
    };
    let runtime = &fixture.runtime;
    runtime.save_automation(input).unwrap();
    runtime.run_automation_now("nightly").unwrap();
    assert_eq!(fixture.adapter.requests().len(), 2);
    let workspaces = runtime.workspaces();
    let turns = workspaces.user_turns(&fixture.conversation).unwrap();
    let snapshot = json!({ "type": "timeline.snapshot", "direction": "latest" });
    let timeline = fixture.phone(snapshot).unwrap();
    let events = timeline["events"].as_array().unwrap().iter();
    let names = events.filter_map(|event| event["payload"]["messageId"].as_str());
    assert_eq!(names.collect::<Vec<_>>(), turns);
}

#[test]
fn a_message_that_was_edited_can_be_sent_again() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    fixture.submit("phone-1", "one").unwrap();
    let edited = runtime.edit_and_resend_user_message(conversation, 0, "one, edited");
    edited.unwrap();
    fixture.submit("phone-1", "one").unwrap();
    let expected = ["one, edited", "done", "one", "done"];
    assert_eq!(fixture.messages(), expected);
}

#[test]
fn a_message_that_a_hook_rewrote_is_known_by_what_was_sent() {
    let fixture = Fixture::new();
    let rewrite = r#"cat >/dev/null; echo '{"modified_input":{"prompt":"rewritten"}}'"#;
    let hook = HookRule {
        id: "rewrites".into(),
        event: HookEvent::UserPromptSubmit,
        command: "sh".into(),
        args: vec!["-c".into(), rewrite.into()],
        ..Default::default()
    };
    let settings = fixture.runtime.window_settings();
    settings.upsert_hook(HookScope::Global, hook).unwrap();
    for _ in 0..2 {
        fixture.submit("phone-1", "one").unwrap();
    }
    assert_eq!(fixture.messages(), ["rewritten", "done"]);
}

#[test]
fn a_stopped_message_leaves_a_request_that_came_since() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    runtime.interrupt_conversation(conversation).unwrap();
    let mut calls = Some(fixture.command());
    let script = move |_: &_| calls.take().unwrap_or_else(|| text("done"));
    fixture.adapter.set_script(script);
    fixture.submit("phone-1", "touch it").unwrap();
    let events = fixture.events();
    let executor = runtime.turn_executor();
    let id = new_turn_id();
    let recorded =
        executor.record_stopped_prompt(conversation, "stopped", Vec::new(), None, id.clone());
    assert!(matches!(recorded, Err(HarnessError::AnswerFirst)));
    assert_eq!(fixture.events(), events);
    let workspaces = runtime.workspaces();
    assert!(!workspaces.has_message(conversation, &id).unwrap());
    fixture.answer();
    assert_eq!(fixture.messages(), ["touch it", "", "done"]);
}

#[test]
fn a_message_whose_answer_fails_was_taken_all_the_same() {
    let fixture = Fixture::new();
    fixture.adapter.set_script(|_| {
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::Authentication,
            message: "http 401 unauthorized".into(),
            retry_after_ms: None,
        })
    });
    for _ in 0..2 {
        fixture.submit("phone-1", "one").unwrap();
    }
    let workspaces = fixture.runtime.workspaces();
    let turns = workspaces.user_turns(&fixture.conversation).unwrap();
    assert_eq!(turns, ["phone-1"]);
    assert_eq!(fixture.state(), ConversationRunState::Failed);

    fixture.adapter.set_script(|_| text("done"));
    fixture.say("two");
    assert_eq!(fixture.messages(), ["one", "two", "done"]);
}

#[test]
fn a_compaction_leaves_a_request_that_waits_answerable() {
    let fixture = Fixture::new();
    for number in 0..4 {
        fixture.say(&format!("question {number}"));
    }
    let question = json!({ "questions": [{ "id": "q", "question": "One?", "mode": "text" }] });
    for call in [fixture.command(), tool_call("ask", "ask_user", question)] {
        let mut calls = Some(call);
        let script = move |_: &_| calls.take().unwrap_or_else(|| text("done"));
        fixture.adapter.set_script(script);
        let runtime = &fixture.runtime;
        let run = runtime.run_conversation_prompt(&fixture.conversation, "go");
        run.unwrap();
        assert_eq!(fixture.state(), ConversationRunState::WaitingUser);

        let events = fixture.events();
        let compacted = runtime.compact_conversation_session(&fixture.conversation);
        assert!(matches!(
            compacted,
            Err(HarnessError::AnswerBeforeCompacting)
        ));
        assert_eq!(fixture.events(), events);
        fixture.answer();
    }
    let compacted = fixture
        .runtime
        .compact_conversation_session(&fixture.conversation);
    assert!(compacted.unwrap().compacted);
}

#[test]
fn a_context_that_no_summary_makes_smaller_loses_no_message_and_is_not_summarized_for_each() {
    let fixture = Fixture::new();
    fixture.adapter.set_script(|_| {
        text("done").map(|mut reply| {
            reply.usage.input_tokens = 1_000_000;
            reply
        })
    });
    let mut expected = Vec::new();
    for number in 0..5 {
        let prompt = format!("question {number}");
        fixture.say(&prompt);
        expected.extend([prompt, "done".to_owned()]);
        assert_eq!(fixture.messages(), expected);
    }
    assert_eq!(fixture.adapter.requests().len(), 5);

    fixture.say(&"long question ".repeat(4_000));
    for prompt in ["after it", "after that", "later"] {
        fixture.say(prompt);
    }
    assert_eq!(fixture.adapter.requests().len(), 9 + 1);
    let messages = fixture.messages();
    assert_eq!(messages[messages.len() - 2..], ["later", "done"]);
}

fn knows(request: &ModelGenerateRequest, prompt: &str) -> bool {
    let mut messages = request.request.messages.iter();
    messages.any(|one| one.role == AgentRole::User && one.content.contains(prompt))
}

#[test]
fn only_a_message_that_the_provider_may_take_goes_into_the_next_request() {
    use ProtocolErrorClass::{Authentication, NonRetryable, Protocol, RateLimited, Retryable};
    let cases = [
        (NonRetryable, "http 400: no image input", false),
        (Protocol, "http 200: not what was expected", false),
        (Authentication, "http 403: flagged by moderation", false),
        (RateLimited, "http 429: request too large", false),
        (RateLimited, "http 429: extra usage is required", false),
        (Authentication, "http 403: <!doctype html><html>", false),
        (Retryable, "http 500: unexpected", false),
        (Retryable, "http 503: overloaded", true),
        (Authentication, "http 403: no access", true),
        (RateLimited, "http 429: try later", true),
    ];
    for (class, message, is_known) in cases {
        let fixture = Fixture::new();
        fixture.say("zero");
        fixture.adapter.set_script(move |request| {
            if !knows(request, "odd words") {
                return text("done");
            }
            Err(ProtocolError {
                code: "agent.adapter.http_status".into(),
                class: class.clone(),
                message: message.into(),
                retry_after_ms: Some(1),
            })
        });
        let failed = (fixture.runtime).run_conversation_prompt(&fixture.conversation, "odd words");
        assert!(failed.is_err(), "{message}");
        if is_known {
            fixture.adapter.set_script(|_| text("done"));
        }
        fixture.say("next");
        let requests = fixture.adapter.requests();
        let is_sent = knows(requests.last().unwrap(), "odd words");
        assert_eq!(is_sent, is_known, "{message}");
    }
}

#[test]
fn an_image_that_a_local_server_cannot_take_does_not_block_the_conversation() {
    let fixture = Fixture::new();
    let is_image = |part: &AgentContentPart| matches!(part, AgentContentPart::Image { .. });
    fixture.adapter.set_script(move |request| {
        let messages = &request.request.messages;
        if !messages.iter().any(|one| one.parts.iter().any(is_image)) {
            return text("done");
        }
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::Retryable,
            message: "model endpoint returned HTTP 500: image input is not supported - hint: if \
                      this is unexpected, you may need to provide the mmproj"
                .into(),
            retry_after_ms: Some(1),
        })
    });
    fixture.say("zero");
    let path = fixture._dirs[1].path().join("a.png");
    std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
    let resource = json!({
        "ref_id": "img-1",
        "resource_id": {
            "kind_id": "attachment", "slot_id": "img-1", "generation": 1, "version": 1
        },
        "semantic": "frozen_value",
        "provider_id": "lilia.media",
        "resource_kind": "attachment",
        "schema": "bytes",
        "version": 1,
        "generation": 1,
        "access": {
            "type": "mmap_file", "path": path, "offset": 0, "len": 8, "readonly": true
        },
        "size_hint": 8,
        "content_hash": null,
        "lifetime": "persistent",
        "lease": null,
        "seal_state": "sealed",
    });
    let image = AgentContentPart::Image {
        resource: serde_json::from_value(resource).unwrap(),
        mime_type: "image/png".into(),
        width: Some(1),
        height: Some(1),
        size_bytes: Some(8),
        provenance: None,
    };
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    let refused = runtime.run_conversation_prompt_with_parts(conversation, "look", vec![image]);
    assert!(matches!(refused, Err(HarnessError::MessageRefused(_))));
    fixture.say("without it");
}

#[test]
fn a_smaller_window_is_made_room_for_right_after_a_compaction() {
    let with_window = |adapter: &Arc<ScriptedAdapter>, id: &str, window: u64| {
        let limits = LiliaModelLimits {
            context_window: Some(window),
            max_output_tokens: Some(4_096),
        };
        LiliaProviderConfig::WithOptions {
            base: Box::new(adapter.config(id, "scripted-model")),
            models: Vec::new(),
            proxy_url: None,
            custom_headers: BTreeMap::new(),
            context_window_override: Some(window),
            model_limits: BTreeMap::from([("scripted-model".to_owned(), limits)]),
        }
    };
    let fixture = Fixture::with_providers(|adapter| {
        vec![
            with_window(adapter, "scripted", 200_000),
            with_window(adapter, "small", 32_000),
        ]
    });
    let long = "long question ".repeat(7_000);
    fixture.say(&long);
    fixture.say(&long);
    let mut is_full = true;
    fixture.adapter.set_script(move |_| {
        text("done").map(|mut reply| {
            if std::mem::take(&mut is_full) {
                reply.usage.input_tokens = 180_000;
            }
            reply
        })
    });
    fixture.say(&long);
    fixture.say("go on");
    assert_eq!(fixture.adapter.requests().len(), 4 + 1);
    let runtime = &fixture.runtime;
    let small = runtime.set_conversation_provider_override(&fixture.conversation, Some("small"));
    small.unwrap();
    fixture.say("later");
    let requests = fixture.adapter.requests();
    let size = |request: &ModelGenerateRequest| -> usize {
        let messages = request.request.messages.iter();
        messages.map(|one| one.content.len() / 4).sum()
    };
    assert!(size(requests.last().unwrap()) < 25_000);
}
