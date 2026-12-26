//! 重新生成或重新发送之前，确认要丢弃的回答做过什么。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::{HarnessError, KeptPath, KeptReason, LiliaPermissionMode, RestoreChange};
use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{Dialog, Entity};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::{
    InputModifiers, InputPayload, KeyInput, KeyState, LogicalKey, PhysicalKey, PointerInput,
    PointerPhase, WindowId,
};
use serde_json::json;

use super::desk::{Desk, open_app, repository, snapshot};
use super::found_messages::Running;
use super::support::{Reply, ScriptedAdapter, text, tool_call};
use crate::messages::{ConversationMsg, DesktopMessage};
use crate::store::{
    AnswerReplacement, ComposerStoreStoreFields, ConversationOverlaysStoreStoreFields,
    ConversationStoreStoreFields, FilesLeft, LiveStreamStoreStoreFields, ReplacementStage,
    ReplacementWish, ShellStoreStoreFields, TimelineStoreStoreFields, WorkbenchStoreStoreFields,
};
use crate::target_ids;
use crate::timeline::TimelineRole;

const MAIN: WindowId = WindowId::PRIMARY;

pub(super) fn write(path: &str, content: &str) -> Reply {
    tool_call(
        &format!("write-{path}"),
        "workspace.write_file",
        json!({ "path": path, "content": content }),
    )
}

pub(super) fn run(command: &str) -> Reply {
    let mut words = command.split(' ');
    let program = words.next();
    tool_call(
        command,
        "terminal.exec",
        json!({ "program": program, "args": words.collect::<Vec<_>>() }),
    )
}

pub(super) struct Conversation {
    pub(super) running: Running,
    pub(super) adapter: Arc<ScriptedAdapter>,
    pub(super) id: String,
    pub(super) root: PathBuf,
}

impl Conversation {
    /// Each of `turns` is what the agent does before it says that it is done.
    pub(super) fn open(turns: Vec<Vec<Reply>>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = repository();
        let root = workspace.path().to_path_buf();
        let adapter = ScriptedAdapter::with_script(|_| text("完成"));
        let app = open_app(home.path(), &root, &adapter, |_| {});
        let id = {
            let harness = app.harness_arc();
            let harness = harness.read().unwrap();
            let project = harness.list_projects().unwrap()[0].id.clone();
            let made = harness.create_conversation(Some(&project), "会话").unwrap();
            harness
                .set_conversation_lilia_permission_mode(&made.id, LiliaPermissionMode::Bypass)
                .unwrap();
            for (index, turn) in turns.into_iter().enumerate() {
                let mut calls = turn.into_iter();
                adapter.set_script(move |_| calls.next().unwrap_or_else(|| text("完成")));
                let prompt = format!("问题 {index}");
                harness.run_conversation_prompt(&made.id, &prompt).unwrap();
            }
            made.id.as_str().to_owned()
        };
        adapter.set_script(|_| text("新的回答"));
        let mut running = Running::with(app, vec![home, workspace]);
        running.select(&id);
        Self {
            running,
            adapter,
            id,
            root,
        }
    }

    pub(super) fn dispatch(&mut self, message: ConversationMsg) {
        let host = &self.running.host;
        host.context_for(MAIN)
            .dispatch(DesktopMessage::from(message));
        self.running.turn();
    }

    pub(super) fn row(&self, role: TimelineRole, turn: usize) -> String {
        let timeline = self.running.store(MAIN).conversation().timeline();
        let rows = timeline.timeline_entries().get_untracked();
        let found = rows
            .iter()
            .find(|row| row.role == role && row.user_turn_index == Some(turn));
        found.expect("a row of the turn").id.clone()
    }

    pub(super) fn regenerate(&mut self, turn: usize) {
        let row = self.row(TimelineRole::Reply, turn);
        self.dispatch(ConversationMsg::TimelineRegenerate(row));
    }

    pub(super) fn resend(&mut self, turn: usize, prompt: &str) {
        let row = self.row(TimelineRole::User, turn);
        self.dispatch(ConversationMsg::TimelineStartEdit(row));
        self.dispatch(ConversationMsg::DraftPromptChanged(prompt.into()));
        self.dispatch(ConversationMsg::SubmitPrompt);
    }

    fn replacement(&self) -> Option<AnswerReplacement> {
        let overlays = self.running.store(MAIN).conversation().overlays();
        overlays.answer_replacement().get_untracked()
    }

    pub(super) fn draft(&self) -> String {
        let composer = self.running.store(MAIN).conversation().composer();
        composer.draft_prompt().get_untracked()
    }

    fn is_asked(&self) -> bool {
        self.replacement()
            .is_some_and(|replacement| matches!(replacement.stage, ReplacementStage::Asking { .. }))
    }

    pub(super) fn wait_for_dialog(&mut self) {
        let asked = |running: &Running| {
            let overlays = running.store(MAIN).conversation().overlays();
            let replacement = overlays.answer_replacement().get_untracked();
            replacement.is_some_and(|replacement| replacement.asked().is_some())
        };
        self.running.turn_until("the dialog opens", asked);
        // It takes the keyboard once it is on screen.
        self.running.turn_for(Duration::from_millis(100));
    }

    pub(super) fn wait_for_answer(&mut self) {
        self.running
            .turn_until("the new answer is shown", |running| {
                let conversation = running.store(MAIN).conversation();
                let runs = conversation.live().generating_conversation_ids();
                let rows = conversation.timeline().timeline_entries().get_untracked();
                runs.get_untracked().is_empty()
                    && rows.iter().any(|row| row.markdown.contains("新的回答"))
            });
    }

    fn key(&mut self, name: &'static str) {
        self.press(name, false);
    }

    pub(super) fn press(&mut self, name: &'static str, repeat: bool) {
        let key = KeyInput {
            physical: PhysicalKey(name.into()),
            logical: LogicalKey(name.into()),
            modifiers: InputModifiers::default(),
            state: KeyState::Pressed,
            repeat,
        };
        let host = &mut self.running.host;
        host.input(MAIN, InputPayload::Key(key), None).unwrap();
        self.running.turn();
    }

    pub(super) fn middle(&self, target: &str) -> (f32, f32) {
        let node = self.running.node(MAIN, target).expect("it is shown");
        let place = self.running.host.with_document(MAIN, |document| {
            let world = document.context().world();
            let place = world.node_viewport_bounds(node).unwrap();
            (place.x + place.width / 2.0, place.y + place.height / 2.0)
        });
        place.unwrap().unwrap()
    }

    pub(super) fn click_at(&mut self, (x, y): (f32, f32)) {
        for (phase, buttons) in [(PointerPhase::Down, 1), (PointerPhase::Up, 0)] {
            let pointer = PointerInput {
                buttons,
                ..PointerInput::mouse(phase, x, y)
            };
            let host = &mut self.running.host;
            host.input(MAIN, InputPayload::Pointer(pointer), None)
                .unwrap();
            self.running.turn();
        }
    }

    fn is_dialog_open(&self) -> bool {
        let node = self.running.node(MAIN, target_ids::REPLACE_ANSWERS_DIALOG);
        let dialog = Entity::<Dialog>::from_stable_id(node.unwrap());
        let host = &self.running.host;
        let open = host.with_document(MAIN, |document| {
            let context = document.context();
            context.read(dialog, |dialog| dialog.open).unwrap()
        });
        open.unwrap().unwrap()
    }

    fn wait_for_failed_restore(&mut self) {
        self.running.turn_until("the file is named", |running| {
            let overlays = running.store(MAIN).conversation().overlays();
            let replacement = overlays.answer_replacement().get_untracked();
            let stage = replacement.map(|replacement| replacement.stage);
            matches!(stage, Some(ReplacementStage::Asking { left: Some(left), .. })
                if left == FilesLeft::Known(vec!["src/b.rs".into()]))
        });
    }

    /// Something of the user is where the answer deleted a file.
    fn take_place_of_deleted_file(&self) {
        std::fs::create_dir(self.root.join("src/b.rs")).unwrap();
        std::fs::write(self.root.join("src/b.rs/mine"), "").unwrap();
    }

    pub(super) fn is_editing(&self) -> Option<usize> {
        let composer = self.running.store(MAIN).conversation().composer();
        composer.editing_user_turn_index().get_untracked()
    }

    pub(super) fn prompts(&self) -> Vec<String> {
        let harness = self.running.host.program().state.inner.harness_arc();
        let harness = harness.read().unwrap();
        let id = ConversationId::new(&self.id).unwrap();
        let messages = harness.conversation_messages(&id).unwrap();
        let of_user = messages
            .into_iter()
            .filter(|message| message.role == lilia_harness::AgentRole::User);
        of_user.map(|message| message.content).collect()
    }

    pub(super) fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(path)).ok()
    }

    pub(super) fn answers(&self) -> usize {
        let timeline = self.running.store(MAIN).conversation().timeline();
        let rows = timeline.timeline_entries().get_untracked();
        rows.iter().filter(|row| row.markdown == "完成").count()
    }
}

#[test]
fn an_answer_without_effects_is_replaced_at_once() {
    let read = tool_call("read", "workspace.read_file", json!({ "path": "src/a.rs" }));
    let mut conversation = Conversation::open(vec![vec![read]]);
    conversation.regenerate(0);
    while conversation.replacement().is_some() {
        assert!(!conversation.is_asked());
        conversation.running.turn();
    }
    conversation.wait_for_answer();
}

#[test]
fn enter_restores_the_files_before_the_answer_is_regenerated() {
    let mut conversation =
        Conversation::open(vec![vec![write("src/b.rs", "changed\n"), run("echo one")]]);
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    assert_eq!(conversation.answers(), 1);

    let root = conversation.root.clone();
    conversation.adapter.set_script(move |_| {
        // The new answer starts from the files as they were.
        assert_eq!(std::fs::read(root.join("src/b.rs")).unwrap(), b"b\n");
        text("新的回答")
    });
    conversation.key("Enter");
    conversation.wait_for_answer();
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("b\n"));
    assert_eq!(conversation.replacement(), None);
}

#[test]
fn keeping_the_changes_regenerates_on_top_of_them() {
    let mut conversation = Conversation::open(vec![vec![write("src/b.rs", "changed\n")]]);
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: false,
    });
    conversation.wait_for_answer();
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("changed\n"));
}

#[test]
fn escape_leaves_the_answer_and_its_files() {
    let mut conversation = Conversation::open(vec![vec![write("src/b.rs", "changed\n")]]);
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    conversation.key("Escape");
    conversation.running.turn_for(Duration::from_millis(300));
    assert_eq!(conversation.replacement(), None);
    assert_eq!(conversation.answers(), 1);
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("changed\n"));
}

#[test]
fn nothing_is_regenerated_while_a_file_stays_changed() {
    let delete = tool_call(
        "delete",
        "workspace.delete_file",
        json!({ "path": "src/b.rs" }),
    );
    let changed = write("src/a.rs", "changed\n");
    let mut conversation = Conversation::open(vec![vec![delete, changed]]);
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    conversation.take_place_of_deleted_file();
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: true,
    });
    conversation.wait_for_failed_restore();
    assert_eq!(conversation.answers(), 1);

    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: false,
    });
    conversation.wait_for_answer();
    assert!(conversation.root.join("src/b.rs").is_dir());
}

#[test]
fn a_second_click_or_enter_never_gives_up_the_restore() {
    let delete = tool_call(
        "delete",
        "workspace.delete_file",
        json!({ "path": "src/b.rs" }),
    );
    let changed = write("src/a.rs", "changed\n");
    let mut conversation = Conversation::open(vec![vec![delete, changed]]);
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    conversation.take_place_of_deleted_file();
    let confirm = conversation.middle(target_ids::REPLACE_ANSWERS_CONFIRM);
    let keep = conversation.middle(target_ids::REPLACE_ANSWERS_KEEP);
    conversation.click_at(confirm);
    conversation.wait_for_failed_restore();
    conversation.running.turn_for(Duration::from_millis(50));
    for repeat in [false, true] {
        conversation.click_at(confirm);
        conversation.press("Enter", repeat);
        conversation.running.turn_for(Duration::from_millis(500));
        conversation.wait_for_failed_restore();
        assert_eq!(conversation.answers(), 1);
    }

    // Once nothing is in the way any more, the same button does both.
    std::fs::remove_file(conversation.root.join("src/b.rs/mine")).unwrap();
    assert_eq!(
        conversation.middle(target_ids::REPLACE_ANSWERS_KEEP).0,
        keep.0
    );
    conversation.click_at(conversation.middle(target_ids::REPLACE_ANSWERS_CONFIRM));
    conversation.wait_for_answer();
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("b\n"));
}

#[test]
fn a_held_enter_does_not_answer_the_dialog_that_it_opened() {
    let mut conversation = Conversation::open(vec![vec![write("src/b.rs", "changed\n")]]);
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    for _ in 0..5 {
        conversation.press("Enter", true);
    }
    conversation.running.turn_for(Duration::from_millis(200));
    assert!(conversation.is_asked());
    conversation.key("Enter");
    conversation.wait_for_answer();
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("b\n"));
}

#[test]
fn a_restore_that_runs_cannot_be_cancelled() {
    let mut conversation = Conversation::open(vec![vec![write("src/b.rs", "changed\n")]]);
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    let cancel = conversation.middle(target_ids::REPLACE_ANSWERS_CANCEL);
    let mut restoring = conversation.replacement().unwrap();
    let dropped = Arc::clone(restoring.asked().unwrap().0);
    restoring.stage = ReplacementStage::Restoring {
        dropped,
        left: None,
    };
    let overlays = conversation.running.store(MAIN).conversation().overlays();
    overlays.answer_replacement().set(Some(restoring.clone()));
    conversation.running.turn_for(Duration::from_millis(50));
    conversation.click_at(cancel);
    conversation.key("Escape");
    conversation.click_at((4.0, 4.0));
    conversation.running.turn_for(Duration::from_millis(100));
    assert_eq!(conversation.replacement(), Some(restoring));
    assert!(conversation.is_dialog_open());
}

#[test]
fn an_answer_that_only_changed_a_large_file_is_asked_about() {
    let work = tool_call(
        "large",
        "terminal.exec",
        json!({ "program": "cp", "args": ["src/a.rs", "big.bin"] }),
    );
    let mut conversation = Conversation::open(vec![vec![text("好的")]]);
    std::fs::write(conversation.root.join("big.bin"), vec![7; 17 << 20]).unwrap();
    let mut calls = vec![work].into_iter();
    conversation
        .adapter
        .set_script(move |_| calls.next().unwrap_or_else(|| text("完成")));
    conversation.dispatch(ConversationMsg::DraftPromptChanged("继续".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation.running.turn_until("the turn ends", |running| {
        let conversation = running.store(MAIN).conversation();
        let rows = conversation.timeline().timeline_entries().get_untracked();
        let runs = conversation.live().generating_conversation_ids();
        runs.get_untracked().is_empty()
            && rows
                .iter()
                .any(|row| row.role == TimelineRole::Reply && row.user_turn_index == Some(1))
    });
    conversation.regenerate(1);
    conversation.wait_for_dialog();
    let asked = conversation.replacement().unwrap();
    assert_eq!(asked.asked().unwrap().0.not_restorable, ["big.bin"]);
}

#[test]
fn a_long_list_builds_only_what_is_on_screen() {
    let mut conversation = Conversation::open(vec![vec![write("src/b.rs", "changed\n")]]);
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    let rows = |conversation: &Conversation| {
        let app = &conversation.running.host.program().state.inner;
        let id = app.window_session(MAIN).unwrap().document;
        let count = conversation.running.host.with_document(MAIN, |document| {
            let world = document.context().world();
            world.nodes_of_component(id, "nana.list-item").count()
        });
        count.unwrap().unwrap()
    };
    let few = rows(&conversation);
    let mut asked = conversation.replacement().unwrap();
    let ReplacementStage::Asking { dropped, .. } = &mut asked.stage else {
        panic!("the dialog asks");
    };
    let files = Arc::make_mut(dropped).files.as_mut().unwrap();
    let file = files[0].clone();
    files.extend((0..3000).map(|n| RestoreChange {
        path: format!("src/part{n}.rs"),
        ..file.clone()
    }));
    let overlays = conversation.running.store(MAIN).conversation().overlays();
    overlays.answer_replacement().set(Some(asked));
    conversation.running.turn_for(Duration::from_millis(200));
    let many = rows(&conversation);
    assert!(many > few + 5 && many < few + 60, "{few} then {many}");
}

#[test]
fn what_is_known_to_stay_does_not_hold_up_the_new_answer() {
    let delete = tool_call(
        "delete",
        "workspace.delete_file",
        json!({ "path": "src/b.rs" }),
    );
    let changed = write("src/a.rs", "changed\n");
    let mut conversation = Conversation::open(vec![vec![delete, changed]]);
    conversation.take_place_of_deleted_file();
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    let asked = conversation.replacement().unwrap();
    assert_eq!(asked.asked().unwrap().0.not_restorable, ["src/b.rs"]);
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: true,
    });
    conversation.wait_for_answer();
    let a = conversation.read("src/a.rs").unwrap();
    assert!(a.starts_with("one\n"));
    assert!(conversation.root.join("src/b.rs").is_dir());
}

#[test]
fn what_others_changed_is_listed_and_does_not_hold_up_the_new_answer() {
    let mut conversation = Conversation::open(vec![vec![
        write("src/a.rs", "changed\n"),
        write("src/b.rs", "changed\n"),
    ]]);
    std::fs::write(conversation.root.join("src/b.rs"), "mine\n").unwrap();
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    let asked = conversation.replacement().unwrap();
    let dropped = asked.asked().unwrap().0;
    assert_eq!(dropped.kept[0].path, "src/b.rs");
    assert!(dropped.not_restorable.is_empty());
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: true,
    });
    conversation.wait_for_answer();
    assert!(conversation.read("src/a.rs").unwrap().starts_with("one\n"));
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("mine\n"));
}

#[test]
fn an_edited_message_stays_in_the_composer_until_it_is_sent() {
    let mut conversation = Conversation::open(vec![
        vec![write("early.txt", "kept\n")],
        vec![write("src/b.rs", "changed\n")],
        vec![run("echo two")],
    ]);
    conversation.resend(1, "换一种做法");
    conversation.wait_for_dialog();
    let asked = conversation.replacement().unwrap();
    let (dropped, _) = asked.asked().unwrap();
    assert_eq!(dropped.answers(), 2);
    assert_eq!(dropped.commands, ["echo two"]);

    // The Enter that sent the message must not answer the dialog as well.
    conversation.key("Enter");
    conversation.running.turn_for(Duration::from_millis(200));
    assert!(conversation.is_asked());
    conversation.dispatch(ConversationMsg::CancelReplaceAnswers);
    assert_eq!(conversation.draft(), "换一种做法");
    assert_eq!(conversation.answers(), 3);

    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation.wait_for_dialog();
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: true,
    });
    conversation.wait_for_answer();
    assert_eq!(conversation.prompts(), ["问题 0", "换一种做法"]);
    assert_eq!(conversation.draft(), "");
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("b\n"));
    assert_eq!(conversation.read("early.txt").as_deref(), Some("kept\n"));
}

#[test]
fn an_edited_message_is_still_edited_after_a_conflict() {
    let mut conversation = Conversation::open(vec![
        vec![write("src/b.rs", "changed\n")],
        vec![text("第二条")],
    ]);
    conversation.dispatch(ConversationMsg::DraftPromptChanged("之前的草稿".into()));
    conversation.resend(0, "换一种做法");
    conversation.wait_for_dialog();
    let harness = {
        let program = conversation.running.host.program();
        program.state.inner.harness_arc()
    };
    let id = ConversationId::new(&conversation.id).unwrap();
    harness
        .read()
        .unwrap()
        .run_conversation_prompt(&id, "来自别处")
        .unwrap();
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: false,
    });
    conversation
        .running
        .turn_until("the message is back", |running| {
            let composer = running.store(MAIN).conversation().composer();
            composer.draft_prompt().get_untracked() == "换一种做法"
        });
    assert_eq!(conversation.is_editing(), Some(0));
    let shell = conversation.running.store(MAIN).shell();
    assert_eq!(
        shell.toast_message().get_untracked(),
        HarnessError::AnswersChanged.to_string()
    );
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation.wait_for_dialog();
    assert_eq!(
        conversation
            .replacement()
            .unwrap()
            .asked()
            .unwrap()
            .0
            .answers(),
        3
    );
    conversation.dispatch(ConversationMsg::CancelReplaceAnswers);
    conversation.dispatch(ConversationMsg::CancelEditUserMessage);
    assert_eq!(conversation.draft(), "之前的草稿");
}

#[test]
fn a_question_that_no_longer_fits_is_dropped() {
    let mut conversation = Conversation::open(vec![vec![write("src/b.rs", "changed\n")]]);
    let id = ConversationId::new(&conversation.id).unwrap();
    let harness = conversation
        .running
        .host
        .program()
        .state
        .inner
        .harness_arc();
    let other = {
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        let made = harness
            .create_conversation(Some(&project), "另一个")
            .unwrap();
        made.id.as_str().to_owned()
    };

    // Something else ran in the conversation after the dialog opened.
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    harness
        .read()
        .unwrap()
        .run_conversation_prompt(&id, "来自别处")
        .unwrap();
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: true,
    });
    conversation
        .running
        .turn_until("the dialog gives up", |running| {
            let overlays = running.store(MAIN).conversation().overlays();
            overlays.answer_replacement().get_untracked().is_none()
        });
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("changed\n"));
    assert_eq!(conversation.prompts(), ["问题 0", "来自别处"]);

    // The window shows another conversation.
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    conversation.running.select(&other);
    assert_eq!(conversation.replacement(), None);
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: true,
    });
    conversation.running.turn_for(Duration::from_millis(300));
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("changed\n"));
}

#[test]
fn each_window_answers_its_own_question() {
    let mut conversation = Conversation::open(vec![vec![write("src/b.rs", "changed\n")]]);
    let id = conversation.id.clone();
    let other = conversation.running.open_window(&id);
    conversation.running.turn_for(Duration::from_millis(300));
    conversation.regenerate(0);
    conversation.wait_for_dialog();
    let in_other = |conversation: &Conversation| {
        let overlays = conversation.running.store(other).conversation().overlays();
        overlays.answer_replacement().get_untracked()
    };
    assert_eq!(in_other(&conversation), None);
    let host = &conversation.running.host;
    host.context_for(other).dispatch(
        ConversationMsg::ReplaceAnswers {
            restore_files: true,
        }
        .into(),
    );
    conversation.running.turn_for(Duration::from_millis(300));
    assert!(conversation.is_asked());
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("changed\n"));
}

#[test]
fn snapshots_of_the_question() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let root = workspace.path();
    std::fs::create_dir(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/old-notes.md"), "old\n").unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), root, &adapter);
    let harness = desk.app.harness_arc();
    let long = "crates/lilia-storage/src/a-rather-long-directory-name/with-another-one-below-it/and-the-file-itself.rs";
    let mut many: Vec<Reply> = (0..12)
        .map(|n| write(&format!("src/part{n}.rs"), "x\n"))
        .collect();
    many.push(write(long, "x\n"));
    many.extend((0..9).map(|n| run(&format!("echo step {n}"))));
    many.push(run("echo cargo test --workspace --all-features -- --nocapture --test-threads=1 a_rather_long_filter_that_does_not_fit"));
    let turns = [
        vec![
            write("src/a.rs", "changed\n"),
            tool_call(
                "rm",
                "workspace.delete_file",
                json!({ "path": "docs/old-notes.md" }),
            ),
            write("src/new.rs", "new\n"),
            run("echo cargo test -p lilia-storage"),
            run("echo git status"),
        ],
        many,
        vec![run("echo cargo run --example migrate")],
    ];
    let (id, plans) = {
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        let made = harness
            .create_conversation(Some(&project), "统一写入入口")
            .unwrap();
        harness
            .set_conversation_lilia_permission_mode(&made.id, LiliaPermissionMode::Bypass)
            .unwrap();
        let executor = harness.turn_executor();
        let mut index = 0;
        let plans = turns.map(|turn| {
            let mut calls = turn.into_iter();
            adapter.set_script(move |_| calls.next().unwrap_or_else(|| text("完成")));
            harness
                .run_conversation_prompt(&made.id, "统一写入")
                .unwrap();
            let dropped = executor.dropped_answers(&made.id, index).unwrap();
            index += 1;
            Arc::new(dropped)
        });
        (made.id.as_str().to_owned(), plans)
    };
    desk.show(&id);
    let [typical, long, commands] = plans;
    let left = vec![String::from("src/a.rs"), String::from("src/new.rs")];
    let resend = ReplacementWish::ResendEdited;
    let regenerate = ReplacementWish::Regenerate {
        row_id: String::new(),
    };
    let mut unreadable = (*commands).clone();
    unreadable.files = None;
    unreadable.commands_unknown = true;
    let asking = |dropped: &Arc<_>, left| ReplacementStage::Asking {
        dropped: Arc::clone(dropped),
        left,
    };
    let restoring = ReplacementStage::Restoring {
        dropped: Arc::clone(&typical),
        left: None,
    };
    let mut others = (*typical).clone();
    others.kept = ["docs/storage.md", "docs/plan.md"]
        .into_iter()
        .zip([KeptReason::ChangedSince, KeptReason::OtherConversation])
        .map(|(path, reason)| KeptPath {
            path: path.into(),
            reason,
            digest: String::new(),
            moved_from: None,
            others: Vec::new(),
            changes: Vec::new(),
            names: vec![path.into()],
        })
        .collect();
    let mut changed_later = (*typical).clone();
    changed_later.changed_later = true;
    let states = [
        ("typical", &regenerate, asking(&typical, None)),
        ("restoring", &regenerate, restoring),
        (
            "left",
            &regenerate,
            asking(&typical, Some(FilesLeft::Known(left))),
        ),
        (
            "unknown",
            &regenerate,
            asking(
                &typical,
                Some(FilesLeft::Unknown(Some("磁盘空间不足".into()))),
            ),
        ),
        ("long", &resend, asking(&long, None)),
        ("commands", &regenerate, asking(&commands, None)),
        ("unreadable", &resend, asking(&Arc::new(unreadable), None)),
        ("others", &regenerate, asking(&Arc::new(others), None)),
        (
            "changed-later",
            &regenerate,
            asking(&Arc::new(changed_later), None),
        ),
    ];
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (theme, appearance) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        desk.document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(appearance))
            .unwrap();
        for (width, height, size) in [(1280, 800, ""), (560, 520, "-narrow")] {
            desk.viewport = Size { width, height };
            for (name, wish, stage) in &states {
                let overlays = desk.store().conversation().overlays();
                overlays.answer_replacement().set(Some(AnswerReplacement {
                    conversation_id: id.clone(),
                    user_turn_index: 0,
                    wish: (*wish).clone(),
                    stage: stage.clone(),
                }));
                desk.layout();
                let name = format!("{name}-{theme}{size}");
                snapshot(
                    &mut desk,
                    &mut snapshots,
                    "LILIA_REPLACE_SNAPSHOT_DIR",
                    &name,
                );
            }
        }
    }
}
