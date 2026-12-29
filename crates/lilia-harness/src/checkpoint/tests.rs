use std::fs::File;
use std::io::{ErrorKind, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};

use serde_json::json;

use super::command_snapshot::WorkspaceExecSnapshot;
use super::entries::{
    Contents, Transfer, faults, files_in, fingerprint_at, is_same_entry, overlap,
};
use super::*;

fn owner(session: &str, turn: &str) -> CallOwner {
    CallOwner {
        conversation: session.to_owned(),
        turn: Some((session.to_owned(), turn.to_owned())),
    }
}

/// Writes with the file tool.
fn write_as(
    store: &WorkspaceCheckpointStore,
    sandbox: &WorkspaceSandbox,
    (session, turn): (&str, &str),
    path: &str,
    content: &str,
) {
    let input = json!({ "path": path });
    let tool = ("workspace.write_file", &input);
    let write = || {
        let written = sandbox.write_atomic(path, content.as_bytes());
        (written.expect("write"), true)
    };
    store.watch_tool(sandbox, &owner(session, turn), tool, write);
}

#[test]
fn checkpoint_preserves_first_touch_and_restores_existed_and_removes_created() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
    let store = WorkspaceCheckpointStore::from_lilia_home(home.path());

    sandbox
        .write_atomic("src/main.rs", b"fn main() { println!(\"v0\"); }\n")
        .expect("seed main.rs");

    let turn = ("sess-1", "turn-1");
    let v1 = "fn main() { println!(\"v1\"); }\n";
    write_as(&store, &sandbox, turn, "src/main.rs", v1);
    // The first state stays the one from before the turn.
    let v2 = "fn main() { println!(\"v2\"); }\n";
    write_as(&store, &sandbox, turn, "src/main.rs", v2);
    let new = "pub const X: i32 = 1;\n";
    write_as(&store, &sandbox, turn, "src/new_file.rs", new);

    let summaries = store
        .list_session_checkpoints("sess-1")
        .expect("list checkpoints");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].turn_id, "turn-1");
    assert_eq!(summaries[0].files, vec!["src/main.rs", "src/new_file.rs"]);

    let restored = store
        .restore_conversation_checkpoint(&sandbox, ("sess-1", "sess-1"), "turn-1", &[], None)
        .expect("restore checkpoint");
    assert_eq!(restored.turn_id, "turn-1");
    assert_eq!(restored.restored_files, vec!["src/main.rs"]);
    assert_eq!(restored.removed_files, vec!["src/new_file.rs"]);
    assert_eq!(
        fs::read_to_string(workspace.path().join("src/main.rs")).expect("read main.rs"),
        "fn main() { println!(\"v0\"); }\n"
    );
    assert!(!workspace.path().join("src/new_file.rs").exists());
}

#[test]
fn checkpoint_restore_refuses_jail_escape_and_corrupted_manifest() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
    let store = WorkspaceCheckpointStore::from_lilia_home(home.path());

    let turn_dir = store.root_dir().join("sess-evil").join("turn-evil");
    fs::create_dir_all(&turn_dir).expect("mkdir");
    let mut files = BTreeMap::new();
    files.insert("../outside.txt".to_owned(), PreTurnFileState::DidNotExist);
    let manifest = TurnCheckpointManifest {
        files,
        ..TurnCheckpointManifest::new("sess-evil", "turn-evil", 1)
    };
    fs::write(
        turn_dir.join(MANIFEST_FILE_NAME),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .expect("write evil manifest");

    let err = store
        .restore_conversation_checkpoint(
            &sandbox,
            ("sess-evil", "sess-evil"),
            "turn-evil",
            &[],
            None,
        )
        .expect_err("must reject parent traversal");
    assert!(err.to_string().contains("escapes"));
}

#[test]
fn cascading_checkpoint_restore_and_preview_revert_later_turns() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
    let store = WorkspaceCheckpointStore::from_lilia_home(home.path());

    sandbox.write_atomic("a.txt", b"base\n").expect("seed a");

    let session = "sess-cascade";
    write_as(&store, &sandbox, (session, "turn-1"), "a.txt", "turn1\n");
    write_as(&store, &sandbox, (session, "turn-2"), "a.txt", "turn2\n");
    write_as(&store, &sandbox, (session, "turn-2"), "b.txt", "new\n");

    let preview = store
        .preview_checkpoint_restore(&sandbox, "sess-cascade", "sess-cascade", "turn-1")
        .expect("preview");
    assert_eq!(preview.reverted_turns, vec!["turn-1", "turn-2"]);
    assert_eq!(preview.files.len(), 2);
    let a_prev = preview.files.iter().find(|f| f.path == "a.txt").unwrap();
    assert_eq!(a_prev.action, CheckpointFileAction::Restore);
    assert!(a_prev.unified_diff.contains("-turn2"));
    assert!(a_prev.unified_diff.contains("+base"));

    let res = store
        .restore_conversation_checkpoint(
            &sandbox,
            ("sess-cascade", "sess-cascade"),
            "turn-1",
            &[],
            None,
        )
        .expect("cascade restore");
    assert_eq!(res.reverted_turns, vec!["turn-1", "turn-2"]);
    assert_eq!(res.restored_files, vec!["a.txt"]);
    assert_eq!(res.removed_files, vec!["b.txt"]);
    assert_eq!(res.affected_files, vec!["a.txt", "b.txt"]);
    assert_eq!(
        fs::read_to_string(workspace.path().join("a.txt")).unwrap(),
        "base\n"
    );
    assert!(!workspace.path().join("b.txt").exists());
}

#[test]
fn terminal_exec_delta_restore_and_redo_work() {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
    let store = WorkspaceCheckpointStore::from_lilia_home(home.path());

    sandbox
        .write_atomic("edit.txt", b"v1\n")
        .expect("seed edit");

    store.watch_command(&sandbox, &owner("sess-exec", "turn-exec"), || {
        let edited = sandbox.write_atomic("edit.txt", b"v2\n");
        edited.expect("mutate edit");
        let created = sandbox.write_atomic("created.txt", b"new\n");
        created.expect("create file");
    });

    let restored = store
        .restore_conversation_checkpoint(
            &sandbox,
            ("sess-exec", "sess-exec"),
            "turn-exec",
            &[],
            None,
        )
        .expect("restore");
    assert_eq!(restored.restored_files, vec!["edit.txt"]);
    assert_eq!(restored.removed_files, vec!["created.txt"]);
    assert_eq!(
        fs::read_to_string(workspace.path().join("edit.txt")).unwrap(),
        "v1\n"
    );
    assert!(!workspace.path().join("created.txt").exists());

    // Redo brings back v2 on edit.txt and recreates created.txt!
    let redone = store
        .undo_last_restore(
            &sandbox,
            "sess-exec",
            &store.undos("sess-exec", None)[0].id,
            None,
        )
        .expect("redo");
    assert!(redone.restored_files.contains(&"edit.txt".to_owned()));
    assert!(redone.restored_files.contains(&"created.txt".to_owned()));
    assert_eq!(
        fs::read_to_string(workspace.path().join("edit.txt")).unwrap(),
        "v2\n"
    );
    assert_eq!(
        fs::read_to_string(workspace.path().join("created.txt")).unwrap(),
        "new\n"
    );
}

/// Runs `commands` on a workspace made by `seed`, each as a command of one turn, and undoes
/// the turn. Every content that a file had before must then still be in some file.
fn assert_undo_keeps_old_files(seed: impl Fn(&Path), commands: &[&dyn Fn(&Path)]) {
    let home = tempfile::tempdir().expect("temp home");
    let workspace = tempfile::tempdir().expect("temp workspace");
    let root = workspace.path();
    let sandbox = WorkspaceSandbox::new(root).expect("sandbox");
    let store = WorkspaceCheckpointStore::from_lilia_home(home.path());
    seed(root);
    for command in commands {
        store.watch_command(&sandbox, &owner("s", "t"), || command(root));
    }
    let kept = contents(root);
    if !store
        .list_session_checkpoints("s")
        .expect("list")
        .is_empty()
    {
        store
            .restore_conversation_checkpoint(&sandbox, ("s", "s"), "t", &[], None)
            .expect("restore");
    }
    let left = contents(root);
    let lost: Vec<_> = kept
        .iter()
        .filter(|content| content.starts_with(b"old") && !left.contains(*content))
        .map(|content| String::from_utf8_lossy(&content[..content.len().min(40)]))
        .collect();
    assert!(lost.is_empty(), "lost {}: {:?}", lost.len(), lost.first());
}

fn contents(root: &Path) -> BTreeSet<Vec<u8>> {
    let mut found = BTreeSet::new();
    for entry in fs::read_dir(root).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            found.extend(contents(&path));
        } else {
            found.insert(fs::read(&path).expect("read"));
        }
    }
    found
}

/// Two directories that do not fit into one snapshot together. Which one is left out depends
/// on the order of the file system.
fn seed_many_files(root: &Path) {
    for dir in ["a", "b"] {
        fs::create_dir(root.join(dir)).expect("dir");
        for n in 0..70 {
            fs::write(root.join(dir).join(n.to_string()), format!("old {dir} {n}")).expect("seed");
        }
    }
}

#[test]
fn undo_keeps_files_that_the_snapshot_before_a_command_left_out() {
    for (removed, other) in [("a", "b"), ("b", "a")] {
        let remove = |root: &Path| fs::remove_dir_all(root.join(removed)).expect("remove");
        assert_undo_keeps_old_files(seed_many_files, &[&remove]);
        assert_undo_keeps_old_files(
            seed_many_files,
            &[&|root| {
                remove(root);
                fs::rename(root.join(other), root.join("moved")).expect("move");
            }],
        );
    }
}

#[test]
fn undo_keeps_the_only_copy_of_a_file_whose_content_was_not_saved() {
    assert_undo_keeps_old_files(
        seed_many_files,
        &[&|root| {
            for dir in ["a", "b"] {
                for n in (0..70).step_by(10) {
                    let file = root.join(dir).join(n.to_string());
                    fs::copy(&file, file.with_extension("bak")).expect("copy");
                    fs::write(&file, "new").expect("change");
                }
            }
        }],
    );
}

#[test]
fn undo_keeps_files_that_one_command_takes_away_and_the_next_brings_back() {
    let elsewhere = tempfile::tempdir().expect("temp dir");
    let away = elsewhere.path().join("away");
    for dir in ["a", "b"] {
        assert_undo_keeps_old_files(
            seed_many_files,
            &[
                &|root| fs::rename(root.join(dir), &away).expect("take away"),
                &|root| fs::rename(&away, root.join(dir)).expect("bring back"),
            ],
        );
    }
}

#[test]
fn undo_keeps_files_beyond_the_size_limits() {
    let content = |name: &str, len: usize| {
        let mut content = format!("old {name}").into_bytes();
        content.resize(len, 0);
        content
    };
    let seed = |root: &Path| {
        for dir in ["a", "b"] {
            fs::create_dir(root.join(dir)).expect("dir");
            for n in 0..4 {
                let file = root.join(dir).join(n.to_string());
                fs::write(file, content(&format!("{dir}{n}"), 15 << 20)).expect("seed");
            }
        }
        fs::write(root.join("large"), content("large", 17 << 20)).expect("seed");
    };
    for (removed, other) in [("a", "b"), ("b", "a")] {
        assert_undo_keeps_old_files(
            seed,
            &[&|root| {
                fs::remove_dir_all(root.join(removed)).expect("remove");
                fs::write(root.join("large"), "old, but short now").expect("shorten");
            }],
        );
        assert_undo_keeps_old_files(
            seed,
            &[&|root| {
                fs::remove_dir_all(root.join(removed)).expect("remove");
                fs::rename(root.join(other), root.join("moved")).expect("move");
            }],
        );
    }
}

#[cfg(unix)]
#[test]
fn undo_keeps_files_that_could_not_be_read_or_named_before() {
    use std::os::unix::fs::PermissionsExt;
    let allow = |path: PathBuf, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("permissions");
    };
    // Root can read them all the same, which leaves nothing to tell apart.
    assert_undo_keeps_old_files(
        |root| {
            fs::create_dir(root.join("dir")).expect("dir");
            fs::write(root.join("dir/file"), "old in dir").expect("seed");
            fs::write(root.join("file"), "old file").expect("seed");
            allow(root.join("dir"), 0o000);
            allow(root.join("file"), 0o000);
        },
        &[&|root| {
            allow(root.join("dir"), 0o755);
            allow(root.join("file"), 0o644);
        }],
    );
    let refused = Path::new("\\file");
    assert_undo_keeps_old_files(
        |root| fs::write(root.join(refused), "old file").expect("seed"),
        &[&|root| fs::rename(root.join(refused), root.join("file")).expect("rename")],
    );
}

#[test]
fn undo_removes_only_files_that_are_certainly_new() {
    for (max_entries, version, is_removed) in [
        (MAX_EXEC_SNAPSHOT_ENTRIES, MANIFEST_VERSION, true),
        (MAX_EXEC_SNAPSHOT_ENTRIES, 1, false),
        (110, MANIFEST_VERSION, true),
    ] {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let root = workspace.path();
        let sandbox = WorkspaceSandbox::new(root).expect("sandbox");
        let store = WorkspaceCheckpointStore::from_lilia_home(home.path());
        seed_many_files(root);
        let before = WorkspaceExecSnapshot::take(&sandbox, max_entries, None);
        let files: Vec<String> = before.files.keys().cloned().collect();
        let call = store.running_calls.begin(root, "s", |_| before);
        std::thread::sleep(FILE_CLOCK_DELAY);
        // Makes room for the new file in the next snapshot, whichever files that saves.
        for rel in files {
            fs::remove_file(root.join(rel)).expect("remove");
        }
        fs::write(root.join("new"), "new").expect("create");
        let window =
            call.end(|_| WorkspaceExecSnapshot::take(&sandbox, MAX_EXEC_SNAPSHOT_ENTRIES, None));
        store
            .record_window(&sandbox, &owner("s", "t"), &window, None)
            .expect("commit");
        let manifest_path = store
            .turn_dir("s", "t")
            .expect("dir")
            .join(MANIFEST_FILE_NAME);
        let mut manifest: TurnCheckpointManifest =
            serde_json::from_slice(&fs::read(&manifest_path).expect("read")).expect("parse");
        manifest.version = version;
        fs::write(&manifest_path, serde_json::to_vec(&manifest).expect("json")).expect("write");

        store
            .restore_conversation_checkpoint(&sandbox, ("s", "s"), "t", &[], None)
            .expect("restore");
        assert_eq!(!root.join("new").exists(), is_removed);
        assert_eq!(contents(&root.join("a")).len(), 70);
        assert_eq!(contents(&root.join("b")).len(), 70);
    }
}

/// A conversation that changes files with tools and commands.
struct Changes {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    sandbox: WorkspaceSandbox,
    store: WorkspaceCheckpointStore,
}

const LARGE: usize = MAX_CHECKPOINT_FILE_BYTES as usize + 1000;

impl Changes {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        Self {
            sandbox: WorkspaceSandbox::new(workspace.path()).expect("sandbox"),
            store: WorkspaceCheckpointStore::from_lilia_home(home.path()),
            home,
            workspace,
        }
    }

    fn root(&self) -> &Path {
        self.workspace.path()
    }

    /// What somebody writes whom the conversation does not know.
    fn put(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, content).expect("write");
    }

    fn put_large(&self, path: &str, content: &str) {
        let mut content = content.as_bytes().to_vec();
        content.resize(LARGE + content.len(), 0);
        self.put(path, content);
    }

    fn tool(
        &self,
        turn: &str,
        name: &str,
        input: serde_json::Value,
        run: impl FnOnce(&WorkspaceSandbox),
    ) {
        let run = || (run(&self.sandbox), true);
        self.store
            .watch_tool(&self.sandbox, &owner("s", turn), (name, &input), run);
    }

    fn write(&self, turn: &str, path: &str, content: &str) {
        self.tool(
            turn,
            "workspace.write_file",
            json!({ "path": path }),
            |_| self.put(path, content),
        );
    }

    fn delete(&self, turn: &str, path: &str) {
        self.tool(
            turn,
            "workspace.delete_file",
            json!({ "path": path }),
            |sandbox| {
                sandbox.delete_file(path).expect("delete");
            },
        );
    }

    fn create_dir(&self, turn: &str, path: &str) {
        self.tool(
            turn,
            "workspace.create_dir",
            json!({ "path": path }),
            |sandbox| {
                sandbox.create_dir(path).expect("create dir");
            },
        );
    }

    fn rename(&self, turn: &str, from: &str, to: &str) {
        let input = json!({ "from": from, "to": to });
        self.tool(turn, "workspace.rename_path", input, |sandbox| {
            sandbox.rename_path(from, to).expect("rename");
        });
    }

    #[cfg(unix)]
    fn run(&self, turn: &str, script: &str) {
        self.store
            .watch_command(&self.sandbox, &owner("s", turn), || {
                let status = std::process::Command::new("sh")
                    .args(["-ec", script])
                    .current_dir(self.root())
                    .status()
                    .expect("run");
                assert!(status.success(), "{script}");
            });
    }

    /// Whatever happens, everything there was must still be in the workspace or in the store.
    fn undo(&self, turn: &str) -> Vec<String> {
        let before = self.files();
        let preview = self
            .store
            .preview_checkpoint_restore(&self.sandbox, "s", "s", turn)
            .expect("preview");
        assert_eq!(self.files(), before);
        let restored = self
            .store
            .restore_conversation_checkpoint(&self.sandbox, ("s", "s"), turn, &[], None)
            .expect("undo");
        assert_eq!(preview.not_undone, restored.not_undone);
        let mut left = self.files();
        left.append(&mut files_with_content(
            &self.store.undo_dir("s").expect("dir"),
        ));
        let left: BTreeSet<String> = left.into_values().collect();
        let lost: Vec<_> = before
            .iter()
            .filter(|(_, content)| !left.contains(*content))
            .collect();
        assert!(lost.is_empty(), "{lost:?}");
        restored.not_undone
    }

    fn take_back(&self) -> Vec<String> {
        self.store
            .undo_last_restore(&self.sandbox, "s", &self.last_undo(), None)
            .expect("take back")
            .not_undone
    }

    fn undos(&self) -> Vec<StoredUndo> {
        self.store.undos("s", Some(self.sandbox.root()))
    }

    /// Empty if there is none that can be taken back.
    fn last_undo(&self) -> String {
        self.undos().pop().map_or(String::new(), |undo| undo.id)
    }

    fn files(&self) -> BTreeMap<String, String> {
        files_with_content(self.root())
    }

    fn names(&self) -> Vec<String> {
        self.files().into_keys().collect()
    }

    /// Undoes everything, compares with `before`, and takes that back.
    fn assert_round_trip(&self, before: &BTreeMap<String, String>, context: &str) {
        let after = self.files();
        assert_eq!(self.undo("1"), Vec::<String>::new(), "{context}");
        assert_eq!(self.files(), *before, "{context}");
        // Once more changes nothing.
        assert_eq!(self.undo("1"), Vec::<String>::new(), "{context}");
        assert_eq!(self.files(), *before, "{context}");
        if after != *before {
            assert_eq!(self.take_back(), Vec::<String>::new(), "{context}");
            assert_eq!(self.files(), after, "{context}");
        }
    }
}

fn files_with_content(root: &Path) -> BTreeMap<String, String> {
    files_in(root)
        .unwrap_or_default()
        .into_iter()
        .map(|path| {
            let content = match fs::symlink_metadata(&path).expect("meta") {
                meta if meta.is_file() && meta.len() > MAX_CHECKPOINT_FILE_BYTES => {
                    let mut start = [0; 100];
                    let mut file = File::open(&path).expect("open");
                    file.read_exact(&mut start).expect("read");
                    format!("{} {}", meta.len(), sha256_hex(&start))
                }
                meta if meta.is_file() || meta.is_symlink() => {
                    fingerprint_at(&path).expect("content")
                }
                _ => "other".to_owned(),
            };
            (
                entries::shown(path.strip_prefix(root).expect("in root")),
                content,
            )
        })
        .collect()
}

#[test]
fn undoing_the_rename_of_a_folder_moves_everything_back() {
    let changes = Changes::new();
    for n in 0..300 {
        changes.put(&format!("a/sub/{n}"), format!("old {n}"));
    }
    changes.put_large("a/large", "old");
    let before = changes.files();
    changes.write("1", "a/sub/1", "edited before");
    changes.rename("1", "a", "b/c");
    changes.write("1", "b/c/sub/1", "edited after");
    changes.write("1", "b/c/sub/2", "edited after");
    changes.delete("1", "b/c/sub/3");
    changes.write("2", "b/c/sub/4", "edited in the next turn");
    changes.write("2", "b/c/new", "new");
    changes.put("b/c/users", "not of the conversation");
    changes.put("b/c/sub/5", "changed by the user");
    let mut expected = before;
    expected.insert("a/users".into(), sha256_hex(b"not of the conversation"));
    expected.insert("a/sub/5".into(), sha256_hex(b"changed by the user"));
    changes.assert_round_trip(&expected, "");
}

#[test]
fn a_rename_that_cannot_be_undone_leaves_both_places_alone() {
    let changes = Changes::new();
    changes.put("a/x", "old");
    changes.put("other", "old");
    changes.write("1", "other", "edited");
    changes.write("1", "a/x", "edited");
    changes.rename("1", "a", "b");
    changes.write("1", "b/x", "edited again");
    changes.write("1", "a/mine", "new");
    changes.put("a/users", "somebody else's");
    let mut expected = changes.files();
    assert_eq!(changes.undo("1"), ["b"]);
    expected.insert("other".into(), sha256_hex(b"old"));
    assert_eq!(changes.files(), expected);

    // The folder it came from is a file now.
    let changes = Changes::new();
    changes.put("a/x", "old");
    changes.rename("1", "a/x", "x");
    changes.write("1", "x", "edited");
    fs::remove_dir(changes.root().join("a")).expect("remove");
    changes.put("a", "somebody else's");
    let expected = changes.files();
    let restored = changes
        .store
        .restore_conversation_checkpoint(&changes.sandbox, ("s", "s"), "1", &[], None)
        .expect("undo");
    assert_eq!(restored.not_undone, ["x"]);
    assert_eq!(changes.files(), expected);
    assert!(changes.undos().is_empty());
}

#[test]
fn taking_an_undo_back_keeps_what_changed_since() {
    let changes = Changes::new();
    changes.put("a/x", "old");
    changes.put("edited", "old");
    changes.put("also edited", "old");
    changes.rename("1", "a", "b");
    changes.write("1", "b/x", "new");
    changes.write("1", "edited", "new");
    changes.write("1", "also edited", "new");
    changes.write("1", "created", "new");
    assert!(changes.undo("1").is_empty());
    changes.put("b/users", "somebody else's");
    changes.put("edited", "by the user");
    changes.put("created", "by the user");
    let mut expected = changes.files();
    expected.insert("also edited".into(), sha256_hex(b"new"));
    let undo = || changes.undos().pop();
    let before = undo().expect("an undo");
    // The folder counts once, what was edited in it as well.
    assert_eq!(before.files, 5);
    assert!(before.not_taken_back.is_empty());
    assert_eq!(changes.take_back(), ["a", "created", "edited"]);
    let after = undo().expect("the rest of it");
    assert_eq!(after.id, before.id);
    assert_eq!(after.not_taken_back, ["a", "created", "edited"]);
    assert_eq!(changes.files(), expected);

    // Once the places are free, the rest comes back as well.
    fs::remove_dir_all(changes.root().join("b")).expect("remove");
    for path in ["edited", "created"] {
        fs::remove_file(changes.root().join(path)).expect("remove");
    }
    assert!(changes.take_back().is_empty());
    assert_eq!(undo(), None);
    let new = sha256_hex(b"new");
    assert!(changes.files().values().all(|content| *content == new));
    assert_eq!(changes.names(), ["also edited", "b/x", "created", "edited"]);
}

#[test]
fn undos_are_taken_back_one_after_the_other_until_the_conversation_ends() {
    let changes = Changes::new();
    changes.write("1", "a", "new a");
    changes.write("2", "b", "new b");
    let after = changes.files();
    assert!(changes.undo("2").is_empty());
    // Changes nothing, so there is nothing more to take back.
    assert!(changes.undo("2").is_empty());
    assert!(changes.undo("1").is_empty());
    assert!(changes.names().is_empty());
    let undos = changes.undos();
    assert_eq!(undos.len(), 2);
    assert!(changes.take_back().is_empty());
    assert_eq!(changes.undos(), undos[..1]);
    assert_eq!(changes.names(), ["a"]);
    assert!(changes.take_back().is_empty());
    assert_eq!(changes.files(), after);
    let nothing =
        changes
            .store
            .undo_last_restore(&changes.sandbox, "s", &changes.last_undo(), None);
    assert!(nothing.is_err());

    assert!(changes.undo("1").is_empty());
    changes.store.discard_undos("s").expect("discard");
    let gone = changes
        .store
        .undo_last_restore(&changes.sandbox, "s", &changes.last_undo(), None);
    assert!(gone.is_err());
    assert!(!changes.store.undo_dir("s").expect("dir").exists());
}

#[test]
fn an_undo_that_is_repeated_keeps_what_the_first_one_put_away() {
    let changes = Changes::new();
    changes.put("a", "old");
    changes.put("d", "old folder");
    changes.write("1", "a", "new");
    changes.rename("1", "d", "e");
    changes.put("d", "by the user");
    let after = changes.files();
    assert_eq!(changes.undo("1"), ["e"]);
    fs::rename(changes.root().join("d"), changes.root().join("mine")).expect("move away");
    assert!(changes.undo("1").is_empty());
    assert!(changes.take_back().is_empty());
    fs::rename(changes.root().join("mine"), changes.root().join("d")).expect("move back");
    assert!(changes.take_back().is_empty());
    assert_eq!(changes.files(), after);
}

#[test]
fn what_is_undone_is_not_undone_again() {
    for is_complete in [true, false] {
        let changes = Changes::new();
        changes.put("q/x", "old x");
        changes.put("d", "old d");
        changes.put("a", "old a");
        changes.rename("1", "q/x", "z");
        changes.write("1", "q/x", "new x");
        changes.write("1", "a", "new a");
        changes.rename("1", "d", "e");
        if !is_complete {
            changes.put("d", "in the way");
        }
        let after = changes.files();
        assert_eq!(changes.undo("1").is_empty(), is_complete);
        // Once the undo is taken back, the turn can be undone again.
        assert!(changes.take_back().is_empty());
        assert_eq!(changes.files(), after);
        assert_eq!(changes.undo("1").is_empty(), is_complete);
        assert_eq!(changes.files()["q/x"], sha256_hex(b"old x"));
        // Neither the originals nor what has changed since belong to the turn.
        changes.put("a", "by the user");
        changes.put("z", "by the user");
        let undone = changes.files();
        assert_eq!(changes.undo("1").is_empty(), is_complete);
        assert_eq!(changes.files(), undone);

        // What a later turn does is undone all the same.
        changes.write("2", "a", "newer");
        changes.write("2", "z", "newer");
        changes.write("2", "q/x", "newer");
        assert_eq!(changes.undo("1").is_empty(), is_complete);
        assert_eq!(changes.files(), undone);
        assert!(changes.take_back().is_empty());
        assert!(changes.undo("2").is_empty());
        assert_eq!(changes.files(), undone);
        assert!(changes.take_back().is_empty());
    }
}

#[test]
fn a_turn_that_goes_on_after_its_undo_can_be_undone_again() {
    let changes = Changes::new();
    changes.put("a", "old a");
    changes.write("1", "a", "new a");
    assert!(changes.undo("1").is_empty());
    let before = changes.files();
    changes.write("1", "a", "newer a");
    changes.write("1", "b", "new b");
    let after = changes.files();
    assert!(changes.undo("1").is_empty());
    assert_eq!(changes.files(), before);
    assert!(changes.take_back().is_empty());
    assert_eq!(changes.files(), after);
    assert!(changes.undo("1").is_empty());
    assert_eq!(changes.files(), before);
}

/// One turn with everything an undo can have to do.
fn varied_changes() -> (Changes, BTreeMap<String, String>) {
    let changes = Changes::new();
    for path in ["edited", "a/x", "a/y", "one", "two", "gone", "p", "q"] {
        changes.put(path, format!("old {path}"));
    }
    changes.put_large("large", "old large");
    let before = changes.files();
    changes.write("1", "edited", "new");
    changes.rename("1", "a", "b");
    changes.write("1", "b/x", "new x");
    changes.write("1", "a", "a file now");
    changes.rename("1", "one", "between");
    changes.rename("1", "two", "one");
    changes.rename("1", "between", "two");
    // Going back, a folder that is empty then is in the way.
    changes.rename("1", "p", "p2");
    changes.rename("1", "q", "p/q");
    changes.delete("1", "large");
    changes.delete("1", "gone");
    changes.create_dir("1", "made");
    changes.write("1", "made/z", "new z");
    (changes, before)
}

/// Whether `action` came to the point where the program is killed.
fn is_killed(at: u32, action: impl FnOnce()) -> bool {
    faults::CRASH_IN.set(Some(at));
    let result = catch_unwind(AssertUnwindSafe(action));
    faults::CRASH_IN.set(None);
    result.is_err()
}

#[test]
fn an_undo_or_taking_it_back_can_be_killed_anywhere() {
    for is_other_volume in [false, true] {
        faults::IS_OTHER_VOLUME.set(is_other_volume);
        for is_taken_back in [false, true] {
            let mut points = 0..;
            for at in points.by_ref() {
                let context = format!("{is_other_volume} {is_taken_back} {at}");
                let (mut changes, before) = varied_changes();
                let after = changes.files();
                let is_killed = if is_taken_back {
                    assert!(changes.undo("1").is_empty(), "{context}");
                    is_killed(at, || drop(changes.take_back()))
                } else {
                    is_killed(at, || {
                        let store = &changes.store;
                        drop(store.restore_conversation_checkpoint(
                            &changes.sandbox,
                            ("s", "s"),
                            "1",
                            &[],
                            None,
                        ));
                    })
                };
                if !is_killed {
                    break;
                }
                changes.store = WorkspaceCheckpointStore::from_lilia_home(changes.home.path());
                if at % 2 == 0 {
                    let recovered = changes.store.recover();
                    assert!(
                        recovered.iter().all(|(_, left)| left.is_empty()),
                        "{context}"
                    );
                    let now = changes.files();
                    let is_whole = now == after || !is_taken_back && now == before;
                    assert!(is_whole, "{context}: {now:?}");
                }
                // Without a start in between, the next undo does the same first.
                let undone = changes
                    .store
                    .restore_conversation_checkpoint(&changes.sandbox, ("s", "s"), "1", &[], None)
                    .expect("undo");
                assert!(undone.not_undone.is_empty(), "{context}");
                assert_eq!(changes.files(), before, "{context}");
                assert!(changes.take_back().is_empty(), "{context}");
                assert_eq!(changes.files(), after, "{context}");
                assert_eq!(
                    files_with_content(&changes.store.undo_dir("s").unwrap()).len(),
                    0
                );
            }
            assert!(points.start > 10, "{points:?}");
        }
    }
    faults::IS_OTHER_VOLUME.set(false);
}

#[test]
fn an_undo_that_is_killed_twice_names_nothing_that_is_back() {
    for is_other_volume in [false, true] {
        faults::IS_OTHER_VOLUME.set(is_other_volume);
        let mut first = 0..;
        'undo: for undo_at in first.by_ref() {
            for back_at in 0.. {
                let context = format!("{is_other_volume} {undo_at} {back_at}");
                let changes = Changes::new();
                for path in ["edited", "a/x", "gone"] {
                    changes.put(path, format!("old {path}"));
                }
                changes.write("1", "edited", "new");
                changes.write("1", "a/x", "new x");
                changes.rename("1", "a", "b");
                changes.write("1", "a", "a file now");
                changes.delete("1", "gone");
                let after = changes.files();
                let store = &changes.store;
                if !is_killed(undo_at, || {
                    drop(store.restore_conversation_checkpoint(
                        &changes.sandbox,
                        ("s", "s"),
                        "1",
                        &[],
                        None,
                    ));
                }) {
                    break 'undo;
                }
                let store = WorkspaceCheckpointStore::from_lilia_home(changes.home.path());
                let is_killed_again = is_killed(back_at, || drop(store.recover()));
                let store = WorkspaceCheckpointStore::from_lilia_home(changes.home.path());
                let left = store.recover();
                assert!(
                    left.iter().all(|(_, names)| names.is_empty()),
                    "{context}: {left:?}"
                );
                if is_killed_again {
                    assert_eq!(changes.files(), after, "{context}");
                } else {
                    break;
                }
            }
        }
        assert!(first.start > 10, "{first:?}");
    }
    faults::IS_OTHER_VOLUME.set(false);
}

#[test]
fn only_words_for_the_user_tell_why_files_are_not_restored() {
    let words = |err: HarnessError| reason_in_words(&err);
    assert!(words(std::io::Error::from(ErrorKind::StorageFull).into()).is_some());
    assert_eq!(words(std::io::Error::other("os error").into()), None);
    assert_eq!(words(HarnessError::Runtime("lock".into())), None);
    let known = HarnessError::Restore("还原记录已有变化".into());
    assert_eq!(words(known), Some("还原记录已有变化".into()));
}

#[test]
fn an_undo_on_a_full_disk_loses_nothing() {
    for free in (0..).step_by(40) {
        let (changes, before) = varied_changes();
        let after = changes.files();
        faults::FREE_SPACE.set(Some(free));
        let result = changes.store.restore_conversation_checkpoint(
            &changes.sandbox,
            ("s", "s"),
            "1",
            &[],
            None,
        );
        faults::FREE_SPACE.set(None);
        let is_complete = result
            .as_ref()
            .is_ok_and(|result| result.not_undone.is_empty());
        if result.is_err() || is_complete {
            assert!(is_complete || changes.files() != before, "{free}");
            // What was reported is still true after a start.
            let left = changes.store.recover();
            assert!(left.iter().all(|(_, names)| names.is_empty()), "{free}");
            let expected = if is_complete { &before } else { &after };
            assert_eq!(changes.files(), *expected, "{free}");
        }
        if result.is_ok_and(|result| result.not_undone.is_empty()) {
            assert!(free > 400);
            assert_eq!(changes.undos().len(), 1, "{free}");
            assert!(changes.undo("1").is_empty());
            assert_eq!(changes.files(), before);
            assert!(changes.take_back().is_empty());
            assert_eq!(changes.files(), after);
            break;
        }
        let undone = changes.files();
        if undone != after {
            assert!(changes.take_back().is_empty(), "{free}");
        }
        assert_eq!(changes.files(), after, "{free}");
    }
}

#[test]
fn what_a_damaged_log_does_not_tell_is_named_and_kept() {
    let changes = Changes::new();
    changes.put("a", "old");
    changes.write("1", "earlier", "new");
    changes.write("2", "a", "newer than b");
    changes.write("2", "b", "new");
    changes.write("3", "c", "new");
    assert!(changes.undo("3").is_empty());
    let after = changes.files();
    assert!(changes.undo("2").is_empty());
    let undo = changes.store.undo_dir("s").expect("dir").join("2");
    let log = undo.join("steps.jsonl");
    let text = fs::read_to_string(&log).expect("log");
    let damaged: Vec<String> = text
        .lines()
        .map(
            |line| match line.contains("Stashed") && line.contains("\"a\"") {
                true => line.replacen('{', "", 1),
                false => line.to_owned(),
            },
        )
        .collect();
    fs::write(&log, damaged.join("\n") + "\n").expect("damage");

    let named = changes.take_back();
    let kept: BTreeSet<String> = named
        .iter()
        .filter_map(|path| fingerprint_at(Path::new(path)))
        .collect();
    assert!(kept.contains(&sha256_hex(b"newer than b")), "{named:?}");
    let mut expected = after;
    expected.remove("a");
    assert_eq!(changes.files(), expected);
    // It is not in the way of the undo before.
    assert!(changes.take_back().is_empty());
    assert!(changes.names().contains(&"c".to_owned()));
}

#[test]
fn undos_with_a_damaged_log_are_told_once() {
    let changes = Changes::new();
    for content in ["first", "second", "third"] {
        changes.write("1", "a", content);
        assert!(changes.undo("1").is_empty());
        let undo = changes.store.undo_dir("s").expect("dir").join("1");
        fs::write(undo.join("steps.jsonl"), "damaged\n").expect("damage");
        let named = changes
            .store
            .restore_conversation_checkpoint(&changes.sandbox, ("s", "s"), "1", &[], None)
            .expect("undo")
            .not_undone;
        assert_eq!(named.len(), 1, "{named:?}");
        let kept = files_with_content(Path::new(&named[0]));
        let content = sha256_hex(content.as_bytes());
        assert!(kept.values().any(|now| *now == content));
        assert!(changes.undo("1").is_empty());
    }
}

#[test]
fn a_second_undo_that_cannot_do_anything_leaves_the_first_one_alone() {
    let changes = Changes::new();
    changes.put("a", "old");
    changes.write("1", "a", "new");
    changes.write("2", "b", "new");
    let after = changes.files();
    assert!(changes.undo("2").is_empty());
    let undos = changes.store.undo_dir("s").expect("dir");
    fs::write(undos.join("2"), "in the way").expect("block");
    let refused =
        changes
            .store
            .restore_conversation_checkpoint(&changes.sandbox, ("s", "s"), "1", &[], None);
    assert!(refused.is_err());
    fs::remove_file(undos.join("2")).expect("unblock");
    assert!(changes.take_back().is_empty());
    assert_eq!(changes.files(), after);
}

#[test]
fn only_the_undo_that_was_asked_for_is_taken_back() {
    let make = || {
        let changes = Changes::new();
        for path in ["a", "c", "d"] {
            changes.write("1", path, "new");
        }
        changes.write("2", "b", "new");
        changes
    };
    let take_back = |changes: &Changes, id: &str| {
        changes
            .store
            .undo_last_restore(&changes.sandbox, "s", id, None)
    };
    let changes = make();
    let after = changes.files();
    assert!(changes.undo("2").is_empty());
    let second = changes.last_undo();
    assert!(changes.undo("1").is_empty());
    let undone = changes.files();
    assert!(take_back(&changes, &second).is_err());
    assert_eq!(changes.files(), undone);

    // The last one was interrupted: the row of the one before is the only one.
    let is_unfinished = |changes: &Changes| changes.undos().len() == 1;
    for is_blocked in [false, true] {
        let changes = make();
        assert!(changes.undo("2").is_empty());
        let second = changes.last_undo();
        assert!(is_killed(3, || drop(changes.undo("1"))));
        assert!(is_unfinished(&changes));
        assert_ne!(changes.files(), after);
        // Killing it left the lock of the store unusable.
        let store = WorkspaceCheckpointStore::from_lilia_home(changes.home.path());
        let changes = Changes { store, ..changes };
        if is_blocked {
            // Somebody has put something where the interrupted one took a file away.
            let gone = after
                .keys()
                .find(|path| !changes.files().contains_key(*path));
            let gone = gone.expect("a file that was taken away").clone();
            changes.put(&gone, "by the user");
            assert!(take_back(&changes, &second).is_err());
            assert_eq!(changes.files().get("b"), None);
            continue;
        }
        assert!(
            take_back(&changes, &second)
                .expect("take back")
                .not_undone
                .is_empty()
        );
        assert_eq!(changes.files(), after);
    }
}

#[test]
fn an_undo_of_an_older_version_has_the_time_of_its_log() {
    let changes = Changes::new();
    changes.write("1", "a", "new");
    assert!(changes.undo("1").is_empty());
    let log = changes
        .store
        .undo_dir("s")
        .expect("dir")
        .join("1/steps.jsonl");
    let text = fs::read_to_string(&log).expect("log");
    let (header, steps) = text.split_once('\n').expect("a header");
    let mut header: serde_json::Value = serde_json::from_str(header).expect("json");
    let undo = header["Undo"].as_object_mut().expect("a header");
    assert!(undo.remove("at_unix_ms").is_some());
    fs::write(&log, format!("{header}\n{steps}")).expect("write");
    let at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
    let file = fs::File::options().write(true).open(&log).expect("open");
    file.set_modified(at).expect("time");
    assert_eq!(changes.undos()[0].at_unix_ms, 1_700_000_000_000);

    // Taking back a part of it writes to the log.
    let now = SystemTime::now() + Duration::from_secs(60);
    file.set_modified(now).expect("time");
    let begun = changes.undos()[0].at_unix_ms;
    assert!(begun < unix_ms(now) - 1_000);
    file.set_modified(now + Duration::from_secs(60))
        .expect("time");
    assert_eq!(changes.undos()[0].at_unix_ms, begun);
}

#[test]
fn an_undo_may_have_to_wait_for_a_newer_one_in_another_folder() {
    let mut changes = Changes::new();
    let undo = |changes: &Changes, dir: &str, turn: &str| {
        fs::create_dir(changes.root().join(dir)).expect("dir");
        let sandbox = WorkspaceSandbox::new(changes.root().join(dir)).expect("sandbox");
        let store = &changes.store;
        write_as(store, &sandbox, ("s", turn), "new", turn);
        let undo = || store.restore_conversation_checkpoint(&sandbox, ("s", "s"), turn, &[], None);
        if turn == "1" {
            undo().expect("undo");
        } else {
            assert!(is_killed(2, || drop(undo())));
        }
        sandbox
    };
    let here = undo(&changes, "here", "1");
    let elsewhere = undo(&changes, "elsewhere", "2");
    let elsewhere = Some(elsewhere.root().to_path_buf());
    // Killing it left the lock of the store unusable.
    changes.store = WorkspaceCheckpointStore::from_lilia_home(changes.home.path());
    changes.sandbox = here;
    let undos = changes.undos();
    assert_eq!(undos.len(), 1);
    assert_eq!(undos[0].other_folder, None);
    assert_eq!(undos[0].newer_in_other_folder, elsewhere);
}

#[test]
fn a_preview_tells_where_a_moved_file_is_and_what_is_in_its_old_place() {
    let changes = Changes::new();
    changes.put("plan", "old");
    changes.rename("1", "plan", "roadmap");
    changes.write("2", "roadmap", "edited");
    changes.write("2", "plan", "another one");
    let preview = changes
        .store
        .preview_checkpoint_restore(&changes.sandbox, "s", "s", "1")
        .expect("preview");
    let from = String::from("roadmap");
    let is_edited = true;
    let kinds: Vec<_> = preview
        .changes
        .into_iter()
        .map(|change| (change.path, change.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("plan".into(), RestoreChangeKind::Remove),
            (
                "plan".into(),
                RestoreChangeKind::MoveBack { from, is_edited }
            )
        ]
    );
}

#[test]
fn an_undo_follows_a_moved_project_folder_but_not_the_conversation() {
    let mut changes = Changes::new();
    fs::create_dir(changes.root().join("project")).expect("dir");
    let open = |changes: &Changes, dir: &str| {
        WorkspaceSandbox::new(changes.root().join(dir)).expect("sandbox")
    };
    changes.sandbox = open(&changes, "project");
    for turn in ["1", "2"] {
        write_as(&changes.store, &changes.sandbox, ("s", turn), turn, "new");
    }
    let undo = |changes: &Changes, turn: &str| {
        changes
            .store
            .restore_conversation_checkpoint(&changes.sandbox, ("s", "s"), turn, &[], None)
    };
    let take_back = |changes: &Changes| {
        changes
            .store
            .undo_last_restore(&changes.sandbox, "s", &changes.last_undo(), None)
    };
    assert!(undo(&changes, "2").is_ok());

    // Another project has files of the same names.
    changes.put("other/1", "of the other project");
    let theirs = files_with_content(&changes.root().join("other"));
    let other_folder = |changes: &Changes| changes.undos()[0].other_folder.clone();
    assert_eq!(other_folder(&changes), None);
    changes.sandbox = open(&changes, "other");
    assert_eq!(
        other_folder(&changes),
        Some(changes.root().join("project")),
        "it cannot be taken back here"
    );
    assert!(undo(&changes, "1").is_err());
    assert!(
        changes
            .store
            .preview_checkpoint_restore(&changes.sandbox, "s", "s", "1")
            .is_err()
    );
    assert!(take_back(&changes).is_err());
    assert_eq!(files_with_content(&changes.root().join("other")), theirs);

    fs::rename(changes.root().join("project"), changes.root().join("moved")).expect("move");
    changes.sandbox = open(&changes, "moved");
    assert_eq!(other_folder(&changes), None);
    assert!(undo(&changes, "1").expect("undo").not_undone.is_empty());
    assert!(
        take_back(&changes)
            .expect("take back")
            .not_undone
            .is_empty()
    );
    assert!(
        take_back(&changes)
            .expect("take back")
            .not_undone
            .is_empty()
    );
    assert!(changes.root().join("moved/1").exists());
    assert!(changes.root().join("moved/2").exists());
}

#[test]
fn an_unfinished_undo_does_not_touch_another_project() {
    for is_renamed in [false, true] {
        let mut changes = Changes::new();
        let open = |changes: &Changes, dir: &str| {
            WorkspaceSandbox::new(changes.root().join(dir)).expect("sandbox")
        };
        for project in ["project", "other"] {
            changes.put(&format!("{project}/LICENSE"), format!("of {project}"));
            changes.put(&format!("{project}/d/file"), format!("in {project}"));
        }
        changes.sandbox = open(&changes, "project");
        changes.rename("1", "d", "e");
        write_as(
            &changes.store,
            &changes.sandbox,
            ("s", "1"),
            "LICENSE",
            "new",
        );
        let after = files_with_content(&changes.root().join("project"));
        let theirs = files_with_content(&changes.root().join("other"));
        let undo = |changes: &Changes| {
            changes.store.restore_conversation_checkpoint(
                &changes.sandbox,
                ("s", "s"),
                "1",
                &[],
                None,
            )
        };
        // The log takes the header, the move and the two steps for the file.
        assert!(is_killed(5, || drop(undo(&changes))));
        changes.store = WorkspaceCheckpointStore::from_lilia_home(changes.home.path());
        assert_ne!(
            files_with_content(&changes.root().join("project")),
            after,
            "it is unfinished"
        );

        fs::rename(changes.root().join("project"), changes.root().join("away")).expect("move");
        changes.sandbox = open(&changes, if is_renamed { "away" } else { "other" });
        if is_renamed {
            assert!(undo(&changes).expect("undo").not_undone.is_empty());
            assert_eq!(changes.take_back(), Vec::<String>::new());
            assert_eq!(files_with_content(&changes.root().join("away")), after);
            continue;
        }
        let take_back = |changes: &Changes| {
            changes
                .store
                .undo_last_restore(&changes.sandbox, "s", &changes.last_undo(), None)
        };
        let place = "请把它放回原来的位置";
        assert!(undo(&changes).unwrap_err().to_string().contains(place));
        assert!(take_back(&changes).unwrap_err().to_string().contains(place));
        assert_eq!(files_with_content(&changes.root().join("other")), theirs);

        // The folder is there again.
        fs::rename(changes.root().join("away"), changes.root().join("project")).expect("move");
        changes.store.recover();
        assert_eq!(files_with_content(&changes.root().join("project")), after);
    }
}

#[test]
fn a_copy_that_may_be_cut_off_is_named_and_not_restored() {
    for is_replaced in [false, true] {
        let mut changes = Changes::new();
        changes.write("1", "earlier", "new");
        changes.write("2", "a", "of the turn");
        faults::IS_OTHER_VOLUME.set(true);
        assert!(changes.undo("2").is_empty());
        changes.write("3", "b", "of the turn");
        // Killed while the copy is written; then somebody tidies up.
        assert!(is_killed(3, || {
            drop(changes.store.restore_conversation_checkpoint(
                &changes.sandbox,
                ("s", "s"),
                "3",
                &[],
                None,
            ));
        }));
        faults::IS_OTHER_VOLUME.set(false);
        changes.store = WorkspaceCheckpointStore::from_lilia_home(changes.home.path());
        let undos = changes.store.undo_dir("s").expect("dir");
        fs::write(undos.join("2/items/0.part"), "of the").expect("cut off");
        for path in files_in(changes.root()).expect("files") {
            let name = path.file_name().expect("name").to_string_lossy();
            if name.starts_with(".lilia-undo-") {
                fs::remove_file(&path).expect("tidy up");
            }
        }
        if is_replaced {
            changes.put("b", "by the user");
        }
        let before = changes.files();
        assert!(
            !before
                .values()
                .any(|now| *now == sha256_hex(b"of the turn"))
        );

        let left = changes.store.recover();
        let names: Vec<&String> = left.iter().flat_map(|(_, names)| names).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].starts_with('b'), "{names:?}");
        assert_eq!(changes.files(), before);
        let kept = files_with_content(&undos);
        assert!(kept.values().any(|now| *now == sha256_hex(b"of the")));
        // It is told once and is not in the way of the undo before.
        assert!(changes.store.recover().is_empty());
        assert!(changes.take_back().is_empty());
        assert_eq!(changes.files()["a"], sha256_hex(b"of the turn"));
    }
}

#[test]
fn a_mark_of_a_complete_undo_does_not_hide_an_unfinished_take_back() {
    let (mut changes, before) = varied_changes();
    let after = changes.files();
    assert!(changes.undo("1").is_empty());
    assert!(is_killed(6, || drop(changes.take_back())));
    changes.store = WorkspaceCheckpointStore::from_lilia_home(changes.home.path());
    let now = changes.files();
    assert!(now != before && now != after, "it is unfinished");
    // An older version does not remove it.
    let undo = changes.store.undo_dir("s").expect("dir").join("1");
    fs::write(undo.join("complete"), "").expect("mark");
    assert_eq!(changes.store.recover().len(), 1);
    assert_eq!(changes.files(), after);
}

#[test]
fn a_large_file_that_a_tool_removes_comes_back() {
    let changes = Changes::new();
    changes.put_large("large", "old");
    changes.put_large("replaced", "old replaced");
    let before = changes.files();
    changes.delete("1", "large");
    changes.rename("1", "replaced", "large");
    changes.assert_round_trip(&before, "");
    changes.assert_round_trip(&before, "again");

    // Nothing is left of a tool that failed.
    let kept = changes
        .store
        .capture_removed_file(&changes.sandbox, ("s", "2"), "large");
    assert!(kept.is_some());
    drop(kept);
    let left = files_with_content(&changes.store.turn_dir("s", "2").expect("dir"));
    assert!(left.is_empty());
}

#[test]
fn a_large_file_that_was_changed_without_a_copy_is_named() {
    let changes = Changes::new();
    for name in ["changed", "same", "gone"] {
        changes.put_large(name, name);
    }
    changes.write("1", "small", "new");
    let names = ["changed", "same", "gone"];
    for name in names {
        let input = json!({ "path": name });
        changes.tool("1", "workspace.write_file", input, |_| match name {
            "changed" => changes.put_large(name, "other content"),
            "gone" => fs::remove_file(changes.root().join(name)).expect("remove"),
            _ => {}
        });
    }
    let mut expected = changes.files();
    expected.remove("small");
    assert_eq!(changes.undo("1"), ["changed", "gone"]);
    assert_eq!(changes.files(), expected);
}

#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_text_are_kept_exactly_or_told() {
    use std::os::unix::ffi::OsStrExt;
    let bad = |dir: &str, byte: u8| Path::new(dir).join(std::ffi::OsStr::from_bytes(&[b'n', byte]));
    let seeded = || {
        let changes = Changes::new();
        changes.put("d/a", "old a");
        for byte in [0xfe, 0xff] {
            fs::write(changes.root().join(bad("d", byte)), [byte]).expect("write");
        }
        changes
    };
    let changes = seeded();
    let before = changes.files();
    changes.run("1", "mv d e; echo new > e/a");
    changes.assert_round_trip(&before, "");

    let changes = seeded();
    let refused = Path::new("\\file");
    fs::write(changes.root().join(refused), "old file").expect("write");
    changes.run(
        "1",
        "rm -r d; rm '\\file'; mkdir e; echo new > new; printf x > \"$(printf 'e/\\377')\"",
    );
    assert_eq!(
        changes.undo("1"),
        ["./\\file", "d/n\\xfe", "d/n\\xff", "e/\\xff"]
    );
    assert_eq!(changes.names(), ["d/a", "e/\\xff"]);
}

#[test]
fn what_is_left_of_a_killed_checkpoint_is_removed_later() {
    let changes = Changes::new();
    changes.put_large("large", "old");
    let day = Duration::from_secs(24 * 60 * 60);
    File::options()
        .write(true)
        .open(changes.root().join("large"))
        .and_then(|file| file.set_modified(std::time::SystemTime::now() - day))
        .expect("set time");
    let staged = changes
        .store
        .capture_removed_file(&changes.sandbox, ("s", "1"), "large")
        .expect("capture");
    let blobs = changes.store.turn_dir("s", "1").expect("dir").join("blobs");
    let left = || fs::read_dir(&blobs).expect("list").count();
    let remove = |age| WorkspaceCheckpointStore::remove_stale_files(changes.store.root_dir(), age);
    remove(STALE_TMP_AGE);
    assert_eq!(left(), 1, "it is in use, however old the file is");
    // The program is killed.
    std::mem::forget(staged);
    remove(Duration::ZERO);
    assert_eq!(left(), 0);
    // Older versions did not write the time into the names.
    for name in [
        "1-1",
        "4ab2a5e0-8c1f-4a59-9d8e-0f6a1c9b2d3e",
        "12345678-8c1f-4a59-9d8e-0f6a1c9b2d3e",
    ] {
        fs::write(blobs.join(format!(".tmp-ckpt-{name}")), "half").expect("write");
    }
    remove(STALE_TMP_AGE);
    assert_eq!(left(), 3);
    remove(Duration::ZERO);
    assert_eq!(left(), 0);
    assert!(changes.root().join("large").exists());
}

#[test]
fn renamed_files_come_back_over_what_took_their_names() {
    let changes = Changes::new();
    for path in ["old.rs", "replaced", "one", "two"] {
        changes.put(path, path);
    }
    changes.put_large("large", "large");
    let before = changes.files();
    changes.rename("1", "old.rs", "old.bak");
    changes.write("1", "old.rs", "written anew");
    changes.rename("1", "large", "replaced");
    changes.rename("1", "one", "between");
    changes.rename("1", "two", "one");
    changes.rename("1", "between", "two");
    changes.assert_round_trip(&before, "");
}

#[test]
fn undo_removes_only_folders_without_files_of_others() {
    let changes = Changes::new();
    changes.create_dir("1", "made/inner");
    changes.create_dir("1", "made");
    changes.write("1", "made/inner/x", "new");
    assert!(changes.undo("1").is_empty());
    assert!(!changes.root().join("made/inner").exists());

    changes.create_dir("2", "other");
    changes.write("2", "other/x", "new");
    changes.put("other/users", "somebody else's");
    assert_eq!(changes.undo("2"), ["other"]);
    assert_eq!(changes.names(), ["other/users"]);
}

#[test]
fn checkpoints_from_before_moves_were_recorded_lose_nothing() {
    for version in [1, 2] {
        let changes = Changes::new();
        for n in 0..300 {
            changes.put(&format!("a/{n}"), format!("old {n}"));
        }
        changes.put_large("large", "old large");
        let old: BTreeSet<String> = changes.files().into_values().collect();
        let mut staged =
            WorkspaceCheckpointStore::capture_pre_mutation_recursive(&changes.sandbox, "a")
                .expect("capture");
        for (path, is_dir) in [("b", true), ("moved", false)] {
            staged.push(
                WorkspaceCheckpointStore::capture_pre_mutation(&changes.sandbox, path, is_dir)
                    .expect("capture"),
            );
        }
        changes.sandbox.rename_path("a", "b").expect("rename");
        changes
            .sandbox
            .rename_path("large", "moved")
            .expect("rename");
        changes
            .store
            .record_all(
                &changes.sandbox,
                ("s", ("s", "1")),
                1,
                |manifest, turn_dir| {
                    manifest.version = version;
                    manifest.record_truncated(&["large".to_owned()]);
                    for file in staged {
                        manifest.record(turn_dir, file, false)?;
                    }
                    Ok(true)
                },
            )
            .expect("record");
        let after = changes.files();

        assert_eq!(changes.undo("1"), ["b", "moved"]);
        assert_eq!(changes.files().len(), 301);
        let left: BTreeSet<String> = changes.files().into_values().collect();
        assert_eq!(left, old);
        assert!(changes.take_back().is_empty());
        assert_eq!(changes.files(), after);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn what_goes_to_another_volume_is_copied_whole_or_stays() {
    use std::os::unix::fs::MetadataExt;
    let here = tempfile::tempdir().expect("temp dir");
    let Ok(there) = tempfile::tempdir_in("/dev/shm") else {
        return;
    };
    let device = |dir: &Path| fs::metadata(dir).expect("meta").dev();
    if device(here.path()) == device(there.path()) {
        return;
    }
    let dir = here.path().join("dir");
    fs::create_dir_all(dir.join("empty")).expect("dir");
    fs::write(dir.join("file"), "content").expect("write");
    std::os::unix::fs::symlink("nowhere", dir.join("link")).expect("link");
    let before = files_with_content(&dir);
    let moved = there.path().join("moved");
    let transfer = |from: &Path, to: &Path| Transfer {
        src: from.to_path_buf(),
        dst: to.to_path_buf(),
        aside: from.with_extension("aside"),
        partial: to.with_extension("part"),
    };
    transfer(&dir, &moved).run().expect("move");
    assert_eq!(fs::read_dir(here.path()).expect("list").count(), 0);
    assert_eq!(files_with_content(&moved), before);
    assert!(moved.join("empty").is_dir());

    // This one cannot be copied.
    let _socket = std::os::unix::net::UnixListener::bind(moved.join("socket")).expect("socket");
    let before = files_with_content(&moved);
    transfer(&moved, &dir).run().expect_err("move");
    assert_eq!(files_with_content(&moved), before);
    assert_eq!(fs::read_dir(here.path()).expect("list").count(), 0);
    assert_eq!(fs::read_dir(there.path()).expect("list").count(), 1);
}

/// Every content is old unless it is written by the script.
#[cfg(unix)]
#[test]
fn whatever_a_command_moves_or_replaces_comes_back() {
    let large = format!("head -c {LARGE} /dev/zero");
    for script in [
        "mkdir shared; mv config shared/config; ln -s shared/config config",
        "mkdir shared; mv dir shared/dir; ln -s shared/dir dir",
        "mv config x; mkdir config; mv x config/old",
        &format!("mv log log.1; {large} > log; echo more >> log"),
        "mv log log.1; echo short > log",
        "touch x; mv log x",
        "mv log x; mkdir log; mv x log/old",
        "mkdir t; mv many t/; mv t many",
        "mv many/large x; mv many/other y; rm -r many; echo new > many",
        "mv many/large x; mv many/other y; rm -r many; ln -s other many",
        "mv log config",
        "ln -sf config x",
        "rm -r dir; ln -s other dir; echo new > dir/new",
        "echo edited > config; rm config; ln -s other/b config",
        "mv log t; mv log2 log; mv t log2",
        "mv many moved; echo new > moved/1; mkdir many; echo new > many/1",
        "mkdir new; mv dir/a new/; mv log new/; mv many new/",
        "rm link; ln -s other link",
        "rm many/3; mv many moved; rm moved/4",
        "mv many dir/; mv log many",
        "mv many/other x; mv many moved",
        "mv many/other many/1; mv many moved",
        "mv many/other x; mv many t; mkdir many; mv t many/x; mv x many/other",
        "mv log Link; mv Link link",
        "mv link link2; rm dangling",
        &format!("{large} > archive; mkdir out; cp config out/a; echo b > out/b; rm archive"),
        "rm pipe; echo new > x; echo new > dir/x",
        "rm pipe dangling link; mkdir -p out/deep; echo new > out/deep/x",
    ] {
        let changes = Changes::new();
        changes.put("config", "old config");
        changes.put("dir/a", "old a");
        changes.put("other/b", "old b");
        changes.put_large("log", "old log");
        changes.put_large("log2", "old second log");
        changes.put_large("many/large", "old");
        changes.put_large("many/other", "other old");
        for n in 0..20 {
            changes.put(&format!("many/{n}"), format!("old {n}"));
        }
        for (target, link) in [("config", "link"), ("nowhere", "dangling")] {
            std::os::unix::fs::symlink(target, changes.root().join(link)).expect("link");
        }
        let status = std::process::Command::new("mkfifo")
            .arg(changes.root().join("pipe"))
            .status();
        assert!(status.expect("mkfifo").success());
        let mut before = changes.files();
        changes.run("1", script);
        if !changes.root().join("pipe").exists() {
            before.remove("pipe");
        }
        changes.assert_round_trip(&before, script);
    }
}

#[cfg(unix)]
#[test]
fn what_a_turn_did_in_several_commands_is_undone_as_a_whole() {
    let large = format!("head -c {LARGE} /dev/zero");
    for scripts in [
        &["touch x", "mv log x"][..],
        &["true", "mv log log.1", "echo short > log"],
        &[
            "true",
            "mv log log.1",
            &format!("{large} > log; echo more >> log"),
        ],
        &[&format!("{large} > big"), "mv big big2", "cp config new"],
        &[
            &format!("{large} > archive; echo x >> archive"),
            "mkdir out; echo a > out/a; echo b > out/b",
            "rm archive",
        ],
        &["mv log t", "mv log2 log", "mv t log2", "rm config"],
    ] {
        for is_one_turn in [true, false] {
            let changes = Changes::new();
            changes.put("config", "old config");
            changes.put_large("log", "old log");
            changes.put_large("log2", "old second log");
            let before = changes.files();
            for (n, script) in scripts.iter().enumerate() {
                let turn = if is_one_turn { 1 } else { n + 1 };
                changes.run(&turn.to_string(), script);
            }
            changes.assert_round_trip(&before, &format!("{scripts:?}, {is_one_turn}"));
        }
    }
}

#[cfg(unix)]
#[test]
fn undo_keeps_a_copy_of_a_file_whose_content_is_gone() {
    for scripts in [
        &["cp log dir/copy; rm log"][..],
        &["cp log dir/copy", "rm log"],
        &["cp log dir/copy", "cp log2 log"],
        &["cp log dir/copy", "mv config log"],
        &["cp log dir/copy", "cp log2 log", "mv dir moved"],
    ] {
        let changes = Changes::new();
        changes.put("config", "old config");
        changes.put("dir/a", "old a");
        changes.put_large("log", "old log");
        changes.put_large("log2", "old second log");
        let before = changes.files();
        for script in scripts {
            changes.run("1", script);
        }
        assert_eq!(changes.undo("1"), ["dir/copy", "log"], "{scripts:?}");
        assert_eq!(changes.files()["dir/copy"], before["log"], "{scripts:?}");
    }
}

#[cfg(unix)]
#[test]
fn files_that_come_from_where_snapshots_do_not_look_stay() {
    let changes = Changes::new();
    for dir in ["target", "node_modules", ".lilia", "agent-debug-runs"] {
        changes.put(&format!("{dir}/old"), format!("old {dir}"));
    }
    std::thread::sleep(Duration::from_millis(20));
    changes.run(
        "1",
        "echo new > new; for dir in target node_modules .lilia agent-debug-runs; do
            mv $dir/old from-$dir; done; echo new > target/new",
    );
    changes.run("1", "mv target/new also-new");
    let old = [
        "from-.lilia",
        "from-agent-debug-runs",
        "from-node_modules",
        "from-target",
    ];
    assert_eq!(changes.undo("1"), old);
    assert_eq!(changes.names(), old);
    assert!(changes.take_back().is_empty());
    assert_eq!(changes.names().len(), 6);
}

#[cfg(unix)]
#[test]
fn a_folder_made_by_the_turn_keeps_what_was_moved_into_it() {
    let changes = Changes::new();
    changes.put("a", "old a");
    changes.put_large("large", "old large");
    let before = changes.files();
    changes.create_dir("1", "made");
    changes.run("1", "mv a large made/");
    changes.assert_round_trip(&before, "by a command");

    let user = |from: &str, to: &str| {
        fs::rename(changes.root().join(from), changes.root().join(to)).expect("move");
    };
    user("made/a", "a");
    user("made/large", "large");
    changes.create_dir("2", "made2");
    user("a", "made2/a");
    assert_eq!(changes.undo("2"), ["made2"]);
    assert!(changes.root().join("made2/a").is_file());
}

#[cfg(unix)]
#[test]
fn undo_and_taking_it_back_do_not_follow_links() {
    let elsewhere = tempfile::tempdir().expect("temp dir");
    fs::write(elsewhere.path().join("x"), "theirs").expect("write");
    let changes = Changes::new();
    changes.put("dir/x", "old");
    changes.write("1", "dir/x", "new");
    changes.write("1", "dir/y", "new");
    changes.write("1", "other", "new");
    let to_elsewhere = || {
        fs::rename(changes.root().join("dir"), changes.root().join("dir2")).expect("move");
        std::os::unix::fs::symlink(elsewhere.path(), changes.root().join("dir")).expect("link");
    };
    to_elsewhere();
    let theirs = files_with_content(elsewhere.path());
    assert_eq!(changes.undo("1"), ["dir/x"]);
    assert_eq!(changes.names(), ["dir", "dir2/x", "dir2/y"]);
    assert_eq!(files_with_content(elsewhere.path()), theirs);

    fs::remove_file(changes.root().join("dir")).expect("remove");
    fs::rename(changes.root().join("dir2"), changes.root().join("dir")).expect("move");
    assert!(changes.undo("1").is_empty());
    to_elsewhere();
    assert!(!changes.take_back().is_empty());
    assert_eq!(files_with_content(elsewhere.path()), theirs);
}

#[test]
fn any_sequence_of_changes_is_undone_and_taken_back() {
    let mut state = 7u64;
    let mut random = |bound: usize| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as usize % bound
    };
    let names = [
        "a", "b", "c", "a/a", "a/b", "b/a", "b/c", "c/b", "a/b/c", "b/a/b",
    ];
    for round in 0..200 {
        let changes = Changes::new();
        for path in ["a/a/1", "a/b/1", "b/2", "c"] {
            if random(4) > 0 {
                changes.put(path, format!("old {path}"));
            }
        }
        let before = changes.files();
        let mut log = Vec::new();
        for step in 0..8 {
            let turn = (1 + step / 4).to_string();
            let path = names[random(names.len())];
            let to = names[random(names.len())];
            let existing = changes.root().join(path);
            let place = changes.root().join(to);
            let is_below_file = |path: &str| {
                Path::new(path)
                    .ancestors()
                    .skip(1)
                    .any(|dir| changes.root().join(dir).is_file())
            };
            let is_free = !place.exists() || existing.is_file() && place.is_file();
            match random(5) {
                0 | 1
                    if existing.exists() && !overlap(path, to) && !is_below_file(to) && is_free =>
                {
                    log.push(format!("{turn}: rename {path} {to}"));
                    changes.rename(&turn, path, to);
                }
                2 if existing.is_file() => {
                    log.push(format!("{turn}: delete {path}"));
                    changes.delete(&turn, path);
                }
                3 | 4 if !existing.is_dir() && !is_below_file(path) => {
                    log.push(format!("{turn}: write {path}"));
                    changes.write(&turn, path, &format!("new {step}"));
                }
                _ => {}
            }
        }
        if log.iter().any(|line| line.starts_with("1:")) {
            let context = format!("round {round}, from {:?}: {log:#?}", before.keys());
            changes.assert_round_trip(&before, &context);
        }
    }
}

#[test]
fn two_spellings_are_one_entry_only_where_the_file_system_says_so() {
    let dir = tempfile::tempdir().expect("dir");
    for (one, other) in [("\u{e9}", "e\u{301}"), ("a", "A"), ("x", "y")] {
        let [one, other] = [one, other].map(|name| dir.path().join(name));
        fs::write(&one, "").expect("write");
        assert!(is_same_entry(&one, &one));
        assert_eq!(is_same_entry(&one, &other), other.exists());
        if !other.exists() {
            fs::hard_link(&one, &other).expect("link");
            assert!(!is_same_entry(&one, &other));
        }
    }
}

#[test]
fn two_files_are_compared_once() {
    let dir = tempfile::tempdir().expect("dir");
    let [a, b, c] = ["a", "b", "c"].map(|name| dir.path().join(name));
    for (path, content) in [(&a, "same"), (&b, "same"), (&c, "else")] {
        fs::write(path, content).expect("write");
    }
    let contents = Contents::default();
    assert!(contents.are_equal(&a, &b));
    assert!(!contents.are_equal(&a, &c));
    fs::remove_file(&b).expect("remove");
    assert!(contents.are_equal(&b, &a));
    assert!(!contents.are_equal(&c, &a));
}
