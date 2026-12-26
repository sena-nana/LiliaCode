mod support;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use lilia_harness::{
    AgentRunStatus, ChangeKind, ChangeScope, ConversationChange, EditorContext, EditorFile,
    LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode, LineAnchor,
    PermissionDecision, PermissionDecisionKind, ProductConversation, new_turn_id,
};
use lilia_plugin_remote::RemoteCommandHandler;
use serde_json::json;
use support::{Reply, ScriptedAdapter, text, tool_call};

struct Fixture {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
}

fn open(home: &Path, workspace: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.to_path_buf()),
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open harness")
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        git(workspace.path(), &["init", "-q"]);
        write(workspace.path(), ".gitignore", "build/\n");
        write(workspace.path(), "a.txt", "one\ntwo\nthree\n");
        write(workspace.path(), "b.txt", "keep\n");
        let adapter = ScriptedAdapter::new(vec![text("ok")]);
        let runtime = open(home.path(), workspace.path(), &adapter);
        Self {
            home,
            workspace,
            adapter,
            runtime,
        }
    }

    fn conversation(&self, title: &str) -> ProductConversation {
        let conversation = self.runtime.create_conversation(None, title).unwrap();
        self.runtime
            .set_conversation_lilia_permission_mode(&conversation.id, LiliaPermissionMode::Bypass)
            .unwrap();
        conversation
    }

    /// Runs one turn that makes `calls` and then answers.
    fn turn(&self, conversation: &ProductConversation, calls: Vec<Reply>) {
        let mut replies = calls.into_iter();
        self.adapter
            .set_script(move |_| replies.next().unwrap_or_else(|| text("done")));
        self.runtime
            .run_conversation_prompt(&conversation.id, "go")
            .expect("run turn");
    }

    fn changes(
        &self,
        conversation: &ProductConversation,
        scope: ChangeScope,
    ) -> Vec<ConversationChange> {
        self.runtime
            .workspaces()
            .conversation_changes(&conversation.id, scope)
            .expect("changes")
            .files
    }
}

fn write(root: &Path, path: &str, content: &str) {
    std::fs::write(root.join(path), content).unwrap();
}

fn git(root: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
}

fn write_call(path: &str, content: &str) -> Reply {
    tool_call(
        &format!("write-{path}"),
        "workspace.write_file",
        json!({ "path": path, "content": content }),
    )
}

fn paths(changes: &[ConversationChange]) -> Vec<&str> {
    changes.iter().map(|file| file.diff.path.as_str()).collect()
}

#[test]
fn changes_cover_the_conversation_or_only_its_newest_turn() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("changes");
    fixture.turn(
        &conversation,
        vec![
            write_call("a.txt", "one\nTWO\nthree\n"),
            write_call("b.txt", "changed\n"),
        ],
    );
    fixture.turn(
        &conversation,
        vec![
            write_call("a.txt", "one\nTWO\nthree\nfour\n"),
            write_call("b.txt", "keep\n"),
            write_call("new.txt", "hello\n"),
        ],
    );

    let all = fixture.changes(&conversation, ChangeScope::Conversation);
    assert_eq!(
        paths(&all),
        ["a.txt", "new.txt"],
        "b.txt is back to its original"
    );
    assert_eq!((all[0].added_lines, all[0].removed_lines), (2, 1));
    assert_eq!(all[0].kind, ChangeKind::Modified);
    assert_eq!(all[1].kind, ChangeKind::Added);

    let last = fixture.changes(&conversation, ChangeScope::LastTurn);
    assert_eq!(paths(&last), ["a.txt", "b.txt", "new.txt"]);
    assert_eq!((last[0].added_lines, last[0].removed_lines), (1, 0));

    fixture.turn(&conversation, Vec::new());
    assert!(
        fixture
            .changes(&conversation, ChangeScope::LastTurn)
            .is_empty(),
        "a turn that only answered changed nothing"
    );
}

#[test]
fn files_two_conversations_changed_are_marked_in_both() {
    let fixture = Fixture::new();
    let first = fixture.conversation("first");
    let second = fixture.conversation("second");
    fixture.turn(&first, vec![write_call("a.txt", "from first\n")]);
    fixture.turn(
        &second,
        vec![
            write_call("a.txt", "from second\n"),
            write_call("b.txt", "only second\n"),
        ],
    );

    let shared = |conversation| {
        fixture
            .changes(conversation, ChangeScope::Conversation)
            .into_iter()
            .map(|file| (file.diff.path, file.shared))
            .collect::<Vec<_>>()
    };
    assert_eq!(shared(&first), [("a.txt".to_owned(), true)]);
    assert_eq!(
        shared(&second),
        [("a.txt".to_owned(), false), ("b.txt".to_owned(), false)],
        "the first conversation was done before the second one started"
    );
}

#[test]
fn subagent_changes_belong_to_the_parent_and_ignored_output_is_left_out() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("delegate");
    let mut parent = vec![
        tool_call(
            "spawn",
            "subagent.spawn",
            json!({ "tasks": [{ "prompt": "write the file" }] }),
        ),
        tool_call(
            "exec",
            "terminal.exec",
            json!({ "program": "git", "args": ["init", "-q", "--bare", "build/repo"] }),
        ),
    ]
    .into_iter();
    let mut child = vec![write_call("child.txt", "from child\n")].into_iter();
    fixture.adapter.set_script(move |request| {
        let messages = serde_json::to_string(&request.request.messages).unwrap();
        let next = if messages.contains("child subagent") {
            child.next()
        } else {
            parent.next()
        };
        next.unwrap_or_else(|| text("done"))
    });
    fixture
        .runtime
        .run_conversation_prompt(&conversation.id, "go")
        .expect("run turn");

    for scope in [ChangeScope::Conversation, ChangeScope::LastTurn] {
        assert_eq!(paths(&fixture.changes(&conversation, scope)), ["child.txt"]);
    }

    let checkpoints = fixture
        .runtime
        .list_conversation_checkpoints(&conversation.id)
        .unwrap();
    fixture
        .runtime
        .restore_conversation_checkpoint(&conversation.id, &checkpoints[0].turn_id)
        .unwrap();
    assert!(
        !fixture.workspace.path().join("child.txt").exists(),
        "undoing the turn covers its subagents"
    );
}

#[test]
fn committing_conversation_files_leaves_other_staged_work_alone() {
    let fixture = Fixture::new();
    let root = fixture.workspace.path();
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.com"]);
    write(root, "gone.txt", "gone\n");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "base"]);
    let conversation = fixture.conversation("commit");
    fixture.turn(
        &conversation,
        vec![
            write_call("a.txt", "changed\n"),
            write_call("new [1].txt", "new\n"),
            tool_call(
                "remove",
                "terminal.exec",
                json!({ "program": "git", "args": ["rm", "-q", "gone.txt"] }),
            ),
        ],
    );
    write(root, "b.txt", "mine\n");
    git(root, &["add", "b.txt"]);

    let changes = fixture.changes(&conversation, ChangeScope::Conversation);
    assert!(changes.iter().all(|file| file.uncommitted));
    let files: Vec<String> = changes.into_iter().map(|file| file.diff.path).collect();
    let commit = |message: &str| {
        fixture
            .runtime
            .workspaces()
            .commit_conversation_files(&conversation.id, &files, message)
    };

    let hook = root.join(".git/hooks/commit-msg");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let before = output(root, &["status", "--porcelain"]);
    commit("rejected").expect_err("the hook rejects the commit");
    assert_eq!(output(root, &["status", "--porcelain"]), before);

    std::fs::remove_file(hook).unwrap();
    commit("- accepted").unwrap();
    assert_eq!(
        output(root, &["show", "--name-only", "--format=%s", "HEAD"]),
        "- accepted\n\na.txt\ngone.txt\nnew [1].txt\n"
    );
    assert_eq!(output(root, &["status", "--porcelain"]), "M  b.txt\n");
    assert!(
        fixture
            .changes(&conversation, ChangeScope::Conversation)
            .iter()
            .all(|file| !file.uncommitted),
        "committed files stay listed as results of the conversation"
    );
}

fn output(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn commented_lines_are_followed_or_reported_as_gone_but_never_guessed() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("anchors");
    fixture.turn(
        &conversation,
        vec![write_call("a.txt", "one\nTWO\nsame\nsame\n")],
    );
    let anchor = |line, removed, text: &str| LineAnchor {
        path: "a.txt".to_owned(),
        line,
        removed,
        text: text.to_owned(),
        before: None,
        after: None,
    };
    let anchors = [
        anchor(2, false, "TWO"),
        LineAnchor {
            before: Some("same".to_owned()),
            ..anchor(4, false, "same")
        },
        anchor(2, true, "two"),
        LineAnchor {
            before: Some("TWO".to_owned()),
            ..anchor(3, false, "same")
        },
    ];
    let locate = || {
        fixture
            .runtime
            .workspaces()
            .locate_lines(&conversation.id, &anchors)
            .unwrap()
    };
    assert_eq!(locate(), [Some(2), Some(4), Some(2), Some(3)]);

    write(
        fixture.workspace.path(),
        "a.txt",
        "zero\none\nTWO\nsame\nsame\nsame\n",
    );
    // Line 4 has the text of the second comment, but is not the line it was written on.
    assert_eq!(locate(), [Some(3), None, Some(2), Some(4)]);

    write(fixture.workspace.path(), "a.txt", "one\ntwo\nsame\nsame\n");
    assert_eq!(locate(), [None, Some(4), None, None]);
}

#[test]
fn the_agent_does_not_write_a_file_the_user_has_not_saved() {
    let fixture = Fixture::new();
    let root = fixture.workspace.path();
    let file = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    write(root, "src/main.rs", "fn main() {}\n");
    let conversation = fixture.conversation("unsaved");
    fixture
        .runtime
        .set_conversation_mode_override(&conversation.id, Some(LiliaMode::Code))
        .unwrap();
    let real_root = root.canonicalize().unwrap();
    fixture
        .runtime
        .set_unsaved_files([real_root.join("a.txt"), real_root.join("src/main.rs")].into());

    fixture.turn(
        &conversation,
        vec![
            write_call("a.txt", "agent\n"),
            tool_call(
                "edit",
                "workspace.edit_file",
                json!({ "path": "./src/../a.txt", "old_text": "one", "new_text": "agent" }),
            ),
            tool_call(
                "rename",
                "workspace.rename_path",
                json!({ "from": "src", "to": "lib" }),
            ),
            tool_call(
                "program",
                "run_tool_program",
                json!({ "script": "return tools.workspace.write_file({ path: 'a.txt', content: 'agent' });" }),
            ),
            write_call("b.txt", "agent\n"),
        ],
    );
    assert_eq!(file("a.txt"), "one\ntwo\nthree\n");
    assert_eq!(file("src/main.rs"), "fn main() {}\n");
    assert_eq!(file("b.txt"), "agent\n");

    fixture.runtime.set_unsaved_files(Default::default());
    fixture.turn(&conversation, vec![write_call("a.txt", "agent\n")]);
    assert_eq!(file("a.txt"), "agent\n");
}

#[test]
fn the_editor_is_shown_for_one_whole_turn_and_never_moves_what_came_before() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("editor");
    fixture.turn(&conversation, vec![]);
    let editor = EditorContext::capture(
        fixture.workspace.path(),
        &[EditorFile {
            path: "a.txt".into(),
            unsaved_text: Some("one\nTYPED\nthree\n".into()),
            changed_on_disk: false,
            selection: None,
        }],
    );
    let mut replies = vec![write_call("b.txt", "agent\n")].into_iter();
    fixture
        .adapter
        .set_script(move |_| replies.next().unwrap_or_else(|| text("done")));
    fixture
        .runtime
        .run_conversation_prompt_with_editor(
            &conversation.id,
            "look",
            Vec::new(),
            editor,
            new_turn_id(),
        )
        .unwrap();

    let contents = || -> Vec<Vec<String>> {
        fixture
            .adapter
            .requests()
            .into_iter()
            .map(|request| {
                request
                    .request
                    .messages
                    .into_iter()
                    .map(|message| message.content)
                    .collect()
            })
            .collect()
    };
    let typed = |messages: &[String]| -> Option<usize> {
        messages.iter().position(|text| text.contains("+TYPED"))
    };
    let seen = contents();
    let [.., before, first, second] = seen.as_slice() else {
        panic!("three requests");
    };
    assert_eq!(typed(before), None);
    let at = typed(first).expect("attached");
    let later = typed(second).expect("attached for the whole turn");
    assert_eq!(second[later], first[at]);
    assert_eq!(second[..at], first[..at]);
    // Ahead of it stand the earlier turn and the instructions, as they were.
    assert_eq!(first[at - 2..at], ["go", "done"]);
    assert_eq!(first[..at - 2], before[..at - 2]);

    // Asking for another answer shows the same editor; the next message does not.
    fixture.adapter.set_script(|_| text("again"));
    fixture
        .runtime
        .regenerate_last_reply(&conversation.id)
        .unwrap();
    assert!(typed(contents().last().unwrap()).is_some());
    fixture.turn(&conversation, vec![]);
    assert_eq!(typed(contents().last().unwrap()), None);
}

#[test]
fn the_editor_of_a_waiting_turn_stays_with_it_and_not_with_a_fork() {
    let fixture = Fixture::new();
    let conversation = fixture
        .runtime
        .create_conversation(None, "waiting")
        .unwrap();
    let editor = EditorContext::capture(
        fixture.workspace.path(),
        &[EditorFile {
            path: "a.txt".into(),
            unsaved_text: Some("one\nTYPED\nthree\n".into()),
            changed_on_disk: false,
            selection: None,
        }],
    );
    let mut replies = vec![write_call("b.txt", "agent\n")].into_iter();
    fixture
        .adapter
        .set_script(move |_| replies.next().unwrap_or_else(|| text("done")));
    let run = fixture
        .runtime
        .run_conversation_prompt_with_editor(
            &conversation.id,
            "look",
            Vec::new(),
            editor,
            new_turn_id(),
        )
        .unwrap();
    assert_eq!(run.status, AgentRunStatus::WaitingApproval);
    let shows_editor = || {
        let request = fixture.adapter.requests().pop().unwrap();
        request
            .request
            .messages
            .iter()
            .any(|message| message.content.contains("+TYPED"))
    };

    let fork = fixture
        .runtime
        .fork_conversation(&conversation.id, None)
        .unwrap();
    fixture.turn(&fork, vec![]);
    assert!(!shows_editor());

    let waiting = fixture
        .runtime
        .conversation_pending_approvals(&conversation.id)
        .unwrap()
        .remove(0)
        .request;
    fixture
        .runtime
        .submit_conversation_approval(
            &conversation.id,
            &waiting.turn_id,
            vec![PermissionDecision {
                session_id: waiting.session_id.clone(),
                turn_id: waiting.turn_id.clone(),
                action_id: waiting.action_id.clone(),
                version: waiting.version,
                decision: PermissionDecisionKind::Approved,
            }],
        )
        .unwrap();
    assert!(shows_editor());
}

#[test]
fn unsaved_text_of_the_editor_never_reaches_the_phone() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("phone");
    let editor = EditorContext::capture(
        fixture.workspace.path(),
        &[EditorFile {
            path: "a.txt".into(),
            unsaved_text: Some("one\nTYPED\nthree\n".into()),
            changed_on_disk: false,
            selection: None,
        }],
    );
    fixture.adapter.set_script(|_| text("done"));
    fixture
        .runtime
        .run_conversation_prompt_with_editor(
            &conversation.id,
            "look",
            Vec::new(),
            editor,
            new_turn_id(),
        )
        .unwrap();

    let manager = fixture.runtime.remote_manager();
    let phone = fixture.runtime.remote_handler();
    phone.attach_remote_manager(manager.clone());
    let ask = |kind: &str| {
        phone
            .handle(
                "phone",
                json!({ "type": kind, "taskId": conversation.id.as_str() }),
            )
            .unwrap()
            .to_string()
    };
    // The answer asked for from the phone is shown the same editor.
    ask("chat.retry");
    let request = fixture.adapter.requests().pop().unwrap().request;
    let mut shown = request.messages.iter();
    assert!(shown.any(|message| message.content.contains("+TYPED")));

    let live = serde_json::to_string(&manager.events_since(0)).unwrap();
    let kinds = [
        "timeline.snapshot",
        "timeline.subscribe",
        "harness.trajectory.read",
    ];
    for sent in kinds.map(ask).into_iter().chain([live]) {
        assert!(sent.contains("look"), "{sent}");
        assert!(!sent.contains("TYPED"), "{sent}");
        assert!(!sent.contains("working directory"), "{sent}");
    }
}

#[test]
fn the_last_undo_of_a_conversation_is_taken_back_until_the_conversation_is_deleted() {
    let fixture = Fixture::new();
    let root = fixture.workspace.path();
    let conversation = fixture.conversation("undo");
    std::fs::create_dir(root.join("old")).unwrap();
    write(root, "old/small", "small\n");
    let large = vec![7; 17 << 20];
    std::fs::write(root.join("old/large"), &large).unwrap();
    let rename = |id: &str, from: &str, to: &str| {
        let input = json!({ "from": from, "to": to });
        tool_call(id, "workspace.rename_path", input)
    };
    fixture.turn(
        &conversation,
        vec![
            rename("folder", "old", "new"),
            write_call("new/small", "changed\n"),
        ],
    );
    fixture.turn(
        &conversation,
        vec![
            tool_call(
                "exec",
                "terminal.exec",
                json!({ "program": "git", "args": ["init", "-q", "--bare", "made"] }),
            ),
            rename("large", "new/large", "large"),
        ],
    );

    let checkpoints = fixture
        .runtime
        .list_conversation_checkpoints(&conversation.id)
        .unwrap();
    // The conversation goes on in another session.
    let undone = fixture
        .runtime
        .restore_conversation_checkpoint_with_options(
            &conversation.id,
            &checkpoints[0].turn_id,
            true,
        )
        .unwrap();
    assert!(undone.not_undone.is_empty());
    assert_eq!(std::fs::read(root.join("old/large")).unwrap(), large);
    let small = std::fs::read_to_string(root.join("old/small")).unwrap();
    assert_eq!(small, "small\n");
    let is_there = |path: &str| root.join(path).exists();
    assert!(!is_there("new") && !is_there("large") && !is_there("made/HEAD"));

    let undos = || fixture.runtime.undos(&conversation.id).unwrap();
    let [undo] = &undos()[..] else {
        panic!("one undo")
    };
    // old/small, old/large and what is in the new folder.
    assert!(undo.files > 2 && undo.is_rewound);
    assert!(undo.not_undone.is_empty() && undo.not_taken_back.is_empty());
    assert_eq!(undo.after_turn, None);
    assert!(fixture.runtime.has_undone_content(&conversation.id));

    write(root, "a.txt", "by the user\n");
    let back = fixture
        .runtime
        .undo_last_conversation_restore(&conversation.id, &undo.id)
        .unwrap();
    assert!(back.not_undone.is_empty());
    assert_eq!(std::fs::read(root.join("large")).unwrap(), large);
    let small = std::fs::read_to_string(root.join("new/small")).unwrap();
    assert_eq!(small, "changed\n");
    assert!(!is_there("old") && is_there("made/HEAD"));
    let user = std::fs::read_to_string(root.join("a.txt")).unwrap();
    assert_eq!(user, "by the user\n");
    assert!(undos().is_empty());
    assert!(!fixture.runtime.has_undone_content(&conversation.id));

    fixture.turn(&conversation, vec![write_call("c.txt", "new\n")]);
    let checkpoints = fixture
        .runtime
        .list_conversation_checkpoints(&conversation.id)
        .unwrap();
    let last = &checkpoints.last().unwrap().turn_id;
    fixture
        .runtime
        .restore_conversation_checkpoint(&conversation.id, last)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    fixture.turn(&conversation, vec![]);
    let [undo] = &undos()[..] else {
        panic!("one undo")
    };
    assert_eq!(undo.after_turn.as_ref(), Some(last));
    assert!(undo.files == 1 && !undo.is_rewound);
    let stores = fixture.home.path().join("checkpoints/undone.d");
    assert_eq!(std::fs::read_dir(&stores).unwrap().count(), 1);
    fixture
        .runtime
        .delete_conversation(&conversation.id)
        .unwrap();
    assert_eq!(std::fs::read_dir(&stores).unwrap().count(), 0);
}

#[test]
fn an_undo_that_was_interrupted_is_taken_back_when_the_program_starts() {
    let fixture = Fixture::new();
    let names = ["deleted", "moved", "replaced"];
    for (n, name) in names.iter().enumerate() {
        std::fs::write(fixture.workspace.path().join(name), vec![n as u8; 17 << 20]).unwrap();
    }
    let conversation = fixture.conversation("undo");
    let delete = json!({ "path": "deleted" });
    let rename = json!({ "from": "moved", "to": "replaced" });
    fixture.turn(
        &conversation,
        vec![
            tool_call("delete", "workspace.delete_file", delete),
            tool_call("move", "workspace.rename_path", rename),
            write_call("a.txt", "changed\n"),
        ],
    );
    let Fixture {
        home,
        workspace,
        adapter,
        runtime,
    } = fixture;
    // What each of the files starts with.
    let now = || {
        names.map(|name| {
            std::fs::read(workspace.path().join(name))
                .ok()?
                .first()
                .copied()
        })
    };
    let undo = |runtime: &LiliaHarnessRuntime| {
        assert_eq!(now(), [None, None, Some(1)]);
        let checkpoints = runtime
            .list_conversation_checkpoints(&conversation.id)
            .unwrap();
        let undone = runtime
            .restore_conversation_checkpoint(&conversation.id, &checkpoints[0].turn_id)
            .unwrap();
        assert!(undone.not_undone.is_empty());
        assert_eq!(now(), [Some(0), Some(1), Some(2)]);
    };
    undo(&runtime);
    drop(runtime);

    // The program ended before the last line of the log was written.
    let mut undos = std::fs::read_dir(home.path().join("checkpoints/undone.d")).unwrap();
    let log = undos.next().unwrap().unwrap().path().join("1/steps.jsonl");
    let text = std::fs::read_to_string(&log).unwrap();
    let end = text.trim_end().rfind('\n').unwrap();
    std::fs::write(&log, &text[..=end]).unwrap();

    // While the project folder is gone, that is told once.
    let away = tempfile::tempdir().unwrap();
    let project = home.path().join("elsewhere");
    let notes = |runtime: &LiliaHarnessRuntime| {
        let stream = runtime
            .subscribe_conversation_stream(&conversation.id)
            .unwrap();
        stream.tracker.drain_status_notes()
    };
    std::fs::create_dir(&project).unwrap();
    let away = away.path().join("away");
    std::fs::rename(workspace.path(), &away).unwrap();
    drop(open(home.path(), &project, &adapter));
    let told = notes(&open(home.path(), &project, &adapter));
    assert_eq!(told.len(), 1);
    assert!(told[0].contains(&workspace.path().display().to_string()));
    assert!(notes(&open(home.path(), &project, &adapter)).is_empty());
    std::fs::rename(&away, workspace.path()).unwrap();

    let runtime = open(home.path(), workspace.path(), &adapter);
    let a = std::fs::read_to_string(workspace.path().join("a.txt")).unwrap();
    assert_eq!(a, "changed\n");
    let stream = runtime
        .subscribe_conversation_stream(&conversation.id)
        .unwrap();
    assert_eq!(stream.tracker.drain_status_notes().len(), 1);
    undo(&runtime);
}
