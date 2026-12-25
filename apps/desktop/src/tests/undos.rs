//! 对话中的撤回还原，以及还原前的确认。

use lilia_harness::StoredUndo;
use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{Activate, Button, Entity};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, Size, gpu_probe};
use nana_ui_platform::WindowId;
use serde_json::json;

use super::desk::{Desk, open_app, repository, snapshot};
use super::found_messages::Running;
use super::replace_answers::{Conversation, write};
use super::support::{Reply, ScriptedAdapter, text, tool_call};
use crate::messages::{ConversationMsg, ShellMsg};
use crate::store::{
    ComposerStoreStoreFields, ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields,
    ConversationUndos, LiveStreamStoreStoreFields, ShellStoreStoreFields, TimelineStoreStoreFields,
    WorkbenchStoreStoreFields, row_before_undo,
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

    fn with_button<T>(
        &mut self,
        window: WindowId,
        act: impl FnOnce(&mut nana_ui::runtime::AppContext, Entity<Button>) -> T,
    ) -> T {
        let node = self
            .running
            .node(window, target_ids::CONVERSATION_UNDO_TAKE_BACK);
        let button = Entity::<Button>::from_stable_id(node.expect("the button is shown"));
        let host = &mut self.running.host;
        host.with_document_mut(window, |document| act(document.context_mut(), button))
            .unwrap()
            .unwrap()
    }

    fn is_disabled(&mut self, window: WindowId) -> bool {
        self.with_button(window, |cx, button| {
            cx.read(button, |button| button.disabled).unwrap()
        })
    }

    fn take_back(&mut self, window: WindowId) {
        let before = last(&self.running, window);
        self.with_button(window, |cx, button| {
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
    for gap in [30, 100, 250, 450] {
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
        conversation
            .running
            .turn_for(std::time::Duration::from_millis(gap));
        conversation.click_at(button);
        conversation
            .running
            .turn_for(std::time::Duration::from_millis(300));
        assert_eq!(conversation.read("one.txt").as_deref(), Some("one\n"));
        assert_eq!(conversation.read("two.txt"), None, "after {gap} ms");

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
    let rows = conversation.running.store(MAIN).conversation().timeline();
    let rows = rows.timeline_entries().get_untracked();
    let turn_id = rows.iter().find_map(|row| row.checkpoint_turn_id.clone());
    let request = ConversationMsg::RequestRestoreCodeCheckpoint(turn_id.unwrap());
    conversation.dispatch(request);
    conversation
        .running
        .turn_until("it is known what would happen", |running| {
            let overlays = running.store(MAIN).conversation().overlays();
            !overlays.checkpoint_restore_loading().get_untracked()
        });
    let confirm = |conversation: &mut Conversation| {
        let node = conversation
            .running
            .node(MAIN, target_ids::CHECKPOINT_RESTORE_CONFIRM);
        Entity::<Button>::from_stable_id(node.unwrap())
    };
    let button = confirm(&mut conversation);
    let is_disabled = |conversation: &mut Conversation| {
        let host = &mut conversation.running.host;
        host.with_document_mut(MAIN, |document| {
            let cx = document.context_mut();
            cx.read(button, |button| button.disabled).unwrap()
        })
        .unwrap()
        .unwrap()
    };
    assert!(is_disabled(&mut conversation));
    assert!(
        conversation
            .running
            .is_mounted(MAIN, target_ids::CHECKPOINT_RESTORE_REWIND_CHECK)
    );
    conversation.dispatch(ConversationMsg::SetCheckpointRewindConversation(true));
    assert!(!is_disabled(&mut conversation));
    let host = &mut conversation.running.host;
    host.with_document_mut(MAIN, |document| {
        let cx = document.context_mut();
        cx.update_component(button, |_, cx| cx.emit(Activate))
            .unwrap();
    })
    .unwrap()
    .unwrap();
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
    assert!(!conversation.is_disabled(MAIN));
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    conversation.adapter.set_script(move |_| {
        let _ = wait.lock().unwrap().recv();
        text("新的回答")
    });
    conversation.dispatch(ConversationMsg::DraftPromptChanged("继续".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    assert!(conversation.is_disabled(MAIN));
    let undo_id = last(&conversation.running, MAIN).unwrap().id;
    conversation.dispatch(ConversationMsg::TakeBackUndo { undo_id });
    assert_eq!(conversation.read("new.txt"), None);
    go_on.send(()).unwrap();
    conversation.wait_for_answer();
    assert!(!conversation.is_disabled(MAIN));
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
            not_undone: owned(not_undone),
            is_rewound,
            not_taken_back: owned(not_taken_back),
            other_folder: None,
            newer_in_other_folder: None,
        }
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
            overlays
                .checkpoint_restore_preview()
                .update(|preview| preview.not_restorable.clear());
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
