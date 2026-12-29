use std::path::{Path, PathBuf};
use std::sync::Arc;

use lilia_contracts::ConversationWorkspace;
use lilia_harness::{ConversationId, LiliaPermissionMode, ProjectId, WorktreeRemoval};
use nana_ui::runtime::DocumentId;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui::runtime::view::StorePath;
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_devtools::offscreen::{OffscreenSnapshots, gpu_probe};
use nana_ui_platform::WindowId;
use serde_json::{Value, json};

use super::desk::{Desk, git, repository, snapshot};
use super::support::{ScriptedAdapter, text, tool_call};
use crate::messages::{
    CodingMsg, ConversationMsg, DesktopMessage, MergeDone, ParallelChoice, PendingConfirmAction,
    RemovedWorktree, SettingsMsg, ShellMsg, TerminalBrowserMsg, WorkplaceMsg, WorktreeEnd,
};
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, GitStoreStoreFields,
    LiveStreamStoreStoreFields, MergeStore, MergeStoreStoreFields, MergeTarget, SettingsSection,
    SettingsStoreStoreFields, ShellStoreStoreFields, TerminalStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStoreStoreFields, WorkbenchTab, Workplace,
    WorkplaceStoreStoreFields, active_workspace_id, unsaved_files,
};
use crate::target_ids;

impl Desk {
    /// Whether an element of the dialog says this.
    fn merge_dialog_says(&self, text: &str) -> bool {
        let world = self.document.context().world();
        let session = self.app.window_session(WindowId::PRIMARY).unwrap();
        let dialog = session
            .targets
            .mounted_node_id(world, target_ids::MERGE_DIALOG)
            .unwrap();
        let mut left = vec![dialog];
        while let Some(node) = left.pop() {
            if world.text(node).is_some_and(|shown| shown.contains(text)) {
                return true;
            }
            left.extend(world.node(node).unwrap().children.iter().copied());
        }
        false
    }

    fn start_new(&mut self) {
        let project = self.store().shell().active_project_id().get_untracked();
        self.send(ShellMsg::NewConversationInProject(project));
    }

    pub(super) fn active(&self) -> String {
        self.store()
            .shell()
            .active_conversation_id()
            .get_untracked()
    }

    fn type_prompt(&mut self, prompt: &str) {
        self.send(ConversationMsg::DraftPromptChanged(prompt.to_owned()));
    }

    fn submit(&mut self, prompt: &str) {
        self.type_prompt(prompt);
        self.send(ConversationMsg::SubmitPrompt);
    }

    pub(super) fn try_click(&mut self, target: &str) -> Value {
        let answer = crate::agent_debug::handle_sync_request(
            &mut self.app,
            WindowId::PRIMARY,
            self.document.context_mut(),
            &json!({ "command": "ui-click", "targetId": target }),
        );
        self.layout();
        answer
    }

    pub(super) fn click(&mut self, target: &str) {
        let answer = self.try_click(target);
        assert_eq!(answer["ok"], true, "{target}: {answer}");
    }

    fn allow_edits(&self, conversation: &str) {
        self.app
            .harness_arc()
            .read()
            .unwrap()
            .set_conversation_lilia_permission_mode(
                &ConversationId::new(conversation).unwrap(),
                LiliaPermissionMode::Bypass,
            )
            .unwrap();
    }

    /// Sends the first message of a new conversation in its own worktree, which writes `path`.
    fn worktree_conversation(
        &mut self,
        adapter: &ScriptedAdapter,
        branch: &str,
        path: &str,
        content: &str,
    ) -> (String, PathBuf) {
        self.start_new();
        self.send(WorkplaceMsg::Choose { worktree: true });
        self.send(WorkplaceMsg::SetBranch(branch.to_owned()));
        let conversation = self.active();
        self.allow_edits(&conversation);
        write_next(adapter, path, content);
        self.submit("改一个文件");
        assert_eq!(self.kind(), Workplace::Worktree);
        (conversation.clone(), self.worktree_of(&conversation))
    }

    fn worktree_of(&self, conversation: &str) -> PathBuf {
        let harness = self.app.harness_arc();
        let harness = harness.read().unwrap();
        harness
            .conversation_worktrees()
            .unwrap()
            .into_iter()
            .find(|(id, _)| id.as_str() == conversation)
            .map(|(_, worktree)| PathBuf::from(worktree.directory))
            .expect("a worktree")
    }

    fn kind(&self) -> Workplace {
        self.store()
            .conversation()
            .workplace()
            .kind()
            .get_untracked()
    }

    fn parallel(&self) -> Option<String> {
        let place = self.store().conversation().workplace();
        place.parallel().get_untracked().map(|work| work.title)
    }

    fn confirm_text(&self) -> String {
        let shell = self.store().shell();
        assert!(shell.confirm_open().get_untracked());
        shell.confirm_message().get_untracked()
    }

    fn set_running(&mut self, conversations: &[&str]) {
        self.store()
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(conversations.iter().map(|id| (*id).to_owned()).collect());
        self.layout();
    }

    fn commit_all(&mut self, message: &str) {
        self.press(target_ids::DIFF_CHANGES_COMMIT_TOGGLE);
        self.store()
            .tools()
            .git()
            .draft_commit_message()
            .set(message.to_owned());
        self.layout();
        self.press(target_ids::DIFF_COMMIT_SUBMIT);
    }
}

fn write_next(adapter: &ScriptedAdapter, path: &str, content: &str) {
    let mut call = Some(tool_call(
        "write",
        "workspace.write_file",
        json!({ "path": path, "content": content }),
    ));
    adapter.set_script(move |_| call.take().unwrap_or_else(|| text("完成")));
}

fn open(home: &Path, root: &Path) -> (Desk, Arc<ScriptedAdapter>) {
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let desk = Desk::open(home, root, &adapter);
    (desk, adapter)
}

#[test]
fn a_conversation_works_in_its_worktree_until_it_is_merged_from_the_dialog() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let base = git(root, &["branch", "--show-current"]).trim().to_owned();
    let (mut desk, adapter) = open(home.path(), root);

    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "git-entries", "src/a.rs", "changed\n");
    assert_eq!(
        std::fs::read_to_string(root.join("src/a.rs")).unwrap(),
        "one\ntwo\nthree\nfour\n"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("src/a.rs")).unwrap(),
        "changed\n"
    );
    let tools = desk.store().tools();
    assert_eq!(tools.git().git_branch().get_untracked(), "git-entries");
    assert!(
        desk.store()
            .shell()
            .worktree_conversation_ids()
            .get_untracked()
            .contains(&conversation)
    );

    // Editing a file by hand stays in the worktree too.
    desk.send(ShellMsg::SelectTab(WorkbenchTab::Files));
    desk.send(CodingMsg::SelectWorkspaceFile("src/b.rs".into()));
    desk.send(CodingMsg::ReplaceSelectedFileContent("edited\n".into()));
    desk.send(CodingMsg::SaveWorkspaceFile);
    assert_eq!(
        std::fs::read_to_string(worktree.join("src/b.rs")).unwrap(),
        "edited\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/b.rs")).unwrap(),
        "b\n"
    );
    git(&worktree, &["checkout", "-q", "--", "src/b.rs"]);

    desk.send(WorkplaceMsg::OpenMerge);
    let merge = desk.store().conversation().workplace().merge();
    assert!(merge.open().get_untracked());
    assert!(!merge.get_untracked().can_confirm());
    desk.click(target_ids::MERGE_COMMIT_FIRST);
    assert!(!merge.open().get_untracked());
    desk.commit_all("新增 Git 入口");

    desk.send(WorkplaceMsg::OpenMerge);
    let overview = merge.overview().get_untracked().expect("overview");
    assert_eq!(overview.base_branch, base);
    assert_eq!(overview.files.len(), 1);
    assert!(merge.get_untracked().can_confirm());
    desk.click(target_ids::MERGE_CONFIRM);
    assert!(!merge.open().get_untracked());
    assert_eq!(
        std::fs::read_to_string(root.join("src/a.rs")).unwrap(),
        "changed\n"
    );
    assert!(!worktree.exists());
    assert_eq!(desk.active(), conversation);
    assert_eq!(desk.kind(), Workplace::PlannedWorktree);
    assert_eq!(tools.git().git_branch().get_untracked(), base);
}

#[test]
fn a_conflict_becomes_a_message_for_the_conversation_and_push_needs_a_remote() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, adapter) = open(home.path(), root);
    let (_, worktree) = desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    git(&worktree, &["commit", "-qam", "work"]);
    std::fs::write(root.join("src/a.rs"), "other\n").unwrap();
    git(root, &["commit", "-qam", "other"]);

    desk.send(WorkplaceMsg::OpenMerge);
    let merge = desk.store().conversation().workplace().merge();
    assert!(!merge.get_untracked().can_confirm());
    desk.send(WorkplaceMsg::SetMergeTarget(MergeTarget::Push));
    assert!(!merge.get_untracked().can_confirm());
    desk.click(target_ids::MERGE_RESOLVE_CONFLICTS);
    let draft = desk
        .store()
        .conversation()
        .composer()
        .draft_prompt()
        .get_untracked();
    assert!(draft.contains("src/a.rs"), "{draft}");

    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    let address = remote.path().display().to_string();
    git(root, &["remote", "add", "origin", &address]);
    desk.send(WorkplaceMsg::OpenMerge);
    desk.click(target_ids::MERGE_TARGET_PUSH);
    desk.click(target_ids::MERGE_CONFIRM);
    assert!(!merge.open().get_untracked());
    assert_eq!(
        git(remote.path(), &["log", "--format=%s", "-1", "work"]),
        "work\n"
    );
    // Publishing leaves the worktree in place unless asked otherwise.
    assert!(worktree.exists());
}

/// Written by a child process: a descriptor open for writing here could leak into a process that
/// another test starts, and then the script cannot run.
#[cfg(unix)]
fn install_script(path: &Path, body: &str) {
    let status = std::process::Command::new("sh")
        .args([
            "-c",
            r#"printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod +x "$1""#,
        ])
        .arg("sh")
        .arg(path)
        .arg(body)
        .status()
        .unwrap();
    assert!(status.success());
}

/// A finished conversation on the branch `work`, a remote on this disk that looks like one on
/// GitHub, and a `gh` that keeps its pull requests in files.
#[cfg(unix)]
struct Publishing {
    desk: Desk,
    root: tempfile::TempDir,
    remote: tempfile::TempDir,
    github: tempfile::TempDir,
    worktree: PathBuf,
    _home: tempfile::TempDir,
}

#[cfg(unix)]
impl Publishing {
    fn new() -> Self {
        let [home, remote, github] = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let root = repository();
        let adapter = ScriptedAdapter::new(vec![text("完成")]);
        let gh = github.path().join("gh");
        let mut desk = Desk::open_with(home.path(), root.path(), &adapter, |options| {
            options.github_cli = Some(gh);
        });
        let (_, worktree) = desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
        git(&worktree, &["commit", "-qam", "work"]);
        git(remote.path(), &["init", "-q", "--bare"]);
        let address = "https://github.com/acme/app.git";
        git(root.path(), &["remote", "add", "origin", address]);
        let push = remote.path().display().to_string();
        git(
            root.path(),
            &["remote", "set-url", "--push", "origin", &push],
        );
        Self {
            desk,
            root,
            remote,
            github,
            worktree,
            _home: home,
        }
    }

    fn install_gh(&self) {
        let remote = self.remote.path().display().to_string();
        std::fs::write(self.github.path().join("remote"), remote).unwrap();
        install_script(
            &self.github.path().join("gh"),
            r#"cd "$(dirname "$0")"
[ "$1 $2" = "auth token" ] && [ -f hang ] && exec sleep 30
case "$2" in
  list)
    echo '['
    [ -f open ] && printf '{"url":"%s","state":"%s","headRefOid":"%s","isCrossRepository":false}' \
      "$(cat open)" "$(cat state)" "$(cat head)"
    echo ']' ;;
  create)
    [ -f refuse ] && { cat refuse >&2; exit 1; }
    echo created >> created
    cat > description
    echo "https://github.com/acme/app/pull/$(wc -l < created | tr -d ' ')" > open
    echo OPEN > state
    git --git-dir="$(cat remote)" rev-parse work > head
    [ -f drop ] && { cat drop >&2; exit 1; }
    cat open ;;
esac
exit 0"#,
        );
    }

    /// Lets `gh` stop with this at `step`.
    fn gh_fails(&self, step: &str, says: &str) {
        std::fs::write(self.github.path().join(step), says).unwrap();
    }

    fn gh_works(&self) {
        for step in ["refuse", "drop", "hang"] {
            let _ = std::fs::remove_file(self.github.path().join(step));
        }
    }

    fn created(&self) -> usize {
        let log = std::fs::read_to_string(self.github.path().join("created"));
        log.unwrap_or_default().lines().count()
    }

    /// Asks for the worktree to go as well, which only may happen at the very end.
    fn publish(&mut self, option: &str) {
        self.desk.send(WorkplaceMsg::OpenMerge);
        self.desk.click(option);
        self.desk
            .store()
            .conversation()
            .workplace()
            .merge()
            .remove_worktree()
            .set(true);
        self.desk.click(target_ids::MERGE_CONFIRM);
    }

    /// The dialog says `reason` and nothing on this machine is lost.
    fn assert_failed(&self, reason: &str, target: MergeTarget) {
        let merge = self.desk.store().conversation().workplace().merge();
        let merge = merge.get_untracked();
        assert!(merge.open && !merge.busy);
        assert!(merge.error.contains(reason), "{}", merge.error);
        assert!(!merge.error.contains("Some("), "{}", merge.error);
        assert_eq!(merge.target, target);
        assert!(merge.can_confirm());
        let changed = std::fs::read_to_string(self.worktree.join("src/a.rs")).unwrap();
        assert_eq!(changed, "changed\n");
        assert_eq!(self.commits_of_work(self.root.path()), "work\nbase\n");
        // The base branch did not get the work instead.
        let base = git(self.root.path(), &["log", "--format=%s"]);
        assert_eq!(base, "base\n");
    }

    fn merge(&self) -> MergeStore {
        let merge = self.desk.store().conversation().workplace().merge();
        merge.get_untracked()
    }

    fn assert_published(&self) {
        let merge = self.desk.store().conversation().workplace().merge();
        assert!(
            !merge.open().get_untracked(),
            "{}",
            merge.error().get_untracked()
        );
        assert_eq!(self.commits_of_work(self.remote.path()), "work\nbase\n");
        assert_eq!(self.commits_of_work(self.root.path()), "work\nbase\n");
        assert!(!self.worktree.exists());
    }

    fn commits_of_work(&self, repository: &Path) -> String {
        git(repository, &["log", "--format=%s", "work"])
    }
}

#[cfg(unix)]
#[test]
fn a_refused_push_loses_nothing_and_can_be_repeated() {
    let mut publishing = Publishing::new();
    let hook = publishing.remote.path().join("hooks/pre-receive");
    install_script(&hook, "echo 'work is protected' >&2; exit 1");

    publishing.publish(target_ids::MERGE_TARGET_PUSH);
    publishing.assert_failed("work is protected", MergeTarget::Push);
    assert_eq!(git(publishing.remote.path(), &["branch"]), "");
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    publishing.assert_failed("work is protected", MergeTarget::Push);

    std::fs::remove_file(hook).unwrap();
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    publishing.assert_published();
}

#[cfg(unix)]
#[test]
fn a_refused_push_makes_no_pull_request() {
    let mut publishing = Publishing::new();
    publishing.install_gh();
    let hook = publishing.remote.path().join("hooks/pre-receive");
    install_script(&hook, "echo 'work is protected' >&2; exit 1");

    publishing.publish(target_ids::MERGE_TARGET_PULL_REQUEST);
    publishing.assert_failed("work is protected", MergeTarget::PullRequest);
    assert_eq!(publishing.created(), 0);

    std::fs::remove_file(hook).unwrap();
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    publishing.assert_published();
    assert_eq!(publishing.created(), 1);
}

#[cfg(unix)]
#[test]
fn a_new_pull_request_is_described_by_its_commits_until_the_user_says_otherwise() {
    let mut publishing = Publishing::new();
    publishing.install_gh();
    let commit = |publishing: &Publishing, title: &str| {
        let args = ["commit", "-q", "--allow-empty", "-m", title];
        git(&publishing.worktree, &args);
    };
    commit(&publishing, "说明写入顺序");
    publishing.desk.send(WorkplaceMsg::OpenMerge);
    publishing.desk.click(target_ids::MERGE_TARGET_PULL_REQUEST);
    assert_eq!(
        publishing.merge().pull_request_text,
        "- work\n- 说明写入顺序"
    );

    // Commits made since are listed as well, but not over what the user wrote.
    commit(&publishing, "补上测试");
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    let text = publishing.merge().pull_request_text;
    assert_eq!(text, "- work\n- 说明写入顺序\n- 补上测试");
    let merge = publishing.desk.store().conversation().workplace().merge();
    merge.pull_request_text().set("自己写的\n--draft".into());
    commit(&publishing, "再补一处");
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    assert_eq!(publishing.merge().pull_request_text, "自己写的\n--draft");
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    assert!(!publishing.merge().open, "{}", publishing.merge().error);
    let sent = std::fs::read_to_string(publishing.github.path().join("description"));
    assert_eq!(sent.unwrap(), "自己写的\n--draft");
}

#[cfg(unix)]
#[test]
fn a_pull_request_that_failed_after_the_push_is_made_once() {
    // Either GitHub never made it, or it did and the answer got lost.
    for step in ["refuse", "drop"] {
        let mut publishing = Publishing::new();
        publishing.install_gh();
        publishing.gh_fails(step, "HTTP 502: Bad Gateway");

        publishing.publish(target_ids::MERGE_TARGET_PULL_REQUEST);
        publishing.assert_failed("HTTP 502: Bad Gateway", MergeTarget::PullRequest);
        let error = publishing.desk.store().conversation().workplace().merge();
        assert!(error.error().get_untracked().starts_with("分支已推送"));
        let pushed = publishing.commits_of_work(publishing.remote.path());
        assert_eq!(pushed, "work\nbase\n");

        publishing.gh_works();
        publishing.desk.click(target_ids::MERGE_CONFIRM);
        publishing.assert_published();
        assert_eq!(publishing.created(), 1, "{step}");
    }
}

#[cfg(unix)]
#[test]
fn without_gh_the_branch_is_pushed_and_nothing_else_is_done_instead() {
    let mut publishing = Publishing::new();
    publishing.install_gh();
    publishing.desk.send(WorkplaceMsg::OpenMerge);
    publishing.desk.click(target_ids::MERGE_TARGET_PULL_REQUEST);
    let gh = publishing.github.path().join("gh");
    std::fs::remove_file(gh).unwrap();
    let merge = publishing.desk.store().conversation().workplace().merge();
    merge.remove_worktree().set(true);
    publishing.desk.click(target_ids::MERGE_CONFIRM);

    // Only the push is left to repeat; it never turns into a merge.
    publishing.assert_failed("没有找到 GitHub CLI", MergeTarget::Push);
    let pushed = publishing.commits_of_work(publishing.remote.path());
    assert_eq!(pushed, "work\nbase\n");

    publishing.install_gh();
    publishing.desk.send(WorkplaceMsg::CloseMerge);
    publishing.publish(target_ids::MERGE_TARGET_PULL_REQUEST);
    publishing.assert_published();
    assert_eq!(publishing.created(), 1);
}

#[cfg(unix)]
#[test]
fn a_choice_to_publish_never_becomes_a_merge_when_the_ways_to_publish_change() {
    // `gh` is installed while the dialog is open, and the push fails.
    let mut publishing = Publishing::new();
    let hook = publishing.remote.path().join("hooks/pre-receive");
    install_script(&hook, "exit 1");
    publishing.desk.send(WorkplaceMsg::OpenMerge);
    publishing.desk.click(target_ids::MERGE_TARGET_PUSH);
    publishing.install_gh();
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    publishing.assert_failed("没有推送", MergeTarget::Push);
    assert!(!publishing.merge().remove_worktree);
    std::fs::remove_file(&hook).unwrap();
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    assert!(!publishing.merge().open);
    let pushed = publishing.commits_of_work(publishing.remote.path());
    assert_eq!(pushed, "work\nbase\n");
    assert!(publishing.worktree.exists());

    // Pushing alone stays possible beside a pull request.
    publishing.desk.send(WorkplaceMsg::OpenMerge);
    publishing.desk.click(target_ids::MERGE_TARGET_PUSH);
    assert_eq!(publishing.merge().target, MergeTarget::Push);

    // `gh` takes too long to say whether it is signed in, which is no reason to give up on it.
    publishing.desk.click(target_ids::MERGE_TARGET_PULL_REQUEST);
    publishing.gh_fails("refuse", "HTTP 502: Bad Gateway");
    publishing.gh_fails("hang", "");
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    publishing.assert_failed("HTTP 502", MergeTarget::PullRequest);
    assert!(!publishing.merge().remove_worktree);

    // The remote is gone.
    git(publishing.root.path(), &["remote", "remove", "origin"]);
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    let merge = publishing.merge();
    assert!(merge.open && !merge.can_confirm() && !merge.remove_worktree);
    assert_eq!(merge.target, MergeTarget::PullRequest);
    assert!(publishing.desk.merge_dialog_says("没有可以推送的远端"));
    publishing.desk.send(WorkplaceMsg::ConfirmMerge);
    let base = git(publishing.root.path(), &["log", "--format=%s"]);
    assert_eq!(base, "base\n");
}

#[cfg(unix)]
#[test]
fn only_the_confirmed_commit_is_pushed_and_only_to_the_branch_that_was_named() {
    let mut publishing = Publishing::new();
    let root = publishing.root.path().to_path_buf();
    let base = git(&root, &["branch", "--show-current"]);
    let base = base.trim();
    git(&root, &["push", "-q", "origin", base]);
    git(&root, &["config", "push.default", "upstream"]);
    git(&root, &["config", "branch.work.remote", "origin"]);
    let base_ref = format!("refs/heads/{base}");
    git(&root, &["config", "branch.work.merge", &base_ref]);
    let mapped = format!("refs/heads/work:{base_ref}");
    git(&root, &["config", "remote.origin.push", &mapped]);

    // The merge is impossible, which leaves no commit from that check.
    git(&root, &["checkout", "-q", "--detach"]);
    publishing.desk.send(WorkplaceMsg::OpenMerge);
    assert!(publishing.merge().overview.unwrap().preflight.is_err());
    publishing.desk.click(target_ids::MERGE_TARGET_PUSH);
    let late = publishing.worktree.join("src/b.rs");
    std::fs::write(late, "late\n").unwrap();
    git(&publishing.worktree, &["commit", "-qam", "late"]);
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    let error = publishing.merge().error;
    assert!(error.contains("分支有新的提交，请重新确认"), "{error}");
    let branches = || {
        git(
            publishing.remote.path(),
            &["branch", "--format=%(refname:short)"],
        )
    };
    assert_eq!(branches(), format!("{base}\n"));

    publishing.desk.click(target_ids::MERGE_CONFIRM);
    assert!(!publishing.merge().open);
    let pushed = publishing.commits_of_work(publishing.remote.path());
    assert_eq!(pushed, "late\nwork\nbase\n");
    let remote = publishing.remote.path();
    assert_eq!(git(remote, &["log", "--format=%s", base]), "base\n");
    let upstream = git(&root, &["config", "branch.work.merge"]);
    assert_eq!(upstream, "refs/heads/work\n");
}

#[cfg(unix)]
#[test]
fn a_refused_push_is_told_briefly_and_without_credentials() {
    let mut publishing = Publishing::new();
    let address = "https://sena:s3cret-pass@github.com/acme/app.git?key=abc";
    git(
        publishing.root.path(),
        &["remote", "set-url", "origin", address],
    );
    let hook = publishing.remote.path().join("hooks/pre-receive");
    let says = "i=0; while [ $i -lt 200 ]; do echo \"line $i\"; i=$((i+1)); done >&2
printf '\\033[31mpass\u{200b}word\u{202e} s3cret-pass at %s\\033[0m\\nwork is protected\\n' \\
  'https://sena:other@example.com/a?token=xyz' >&2
exit 1";
    install_script(&hook, says);
    publishing.publish(target_ids::MERGE_TARGET_PUSH);
    publishing.assert_failed("work is protected", MergeTarget::Push);
    let error = publishing.merge().error;
    assert!(
        error.contains("password *** at https://***@example.com/a?token=***"),
        "{error}"
    );
    assert!(error.lines().count() < 10, "{error}");
    for hidden in ["s3cret-pass", "other", "xyz", "line 0", "\u{1b}"] {
        assert!(!error.contains(hidden), "{hidden} in {error}");
    }
}

#[cfg(unix)]
#[test]
fn a_remote_branch_with_other_commits_is_left_alone_and_told_in_one_line() {
    let mut publishing = Publishing::new();
    let root = publishing.root.path().to_path_buf();
    let address = publishing.remote.path().display().to_string();
    let theirs = git(&root, &["commit-tree", "HEAD^{tree}", "-m", "theirs"]);
    let refspec = format!("{}:refs/heads/work", theirs.trim());
    git(&root, &["push", "-q", &address, &refspec]);
    publishing.publish(target_ids::MERGE_TARGET_PUSH);
    let error = publishing.merge().error;
    assert_eq!(error, "没有推送：远端分支有本地没有的提交，请先拉取");
    assert!(publishing.worktree.exists());
    let remote = publishing.commits_of_work(publishing.remote.path());
    assert_eq!(remote, "theirs\n");
}

#[cfg(unix)]
#[test]
fn commits_that_already_had_a_pull_request_get_no_second_one() {
    let mut publishing = Publishing::new();
    publishing.install_gh();
    publishing.gh_fails("drop", "HTTP 502: Bad Gateway");
    publishing.publish(target_ids::MERGE_TARGET_PULL_REQUEST);
    publishing.assert_failed("HTTP 502: Bad Gateway", MergeTarget::PullRequest);

    // Someone merged it before the second try.
    publishing.gh_works();
    std::fs::write(publishing.github.path().join("state"), "MERGED").unwrap();
    publishing.desk.click(target_ids::MERGE_CONFIRM);
    publishing.assert_published();
    assert_eq!(publishing.created(), 1);
    let toast = publishing.desk.store().shell().toast_message();
    let told = toast.get_untracked();
    assert!(told.contains("已经关闭或合并"), "{told}");
}

#[test]
fn the_git_menu_pushes_a_new_branch_and_sets_its_upstream() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    let address = remote.path().display().to_string();
    git(root, &["remote", "add", "origin", &address]);
    git(root, &["checkout", "-qb", "topic"]);
    let (mut desk, _) = open(home.path(), root);
    desk.send(CodingMsg::RefreshDiff);
    let branch = desk.store().tools().git().git_branch();
    assert_eq!(branch.get_untracked(), "topic");
    desk.send(CodingMsg::GitPushWithUpstream);
    let toast = desk.store().shell().toast_message().get_untracked();
    assert_eq!(toast, "已推送到 origin/topic");
    let pushed = git(remote.path(), &["log", "--format=%s", "topic"]);
    assert_eq!(pushed, "base\n");
    let upstream = git(root, &["rev-parse", "--abbrev-ref", "topic@{u}"]);
    assert_eq!(upstream, "origin/topic\n");
}

#[cfg(unix)]
#[test]
fn a_hook_of_the_repository_can_stop_the_merge_from_the_dialog() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, adapter) = open(home.path(), root);
    let (_, worktree) = desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    git(&worktree, &["commit", "-qam", "work"]);
    std::fs::write(root.join("src/b.rs"), "other\n").unwrap();
    git(root, &["commit", "-qam", "other"]);
    let hook = root.join(".git/hooks/pre-merge-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\necho 'docs are missing'\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    desk.send(WorkplaceMsg::OpenMerge);
    let merge = desk.store().conversation().workplace().merge();
    assert!(merge.remove_worktree().get_untracked());
    desk.click(target_ids::MERGE_CONFIRM);
    let error = merge.error().get_untracked();
    assert!(error.contains("docs are missing"), "{error}");
    assert!(merge.open().get_untracked());
    assert!(merge.get_untracked().can_confirm());
    assert!(worktree.exists());
    assert_eq!(git(root, &["log", "-1", "--format=%s"]), "other\n");
    assert_eq!(git(root, &["status", "--porcelain"]), "");

    std::fs::remove_file(hook).unwrap();
    desk.click(target_ids::MERGE_CONFIRM);
    assert!(!merge.open().get_untracked());
    assert!(!worktree.exists());
}

#[test]
fn a_fork_says_what_stays_behind_in_the_worktree() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let (mut desk, adapter) = open(home.path(), repository.path());
    let (source, worktree) = desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    let toast = desk.store().shell().toast_message();
    desk.send(ShellMsg::ForkConversation(source.clone()));
    assert_ne!(desk.active(), source);
    let told = toast.get_untracked();
    assert!(told.contains("已分叉"), "{told}");
    assert!(told.contains("src/a.rs"), "{told}");

    git(&worktree, &["commit", "-qam", "work"]);
    desk.send(ShellMsg::ForkConversation(source));
    let told = toast.get_untracked();
    assert!(told.contains("已分叉"), "{told}");
    assert!(!told.contains("没有提交"), "{told}");

    // A fork in the project directory works on the same files.
    desk.start_new();
    desk.send(WorkplaceMsg::Choose { worktree: false });
    desk.submit("看看");
    std::fs::write(repository.path().join("src/b.rs"), "edited\n").unwrap();
    let plain = desk.active();
    desk.send(ShellMsg::ForkConversation(plain));
    let told = toast.get_untracked();
    assert!(!told.contains("没有提交"), "{told}");
}

#[test]
fn content_that_no_commit_has_keeps_the_worktree_unless_the_user_lets_it_go() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    std::fs::write(root.join(".git/info/exclude"), "local/\n").unwrap();
    let (mut desk, adapter) = open(home.path(), root);
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    git(&worktree, &["commit", "-qam", "work"]);
    std::fs::create_dir(worktree.join("local")).unwrap();
    std::fs::write(worktree.join("local/notes.md"), "only here\n").unwrap();

    desk.send(WorkplaceMsg::OpenMerge);
    let merge = desk.store().conversation().workplace().merge();
    assert!(!merge.remove_worktree().get_untracked());
    desk.click(target_ids::MERGE_CONFIRM);
    assert!(!merge.open().get_untracked());
    assert!(worktree.join("local/notes.md").exists());

    desk.send(WorkplaceMsg::EndWorktree {
        conversation_id: conversation,
        end: WorktreeEnd::Remove,
    });
    assert!(desk.confirm_text().contains("local/"));
    desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert!(!worktree.exists());
}

#[test]
fn a_worktree_does_not_go_with_unsaved_files_of_another_window_unless_told() {
    let other = WindowId(2);
    for merged in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let repository = repository();
        let (mut desk, adapter) = open(home.path(), repository.path());
        let (conversation, worktree) =
            desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
        git(&worktree, &["commit", "-qam", "work"]);

        let id = DocumentId::new(9_101).unwrap();
        let mut document = super::open_document(id);
        desk.app
            .mount_window(other, document.context_mut(), id)
            .unwrap();
        let mut edit = |desk: &mut Desk, path: &str| {
            let cx = document.context_mut();
            desk.app
                .select_conversation(other, cx, &conversation)
                .unwrap();
            for message in [
                CodingMsg::SelectWorkspaceFile(path.into()),
                CodingMsg::ReplaceSelectedFileContent("unsaved\n".into()),
                CodingMsg::MarkWorkspaceFileDirty,
            ] {
                desk.app
                    .process_desktop_message(other, cx, None, message.into())
                    .unwrap();
            }
        };
        let unsaved =
            |desk: &Desk| unsaved_files(desk.app.window_session(other).unwrap().store).len();
        edit(&mut desk, "src/a.rs");

        if merged {
            desk.send(WorkplaceMsg::OpenMerge);
            let merge = desk.store().conversation().workplace().merge();
            assert!(!merge.remove_worktree().get_untracked());
            desk.click(target_ids::MERGE_REMOVE_WORKTREE);
            assert_eq!(merge.unsaved_files().get_untracked(), ["src/a.rs"]);

            edit(&mut desk, "src/b.rs");
            desk.click(target_ids::MERGE_CONFIRM);
            assert!(merge.open().get_untracked() && worktree.exists());
            assert_eq!(unsaved(&desk), 2);
            desk.click(target_ids::MERGE_CONFIRM);
        } else {
            desk.send(WorkplaceMsg::EndWorktree {
                conversation_id: conversation.clone(),
                end: WorktreeEnd::Remove,
            });
            assert!(desk.confirm_text().contains("src/a.rs"));
            desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
        }
        assert!(!worktree.exists());
        assert_eq!(unsaved(&desk), 0);
    }
}

#[test]
fn files_edited_while_the_worktree_is_removed_are_named_afterwards() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let (mut desk, adapter) = open(home.path(), repository.path());
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    git(&worktree, &["commit", "-qam", "work"]);
    git(repository.path(), &["merge", "-q", "work"]);
    let edit = |desk: &mut Desk| {
        for path in ["src/a.rs", "src/b.rs"] {
            desk.send(CodingMsg::SelectWorkspaceFile(path.into()));
            desk.send(CodingMsg::ReplaceSelectedFileContent("unsaved\n".into()));
            desk.send(CodingMsg::MarkWorkspaceFileDirty);
        }
    };
    let gone = || RemovedWorktree {
        workspaces: vec![active_workspace_id(desk.store())],
        told_unsaved: vec![String::from("src/a.rs")],
        kept_for: Vec::new(),
    };
    let removed = |end| WorkplaceMsg::WorktreeRemoved {
        conversation_id: conversation.clone(),
        end,
        left_behind: false,
        removed: gone(),
    };
    let merged = WorkplaceMsg::MergeDone {
        conversation_id: conversation.clone(),
        result: Ok(MergeDone {
            message: String::from("已合入"),
            pull_request: None,
            removal: Some(Ok(gone())),
        }),
    };
    for done in [
        merged,
        removed(WorktreeEnd::Remove),
        removed(WorktreeEnd::Delete),
    ] {
        edit(&mut desk);
        if matches!(&done, WorkplaceMsg::WorktreeRemoved { end, .. } if *end == WorktreeEnd::Delete)
        {
            let harness = desk.app.harness_arc();
            let workspaces = harness.read().unwrap().workspaces();
            let removal = WorktreeRemoval::Finished {
                ignored: Vec::new(),
            };
            let conversation = ConversationId::new(&conversation).unwrap();
            workspaces.remove(&conversation, removal).unwrap();
        }
        desk.send(done);
        let toast = desk.store().shell().toast_message().get_untracked();
        assert!(toast.contains("src/b.rs"), "{toast}");
        assert!(!toast.contains("src/a.rs"), "{toast}");
        assert!(unsaved_files(desk.store()).is_empty());
    }
}

/// A second window with its document.
pub(super) struct Beside(RuntimeDocument);

impl Beside {
    pub(super) const WINDOW: WindowId = WindowId(2);

    pub(super) fn open(desk: &mut Desk, show: ShellMsg) -> Self {
        let id = DocumentId::new(9_101).unwrap();
        let mut document = super::open_document(id);
        desk.app
            .mount_window(Self::WINDOW, document.context_mut(), id)
            .unwrap();
        let mut window = Self(document);
        window.send(desk, show);
        window
    }

    pub(super) fn send(&mut self, desk: &mut Desk, message: impl Into<DesktopMessage>) {
        let cx = self.0.context_mut();
        desk.app
            .process_desktop_message(Self::WINDOW, cx, None, message.into())
            .unwrap();
    }

    fn edit(&mut self, desk: &mut Desk, path: &str) {
        self.send(desk, CodingMsg::SelectWorkspaceFile(path.into()));
        let content = String::from("unsaved\n");
        self.send(desk, CodingMsg::ReplaceSelectedFileContent(content));
        self.send(desk, CodingMsg::MarkWorkspaceFileDirty);
    }

    fn unsaved(&self, desk: &Desk) -> Vec<String> {
        let files = unsaved_files(desk.app.window_session(Self::WINDOW).unwrap().store);
        files.into_iter().map(|(_, path)| path).collect()
    }
}

fn open_project(desk: &Desk, directory: &Path) -> String {
    let harness = desk.app.harness_arc();
    let directory = directory.display().to_string();
    let project = harness
        .read()
        .unwrap()
        .create_project("beside", Some(&directory));
    project.unwrap().id.as_str().to_owned()
}

fn remove_by_path(worktree: &Path) -> CodingMsg {
    CodingMsg::RequestGitInlineConfirm {
        kind: String::from("remove_worktree"),
        target: worktree.display().to_string(),
    }
}

#[test]
fn removing_a_plain_worktree_names_unsaved_files_of_other_windows() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, _) = open(home.path(), root);
    let worktree = home.path().join("worktrees/plain");
    let path = worktree.display().to_string();
    git(root, &["worktree", "add", "-q", "-b", "plain", &path]);
    let project = open_project(&desk, &worktree);
    let mut other = Beside::open(&mut desk, ShellMsg::SelectProject(project));
    other.edit(&mut desk, "src/a.rs");

    desk.send(remove_by_path(&worktree));
    let asked = desk.store().tools().git().pending_git_confirm_unsaved();
    assert_eq!(asked.get_untracked(), ["src/a.rs"]);

    other.edit(&mut desk, "src/b.rs");
    desk.send(CodingMsg::ConfirmGitInlineAction);
    assert!(worktree.exists());
    assert_eq!(asked.get_untracked(), ["src/a.rs", "src/b.rs"]);
    assert_eq!(other.unsaved(&desk), ["src/a.rs", "src/b.rs"]);

    desk.send(CodingMsg::ConfirmGitInlineAction);
    assert!(!worktree.exists());
    assert!(other.unsaved(&desk).is_empty());
}

#[test]
fn a_directory_that_holds_worktrees_of_others_cannot_be_removed() {
    let repository = repository();
    let root = repository.path();
    std::fs::write(root.join(".git/info/exclude"), "home/\n").unwrap();
    let home = root.join("home");
    std::fs::create_dir(&home).unwrap();
    let (mut desk, adapter) = open(&home, root);
    let (_, worktree) = desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    git(&worktree, &["commit", "-qam", "work"]);
    let outer = home.join("worktrees/outer");
    let inner = outer.join("inner");
    for (branch, path) in [("outer", &outer), ("inner", &inner)] {
        let path = path.display().to_string();
        git(root, &["worktree", "add", "-q", "-b", branch, &path]);
    }
    let shell = desk.store().shell();
    let inline = desk.store().tools().git().pending_git_confirm_kind();
    let refused = |desk: &mut Desk, path: &Path| {
        desk.send(remove_by_path(path));
        assert!(!shell.confirm_open().get_untracked());
        assert!(inline.get_untracked().is_empty());
        shell.toast_message().get_untracked()
    };
    assert!(refused(&mut desk, root).contains("其他工作树"));

    desk.send(CodingMsg::GitRefreshWorktrees);
    let rows = desk.store().tools().git().git_worktrees().get_untracked();
    let main: Vec<_> = rows.iter().filter(|row| row.is_main).collect();
    assert_eq!(main.len(), 1);
    assert_eq!(Path::new(&main[0].path), root.canonicalize().unwrap());
    assert!(refused(&mut desk, root).contains("主工作树"));
    assert!(refused(&mut desk, &outer).contains("其他工作树"));
    assert!(worktree.join("src/a.rs").exists());

    desk.send(remove_by_path(&inner));
    desk.send(CodingMsg::ConfirmGitInlineAction);
    assert!(!inner.exists());
}

#[test]
fn a_worktree_that_two_conversations_have_stays_until_the_last_one_ends_it() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, adapter) = open(home.path(), root);
    let (first, worktree) = desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    let path = worktree.display().to_string();
    git(root, &["worktree", "remove", "--force", &path]);
    git(root, &["branch", "-D", "work"]);
    let (second, same) = desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    assert_eq!(same, worktree);
    let title = |desk: &Desk, id: &str| {
        let rows = desk.store().shell().conversations().get_untracked();
        rows.into_iter().find(|row| row.id == id).unwrap().title
    };
    let mut other = Beside::open(&mut desk, ShellMsg::SelectConversation(second.clone()));
    other.edit(&mut desk, "src/b.rs");

    desk.send(remove_by_path(&worktree));
    let toast = desk.store().shell().toast_message().get_untracked();
    for conversation in [&first, &second] {
        assert!(toast.contains(&title(&desk, conversation)), "{toast}");
    }

    desk.send(ShellMsg::SelectConversation(first.clone()));
    desk.send(WorkplaceMsg::MergeDone {
        conversation_id: first.clone(),
        result: Ok(MergeDone {
            message: String::from("已合入 main"),
            pull_request: None,
            removal: Some(Ok(RemovedWorktree {
                workspaces: Vec::new(),
                told_unsaved: Vec::new(),
                kept_for: vec![title(&desk, &second)],
            })),
        }),
    });
    let toast = desk.store().shell().toast_message().get_untracked();
    assert!(toast.contains("已合入 main"), "{toast}");
    assert!(toast.contains(&title(&desk, &second)), "{toast}");

    desk.set_running(&[&second]);
    desk.send(ShellMsg::RequestConfirm(
        PendingConfirmAction::DeleteConversation(first.clone()),
    ));
    let asked = desk.confirm_text();
    assert!(asked.contains("会保留"), "{asked}");
    assert!(asked.contains(&title(&desk, &second)), "{asked}");
    assert!(!asked.contains("src/"), "{asked}");
    desk.send(ShellMsg::ConfirmPendingAction);
    desk.set_running(&[]);
    let shown = desk.store().shell().conversations().get_untracked();
    assert!(shown.iter().all(|row| row.id != first));
    assert!(worktree.join("src/a.rs").exists());
    assert_eq!(other.unsaved(&desk), ["src/b.rs"]);

    desk.send(remove_by_path(&worktree));
    assert!(desk.confirm_text().contains("src/b.rs"));
    desk.send(ShellMsg::ConfirmPendingAction);
    assert!(!worktree.exists());
}

#[test]
fn a_folder_that_is_no_worktree_any_more_stays_with_its_record() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, _) = open(home.path(), root);
    let former = home.path().join("worktrees/former");
    let path = former.display().to_string();
    git(root, &["worktree", "add", "-q", "-b", "former", &path]);
    std::fs::remove_file(former.join(".git")).unwrap();

    desk.send(remove_by_path(&former));
    let refused = desk
        .try_send(CodingMsg::ConfirmGitInlineAction)
        .unwrap_err();
    assert!(refused.to_string().contains("已不是工作树"), "{refused}");
    desk.send(CodingMsg::GitRefreshWorktrees);
    assert!(former.join("src/a.rs").exists());
    let rows = desk.store().tools().git().git_worktrees().get_untracked();
    assert!(rows.iter().any(|row| Path::new(&row.path) == former));
}

#[test]
fn removing_the_worktree_of_a_conversation_by_its_path_ends_it_as_the_conversation_would() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, adapter) = open(home.path(), root);
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    git(&worktree, &["commit", "-qam", "work"]);
    git(root, &["merge", "-q", "work"]);
    desk.send(ShellMsg::ToggleArchiveConversation(conversation.clone()));
    let project = open_project(&desk, &worktree);
    let neighbour = {
        let harness = desk.app.harness_arc();
        let harness = harness.read().unwrap();
        let project = ProjectId::new(&project).unwrap();
        let created = harness.create_conversation(Some(&project), "旁边");
        created.unwrap().id.as_str().to_owned()
    };
    let mut other = Beside::open(&mut desk, ShellMsg::SelectProject(project));
    other.edit(&mut desk, "src/a.rs");
    desk.start_new();
    let shell = desk.store().shell();
    let inline = desk.store().tools().git().pending_git_confirm_kind();

    for running in [&conversation, &neighbour] {
        desk.set_running(&[running]);
        desk.send(remove_by_path(&worktree));
        assert!(shell.toast_message().get_untracked().contains("正在运行"));
        assert!(!shell.confirm_open().get_untracked());
        assert!(inline.get_untracked().is_empty());

        // Started while the question was open.
        desk.set_running(&[]);
        desk.send(remove_by_path(&worktree));
        assert!(desk.confirm_text().contains("src/a.rs"));
        desk.set_running(&[running]);
        desk.send(ShellMsg::ConfirmPendingAction);
        assert!(worktree.exists());
        assert_eq!(other.unsaved(&desk), ["src/a.rs"]);
        desk.set_running(&[]);
    }

    desk.send(remove_by_path(&worktree));
    assert!(inline.get_untracked().is_empty());
    desk.send(ShellMsg::ConfirmPendingAction);
    assert!(!worktree.exists());
    assert!(other.unsaved(&desk).is_empty());
    let harness = desk.app.harness_arc();
    let conversation = ConversationId::new(&conversation).unwrap();
    let workspace = harness
        .read()
        .unwrap()
        .conversation_workspace(&conversation);
    assert!(matches!(
        workspace.unwrap(),
        ConversationWorkspace::PlannedWorktree { .. }
    ));
}

#[test]
fn a_choice_to_keep_the_worktree_survives_a_change_of_unsaved_files() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let (mut desk, adapter) = open(home.path(), repository.path());
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    git(&worktree, &["commit", "-qam", "work"]);
    desk.send(WorkplaceMsg::OpenMerge);
    let merge = desk.store().conversation().workplace().merge();
    let overview = merge.overview().get_untracked().unwrap();
    let reload = |desk: &mut Desk| {
        desk.send(WorkplaceMsg::MergeLoaded {
            conversation_id: conversation.clone(),
            result: Ok(Box::new((*overview).clone())),
        });
    };
    assert!(merge.remove_worktree().get_untracked());

    desk.send(ShellMsg::SelectTab(WorkbenchTab::Files));
    desk.send(CodingMsg::SelectWorkspaceFile("src/b.rs".into()));
    desk.send(CodingMsg::ReplaceSelectedFileContent("edited\n".into()));
    desk.send(CodingMsg::MarkWorkspaceFileDirty);
    reload(&mut desk);
    assert_eq!(merge.unsaved_files().get_untracked(), ["src/b.rs"]);
    assert!(!merge.remove_worktree().get_untracked());

    desk.send(CodingMsg::SaveWorkspaceFile);
    reload(&mut desk);
    assert!(merge.unsaved_files().get_untracked().is_empty());
    assert!(!merge.remove_worktree().get_untracked());
}

#[test]
fn a_worktree_that_someone_renamed_is_continued_from_its_branch() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, adapter) = open(home.path(), root);
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    git(&worktree, &["commit", "-qam", "work"]);
    let renamed = worktree.with_file_name("renamed");
    std::fs::rename(&worktree, &renamed).unwrap();

    desk.send(WorkplaceMsg::EndWorktree {
        conversation_id: conversation.clone(),
        end: WorktreeEnd::Remove,
    });
    assert!(desk.confirm_text().contains("无法检查"));
    desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert!(renamed.join("src/a.rs").exists());
    write_next(&adapter, "src/b.rs", "more\n");
    desk.submit("继续");
    let next = desk.worktree_of(&conversation);
    assert_eq!(
        std::fs::read_to_string(next.join("src/a.rs")).unwrap(),
        "changed\n"
    );
}

#[test]
fn a_conversation_can_be_deleted_after_its_repository_moved() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = parent.path().join("project");
    std::fs::rename(repository.path(), &root).unwrap();
    let (mut desk, adapter) = open(home.path(), &root);
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    std::fs::rename(&root, parent.path().join("moved")).unwrap();

    desk.send(ShellMsg::RequestConfirm(
        PendingConfirmAction::DeleteConversation(conversation.clone()),
    ));
    assert!(desk.confirm_text().contains("原样保留"));
    desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    let conversations = desk.store().shell().conversations().get_untracked();
    assert!(conversations.iter().all(|row| row.id != conversation));
    assert_eq!(
        std::fs::read_to_string(worktree.join("src/a.rs")).unwrap(),
        "changed\n"
    );
}

#[test]
fn a_second_conversation_in_the_same_directory_is_asked_about_first() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, adapter) = open(home.path(), root);
    desk.start_new();
    desk.submit("统一写入入口");
    let first = desk.active();
    let asked = adapter.requests().len();
    desk.set_running(&[&first]);

    desk.start_new();
    desk.submit("补齐入口");
    assert!(desk.parallel().is_some());
    assert_eq!(adapter.requests().len(), asked, "nothing was sent");
    desk.click(target_ids::PARALLEL_USE_DIRECTORY);
    assert!(desk.parallel().is_none());
    assert_eq!(adapter.requests().len(), asked + 1);
    let second = desk.active();
    assert_eq!(desk.kind(), Workplace::ProjectDirectory);

    // The answer counts for that message only, and a started conversation cannot move.
    desk.submit("继续");
    assert!(desk.parallel().is_some());
    desk.click(target_ids::PARALLEL_WAIT);
    assert_eq!(desk.active(), second);
    assert_eq!(adapter.requests().len(), asked + 1);
    let composer = desk.store().conversation().composer();
    assert_eq!(composer.queued_prompts().get_untracked().len(), 1);
    assert!(composer.draft_prompt().get_untracked().is_empty());
    desk.set_running(&[]);
    desk.send(ConversationMsg::TurnFinished {
        conversation_id: first.clone(),
        status_note: None,
        error: None,
        cancelled: false,
        completed_cleanly: true,
    });
    assert!(composer.queued_prompts().get_untracked().is_empty());
    assert_eq!(adapter.requests().len(), asked + 2);

    // A conversation that was put away no longer holds the directory.
    desk.set_running(&[&first]);
    desk.submit("归档后发送");
    desk.click(target_ids::PARALLEL_WAIT);
    assert_eq!(adapter.requests().len(), asked + 2);
    desk.send(ShellMsg::ToggleArchiveConversation(first.clone()));
    desk.send(ShellMsg::ConfirmPendingAction);
    assert_eq!(adapter.requests().len(), asked + 3);
    desk.send(ShellMsg::ToggleArchiveConversation(first.clone()));

    desk.set_running(&[&first]);
    desk.start_new();
    desk.type_prompt("第三个");
    desk.send(ConversationMsg::SubmitPrompt);
    desk.click(target_ids::PARALLEL_USE_WORKTREE);
    assert_eq!(desk.kind(), Workplace::Worktree);
    assert_eq!(adapter.requests().len(), asked + 4);
    // In its own directory it no longer meets the running one.
    desk.submit("再来");
    assert!(desk.parallel().is_none());
    assert_eq!(adapter.requests().len(), asked + 5);
}

#[test]
fn a_worktree_that_cannot_be_made_is_not_chosen() {
    let home = tempfile::tempdir().unwrap();
    let empty = tempfile::tempdir().unwrap();
    git(empty.path(), &["init", "-q"]);
    let (mut desk, adapter) = open(home.path(), empty.path());
    desk.start_new();
    desk.submit("第一个");
    let first = desk.active();
    let asked = adapter.requests().len();
    desk.start_new();
    desk.click(target_ids::STATUS_WORKPLACE);
    let answer = desk.try_click(target_ids::WORKPLACE_WORKTREE);
    assert_eq!(answer["ok"], false, "{answer}");
    desk.click(target_ids::STATUS_WORKPLACE);
    desk.try_send(WorkplaceMsg::Choose { worktree: true })
        .expect_err("refused");
    assert_eq!(desk.kind(), Workplace::ProjectDirectory);

    // The message stays in the composer when the answer to the question does not work out.
    desk.set_running(&[&first]);
    desk.submit("第二个");
    desk.try_send(WorkplaceMsg::Parallel(ParallelChoice::Worktree))
        .expect_err("refused");
    assert_eq!(adapter.requests().len(), asked);
    assert!(desk.parallel().is_some());
    let composer = desk.store().conversation().composer();
    assert_eq!(composer.draft_prompt().get_untracked(), "第二个");
}

#[test]
fn unfinished_work_is_never_dropped_without_saying_so() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let (mut desk, adapter) = open(home.path(), repository.path());
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");

    desk.send(ShellMsg::ToggleArchiveConversation(conversation.clone()));
    assert!(desk.confirm_text().contains("1 处未提交的改动"));
    desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    let shell = desk.store().shell();
    assert!(
        shell
            .archived_conversation_ids()
            .get_untracked()
            .contains(&conversation)
    );
    assert!(worktree.exists());

    desk.send(ShellMsg::RequestConfirm(
        PendingConfirmAction::DeleteConversation(conversation.clone()),
    ));
    assert!(desk.confirm_text().contains("1 处未提交的改动"));
    desk.click(target_ids::CONFIRM_DIALOG_CANCEL);
    assert!(worktree.exists());

    desk.set_running(&[&conversation]);
    desk.send(ShellMsg::RequestConfirm(
        PendingConfirmAction::DeleteConversation(conversation.clone()),
    ));
    assert!(!shell.confirm_open().get_untracked());
    desk.set_running(&[]);

    // An edit made while the question is open was not part of it.
    desk.send(ShellMsg::RequestConfirm(
        PendingConfirmAction::DeleteConversation(conversation.clone()),
    ));
    std::fs::write(worktree.join("late.txt"), "late\n").unwrap();
    desk.try_send(ShellMsg::ConfirmPendingAction)
        .expect_err("refused");
    assert!(worktree.join("late.txt").exists());

    std::fs::write(repository.path().join(".git/info/exclude"), ".env\n").unwrap();
    std::fs::write(worktree.join(".env"), "local\n").unwrap();
    desk.send(ShellMsg::RequestConfirm(
        PendingConfirmAction::DeleteConversation(conversation.clone()),
    ));
    assert!(desk.confirm_text().contains(".env"));
    desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert!(!worktree.exists());
    let conversations = shell.conversations().get_untracked();
    assert!(conversations.iter().all(|row| row.id != conversation));
}

#[test]
fn terminals_and_settings_follow_the_worktree_across_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path().canonicalize().unwrap();
    let (mut desk, adapter) = open(home.path(), &root);
    let plain = desk.conversation(&adapter, "plain", &[]);
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", "src/a.rs", "changed\n");
    let worktree = worktree.canonicalize().unwrap();

    let cwd = |desk: &Desk| {
        let terminal = desk.store().tools().terminal();
        let active = terminal.active_pty_id().get_untracked();
        let tabs = terminal.pty_tabs().get_untracked();
        let tab = tabs.into_iter().find(|tab| tab.session_id == active);
        PathBuf::from(tab.expect("a terminal").cwd)
            .canonicalize()
            .unwrap()
    };
    desk.app
        .open_activity_detail(
            WindowId::PRIMARY,
            desk.document.context_mut(),
            WorkbenchTab::Terminal,
            None,
        )
        .unwrap();
    assert_eq!(cwd(&desk), worktree);
    desk.app
        .select_conversation(WindowId::PRIMARY, desk.document.context_mut(), &plain)
        .unwrap();
    desk.send(TerminalBrowserMsg::PtyAutoSpawnIfNeeded);
    assert_eq!(cwd(&desk), root);
    desk.app
        .select_conversation(
            WindowId::PRIMARY,
            desk.document.context_mut(),
            &conversation,
        )
        .unwrap();
    desk.send(TerminalBrowserMsg::PtyAutoSpawnIfNeeded);
    assert_eq!(cwd(&desk), worktree);
    assert_eq!(
        desk.store()
            .tools()
            .terminal()
            .pty_tabs()
            .get_untracked()
            .len(),
        2
    );
    drop(desk);

    let (mut desk, _) = open(home.path(), &root);
    desk.app
        .select_conversation(
            WindowId::PRIMARY,
            desk.document.context_mut(),
            &conversation,
        )
        .unwrap();
    desk.layout();
    assert_eq!(desk.kind(), Workplace::Worktree);
    assert_eq!(
        desk.store().tools().git().git_branch().get_untracked(),
        "work"
    );
    git(&worktree, &["checkout", "-q", "--", "."]);
    desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
    desk.send(SettingsMsg::SelectSettingsSection(
        SettingsSection::Advanced,
    ));
    desk.send(SettingsMsg::SetAdvancedSubtab("worktrees"));
    let settings = desk.store().settings();
    let rows = settings.worktrees().get_untracked().expect("rows");
    assert_eq!(rows.len(), 1);
    assert!(rows[0].bytes > 0);
    desk.click(&format!(
        "{}{conversation}",
        target_ids::SETTINGS_WORKTREE_REMOVE_PREFIX
    ));
    desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert!(!worktree.exists());
    assert_eq!(settings.worktrees().get_untracked(), Some(Vec::new()));
}

#[test]
fn settings_show_the_servers_of_the_directory_the_conversation_works_in() {
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path().canonicalize().unwrap();
    let servers = |desk: &Desk| -> Vec<String> {
        let rows = desk.store().settings().mcp_servers().get_untracked();
        rows.into_iter().map(|row| row.name).collect()
    };
    let config = |name: &str| {
        let server = json!({ "command": "no-such-command", "args": [name] });
        json!({ "mcpServers": { name: server } }).to_string()
    };
    let (mut desk, adapter) = open(home.path(), &root);
    let plain = desk.conversation(&adapter, "plain", &[]);
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "work", ".mcp.json", &config("of-worktree"));
    std::fs::write(root.join(".mcp.json"), config("of-project")).unwrap();
    let select = |desk: &mut Desk, conversation: &str| {
        let context = desk.document.context_mut();
        desk.app
            .select_conversation(WindowId::PRIMARY, context, conversation)
            .unwrap();
        desk.send(ShellMsg::AnswerProjectCommands(false));
        servers(desk)
    };
    assert_eq!(select(&mut desk, &plain), ["of-project"]);
    assert_eq!(select(&mut desk, &conversation), ["of-worktree"]);
    drop(desk);

    let (mut desk, _) = open(home.path(), &root);
    assert_eq!(select(&mut desk, &conversation), ["of-worktree"]);
    desk.send(WorkplaceMsg::EndWorktree {
        conversation_id: conversation,
        end: WorktreeEnd::Remove,
    });
    desk.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert!(!worktree.exists());
    assert_eq!(servers(&desk), ["of-project"]);
}

/// Set `LILIA_WORKPLACE_SNAPSHOT_DIR` to keep the images.
#[test]
fn places_and_the_merge_dialog_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let home = tempfile::tempdir().unwrap();
    let repository = repository();
    let root = repository.path();
    let (mut desk, adapter) = open(home.path(), root);
    desk.start_new();
    desk.submit("统一写入入口");
    let first = desk.active();
    let (conversation, worktree) =
        desk.worktree_conversation(&adapter, "git-entries", "src/a.rs", "changed\n");
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    let address = remote.path().display().to_string();
    git(root, &["remote", "add", "origin", &address]);
    git(root, &["config", "core.hooksPath", ".husky"]);
    let ignored = "local/\ntarget/\nnode_modules/\n.env\n";
    std::fs::write(root.join(".git/info/exclude"), ignored).unwrap();
    for directory in ["local", "target", "node_modules"] {
        std::fs::create_dir(worktree.join(directory)).unwrap();
        std::fs::write(worktree.join(directory).join("a"), "only here\n").unwrap();
    }
    std::fs::write(worktree.join(".env"), "KEY=1\n").unwrap();
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        desk.document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        desk.set_running(&[&first]);
        desk.start_new();
        desk.send(WorkplaceMsg::Choose { worktree: false });
        desk.submit("给变更面板补上删除分支和丢弃贮藏的入口");
        assert!(desk.parallel().is_some());
        let mut shot = |desk: &mut Desk, step: &str| {
            desk.layout();
            snapshot(
                desk,
                &mut snapshots,
                "LILIA_WORKPLACE_SNAPSHOT_DIR",
                &format!("{step}-{name}"),
            );
        };
        shot(&mut desk, "parallel");
        desk.set_running(&[]);
        desk.start_new();
        desk.send(WorkplaceMsg::Choose { worktree: true });
        shot(&mut desk, "planned");
        desk.click(target_ids::STATUS_WORKPLACE);
        shot(&mut desk, "menu");
        desk.click(target_ids::STATUS_WORKPLACE);
        desk.app
            .select_conversation(
                WindowId::PRIMARY,
                desk.document.context_mut(),
                &conversation,
            )
            .unwrap();
        desk.send(WorkplaceMsg::OpenMerge);
        shot(&mut desk, "merge-uncommitted");
        desk.send(WorkplaceMsg::CloseMerge);
        git(&worktree, &["add", "-A"]);
        git(&worktree, &["commit", "-qm", "work", "--allow-empty"]);
        desk.send(WorkplaceMsg::OpenMerge);
        shot(&mut desk, "merge");
        desk.send(WorkplaceMsg::CloseMerge);
        std::fs::create_dir(worktree.join(".husky")).unwrap();
        for hook in ["post-merge", "check.sh"] {
            std::fs::write(worktree.join(".husky").join(hook), "#!/bin/sh\n").unwrap();
        }
        git(&worktree, &["add", "--chmod=+x", ".husky"]);
        git(&worktree, &["checkout", "--", ".husky"]);
        git(
            &worktree,
            &["commit", "-q", "--amend", "--no-edit", "--allow-empty"],
        );
        desk.send(WorkplaceMsg::OpenMerge);
        let overview = desk.store().conversation().workplace().merge().overview();
        let preflight = overview.get_untracked().unwrap().preflight.clone().unwrap();
        assert_eq!(
            preflight.changed_hooks,
            [".husky/post-merge", ".husky/check.sh"]
        );
        shot(&mut desk, "merge-new-hooks");
        git(&worktree, &["rm", "-rq", ".husky"]);
        git(
            &worktree,
            &["commit", "-q", "--amend", "--no-edit", "--allow-empty"],
        );
        let error = desk.store().conversation().workplace().merge().error();
        error.set(String::from(
            "仓库的 pre-merge-commit 钩子阻止了合入：…\nsrc/a.rs:12 missing docs\n2 checks failed",
        ));
        shot(&mut desk, "merge-hook");
        desk.click(target_ids::MERGE_TARGET_PUSH);
        shot(&mut desk, "merge-push");
        desk.send(WorkplaceMsg::CloseMerge);
        git(&worktree, &["reset", "-q", "--soft", "HEAD~1"]);
        desk.send(WorkplaceMsg::EndWorktree {
            conversation_id: conversation.clone(),
            end: WorktreeEnd::Remove,
        });
        shot(&mut desk, "remove");
        desk.click(target_ids::CONFIRM_DIALOG_CANCEL);
    }
}
