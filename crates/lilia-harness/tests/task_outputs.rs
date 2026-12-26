//! What a task left behind follows from the logs, the records and the files that are there.

#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use lilia_contracts::{
    Actor, BrowserOperation, BrowserPage, BrowserScope, ConversationId, IdempotencyKey,
    ProductCommandMeta, ProductConversation, ProjectId, TaskId, WorkflowRunId,
};
use lilia_harness::{
    CheckOutcome, ContextCompactionOptions, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode,
    LiliaPermissionMode, LiliaTrajectoryView, OutputOrigin, OutputsOf, TaskOutputs,
    TaskOutputsReader, TestCount, WorktreeRemoval, project_trajectory_to_timeline_events,
};
use lilia_plugin_browser::{BrowserBackend, BrowserBackendOutcome, BrowserError};
use lilia_product::{NewTask, ProductCommand, TaskChange};
use serde_json::json;
use support::{Reply, ScriptedAdapter, text, tool_call};

/// Takes a picture that shows the address of the page.
struct Browser;

impl Browser {
    fn page(url: &str) -> BrowserPage {
        BrowserPage {
            url: url.into(),
            title: "任务页".into(),
            targets: Vec::new(),
            screenshot_artifact: None,
            screenshot_bytes: None,
        }
    }
}

impl BrowserBackend for Browser {
    fn backend_name(&self) -> &'static str {
        "test"
    }

    fn is_available(&self) -> bool {
        true
    }

    fn open_scope(&self, _: &BrowserScope) -> Result<BrowserPage, BrowserError> {
        Ok(Self::page("about:blank"))
    }

    fn execute(
        &self,
        _: &BrowserScope,
        op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let mut page = Self::page("https://example.test/");
        if *op == BrowserOperation::Screenshot {
            page.screenshot_bytes = Some(b"\x89PNG\r\n\x1a\npicture".to_vec());
        }
        Ok(BrowserBackendOutcome::with_host_requests(page, Vec::new()))
    }

    fn close_scope(&self, _: &BrowserScope) -> Result<(), BrowserError> {
        Ok(())
    }
}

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
            browser_backend: Some(Arc::new(Browser)),
            ..Default::default()
        },
    )
    .expect("open harness")
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let init = Command::new("git")
            .args(["init", "-q"])
            .current_dir(workspace.path())
            .status();
        assert!(init.unwrap().success());
        let write = |path: &str, content: &str| {
            std::fs::write(workspace.path().join(path), content).unwrap();
        };
        write(".gitignore", "build/\n");
        write("a.txt", "one\n");
        // Stands in for a test runner: `./pytest <exit code or its file> <summary line>`.
        let runner = "#!/bin/sh\necho \"$2\"\nexit $(cat \"$1\" 2>/dev/null || echo $1)\n";
        write("pytest", runner);
        use std::os::unix::fs::PermissionsExt;
        let runs = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(workspace.path().join("pytest"), runs).unwrap();
        let adapter = ScriptedAdapter::new(vec![text("ok")]);
        let runtime = open(home.path(), workspace.path(), &adapter);
        Self {
            home,
            workspace,
            adapter,
            runtime,
        }
    }

    fn conversation(&self, title: &str) -> ConversationId {
        let conversation = self.runtime.create_conversation(None, title).unwrap();
        self.runtime
            .set_conversation_lilia_permission_mode(&conversation.id, LiliaPermissionMode::Bypass)
            .unwrap();
        conversation.id
    }

    fn turn(&self, conversation: &ConversationId, replies: Vec<Reply>) {
        let mut replies = replies.into_iter();
        self.adapter
            .set_script(move |_| replies.next().unwrap_or_else(|| text("done")));
        self.runtime
            .run_conversation_prompt(conversation, "go")
            .expect("run turn");
    }

    fn execute(&self, command: ProductCommand) {
        let id = uuid::Uuid::new_v4().to_string();
        let key = IdempotencyKey::new(id.clone()).unwrap();
        let mut meta = ProductCommandMeta::create(id, key).unwrap();
        meta.actor = Some(Actor::User);
        let service = self.runtime.product_service();
        service.execute(&meta, &command).unwrap();
    }

    fn task_of(&self, conversations: &[&ConversationId]) -> TaskId {
        let first = self
            .runtime
            .product_store()
            .get_conversation(conversations[0]);
        let new = NewTask::new(first.unwrap().project_id, "统一写入入口");
        self.execute(ProductCommand::CreateTask(new));
        let id = self.runtime.product_store().list_tasks().unwrap()[0]
            .id
            .clone();
        for conversation in conversations {
            self.execute(ProductCommand::ChangeTask {
                id: id.clone(),
                change: TaskChange::LinkConversation((*conversation).clone()),
            });
        }
        id
    }

    fn read(&self, conversation: &ConversationId) -> TaskOutputs {
        read(&self.runtime.task_outputs_reader(), conversation)
    }

    fn path(&self, path: &str) -> PathBuf {
        self.workspace.path().canonicalize().unwrap().join(path)
    }

    fn session(&self, conversation: &ConversationId) -> String {
        let store = self.runtime.product_store();
        let bindings = store.list_bindings_for_conversation(conversation).unwrap();
        bindings[0].agent_session.as_str().to_owned()
    }

    /// A conversation that a step of a run works in.
    fn conversation_of_run(&self, project: ProjectId) -> ConversationId {
        let id = ConversationId::new("of-run").unwrap();
        let mut conversation = ProductConversation::new(id.clone(), project, "second").unwrap();
        conversation.created_at = i64::MAX;
        conversation.workflow_run_id = Some(WorkflowRunId::new("run").unwrap());
        let store = self.runtime.product_store();
        store.create_conversation(conversation).unwrap();
        self.runtime
            .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Bypass)
            .unwrap();
        id
    }

    /// The name of the tool whose step the origin leads to.
    fn tool_of(&self, origin: &OutputOrigin) -> Option<String> {
        let session = self.session(&origin.conversation_id);
        let session = self.runtime.engine().get_session(&session).unwrap();
        let trajectory = LiliaTrajectoryView::from_events(&session.session_id, &session.events);
        let events = project_trajectory_to_timeline_events(
            &origin.conversation_id,
            &lilia_contracts::AgentSessionRef::new(session.session_id.clone()).unwrap(),
            &session.messages,
            Some(&trajectory),
        );
        let step = origin.step.as_deref()?;
        let event = events.iter().find(|event| event.id.as_str() == step);
        let event = event.expect("the step is in the timeline");
        Some(event.payload["toolName"].as_str().unwrap().to_owned())
    }
}

fn read(reader: &TaskOutputsReader, conversation: &ConversationId) -> TaskOutputs {
    reader
        .read(&OutputsOf::Conversation(conversation.clone()))
        .unwrap()
}

fn write_call(path: &str, content: &str) -> Reply {
    tool_call(
        &format!("write-{path}"),
        "workspace.write_file",
        json!({ "path": path, "content": content }),
    )
}

fn shell_call(id: &str, script: &str) -> Reply {
    tool_call(
        id,
        "terminal.exec",
        json!({ "program": "sh", "args": ["-c", script] }),
    )
}

fn browser_call(id: &str, action: &str) -> Reply {
    let scope = json!({ "projectId": "p", "taskId": "c", "tabId": "t" });
    if action == "observe" {
        return tool_call(id, "browser.observe", json!({ "scope": scope }));
    }
    let input = json!({ "scope": scope, "action": action });
    tool_call(id, "browser.act", input)
}

/// Name, whether it is new, whether it is missing.
fn files(outputs: &TaskOutputs) -> Vec<(&str, bool, bool)> {
    let mut files: Vec<_> = outputs
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.is_new, file.is_missing))
        .collect();
    files.sort();
    files
}

#[test]
fn every_output_leads_to_the_step_that_made_it() {
    let fixture = Fixture::new();
    let id = fixture.conversation("alone");
    fixture.turn(
        &id,
        vec![
            write_call("a.txt", "two\n"),
            write_call("build/report.html", "<p>"),
            shell_call("make", "echo x > made.txt; echo y > build/cache"),
            browser_call("open", "observe"),
            browser_call("shot", "screenshot"),
            browser_call("look", "observe"),
            shell_call("test", "./pytest 1 '1 failed, 3 passed in 0.1s'"),
            shell_call("again", "./pytest 1 '1 failed, 3 passed in 0.1s'"),
            write_call("gone.txt", "x"),
            tool_call(
                "delete",
                "workspace.delete_file",
                json!({ "path": "gone.txt" }),
            ),
        ],
    );

    let reader = fixture.runtime.task_outputs_reader();
    let outputs = read(&reader, &id);
    assert_eq!((outputs.title.as_str(), &outputs.task), ("alone", &None));
    assert_eq!(
        files(&outputs),
        [
            ("a.txt", false, false),
            ("build/report.html", true, false),
            ("made.txt", true, false),
        ]
    );
    for file in &outputs.files {
        let tool = fixture.tool_of(&file.origin);
        let expected = match file.path.as_str() {
            "made.txt" => "terminal.exec",
            _ => "workspace.write_file",
        };
        assert_eq!(tool.as_deref(), Some(expected), "{}", file.path);
    }
    let [shot] = &outputs.screenshots[..] else {
        panic!("one screenshot: {outputs:?}")
    };
    assert_eq!((shot.title.as_str(), shot.is_missing), ("任务页", false));
    assert_eq!(
        fixture.tool_of(&shot.origin).as_deref(),
        Some("browser.act")
    );
    let [test] = &outputs.tests[..] else {
        panic!("a repeated command counts once: {outputs:?}")
    };
    assert_eq!(test.check.outcome, CheckOutcome::Failed);
    let count = TestCount {
        passed: 3,
        failed: 1,
    };
    assert_eq!(test.check.count, Some(count));
    assert_eq!(
        fixture.tool_of(&test.origin).as_deref(),
        Some("terminal.exec")
    );

    assert_eq!(read(&reader, &id), outputs, "reading again adds nothing");
    let Fixture {
        home,
        workspace,
        adapter,
        runtime,
    } = fixture;
    drop((runtime, reader));
    let reopened = open(home.path(), workspace.path(), &adapter);
    assert_eq!(read(&reopened.task_outputs_reader(), &id), outputs);
}

#[test]
fn what_was_removed_since_is_said_and_what_was_undone_is_left_out() {
    let fixture = Fixture::new();
    let id = fixture.conversation("alone");
    let turn = |path: &str| fixture.turn(&id, vec![write_call(path, "new\n")]);
    fixture.turn(
        &id,
        vec![
            write_call("kept.txt", "new\n"),
            browser_call("open", "observe"),
            browser_call("shot", "screenshot"),
        ],
    );
    turn("undone.txt");
    std::fs::remove_file(fixture.path("kept.txt")).unwrap();
    let outputs = fixture.read(&id);
    std::fs::remove_file(&outputs.screenshots[0].location).unwrap();

    let checkpoints = fixture.runtime.list_conversation_checkpoints(&id).unwrap();
    let last = checkpoints
        .iter()
        .max_by_key(|checkpoint| checkpoint.created_at_unix_ms)
        .unwrap();
    fixture
        .runtime
        .restore_conversation_checkpoint(&id, &last.turn_id)
        .unwrap();
    let outputs = fixture.read(&id);
    assert_eq!(files(&outputs), [("kept.txt", true, true)]);
    assert!(outputs.screenshots[0].is_missing);

    let undo = fixture.runtime.undos(&id).unwrap().remove(0);
    fixture
        .runtime
        .undo_last_conversation_restore(&id, &undo.id)
        .unwrap();
    assert_eq!(
        files(&fixture.read(&id)),
        [("kept.txt", true, true), ("undone.txt", true, false)]
    );
}

#[test]
fn a_task_shows_what_all_its_conversations_did_once() {
    let fixture = Fixture::new();
    let first = fixture.conversation("first");
    let test = |outcome: &str| shell_call("test", &format!("./pytest {outcome} ''"));
    fixture.turn(
        &first,
        vec![
            write_call("code", "1"),
            write_call("draft.md", "x"),
            write_call("shared.md", "one"),
            browser_call("open", "observe"),
            browser_call("shot", "screenshot"),
            test("code"),
        ],
    );
    let copy = fixture.runtime.fork_conversation(&first, None).unwrap().id;
    let of_first = fixture.runtime.product_store().get_conversation(&first);
    let second = fixture.conversation_of_run(of_first.unwrap().project_id);
    fixture.turn(
        &second,
        vec![
            write_call("code", "0"),
            write_call("shared.md", "two"),
            tool_call(
                "delete",
                "workspace.delete_file",
                json!({ "path": "draft.md" }),
            ),
            test("code"),
        ],
    );
    assert_eq!(files(&fixture.read(&second)).len(), 2);
    let task = fixture.task_of(&[&first, &copy, &second]);

    let outputs = fixture.read(&first);
    assert_eq!(outputs.task, Some(task.clone()));
    assert_eq!(outputs.title, "统一写入入口");
    assert_eq!(
        files(&outputs),
        [("code", true, false), ("shared.md", true, false)]
    );
    assert!(
        outputs
            .files
            .iter()
            .all(|file| file.origin.conversation_id == second && file.origin.step.is_some())
    );
    assert_eq!(outputs.screenshots.len(), 1);
    assert_eq!(outputs.screenshots[0].origin.conversation_id, first);
    let [test] = &outputs.tests[..] else {
        panic!("the newest result: {outputs:?}")
    };
    assert_eq!(test.origin.conversation_id, second);
    assert_eq!(outputs.count(), 4);

    let reader = fixture.runtime.task_outputs_reader();
    assert_eq!(reader.read(&OutputsOf::Task(task)).unwrap(), outputs);
}

#[test]
fn a_step_that_was_summarized_away_is_not_offered() {
    let fixture = Fixture::new();
    let id = fixture.conversation("long");
    fixture.turn(
        &id,
        vec![
            write_call("early.md", "x"),
            browser_call("open", "observe"),
            browser_call("shot", "screenshot"),
            shell_call("test", "./pytest 0 '2 passed in 0.1s'"),
        ],
    );
    for path in ["later.md", "last.md"] {
        fixture.turn(&id, vec![write_call(path, "x")]);
    }
    let options = ContextCompactionOptions {
        keep_recent_turns: 2,
        use_model_summary: false,
        ..Default::default()
    };
    let report = fixture
        .runtime
        .compact_conversation_session_with_options(&id, options)
        .unwrap();
    assert!(report.compacted);

    let outputs = fixture.read(&id);
    let mut steps: Vec<_> = outputs
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.origin.step.is_some()))
        .collect();
    steps.sort();
    assert_eq!(
        steps,
        [("early.md", false), ("last.md", true), ("later.md", true)]
    );
    assert_eq!(outputs.screenshots.len(), 1);
    assert_eq!(outputs.screenshots[0].origin.step, None);
    assert_eq!(outputs.tests.len(), 1);
    assert_eq!(outputs.tests[0].origin.step, None);
}

#[test]
fn the_work_of_a_subagent_leads_to_the_call_that_started_it() {
    let fixture = Fixture::new();
    let id = fixture.conversation("delegate");
    let spawn = json!({ "tasks": [{ "prompt": "write the file" }] });
    let mut parent = vec![tool_call("spawn", "subagent.spawn", spawn)].into_iter();
    let mut child = vec![
        write_call("child.txt", "x"),
        browser_call("open", "observe"),
        browser_call("shot", "screenshot"),
    ]
    .into_iter();
    fixture.adapter.set_script(move |request| {
        let messages = serde_json::to_string(&request.request.messages).unwrap();
        let next = if messages.contains("child subagent") {
            child.next()
        } else {
            parent.next()
        };
        next.unwrap_or_else(|| text("done"))
    });
    fixture.runtime.run_conversation_prompt(&id, "go").unwrap();

    let outputs = fixture.read(&id);
    assert_eq!(files(&outputs), [("child.txt", true, false)]);
    assert_eq!(outputs.screenshots.len(), 1, "{outputs:?}");
    for origin in [&outputs.files[0].origin, &outputs.screenshots[0].origin] {
        assert_eq!(fixture.tool_of(origin).as_deref(), Some("subagent.spawn"));
    }
}

#[test]
fn a_conversation_that_cannot_be_read_is_counted_and_hides_no_other() {
    let fixture = Fixture::new();
    let [broken, fine] = ["broken", "fine"].map(|title| {
        let id = fixture.conversation(title);
        fixture.turn(&id, vec![write_call(&format!("{title}.md"), "x")]);
        id
    });
    fixture.task_of(&[&broken, &fine]);
    let session = fixture.session(&broken);
    let db = rusqlite::Connection::open(fixture.home.path().join("agent/sessions.sqlite3"));
    let break_it = "UPDATE agent_sessions SET payload_json = '{' WHERE session_id = ?1";
    db.unwrap().execute(break_it, [session]).unwrap();

    let outputs = fixture.read(&fine);
    assert_eq!(outputs.unreadable, 1);
    // The log only tells the steps.
    assert_eq!(
        files(&outputs),
        [("broken.md", true, false), ("fine.md", true, false)]
    );
    let of_broken = outputs.files.iter().find(|file| file.path == "broken.md");
    assert_eq!(of_broken.unwrap().origin.step, None);
}

#[test]
fn a_turn_that_cannot_be_read_hides_no_other() {
    let fixture = Fixture::new();
    let id = fixture.conversation("alone");
    for path in ["one.txt", "two.txt"] {
        fixture.turn(&id, vec![write_call(path, "x")]);
    }
    let checkpoints = fixture.runtime.list_conversation_checkpoints(&id).unwrap();
    let broken = checkpoints
        .iter()
        .find(|turn| turn.files.contains(&"one.txt".to_owned()));
    let turns = fixture.home.path().join("checkpoints");
    let manifest = turns
        .join(fixture.session(&id))
        .join(&broken.unwrap().turn_id)
        .join("manifest.json");
    std::fs::write(manifest, "{").unwrap();
    let outputs = fixture.read(&id);
    assert_eq!(files(&outputs), [("two.txt", true, false)]);
    assert_eq!(outputs.unreadable, 1);
}

impl Fixture {
    fn regenerate(&self, conversation: &ConversationId, replies: Vec<Reply>) {
        let mut replies = replies.into_iter();
        self.adapter
            .set_script(move |_| replies.next().unwrap_or_else(|| text("done")));
        self.runtime.regenerate_last_reply(conversation).unwrap();
    }

    fn git(&self, args: &[&str]) {
        let author = ["-c", "user.name=a", "-c", "user.email=a@example.test"];
        let done = Command::new("git")
            .args(author)
            .args(args)
            .current_dir(self.workspace.path())
            .output();
        assert!(done.unwrap().status.success(), "git {args:?}");
    }
}

#[test]
fn what_a_replaced_answer_left_stays_listed_without_its_step() {
    let fixture = Fixture::new();
    let id = fixture.conversation("alone");
    fixture.turn(&id, vec![write_call("base.txt", "x")]);
    fixture.turn(
        &id,
        vec![
            write_call("report.md", "1"),
            write_call("build/told.html", "x"),
            browser_call("open", "observe"),
            browser_call("shot", "screenshot"),
            shell_call("test", "./pytest 1 '1 failed in 0.1s'"),
        ],
    );
    fixture.regenerate(&id, vec![write_call("new.txt", "x")]);
    let outputs = fixture.read(&id);
    let all = [
        ("base.txt", true, false),
        ("build/told.html", true, false),
        ("new.txt", true, false),
        ("report.md", true, false),
    ];
    assert_eq!(files(&outputs), all);
    for file in &outputs.files {
        let is_shown = ["base.txt", "new.txt"].contains(&&*file.path);
        assert_eq!(file.origin.step.is_some(), is_shown, "{}", file.path);
    }
    assert_eq!(outputs.screenshots.len(), 1);
    assert_eq!(outputs.screenshots[0].origin.step, None);
    assert_eq!(outputs.tests.len(), 1);
    assert_eq!(outputs.tests[0].origin.step, None);

    let is_new = |outputs: &TaskOutputs| {
        let report = outputs.files.iter().find(|file| file.path == "report.md");
        report.expect("it is still there").is_new
    };
    fixture.regenerate(&id, vec![write_call("report.md", "2")]);
    let outputs = fixture.read(&id);
    assert!(is_new(&outputs));
    fixture.regenerate(&id, vec![write_call("report.md", "2")]);
    assert!(is_new(&fixture.read(&id)));

    let edited = fixture
        .runtime
        .edit_and_resend_user_message(&id, 0, "other");
    edited.unwrap();
    assert_eq!(files(&fixture.read(&id)), all);
}

#[test]
fn a_test_is_the_same_however_its_directory_is_told() {
    let fixture = Fixture::new();
    let id = fixture.conversation("alone");
    std::fs::create_dir(fixture.path("sub")).unwrap();
    std::fs::copy(fixture.path("pytest"), fixture.path("sub/pytest")).unwrap();
    let run = |id: &str, directory: serde_json::Value| {
        let input = json!({ "program": "./pytest", "args": ["code", "done"], "cwd": directory });
        tool_call(id, "terminal.exec", input)
    };
    fixture.turn(
        &id,
        vec![
            write_call("code", "1"),
            run("t1", json!(".")),
            write_call("code", "0"),
            run("t2", json!(null)),
            write_call("sub/code", "0"),
            run("t3", json!("sub")),
            write_call("sub/code", "1"),
            run("t4", json!("./sub/")),
        ],
    );
    let outputs = fixture.read(&id);
    let mut results: Vec<_> = outputs
        .tests
        .iter()
        .map(|test| (test.directory.as_deref(), test.check.outcome))
        .collect();
    results.sort_by_key(|(directory, _)| *directory);
    assert_eq!(
        results,
        [
            (None, CheckOutcome::Passed),
            (Some("sub"), CheckOutcome::Failed)
        ]
    );
}

#[test]
fn a_discarded_worktree_leaves_no_files_and_a_merged_one_does() {
    let fixture = Fixture::new();
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "-qm", "first"]);
    let id = fixture.conversation("tree");
    fixture
        .runtime
        .choose_conversation_workspace(&id, true)
        .unwrap();
    fixture.turn(
        &id,
        vec![write_call("a.txt", "tree\n"), write_call("b.txt", "tree\n")],
    );
    let workspaces = fixture.runtime.workspaces();
    let unfinished = workspaces.unfinished(&id).unwrap().unwrap();
    workspaces
        .remove(&id, WorktreeRemoval::Discard(unfinished))
        .unwrap();
    assert_eq!(files(&fixture.read(&id)), []);

    // The same as if one of them had been merged.
    std::fs::write(fixture.path("a.txt"), "tree\n").unwrap();
    assert_eq!(files(&fixture.read(&id)), [("a.txt", false, false)]);
}

#[test]
fn a_new_worktree_at_the_same_path_does_not_bring_back_discarded_files() {
    let fixture = Fixture::new();
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "-qm", "first"]);
    let id = fixture.conversation("tree");
    fixture
        .runtime
        .choose_conversation_workspace(&id, true)
        .unwrap();
    let workspaces = fixture.runtime.workspaces();
    let discard = || {
        let unfinished = workspaces.unfinished(&id).unwrap().unwrap();
        workspaces
            .remove(&id, WorktreeRemoval::Discard(unfinished))
            .unwrap();
    };
    let directory = || {
        let left = fixture.read(&id).files.remove(0);
        left.location.parent().unwrap().to_path_buf()
    };
    let write = |paths: &[&str]| {
        let calls = paths.iter().map(|path| write_call(path, "tree\n"));
        fixture.turn(&id, calls.collect());
    };

    write(&["a.txt", "b.txt", "c.txt"]);
    let first = directory();
    discard();
    write(&["b.txt", "other.txt"]);
    assert_eq!(directory(), first);
    let left = [("b.txt", true, false), ("other.txt", true, false)];
    assert_eq!(files(&fixture.read(&id)), left);

    // Work of the present worktree stays listed, whatever becomes of it.
    std::fs::write(first.join("b.txt"), "by hand\n").unwrap();
    std::fs::remove_file(first.join("other.txt")).unwrap();
    let left = [("b.txt", true, false), ("other.txt", true, true)];
    assert_eq!(files(&fixture.read(&id)), left);

    // As if this one had been merged before the worktree was made anew.
    discard();
    std::fs::write(fixture.path("a.txt"), "tree\n").unwrap();
    fixture.git(&["commit", "-qam", "second"]);
    write(&["last.txt"]);
    assert_eq!(directory(), first);
    let left = [("a.txt", false, false), ("last.txt", true, false)];
    assert_eq!(files(&fixture.read(&id)), left);
}

#[test]
fn a_file_stays_new_when_an_older_conversation_changes_it() {
    let fixture = Fixture::new();
    let [older, younger] = ["older", "younger"].map(|title| fixture.conversation(title));
    fixture.turn(&younger, vec![write_call("made.txt", "1")]);
    fixture.turn(&older, vec![write_call("made.txt", "2")]);
    fixture.task_of(&[&older, &younger]);
    let outputs = fixture.read(&older);
    assert_eq!(files(&outputs), [("made.txt", true, false)]);
    assert_eq!(outputs.files[0].origin.conversation_id, older);
}

#[test]
fn a_turn_that_only_took_a_screenshot_has_a_result() {
    let fixture = Fixture::new();
    let id = fixture.conversation("alone");
    fixture.turn(
        &id,
        vec![
            browser_call("open", "observe"),
            browser_call("shot", "screenshot"),
        ],
    );
    fixture.turn(&id, vec![browser_call("look", "observe")]);
    let summaries = || fixture.runtime.turn_summaries(&id).unwrap();
    let first = summaries().pop_first().unwrap();
    assert!(first.1.took_screenshot && !first.1.ran_commands);
    assert_eq!(summaries().len(), 1, "only the turn that took it");

    fixture.turn(
        &id,
        vec![
            browser_call("again", "screenshot"),
            shell_call("say", "echo done"),
        ],
    );
    let mut later = summaries();
    later.remove(&first.0);
    let (_, both) = later.pop_first().unwrap();
    assert!(both.took_screenshot && both.ran_commands && both.checks.is_empty());
}
