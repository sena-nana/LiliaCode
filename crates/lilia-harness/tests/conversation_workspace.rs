//! 会话在独立工作树中的隔离、合入与清理。

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use lilia_contracts::{ConversationWorkspace, ProductConversation};
use lilia_harness::{
    ChangeScope, CheckOutcome, HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, WorkspaceRef, WorktreeRemoval,
};
use serde_json::json;
use support::{Reply, ScriptedAdapter, text, tool_call};

struct Fixture {
    home: tempfile::TempDir,
    repository: tempfile::TempDir,
    adapter: Arc<ScriptedAdapter>,
    runtime: LiliaHarnessRuntime,
}

fn open(home: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open harness")
}

impl Fixture {
    /// The project is the subdirectory `app` of its repository.
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let repository = tempfile::tempdir().unwrap();
        let root = repository.path();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        std::fs::create_dir(root.join("app")).unwrap();
        std::fs::write(root.join("app/a.txt"), "one\ntwo\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        let adapter = ScriptedAdapter::new(vec![text("ok")]);
        let runtime = open(home.path(), &adapter);
        runtime
            .create_project("demo", Some(&root.join("app").display().to_string()))
            .unwrap();
        Self {
            home,
            repository,
            adapter,
            runtime,
        }
    }

    fn project_dir(&self) -> PathBuf {
        self.repository.path().join("app")
    }

    fn conversation(&self, title: &str, worktree: bool) -> ProductConversation {
        let project = self.runtime.list_projects().unwrap().remove(0);
        let project = self
            .runtime
            .list_projects()
            .unwrap()
            .into_iter()
            .find(|candidate| candidate.name == "demo")
            .unwrap_or(project);
        let conversation = self
            .runtime
            .create_conversation(Some(&project.id), title)
            .unwrap();
        self.runtime
            .set_conversation_lilia_permission_mode(&conversation.id, LiliaPermissionMode::Bypass)
            .unwrap();
        if worktree {
            self.runtime
                .choose_conversation_workspace(&conversation.id, true)
                .unwrap();
        }
        conversation
    }

    fn write(&self, conversation: &ProductConversation, path: &str, content: &str) {
        self.turn(
            conversation,
            vec![tool_call(
                "write",
                "workspace.write_file",
                json!({ "path": path, "content": content }),
            )],
        );
    }

    fn turn(&self, conversation: &ProductConversation, calls: Vec<Reply>) {
        let mut replies = calls.into_iter();
        self.adapter
            .set_script(move |_| replies.next().unwrap_or_else(|| text("done")));
        self.runtime
            .run_conversation_prompt(&conversation.id, "go")
            .expect("run turn");
    }

    fn directory(&self, conversation: &ProductConversation) -> PathBuf {
        match self
            .runtime
            .conversation_workspace(&conversation.id)
            .unwrap()
        {
            ConversationWorkspace::Worktree(worktree) => worktree.directory.into(),
            other => panic!("no worktree: {other:?}"),
        }
    }

    fn changed_paths(&self, conversation: &ProductConversation) -> Vec<String> {
        self.runtime
            .workspaces()
            .conversation_changes(&conversation.id, ChangeScope::Conversation)
            .unwrap()
            .files
            .into_iter()
            .map(|file| file.diff.path)
            .collect()
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

#[test]
fn two_worktrees_and_the_project_directory_do_not_see_each_other() {
    let fixture = Fixture::new();
    let first = fixture.conversation("first", true);
    let second = fixture.conversation("second", true);
    let plain = fixture.conversation("plain", false);
    fixture.write(&first, "a.txt", "FIRST\ntwo\n");
    fixture.write(&second, "a.txt", "one\nSECOND\n");
    fixture.write(&second, "新文件.txt", "new\n");

    assert_eq!(read(&fixture.project_dir(), "a.txt"), "one\ntwo\n");
    assert_eq!(read(&fixture.directory(&first), "a.txt"), "FIRST\ntwo\n");
    assert_eq!(read(&fixture.directory(&second), "a.txt"), "one\nSECOND\n");
    assert_eq!(fixture.changed_paths(&first), ["a.txt"]);
    assert_eq!(fixture.changed_paths(&second), ["a.txt", "新文件.txt"]);
    assert!(fixture.changed_paths(&plain).is_empty());
    let status = |conversation: &ProductConversation| {
        let workspace = fixture
            .runtime
            .conversation_workspace_ref(&conversation.id)
            .unwrap();
        fixture.runtime.workspace_git_status(&workspace).unwrap()
    };
    assert_eq!(status(&first).untracked.len(), 0);
    assert_eq!(status(&second).untracked.len(), 1);
    assert!(status(&plain).unstaged.is_empty());

    // Committed work stays part of what the conversation changed.
    fixture
        .runtime
        .workspaces()
        .commit_conversation_files(&first.id, &["a.txt".into()], "first")
        .unwrap();
    let changes = fixture
        .runtime
        .workspaces()
        .conversation_changes(&first.id, ChangeScope::Conversation)
        .unwrap();
    assert_eq!(changes.files.len(), 1);
    assert!(!changes.files[0].uncommitted);
    assert_eq!(
        git(fixture.repository.path(), &["log", "--format=%s", "main"]),
        "base\n"
    );
}

#[test]
fn a_restart_keeps_the_worktree_and_a_missing_one_never_becomes_the_project_directory() {
    let mut fixture = Fixture::new();
    let conversation = fixture.conversation("keep", true);
    fixture.write(&conversation, "a.txt", "changed\n");
    let directory = fixture.directory(&conversation);

    let adapter = Arc::clone(&fixture.adapter);
    let placeholder = tempfile::tempdir().unwrap();
    drop(std::mem::replace(
        &mut fixture.runtime,
        open(placeholder.path(), &adapter),
    ));
    fixture.runtime = open(fixture.home.path(), &adapter);
    assert_eq!(fixture.directory(&conversation), directory);
    fixture.write(&conversation, "b.txt", "after restart\n");
    assert_eq!(read(&directory, "b.txt"), "after restart\n");

    let workspace = WorkspaceRef::Conversation(conversation.id.clone());
    std::fs::remove_dir_all(directory.parent().unwrap()).unwrap();
    assert!(matches!(
        fixture
            .runtime
            .run_conversation_prompt(&conversation.id, "go on"),
        Err(HarnessError::WorktreeMissing(_))
    ));
    assert!(fixture.runtime.workspace_git_status(&workspace).is_err());
}

#[test]
fn work_is_merged_back_and_only_finished_worktrees_disappear() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("Add feature", true);
    fixture.write(&conversation, "a.txt", "one\nTWO\n");
    let runtime = &fixture.runtime;
    let workspaces = runtime.workspaces();
    let remove = |removal| workspaces.remove(&conversation.id, removal);

    let unfinished = workspaces.unfinished(&conversation.id).unwrap();
    assert_eq!(unfinished.unwrap().uncommitted_files, ["app/a.txt"]);
    for removal in [
        WorktreeRemoval::Finished {
            ignored: Vec::new(),
        },
        WorktreeRemoval::KeepBranch {
            ignored: Vec::new(),
        },
    ] {
        assert!(matches!(
            remove(removal),
            Err(HarnessError::WorktreeUnfinished)
        ));
    }
    runtime
        .workspaces()
        .commit_conversation_files(&conversation.id, &["a.txt".into()], "feature")
        .unwrap();
    assert!(
        remove(WorktreeRemoval::Finished {
            ignored: Vec::new()
        })
        .is_err()
    );

    // The project directory has its own edit of the same file.
    std::fs::write(fixture.project_dir().join("a.txt"), "mine\n").unwrap();
    let blocked = workspaces.preflight_merge(&conversation.id).unwrap();
    assert!(!blocked.can_merge());
    assert!(workspaces.merge(&conversation.id, &blocked).is_err());
    assert_eq!(read(&fixture.project_dir(), "a.txt"), "mine\n");

    git(&fixture.project_dir(), &["checkout", "--", "a.txt"]);
    let preflight = workspaces.preflight_merge(&conversation.id).unwrap();
    workspaces.merge(&conversation.id, &preflight).unwrap();
    assert_eq!(read(&fixture.project_dir(), "a.txt"), "one\nTWO\n");

    let directory = fixture.directory(&conversation);
    let shown = runtime
        .conversation_workspace_ref(&conversation.id)
        .unwrap();
    remove(WorktreeRemoval::Finished {
        ignored: Vec::new(),
    })
    .unwrap();
    assert!(!directory.exists());
    // A view that still shows the worktree must not reach the project directory through it.
    assert!(runtime.workspace_sandbox(&shown).is_err());
    assert_eq!(
        git(
            fixture.repository.path(),
            &["branch", "--format=%(refname:short)"]
        ),
        "main\n"
    );

    // The next message gets a new worktree rather than the project directory.
    fixture.write(&conversation, "later.txt", "later\n");
    assert!(!fixture.project_dir().join("later.txt").exists());
    assert_eq!(
        read(&fixture.directory(&conversation), "a.txt"),
        "one\nTWO\n"
    );
}

#[test]
fn the_place_is_fixed_once_a_conversation_has_started() {
    let fixture = Fixture::new();
    let runtime = &fixture.runtime;
    let conversation = fixture.conversation("fixed", false);
    runtime
        .choose_conversation_workspace(&conversation.id, true)
        .unwrap();
    runtime
        .choose_conversation_workspace(&conversation.id, false)
        .unwrap();
    assert_eq!(
        runtime.conversation_workspace(&conversation.id).unwrap(),
        ConversationWorkspace::ProjectDirectory
    );
    fixture.write(&conversation, "a.txt", "changed\n");
    assert!(matches!(
        runtime.choose_conversation_workspace(&conversation.id, true),
        Err(HarnessError::WorkspaceFixed)
    ));
}

#[test]
fn a_fork_builds_on_the_commits_of_the_worktree_it_came_from() {
    let fixture = Fixture::new();
    let source = fixture.conversation("source", true);
    fixture.write(&source, "a.txt", "committed\n");
    fixture
        .runtime
        .workspaces()
        .commit_conversation_files(&source.id, &["a.txt".into()], "step")
        .unwrap();
    let fork = fixture.runtime.fork_conversation(&source.id, None).unwrap();
    fixture
        .runtime
        .set_conversation_lilia_permission_mode(&fork.id, LiliaPermissionMode::Bypass)
        .unwrap();
    fixture.write(&fork, "b.txt", "fork\n");

    assert!(!fixture.project_dir().join("b.txt").exists());
    assert_ne!(fixture.directory(&fork), fixture.directory(&source));
    assert_eq!(read(&fixture.directory(&fork), "a.txt"), "committed\n");
    assert_eq!(fixture.changed_paths(&fork), ["a.txt", "b.txt"]);
}

#[test]
fn a_worktree_outlives_its_project_but_does_not_move_to_another() {
    let fixture = Fixture::new();
    let runtime = &fixture.runtime;
    let conversation = fixture.conversation("stays", true);
    fixture.write(&conversation, "a.txt", "changed\n");
    let elsewhere = tempfile::tempdir().unwrap();
    let other = runtime
        .create_project("other", Some(&elsewhere.path().display().to_string()))
        .unwrap();
    assert!(matches!(
        runtime.move_conversation(&conversation.id, &other.id),
        Err(HarnessError::WorktreeInUse)
    ));
    assert!(matches!(
        runtime.delete_conversation(&conversation.id),
        Err(HarnessError::WorktreeInUse)
    ));

    runtime.delete_project(&conversation.project_id).unwrap();
    fixture.write(&conversation, "b.txt", "later\n");
    runtime
        .workspaces()
        .commit_conversation_files(&conversation.id, &["a.txt".into(), "b.txt".into()], "work")
        .unwrap();
    let workspaces = runtime.workspaces();
    let preflight = workspaces.preflight_merge(&conversation.id).unwrap();
    workspaces.merge(&conversation.id, &preflight).unwrap();
    assert_eq!(read(&fixture.project_dir(), "b.txt"), "later\n");
}

#[test]
fn a_worktree_in_use_or_changed_since_it_was_looked_at_is_not_removed() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("busy", true);
    fixture.write(&conversation, "a.txt", "first\n");
    let workspaces = fixture.runtime.workspaces();
    let seen = workspaces.unfinished(&conversation.id).unwrap().unwrap();

    let (sender, answers) = std::sync::mpsc::channel();
    let (during_turn, id, discard) = (
        workspaces.clone(),
        conversation.id.clone(),
        WorktreeRemoval::Discard(seen.clone()),
    );
    fixture.adapter.set_script(move |_| {
        let _ = sender.send(during_turn.remove(&id, discard.clone()));
        text("done")
    });
    fixture
        .runtime
        .run_conversation_prompt(&conversation.id, "go")
        .unwrap();
    assert!(matches!(
        answers.recv().unwrap(),
        Err(HarnessError::ConversationRunning)
    ));

    fixture.write(&conversation, "b.txt", "second\n");
    let discard = |seen| workspaces.remove(&conversation.id, WorktreeRemoval::Discard(seen));
    assert!(matches!(discard(seen), Err(HarnessError::WorktreeChanged)));
    let directory = fixture.directory(&conversation);
    assert_eq!(read(&directory, "b.txt"), "second\n");
    discard(workspaces.unfinished(&conversation.id).unwrap().unwrap()).unwrap();
    assert!(!directory.exists());
}

#[test]
fn a_worktree_that_another_conversation_has_too_stays_with_its_branch() {
    let fixture = Fixture::new();
    let workspaces = fixture.runtime.workspaces();
    let root = fixture.repository.path();
    let on_branch = |title| {
        let conversation = fixture.conversation(title, true);
        fixture
            .runtime
            .name_planned_branch(&conversation.id, "work")
            .unwrap();
        fixture.write(&conversation, "a.txt", "changed\n");
        conversation
    };
    let first = on_branch("first");
    let directory = fixture.directory(&first);
    let worktree = directory.parent().unwrap().display().to_string();
    git(root, &["worktree", "remove", "--force", &worktree]);
    git(root, &["branch", "-D", "work"]);
    let second = on_branch("second");
    assert_eq!(fixture.directory(&second), directory);
    workspaces
        .commit_conversation_files(&second.id, &["a.txt".into()], "work")
        .unwrap();
    fixture.write(&second, "b.txt", "not committed\n");

    let seen = workspaces.unfinished(&first.id).unwrap().unwrap();
    assert_eq!(workspaces.sharing_worktree(&first.id).unwrap(), ["second"]);
    let kept = workspaces.remove(&first.id, WorktreeRemoval::Discard(seen));
    assert_eq!(kept.unwrap(), ["second"]);
    fixture.runtime.delete_conversation(&first.id).unwrap();
    assert_eq!(read(&directory, "b.txt"), "not committed\n");
    assert_eq!(git(root, &["log", "-1", "--format=%s", "work"]), "work\n");

    // Whoever was told that it stays does not remove the last one's.
    assert!(matches!(
        workspaces.remove(&second.id, WorktreeRemoval::KeepForOthers),
        Err(HarnessError::WorktreeChanged)
    ));
    let seen = workspaces.unfinished(&second.id).unwrap().unwrap();
    let kept = workspaces.remove(&second.id, WorktreeRemoval::Discard(seen));
    assert!(kept.unwrap().is_empty());
    assert!(!directory.exists());
}

#[test]
fn a_worktree_that_others_work_in_is_not_removed() {
    let fixture = Fixture::new();
    let workspaces = fixture.runtime.workspaces();
    let owner = fixture.conversation("owner", true);
    fixture.write(&owner, "a.txt", "changed\n");
    let directory = fixture.directory(&owner);
    let seen = workspaces.unfinished(&owner.id).unwrap().unwrap();
    let project = fixture
        .runtime
        .create_project("inside", Some(&directory.display().to_string()))
        .unwrap();
    let neighbour = fixture
        .runtime
        .create_conversation(Some(&project.id), "neighbour")
        .unwrap();

    let (sender, answers) = std::sync::mpsc::channel();
    let (during_turn, id, discard) = (
        workspaces.clone(),
        owner.id.clone(),
        WorktreeRemoval::Discard(seen),
    );
    let removal = discard.clone();
    fixture.adapter.set_script(move |_| {
        let _ = sender.send(during_turn.remove(&id, removal.clone()));
        text("done")
    });
    fixture
        .runtime
        .run_conversation_prompt(&neighbour.id, "go")
        .unwrap();
    assert!(matches!(
        answers.recv().unwrap(),
        Err(HarnessError::ConversationRunning)
    ));
    assert_eq!(read(&directory, "a.txt"), "changed\n");
    workspaces.remove(&owner.id, discard).unwrap();
    assert!(!directory.exists());
}

#[test]
fn ignored_files_go_only_when_they_were_named() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.repository.path().join(".git/info/exclude"),
        "local/\n",
    )
    .unwrap();
    let conversation = fixture.conversation("notes", true);
    fixture.write(&conversation, "local/notes.md", "only here\n");
    let directory = fixture.directory(&conversation);
    let workspaces = fixture.runtime.workspaces();
    let overview = workspaces.merge_overview(&conversation.id).unwrap();
    assert_eq!(overview.ignored_files, ["app/local/"]);
    let remove =
        |ignored| workspaces.remove(&conversation.id, WorktreeRemoval::Finished { ignored });
    assert!(matches!(
        remove(Vec::new()),
        Err(HarnessError::WorktreeChanged)
    ));
    assert_eq!(read(&directory, "local/notes.md"), "only here\n");
    remove(overview.ignored_files).unwrap();
    assert!(!directory.exists());
}

#[test]
fn commits_outlive_a_worktree_directory_that_someone_deleted() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("gone", true);
    fixture.write(&conversation, "a.txt", "changed\n");
    let workspaces = fixture.runtime.workspaces();
    workspaces
        .commit_conversation_files(&conversation.id, &["a.txt".into()], "work")
        .unwrap();
    let directory = fixture.directory(&conversation);
    std::fs::remove_dir_all(directory.parent().unwrap()).unwrap();

    assert!(matches!(
        workspaces.unfinished(&conversation.id),
        Err(HarnessError::WorktreeMissing(_))
    ));
    assert!(matches!(
        fixture.runtime.delete_conversation(&conversation.id),
        Err(HarnessError::WorktreeInUse)
    ));
    workspaces
        .remove(&conversation.id, WorktreeRemoval::LeaveBehind)
        .unwrap();
    fixture.write(&conversation, "b.txt", "later\n");
    assert_eq!(
        read(&fixture.directory(&conversation), "a.txt"),
        "changed\n"
    );
    assert_eq!(fixture.changed_paths(&conversation), ["a.txt", "b.txt"]);
}

#[test]
fn a_message_is_held_back_once_when_the_branch_to_continue_from_is_gone() {
    let fixture = Fixture::new();
    let conversation = fixture.conversation("gone", true);
    fixture.write(&conversation, "a.txt", "changed\n");
    let lost = fixture
        .directory(&conversation)
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::remove_dir_all(&lost).unwrap();
    fixture
        .runtime
        .workspaces()
        .remove(&conversation.id, WorktreeRemoval::LeaveBehind)
        .unwrap();
    git(fixture.repository.path(), &["worktree", "prune"]);
    let branches = git(
        fixture.repository.path(),
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    );
    let branch = branches.lines().find(|name| *name != "main").unwrap();
    git(fixture.repository.path(), &["branch", "-D", branch]);

    let sent = fixture
        .runtime
        .run_conversation_prompt(&conversation.id, "go on");
    assert!(sent.unwrap_err().to_string().contains(branch));
    assert_eq!(
        fixture
            .runtime
            .conversation_workspace(&conversation.id)
            .unwrap(),
        ConversationWorkspace::PlannedWorktree {
            branch: None,
            from: None
        }
    );
    fixture.write(&conversation, "b.txt", "later\n");
    assert_eq!(
        read(&fixture.directory(&conversation), "a.txt"),
        "one\ntwo\n"
    );
}

#[test]
fn a_directory_that_is_no_worktree_any_more_is_not_taken_for_the_repository_around_it() {
    let fixture = Fixture::new();
    git(fixture.home.path(), &["init", "-q", "-b", "outer"]);
    let conversation = fixture.conversation("lost", true);
    fixture.write(&conversation, "a.txt", "changed\n");
    let workspaces = fixture.runtime.workspaces();
    assert!(matches!(
        workspaces.remove(&conversation.id, WorktreeRemoval::LeaveBehind),
        Err(HarnessError::WorktreeChanged)
    ));
    let directory = fixture.directory(&conversation);
    std::fs::remove_file(directory.parent().unwrap().join(".git")).unwrap();

    let workspace = WorkspaceRef::Conversation(conversation.id.clone());
    assert!(fixture.runtime.workspace_git_status(&workspace).is_err());
    assert!(matches!(
        fixture
            .runtime
            .run_conversation_prompt(&conversation.id, "go on"),
        Err(HarnessError::WorktreeMissing(_))
    ));
    assert!(workspaces.unfinished(&conversation.id).is_err());
    workspaces
        .remove(&conversation.id, WorktreeRemoval::LeaveBehind)
        .unwrap();
    assert_eq!(read(&directory, "a.txt"), "changed\n");
    fixture
        .runtime
        .delete_conversation(&conversation.id)
        .unwrap();
}

#[test]
fn a_branch_name_typed_while_the_worktree_is_created_does_not_replace_it() {
    let fixture = Fixture::new();
    for round in 0..10 {
        let conversation = fixture.conversation(&format!("race {round}"), true);
        let runtime = &fixture.runtime;
        std::thread::scope(|scope| {
            let typing = scope.spawn(|| {
                for key in 0..200 {
                    let _ = runtime
                        .name_planned_branch(&conversation.id, &format!("typed-{round}-{key}"));
                }
            });
            runtime
                .prepare_conversation_workspace(&conversation.id, "go")
                .unwrap();
            typing.join().unwrap();
        });
        assert!(fixture.directory(&conversation).exists());
    }
}

#[cfg(unix)]
#[test]
fn a_test_result_no_longer_counts_after_later_changes() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let conversation = fixture.conversation("tests", true);
    let runner = fixture.home.path().join("pytest");
    std::fs::write(&runner, "#!/bin/sh\nexit $1\n").unwrap();
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |code: &str| {
        let command = format!("{} {code}", runner.display());
        tool_call(
            &format!("run-{code}"),
            "terminal.exec",
            json!({ "program": "sh", "args": ["-c", command] }),
        )
    };
    let overview = || {
        fixture
            .runtime
            .workspaces()
            .merge_overview(&conversation.id)
            .unwrap()
    };
    fixture.write(&conversation, "a.txt", "changed\n");
    assert_eq!(overview().tests, None);
    assert_eq!(overview().uncommitted_files.len(), 1);
    fixture.turn(&conversation, vec![run("1")]);
    assert_eq!(overview().tests, Some(CheckOutcome::Failed));
    fixture.turn(&conversation, vec![run("0")]);
    fixture.turn(&conversation, vec![]);
    assert_eq!(overview().tests, Some(CheckOutcome::Passed));
    fixture.write(&conversation, "b.txt", "later\n");
    assert_eq!(overview().tests, None);
    assert_eq!(overview().remote, None);
}
