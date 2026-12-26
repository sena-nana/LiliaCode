#![cfg(unix)]

//! Runs of one conversation that meet each other.

mod support;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRole, AgentRunStatus, ConversationRunState, HookEvent, HookRule, HookScope,
    LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode, SaveAutomationInput,
};
use mutsuki_agent_contracts::{ProtocolError, ProtocolErrorClass};
use serde_json::json;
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
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let adapter = ScriptedAdapter::with_script(|_| text("done"));
        let options = LiliaHarnessOptions {
            workspace_root: Some(dirs[1].path().to_path_buf()),
            providers: vec![adapter.config("scripted", "scripted-model")],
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
    let input = json!({ "program": "touch", "args": ["made"] });
    let (is_asked, go_on) = fixture.hold_answer(tool_call("call", "terminal.exec", input));
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let of_user =
            scope.spawn(move || executor.run_conversation_prompt(conversation, "touch it"));
        is_asked.recv().unwrap();
        let executor = runtime.turn_executor();
        let automation = scope.spawn(move || executor.tick_due_automations());
        std::thread::sleep(A_WHILE);
        assert!(!automation.is_finished());
        go_on.send(()).unwrap();
        let of_user = of_user.join().unwrap().unwrap();
        assert_eq!(of_user.status, AgentRunStatus::WaitingApproval);
        let _ = automation.join().unwrap();
    });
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
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::RateLimited,
            message: "http 503 service unavailable".into(),
            retry_after_ms: None,
        })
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
