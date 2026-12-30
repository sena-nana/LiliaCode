//! 对话中的撤回还原，以及还原前的确认。

use lilia_harness::{KeptPath, KeptReason, RestoreChange, RestoreChangeKind, StoredUndo};
use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{Activate, Button, Entity};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::{InputModifiers, InputPayload, PointerId, WheelInput, WheelUnit, WindowId};
use serde_json::json;

use super::desk::{Desk, open_app, repository, snapshot};
use super::editor::type_into_store;
use super::found_messages::Running;
use super::replace_answers::{Conversation, run, write};
use super::support::{Reply, ScriptedAdapter, text, tool_call};
use crate::messages::{CodingMsg, ConversationMsg, ShellMsg};
use crate::store::{
    CheckpointPreview, ComposerStoreStoreFields, ConversationOverlaysStoreStoreFields,
    ConversationStoreStoreFields, ConversationUndos, FilesStoreStoreFields,
    LiveStreamStoreStoreFields, ShellStoreStoreFields, TimelineStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStoreStoreFields, WorkbenchTab, row_before_undo,
};
use crate::target_ids;
use crate::timeline::TimelineRole;
use crate::view::PendingConfirmAction;

const MAIN: WindowId = WindowId::PRIMARY;

fn undos(running: &Running, window: WindowId) -> ConversationUndos {
    let undos = running.store(window).conversation().undos();
    undos.get_untracked()
}

fn last(running: &Running, window: WindowId) -> Option<StoredUndo> {
    undos(running, window).undos.pop()
}

fn is_shown(running: &Running, window: WindowId, undo: &StoredUndo) -> bool {
    let target = format!("{}{}", target_ids::CONVERSATION_UNDO_ROW_PREFIX, undo.id);
    running.is_mounted(window, &target)
}

impl Conversation {
    /// Undoes the turn `turn` and all later ones, as the dialog does.
    fn undo(&mut self, turn: usize, rewind_conversation: bool) {
        let before = undos(&self.running, MAIN).undos.len();
        let row = self.row(TimelineRole::Reply, turn);
        let rows = self.running.store(MAIN).conversation().timeline();
        let rows = rows.timeline_entries().get_untracked();
        let row = rows.iter().find(|shown| shown.id == row).unwrap();
        let turn_id = row.turn_id.clone().unwrap();
        self.dispatch(ConversationMsg::ConfirmRestoreCodeCheckpoint {
            turn_id,
            rewind_conversation,
        });
        self.running.turn_until("the undo is shown", |running| {
            let shown = undos(running, MAIN);
            shown.undos.len() == before + 1 && !shown.is_busy
        });
        // A new message comes later than the undo.
        self.running.turn_for(std::time::Duration::from_millis(50));
    }

    /// Opens the dialog about undoing the last answer with changes.
    fn open_restore_dialog(&mut self) {
        let rows = self.running.store(MAIN).conversation().timeline();
        let rows = rows.timeline_entries().get_untracked();
        let turn_id = rows.iter().find_map(|row| row.checkpoint_turn_id.clone());
        self.dispatch(ConversationMsg::RequestRestoreCodeCheckpoint(
            turn_id.unwrap(),
        ));
        self.wait_for_preview();
    }

    fn wait_for_preview(&mut self) {
        self.running
            .turn_until("it is known what would happen", |running| {
                let overlays = running.store(MAIN).conversation().overlays();
                overlays.checkpoint_restore_open().get_untracked()
                    && !overlays.checkpoint_restore_loading().get_untracked()
            });
        // The dialog has to be laid out.
        self.running.turn_for(std::time::Duration::from_millis(100));
    }

    fn click(&mut self, target: &str) {
        let place = self.middle(target);
        self.click_at(place);
    }

    fn click_anyway(&mut self, path: &str) {
        let prefix = target_ids::CHECKPOINT_RESTORE_ANYWAY_PREFIX;
        self.click(&format!("{prefix}{path}"));
    }

    fn wanted_anyway(&self) -> Vec<String> {
        let overlays = self.running.store(MAIN).conversation().overlays();
        let anyway = overlays.checkpoint_restore_anyway().get_untracked();
        anyway.into_iter().map(|wanted| wanted.path).collect()
    }

    fn with_button<T>(
        &mut self,
        window: WindowId,
        target: &str,
        act: impl FnOnce(&mut nana_ui::runtime::AppContext, Entity<Button>) -> T,
    ) -> T {
        let node = self.running.node(window, target);
        let button = Entity::<Button>::from_stable_id(node.expect("the button is shown"));
        let host = &mut self.running.host;
        host.with_document_mut(window, |document| act(document.context_mut(), button))
            .unwrap()
            .unwrap()
    }

    fn is_focused(&self, node: nana_ui::runtime::StableNodeId) -> bool {
        let focused = self.running.host.with_document(MAIN, |document| {
            let world = document.context().world();
            world.focused(document.document()) == Some(node)
        });
        focused.unwrap().unwrap()
    }

    fn is_disabled(&mut self, window: WindowId, target: &str) -> bool {
        self.with_button(window, target, |cx, button| {
            cx.read(button, |button| button.disabled).unwrap()
        })
    }

    fn take_back(&mut self, window: WindowId) {
        let before = last(&self.running, window);
        let target = target_ids::CONVERSATION_UNDO_TAKE_BACK;
        self.with_button(window, target, |cx, button| {
            cx.update_component(button, |_, cx| cx.emit(Activate))
                .unwrap();
        });
        self.running.turn();
        self.running.turn_until("it is taken back", |running| {
            last(running, window) != before && !undos(running, window).is_busy
        });
        self.running.turn_for(std::time::Duration::from_millis(50));
    }
}

#[test]
fn undos_are_taken_back_one_by_one_in_any_window() {
    let mut conversation = Conversation::open(vec![
        vec![write("one.txt", "one\n")],
        vec![write("two.txt", "two\n")],
    ]);
    let id = conversation.id.clone();
    let other = conversation.running.open_window(&id);
    conversation.undo(1, false);
    let second = last(&conversation.running, MAIN).unwrap();
    conversation.undo(0, false);
    let first = last(&conversation.running, MAIN).unwrap();
    conversation
        .running
        .turn_until("the other window shows both", |running| {
            undos(running, other).undos.len() == 2
        });
    for window in [MAIN, other] {
        assert!(is_shown(&conversation.running, window, &first));
        assert!(is_shown(&conversation.running, window, &second));
    }

    // It belongs to the conversation, not to the window.
    let elsewhere = {
        let harness = conversation
            .running
            .host
            .program()
            .state
            .inner
            .harness_arc();
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        let made = harness.create_conversation(Some(&project), "另一个");
        made.unwrap().id.as_str().to_owned()
    };
    conversation.running.select(&elsewhere);
    assert_eq!(undos(&conversation.running, MAIN).undos, []);
    conversation.running.select(&id);
    assert!(is_shown(&conversation.running, MAIN, &first));

    conversation.take_back(other);
    assert_eq!(conversation.read("one.txt").as_deref(), Some("one\n"));
    assert_eq!(conversation.read("two.txt"), None);
    for window in [MAIN, other] {
        assert_eq!(
            undos(&conversation.running, window).undos,
            std::slice::from_ref(&second)
        );
        assert!(!is_shown(&conversation.running, window, &first));
    }

    // A click on what is no longer the last undo does nothing.
    let stale = ConversationMsg::TakeBackUndo { undo_id: first.id };
    conversation.dispatch(stale);
    conversation
        .running
        .turn_for(std::time::Duration::from_millis(200));
    assert_eq!(conversation.read("two.txt"), None);

    conversation.take_back(MAIN);
    assert_eq!(conversation.read("two.txt").as_deref(), Some("two\n"));
    for window in [MAIN, other] {
        assert_eq!(undos(&conversation.running, window).undos, []);
    }
}

#[test]
fn a_double_click_takes_back_one_undo() {
    // A slow machine is busy after the first click and shows the next undo late.
    for busy in [0, 700] {
        let mut conversation = Conversation::open(vec![
            vec![write("one.txt", "one\n")],
            vec![write("two.txt", "two\n")],
        ]);
        conversation.undo(1, false);
        let second = last(&conversation.running, MAIN).unwrap();
        conversation.undo(0, false);
        let first = last(&conversation.running, MAIN).unwrap();
        assert_eq!(first.after_turn, second.after_turn, "they are neighbours");
        let button = conversation.middle(target_ids::CONVERSATION_UNDO_TAKE_BACK);
        conversation.click_at(button);
        std::thread::sleep(std::time::Duration::from_millis(busy));
        conversation
            .running
            .turn_until("the next one is shown", |running| {
                last(running, MAIN).as_ref() == Some(&second)
            });
        conversation.click_at(button);
        conversation
            .running
            .turn_for(std::time::Duration::from_millis(300));
        assert_eq!(conversation.read("one.txt").as_deref(), Some("one\n"));
        assert_eq!(conversation.read("two.txt"), None, "after {busy} ms");

        conversation
            .running
            .turn_until("the next one can be taken back", |running| {
                !undos(running, MAIN).is_busy
            });
        assert_eq!(last(&conversation.running, MAIN), Some(second));
        let next = conversation.middle(target_ids::CONVERSATION_UNDO_TAKE_BACK);
        assert_eq!(next, button, "both clicks were on the same place");
        conversation.click_at(button);
        conversation
            .running
            .turn_until("it is taken back as well", |running| {
                undos(running, MAIN).undos.is_empty()
            });
        assert_eq!(conversation.read("two.txt").as_deref(), Some("two\n"));
    }
}

#[test]
fn what_changed_since_stays_and_can_be_taken_back_later() {
    let mut conversation = Conversation::open(vec![vec![
        write("new.txt", "new\n"),
        write("src/b.rs", "changed\n"),
    ]]);
    conversation.undo(0, false);
    let before = last(&conversation.running, MAIN).unwrap();
    assert_eq!(before.files, 2);
    let taken = conversation.root.join("new.txt");
    std::fs::write(&taken, "mine\n").unwrap();
    conversation.take_back(MAIN);
    assert_eq!(conversation.read("new.txt").as_deref(), Some("mine\n"));
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("changed\n"));
    let after = last(&conversation.running, MAIN).unwrap();
    assert_eq!(after.not_taken_back, ["new.txt"]);

    std::fs::rename(&taken, conversation.root.join("mine.txt")).unwrap();
    conversation.take_back(MAIN);
    assert_eq!(conversation.read("new.txt").as_deref(), Some("new\n"));
    assert_eq!(last(&conversation.running, MAIN), None);
}

#[test]
fn an_undo_that_dropped_the_messages_stays_in_the_empty_conversation() {
    let mut conversation = Conversation::open(vec![vec![write("new.txt", "new\n")]]);
    conversation.undo(0, true);
    let undo = last(&conversation.running, MAIN).unwrap();
    assert!(undo.is_rewound);
    conversation
        .running
        .turn_until("the messages are gone", |running| {
            let timeline = running.store(MAIN).conversation().timeline();
            timeline.timeline_entries().get_untracked().is_empty()
        });
    assert!(is_shown(&conversation.running, MAIN, &undo));
    conversation.take_back(MAIN);
    assert_eq!(conversation.read("new.txt").as_deref(), Some("new\n"));
    assert_eq!(conversation.answers(), 0);
}

#[test]
fn restoring_before_a_new_answer_is_told_above_it() {
    let mut conversation = Conversation::open(vec![
        vec![write("one.txt", "one\n")],
        vec![write("two.txt", "two\n")],
    ]);
    let kept = conversation.row(TimelineRole::Reply, 0);
    conversation.regenerate(1);
    conversation.wait_for_dialog();
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: true,
    });
    conversation.wait_for_answer();
    let undo = last(&conversation.running, MAIN).unwrap();
    let timeline = conversation.running.store(MAIN).conversation().timeline();
    let rows = timeline.timeline_entries().get_untracked();
    let before = row_before_undo(&rows, &undo).unwrap();
    let at = |id: &str| rows.iter().position(|row| row.id == id).unwrap();
    assert!(at(before) >= at(&kept));
    assert_eq!(rows[at(before) + 1].role, TimelineRole::User);
    assert!(is_shown(&conversation.running, MAIN, &undo));
    assert!(undo.is_rewound, "the old answer is gone");
}

#[test]
fn the_messages_can_still_be_dropped_once_the_files_are_back() {
    let mut conversation = Conversation::open(vec![vec![write("new.txt", "new\n")]]);
    conversation.undo(0, false);
    conversation.open_restore_dialog();
    let confirm = target_ids::CHECKPOINT_RESTORE_CONFIRM;
    assert!(conversation.is_disabled(MAIN, confirm));
    conversation.click(target_ids::CHECKPOINT_RESTORE_REWIND_CHECK);
    assert!(!conversation.is_disabled(MAIN, confirm));
    conversation.click(confirm);
    conversation
        .running
        .turn_until("the messages are gone", |running| {
            let timeline = running.store(MAIN).conversation().timeline();
            timeline.timeline_entries().get_untracked().is_empty()
        });
    conversation
        .running
        .turn_until("the row says that", |running| {
            last(running, MAIN).is_some_and(|undo| undo.is_rewound)
        });
}

const SIZES: [(f32, f32); 4] = [
    (1280.0, 720.0),
    (1280.0, 800.0),
    (900.0, 600.0),
    (560.0, 480.0),
];

impl Conversation {
    fn resize(&mut self, size: (f32, f32)) {
        self.running.host.resize(MAIN, size, 1.0);
        self.settle();
    }

    fn settle(&mut self) {
        self.running.turn_for(std::time::Duration::from_millis(300));
    }

    /// Turns the wheel over what is shown last above `target` until nothing moves any more.
    fn wheel_above(&mut self, target: &str, (width, _): (f32, f32), lines: f32) {
        let y = self.top_and_bottom(target).0 - 40.0;
        for _ in 0..12 {
            let wheel = WheelInput {
                pointer_id: PointerId(0),
                x: width / 2.0,
                y,
                delta_x: 0.0,
                delta_y: lines,
                unit: WheelUnit::Lines,
                modifiers: InputModifiers::default(),
            };
            let host = &mut self.running.host;
            host.input(MAIN, InputPayload::Wheel(wheel), None).unwrap();
            self.running.turn();
        }
        self.settle();
    }

    fn keep_image(&mut self, name: &str, (width, height): (f32, f32)) {
        if let Some(out) = std::env::var_os("LILIA_UNDO_SNAPSHOT_DIR") {
            std::fs::create_dir_all(&out).unwrap();
            let file = std::path::Path::new(&out).join(format!("{name}-{width}x{height}.png"));
            let host = &mut self.running.host;
            host.screenshot_png(MAIN, [0.0; 4], file).unwrap();
        }
    }

    /// The shown text that contains `part`, from its top to its bottom.
    fn text_with(&self, part: &str) -> Option<(f32, f32)> {
        let nodes = self.running.host.accessibility(MAIN);
        let has_part = |text: &Option<String>| text.as_ref().is_some_and(|it| it.contains(part));
        let found = nodes
            .into_iter()
            .find(|node| has_part(&node.label) || has_part(&node.value));
        found.map(|node| (node.bounds.y, node.bounds.y + node.bounds.height))
    }

    fn top_and_bottom(&self, target: &str) -> (f32, f32) {
        let node = self.running.node(MAIN, target).expect("it is shown");
        let bounds = self.running.host.with_document(MAIN, |document| {
            let world = document.context().world();
            world.node_viewport_bounds(node).unwrap()
        });
        let bounds = bounds.unwrap().unwrap();
        (bounds.y, bounds.y + bounds.height)
    }
}

fn many_changes() -> Vec<Reply> {
    let kept = (0..12).map(|n| write(&format!("kept/{n:02}.rs"), "changed\n"));
    let changed = (0..6).map(|n| write(&format!("src/part{n}.rs"), "new\n"));
    kept.chain(changed).collect()
}

fn change_kept(conversation: &Conversation) {
    for n in 0..12 {
        let path = format!("kept/{n:02}.rs");
        std::fs::write(conversation.root.join(path), "mine\n").unwrap();
    }
}

#[test]
fn everything_in_a_long_restore_dialog_can_be_reached() {
    let mut conversation = Conversation::open(vec![many_changes()]);
    change_kept(&conversation);
    let last_kept = "kept/11.rs";
    let prefix = target_ids::CHECKPOINT_RESTORE_ANYWAY_PREFIX;
    let last_check = format!("{prefix}{last_kept}");
    let rewind = target_ids::CHECKPOINT_RESTORE_REWIND_CHECK;
    let confirm = target_ids::CHECKPOINT_RESTORE_CONFIRM;
    for size in SIZES {
        conversation.resize(size);
        conversation.open_restore_dialog();
        let overlays = conversation.running.store(MAIN).conversation().overlays();
        for kept in overlays.checkpoint_restore_preview().get_untracked().kept {
            conversation.dispatch(ConversationMsg::SetRestoreAnyway {
                path: kept.path,
                anyway: true,
            });
        }
        overlays.checkpoint_restore_is_outdated().set(true);
        conversation.settle();
        conversation.keep_image("restore-top", size);

        // The warning is beside the buttons before anything is scrolled.
        let (top, bottom) = conversation.text_with("会去掉").expect("the warning");
        let (above, _) = conversation.top_and_bottom(rewind);
        let (buttons, end) = conversation.top_and_bottom(confirm);
        assert!(
            above < top && bottom <= buttons && end <= size.1,
            "{size:?}"
        );
        let is_rewound = || {
            let rewinds = overlays.checkpoint_restore_rewind_conversation();
            rewinds.get_untracked()
        };
        conversation.click(rewind);
        assert!(is_rewound(), "{size:?}");
        conversation.click(rewind);
        assert!(!is_rewound());

        conversation.wheel_above(rewind, size, 3.0);
        conversation.wheel_above(rewind, size, -3.0);
        conversation.keep_image("restore-end", size);
        assert_eq!(conversation.wanted_anyway().len(), 12);
        conversation.click(&last_check);
        let wanted = conversation.wanted_anyway();
        assert!(!wanted.contains(&last_kept.into()), "{size:?}: {wanted:?}");

        // The keyboard reaches it from the start as well.
        conversation.dispatch(ConversationMsg::CloseCheckpointRestoreDialog);
        conversation.open_restore_dialog();
        for _ in 0..40 {
            conversation.press("Tab", false);
            if let Some(node) = conversation.running.node(MAIN, &last_check)
                && conversation.is_focused(node)
            {
                break;
            }
        }
        conversation.settle();
        conversation.click(&last_check);
        assert_eq!(conversation.wanted_anyway(), [last_kept], "{size:?}");
        conversation.dispatch(ConversationMsg::CloseCheckpointRestoreDialog);
        conversation.settle();
    }
}

#[test]
fn everything_in_a_long_question_can_be_reached() {
    let mut turn = many_changes();
    turn.extend((0..5).map(|n| run(&format!("echo step {n}"))));
    let mut conversation = Conversation::open(vec![turn]);
    change_kept(&conversation);
    for size in SIZES {
        conversation.resize(size);
        conversation.regenerate(0);
        conversation.wait_for_dialog();
        conversation.settle();
        conversation.keep_image("regenerate-top", size);
        let confirm = target_ids::REPLACE_ANSWERS_CONFIRM;
        conversation.wheel_above(confirm, size, -3.0);
        conversation.keep_image("regenerate-end", size);
        let (_, bottom) = conversation.text_with("echo step 4").expect("the last row");
        let (buttons, end) = conversation.top_and_bottom(confirm);
        assert!(bottom <= buttons && end <= size.1, "{size:?}");
        conversation.click(target_ids::REPLACE_ANSWERS_CANCEL);
        conversation.settle();
    }
}

#[test]
fn a_folder_alone_is_counted_like_a_file() {
    let input = json!({ "path": "made" });
    let mut conversation =
        Conversation::open(vec![vec![tool_call("make", "workspace.create_dir", input)]]);
    let made = conversation.root.join("made");
    assert!(made.is_dir());
    conversation.open_restore_dialog();
    let overlays = conversation.running.store(MAIN).conversation().overlays();
    let preview = overlays.checkpoint_restore_preview().get_untracked();
    assert_eq!((preview.changes.len(), preview.count(&[])), (1, 1));
    let confirm = target_ids::CHECKPOINT_RESTORE_CONFIRM;
    let label = conversation.with_button(MAIN, confirm, |cx, button| {
        cx.read(button, |button| button.label.clone()).unwrap()
    });
    assert_eq!(label, "还原 1 项");
    conversation.click(confirm);
    conversation.running.turn_until("it is undone", |running| {
        last(running, MAIN).is_some() && !undos(running, MAIN).is_busy
    });
    assert!(!made.exists());
}

#[test]
fn an_undo_can_be_taken_back_once_the_folder_is_back() {
    let mut conversation = Conversation::open(vec![vec![write("new.txt", "new\n")]]);
    conversation.undo(0, false);
    let away = conversation.root.with_extension("away");
    std::fs::rename(&conversation.root, &away).unwrap();
    let button = target_ids::CONVERSATION_UNDO_TAKE_BACK;
    conversation.with_button(MAIN, button, |cx, button| {
        cx.update_component(button, |_, cx| cx.emit(Activate))
            .unwrap();
    });
    conversation
        .running
        .turn_until("the user is told", |running| {
            let shell = running.store(MAIN).shell();
            !shell.toast_message().get_untracked().is_empty()
        });
    let shell = conversation.running.store(MAIN).shell();
    let told = shell.toast_message().get_untracked();
    assert!(!told.contains("os error"), "{told}");
    conversation
        .running
        .turn_until("the row waits for the folder", |running| {
            !running.is_mounted(MAIN, button)
        });

    std::fs::rename(&away, &conversation.root).unwrap();
    let context = conversation.running.host.context_for(MAIN);
    context.dispatch(ShellMsg::WindowFocusChanged(true).into());
    conversation
        .running
        .turn_until("it is offered again", |running| {
            running.is_mounted(MAIN, button)
        });
    conversation.take_back(MAIN);
    assert_eq!(conversation.read("new.txt").as_deref(), Some("new\n"));
}

#[test]
fn what_others_changed_goes_only_if_the_user_wants_that_and_saw_it() {
    let mut conversation = Conversation::open(vec![vec![
        write("new.txt", "new\n"),
        write("src/a.rs", "changed\n"),
        write("src/b.rs", "changed\n"),
    ]]);
    let put = |conversation: &Conversation, path: &str, content: &str| {
        std::fs::write(conversation.root.join(path), content).unwrap();
    };
    put(&conversation, "src/a.rs", "mine\n");
    put(&conversation, "src/b.rs", "mine\n");
    conversation.open_restore_dialog();
    for path in ["src/a.rs", "src/b.rs"] {
        conversation.click_anyway(path);
    }
    assert_eq!(conversation.wanted_anyway(), ["src/a.rs", "src/b.rs"]);

    put(&conversation, "src/b.rs", "mine again\n");
    conversation.click(target_ids::CHECKPOINT_RESTORE_CONFIRM);
    conversation
        .running
        .turn_until("the user is told", |running| {
            let overlays = running.store(MAIN).conversation().overlays();
            overlays.checkpoint_restore_is_outdated().get_untracked()
        });
    conversation.wait_for_preview();
    assert_eq!(conversation.wanted_anyway(), ["src/a.rs"]);
    assert_eq!(conversation.read("new.txt").as_deref(), Some("new\n"));
    assert_eq!(conversation.read("src/a.rs").as_deref(), Some("mine\n"));

    conversation.click(target_ids::CHECKPOINT_RESTORE_CONFIRM);
    conversation.running.turn_until("it is undone", |running| {
        last(running, MAIN).is_some() && !undos(running, MAIN).is_busy
    });
    assert_eq!(conversation.read("new.txt"), None);
    assert!(conversation.read("src/a.rs").unwrap().starts_with("one\n"));
    let b = conversation.read("src/b.rs");
    assert_eq!(b.as_deref(), Some("mine again\n"));
    let undo = last(&conversation.running, MAIN).unwrap();
    assert_eq!((undo.files, undo.not_undone), (2, vec!["src/b.rs".into()]));
}

#[test]
fn what_the_user_saves_or_deletes_while_a_command_runs_is_kept_and_named() {
    let mut conversation = Conversation::open(vec![vec![text("好的")]]);
    let gone = conversation.root.join("src/gone.rs");
    std::fs::write(&gone, "gone\n").unwrap();
    let wait =
        "echo made > made.txt; for i in $(seq 600); do [ -e .git/go ] && exit; sleep 0.05; done";
    let command = json!({ "program": "sh", "args": ["-c", wait] });
    let command = tool_call("wait", "terminal.exec", command);
    let mut calls = vec![write("src/a.rs", "changed\n"), command].into_iter();
    conversation
        .adapter
        .set_script(move |_| calls.next().unwrap_or_else(|| text("新的回答")));
    conversation.dispatch(ConversationMsg::DraftPromptChanged("继续".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    let made = conversation.root.join("made.txt");
    conversation
        .running
        .turn_until("the command runs", |_| made.exists());

    let running = &mut conversation.running;
    running.send(MAIN, ShellMsg::SelectTab(WorkbenchTab::Files));
    for path in ["src/a.rs", "src/b.rs"] {
        running.send(MAIN, CodingMsg::SelectWorkspaceFile(path.into()));
        running.turn_until("the file is open", |running| {
            let files = running.store(MAIN).tools().files();
            files.selected_file_path().get_untracked() == path
                && !files.selected_file_content().get_untracked().is_empty()
        });
        type_into_store(running.store(MAIN), "mine\n");
        running.send(MAIN, CodingMsg::MarkWorkspaceFileDirty);
        running.send(MAIN, CodingMsg::SaveWorkspaceFile);
        let place = conversation.root.join(path);
        running.turn_until("it is saved", |_| {
            std::fs::read_to_string(&place).unwrap() == "mine\n"
        });
    }
    let delete = PendingConfirmAction::DeleteWorkspaceFile("src/gone.rs".into());
    running.send(MAIN, ShellMsg::RequestConfirm(delete));
    running.send(MAIN, ShellMsg::ConfirmPendingAction);
    running.turn_until("it is deleted", |_| !gone.exists());
    running.send(MAIN, ShellMsg::SelectTab(WorkbenchTab::Conversation));
    std::fs::write(conversation.root.join(".git/go"), "").unwrap();
    conversation.wait_for_answer();

    conversation.undo(1, false);
    assert_eq!(conversation.read("made.txt"), None);
    assert_eq!(conversation.read("src/a.rs").as_deref(), Some("mine\n"));
    assert_eq!(conversation.read("src/b.rs").as_deref(), Some("mine\n"));
    assert_eq!(conversation.read("src/gone.rs"), None);
    let undo = last(&conversation.running, MAIN).unwrap();
    assert_eq!(undo.not_undone, ["src/a.rs"]);
}

#[test]
fn the_messages_can_go_although_what_others_changed_stays() {
    let mut conversation = Conversation::open(vec![vec![write("src/a.rs", "changed\n")]]);
    std::fs::write(conversation.root.join("src/a.rs"), "mine\n").unwrap();
    conversation.open_restore_dialog();
    let confirm = target_ids::CHECKPOINT_RESTORE_CONFIRM;
    assert!(conversation.is_disabled(MAIN, confirm));
    conversation.click(target_ids::CHECKPOINT_RESTORE_REWIND_CHECK);
    conversation.click(confirm);
    conversation
        .running
        .turn_until("the messages are gone", |running| {
            let timeline = running.store(MAIN).conversation().timeline();
            timeline.timeline_entries().get_untracked().is_empty()
        });
    assert_eq!(conversation.read("src/a.rs").as_deref(), Some("mine\n"));
}

#[test]
fn everything_else_waits_or_is_refused_while_something_is_undone() {
    let mut conversation = Conversation::open(vec![vec![write("new.txt", "new\n")]]);
    let id = conversation.id.clone();
    let undoing = conversation.running.host.program().state.inner.undoing();
    let toast = |conversation: &Conversation| {
        let shell = conversation.running.store(MAIN).shell();
        shell.toast_message().get_untracked()
    };
    let rows = conversation.running.store(MAIN).conversation().timeline();
    let rows = rows.timeline_entries().get_untracked();
    let turn_id = rows.iter().find_map(|row| row.checkpoint_turn_id.clone());

    let elsewhere = undoing.begin(&id).unwrap();
    conversation.dispatch(ConversationMsg::ConfirmRestoreCodeCheckpoint {
        turn_id: turn_id.unwrap(),
        rewind_conversation: false,
    });
    let refusal = toast(&conversation);
    assert!(!refusal.is_empty());
    conversation
        .running
        .turn_for(std::time::Duration::from_millis(200));
    assert_eq!(conversation.read("new.txt").as_deref(), Some("new\n"));
    drop(elsewhere);

    conversation.regenerate(0);
    conversation.wait_for_dialog();
    let elsewhere = undoing.begin(&id).unwrap();
    let shell = conversation.running.store(MAIN).shell();
    shell.toast_message().set(String::new());
    conversation.dispatch(ConversationMsg::ReplaceAnswers {
        restore_files: true,
    });
    assert_eq!(toast(&conversation), refusal);
    conversation
        .running
        .turn_for(std::time::Duration::from_millis(200));
    assert_eq!(conversation.read("new.txt").as_deref(), Some("new\n"));
    assert_eq!(conversation.answers(), 1);

    let (asked, was_asked) = std::sync::mpsc::channel();
    conversation.adapter.set_script(move |_| {
        asked.send(()).unwrap();
        text("新的回答")
    });
    conversation.dispatch(ConversationMsg::DraftPromptChanged("继续".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation
        .running
        .turn_for(std::time::Duration::from_millis(300));
    assert!(was_asked.try_recv().is_err(), "the files are changing");
    drop(elsewhere);
    conversation.wait_for_answer();
}

#[test]
fn an_answer_that_waits_for_a_take_back_can_be_stopped() {
    let mut conversation = Conversation::open(vec![vec![write("new.txt", "new\n")]]);
    let undoing = conversation.running.host.program().state.inner.undoing();
    let (asked, was_asked) = std::sync::mpsc::channel();
    conversation.adapter.set_script(move |_| {
        asked.send(()).unwrap();
        text("新的回答")
    });
    let elsewhere = undoing.begin(&conversation.id).unwrap();
    conversation.dispatch(ConversationMsg::DraftPromptChanged("继续".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation
        .running
        .turn_for(std::time::Duration::from_millis(100));
    conversation.dispatch(ConversationMsg::StopGeneration);
    let is_over = |running: &Running| {
        let live = running.store(MAIN).conversation().live();
        live.generating_conversation_ids()
            .get_untracked()
            .is_empty()
    };
    conversation
        .running
        .turn_until("the answer is stopped", is_over);
    drop(elsewhere);
    conversation
        .running
        .turn_for(std::time::Duration::from_millis(300));
    assert!(was_asked.try_recv().is_err(), "it was stopped");
    let composer = conversation.running.store(MAIN).conversation().composer();
    assert_eq!(composer.draft_prompt().get_untracked(), "继续");

    conversation.dispatch(ConversationMsg::SubmitPrompt);
    conversation.wait_for_answer();
    assert!(was_asked.try_recv().is_ok());
}

#[test]
fn nothing_is_taken_back_while_the_conversation_runs() {
    let mut conversation = Conversation::open(vec![vec![write("new.txt", "new\n")]]);
    conversation.undo(0, false);
    assert!(!conversation.is_disabled(MAIN, target_ids::CONVERSATION_UNDO_TAKE_BACK));
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    conversation.adapter.set_script(move |_| {
        let _ = wait.lock().unwrap().recv();
        text("新的回答")
    });
    conversation.dispatch(ConversationMsg::DraftPromptChanged("继续".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    assert!(conversation.is_disabled(MAIN, target_ids::CONVERSATION_UNDO_TAKE_BACK));
    let undo_id = last(&conversation.running, MAIN).unwrap().id;
    conversation.dispatch(ConversationMsg::TakeBackUndo { undo_id });
    assert_eq!(conversation.read("new.txt"), None);
    go_on.send(()).unwrap();
    conversation.wait_for_answer();
    assert!(!conversation.is_disabled(MAIN, target_ids::CONVERSATION_UNDO_TAKE_BACK));
    conversation.take_back(MAIN);
    assert_eq!(conversation.read("new.txt").as_deref(), Some("new\n"));
}

#[test]
fn an_undo_is_still_there_after_a_restart_and_named_when_deleting() {
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let id = {
        let mut desk = Desk::open(home.path(), workspace.path(), &adapter);
        let id = desk.conversation(&adapter, "改动", &[("new.txt", "new\n")]);
        let ask = || PendingConfirmAction::DeleteConversation(id.clone());
        let asked = |desk: &mut Desk| {
            let cx = desk.document.context_mut();
            desk.app.request_confirm(MAIN, cx, ask()).unwrap();
            desk.store().shell().confirm_message().get_untracked()
        };
        let without = asked(&mut desk);
        let turn_id = turn_of(&desk);
        desk.send(ConversationMsg::ConfirmRestoreCodeCheckpoint {
            turn_id,
            rewind_conversation: false,
        });
        assert_ne!(asked(&mut desk), without);
        id
    };
    let app = open_app(home.path(), workspace.path(), &adapter, |_| {});
    let mut running = Running::with(app, vec![home, workspace]);
    running.select(&id);
    let undo = last(&running, MAIN).unwrap();
    assert!(is_shown(&running, MAIN, &undo));
}

fn turn_of(desk: &Desk) -> String {
    let timeline = desk.store().conversation().timeline();
    let rows = timeline.timeline_entries().get_untracked();
    let mut rows = rows.iter().rev();
    let turn = rows.find_map(|row| row.checkpoint_turn_id.clone());
    turn.expect("a turn with changes")
}

#[test]
fn snapshots_of_the_dialog_and_the_rows() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let home = tempfile::tempdir().unwrap();
    let workspace = repository();
    let root = workspace.path();
    std::fs::create_dir(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/old-notes.md"), "old\n").unwrap();
    std::fs::write(root.join("docs/plan.md"), "plan\n").unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("完成"));
    let mut desk = Desk::open(home.path(), root, &adapter);
    let call = |tool: &str, input| tool_call(&format!("{tool}{input}"), tool, input);
    let turn: Vec<Reply> = vec![
        write("src/a.rs", "changed\n"),
        write(
            "crates/a-rather-long-directory/with-another-one-below/src/new.rs",
            "new\n",
        ),
        call(
            "workspace.delete_file",
            json!({ "path": "docs/old-notes.md" }),
        ),
        call(
            "workspace.rename_path",
            json!({ "from": "docs/plan.md", "to": "docs/roadmap.md" }),
        ),
        write("docs/roadmap.md", "roadmap\n"),
        write("docs/plan.md", "new plan\n"),
    ];
    let id = {
        let harness = desk.app.harness_arc();
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        let made = harness
            .create_conversation(Some(&project), "统一写入入口")
            .unwrap();
        harness
            .set_conversation_lilia_permission_mode(
                &made.id,
                lilia_harness::LiliaPermissionMode::Bypass,
            )
            .unwrap();
        let mut calls = turn.into_iter();
        adapter.set_script(move |_| calls.next().unwrap_or_else(|| text("入口已经统一。")));
        harness
            .run_conversation_prompt(&made.id, "统一写入入口")
            .unwrap();
        made.id.as_str().to_owned()
    };
    desk.send(ShellMsg::SelectConversation(id));
    let turn_id = turn_of(&desk);
    let after_turn = Some(turn_id.clone());
    let undo = |id: &str, files, not_undone: &[&str], is_rewound, not_taken_back: &[&str]| {
        let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        StoredUndo {
            id: id.into(),
            at_unix_ms: 1,
            after_turn: after_turn.clone(),
            files,
            folders: 0,
            not_undone: owned(not_undone),
            later_lost: Vec::new(),
            is_rewound,
            not_taken_back: owned(not_taken_back),
            other_folder: None,
            newer_in_other_folder: None,
        }
    };
    let kept = |path: &str, reason| KeptPath {
        path: path.into(),
        reason,
        digest: path.into(),
        moved_from: None,
        others: Vec::new(),
        changes: vec![RestoreChange {
            path: path.into(),
            kind: RestoreChangeKind::PutBack,
        }],
        names: vec![path.into()],
    };
    let states = [
        ("undone", vec![undo("1", 4, &[], false, &[])]),
        (
            "several",
            vec![
                undo("1", 3, &["docs/plan.md"], false, &[]),
                undo("2", 2, &[], true, &[]),
            ],
        ),
        (
            "partly",
            vec![undo(
                "1",
                5,
                &[],
                true,
                &["src/a.rs", "src/b.rs", "src/c.rs"],
            )],
        ),
    ];
    let mut elsewhere = undo("1", 4, &[], false, &[]);
    elsewhere.other_folder = Some("/home/dev/projects/lilia-old".into());
    let mut held_up = undo("1", 4, &[], false, &[]);
    held_up.newer_in_other_folder = elsewhere.other_folder.clone();
    let states = [
        states[0].clone(),
        states[1].clone(),
        states[2].clone(),
        ("elsewhere", vec![elsewhere]),
        ("held-up", vec![held_up]),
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
        for (width, height, size) in [(1280, 800, ""), (560, 620, "-narrow")] {
            desk.viewport = Size { width, height };
            let mut paint = |desk: &mut Desk, name: &str| {
                desk.layout();
                let name = format!("{name}-{theme}{size}");
                snapshot(desk, &mut snapshots, "LILIA_UNDO_SNAPSHOT_DIR", &name);
            };
            desk.send(ConversationMsg::RequestRestoreCodeCheckpoint(
                turn_id.clone(),
            ));
            paint(&mut desk, "dialog");
            let overlays = desk.store().conversation().overlays();
            let changes = overlays
                .checkpoint_restore_preview()
                .get_untracked()
                .changes;
            overlays.checkpoint_restore_preview().update(|preview| {
                preview.answers = 2;
                preview.changed_later = true;
                preview.not_restorable = vec![String::from("data/recording.bin")];
            });
            paint(&mut desk, "dialog-kept");
            overlays.checkpoint_restore_preview().update(|preview| {
                preview.changes.clear();
            });
            paint(&mut desk, "dialog-only-kept");
            overlays.checkpoint_restore_preview().update(|preview| {
                preview.not_restorable.clear();
                preview.changed_later = false;
                preview.kept = vec![
                    kept("docs/storage.md", KeptReason::ChangedSince),
                    kept(
                        "crates/a-rather-long-directory/with-another-one-below/src/lib.rs",
                        KeptReason::OtherConversation,
                    ),
                    KeptPath {
                        moved_from: Some("scripts".into()),
                        others: vec!["tools/check.sh".into(), "tools/release.sh".into()],
                        changes: vec![RestoreChange {
                            path: "scripts".into(),
                            kind: RestoreChangeKind::MoveBack {
                                from: "tools".into(),
                                is_edited: false,
                            },
                        }],
                        ..kept("tools", KeptReason::OtherConversation)
                    },
                ];
            });
            let restorable = overlays.checkpoint_restore_preview().get_untracked();
            paint(&mut desk, "dialog-others-only");
            overlays.checkpoint_restore_preview().update(|preview| {
                preview.answers = 1;
                preview.changes = changes.clone();
            });
            paint(&mut desk, "dialog-others");
            for path in ["docs/storage.md", "tools"] {
                desk.send(ConversationMsg::SetRestoreAnyway {
                    path: path.into(),
                    anyway: true,
                });
            }
            paint(&mut desk, "dialog-others-anyway");
            overlays.checkpoint_restore_is_outdated().set(true);
            paint(&mut desk, "dialog-others-outdated");
            overlays.checkpoint_restore_is_outdated().set(false);
            overlays.checkpoint_restore_anyway().set(Vec::new());
            overlays
                .checkpoint_restore_preview()
                .set(CheckpointPreview {
                    kept: Vec::new(),
                    ..restorable
                });
            overlays.checkpoint_restore_rewind_conversation().set(true);
            paint(&mut desk, "dialog-done");
            desk.send(ConversationMsg::CloseCheckpointRestoreDialog);
            for (name, undos) in &states {
                desk.store().conversation().undos().set(ConversationUndos {
                    undos: undos.clone(),
                    is_busy: false,
                });
                paint(&mut desk, name);
                let session = desk.app.window_session(MAIN).unwrap();
                let world = desk.document.context().world();
                let button = target_ids::CONVERSATION_UNDO_TAKE_BACK;
                let is_offered = session.targets.mounted_node_id(world, button).is_some();
                assert_eq!(is_offered, !["elsewhere", "held-up"].contains(name));
            }
        }
    }
}
