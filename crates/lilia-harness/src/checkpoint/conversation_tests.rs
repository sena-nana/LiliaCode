use std::collections::BTreeMap;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

use lilia_plugin_workspace::WorkspaceSandbox;
use serde_json::json;

use super::entries::files_in;
use super::*;

/// Conversations, each named like its session, that work in one directory.
struct Shared {
    _home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    sandbox: WorkspaceSandbox,
    store: WorkspaceCheckpointStore,
}

fn turn_id(conversation: &str, turn: &str) -> String {
    format!("{conversation}-{turn}")
}

fn owner((conversation, turn): (&str, &str)) -> CallOwner {
    CallOwner {
        conversation: conversation.to_owned(),
        turn: Some((conversation.to_owned(), turn_id(conversation, turn))),
    }
}

impl Shared {
    fn new(files: &[(&str, &str)]) -> Self {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let shared = Self {
            sandbox: WorkspaceSandbox::new(workspace.path()).expect("sandbox"),
            store: WorkspaceCheckpointStore::from_lilia_home(home.path()),
            _home: home,
            workspace,
        };
        for (path, content) in files {
            shared.put(path, content);
        }
        shared
    }

    fn path(&self, path: &str) -> PathBuf {
        self.workspace.path().join(path)
    }

    fn put(&self, path: &str, content: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, content).expect("write");
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.path(path)).expect("remove");
    }

    fn files(&self) -> BTreeMap<String, String> {
        let root = self.workspace.path();
        let read = |path: PathBuf| {
            let name = path.strip_prefix(root).expect("name").to_str()?.to_owned();
            Some((name, fs::read_to_string(path).ok()?))
        };
        let files = files_in(root).expect("files");
        files.into_iter().filter_map(read).collect()
    }

    fn assert_files(&self, files: &[(&str, &str)]) {
        let files = files.iter().map(|(a, b)| (a.to_string(), b.to_string()));
        assert_eq!(self.files(), files.collect());
    }

    fn write(&self, turn: (&str, &str), path: &str, content: &str) {
        let input = json!({ "path": path });
        let tool = ("workspace.write_file", &input);
        self.store
            .watch_tool(&self.sandbox, &owner(turn), tool, || {
                (self.put(path, content), true)
            });
    }

    fn rename(&self, turn: (&str, &str), from: &str, to: &str) {
        let input = json!({ "from": from, "to": to });
        let tool = ("workspace.rename_path", &input);
        self.store
            .watch_tool(&self.sandbox, &owner(turn), tool, || {
                self.sandbox.rename_path(from, to).expect("rename");
                ((), true)
            });
    }

    fn create_dir(&self, turn: (&str, &str), path: &str) {
        let input = json!({ "path": path });
        let tool = ("workspace.create_dir", &input);
        self.store
            .watch_tool(&self.sandbox, &owner(turn), tool, || {
                (fs::create_dir_all(self.path(path)).expect("dir"), true)
            });
    }

    /// Whatever happens in `run` happens while the command runs.
    fn command(&self, turn: (&str, &str), run: impl FnOnce()) {
        self.store.watch_command(&self.sandbox, &owner(turn), run);
    }

    fn hook(&self, turn: (&str, &str), targets: &[&str], run: impl FnOnce()) {
        self.store
            .watch_hook(&self.sandbox, &owner(turn), targets, run);
    }

    fn preview(&self, (conversation, turn): (&str, &str)) -> CheckpointRestorePreview {
        self.store
            .preview_checkpoint_restore(
                &self.sandbox,
                conversation,
                conversation,
                &turn_id(conversation, turn),
            )
            .expect("preview")
    }

    fn restore(
        &self,
        (conversation, turn): (&str, &str),
        anyway: &[RestoreAnyway],
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let owner = (conversation, conversation);
        self.store.restore_conversation_checkpoint(
            &self.sandbox,
            owner,
            &turn_id(conversation, turn),
            anyway,
            None,
        )
    }

    /// Returns what stays because of others.
    fn undo(&self, turn: (&str, &str)) -> Vec<(String, KeptReason)> {
        let preview = self.preview(turn);
        let result = self.restore(turn, &[]).expect("restore");
        let mut told = preview.kept;
        told.iter_mut().for_each(|kept| kept.changes.clear());
        assert_eq!(told, result.kept);
        assert_eq!(preview.not_undone, result.not_undone);
        let kept: Vec<&String> = result.kept.iter().map(|kept| &kept.path).collect();
        assert_eq!(kept, result.not_undone.iter().collect::<Vec<_>>());
        let kept = result.kept.into_iter();
        kept.map(|kept| (kept.path, kept.reason)).collect()
    }

    fn take_back(&self, conversation: &str) -> Vec<String> {
        let last = self.store.undos(conversation, None).pop().expect("an undo");
        let taken = self
            .store
            .undo_last_restore(&self.sandbox, conversation, &last.id, None);
        taken.expect("take back").not_undone
    }
}

fn others(path: &str) -> Vec<(String, KeptReason)> {
    vec![(path.to_owned(), KeptReason::OtherConversation)]
}

fn since(path: &str) -> Vec<(String, KeptReason)> {
    vec![(path.to_owned(), KeptReason::ChangedSince)]
}

fn anyway(kept: &KeptPath) -> RestoreAnyway {
    RestoreAnyway {
        path: kept.path.clone(),
        digest: kept.digest.clone(),
    }
}

const A: (&str, &str) = ("a", "1");
const B: (&str, &str) = ("b", "1");

#[test]
fn a_command_does_not_take_what_a_tool_changes_beside_it() {
    let shared = Shared::new(&[("b", "old"), ("own", "old")]);
    shared.command(A, || {
        shared.write(B, "b", "by B");
        shared.write(B, "new", "by B");
        shared.put("own", "by A");
    });
    assert!(shared.undo(A).is_empty());
    shared.assert_files(&[("b", "by B"), ("new", "by B"), ("own", "old")]);
    assert!(shared.undo(B).is_empty());
    shared.assert_files(&[("b", "old"), ("own", "old")]);
}

#[test]
fn a_tool_keeps_what_a_running_command_had_written_before() {
    let shared = Shared::new(&[("b", "old")]);
    shared.command(A, || {
        shared.put("b", "by A");
        shared.write(B, "b", "by B");
    });
    assert_eq!(shared.undo(A), others("b"));
    shared.assert_files(&[("b", "by B")]);
    assert!(shared.undo(B).is_empty());
    shared.assert_files(&[("b", "by A")]);
    assert!(shared.undo(A).is_empty());
    shared.assert_files(&[("b", "old")]);
}

#[test]
fn a_change_between_two_changes_of_a_command_is_not_lost() {
    let shared = Shared::new(&[("b", "old")]);
    shared.command(A, || {
        shared.put("b", "by A");
        shared.write(B, "b", "by B");
        shared.put("b", "by A again");
    });
    assert_eq!(shared.undo(A), others("b"));
    assert_eq!(shared.undo(B), others("b"));
    shared.assert_files(&[("b", "by A again")]);
}

#[test]
fn what_a_command_found_can_be_the_passing_work_of_another() {
    for b_ends_first in [true, false] {
        let shared = Shared::new(&[("f", "work"), ("own", "old")]);
        let put_back = || shared.put("f", "work");
        shared.command(A, || {
            shared.put("f", "stashed");
            shared.command(B, || {
                if b_ends_first {
                    put_back();
                }
                shared.put("own", "by B");
            });
            if !b_ends_first {
                put_back();
            }
        });
        shared.undo(B);
        assert_eq!(shared.files()["f"], "work");
        shared.undo(A);
        assert_eq!(shared.files()["f"], "work");
    }
}

#[test]
fn what_two_commands_may_have_written_stays_and_is_named() {
    let shared = Shared::new(&[("f", "old"), ("own", "old")]);
    shared.command(A, || {
        shared.put("own", "by A");
        shared.command(B, || shared.put("f", "by one of them"));
    });
    // What was there before the other one started is certain.
    assert_eq!(shared.undo(A), others("f"));
    assert_eq!(shared.undo(B), others("f"));
    shared.assert_files(&[("f", "by one of them"), ("own", "old")]);
}

#[test]
fn what_a_command_wrote_that_still_runs_stays() {
    let shared = Shared::new(&[("f", "old"), ("own", "old")]);
    shared.command(A, || {
        shared.write(B, "f", "by B");
        shared.write(B, "own", "by B");
        std::thread::sleep(FILE_CLOCK_DELAY);
        shared.put("f", "by A");
        assert_eq!(shared.undo(B), others("f"));
        shared.assert_files(&[("f", "by A"), ("own", "old")]);
    });
    // The undo is not the work of the command.
    assert!(shared.undo(A).is_empty());
    shared.assert_files(&[("f", "by B"), ("own", "old")]);
}

#[test]
fn a_command_and_a_tool_of_one_turn_are_undone_together() {
    let shared = Shared::new(&[("f", "old"), ("g", "old"), ("h", "old")]);
    shared.command(A, || {
        shared.write(A, "f", "tool");
        shared.put("f", "command");
        shared.put("g", "command");
        shared.write(A, "g", "tool");
        shared.put("h", "command");
        shared.write(A, "h", "tool");
        shared.put("h", "command again");
    });
    assert!(shared.undo(A).is_empty());
    shared.assert_files(&[("f", "old"), ("g", "old"), ("h", "old")]);
    assert!(shared.take_back("a").is_empty());
    shared.assert_files(&[("f", "command"), ("g", "tool"), ("h", "command again")]);
}

#[test]
fn a_hook_continues_the_turn_that_triggered_it() {
    let shared = Shared::new(&[("f", "old"), ("theirs", "old")]);
    shared.write(A, "f", "new");
    let format = || {
        shared.put("f", "new, formatted");
        shared.write(B, "theirs", "by B");
    };
    shared.hook(A, &[], format);
    assert!(shared.undo(A).is_empty());
    shared.assert_files(&[("f", "old"), ("theirs", "by B")]);
}

#[test]
fn what_the_user_changed_stays_and_is_named() {
    let shared = Shared::new(&[("between", "old"), ("after", "old"), ("gone", "old")]);
    for path in ["between", "after", "gone"] {
        shared.write(A, path, "by A");
    }
    shared.put("between", "by the user");
    shared.write(("a", "2"), "between", "by A again");
    shared.put("after", "by the user");
    shared.remove("gone");
    let changed = ["after", "between", "gone"].map(|path| since(path).remove(0));
    assert_eq!(shared.undo(A), changed);
    shared.assert_files(&[("between", "by A again"), ("after", "by the user")]);
    assert!(shared.undo(("a", "2")).is_empty());
    shared.assert_files(&[("between", "by the user"), ("after", "by the user")]);
}

#[test]
fn undoing_further_and_taking_it_back_again_is_no_change_of_others() {
    let shared = Shared::new(&[("f", "old"), ("d/x", "old x")]);
    shared.write(A, "f", "1");
    shared.rename(A, "d", "e");
    shared.write(("a", "2"), "f", "2");
    shared.write(("a", "2"), "e/x", "2");
    let after = shared.files();
    for _ in 0..2 {
        assert!(shared.undo(("a", "2")).is_empty());
        assert!(shared.undo(A).is_empty());
        shared.assert_files(&[("f", "old"), ("d/x", "old x")]);
        assert!(shared.take_back("a").is_empty());
        assert!(shared.take_back("a").is_empty());
        assert_eq!(shared.files(), after);
    }
}

#[test]
fn a_folder_with_work_of_another_conversation_is_not_moved_back() {
    let shared = Shared::new(&[("d/x", "old x"), ("d/y", "old y")]);
    shared.rename(A, "d", "e");
    shared.write(B, "e/x", "by B");
    let after = shared.files();
    assert_eq!(shared.undo(A), others("e"));
    assert_eq!(shared.files(), after);
    assert!(shared.undo(B).is_empty());
    assert!(shared.undo(A).is_empty());
    shared.assert_files(&[("d/x", "old x"), ("d/y", "old y")]);
}

#[test]
fn taking_an_undo_back_leaves_what_another_conversation_removed_since() {
    let shared = Shared::new(&[("f", "old"), ("g", "old")]);
    shared.write(A, "f", "by A");
    shared.write(A, "g", "by A");
    assert!(shared.undo(A).is_empty());
    shared.command(B, || shared.remove("f"));
    assert_eq!(shared.take_back("a"), ["f"]);
    shared.assert_files(&[("g", "by A")]);
}

#[test]
fn the_only_copy_of_what_somebody_else_wrote_stays() {
    let shared = Shared::new(&[("a", "old")]);
    shared.write(A, "a", "by A");
    shared.put("a", "by the user");
    shared.command(A, || {
        fs::rename(shared.path("a"), shared.path("b")).expect("rename");
        shared.put("a", "by A again");
    });
    let result = shared.restore(A, &[]).expect("restore");
    assert_eq!(result.not_undone, ["a", "b"]);
    shared.assert_files(&[("a", "by A again"), ("b", "by the user")]);
}

#[test]
fn a_file_renamed_during_a_command_of_its_conversation_stays_or_goes_back_whole() {
    let shared = Shared::new(&[]);
    shared.command(A, || {
        shared.put("a", "by the command");
        shared.rename(A, "a", "b");
        shared.write(B, "a", "by B");
    });
    let result = shared.restore(A, &[]).expect("restore");
    let files = shared.files();
    assert_eq!(files["a"], "by B");
    assert_eq!(files.contains_key("b"), !result.not_undone.is_empty());
}

#[test]
fn taking_an_undo_back_does_not_move_what_somebody_put_there() {
    let shared = Shared::new(&[("b", "old")]);
    shared.write(A, "a", "new");
    shared.rename(A, "a", "c");
    assert!(shared.undo(A).is_empty());
    shared.put("a", "by the user");
    assert_eq!(shared.take_back("a"), ["a"]);
    shared.assert_files(&[("a", "by the user"), ("b", "old")]);
}

#[test]
fn undoing_the_rest_leaves_what_an_undo_restored_where_it_is() {
    let shared = Shared::new(&[("b", "old"), ("mixed", "old")]);
    shared.write(A, "mixed", "by A");
    shared.write(A, "a", "new");
    shared.rename(A, "a", "b");
    shared.command(A, || shared.remove("b"));
    shared.write(B, "mixed", "by B");
    for _ in 0..2 {
        assert_eq!(shared.undo(A), others("mixed"));
        shared.assert_files(&[("b", "old"), ("mixed", "by B")]);
    }
}

#[test]
fn restoring_anyway_replaces_only_what_the_preview_shows() {
    let shared = Shared::new(&[("a", "old a"), ("d/x", "old x"), ("other", "old")]);
    shared.rename(A, "d/x", "a");
    shared.write(A, "other", "by A");
    shared.put("a", "by the user");
    shared.put("d/x", "new, by the user");
    shared.put("other", "by the user");
    let preview = shared.preview(A);
    let [moved, _] = &preview.kept[..] else {
        panic!("{:?}", preview.kept);
    };
    assert_eq!(moved.path, "a");
    assert_eq!(moved.moved_from.as_deref(), Some("d/x"));
    assert_eq!(moved.others, ["d/x"]);
    let wanted = [anyway(moved)];

    // Neither of the two files may have changed since.
    for path in ["a", "d/x"] {
        let content = shared.files()[path].clone();
        shared.put(path, "changed after the preview");
        let before = shared.files();
        assert!(shared.restore(A, &wanted).is_err());
        assert_eq!(shared.files(), before);
        shared.put(path, &content);
    }
    let preview = shared.preview(A);
    let before = shared.files();
    let result = shared.restore(A, &[anyway(&preview.kept[0])]);
    assert_eq!(result.expect("restore").not_undone, ["other"]);
    let files = shared.files();
    assert_eq!(files["a"], "old a");
    assert_eq!(files["other"], "by the user");
    assert!(shared.take_back("a").is_empty());
    assert_eq!(shared.files(), before);
}

#[test]
fn what_the_user_saves_between_two_commands_belongs_to_neither() {
    let shared = Shared::new(&[("f", "old"), ("g", "old")]);
    shared.command(A, || shared.put("f", "1"));
    let save = || shared.put("g", "mine");
    shared.store.watch_user(&shared.sandbox, &["g"], save);
    shared.command(A, || shared.put("f", "2"));
    assert!(shared.undo(A).is_empty());
    shared.assert_files(&[("f", "old"), ("g", "mine")]);
}

#[test]
fn what_does_not_come_back_with_a_moved_folder_is_named() {
    let shared = Shared::new(&[("d/x", "old"), ("e/x", "moved"), ("e/y", "moved")]);
    shared.command(A, || fs::remove_dir_all(shared.path("d")).expect("remove"));
    shared.rename(A, "e", "d");
    assert!(shared.undo(A).is_empty());
    shared.assert_files(&[("d/x", "old"), ("e/x", "moved"), ("e/y", "moved")]);
    shared.remove("e/x");
    assert_eq!(shared.take_back("a"), ["d/x"]);
    shared.assert_files(&[("d/y", "moved")]);
}

#[test]
fn what_is_missing_of_a_moved_folder_is_named() {
    let shared = Shared::new(&[("d/x", "old"), ("d/y", "old")]);
    shared.rename(A, "d", "e");
    shared.remove("e/x");
    let preview = shared.preview(A);
    assert_eq!(preview.not_restorable(), ["d/x"]);
    assert_eq!(shared.restore(A, &[]).expect("restore").not_undone, ["d/x"]);
    shared.assert_files(&[("d/y", "old")]);
}

#[test]
fn what_is_missing_of_a_folder_that_somebody_moved_back_is_named() {
    let shared = Shared::new(&[("d/x", "old"), ("d/y", "old")]);
    shared.rename(A, "d", "e");
    shared.rename(B, "e/y", "d/y");
    fs::remove_dir_all(shared.path("e")).expect("remove");
    let preview = shared.preview(A);
    assert_eq!(preview.not_restorable(), ["d/x"]);
    assert_eq!(shared.restore(A, &[]).expect("restore").not_undone, ["d/x"]);
    shared.assert_files(&[("d/y", "old")]);
}

#[test]
fn a_moved_folder_names_what_others_made_in_it() {
    let shared = Shared::new(&[("d/x", "old"), ("d/y", "old")]);
    shared.rename(A, "d", "e");
    shared.write(B, "e/theirs", "by B");
    shared.write(B, "e/y", "by B");
    let preview = shared.preview(A);
    let [folder] = &preview.kept[..] else {
        panic!("{:?}", preview.kept);
    };
    assert_eq!(folder.moved_from.as_deref(), Some("d"));
    assert_eq!(folder.others, ["e/theirs", "e/y"]);
    assert_eq!(folder.names, preview.not_undone);
    assert!(preview.not_restorable().is_empty());

    // What the user put there moves along as well, and nothing is lost.
    shared.put("e/mine", "by the user");
    let preview = shared.preview(A);
    let [folder] = &preview.kept[..] else {
        panic!("{:?}", preview.kept);
    };
    assert_eq!(folder.others, ["e/theirs", "e/y", "e/mine"]);
    let [change] = &folder.changes[..] else {
        panic!("{:?}", folder.changes);
    };
    assert_eq!(change.path, "d");
    let is_whole = matches!(
        change.kind,
        RestoreChangeKind::MoveBack {
            is_edited: false,
            ..
        }
    );
    assert!(is_whole);
    shared.restore(A, &[anyway(folder)]).expect("restore");
    shared.assert_files(&[
        ("d/x", "old"),
        ("d/y", "by B"),
        ("d/theirs", "by B"),
        ("d/mine", "by the user"),
    ]);
}

#[test]
fn a_folder_moved_twice_names_what_came_in_between() {
    let shared = Shared::new(&[("d/x", "old")]);
    shared.rename(A, "d", "e");
    shared.write(A, "e/own", "by A");
    shared.write(A, "e/x", "by A");
    shared.put("e/mine", "by the user");
    shared.rename(A, "e", "f");
    shared.write(B, "f/theirs", "by B");
    shared.put("f/later", "by the user");
    let preview = shared.preview(A);
    let [folder] = &preview.kept[..] else {
        panic!("{:?}", preview.kept);
    };
    assert_eq!(folder.path, "f");
    assert_eq!(folder.others, ["f/theirs", "f/later", "f/mine"]);
}

/// What is undone is counted the same before and after.
#[test]
fn a_preview_and_its_undo_count_the_same() {
    let assert_same = |shared: &Shared, count: (usize, usize)| {
        let preview = shared.preview(A);
        let wanted: Vec<RestoreAnyway> = preview.kept.iter().map(anyway).collect();
        let kept = preview.kept.iter().flat_map(|kept| &kept.changes);
        let is_folder = |change: &&&RestoreChange| change.kind == RestoreChangeKind::RemoveFolder;
        let changes: Vec<&RestoreChange> = preview.changes.iter().chain(kept).collect();
        let folders = changes.iter().filter(is_folder).count();
        let paths: BTreeSet<&String> = changes.iter().map(|change| &change.path).collect();
        assert_eq!((paths.len() - folders, folders), count);
        let result = shared.restore(A, &wanted).expect("restore");
        assert!(result.not_undone.is_empty());
        let undo = shared.store.undos(A.0, None).pop().expect("an undo");
        assert_eq!((undo.files, undo.folders), count);
    };

    let shared = Shared::new(&[("d/x", "old"), ("d/y", "old"), ("a", "old")]);
    shared.rename(A, "d", "e");
    shared.write(A, "e/x", "by A");
    shared.write(A, "e/own", "by A");
    shared.write(A, "a", "by A");
    shared.write(B, "e/theirs", "by B");
    shared.put("d/in/the-way", "by the user");
    shared.put("d/x", "by the user");
    assert_same(&shared, (5, 0));

    let shared = Shared::new(&[("d/x", "old")]);
    shared.create_dir(A, "new/below");
    shared.write(A, "new/below/file", "by A");
    shared.create_dir(A, "other");
    assert_same(&shared, (1, 2));

    let shared = Shared::new(&[("d/x", "old")]);
    shared.rename(A, "d", "e");
    shared.create_dir(A, "e/new");
    shared.write(B, "e/theirs", "by B");
    assert_same(&shared, (1, 1));
}

#[test]
fn conversations_that_change_and_undo_at_the_same_time_end_with_their_own_files_as_before() {
    let shared = Shared::new(&[]);
    let names = ["a", "b", "c"];
    for name in names {
        shared.put(name, "old");
    }
    let before = shared.files();
    std::thread::scope(|scope| {
        for name in names {
            let shared = &shared;
            scope.spawn(move || {
                for round in 0..8 {
                    let round = round.to_string();
                    let turn = (name, round.as_str());
                    let new = format!("{name}-new");
                    shared.write(turn, name, "tool");
                    // Of two commands at the same time nobody could tell which did it.
                    if name == "a" {
                        shared.command(turn, || shared.put(&new, "command"));
                    }
                    shared.write(turn, &new, "tool");
                    shared.rename(turn, name, &format!("{name}-moved"));
                    shared.restore(turn, &[]).expect("restore");
                }
            });
        }
    });
    assert_eq!(shared.files(), before);
}

#[test]
fn what_a_hook_changes_belongs_to_its_turn_or_is_named() {
    let old = [("d/x", "old"), ("new", "old"), ("other", "old")];
    let shared = Shared::new(&old);
    let hook = |turn| {
        shared.hook(turn, &["new"], || {
            shared.put("e/x", "formatted");
            shared.put("new", "formatted");
            shared.put("other", "by the hook or the user");
            shared.put("made", "by the hook or the user");
        });
    };
    let during_hook = ["made", "other"].map(|path| (path.to_owned(), KeptReason::DuringHook));
    shared.write(A, "d/x", "by A");
    shared.rename(A, "d", "e");
    hook(A);
    assert_eq!(shared.undo(A), during_hook);
    let kept = "by the hook or the user";
    shared.assert_files(&[
        ("d/x", "old"),
        ("made", kept),
        ("new", "old"),
        ("other", kept),
    ]);
    let anyway: Vec<_> = shared.preview(A).kept.iter().map(anyway).collect();
    let result = shared.restore(A, &anyway).expect("restore");
    assert!(result.not_undone.is_empty());
    shared.assert_files(&old);

    let (a, b) = (("a", "2"), ("b", "2"));
    shared.command(b, || {
        shared.write(a, "d/x", "by A");
        shared.rename(a, "d", "e");
        hook(a);
    });
    let after = shared.files();
    let kept = |turn| shared.undo(turn).into_iter().map(|(path, _)| path);
    let paths = ["made", "new", "other"];
    assert!(
        kept(b)
            .collect::<Vec<_>>()
            .ends_with(&paths.map(String::from))
    );
    assert!(
        kept(a)
            .collect::<Vec<_>>()
            .ends_with(&paths.map(String::from))
    );
    assert_eq!(shared.files(), after);
}

#[test]
fn what_the_user_does_between_a_command_and_a_hook_stays() {
    for hook_of in [A, B] {
        let shared = Shared::new(&[("f", "old"), ("edited", "old"), ("removed", "old")]);
        shared.command(A, || shared.put("f", "by A"));
        shared.put("edited", "by the user");
        shared.put("made", "by the user");
        shared.remove("removed");
        shared.hook(hook_of, &[], || ());
        assert_eq!(shared.undo(A), []);
        shared.assert_files(&[
            ("edited", "by the user"),
            ("f", "old"),
            ("made", "by the user"),
        ]);
    }
}

#[test]
fn what_the_user_removed_from_a_moved_folder_does_not_come_back_unnamed() {
    let old = [("d/x", "old x"), ("d/y", "old y")];
    let shared = Shared::new(&old);
    shared.command(A, || {
        fs::rename(shared.path("d"), shared.path("e")).expect("rename");
    });
    shared.command(A, || {
        fs::rename(shared.path("e"), shared.path("f")).expect("rename");
    });
    shared.remove("f/x");
    assert_eq!(shared.undo(A), since("d/x"));
    shared.assert_files(&[("d/y", "old y")]);

    // Taking an undo back is no different.
    let shared = Shared::new(&old);
    shared.rename(A, "d", "e");
    assert_eq!(shared.undo(A), []);
    shared.remove("d/x");
    assert_eq!(shared.take_back("a"), ["e/x"]);
    shared.assert_files(&[("e/y", "old y")]);
}

#[test]
fn what_the_user_saves_beside_a_command_is_not_taken_for_its_work() {
    let shared = Shared::new(&[("both", "old"), ("saved", "old"), ("own", "old")]);
    let save = |path: &str| {
        let save = || shared.put(path, "by the user");
        shared.store.watch_user(&shared.sandbox, &[path], save);
    };
    shared.command(A, || {
        save("saved");
        shared.put("both", "by A");
        save("both");
        shared.put("own", "by A");
    });
    assert_eq!(shared.undo(A), since("both"));
    shared.assert_files(&[
        ("both", "by the user"),
        ("saved", "by the user"),
        ("own", "old"),
    ]);
}

#[test]
fn what_the_turn_removed_of_somebody_else_is_named() {
    let shared = Shared::new(&[]);
    shared.write(A, "n", "by A");
    shared.write(B, "n", "by B");
    let input = json!({ "path": "n" });
    let tool = ("workspace.delete_file", &input);
    shared
        .store
        .watch_tool(&shared.sandbox, &owner(A), tool, || {
            (shared.remove("n"), true)
        });
    assert_eq!(shared.undo(A), others("n"));
    shared.assert_files(&[]);
}

#[test]
fn a_command_that_goes_on_after_its_file_was_renamed_is_undone_as_a_whole() {
    for old in [&[][..], &[("a", "old")]] {
        let shared = Shared::new(old);
        shared.command(A, || {
            shared.put("a", "by the command");
            shared.rename(A, "a", "b");
            shared.put("a", "by the command again");
        });
        assert_eq!(shared.undo(A), []);
        shared.assert_files(old);
    }
}

#[test]
fn a_folder_that_took_the_place_of_a_removed_one_goes_back() {
    let old = [("d/x", "old x"), ("e/x", "other x"), ("e/y", "other y")];
    let shared = Shared::new(&old);
    shared.command(A, || fs::remove_dir_all(shared.path("d")).expect("remove"));
    shared.rename(A, "e", "d");
    assert_eq!(shared.undo(A), []);
    shared.assert_files(&old);
}

#[test]
fn a_folder_does_not_go_back_with_what_another_conversation_had_written() {
    let shared = Shared::new(&[("d/x", "old x")]);
    shared.rename(A, "d", "e");
    shared.write(B, "e/x", "by B");
    shared.write(A, "e/x", "by A");
    assert_eq!(shared.undo(A), others("e"));
}

/// The same folder under its old name again, without the turn having done that.
fn ways_back() -> [fn(&Shared); 4] {
    let outside = |shared: &Shared| {
        fs::rename(shared.path("e"), shared.path("d")).expect("move back");
    };
    [
        outside,
        |shared| shared.rename(B, "e", "d"),
        |shared| shared.rename(("a", "2"), "e", "d"),
        |shared| {
            let move_back = || fs::rename(shared.path("e"), shared.path("d"));
            shared.command(("a", "2"), || move_back().expect("move back"));
        },
    ]
}

#[test]
fn what_changed_during_a_hook_stays_after_its_folder_was_moved_away_and_back() {
    for move_back in ways_back() {
        let old = [("own", "old"), ("d/a", "old a"), ("d/b", "old b")];
        let shared = Shared::new(&old);
        shared.write(A, "own", "by A");
        shared.hook(A, &["own"], || {
            shared.put("d/a", "by the user");
            shared.put("d/n", "by the user");
        });
        shared.rename(A, "d", "e");
        move_back(&shared);
        let before = shared.files();

        let kept = shared.preview(A).kept;
        let all: Vec<_> = kept.iter().map(anyway).collect();
        shared.restore(A, &all).expect("restore anyway");
        shared.assert_files(&old);
        assert!(shared.take_back("a").is_empty());
        assert_eq!(shared.files(), before);

        let kept = shared.undo(A);
        assert!(!kept.is_empty());
        for (path, reason) in kept {
            assert!(shared.path(&path).exists(), "{path}");
            assert_eq!(reason, KeptReason::DuringHook);
        }
        let mut left = before.clone();
        left.insert("own".into(), "old".into());
        assert_eq!(shared.files(), left);
        assert!(shared.take_back("a").is_empty());
        assert_eq!(shared.files(), before);
    }
}

#[test]
fn what_the_user_wrote_between_two_changes_stays_after_its_folder_was_moved_away_and_back() {
    for move_back in ways_back() {
        let shared = Shared::new(&[("d/a", "old a"), ("d/b", "old b")]);
        shared.write(A, "d/a", "by A");
        shared.put("d/a", "by the user");
        shared.write(A, "d/a", "by the user and A");
        shared.write(A, "d/b", "by A");
        shared.rename(A, "d", "e");
        move_back(&shared);
        let kept = shared.undo(A);
        assert_eq!(kept.len(), 1);
        assert!(shared.path(&kept[0].0).exists());
        assert_eq!(kept[0].1, KeptReason::ChangedSince);
        assert_eq!(shared.files()["d/a"], "by the user and A");
    }
}

#[test]
fn what_a_turn_changed_in_a_folder_that_was_moved_back_is_undone() {
    let shared = Shared::new(&[("d/a", "old a"), ("d/b", "old b"), ("f", "old f")]);
    shared.write(A, "d/a", "by A");
    shared.rename(A, "d", "e");
    shared.write(A, "e/a", "by A again");
    shared.write(A, "e/new", "by A");
    shared.rename(A, "e/b", "e/c");
    shared.rename(A, "f", "g");
    shared.write(A, "g", "by A");
    fs::rename(shared.path("e"), shared.path("d")).expect("move back");
    fs::rename(shared.path("g"), shared.path("f")).expect("move back");
    let before = shared.files();
    assert_eq!(shared.undo(A), []);
    shared.assert_files(&[("d/a", "old a"), ("d/b", "old b"), ("f", "old f")]);
    assert!(shared.take_back("a").is_empty());
    assert_eq!(shared.files(), before);
}

#[test]
fn a_file_removed_after_an_undo_stays_removed_when_the_undo_is_taken_back() {
    for by_command in [true, false] {
        let shared = Shared::new(&[("d/a", "a"), ("d/b", "b")]);
        if by_command {
            let run = || fs::rename(shared.path("d"), shared.path("e")).expect("rename");
            shared.command(A, run);
        } else {
            shared.rename(A, "d", "e");
        }
        assert_eq!(shared.undo(A), []);
        shared.remove("d/a");
        assert_eq!(shared.take_back("a"), ["e/a"]);
        shared.assert_files(&[("e/b", "b")]);
    }
}

#[test]
fn an_undo_is_followed_by_what_comes_later_when_the_clock_was_set_back() {
    let shared = Shared::new(&[("f", "old")]);
    shared.write(A, "f", "by A");
    let turn_dir = shared.store.turn_dir("a", &turn_id("a", "1")).expect("dir");
    let mut manifest = read_manifest_if_exists(&turn_dir)
        .expect("read")
        .expect("manifest");
    manifest.created_at_unix_ms += 60 * 60 * 1000;
    write_manifest_as_of(&turn_dir, &manifest, SystemTime::now()).expect("write");
    assert_eq!(shared.undo(A), []);
    shared.put("f", "by the user");
    shared.write(("a", "2"), "f", "by A again");
    assert_eq!(shared.undo(A), []);
    shared.assert_files(&[("f", "by the user")]);
}

#[test]
fn what_is_in_the_way_of_a_move_back_stays_if_it_exists_nowhere_else() {
    let by_user = Shared::new(&[("config", "old")]);
    by_user.write(A, "config.new", "by A");
    by_user.put("config.new", "by the user");
    by_user.rename(A, "config", "config.bak");
    by_user.command(A, || {
        fs::rename(by_user.path("config.new"), by_user.path("config")).expect("rename");
    });

    let original = Shared::new(&[("a", "old a"), ("d/f", "old f")]);
    original.command(A, || {
        fs::rename(original.path("a"), original.path("x")).expect("rename");
    });
    original.write(A, "a", "by A");
    original.put("a", "by the user");
    original.rename(A, "d", "e");
    original.command(A, || {
        fs::create_dir(original.path("d")).expect("dir");
        fs::rename(original.path("x"), original.path("d/f")).expect("rename");
    });

    let old_config = [("config", "old")];
    let old_files = [("a", "old a"), ("d/f", "old f")];
    for (shared, old) in [(by_user, &old_config[..]), (original, &old_files[..])] {
        let before = shared.files();
        let kept = shared.preview(A).kept;
        let is_there = |kept: &KeptPath| shared.path(&kept.path).exists();
        assert!(!kept.is_empty() && kept.iter().all(is_there), "{kept:?}");
        shared.undo(A);
        assert_eq!(shared.files(), before);

        let all: Vec<_> = kept.iter().map(anyway).collect();
        let result = shared.restore(A, &all).expect("restore anyway");
        assert_eq!((result.kept, result.not_undone), (vec![], vec![]));
        shared.assert_files(old);
        assert!(shared.take_back("a").is_empty());
        assert_eq!(shared.files(), before);
    }
}

/// Leaves of the checkpoint what versions before the recorded states wrote.
fn make_old(shared: &Shared, turn: (&str, &str)) {
    let turn_dir = shared.store.turn_dir(turn.0, &turn_id(turn.0, turn.1));
    let turn_dir = turn_dir.expect("dir");
    let manifest = read_manifest_if_exists(&turn_dir).expect("read");
    let mut manifest = manifest.expect("manifest");
    manifest.touches.clear();
    for record in &mut manifest.moves {
        record.earlier_touches.clear();
        record.state = None;
        record.moved_at = 0;
    }
    write_manifest_as_of(&turn_dir, &manifest, SystemTime::now()).expect("write");
}

#[test]
fn an_old_checkpoint_takes_a_folder_for_moved_back_only_if_its_files_are_the_same() {
    let old = [("d/a", "old a"), ("d/b", "old b")];
    let shared = Shared::new(&old);
    shared.write(A, "d/a", "by A");
    shared.rename(A, "d", "e/s");
    shared.put("d/a", "by the user");
    let move_on = || fs::rename(shared.path("e"), shared.path("f")).expect("rename");
    shared.command(A, move_on);
    make_old(&shared, A);
    let before = shared.files();
    let result = shared.restore(A, &[]).expect("restore");
    assert!(!result.not_undone.is_empty());
    assert_eq!(shared.files().get("d/a"), before.get("d/a"));

    let shared = Shared::new(&old);
    shared.write(A, "d/a", "by A");
    shared.rename(A, "d", "e");
    fs::rename(shared.path("e"), shared.path("d")).expect("move back");
    make_old(&shared, A);
    assert_eq!(shared.undo(A), []);
    shared.assert_files(&old);
}

#[test]
fn what_the_user_put_where_a_moved_folder_was_stays_after_a_command_moved_it() {
    let shared = Shared::new(&[]);
    shared.write(A, "d/f", "by A");
    shared.rename(A, "d", "e");
    shared.put("d/f", "by the user");
    shared.command(A, || {
        fs::rename(shared.path("d/f"), shared.path("c")).expect("rename");
    });
    shared.put("d/g", "by the user, too");
    let before = shared.files();

    let kept = shared.preview(A).kept;
    let is_told = |path: &str| {
        let mut told = kept.iter().flat_map(|kept| &kept.names);
        told.any(|name| name == path)
    };
    assert!(is_told("c"), "{kept:?}");
    shared.restore(A, &[]).expect("restore");
    assert_eq!(shared.files(), before);

    let all: Vec<_> = kept.iter().map(anyway).collect();
    let result = shared.restore(A, &all).expect("restore anyway");
    assert_eq!(result.kept, []);
    shared.assert_files(&[]);
    assert!(shared.take_back("a").is_empty());
    assert_eq!(shared.files(), before);
}

#[test]
fn what_somebody_else_wrote_and_a_command_moved_stays_if_its_old_place_is_taken() {
    for by in [B, ("the user", "")] {
        let shared = Shared::new(&[("c", "old c")]);
        let put = |path: &str, content: &str| {
            if by == B {
                shared.write(B, path, content);
            } else {
                shared.put(path, content);
            }
        };
        put("p", "by somebody else");
        shared.command(A, || {
            fs::rename(shared.path("p"), shared.path("c")).expect("rename");
        });
        put("p/f", "later");
        let before = shared.files();

        let kept = shared.preview(A).kept;
        assert!(kept.iter().any(|kept| kept.path == "c"), "{kept:?}");
        shared.restore(A, &[]).expect("restore");
        assert_eq!(shared.files(), before);
        let all: Vec<_> = kept.iter().map(anyway).collect();
        shared.restore(A, &all).expect("restore anyway");
        assert_eq!(shared.files()["c"], "old c");
        assert!(shared.take_back("a").is_empty());
        assert_eq!(shared.files(), before);
    }
}

#[test]
fn a_folder_of_the_user_that_has_the_name_of_a_removed_file_is_not_moved() {
    let shared = Shared::new(&[("f", "old")]);
    shared.rename(A, "f", "g");
    shared.command(A, || shared.remove("g"));
    shared.put("g/x", "by the user");
    assert_eq!(shared.undo(A), []);
    shared.assert_files(&[("f", "old"), ("g/x", "by the user")]);
}

#[test]
fn what_the_turn_wrote_is_undone_wherever_its_commands_moved_it() {
    let shared = Shared::new(&[("x", "same")]);
    shared.write(A, "d/f", "by A");
    shared.write(A, "d/s/f", "same");
    shared.rename(A, "d", "e");
    shared.command(A, || {
        fs::rename(shared.path("e/f"), shared.path("c")).expect("rename");
        fs::rename(shared.path("e/s"), shared.path("d")).expect("rename");
    });
    shared.command(A, || {
        fs::rename(shared.path("c"), shared.path("d/c")).expect("rename");
    });
    assert_eq!(shared.undo(A), []);
    shared.assert_files(&[("x", "same")]);
}

#[test]
fn a_file_of_the_turn_goes_although_a_folder_that_moves_back_holds_the_same() {
    let shared = Shared::new(&[("pkg/__init__.py", ""), ("pkg/a", "a")]);
    shared.rename(A, "pkg", "lib");
    shared.write(A, "new/__init__.py", "");
    assert_eq!(shared.undo(A), []);
    shared.assert_files(&[("pkg/__init__.py", ""), ("pkg/a", "a")]);
}

#[test]
fn a_large_file_is_no_copy_of_one_with_the_same_size_and_time() {
    let at = SystemTime::now() - Duration::from_secs(60);
    for is_copy in [false, true] {
        let shared = Shared::new(&[]);
        let put = |path: &str, last: &[u8]| {
            shared.put(path, "");
            let mut file = File::create(shared.path(path)).expect("create");
            file.set_len(MAX_CHECKPOINT_FILE_BYTES).expect("size");
            file.seek(SeekFrom::End(0)).expect("seek");
            file.write_all(last).expect("write");
            file.set_modified(at).expect("time");
        };
        put("x", b"1");
        shared.command(A, || {
            fs::rename(shared.path("x"), shared.path("y")).expect("rename");
            put("c", b"2");
        });
        put("c", if is_copy { b"1" } else { b"3" });

        shared.undo(A);
        assert!(shared.path("x").exists());
        assert_eq!(shared.path("c").exists(), !is_copy);
    }
}

#[test]
fn what_the_turn_moved_is_undone_in_a_project_too_large_to_read() {
    let shared = Shared::new(&[]);
    for number in 0..120 {
        shared.put(&number.to_string(), "");
    }
    let before = shared.files();
    shared.command(A, || shared.put("d/f", "by A"));
    shared.rename(A, "d/f", "e/f");
    assert_eq!(shared.undo(A), []);
    assert_eq!(shared.files(), before);
}

#[test]
fn what_is_restored_anyway_tells_what_it_could_not_bring_back() {
    let shared = Shared::new(&[("f", "old")]);
    shared.rename(A, "f", "g");
    shared.put("f", "by the user");
    shared.command(A, || shared.remove("f"));
    let before = shared.files();

    let kept = shared.preview(A).kept;
    let all: Vec<_> = kept.iter().map(anyway).collect();
    let result = shared.restore(A, &all).expect("restore anyway");
    shared.assert_files(&[("f", "old")]);
    assert_eq!(result.not_undone, ["f"]);
    assert_eq!(result.later_lost, ["f"]);
    let undo = shared.store.undos("a", None).pop().expect("an undo");
    assert_eq!(undo.later_lost, ["f"]);
    assert_eq!(shared.take_back("a"), Vec::<String>::new());
    assert_eq!(shared.files(), before);
}

#[test]
fn an_undo_right_after_the_work_of_another_can_be_taken_back() {
    let shared = Shared::new(&[]);
    shared.write(B, "f", "by B");
    shared.rename(A, "f", "g");
    let before = shared.files();
    assert_eq!(shared.undo(A), []);

    let turn_dir = shared.store.turn_dir("b", &turn_id("b", "1")).expect("dir");
    let turn = read_manifest_if_exists(&turn_dir).expect("read");
    let at = turn.expect("manifest").touches["f"][0].found_at / 1_000_000;
    let log = shared
        .store
        .undo_dir("a")
        .expect("dir")
        .join("1/steps.jsonl");
    let text = fs::read_to_string(&log).expect("log");
    let (header, steps) = text.split_once('\n').expect("a header");
    let mut header: serde_json::Value = serde_json::from_str(header).expect("json");
    header["Undo"]["at_unix_ms"] = json!(at);
    fs::write(&log, format!("{header}\n{steps}")).expect("write");

    assert_eq!(shared.take_back("a"), Vec::<String>::new());
    assert_eq!(shared.files(), before);
}

#[test]
fn what_a_command_moved_to_the_name_of_a_moved_folder_stays() {
    let shared = Shared::new(&[("d/g", "g"), ("e/f", "f")]);
    shared.rename(A, "d/g", "d/s");
    let rename = |from: &str, to: &str| {
        shared.command(A, || {
            fs::rename(shared.path(from), shared.path(to)).expect("rename");
        });
    };
    rename("e/f", "d/g");
    rename("d", "h");
    shared.put("e/f", "by the user");
    rename("e/f", "d");
    let before = shared.files();
    let kept = shared.restore(A, &[]).expect("restore").kept;
    assert_eq!(shared.files(), before);
    assert!(
        kept.iter()
            .any(|kept| kept.others.contains(&"d".to_owned()))
    );
}
