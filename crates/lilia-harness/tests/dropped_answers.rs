#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use lilia_harness::{
    DroppedAnswers, DroppedFilesRestore, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, LiliaTurnExecutor, ProductConversation, RestoreChangeKind,
};
use serde_json::json;
use support::{Reply, ScriptedAdapter, text, tool_call};

struct Fixture {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
    executor: LiliaTurnExecutor,
    conversation: ProductConversation,
}

fn git(root: &Path, args: &[&str]) {
    let done = Command::new("git").args(args).current_dir(root).output();
    assert!(done.unwrap().status.success(), "git {args:?}");
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        std::fs::write(root.join("b.txt"), "two\n").unwrap();
        git(root, &["init", "-q"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        let adapter = ScriptedAdapter::new(vec![text("ok")]);
        let runtime = LiliaHarnessRuntime::open_with_options(
            support::writer(home.path()),
            LiliaMode::Standard,
            LiliaHarnessOptions {
                workspace_root: Some(root.to_path_buf()),
                providers: vec![adapter.config("scripted", "scripted-model")],
                default_provider_id: Some("scripted".into()),
                ..Default::default()
            },
        )
        .expect("open harness");
        let conversation = runtime.create_conversation(None, "dropped").unwrap();
        runtime
            .set_conversation_lilia_permission_mode(&conversation.id, LiliaPermissionMode::Bypass)
            .unwrap();
        Self {
            executor: runtime.turn_executor(),
            home,
            workspace,
            adapter,
            runtime,
            conversation,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.workspace.path().join(name)
    }

    /// The files of this name of all turns.
    fn records(&self, name: &str) -> Vec<PathBuf> {
        let mut records = Vec::new();
        for session in std::fs::read_dir(self.home.path().join("checkpoints")).unwrap() {
            for turn in std::fs::read_dir(session.unwrap().path()).unwrap() {
                records.push(turn.unwrap().path().join(name));
            }
        }
        records
    }

    fn turn(&self, replies: Vec<Reply>) {
        let mut replies = replies.into_iter();
        self.adapter
            .set_script(move |_| replies.next().unwrap_or_else(|| text("done")));
        self.runtime
            .run_conversation_prompt(&self.conversation.id, "go")
            .expect("run turn");
    }

    fn dropped(&self, user_turn_index: usize) -> DroppedAnswers {
        self.executor
            .dropped_answers(&self.conversation.id, user_turn_index)
            .unwrap()
    }

    fn restore(&self, dropped: &DroppedAnswers) -> DroppedFilesRestore {
        self.executor
            .restore_dropped_answers(&self.conversation.id, dropped)
            .unwrap()
    }
}

fn write(path: &str, content: &str) -> Reply {
    tool_call(
        &format!("write-{path}"),
        "workspace.write_file",
        json!({ "path": path, "content": content }),
    )
}

fn shell(id: &str, script: &str) -> Reply {
    tool_call(
        id,
        "terminal.exec",
        json!({ "program": "sh", "args": ["-c", script] }),
    )
}

fn files(dropped: &DroppedAnswers) -> Vec<(&str, RestoreChangeKind)> {
    let files = dropped.files.as_ref().expect("readable files");
    files
        .iter()
        .map(|f| (f.path.as_str(), f.kind.clone()))
        .collect()
}

#[test]
fn every_turn_from_the_message_on_counts_and_none_before_it() {
    let fixture = Fixture::new();
    fixture.turn(vec![write("early.txt", "kept\n"), shell("early", "true")]);
    fixture.turn(vec![
        write("a.txt", "changed\n"),
        shell("echo", "echo first"),
    ]);
    fixture.turn(vec![
        shell("remove", "rm b.txt"),
        write("new.txt", "new\n"),
        shell("again", "echo first"),
    ]);

    let dropped = fixture.dropped(1);
    assert_eq!(dropped.answers(), 2);
    assert_eq!(
        files(&dropped),
        [
            ("a.txt", RestoreChangeKind::PutBack),
            ("b.txt", RestoreChangeKind::Recreate),
            ("new.txt", RestoreChangeKind::Remove),
        ]
    );
    assert_eq!(dropped.commands, ["echo first", "rm b.txt"]);

    assert_eq!(fixture.restore(&dropped), DroppedFilesRestore::Done);
    let read = |name: &str| std::fs::read_to_string(fixture.path(name)).unwrap();
    assert_eq!(
        (read("a.txt"), read("b.txt")),
        ("one\n".into(), "two\n".into())
    );
    assert!(!fixture.path("new.txt").exists());
    assert_eq!(read("early.txt"), "kept\n");
}

#[test]
fn an_answer_that_only_read_has_no_effects() {
    let fixture = Fixture::new();
    fixture.turn(vec![tool_call(
        "read",
        "workspace.read_file",
        json!({ "path": "a.txt" }),
    )]);
    assert!(!fixture.dropped(0).had_effects());
}

#[test]
fn commands_of_subagents_count_in_the_parents_directory_and_in_their_own() {
    for isolated in [false, true] {
        let fixture = Fixture::new();
        let mut parent = vec![tool_call(
            "spawn",
            "subagent.spawn",
            json!({ "tasks": [{ "prompt": "work", "isolate_worktree": isolated }] }),
        )]
        .into_iter();
        let mut child =
            vec![write("child.txt", "child\n"), shell("child", "echo child")].into_iter();
        fixture.adapter.set_script(move |request| {
            let messages = serde_json::to_string(&request.request.messages).unwrap();
            let replies = if messages.contains("child subagent") {
                &mut child
            } else {
                &mut parent
            };
            replies.next().unwrap_or_else(|| text("done"))
        });
        let id = &fixture.conversation.id;
        fixture.runtime.run_conversation_prompt(id, "go").unwrap();

        let dropped = fixture.dropped(0);
        assert_eq!(dropped.commands, ["echo child"], "isolated: {isolated}");
        let own: &[_] = if isolated {
            &[]
        } else {
            &[("child.txt", RestoreChangeKind::Remove)]
        };
        assert_eq!(files(&dropped), own);
        // What happened in another directory is no result of the turn.
        let summaries = fixture.runtime.turn_summaries(id).unwrap();
        assert_eq!(summaries.is_empty(), isolated);
    }
}

#[test]
fn a_file_that_cannot_be_put_back_is_named() {
    let fixture = Fixture::new();
    fixture.turn(vec![
        write("b.txt", "changed\n"),
        tool_call(
            "delete",
            "workspace.delete_file",
            json!({ "path": "a.txt" }),
        ),
    ]);
    // Something of the user is in its place.
    std::fs::create_dir(fixture.path("a.txt")).unwrap();
    std::fs::write(fixture.path("a.txt/mine"), "").unwrap();
    let dropped = fixture.dropped(0);
    assert_eq!(files(&dropped), [("b.txt", RestoreChangeKind::PutBack)]);
    assert_eq!(dropped.not_restorable, ["a.txt"]);
    assert_eq!(fixture.restore(&dropped), DroppedFilesRestore::Done);
    let b = std::fs::read_to_string(fixture.path("b.txt")).unwrap();
    assert_eq!(b, "two\n");
    assert!(fixture.path("a.txt").is_dir());
}

#[test]
fn large_files_are_moved_back_or_named() {
    let fixture = Fixture::new();
    let large = vec![7; 17 << 20];
    for name in ["moved", "edited"] {
        std::fs::write(fixture.path(name), &large).unwrap();
    }
    fixture.turn(vec![shell(
        "work",
        "mv moved elsewhere; echo more >> edited",
    )]);
    let dropped = fixture.dropped(0);
    let from = String::from("elsewhere");
    assert_eq!(
        files(&dropped),
        [(
            "moved",
            RestoreChangeKind::MoveBack {
                from,
                is_edited: false
            }
        )]
    );
    assert_eq!(dropped.not_restorable, ["edited"]);
    assert_eq!(fixture.restore(&dropped), DroppedFilesRestore::Done);
    assert_eq!(std::fs::read(fixture.path("moved")).unwrap(), large);
}

#[test]
fn an_answer_that_only_changed_a_large_file_had_effects() {
    let fixture = Fixture::new();
    std::fs::write(fixture.path("big.bin"), vec![7; 17 << 20]).unwrap();
    let copy = json!({ "program": "cp", "args": ["a.txt", "big.bin"] });
    fixture.turn(vec![tool_call("copy", "terminal.exec", copy)]);
    let mut dropped = fixture.dropped(0);
    assert_eq!(files(&dropped), []);
    assert_eq!(dropped.not_restorable, ["big.bin"]);
    dropped.commands.clear();
    assert!(dropped.had_effects());
}

#[test]
fn commands_whose_record_is_damaged_are_unknown() {
    let fixture = Fixture::new();
    fixture.turn(vec![shell("first", "echo first")]);
    fixture.turn(vec![shell("second", "echo second")]);
    assert!(!fixture.dropped(0).commands_unknown);
    let first = fixture
        .records("summary.json")
        .into_iter()
        .find(|path| {
            std::fs::read_to_string(path)
                .unwrap()
                .contains("echo first")
        })
        .unwrap();
    std::fs::write(&first, "{").unwrap();
    let dropped = fixture.dropped(0);
    assert!(dropped.commands_unknown && dropped.had_effects());
    assert_eq!(dropped.commands, ["echo second"]);
    assert!(!fixture.dropped(1).commands_unknown);

    // The session that takes the place of this one does not know them either.
    let id = &fixture.conversation.id;
    fixture
        .executor
        .prepare_regenerate_session(id, Some(1))
        .unwrap();
    std::fs::remove_file(&first).unwrap();
    assert_eq!(
        fixture
            .records("summary.json")
            .iter()
            .filter(|path| path.is_file())
            .count(),
        2
    );
    fixture.turn(vec![text("done")]);
    assert!(fixture.dropped(0).commands_unknown);
    assert!(!fixture.dropped(1).commands_unknown);
}

#[test]
fn it_is_known_whether_a_file_was_changed_after_the_answers() {
    let fixture = Fixture::new();
    fixture.turn(vec![write("a.txt", "changed\n"), write("new.txt", "new\n")]);
    fixture.turn(vec![write("b.txt", "changed\n")]);
    assert!(!fixture.dropped(0).changed_later);
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(fixture.path("other.txt"), "mine\n").unwrap();
    assert!(!fixture.dropped(0).changed_later);
    std::fs::write(fixture.path("new.txt"), "mine\n").unwrap();
    let dropped = fixture.dropped(0);
    assert_eq!(dropped.kept.len(), 1);
    assert_eq!(dropped.kept[0].path, "new.txt");
    assert!(dropped.not_restorable.is_empty() && !dropped.changed_later);

    // Older versions did not record how a file was left.
    for path in fixture.records("manifest.json") {
        let manifest = std::fs::read(&path).unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
        assert!(
            manifest
                .as_object_mut()
                .unwrap()
                .remove("touches")
                .is_some()
        );
        std::fs::write(&path, manifest.to_string()).unwrap();
    }
    let dropped = fixture.dropped(0);
    assert!(dropped.kept.is_empty() && dropped.changed_later);
    // Its answer is not among these.
    assert!(!fixture.dropped(1).changed_later);
}

#[test]
fn a_renamed_file_counts_once() {
    let fixture = Fixture::new();
    fixture.turn(vec![
        shell("move", "mv a.txt moved.txt"),
        write("b.txt", "two\nmore\n"),
    ]);
    let id = &fixture.conversation.id;
    let summaries = fixture.runtime.turn_summaries(id).unwrap();
    let summary = summaries.values().next().unwrap();
    assert_eq!(
        (
            summary.files_changed,
            summary.added_lines,
            summary.removed_lines
        ),
        (2, 1, 0)
    );
}

#[test]
fn a_damaged_checkpoint_is_not_taken_for_no_changes() {
    let fixture = Fixture::new();
    fixture.turn(vec![write("a.txt", "changed\n")]);
    let manifests = fixture.records("manifest.json");
    assert_eq!(manifests.len(), 1);
    std::fs::write(&manifests[0], "{").unwrap();
    let dropped = fixture.dropped(0);
    assert_eq!(dropped.files, None);
    assert!(dropped.had_effects());
}

#[test]
fn a_conversation_that_moved_on_is_left_alone() {
    let fixture = Fixture::new();
    fixture.turn(vec![write("a.txt", "changed\n")]);
    let dropped = fixture.dropped(0);
    fixture.turn(vec![write("b.txt", "later\n")]);
    let id = &fixture.conversation.id;
    assert!(
        fixture
            .executor
            .restore_dropped_answers(id, &dropped)
            .is_err()
    );
    let kept = std::fs::read_to_string(fixture.path("a.txt")).unwrap();
    assert_eq!(kept, "changed\n");
}

#[test]
fn an_undo_tells_that_its_answers_were_replaced() {
    let fixture = Fixture::new();
    fixture.turn(vec![write("a.txt", "changed\n")]);
    fixture.turn(vec![write("b.txt", "changed\n")]);
    for turn in [1, 0] {
        assert_eq!(
            fixture.restore(&fixture.dropped(turn)),
            DroppedFilesRestore::Done
        );
    }
    let rewound = || -> Vec<bool> {
        let undos = fixture.runtime.undos(&fixture.conversation.id).unwrap();
        undos.iter().map(|undo| undo.is_rewound).collect()
    };
    assert_eq!(rewound(), [false, false]);
    fixture
        .runtime
        .regenerate_last_reply(&fixture.conversation.id)
        .unwrap();
    // The other one also has the turn before, whose answer is still there.
    assert_eq!(rewound(), [true, true]);
}
