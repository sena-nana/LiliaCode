use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use lilia_harness::LiliaMode;
use nana_ui::runtime::DocumentId;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::{QuitReason, QuitReply};

use super::*;
use crate::app::coding::Lanes;
use crate::messages::{CodingMsg, PendingConfirmAction, ShellMsg};
use crate::store::{
    ConversationStoreStoreFields, FilesStoreStoreFields, GitStoreStoreFields,
    LiveStreamStoreStoreFields, NewTaskDraftStoreFields, ProjectPageStoreStoreFields,
    ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab,
};

const SECOND: WindowId = WindowId(2);
const TIMEOUT: Duration = Duration::from_secs(60);

impl TaskExecutor {
    pub(in crate::app) fn hold(&self, task: Task) {
        self.submit(task);
    }

    pub(in crate::app) fn has_work(&self) -> bool {
        lock(&self.0).entries().next().is_some()
    }
}

struct Host {
    app: LiliaDesktopApp,
    documents: BTreeMap<WindowId, RuntimeDocument>,
    inbox: Receiver<(WindowId, DesktopMessage)>,
    outbox: Sender<(WindowId, DesktopMessage)>,
    project: String,
    repo: tempfile::TempDir,
    _home: tempfile::TempDir,
}

impl Host {
    /// Windows showing a git project, with a message queue in place of the native event loop.
    fn open(windows: &[WindowId]) -> Self {
        let home = tempfile::tempdir().expect("home");
        let repo = tempfile::tempdir().expect("repo");
        std::fs::write(repo.path().join("a.txt"), "one\n").expect("write a.txt");
        let runtime = crate::tests::open_runtime(home.path(), LiliaMode::Code).expect("open");
        let project = runtime
            .create_project("tasks", Some(&repo.path().display().to_string()))
            .expect("create project")
            .id
            .as_str()
            .to_owned();
        let (outbox, inbox) = channel();
        let mut host = Self {
            app: LiliaDesktopApp::from_harness(runtime).expect("app"),
            documents: BTreeMap::new(),
            inbox,
            outbox,
            project,
            repo,
            _home: home,
        };
        for args in [
            &["init"][..],
            &["config", "user.email", "test@lilia.dev"],
            &["config", "user.name", "Lilia Test"],
        ] {
            host.git(args);
        }
        for &window in windows {
            host.open_window(window);
        }
        host
    }

    fn open_window(&mut self, window: WindowId) {
        let id = DocumentId::new(7_000 + window.0).expect("document id");
        let mut document = crate::tests::open_document(id);
        self.app
            .mount_window(window, document.context_mut(), id)
            .expect("mount");
        self.documents.insert(window, document);
        let shell = self.store(window).shell();
        shell.active_project_id().set(self.project.clone());
        let outbox = self.outbox.clone();
        self.app.tasks.attach(window, move |message| {
            let _ = outbox.send((window, message));
        });
    }

    fn git(&self, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(self.repo.path())
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).expect("utf8")
    }

    fn store(&self, window: WindowId) -> Store<WorkbenchStore> {
        self.app.windows[&window].store
    }

    fn send(&mut self, window: WindowId, message: impl Into<DesktopMessage>) {
        let Some(document) = self.documents.get_mut(&window) else {
            return;
        };
        self.app
            .process_desktop_message(window, document.context_mut(), None, message.into())
            .expect("message");
    }

    fn close(&mut self, window: WindowId) {
        self.documents.remove(&window);
        nana_ui::ApplicationState::window_closed(&mut self.app, window);
    }

    /// Handles messages until no task is left, returning them for inspection.
    fn settle(&mut self) -> Vec<(WindowId, String)> {
        let mut seen = Vec::new();
        while lock(&self.app.tasks.0).entries().next().is_some() {
            let (window, message) = self.inbox.recv_timeout(TIMEOUT).expect("task message");
            seen.push((window, format!("{message:?}")));
            self.send(window, message);
        }
        seen
    }

    fn submit(&self, task: Task) {
        self.app.tasks.submit(task);
    }

    fn toast(&self, window: WindowId) -> String {
        self.store(window).shell().toast_message().get_untracked()
    }

    fn staged(&self, window: WindowId) -> bool {
        let git = self.store(window).tools().git();
        git.git_entries()
            .get_untracked()
            .iter()
            .any(|entry| entry.bucket == "Staged" && entry.path == "a.txt")
    }
}

/// Work that reports it started and then waits for `release`.
fn gated(
    outcome: impl FnOnce() -> TaskOutcome + Send + 'static,
) -> (
    impl FnOnce(&CancelToken) -> TaskOutcome + Send + 'static,
    Receiver<()>,
    Sender<()>,
) {
    let (started_tx, started) = channel();
    let (release, gate) = channel();
    let work = move |_: &CancelToken| {
        started_tx.send(()).expect("started");
        gate.recv_timeout(TIMEOUT).expect("release");
        outcome()
    };
    (work, started, release)
}

fn focus(value: &str) -> TaskOutcome {
    TaskOutcome::done(CodingMsg::SetFilesSidebarMode(match value {
        "old" => "old",
        _ => "new",
    }))
}

#[test]
fn replaced_result_never_reaches_the_window() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let key = || TaskKey::window(WindowId::PRIMARY, "test.read");
    let (work, started, release) = gated(|| focus("old"));
    host.submit(Task::new(
        WindowId::PRIMARY,
        key(),
        Policy::ReplacePrevious,
        work,
    ));
    started.recv_timeout(TIMEOUT).expect("old started");
    host.submit(Task::new(
        WindowId::PRIMARY,
        key(),
        Policy::ReplacePrevious,
        |_| focus("new"),
    ));
    let mode = |host: &Host| {
        let files = host.store(WindowId::PRIMARY).tools().files();
        files.files_sidebar_mode().get_untracked()
    };
    let (window, message) = host.inbox.recv_timeout(TIMEOUT).expect("new finished");
    host.send(window, message);
    assert_eq!(mode(&host), "new");
    release.send(()).expect("release old");
    host.settle();
    assert_eq!(mode(&host), "new");
}

#[test]
fn result_replaced_after_finishing_is_still_dropped() {
    let host = Host::open(&[WindowId::PRIMARY]);
    let key = TaskKey::window(WindowId::PRIMARY, "test.read");
    host.submit(Task::new(
        WindowId::PRIMARY,
        key.clone(),
        Policy::ReplacePrevious,
        |_| focus("old"),
    ));
    host.inbox.recv_timeout(TIMEOUT).expect("finished");
    host.app.tasks.supersede(&key);
    let finished = host.app.tasks.pop_finished(WindowId::PRIMARY);
    assert_eq!(finished.expect("result").entry.token.state(), SUPERSEDED);
}

#[test]
fn a_window_showing_another_project_ignores_the_old_projects_result() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let key = TaskKey::window(WindowId::PRIMARY, "test.read").viewing(&host.project);
    host.submit(Task::new(
        WindowId::PRIMARY,
        key,
        Policy::ReplacePrevious,
        |_| TaskOutcome::failed(HarnessError::Agent(String::from("旧项目的错误"))),
    ));
    let shell = host.store(WindowId::PRIMARY).shell();
    shell.active_project_id().set(String::from("other"));
    host.settle();
    assert!(!host.toast(WindowId::PRIMARY).contains("旧项目的错误"));
}

#[test]
fn writes_to_one_repository_run_one_at_a_time_in_order() {
    let host = Host::open(&[WindowId::PRIMARY]);
    let (log_tx, log) = channel();
    let (first, started, release) = gated(TaskOutcome::default);
    let repo = PathBuf::from("/repo/.git");
    let write = |project: &str, work: Box<dyn FnOnce(&CancelToken) -> TaskOutcome + Send>| {
        let key = TaskKey::project(project, "git.index").exclusive_on(repo.clone());
        Task::new(WindowId::PRIMARY, key, Policy::Queue, work)
    };
    let step = |name: &'static str| {
        let log = log_tx.clone();
        move |_: &CancelToken| {
            log.send(name).expect("log");
            TaskOutcome::default()
        }
    };
    let finish_first = log_tx.clone();
    host.submit(write(
        "a",
        Box::new(move |token| {
            let outcome = first(token);
            finish_first.send("push").expect("log");
            outcome
        }),
    ));
    started.recv_timeout(TIMEOUT).expect("push started");
    host.submit(write("a", Box::new(step("stage"))));
    host.submit(write("b", Box::new(step("commit"))));
    // Unrelated work is not held up by the queue.
    host.submit(Task::new(
        WindowId::PRIMARY,
        TaskKey::window(WindowId::PRIMARY, "test.read"),
        Policy::ReplacePrevious,
        step("read"),
    ));
    assert_eq!(log.recv_timeout(TIMEOUT), Ok("read"));
    release.send(()).expect("release push");
    let order: Vec<_> = (0..3).map(|_| log.recv_timeout(TIMEOUT)).collect();
    assert_eq!(order, [Ok("push"), Ok("stage"), Ok("commit")]);
}

#[test]
fn slow_tasks_leave_workers_free_and_keep_their_place_in_the_queue() {
    let executor = TaskExecutor::with_limits(2, 1);
    let (log_tx, log) = channel();
    let step = |name: &'static str| {
        let log = log_tx.clone();
        move |_: &CancelToken| {
            log.send(name).expect("log");
            TaskOutcome::default()
        }
    };
    let write = |project: &str, work: Box<dyn FnOnce(&CancelToken) -> TaskOutcome + Send>| {
        let key = TaskKey::project(project, "git.index");
        Task::new(WindowId::PRIMARY, key, Policy::Queue, work)
    };
    let (transfer, started, release) = gated(TaskOutcome::default);
    executor.submit(write("a", Box::new(transfer)).slow(true));
    started.recv_timeout(TIMEOUT).expect("transfer started");
    executor.submit(write("b", Box::new(step("b push"))).slow(true));
    executor.submit(write("b", Box::new(step("b stage"))));
    executor.submit(write("c", Box::new(step("c stage"))));
    assert_eq!(log.recv_timeout(TIMEOUT), Ok("c stage"));
    release.send(()).expect("release transfer");
    assert_eq!(log.recv_timeout(TIMEOUT), Ok("b push"));
    assert_eq!(log.recv_timeout(TIMEOUT), Ok("b stage"));
}

#[test]
fn a_repeated_request_is_ignored_until_the_first_one_ends() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let key = || TaskKey::project("p", "test.generate");
    let (ran_tx, ran) = channel();
    let (work, started, release) = gated(TaskOutcome::default);
    host.submit(Task::new(WindowId::PRIMARY, key(), Policy::IgnoreNew, work));
    started.recv_timeout(TIMEOUT).expect("started");
    let again = |name: &'static str| {
        let ran = ran_tx.clone();
        Task::new(WindowId::PRIMARY, key(), Policy::IgnoreNew, move |_| {
            ran.send(name).expect("ran");
            TaskOutcome::default()
        })
    };
    host.submit(again("ignored"));
    release.send(()).expect("release");
    host.settle();
    host.submit(again("accepted"));
    host.settle();
    assert_eq!(ran.try_iter().collect::<Vec<_>>(), ["accepted"]);
}

#[test]
fn a_panicking_task_is_reported_and_frees_its_key() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let project = host.project.clone();
    let key = move || TaskKey::project(&project, "git.index");
    let (after_tx, after) = channel();
    host.submit(
        Task::new(WindowId::PRIMARY, key(), Policy::Queue, |_| {
            panic!("expected by the test")
        })
        .after(move |_, handled| after_tx.send(handled).expect("after")),
    );
    host.settle();
    assert_eq!(
        host.toast(WindowId::PRIMARY),
        "agent error: 操作意外中断，请重试"
    );
    assert_eq!(after.try_recv(), Ok(false));

    host.submit(Task::new(WindowId::PRIMARY, key(), Policy::Queue, |_| {
        focus("new")
    }));
    assert!(!host.settle().is_empty());
}

#[test]
fn closing_a_window_cancels_its_reads_and_refreshes_others_after_its_write() {
    let mut host = Host::open(&[WindowId::PRIMARY, SECOND]);
    let (read, read_started, release_read) = gated(|| focus("old"));
    let (observed_tx, observed) = channel();
    host.submit(Task::new(
        SECOND,
        TaskKey::window(SECOND, "test.read"),
        Policy::ReplacePrevious,
        move |token| {
            let outcome = read(token);
            observed_tx.send(token.is_cancelled()).expect("observed");
            outcome
        },
    ));
    read_started.recv_timeout(TIMEOUT).expect("read started");
    // Holds the repository so that the write is still queued when its window closes.
    let key = TaskKey::project(&host.project, "git.index").exclusive_on(
        host.repo
            .path()
            .join(".git")
            .canonicalize()
            .expect("git dir"),
    );
    let (busy, busy_started, release_busy) = gated(TaskOutcome::default);
    host.submit(Task::new(WindowId::PRIMARY, key, Policy::Queue, busy));
    busy_started.recv_timeout(TIMEOUT).expect("busy started");
    host.send(SECOND, CodingMsg::GitStageFile(String::from("a.txt")));

    host.close(SECOND);
    release_read.send(()).expect("release read");
    assert_eq!(observed.recv_timeout(TIMEOUT), Ok(true));
    assert_eq!(host.git(&["diff", "--cached", "--name-only"]), "");
    release_busy.send(()).expect("release busy");
    let seen = host.settle();
    // The refresh request is dispatched while settling, so finish the read it starts.
    while let Ok((window, message)) = host.inbox.try_recv() {
        host.send(window, message);
    }
    host.settle();

    assert!(seen.iter().all(|(window, _)| *window == WindowId::PRIMARY));
    assert_eq!(host.git(&["diff", "--cached", "--name-only"]), "a.txt\n");
    assert!(host.staged(WindowId::PRIMARY));
    assert!(!host.toast(WindowId::PRIMARY).contains("已暂存文件"));
}

#[test]
fn deleting_a_project_cancels_its_unstarted_and_running_tasks() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let key = TaskKey::project(&host.project, "git.index");
    let (work, started, release) = gated(|| focus("old"));
    let (after_tx, after) = channel();
    let after_running = after_tx.clone();
    host.submit(
        Task::new(WindowId::PRIMARY, key.clone(), Policy::Queue, work)
            .after(move |_, handled| after_running.send(("running", handled)).expect("after")),
    );
    started.recv_timeout(TIMEOUT).expect("started");
    host.submit(
        Task::new(WindowId::PRIMARY, key, Policy::Queue, |_| {
            unreachable!("cancelled before it started")
        })
        .after(move |_, handled| after_tx.send(("queued", handled)).expect("after")),
    );
    host.send(
        WindowId::PRIMARY,
        ShellMsg::RequestConfirm(PendingConfirmAction::DeleteProject(host.project.clone())),
    );
    host.send(WindowId::PRIMARY, ShellMsg::ConfirmPendingAction);
    release.send(()).expect("release");
    host.settle();
    assert_eq!(
        after.try_iter().collect::<Vec<_>>(),
        [("running", false), ("queued", false)]
    );
    assert!(!host.toast(WindowId::PRIMARY).contains("意外中断"));
}

#[test]
fn stage_then_commit_run_in_the_background_and_update_the_window() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    host.store(WindowId::PRIMARY)
        .tools()
        .git()
        .draft_commit_message()
        .set(String::from("first"));
    host.send(
        WindowId::PRIMARY,
        CodingMsg::GitStageFile(String::from("a.txt")),
    );
    host.send(WindowId::PRIMARY, CodingMsg::GitCommitChanges);
    host.settle();
    assert_eq!(host.git(&["log", "--pretty=%s"]), "first\n");
    assert!(host.toast(WindowId::PRIMARY).starts_with("提交成功"));
    assert!(!host.staged(WindowId::PRIMARY));

    // Nothing is left to commit: the failure is reported and the draft kept.
    let draft = host
        .store(WindowId::PRIMARY)
        .tools()
        .git()
        .draft_commit_message();
    assert_eq!(draft.get_untracked(), "");
    draft.set(String::from("second"));
    host.send(WindowId::PRIMARY, CodingMsg::GitCommitChanges);
    host.settle();
    assert_eq!(
        host.store(WindowId::PRIMARY)
            .shell()
            .toast_tone()
            .get_untracked(),
        "danger"
    );
    let git = host.store(WindowId::PRIMARY).tools().git();
    assert_eq!(git.draft_commit_message().get_untracked(), "second");
}

#[test]
fn staging_does_not_wait_for_a_fetch_but_a_second_fetch_does() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let git_dir = host.repo.path().join(".git");
    let key = TaskKey::project(&host.project, "git.fetch")
        .exclusive_on(git_dir.canonicalize().expect("git dir"));
    let (fetch, started, release) = gated(TaskOutcome::default);
    host.submit(Task::new(WindowId::PRIMARY, key, Policy::Queue, fetch).slow(true));
    started.recv_timeout(TIMEOUT).expect("fetch started");
    host.send(WindowId::PRIMARY, CodingMsg::GitFetch);
    host.send(
        WindowId::PRIMARY,
        CodingMsg::GitStageFile(String::from("a.txt")),
    );
    while !host.staged(WindowId::PRIMARY) {
        let (window, message) = host.inbox.recv_timeout(TIMEOUT).expect("stage finished");
        host.send(window, message);
    }
    assert!(host.toast(WindowId::PRIMARY).starts_with("已暂存文件"));
    assert_eq!(lock(&host.app.tasks.0).pending.len(), 1);

    release.send(()).expect("release fetch");
    host.settle();
    assert!(
        host.toast(WindowId::PRIMARY)
            .starts_with("拉取远端索引完成")
    );
    assert!(host.staged(WindowId::PRIMARY));
}

/// Commits 40 numbered lines, then edits three of them far enough apart for three hunks.
fn three_hunks(host: &mut Host) {
    let lines: Vec<String> = (1..=40).map(|n| format!("line {n}")).collect();
    let path = host.repo.path().join("a.txt");
    std::fs::write(&path, lines.join("\n") + "\n").expect("write");
    host.git(&["add", "."]);
    host.git(&["commit", "-m", "base"]);
    let mut edited = lines;
    // The first edit adds a line, so that staging it moves the others.
    edited[0] = String::from("first\nadded");
    edited[19] = String::from("second");
    edited[38] = String::from("third");
    std::fs::write(path, edited.join("\n") + "\n").expect("edit");
    host.send(WindowId::PRIMARY, CodingMsg::RefreshDiff);
    host.settle();
}

/// Keeps index writes of the repository waiting until `release`.
fn hold_index(host: &Host) -> Sender<()> {
    let git_dir = host.repo.path().join(".git");
    let key = TaskKey::project(&host.project, "git.index")
        .exclusive_on(git_dir.canonicalize().expect("git dir"));
    let (work, started, release) = gated(TaskOutcome::default);
    host.submit(Task::new(WindowId::PRIMARY, key, Policy::Queue, work));
    started.recv_timeout(TIMEOUT).expect("held");
    release
}

fn confirm(host: &mut Host, action: PendingConfirmAction) {
    host.send(WindowId::PRIMARY, ShellMsg::RequestConfirm(action));
    host.send(WindowId::PRIMARY, ShellMsg::ConfirmPendingAction);
}

#[test]
fn a_queued_revert_hits_the_hunk_the_user_saw_after_an_earlier_one_was_staged() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    three_hunks(&mut host);
    let release = hold_index(&host);
    host.send(
        WindowId::PRIMARY,
        CodingMsg::GitStageHunk {
            path: String::from("a.txt"),
            hunk_index: 0,
        },
    );
    confirm(
        &mut host,
        PendingConfirmAction::GitRevertHunk {
            path: String::from("a.txt"),
            hunk_index: 1,
        },
    );
    release.send(()).expect("release");
    host.settle();
    let staged = host.git(&["show", ":a.txt"]);
    assert!(staged.starts_with("first\nadded\n") && !staged.contains("second"));
    let text = std::fs::read_to_string(host.repo.path().join("a.txt")).expect("read");
    assert!(text.contains("line 20\n") && !text.contains("second"));
    assert!(text.contains("third"));
}

#[test]
fn a_queued_hunk_write_is_refused_when_the_hunk_changed_meanwhile() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    three_hunks(&mut host);
    let release = hold_index(&host);
    confirm(
        &mut host,
        PendingConfirmAction::GitRevertHunk {
            path: String::from("a.txt"),
            hunk_index: 1,
        },
    );
    let path = host.repo.path().join("a.txt");
    let newer = std::fs::read_to_string(&path)
        .expect("read")
        .replace("second", "newer");
    std::fs::write(&path, &newer).expect("save");
    release.send(()).expect("release");
    host.settle();
    assert_eq!(std::fs::read_to_string(path).expect("read"), newer);
    assert_eq!(
        host.store(WindowId::PRIMARY)
            .shell()
            .toast_tone()
            .get_untracked(),
        "danger"
    );
}

#[test]
fn queued_stash_drops_remove_the_entries_the_user_saw() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    three_hunks(&mut host);
    host.git(&["checkout", "--", "a.txt"]);
    for name in ["oldest", "middle", "newest"] {
        std::fs::write(host.repo.path().join("a.txt"), name).expect("write");
        host.git(&["stash", "push", "-m", name]);
    }
    host.send(WindowId::PRIMARY, CodingMsg::GitRefreshStashes);
    host.settle();
    let release = hold_index(&host);
    for target in ["0", "1"] {
        host.send(
            WindowId::PRIMARY,
            CodingMsg::RequestGitInlineConfirm {
                kind: String::from("drop_stash"),
                target: String::from(target),
            },
        );
        host.send(WindowId::PRIMARY, CodingMsg::ConfirmGitInlineAction);
    }
    release.send(()).expect("release");
    host.settle();
    let left = host.git(&["stash", "list", "--format=%s"]);
    assert_eq!(left.lines().count(), 1);
    assert!(left.contains("oldest"));
}

#[test]
fn discarding_a_file_is_refused_while_writes_wait_or_after_the_file_was_edited() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    three_hunks(&mut host);
    let path = host.repo.path().join("a.txt");
    let edited = std::fs::read_to_string(&path).expect("read");
    let action = || PendingConfirmAction::GitDiscardFile(String::from("a.txt"));

    let release = hold_index(&host);
    host.send(WindowId::PRIMARY, ShellMsg::RequestConfirm(action()));
    let document = host
        .documents
        .get_mut(&WindowId::PRIMARY)
        .expect("document");
    host.app
        .confirm_pending_action(WindowId::PRIMARY, document.context_mut())
        .expect_err("busy repository");
    release.send(()).expect("release");
    host.settle();
    assert_eq!(std::fs::read_to_string(&path).expect("read"), edited);

    host.send(WindowId::PRIMARY, ShellMsg::RequestConfirm(action()));
    let newer = edited + "saved while the dialog was open\n";
    std::fs::write(&path, &newer).expect("save");
    host.send(WindowId::PRIMARY, ShellMsg::ConfirmPendingAction);
    host.settle();
    assert_eq!(std::fs::read_to_string(&path).expect("read"), newer);

    host.send(WindowId::PRIMARY, CodingMsg::RefreshDiff);
    host.settle();
    confirm(&mut host, action());
    host.settle();
    assert_eq!(host.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_push_lets_staging_through_but_holds_back_commits_and_what_follows_them() {
    let executor = TaskExecutor::with_limits(4, 4);
    let (log_tx, log) = channel();
    let step = |name: &'static str| {
        let log = log_tx.clone();
        move |_: &CancelToken| {
            log.send(name).expect("log");
            TaskOutcome::default()
        }
    };
    let submit = |key: TaskKey, work: Box<dyn FnOnce(&CancelToken) -> TaskOutcome + Send>| {
        executor.submit(Task::new(WindowId::PRIMARY, key, Policy::Queue, work));
    };
    let (push, started, release) = gated(TaskOutcome::default);
    submit(Lanes::Refs.key("p"), Box::new(push));
    started.recv_timeout(TIMEOUT).expect("push started");
    submit(Lanes::Index.key("p"), Box::new(step("stage")));
    assert_eq!(log.recv_timeout(TIMEOUT), Ok("stage"));
    submit(Lanes::IndexAndRefs.key("p"), Box::new(step("commit")));
    submit(Lanes::Index.key("p"), Box::new(step("stage again")));
    release.send(()).expect("release");
    assert_eq!(log.recv_timeout(TIMEOUT), Ok("commit"));
    assert_eq!(log.recv_timeout(TIMEOUT), Ok("stage again"));
}

#[test]
fn one_finished_write_starts_every_task_it_was_holding_back() {
    let executor = TaskExecutor::with_limits(4, 4);
    let submit = |key: TaskKey, work: Box<dyn FnOnce(&CancelToken) -> TaskOutcome + Send>| {
        executor.submit(Task::new(WindowId::PRIMARY, key, Policy::Queue, work));
    };
    let (both, both_started, release_both) = gated(TaskOutcome::default);
    let (one, one_started, release_one) = gated(TaskOutcome::default);
    let (other, other_started, release_other) = gated(TaskOutcome::default);
    submit(TaskKey::project("p", "a").also("b"), Box::new(both));
    both_started.recv_timeout(TIMEOUT).expect("first started");
    submit(TaskKey::project("p", "a"), Box::new(one));
    submit(TaskKey::project("p", "b"), Box::new(other));
    // Let the workers that found nothing to do leave.
    while lock(&executor.0).workers > 1 {
        std::thread::yield_now();
    }
    release_both.send(()).expect("release");
    one_started.recv_timeout(TIMEOUT).expect("one runs");
    other_started
        .recv_timeout(TIMEOUT)
        .expect("the other runs too");
    release_one.send(()).expect("release");
    release_other.send(()).expect("release");
}

#[test]
fn unfinished_writes_ask_before_the_last_window_closes() {
    let mut host = Host::open(&[WindowId::PRIMARY, SECOND]);
    let release = hold_index(&host);
    let asks = |host: &mut Host, window: WindowId| {
        let cx = host.documents.get_mut(&window).map(|d| d.context_mut());
        host.app.window_has_active_work(window, cx.as_deref())
    };
    assert!(!asks(&mut host, WindowId::PRIMARY));
    host.close(SECOND);
    assert!(asks(&mut host, WindowId::PRIMARY));
    release.send(()).expect("release");
    host.settle();
    assert!(!asks(&mut host, WindowId::PRIMARY));
}

#[test]
fn queued_reading_lets_the_last_window_close_but_a_write_behind_it_does_not() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let asks = |host: &mut Host| {
        let cx = host.documents.get_mut(&WindowId::PRIMARY);
        let cx = cx.map(|document| document.context_mut());
        host.app
            .window_has_active_work(WindowId::PRIMARY, cx.as_deref())
    };
    let queued = |work: Work| {
        let key = TaskKey::project("p", "read and write");
        Task::new(WindowId::PRIMARY, key, Policy::Queue, work)
    };
    let (read, started, end_read) = gated(TaskOutcome::default);
    host.submit(queued(Box::new(read)).only_reads(true));
    started.recv_timeout(TIMEOUT).expect("reads");
    assert!(!asks(&mut host) && !host.app.tasks.is_saving());
    let (write, started, end_write) = gated(TaskOutcome::default);
    host.submit(queued(Box::new(write)));
    assert!(asks(&mut host) && host.app.tasks.is_saving());
    end_read.send(()).expect("release");
    started.recv_timeout(TIMEOUT).expect("writes");
    assert!(asks(&mut host));
    end_write.send(()).expect("release");
    host.settle();
    assert!(!asks(&mut host));
}

fn new_task_title(host: &Host, window: WindowId, title: &str) {
    let page = host.store(window).project_page();
    page.new_task().title().set(title.into());
}

fn asks(host: &Host, window: WindowId) -> bool {
    host.store(window).shell().confirm_open().get_untracked()
}

fn answer(
    host: &mut Host,
    window: WindowId,
    message: impl Into<DesktopMessage>,
) -> Vec<WindowCommand> {
    let cx = host.documents.get_mut(&window).unwrap().context_mut();
    let answer = host
        .app
        .process_desktop_message(window, cx, None, message.into());
    answer.expect("message")
}

#[test]
fn one_confirmed_close_does_not_let_the_next_window_close_unasked() {
    let mut host = Host::open(&[WindowId::PRIMARY, SECOND]);
    for window in [SECOND, WindowId::PRIMARY] {
        new_task_title(&host, window, "还没创建");
        ask_to_close(&mut host, window);
        let commands = answer(&mut host, window, ShellMsg::ConfirmPendingAction);
        assert_eq!(commands, [WindowCommand::Close(window)]);
        host.close(window);
    }
}

fn quit(host: &mut Host) {
    let main = host.documents.get_mut(&WindowId::PRIMARY).unwrap();
    let quit = crate::app::tray::TrayEvent::Quit;
    let commands = host
        .app
        .handle_tray_event(WindowId::PRIMARY, main.context_mut(), quit);
    assert_eq!(commands.unwrap(), []);
}

/// Waits for the next window told to close, with what it answered.
fn turn(host: &mut Host) -> (WindowId, Vec<WindowCommand>) {
    loop {
        let (window, message) = host.inbox.recv_timeout(TIMEOUT).expect("a window's turn");
        let is_turn = matches!(message, DesktopMessage::Shell(ShellMsg::CloseToQuit));
        let commands = answer(host, window, message);
        if is_turn {
            return (window, commands);
        }
    }
}

fn ask_to_close(host: &mut Host, window: WindowId) {
    let cx = host.documents.get_mut(&window).unwrap().context_mut();
    let update = host.app.handle_close_requested(window, Some(cx));
    assert_eq!(update.window_commands, []);
    assert!(asks(host, window));
}

fn has_project(host: &Host) -> bool {
    let projects = host.app.harness_read().list_projects().expect("projects");
    projects.iter().any(|p| p.id.as_str() == host.project)
}

#[test]
fn a_confirmation_only_answers_what_its_own_window_asked() {
    for project_first in [true, false] {
        for delete_answered_first in [true, false] {
            let mut host = Host::open(&[WindowId::PRIMARY, SECOND]);
            new_task_title(&host, SECOND, "还没创建");
            let delete = PendingConfirmAction::DeleteProject(host.project.clone());
            if project_first {
                host.send(WindowId::PRIMARY, ShellMsg::RequestConfirm(delete));
                ask_to_close(&mut host, SECOND);
            } else {
                ask_to_close(&mut host, SECOND);
                host.send(WindowId::PRIMARY, ShellMsg::RequestConfirm(delete));
            }

            if delete_answered_first {
                let commands = answer(&mut host, WindowId::PRIMARY, ShellMsg::ConfirmPendingAction);
                assert_eq!(commands, []);
                assert!(!has_project(&host));
                assert!(asks(&host, SECOND));
            }
            let commands = answer(&mut host, SECOND, ShellMsg::ConfirmPendingAction);
            assert_eq!(commands, [WindowCommand::Close(SECOND)]);
            if !delete_answered_first {
                assert!(has_project(&host));
                assert!(asks(&host, WindowId::PRIMARY));
            }
        }
    }
}

#[test]
fn closing_names_unsaved_files_of_projects_that_are_not_shown() {
    let main = WindowId::PRIMARY;
    let mut host = Host::open(&[main]);
    let elsewhere = tempfile::tempdir().expect("other project");
    let path = elsewhere.path().display().to_string();
    let other = host
        .app
        .harness_read()
        .create_project("另一个", Some(&path));
    let other = other.expect("project").id.as_str().to_owned();

    host.send(main, ShellMsg::SelectProject(host.project.clone()));
    host.send(main, CodingMsg::SelectWorkspaceFile("a.txt".into()));
    host.settle();
    let edited = String::from("edited\n");
    host.send(main, CodingMsg::ReplaceSelectedFileContent(edited.clone()));
    host.send(main, CodingMsg::MarkWorkspaceFileDirty);
    host.send(main, ShellMsg::SelectProject(other));
    host.settle();
    let files = host.store(main).tools().files();
    assert!(files.open_files().get_untracked().is_empty());

    ask_to_close(&mut host, main);
    let message = host.store(main).shell().confirm_message().get_untracked();
    assert!(message.contains("a.txt（tasks）"), "{message}");
    host.send(main, ShellMsg::CancelPendingAction);

    host.send(main, ShellMsg::SelectProject(host.project.clone()));
    host.settle();
    assert_eq!(files.selected_file_content().get_untracked(), edited);
    host.send(main, ShellMsg::SelectTab(WorkbenchTab::Files));
    host.send(main, CodingMsg::SaveWorkspaceFile);
    host.settle();
    let cx = host.documents.get_mut(&main).unwrap().context_mut();
    let update = host.app.handle_close_requested(main, Some(cx));
    assert_eq!(update.window_commands, [WindowCommand::Close(main)]);
}

fn edit(host: &mut Host, window: WindowId, content: &str) {
    host.send(window, CodingMsg::SelectWorkspaceFile("a.txt".into()));
    host.settle();
    host.send(
        window,
        CodingMsg::ReplaceSelectedFileContent(content.into()),
    );
    host.send(window, CodingMsg::MarkWorkspaceFileDirty);
}

#[test]
fn deleting_a_project_names_unsaved_files_of_every_window_and_forgets_them() {
    let main = WindowId::PRIMARY;
    let mut host = Host::open(&[main, SECOND]);
    let project = host.project.clone();
    for window in [main, SECOND] {
        host.send(window, ShellMsg::SelectProject(project.clone()));
    }
    host.settle();
    let delete = || ShellMsg::RequestConfirm(PendingConfirmAction::DeleteProject(project.clone()));
    let message = |host: &Host| host.store(main).shell().confirm_message().get_untracked();
    host.send(main, delete());
    assert!(!message(&host).contains("a.txt"));

    // Edited while the question is open: it is asked again instead of losing the edit.
    edit(&mut host, SECOND, "second\n");
    host.send(main, ShellMsg::ConfirmPendingAction);
    assert!(has_project(&host) && asks(&host, main));
    assert!(message(&host).contains("a.txt"));
    host.send(main, ShellMsg::CancelPendingAction);
    assert!(!host.app.unsaved_files_in(&project).is_empty());

    // The edit of the second window is stashed, so that only the stash knows it.
    let default = lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID;
    host.send(SECOND, ShellMsg::SelectProject(default.into()));
    host.settle();
    host.send(main, delete());
    assert!(message(&host).contains("a.txt"));
    host.send(main, ShellMsg::ConfirmPendingAction);
    host.settle();
    assert!(!has_project(&host));
    assert!(host.app.unsaved_files_in(&project).is_empty());
    let cx = host.documents.get_mut(&SECOND).unwrap().context_mut();
    let update = host.app.handle_close_requested(SECOND, Some(cx));
    assert_eq!(update.window_commands, [WindowCommand::Close(SECOND)]);
}

#[test]
fn canceling_another_question_does_not_stop_quitting() {
    let mut host = Host::open(&[WindowId::PRIMARY, SECOND]);
    new_task_title(&host, SECOND, "还没创建");
    let delete = PendingConfirmAction::DeleteProject(host.project.clone());
    host.send(WindowId::PRIMARY, ShellMsg::RequestConfirm(delete));
    quit(&mut host);
    assert_eq!(turn(&mut host).0, SECOND);
    assert!(asks(&host, SECOND));
    answer(&mut host, WindowId::PRIMARY, ShellMsg::CancelPendingAction);
    assert!(has_project(&host));

    let commands = answer(&mut host, SECOND, ShellMsg::ConfirmPendingAction);
    assert_eq!(commands, [WindowCommand::Close(SECOND)]);
    host.close(SECOND);
    let main = WindowId::PRIMARY;
    assert_eq!(turn(&mut host), (main, vec![WindowCommand::Close(main)]));
}

#[test]
fn a_window_opened_while_quitting_closes_before_the_main_one() {
    let main = WindowId::PRIMARY;
    for main_asks in [false, true] {
        let mut host = Host::open(&[main, SECOND]);
        if main_asks {
            host.close(SECOND);
            new_task_title(&host, main, "还没创建");
            let document = host.documents.get_mut(&main).unwrap();
            let quit = crate::app::tray::TrayEvent::Quit;
            let app = &mut host.app;
            let commands = app.handle_tray_event(main, document.context_mut(), quit);
            assert!(!commands.unwrap().contains(&WindowCommand::Close(main)));
            assert!(asks(&host, main));
            host.open_window(SECOND);
            assert_eq!(answer(&mut host, main, ShellMsg::ConfirmPendingAction), []);
        } else {
            quit(&mut host);
            assert_eq!(
                turn(&mut host),
                (SECOND, vec![WindowCommand::Close(SECOND)])
            );
            host.close(SECOND);
            host.open_window(SECOND);
            assert_eq!(turn(&mut host), (main, vec![]));
        }
        assert_eq!(
            turn(&mut host),
            (SECOND, vec![WindowCommand::Close(SECOND)])
        );
        host.close(SECOND);
        new_task_title(&host, main, "");
        assert_eq!(turn(&mut host), (main, vec![WindowCommand::Close(main)]));
    }
}

#[test]
fn quitting_asks_every_window_and_stops_when_the_user_cancels() {
    let mut host = Host::open(&[WindowId::PRIMARY, SECOND]);
    new_task_title(&host, SECOND, "还没创建");
    new_task_title(&host, WindowId::PRIMARY, "也没创建");

    quit(&mut host);
    assert_eq!(turn(&mut host).0, SECOND);
    assert!(asks(&host, SECOND) && !asks(&host, WindowId::PRIMARY));
    answer(&mut host, SECOND, ShellMsg::CancelPendingAction);
    assert!(host.app.ui.quitting.is_none());

    quit(&mut host);
    assert_eq!(turn(&mut host).0, SECOND);
    let commands = answer(&mut host, SECOND, ShellMsg::ConfirmPendingAction);
    assert_eq!(commands, [WindowCommand::Close(SECOND)]);
    host.close(SECOND);
    assert_eq!(turn(&mut host).0, WindowId::PRIMARY);
    assert!(asks(&host, WindowId::PRIMARY));
    let commands = answer(&mut host, WindowId::PRIMARY, ShellMsg::ConfirmPendingAction);
    assert_eq!(commands, [WindowCommand::Close(WindowId::PRIMARY)]);
}

fn request_quit(host: &mut Host, reason: QuitReason) -> QuitReply {
    let windows = contexts(&mut host.documents);
    host.app.begin_quit(reason, windows);
    host.app.quit_answer()
}

fn contexts(
    documents: &mut BTreeMap<WindowId, RuntimeDocument>,
) -> impl Iterator<Item = (WindowId, &mut nana_ui::runtime::AppContext)> {
    let documents = documents.iter_mut();
    documents.map(|(id, document)| (*id, document.context_mut()))
}

fn is_called_off(reply: &QuitReply) -> bool {
    matches!(reply, QuitReply::Cancel { .. })
}

#[test]
fn a_quit_of_the_system_goes_the_way_of_the_tray_and_can_be_canceled() {
    let main = WindowId::PRIMARY;
    let mut host = Host::open(&[main, SECOND]);
    new_task_title(&host, SECOND, "还没创建");
    new_task_title(&host, main, "也没创建");
    for _ in 0..2 {
        assert!(is_called_off(&request_quit(&mut host, QuitReason::User)));
        assert_eq!(turn(&mut host).0, SECOND);
        assert!(asks(&host, SECOND) && !asks(&host, main));
    }
    answer(&mut host, SECOND, ShellMsg::CancelPendingAction);
    assert!(!asks(&host, SECOND));

    quit(&mut host);
    assert_eq!(turn(&mut host).0, SECOND);
    let commands = answer(&mut host, SECOND, ShellMsg::ConfirmPendingAction);
    assert_eq!(commands, [WindowCommand::Close(SECOND)]);
    host.close(SECOND);
    let (window, commands) = turn(&mut host);
    assert_eq!(window, main);
    assert!(commands.contains(&WindowCommand::Focus(main)));
    let commands = answer(&mut host, main, ShellMsg::ConfirmPendingAction);
    assert_eq!(commands, [WindowCommand::Close(main)]);
}

#[test]
fn a_quit_asks_in_a_window_that_was_hidden_in_the_tray() {
    let main = WindowId::PRIMARY;
    for reason in [QuitReason::User, QuitReason::SessionEnd] {
        let mut host = Host::open(&[main]);
        host.send(main, ShellMsg::SelectProject(host.project.clone()));
        edit(&mut host, main, "edited\n");
        let cx = host.documents.get_mut(&main).unwrap().context_mut();
        let hide = crate::app::tray::TrayEvent::HideWindow;
        host.app.handle_tray_event(main, cx, hide).expect("hide");

        assert!(is_called_off(&request_quit(&mut host, reason)));
        let (_, commands) = turn(&mut host);
        let shown = WindowCommand::SetMinimized {
            id: main,
            minimized: false,
        };
        assert!(commands.contains(&shown) && commands.contains(&WindowCommand::Focus(main)));
        assert!(!host.app.ui.hidden_windows.contains(&main));
        let message = host.store(main).shell().confirm_message().get_untracked();
        assert!(message.contains("a.txt"), "{message}");

        answer(&mut host, main, ShellMsg::CancelPendingAction);
        host.send(main, ShellMsg::SelectTab(WorkbenchTab::Files));
        host.send(main, CodingMsg::SaveWorkspaceFile);
        host.settle();
        let saved = std::fs::read_to_string(host.repo.path().join("a.txt")).expect("a.txt");
        assert_eq!(saved, "edited\n");
        let reply = request_quit(&mut host, QuitReason::SessionEnd);
        assert_eq!(reply, QuitReply::Proceed);
    }
}

#[test]
fn the_end_of_the_session_asks_only_where_a_file_is_unsaved() {
    let main = WindowId::PRIMARY;
    let mut host = Host::open(&[main, SECOND]);
    host.send(main, ShellMsg::SelectProject(host.project.clone()));
    edit(&mut host, main, "edited\n");
    for cancels in [true, false] {
        let reply = request_quit(&mut host, QuitReason::SessionEnd);
        assert!(is_called_off(&reply));
        let (window, commands) = turn(&mut host);
        assert_eq!(window, main);
        assert!(!commands.contains(&WindowCommand::Close(main)));
        assert!(asks(&host, main) && !asks(&host, SECOND));
        if cancels {
            answer(&mut host, main, ShellMsg::CancelPendingAction);
        }
    }

    assert_eq!(answer(&mut host, main, ShellMsg::ConfirmPendingAction), []);
    assert_eq!(
        turn(&mut host),
        (SECOND, vec![WindowCommand::Close(SECOND)])
    );
    host.close(SECOND);
    assert_eq!(turn(&mut host), (main, vec![WindowCommand::Close(main)]));
}

#[test]
fn the_end_of_the_session_waits_for_writes_but_for_no_agent_or_transfer() {
    let main = WindowId::PRIMARY;
    let mut host = Host::open(&[main, SECOND]);
    let live = host.store(SECOND).conversation().live();
    live.generating_conversation_ids()
        .update(|ids| ids.extend(["running".to_owned()]));
    let (work, started, end_transfer) = gated(TaskOutcome::default);
    let key = TaskKey::project(&host.project, "git.fetch");
    host.submit(Task::new(main, key, Policy::Queue, work).transfer(true));
    started.recv_timeout(TIMEOUT).expect("transfer");
    let end_write = hold_index(&host);

    let reply = request_quit(&mut host, QuitReason::SessionEnd);
    assert!(matches!(reply, QuitReply::Later { .. }));
    end_write.send(()).expect("release");
    while host.app.tasks.is_saving() {
        std::thread::sleep(Duration::from_millis(1));
    }
    host.app.save_before_quit(contexts(&mut host.documents));
    assert_eq!(host.app.quit_answer(), QuitReply::Proceed);
    assert!(!asks(&host, SECOND));
    let key = TaskKey::project(&host.project, "git.index").also("git.fetch");
    host.submit(Task::new(main, key, Policy::Queue, |_| {
        TaskOutcome::default()
    }));
    let reply = request_quit(&mut host, QuitReason::SessionEnd);
    assert_eq!(reply, QuitReply::Proceed);

    assert!(is_called_off(&request_quit(&mut host, QuitReason::User)));
    assert_eq!(turn(&mut host).0, SECOND);
    assert!(asks(&host, SECOND));
    end_transfer.send(()).expect("release");
}

#[test]
fn a_draft_typed_while_committing_is_kept() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    host.git(&["add", "."]);
    let draft = host
        .store(WindowId::PRIMARY)
        .tools()
        .git()
        .draft_commit_message();
    draft.set(String::from("first"));
    let release = hold_index(&host);
    host.send(WindowId::PRIMARY, CodingMsg::GitCommitChanges);
    draft.set(String::from("next"));
    release.send(()).expect("release");
    host.settle();
    assert_eq!(host.git(&["log", "--pretty=%s"]), "first\n");
    assert_eq!(draft.get_untracked(), "next");
}

#[test]
fn generating_a_commit_message_ends_even_if_its_project_is_no_longer_shown() {
    for delete in [false, true] {
        let mut host = Host::open(&[WindowId::PRIMARY]);
        let generating = host
            .store(WindowId::PRIMARY)
            .tools()
            .git()
            .git_commit_generating();
        // Nothing changed yet, so no model is asked and the task ends with an error.
        host.git(&["add", "."]);
        host.git(&["commit", "-m", "base"]);
        host.send(WindowId::PRIMARY, CodingMsg::GitGenerateCommitMessage);
        assert!(generating.get_untracked());
        if delete {
            let project = host.project.clone();
            confirm(&mut host, PendingConfirmAction::DeleteProject(project));
        } else {
            let shell = host.store(WindowId::PRIMARY).shell();
            shell.active_project_id().set(String::from("other"));
        }
        host.settle();
        assert!(!generating.get_untracked());
    }
}

#[test]
fn a_write_replaces_a_refresh_that_started_before_it_with_a_new_one() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let project = host.project.clone();
    let key = TaskKey::window(WindowId::PRIMARY, "git.refresh").viewing(&project);
    let (stale, started, release) = gated(move || {
        TaskOutcome::done(CodingMsg::GitStateRefreshed {
            project_id: project,
            result: Err(String::from("stale")),
        })
    });
    host.submit(Task::new(
        WindowId::PRIMARY,
        key,
        Policy::ReplacePrevious,
        stale,
    ));
    started.recv_timeout(TIMEOUT).expect("refresh started");
    host.send(
        WindowId::PRIMARY,
        CodingMsg::GitStageFile(String::from("a.txt")),
    );
    while !host.staged(WindowId::PRIMARY) {
        let (window, message) = host.inbox.recv_timeout(TIMEOUT).expect("stage finished");
        host.send(window, message);
    }
    let (window, message) = host.inbox.recv_timeout(TIMEOUT).expect("refresh request");
    assert!(matches!(
        message,
        DesktopMessage::Coding(CodingMsg::RefreshDiff)
    ));
    host.send(window, message);
    release.send(()).expect("release");
    host.settle();
    assert!(host.staged(WindowId::PRIMARY));
}

#[test]
fn popping_the_latest_stash_takes_one_made_outside_the_app() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    three_hunks(&mut host);
    host.git(&["stash", "push", "-m", "listed"]);
    host.send(WindowId::PRIMARY, CodingMsg::GitRefreshStashes);
    host.settle();
    std::fs::write(host.repo.path().join("a.txt"), "outside\n").expect("write");
    host.git(&["stash", "push", "-m", "outside"]);
    confirm(&mut host, PendingConfirmAction::GitStashPop(None));
    host.settle();
    let text = std::fs::read_to_string(host.repo.path().join("a.txt")).expect("read");
    assert_eq!(text, "outside\n");
    assert!(host.git(&["stash", "list"]).contains("listed"));
}

#[test]
fn a_confirmation_does_not_carry_over_to_another_project() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    three_hunks(&mut host);
    host.git(&["stash", "push"]);
    host.send(WindowId::PRIMARY, ShellMsg::SelectTab(WorkbenchTab::Diff));
    host.send(WindowId::PRIMARY, CodingMsg::SetDiffSubtab("stashes"));
    host.settle();
    let stashes = host.store(WindowId::PRIMARY).tools().git().git_stashes();
    assert_eq!(stashes.get_untracked().len(), 1);
    // The same repository, so that only the project tells the two apart.
    let other = host
        .app
        .harness_arc()
        .read()
        .expect("harness")
        .create_project("other", Some(&host.repo.path().display().to_string()))
        .expect("create project")
        .id;
    host.send(
        WindowId::PRIMARY,
        ShellMsg::RequestConfirm(PendingConfirmAction::GitStashPop(None)),
    );
    let document = host
        .documents
        .get_mut(&WindowId::PRIMARY)
        .expect("document");
    let cx = document.context_mut();
    host.app
        .select_project(WindowId::PRIMARY, cx, other.as_str())
        .expect("switch project");
    assert!(stashes.get_untracked().is_empty());
    host.app
        .confirm_pending_action(WindowId::PRIMARY, cx)
        .expect_err("another project is shown");
    let (window, message) = host.inbox.recv_timeout(TIMEOUT).expect("reload request");
    host.send(window, message);
    host.settle();
    assert_eq!(stashes.get_untracked().len(), 1);
    assert_eq!(host.git(&["stash", "list"]).lines().count(), 1);
}

#[test]
fn reverting_a_hunk_too_long_to_show_checks_the_part_that_was_cut() {
    let mut host = Host::open(&[WindowId::PRIMARY]);
    let path = host.repo.path().join("a.txt");
    let text = |word: &str| -> String { (1..=300).map(|n| format!("{word} {n}\n")).collect() };
    std::fs::write(&path, text("old")).expect("write");
    host.git(&["add", "."]);
    host.git(&["commit", "-m", "base"]);
    std::fs::write(&path, text("new")).expect("edit");
    host.send(WindowId::PRIMARY, CodingMsg::RefreshDiff);
    host.settle();
    let files = host
        .store(WindowId::PRIMARY)
        .tools()
        .git()
        .diff_files()
        .get_untracked();
    assert!(files[0].hunks[0].lines.len() < 600);
    let revert = || PendingConfirmAction::GitRevertHunk {
        path: String::from("a.txt"),
        hunk_index: 0,
    };

    let release = hold_index(&host);
    confirm(&mut host, revert());
    let newer = text("new").replace("new 300", "newer 300");
    std::fs::write(&path, &newer).expect("save");
    release.send(()).expect("release");
    host.settle();
    assert_eq!(std::fs::read_to_string(&path).expect("read"), newer);

    confirm(&mut host, revert());
    host.settle();
    assert_eq!(std::fs::read_to_string(&path).expect("read"), text("old"));
}
