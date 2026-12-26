//! 停止之后，消息要么在对话中，要么回到输入框。

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRunStatus, ConversationRunState, HookEvent, HookRule, HookScope, LiliaPermissionMode,
};
use mutsuki_agent_contracts::{ProtocolError, ProtocolErrorClass};
use nana_ui::RuntimeProgramUpdate;
use nana_ui::runtime::view::StorePath;
use nana_ui_platform::WindowId;
use nana_ui_platform::host::WindowCommand;

use super::found_messages::Running;
use super::replace_answers::{Conversation, run, write};
use super::support::{Reply, text, tool_call};
use crate::messages::{ConversationMsg, DesktopMessage};
use crate::store::{
    ComposerAttachmentRow, ComposerStoreStoreFields, ConversationStoreStoreFields,
    LiveStreamStoreStoreFields, QueuedPromptItem, ShellStoreStoreFields, TimelineStoreStoreFields,
    WorkbenchStoreStoreFields,
};
use crate::timeline::TimelineRole;

const MAIN: WindowId = WindowId::PRIMARY;
const ANSWER: &str = "新的回答";
/// Uneven steps, so that the stops meet every part of a start.
const DELAYS_MS: [u64; 24] = [
    0, 1, 2, 3, 4, 5, 7, 8, 9, 11, 13, 14, 16, 18, 21, 23, 26, 29, 33, 37, 42, 47, 53, 60,
];

fn note(root: &std::path::Path) -> ComposerAttachmentRow {
    let path = root.join("note.txt");
    std::fs::write(&path, "note\n").unwrap();
    ComposerAttachmentRow {
        id: "note".into(),
        filename: "note.txt".into(),
        mime_type: "text/plain".into(),
        stored_path: path.display().to_string(),
        size_bytes: 5,
        is_image: false,
        width: None,
        height: None,
    }
}

impl Conversation {
    /// The answers come later than any of [`DELAYS_MS`].
    fn answer_late(&self) {
        self.adapter.set_script(|_| {
            std::thread::sleep(Duration::from_millis(150));
            text(ANSWER)
        });
    }

    fn home(&self) -> std::path::PathBuf {
        let harness = self.running.host.program().state.inner.harness_arc();
        let harness = harness.read().unwrap();
        harness.paths().home().to_path_buf()
    }

    fn close_last_window(&mut self) {
        self.running.host.apply_update(RuntimeProgramUpdate {
            window_commands: vec![WindowCommand::Close(MAIN)],
            ..Default::default()
        });
        while self.running.host.windows().count() > 0 {
            self.running.turn();
        }
    }

    #[cfg(unix)]
    fn add_prompt_hook(&self, command: &str) {
        let harness = self.running.host.program().state.inner.harness_arc();
        let harness = harness.read().unwrap();
        let hook = HookRule {
            id: "hook".into(),
            event: HookEvent::UserPromptSubmit,
            command: "sh".into(),
            args: vec!["-c".into(), command.into()],
            ..Default::default()
        };
        let settings = harness.window_settings();
        settings.upsert_hook(HookScope::Global, hook).unwrap();
    }

    fn attachments(&self) -> Vec<ComposerAttachmentRow> {
        let composer = self.running.store(MAIN).conversation().composer();
        composer.composer_attachments().get_untracked()
    }

    /// Without the pause of a turn of the loop, so that a stop can follow at once.
    fn dispatch_now(&mut self, message: ConversationMsg) {
        let host = &self.running.host;
        host.context_for(MAIN)
            .dispatch(DesktopMessage::from(message));
        self.running.host.turn();
    }

    fn compose(&mut self, prompt: &str, attachments: Vec<ComposerAttachmentRow>) {
        self.dispatch(ConversationMsg::DraftPromptChanged(prompt.into()));
        let composer = self.running.store(MAIN).conversation().composer();
        composer.composer_attachments().set(attachments);
    }

    fn stop_after(&mut self, delay_ms: u64) {
        std::thread::sleep(Duration::from_millis(delay_ms));
        self.dispatch_now(ConversationMsg::StopGeneration);
        self.running
            .turn_until("it is stopped", |running| !Self::is_running(running));
    }

    fn is_running(running: &Running) -> bool {
        let live = running.store(MAIN).conversation().live();
        let runs = live.generating_conversation_ids().get_untracked();
        !runs.is_empty()
    }

    fn wait_until_it_runs(&mut self) {
        self.running.turn_until("it runs", Self::is_running);
    }

    fn is_shown(running: &Running, role: TimelineRole, words: &str) -> bool {
        let timeline = running.store(MAIN).conversation().timeline();
        let rows = timeline.timeline_entries().get_untracked();
        rows.iter()
            .any(|row| row.role == role && row.markdown.contains(words))
    }

    fn assert_is_kept_once(&mut self, prompt: &str, attachments: &[ComposerAttachmentRow]) {
        let prompts = self.prompts();
        let recorded = prompts.iter().filter(|sent| sent.contains(prompt));
        let recorded: Vec<_> = recorded.collect();
        if self.draft().is_empty() {
            assert_eq!(recorded.len(), 1, "{prompt} is in the conversation");
            for attachment in attachments {
                assert!(recorded[0].contains(&attachment.filename));
            }
            self.running.turn_until("the message is shown", |running| {
                Self::is_shown(running, TimelineRole::User, prompt)
            });
        } else {
            assert_eq!(self.draft(), prompt);
            assert_eq!(self.attachments(), attachments);
            assert_eq!(recorded.len(), 0, "{prompt} is in the composer");
        }
    }

    /// Waits until the last row of the user is that of the last recorded message.
    fn wait_for_rows(&mut self) {
        let id = ConversationId::new(&self.id).unwrap();
        let recorded = {
            let harness = self.running.host.program().state.inner.harness_arc();
            let harness = harness.read().unwrap();
            harness.workspaces().user_turns(&id).unwrap().pop()
        };
        self.running.turn_until("the message is shown", |running| {
            let timeline = running.store(MAIN).conversation().timeline();
            let rows = timeline.timeline_entries().get_untracked();
            let mut of_user = rows.iter().filter(|row| row.role == TimelineRole::User);
            of_user.next_back().map(|row| &row.turn_id) == Some(&recorded)
        });
    }

    fn assert_is_unanswered(&mut self) {
        self.running.turn_for(Duration::from_millis(30));
        assert!(!Self::is_shown(&self.running, TimelineRole::Reply, ANSWER));
    }
}

#[test]
fn a_message_is_never_lost_and_never_answered_whenever_it_is_stopped() {
    let mut conversation = Conversation::open(vec![vec![]]);
    conversation.answer_late();
    for delay_ms in DELAYS_MS {
        let prompt = format!("停在第 {delay_ms} 毫秒。");
        let attachments = match delay_ms % 2 {
            0 => vec![note(&conversation.root)],
            _ => Vec::new(),
        };
        conversation.compose(&prompt, attachments.clone());
        conversation.dispatch_now(ConversationMsg::SubmitPrompt);
        conversation.stop_after(delay_ms);
        conversation.assert_is_kept_once(&prompt, &attachments);
        conversation.assert_is_unanswered();
    }

    conversation.compose("现在回答", Vec::new());
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation.wait_for_answer();
}

#[test]
fn a_message_is_never_lost_right_after_an_undo_was_taken_back() {
    let mut conversation = Conversation::open(vec![vec![write("new.txt", "new\n")]]);
    conversation.answer_late();
    let undoing = conversation.running.host.program().state.inner.undoing();
    for delay_ms in DELAYS_MS {
        let prompt = format!("停在第 {delay_ms} 毫秒。");
        conversation.compose(&prompt, Vec::new());
        let taking_back = undoing.begin(&conversation.id).unwrap();
        conversation.dispatch_now(ConversationMsg::SubmitPrompt);
        conversation.running.turn();
        drop(taking_back);
        conversation.stop_after(delay_ms);
        conversation.assert_is_kept_once(&prompt, &[]);
        conversation.assert_is_unanswered();
    }
}

#[test]
fn a_message_that_is_regenerated_is_still_there_whenever_it_is_stopped() {
    let mut conversation = Conversation::open(vec![vec![], vec![]]);
    conversation.answer_late();
    let undoing = conversation.running.host.program().state.inner.undoing();
    for delay_ms in DELAYS_MS {
        let row = conversation.row(TimelineRole::User, 1);
        let taking_back = undoing.begin(&conversation.id).unwrap();
        conversation.dispatch(ConversationMsg::TimelineRegenerate(row));
        conversation.wait_until_it_runs();
        drop(taking_back);
        conversation.stop_after(delay_ms);
        assert_eq!(conversation.prompts(), ["问题 0", "问题 1"]);
        conversation.wait_for_rows();
        conversation.assert_is_unanswered();
    }
}

#[test]
fn an_edited_message_is_never_lost_whenever_it_is_stopped() {
    let mut conversation = Conversation::open(vec![vec![], vec![]]);
    conversation.answer_late();
    let mut original = String::from("问题 1");
    for delay_ms in DELAYS_MS {
        let prompt = format!("停在第 {delay_ms} 毫秒。");
        conversation.resend(1, &prompt);
        // It is first looked up what the old answer did.
        conversation.wait_until_it_runs();
        conversation.stop_after(delay_ms);
        if conversation.draft().is_empty() {
            assert_eq!(conversation.prompts(), ["问题 0", &prompt]);
            original = prompt;
        } else {
            // Nothing was replaced, so it is still an edit of the original.
            assert_eq!(conversation.draft(), prompt);
            assert_eq!(conversation.prompts(), ["问题 0", &original]);
            assert_eq!(conversation.is_editing(), Some(1));
            conversation.dispatch(ConversationMsg::CancelEditUserMessage);
        }
        conversation
            .running
            .turn_until("the message is shown", |running| {
                Conversation::is_shown(running, TimelineRole::User, &original)
            });
        conversation.assert_is_unanswered();
    }
}

#[test]
fn a_message_stopped_next_to_a_newer_draft_is_in_the_conversation() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let undoing = conversation.running.host.program().state.inner.undoing();
    for prompt in ["继续", ""] {
        let taking_back = undoing.begin(&conversation.id).unwrap();
        conversation.compose(prompt, vec![note(&conversation.root)]);
        conversation.dispatch(ConversationMsg::SubmitPrompt);
        conversation.compose("新的草稿", Vec::new());
        conversation.stop_after(20);
        drop(taking_back);
        assert_eq!(conversation.draft(), "新的草稿");
        let last = conversation.prompts().pop().unwrap();
        assert!(last.contains(prompt) && last.contains("note.txt"));
        conversation.wait_for_rows();
        conversation.assert_is_unanswered();
        conversation.compose("", Vec::new());
    }
    assert_eq!(conversation.prompts().len(), 3);
}

#[test]
fn a_message_that_is_sent_at_once_goes_before_the_one_it_stops() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let (answer, answers) = std::sync::mpsc::channel::<()>();
    conversation.adapter.set_script(move |_| {
        let _ = answers.recv();
        text(ANSWER)
    });
    conversation.compose("先问", Vec::new());
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation.wait_until_it_runs();
    for prompt in ["甲", "乙", "丙"] {
        conversation.compose(prompt, Vec::new());
        conversation.dispatch(ConversationMsg::SubmitPrompt);
    }
    let queue = |running: &Running| {
        let composer = running.store(MAIN).conversation().composer();
        composer.queued_prompts().get_untracked()
    };
    let undoing = conversation.running.host.program().state.inner.undoing();
    let taking_back = undoing.begin(&conversation.id).unwrap();
    // From now on nothing waits for its answer.
    drop(answer);
    conversation
        .running
        .turn_until("the first one is sent", |running| queue(running).len() == 2);
    let last = queue(&conversation.running).pop().unwrap();
    assert_eq!(last.prompt, "丙");
    conversation.dispatch(ConversationMsg::SteerQueuedPrompt(last.id));
    drop(taking_back);
    conversation
        .running
        .turn_until("everything is answered", |running| {
            queue(running).is_empty() && !Conversation::is_running(running)
        });
    assert_eq!(conversation.prompts(), ["问题 0", "先问", "丙", "甲", "乙"]);
}

#[test]
fn a_message_that_was_not_sent_before_the_program_ended_is_kept() {
    for newer in ["", "新的草稿"] {
        let mut conversation = Conversation::open(vec![vec![]]);
        let home = conversation.home();
        let undoing = conversation.running.host.program().state.inner.undoing();
        let _taking_back = undoing.begin(&conversation.id).unwrap();
        conversation.compose("别丢了这句话", vec![note(&conversation.root)]);
        conversation.dispatch(ConversationMsg::SubmitPrompt);
        conversation.compose(newer, Vec::new());
        conversation.close_last_window();
        let kept = std::fs::read_to_string(home.join("view-state/drafts.json")).unwrap();
        assert!(kept.contains("别丢了这句话") && kept.contains("note.txt"));
        assert!(kept.contains(newer));
    }
}

#[cfg(unix)]
#[test]
fn a_stopped_message_is_kept_when_the_program_ends_before_it_is_recorded() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let recording = conversation.root.join("recording");
    let command = format!("cat >/dev/null; touch '{}'; sleep 1", recording.display());
    conversation.add_prompt_hook(&command);
    let home = conversation.home();
    let undoing = conversation.running.host.program().state.inner.undoing();
    let _taking_back = undoing.begin(&conversation.id).unwrap();
    conversation.compose("别丢了这句话", vec![note(&conversation.root)]);
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation.compose("新的草稿", Vec::new());
    conversation.dispatch(ConversationMsg::StopGeneration);
    conversation
        .running
        .turn_until("it is being recorded", |_| recording.exists());
    conversation.close_last_window();
    let kept = std::fs::read_to_string(home.join("view-state/drafts.json")).unwrap();
    assert!(kept.contains("别丢了这句话") && kept.contains("note.txt"));
    assert!(kept.contains("新的草稿"));
}

#[cfg(unix)]
#[test]
fn a_stopped_message_that_cannot_be_recorded_waits_in_the_queue() {
    let mut conversation = Conversation::open(vec![vec![]]);
    conversation.add_prompt_hook("cat >/dev/null; exit 2");
    let undoing = conversation.running.host.program().state.inner.undoing();
    let taking_back = undoing.begin(&conversation.id).unwrap();
    let attachments = vec![note(&conversation.root)];
    conversation.compose("别丢了这句话", attachments.clone());
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation.compose("新的草稿", Vec::new());
    conversation.stop_after(20);
    drop(taking_back);
    let composer = conversation.running.store(MAIN).conversation().composer();
    let queued = composer.queued_prompts().get_untracked();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].prompt, "别丢了这句话");
    assert_eq!(queued[0].attachments, attachments);
    assert_eq!(conversation.draft(), "新的草稿");
    assert_eq!(conversation.prompts(), ["问题 0"]);
}

#[cfg(unix)]
#[test]
fn a_stop_during_a_slow_prompt_hook_holds() {
    let mut conversation = Conversation::open(vec![vec![]]);
    conversation.add_prompt_hook("cat >/dev/null; sleep 0.4");
    let asked = conversation.adapter.requests().len();
    for (delay_ms, newer) in [(30, ""), (150, "新的草稿"), (300, "")] {
        let prompt = format!("停在第 {delay_ms} 毫秒。");
        let attachments = vec![note(&conversation.root)];
        conversation.compose(&prompt, attachments);
        conversation.dispatch_now(ConversationMsg::SubmitPrompt);
        if !newer.is_empty() {
            conversation.compose(newer, Vec::new());
        }
        conversation.stop_after(delay_ms);
        assert_eq!(conversation.draft(), newer);
        assert_eq!(conversation.attachments(), []);
        let prompts = conversation.prompts();
        let last = prompts.last().unwrap();
        assert!(last.contains(&prompt) && last.contains("note.txt"));
        conversation.assert_is_unanswered();
        conversation.compose("", Vec::new());
    }
    assert_eq!(conversation.adapter.requests().len(), asked);
}

/// Two messages of the phone, the first of which is being answered. A message of the desktop that is
/// sent now has its turn after both.
struct FromPhone {
    runs: [std::thread::JoinHandle<AgentRunStatus>; 2],
    asked: Receiver<()>,
    go_on: Sender<()>,
}

impl FromPhone {
    /// `last` answers the second message.
    fn send(conversation: &Conversation, last: impl Fn() -> Reply + Send + 'static) -> Self {
        let program = conversation.running.host.program();
        let harness = program.state.inner.harness_arc();
        let id = ConversationId::new(&conversation.id).unwrap();
        let (is_asked, asked) = channel();
        let (go_on, may_go_on) = channel::<()>();
        let mut answers = 0;
        conversation.adapter.set_script(move |_| {
            answers += 1;
            if answers > 2 {
                return text(ANSWER);
            }
            is_asked.send(()).unwrap();
            may_go_on.recv().unwrap();
            if answers == 1 { text(ANSWER) } else { last() }
        });
        let runs = ["手机一", "手机二"].map(|prompt| {
            let (id, executor) = (id.clone(), harness.read().unwrap().turn_executor());
            let run = std::thread::spawn(move || {
                let run = executor.run_conversation_prompt(&id, prompt);
                run.unwrap().status
            });
            // Long enough to take its place.
            std::thread::sleep(Duration::from_millis(300));
            run
        });
        asked.recv().unwrap();
        Self { runs, asked, go_on }
    }

    fn finish(self) -> [AgentRunStatus; 2] {
        for _ in 0..2 {
            let _ = self.go_on.send(());
        }
        self.runs.map(|run| run.join().unwrap())
    }
}

impl Conversation {
    fn queue(&self) -> Vec<QueuedPromptItem> {
        let composer = self.running.store(MAIN).conversation().composer();
        composer.queued_prompts().get_untracked()
    }

    /// Sends a message, and writes the next one while it waits for its turn.
    fn send_behind(&mut self, prompt: &str) -> Vec<ComposerAttachmentRow> {
        let attachments = vec![note(&self.root)];
        self.compose(prompt, attachments.clone());
        self.dispatch(ConversationMsg::SubmitPrompt);
        assert_eq!(self.draft(), "");
        self.compose("新的草稿", Vec::new());
        self.running.turn_for(Duration::from_millis(300));
        attachments
    }

    fn assert_came_back(&mut self, prompt: &str, attachments: &[ComposerAttachmentRow]) {
        self.running
            .turn_until("it ended", |running| !Self::is_running(running));
        let queued = self.queue();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].prompt, prompt);
        assert_eq!(queued[0].attachments, attachments);
        assert_eq!(self.draft(), "新的草稿");
        assert_eq!(self.prompts(), ["问题 0", "手机一", "手机二"]);
    }
}

#[test]
fn a_message_that_meets_a_request_from_the_phone_comes_back() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let id = ConversationId::new(&conversation.id).unwrap();
    let program = conversation.running.host.program();
    let harness = program.state.inner.harness_arc();
    let ask = LiliaPermissionMode::Ask;
    let set = harness
        .read()
        .unwrap()
        .set_conversation_lilia_permission_mode(&id, ask);
    set.unwrap();
    let phone = FromPhone::send(&conversation, || run("touch made"));
    let attachments = conversation.send_behind("别丢了这句话");
    assert_eq!(phone.finish()[1], AgentRunStatus::WaitingApproval);
    conversation.assert_came_back("别丢了这句话", &attachments);
}

#[cfg(unix)]
#[test]
fn a_message_refused_behind_messages_from_the_phone_comes_back() {
    let mut conversation = Conversation::open(vec![vec![]]);
    conversation.add_prompt_hook("if grep -q 别丢; then exit 2; fi");
    let phone = FromPhone::send(&conversation, || text(ANSWER));
    let attachments = conversation.send_behind("别丢了这句话");
    phone.finish();
    conversation.assert_came_back("别丢了这句话", &attachments);
}

#[cfg(unix)]
#[test]
fn a_queued_message_refused_behind_one_from_the_phone_comes_back() {
    let mut conversation = Conversation::open(vec![vec![]]);
    conversation.add_prompt_hook("if grep -q 别丢; then exit 2; fi");
    let program = conversation.running.host.program();
    let harness = program.state.inner.harness_arc();
    let (is_asked, asked) = channel();
    let (go_on, may_go_on) = channel::<()>();
    conversation.adapter.set_script(move |_| {
        is_asked.send(()).unwrap();
        may_go_on.recv().unwrap();
        text(ANSWER)
    });
    conversation.compose("桌面一", Vec::new());
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    asked.recv().unwrap();
    conversation.compose("别丢了这句话", Vec::new());
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    let id = ConversationId::new(&conversation.id).unwrap();
    let executor = harness.read().unwrap().turn_executor();
    let phone = std::thread::spawn(move || executor.run_conversation_prompt(&id, "手机一"));
    // Long enough to take its place.
    std::thread::sleep(Duration::from_millis(300));
    go_on.send(()).unwrap();
    conversation.running.turn_until("it is sent", |running| {
        let composer = running.store(MAIN).conversation().composer();
        composer.queued_prompts().get_untracked().is_empty()
    });
    asked.recv().unwrap();
    conversation.running.turn_for(Duration::from_millis(300));
    go_on.send(()).unwrap();
    phone.join().unwrap().unwrap();
    conversation.running.turn_until("it is refused", |running| {
        !Conversation::is_running(running)
    });
    let queued = conversation.queue();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].prompt, "别丢了这句话");
    assert_eq!(conversation.prompts(), ["问题 0", "桌面一", "手机一"]);
}

#[test]
fn a_message_behind_messages_from_the_phone_is_kept_when_the_program_ends() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let home = conversation.home();
    let phone = FromPhone::send(&conversation, || text(ANSWER));
    conversation.send_behind("别丢了这句话");
    phone.go_on.send(()).unwrap();
    phone.asked.recv().unwrap();
    let program = conversation.running.host.program();
    let workspaces = program.state.inner.harness_read().workspaces();
    let id = ConversationId::new(&conversation.id).unwrap();
    conversation
        .running
        .turn_until("both messages are recorded", |_| {
            workspaces.user_turns(&id).unwrap().len() == 3
        });
    conversation.close_last_window();
    let kept = std::fs::read_to_string(home.join("view-state/drafts.json")).unwrap();
    assert!(kept.contains("别丢了这句话") && kept.contains("note.txt"));
    assert!(kept.contains("新的草稿"));
    phone.finish();
}

#[test]
fn a_stopped_compaction_is_no_failure() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let id = ConversationId::new(&conversation.id).unwrap();
    let harness = conversation
        .running
        .host
        .program()
        .state
        .inner
        .harness_arc();
    let executor = harness.read().unwrap().turn_executor();
    let (asked, is_asked) = channel();
    let (go_on, may_go_on) = channel::<()>();
    conversation.adapter.set_script(move |_| {
        asked.send(()).unwrap();
        may_go_on.recv().unwrap();
        text(ANSWER)
    });
    let of_phone = std::thread::spawn(move || executor.run_conversation_prompt(&id, "手机一"));
    is_asked.recv().unwrap();
    // Until then there is nothing to stop in the window.
    conversation
        .running
        .turn_until("the window knows of the run", |running| {
            let rows = running.store(MAIN).shell().conversations().get_untracked();
            let mut states = rows.iter().map(|row| row.run_state);
            states.any(|state| state == ConversationRunState::Running)
        });
    let toast = |running: &Running| {
        let shell = running.store(MAIN).shell();
        let (tone, words) = (shell.toast_tone(), shell.toast_message());
        (tone.get_untracked(), words.get_untracked())
    };
    conversation.dispatch(ConversationMsg::CompactActiveSession);
    let begun = toast(&conversation.running);
    std::thread::sleep(Duration::from_millis(100));
    conversation.dispatch(ConversationMsg::StopGeneration);
    go_on.send(()).unwrap();
    conversation
        .running
        .turn_until("the compaction ended", |running| toast(running) != begun);
    assert_eq!(toast(&conversation.running).0, "info");
    assert!(of_phone.join().unwrap().is_err());
}

fn failure(class: ProtocolErrorClass, message: &str) -> Reply {
    Err(ProtocolError {
        code: "agent.adapter.http_status".into(),
        class,
        message: message.into(),
        retry_after_ms: None,
    })
}

fn refusal() -> Reply {
    failure(ProtocolErrorClass::NonRetryable, "http 400: no image input")
}

impl Conversation {
    fn send_and_wait(&mut self, prompt: &str) -> Vec<ComposerAttachmentRow> {
        let attachments = vec![note(&self.root)];
        self.compose(prompt, attachments.clone());
        self.dispatch(ConversationMsg::SubmitPrompt);
        self.wait_until_it_runs();
        self.running
            .turn_until("it ended", |running| !Self::is_running(running));
        attachments
    }
}

#[test]
fn a_message_whose_answer_fails_is_kept_once() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let class = ProtocolErrorClass::Authentication;
    let script = move |_: &_| failure(class.clone(), "http 401 unauthorized");
    conversation.adapter.set_script(script);
    let attachments = conversation.send_and_wait("别丢了这句话");
    assert_eq!(conversation.draft(), "");
    conversation.assert_is_kept_once("别丢了这句话", &attachments);
}

#[test]
fn a_message_that_the_provider_refuses_comes_back() {
    let mut conversation = Conversation::open(vec![vec![]]);
    conversation.adapter.set_script(|_| refusal());
    let attachments = conversation.send_and_wait("别丢了这句话");
    assert_eq!(conversation.draft(), "别丢了这句话");
    assert_eq!(conversation.attachments(), attachments);
}

#[cfg(unix)]
#[test]
fn a_message_refused_after_a_step_stays_where_the_next_answer_knows_it() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let id = ConversationId::new(&conversation.id).unwrap();
    let harness = conversation
        .running
        .host
        .program()
        .state
        .inner
        .harness_arc();
    let mode = LiliaPermissionMode::Bypass;
    let set = harness.read().unwrap();
    set.set_conversation_lilia_permission_mode(&id, mode)
        .unwrap();
    drop(set);
    let input = serde_json::json!({ "program": "touch", "args": ["made"] });
    let mut step = Some(tool_call("call", "terminal.exec", input));
    let script = move |_: &_| step.take().unwrap_or_else(refusal);
    conversation.adapter.set_script(script);
    let attachments = conversation.send_and_wait("别丢了这句话");
    assert!(conversation.root.join("made").exists());
    assert_eq!(conversation.draft(), "");
    conversation.assert_is_kept_once("别丢了这句话", &attachments);
}

#[test]
fn a_queued_message_that_the_provider_refuses_comes_back_and_is_not_sent_again() {
    let mut conversation = Conversation::open(vec![vec![]]);
    let (is_asked, asked) = channel();
    let (go_on, may_go_on) = channel::<()>();
    let mut first = Some(text(ANSWER));
    conversation.adapter.set_script(move |_| {
        let Some(answer) = first.take() else {
            return refusal();
        };
        is_asked.send(()).unwrap();
        may_go_on.recv().unwrap();
        answer
    });
    conversation.compose("第一句", Vec::new());
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    asked.recv().unwrap();
    let attachments = vec![note(&conversation.root)];
    conversation.compose("别丢了这句话", attachments.clone());
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    assert_eq!(conversation.queue().len(), 1);
    go_on.send(()).unwrap();
    conversation.running.turn_until("it is back", |running| {
        let composer = running.store(MAIN).conversation().composer();
        composer.draft_prompt().get_untracked() == "别丢了这句话"
    });
    assert_eq!(conversation.attachments(), attachments);
    assert!(conversation.queue().is_empty());
}
