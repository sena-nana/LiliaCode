#![cfg(unix)]

//! A stop holds from the moment something is wanted, whatever has yet to happen before it runs.

mod support;

use std::sync::Arc;
use std::time::Duration;

use lilia_contracts::{ConversationId, ConversationWorkspace, ProductWorkflowRunStatus};
use lilia_harness::{
    AgentContentPart, AgentRunStatus, HookEvent, HookRule, HookScope, LiliaHarnessOptions,
    LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode, RemoteCommandHandler, SaveAutomationInput,
    new_turn_id,
};
use mutsuki_agent_contracts::{ProtocolError, ProtocolErrorClass};
use serde_json::json;
use support::{ScriptedAdapter, text, tool_call};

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
        let conversation = runtime.create_conversation(None, "stopping").unwrap().id;
        Self {
            _dirs: dirs,
            adapter,
            runtime,
            conversation,
        }
    }

    fn slow_hook(&self, event: HookEvent) {
        let hook = HookRule {
            id: "slow".into(),
            event,
            command: "sh".into(),
            args: vec!["-c".into(), "cat >/dev/null; sleep 0.5".into()],
            ..Default::default()
        };
        let settings = self.runtime.window_settings();
        settings.upsert_hook(HookScope::Global, hook).unwrap();
    }

    /// Runs `prompt` and stops it while the hook runs, which comes after `requests` to the model.
    fn stop_during_hook(&self, prompt: &str, parts: Vec<AgentContentPart>, requests: usize) {
        std::thread::scope(|scope| {
            let executor = self.runtime.turn_executor();
            let conversation = &self.conversation;
            let run = scope.spawn(move || {
                executor.run_conversation_prompt_with_parts(conversation, prompt, parts)
            });
            while self.adapter.requests().len() < requests {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(200));
            self.runtime.interrupt_conversation(conversation).unwrap();
            assert!(run.join().unwrap().unwrap_err().is_cancelled());
        });
    }

    fn times_said(&self, prompt: &str) -> usize {
        let messages = self.messages().into_iter();
        messages.filter(|(content, _)| content == prompt).count()
    }

    fn messages(&self) -> Vec<(String, usize)> {
        let messages = self.runtime.conversation_messages(&self.conversation);
        let messages = messages.unwrap().into_iter();
        messages
            .map(|message| (message.content, message.parts.len()))
            .collect()
    }
}

#[test]
fn a_stop_before_a_run_begins_holds_for_that_run_only() {
    let fixture = Fixture::new();
    let executor = fixture.runtime.turn_executor();
    // There is no session yet that could be interrupted.
    fixture
        .runtime
        .interrupt_conversation(&fixture.conversation)
        .unwrap();
    let stopped = executor.run_conversation_prompt(&fixture.conversation, "stop me");
    assert!(stopped.unwrap_err().is_cancelled());
    assert!(fixture.adapter.requests().is_empty());
    assert_eq!(fixture.messages(), []);

    let executor = fixture.runtime.turn_executor();
    let run = executor.run_conversation_prompt(&fixture.conversation, "go on");
    assert_eq!(run.unwrap().status, AgentRunStatus::Completed);

    let executor = fixture.runtime.turn_executor();
    let interrupted = fixture
        .runtime
        .interrupt_conversation(&fixture.conversation);
    interrupted.unwrap();
    let rewound = executor.prepare_regenerate_session(&fixture.conversation, None);
    assert!(rewound.unwrap_err().is_cancelled());
    assert_eq!(fixture.messages().len(), 2, "nothing was dropped");
}

#[test]
fn a_message_stopped_during_its_hook_is_kept_with_its_attachments() {
    let fixture = Fixture::new();
    fixture.slow_hook(HookEvent::UserPromptSubmit);
    let part = AgentContentPart::Text {
        text: "attached".into(),
    };
    fixture.stop_during_hook("stop me", vec![part], 0);
    assert!(fixture.adapter.requests().is_empty());
    assert_eq!(fixture.messages(), [("stop me".to_owned(), 1)]);

    let again = fixture
        .runtime
        .prepare_regenerate_session(&fixture.conversation, None)
        .unwrap();
    assert_eq!((again.prompt.as_str(), again.parts.len()), ("stop me", 1));
    let run = fixture.runtime.run_prepared_turn(again).unwrap();
    assert_eq!(run.status, AgentRunStatus::Completed);
}

#[test]
fn a_turn_stopped_while_a_hook_judges_its_call_does_not_wait_for_an_answer() {
    let fixture = Fixture::new();
    let ask = LiliaPermissionMode::Ask;
    let set = fixture
        .runtime
        .set_conversation_lilia_permission_mode(&fixture.conversation, ask);
    set.unwrap();
    fixture.slow_hook(HookEvent::PermissionRequest);
    fixture.adapter.set_script(|_| {
        let input = json!({ "program": "touch", "args": ["made"] });
        tool_call("call", "terminal.exec", input)
    });
    fixture.stop_during_hook("stop me", Vec::new(), 1);
    let pending = fixture
        .runtime
        .conversation_pending_approvals(&fixture.conversation);
    assert!(pending.unwrap().is_empty());
    assert_eq!(fixture.adapter.requests().len(), 1);

    fixture.adapter.set_script(|_| text("done"));
    let next = fixture
        .runtime
        .run_conversation_prompt(&fixture.conversation, "go on");
    assert_eq!(next.unwrap().status, AgentRunStatus::Completed);
}

#[test]
fn a_message_sent_right_after_a_stop_follows_the_stopped_one() {
    let fixture = Fixture::new();
    let runtime = &fixture.runtime;
    fixture.adapter.set_script(|_| {
        std::thread::sleep(Duration::from_millis(5));
        text("done")
    });
    for round in 0..60 {
        let conversation = &runtime.create_conversation(None, "stopping").unwrap().id;
        std::thread::scope(|scope| {
            let executor = runtime.turn_executor();
            scope.spawn(move || executor.run_conversation_prompt(conversation, "stop me"));
            std::thread::sleep(Duration::from_micros(round * 300));
            runtime.interrupt_conversation(conversation).unwrap();
            let executor = runtime.turn_executor();
            let run = executor.run_conversation_prompt(conversation, "go on");
            assert_eq!(run.unwrap().status, AgentRunStatus::Completed);
        });
        let messages = runtime.conversation_messages(conversation).unwrap();
        let said = messages.iter().filter(|said| said.content == "go on");
        assert_eq!(said.count(), 1);
    }
}

#[test]
fn a_stop_reaches_a_message_that_waits_behind_a_run() {
    let fixture = Fixture::new();
    let (runtime, conversation) = (&fixture.runtime, &fixture.conversation);
    let input = SaveAutomationInput {
        id: Some("nightly".into()),
        name: "nightly".into(),
        prompt: "go".into(),
        conversation_id: Some(conversation.as_str().to_owned()),
        ..Default::default()
    };
    runtime.save_automation(input).unwrap();
    let (begun, begins) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
    fixture.adapter.set_script(move |_| {
        begun.send(()).unwrap();
        may_go_on.recv().unwrap();
        text("done")
    });
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let run = scope.spawn(move || executor.run_automation_now("nightly"));
        begins.recv().unwrap();
        let executor = runtime.turn_executor();
        let waits = scope.spawn(move || executor.run_conversation_prompt(conversation, "waits"));
        std::thread::sleep(Duration::from_secs(1));
        assert!(!waits.is_finished());
        runtime.interrupt_conversation(conversation).unwrap();
        go_on.send(()).unwrap();
        assert!(waits.join().unwrap().unwrap_err().is_cancelled());
        let _ = run.join().unwrap();
    });
    assert!(begins.try_recv().is_err(), "the model was asked again");
    assert_eq!(fixture.times_said("waits"), 1);
}

#[test]
fn a_stop_does_not_reach_an_automation_that_starts_later() {
    let fixture = Fixture::new();
    let (runtime, stopped) = (&fixture.runtime, &fixture.conversation);
    let other = runtime.create_conversation(None, "other").unwrap().id;
    for (name, conversation) in [("a", &other), ("b", stopped)] {
        let input = SaveAutomationInput {
            id: Some(name.into()),
            name: name.into(),
            prompt: format!("automation {name}"),
            interval_secs: 3_600,
            conversation_id: Some(conversation.as_str().to_owned()),
            enabled: true,
            ..Default::default()
        };
        runtime.save_automation(input).unwrap();
    }
    let (begun, begins) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
    let mut first = true;
    fixture.adapter.set_script(move |_| {
        if std::mem::take(&mut first) {
            begun.send(()).unwrap();
            may_go_on.recv().unwrap();
        }
        text("done")
    });
    let executor = runtime.turn_executor();
    let (report, reports) = std::sync::mpsc::channel();
    let start_due = || {
        let report = report.clone();
        executor.start_due_automations(move |ended| report.send(ended).unwrap());
    };
    std::thread::scope(|scope| {
        let user = runtime.turn_executor();
        let user = scope.spawn(move || user.run_conversation_prompt(stopped, "question"));
        begins.recv().unwrap();
        // Only one of them finds a place.
        start_due();
        runtime.interrupt_conversation(stopped).unwrap();
        go_on.send(()).unwrap();
        assert!(user.join().unwrap().unwrap_err().is_cancelled());
        start_due();
    });
    drop(report);
    let runs = reports.iter().filter_map(Result::unwrap);
    let mut ends: Vec<_> = runs.map(|run| (run.automation_id, run.status)).collect();
    ends.sort_by(|one, other| one.0.cmp(&other.0));
    let completed = |id: &str| (id.to_owned(), ProductWorkflowRunStatus::Completed);
    assert_eq!(ends, [completed("a"), completed("b")]);
}

#[test]
fn a_message_of_the_phone_is_never_lost_when_it_is_stopped() {
    let fixture = Fixture::new();
    let root = fixture._dirs[1].path();
    let git = |args: &[&str]| {
        let mut git = std::process::Command::new("git");
        let made = git.arg("-C").arg(root).args(args).output().unwrap();
        assert!(made.status.success(), "{made:?}");
    };
    std::fs::write(root.join("file.txt"), "text").unwrap();
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-qm",
        "one",
    ]);
    let runtime = &fixture.runtime;
    let phone = runtime.remote_handler();
    for round in 0..12 {
        let made = runtime.create_conversation(None, "phone").unwrap();
        let (id, revision) = (made.id, made.revision.into());
        let isolated = ConversationWorkspace::PlannedWorktree {
            branch: None,
            from: None,
        };
        let planned = runtime.set_conversation_workspace(&id, isolated, revision);
        planned.unwrap();
        std::thread::scope(|scope| {
            let send = json!({ "type": "chat.send", "taskId": id.as_str(), "content": "hi" });
            let phone = &phone;
            let sent = scope.spawn(move || phone.handle("phone", send));
            std::thread::sleep(Duration::from_millis(1 + 2 * round));
            runtime.interrupt_conversation(&id).unwrap();
            let _ = sent.join().unwrap();
        });
        let messages = runtime.conversation_messages(&id).unwrap();
        let said = messages.iter().filter(|said| said.content == "hi");
        assert_eq!(said.count(), 1, "stopped in round {round}");
    }
}

#[test]
fn a_message_stopped_before_it_is_tried_again_is_there_once() {
    let fixture = Fixture::new();
    fixture.adapter.set_script(|_| {
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::RateLimited,
            message: "http 503 service unavailable".into(),
            retry_after_ms: None,
        })
    });
    for (round, requests) in [1, 2].into_iter().enumerate() {
        let before = fixture.adapter.requests().len();
        let prompt = format!("stopped {round}");
        fixture.stop_during_hook(&prompt, Vec::new(), before + requests);
        assert_eq!(fixture.times_said(&prompt), 1);
        let turns = fixture
            .runtime
            .workspaces()
            .user_turns(&fixture.conversation);
        assert_eq!(turns.unwrap().len(), round + 1);
    }
}

#[test]
fn a_message_stopped_before_it_was_sent_is_recorded_unless_a_hook_refuses_it() {
    let fixture = Fixture::new();
    let conversation = &fixture.conversation;
    let record = |prompt: &str| {
        let part = AgentContentPart::Text {
            text: "attached".into(),
        };
        let executor = fixture.runtime.turn_executor();
        executor.record_stopped_prompt(conversation, prompt, vec![part], None, new_turn_id())
    };
    record("nobody stopped this").unwrap();
    assert_eq!(fixture.messages(), []);
    fixture
        .runtime
        .interrupt_conversation(conversation)
        .unwrap();
    record("").unwrap();
    assert_eq!(fixture.messages(), [(String::new(), 1)]);

    let hook = HookRule {
        id: "refuses".into(),
        event: HookEvent::UserPromptSubmit,
        command: "sh".into(),
        args: vec!["-c".into(), "cat >/dev/null; exit 2".into()],
        ..Default::default()
    };
    let settings = fixture.runtime.window_settings();
    settings.upsert_hook(HookScope::Global, hook).unwrap();
    record("secret").unwrap_err();
    assert_eq!(fixture.times_said("secret"), 0);
    assert!(fixture.adapter.requests().is_empty());
}
