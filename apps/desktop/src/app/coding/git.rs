use super::files::compute_workspace_file_mtime_and_hash;
use super::*;
use crate::app::tasks::{CancelToken, Policy, Task, TaskKey, TaskOutcome};
use crate::messages::{RemovedWorktree, WorkplaceMsg, WorktreeEnd};
use crate::store::{WorkbenchTab, is_dock_pane_front_untracked};

const GIT_REFRESH: &str = "git.refresh";

impl LiliaDesktopApp {
    pub fn refresh_diff(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.refresh_diff_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn refresh_diff_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = active_workspace_id(store);
        if project_id.is_empty() {
            Self::clear_git_state(store, String::from("请选择包含工作区的项目以查看差异"));
            cx.flush_reactive()?;
            return Ok(());
        }

        let parsed_project = WorkspaceRef::parse(&project_id)?;
        let task = self.git_read(window_id, &parsed_project, GIT_REFRESH, git_state_outcome);
        self.run_task(cx, context, task)?;
        self.refresh_conversation_changes(window_id, cx, context)
    }

    pub fn toggle_diff_layout(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let next = !self.persistence.layout_prefs().diff_split_layout;
        let async_write = self.dispatch_context_for(window_id, None).is_some();
        self.persistence.update_layout_prefs(
            |prefs| prefs.diff_split_layout = next,
            true,
            async_write,
        );
        if store.shell().diff_split_layout().get_untracked() != next {
            store.shell().diff_split_layout().set(next);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn sync_git_passive(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let workspace_id = active_workspace_id(store);
        if workspace_id.is_empty() {
            Self::clear_git_state(store, String::from("请选择包含工作区的项目以查看 Git 状态"));
            return Ok(());
        }
        let workspace = WorkspaceRef::parse(&workspace_id)?;
        let (root, payload) = {
            let guard = self.harness_read();
            let Some(root) = workspace_root(&guard, &workspace_id)? else {
                Self::clear_git_state(store, String::from("当前项目未绑定工作区路径"));
                return Ok(());
            };
            let payload = compute_git_refresh_payload(&guard, &workspace, &CancelToken::default());
            (root, payload)
        };
        match payload {
            Ok(data) => {
                Self::apply_git_payload(store, data);
                if !store.tools().git().diff_view_staged().get_untracked() {
                    let focus = store.shell().activity_focus_id().get_untracked();
                    if !focus.is_empty()
                        && store.tools().git().untracked_preview_path().get_untracked() != focus
                        && store
                            .tools()
                            .git()
                            .git_entries()
                            .get_untracked()
                            .iter()
                            .any(|e| e.bucket == "Untracked" && e.path == focus)
                    {
                        let (lines, is_binary, truncated) =
                            read_untracked_preview_lines(&root, &focus);
                        store.tools().git().untracked_preview_path().set(focus);
                        store.tools().git().untracked_preview_lines().set(lines);
                        store
                            .tools()
                            .git()
                            .untracked_preview_binary()
                            .set(is_binary);
                        store
                            .tools()
                            .git()
                            .untracked_preview_truncated()
                            .set(truncated);
                    }
                }
            }
            Err(err) => Self::clear_git_state(store, err),
        }
        Ok(())
    }

    pub(super) fn apply_git_payload(store: Store<WorkbenchStore>, payload: GitRefreshPayload) {
        let upstream = payload.upstream.unwrap_or_default();
        if store.tools().git().git_upstream().get_untracked() != upstream {
            store.tools().git().git_upstream().set(upstream);
        }
        if store.tools().git().git_ahead().get_untracked() != payload.ahead {
            store.tools().git().git_ahead().set(payload.ahead);
        }
        if store.tools().git().git_behind().get_untracked() != payload.behind {
            store.tools().git().git_behind().set(payload.behind);
        }
        if store.tools().git().git_conflicts().get_untracked() != payload.conflicts {
            store.tools().git().git_conflicts().set(payload.conflicts);
        }
        if store.tools().git().git_branch_details().get_untracked() != payload.branch_details {
            store
                .tools()
                .git()
                .git_branch_details()
                .set(payload.branch_details);
        }
        if store.tools().git().git_remote_branches().get_untracked() != payload.remote_branches {
            store
                .tools()
                .git()
                .git_remote_branches()
                .set(payload.remote_branches);
        }
        Self::apply_git_state(
            store,
            payload.is_repo,
            payload.has_commits,
            payload.branch,
            payload.branches,
            payload.summary,
            payload.truncated,
            payload.entries,
            payload.files,
            payload.staged_truncated,
            payload.staged_files,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_git_state(
        store: Store<WorkbenchStore>,
        is_repo: bool,
        has_commits: bool,
        branch: String,
        branches: Vec<String>,
        summary: String,
        truncated: bool,
        entries: Vec<GitStatusEntryRow>,
        files: Vec<DiffFileRow>,
        staged_truncated: bool,
        staged_files: Vec<DiffFileRow>,
    ) {
        if store.tools().git().git_is_repo().get_untracked() != is_repo {
            store.tools().git().git_is_repo().set(is_repo);
        }
        if store.tools().git().git_has_commits().get_untracked() != has_commits {
            store.tools().git().git_has_commits().set(has_commits);
        }
        if store.tools().git().git_branch().get_untracked() != branch {
            store.tools().git().git_branch().set(branch);
        }
        if store.tools().git().git_branches().get_untracked() != branches {
            store.tools().git().git_branches().set(branches);
        }
        if !is_repo && store.tools().git().new_branch_form_open().get_untracked() {
            store.tools().git().new_branch_form_open().set(false);
            store
                .tools()
                .git()
                .draft_new_branch_name()
                .set(String::new());
        }
        if store.tools().git().git_status_summary().get_untracked() != summary {
            store.tools().git().git_status_summary().set(summary);
        }
        if store.tools().git().git_diff_truncated().get_untracked() != truncated {
            store.tools().git().git_diff_truncated().set(truncated);
        }
        if store.tools().git().git_entries().get_untracked() != entries {
            store.tools().git().git_entries().set(entries);
        }
        if store.tools().git().diff_files().get_untracked() != files {
            store.tools().git().diff_files().set(files);
        }
        if store.tools().git().staged_diff_truncated().get_untracked() != staged_truncated {
            store
                .tools()
                .git()
                .staged_diff_truncated()
                .set(staged_truncated);
        }
        if store.tools().git().staged_diff_files().get_untracked() != staged_files {
            store.tools().git().staged_diff_files().set(staged_files);
        }
        let preview_path = store.tools().git().untracked_preview_path().get_untracked();
        if !preview_path.is_empty() {
            let still_untracked = store
                .tools()
                .git()
                .git_entries()
                .get_untracked()
                .iter()
                .any(|e| e.bucket == "Untracked" && e.path == preview_path);
            if !still_untracked {
                store
                    .tools()
                    .git()
                    .untracked_preview_path()
                    .set(String::new());
                store
                    .tools()
                    .git()
                    .untracked_preview_lines()
                    .set(Vec::new());
                store.tools().git().untracked_preview_binary().set(false);
                store.tools().git().untracked_preview_truncated().set(false);
            }
        }
    }

    pub(super) fn clear_git_state(store: Store<WorkbenchStore>, summary: String) {
        if !store
            .tools()
            .git()
            .git_upstream()
            .get_untracked()
            .is_empty()
        {
            store.tools().git().git_upstream().set(String::new());
        }
        store.tools().git().git_ahead().set(0);
        store.tools().git().git_behind().set(0);
        if !store
            .tools()
            .git()
            .git_conflicts()
            .get_untracked()
            .is_empty()
        {
            store.tools().git().git_conflicts().set(Vec::new());
        }
        if !store
            .tools()
            .git()
            .git_branch_details()
            .get_untracked()
            .is_empty()
        {
            store.tools().git().git_branch_details().set(Vec::new());
        }
        if !store
            .tools()
            .git()
            .git_remote_branches()
            .get_untracked()
            .is_empty()
        {
            store.tools().git().git_remote_branches().set(Vec::new());
        }
        Self::apply_git_state(
            store,
            false,
            false,
            String::new(),
            Vec::new(),
            summary,
            false,
            Vec::new(),
            Vec::new(),
            false,
            Vec::new(),
        );
    }

    // === M9 Files Editor CRUD ===

    pub fn toggle_new_branch_form(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let next = !store.tools().git().new_branch_form_open().get_untracked();
        store.tools().git().new_branch_form_open().set(next);
        if !next {
            store
                .tools()
                .git()
                .draft_new_branch_name()
                .set(String::new());
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_checkout_branch(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        branch: &str,
        create: bool,
    ) -> Result<(), DesktopError> {
        self.git_checkout_branch_with_ctx(window_id, cx, None, branch, create)
    }

    pub(in crate::app) fn git_checkout_branch_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        branch: &str,
        create: bool,
    ) -> Result<(), DesktopError> {
        let trimmed = branch.trim().to_owned();
        if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入合法的分支名称（不能包含空格）",
            ))));
        }
        let msg = if create {
            format!("已创建并切换到分支：{trimmed}")
        } else {
            format!("已切换到分支：{trimmed}")
        };
        let write = GitWrite::new("success").changes(GitChange::Files);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            h.workspace_git_checkout_branch(pid, &trimmed, create)
                .map(|_| msg)
        })
    }

    pub fn set_diff_view_staged(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        staged: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.tools().git().diff_view_staged().set(staged);
        self.refresh_diff_with_ctx(window_id, cx, None)?;
        cx.flush_reactive()?;
        Ok(())
    }

    /// A read whose result only `window_id` shows. The newest one per operation wins.
    fn git_read(
        &self,
        window_id: WindowId,
        project_id: &WorkspaceRef,
        operation: &'static str,
        work: impl FnOnce(&LiliaHarnessRuntime, &WorkspaceRef, &CancelToken) -> TaskOutcome
        + Send
        + 'static,
    ) -> Task {
        let harness = self.harness_arc();
        let project_id = project_id.clone();
        Task::new(
            window_id,
            TaskKey::window(window_id, operation).viewing(project_id.key()),
            Policy::ReplacePrevious,
            move |cancel| {
                let guard = harness.read().expect("harness lock poisoned");
                work(&guard, &project_id, cancel)
            },
        )
    }

    /// Runs `action` after every earlier write in the same lanes of the repository. It returns the toast text.
    fn run_git_write(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        write: GitWrite,
        action: impl FnOnce(&LiliaHarnessRuntime, &WorkspaceRef) -> Result<String, HarnessError>
        + Send
        + 'static,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_workspace_ref(store)?;
        let mut key = write.lanes.key(&project_id.key());
        if let Some(root) = self.active_workspace_root(store)? {
            key = key.exclusive_on(repository_dir(&root));
        }
        if write.immediate && self.tasks.is_busy(&key) {
            return Err(git_error("仓库正在执行其他 Git 操作，请稍后重试").into());
        }
        let harness = self.harness_arc();
        let project = project_id.key();
        let (change, slow, transfer) = (write.change, write.slow, write.transfer);
        let work = move |_: &CancelToken| {
            let result = {
                let guard = harness.read().expect("harness lock poisoned");
                action(&guard, &project_id)
            };
            let guard = harness.read().expect("harness lock poisoned");
            write_outcome(&guard, &project_id, write, result)
        };
        let task = Task::new(window_id, key, Policy::Queue, work)
            .slow(slow)
            .transfer(transfer)
            .after(move |app, handled| {
                app.refresh_git_after_write(window_id, &project, change, handled);
            });
        self.run_task(cx, context, task)
    }

    fn refresh_git_after_write(
        &self,
        origin: WindowId,
        project_id: &str,
        change: GitChange,
        origin_updated: bool,
    ) {
        for (&window_id, session) in &self.windows {
            if active_workspace_id(session.store) != project_id {
                continue;
            }
            // The origin already shows the state after the write. It only needs a new refresh when
            // one that started earlier could overwrite that state, or when a fetch or push, which
            // run alongside other writes, may have delivered a state older than theirs.
            if window_id == origin
                && origin_updated
                && change != GitChange::RemoteRefs
                && !self
                    .tasks
                    .supersede(&TaskKey::window(window_id, GIT_REFRESH))
            {
                self.reload_visible_changes(session.store);
                continue;
            }
            self.tasks.dispatch(window_id, CodingMsg::RefreshDiff);
            let extra = match change {
                _ if window_id == origin && origin_updated => continue,
                GitChange::Index | GitChange::Commit | GitChange::RemoteRefs => continue,
                GitChange::Files => CodingMsg::RefreshWorkspaceFiles,
                GitChange::Stashes => CodingMsg::GitRefreshStashes,
                GitChange::Worktrees => CodingMsg::GitRefreshWorktrees,
            };
            self.tasks.dispatch(window_id, extra);
        }
    }

    fn run_git_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        write: GitWrite,
        toast_msg: String,
        action: impl FnOnce(&LiliaHarnessRuntime, &WorkspaceRef) -> Result<(), HarnessError>
        + Send
        + 'static,
    ) -> Result<(), DesktopError> {
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            action(h, pid).map(|()| toast_msg)
        })
    }

    pub fn git_stage_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
    ) -> Result<(), DesktopError> {
        self.git_stage_file_with_ctx(window_id, cx, None, path)
    }

    pub(in crate::app) fn git_stage_file_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
    ) -> Result<(), DesktopError> {
        let path_owned = path.to_owned();
        let msg = format!("已暂存文件：{path}");
        self.run_git_action(
            window_id,
            cx,
            context,
            GitWrite::new("success").lanes(Lanes::Index),
            msg,
            move |h, pid| h.workspace_git_stage_file(pid, &path_owned).map(|_| ()),
        )
    }

    pub fn git_unstage_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
    ) -> Result<(), DesktopError> {
        self.git_unstage_file_with_ctx(window_id, cx, None, path)
    }

    pub(in crate::app) fn git_unstage_file_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
    ) -> Result<(), DesktopError> {
        let path_owned = path.to_owned();
        let msg = format!("已取消暂存：{path}");
        self.run_git_action(
            window_id,
            cx,
            context,
            GitWrite::new("info").lanes(Lanes::Index),
            msg,
            move |h, pid| h.workspace_git_unstage_file(pid, &path_owned).map(|_| ()),
        )
    }

    pub fn git_discard_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
    ) -> Result<(), DesktopError> {
        let action = PendingConfirmAction::GitDiscardFile(path.to_owned());
        self.run_shown_git_target(window_id, cx, &action)
    }

    pub fn git_stage_hunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        self.git_stage_hunk_with_ctx(window_id, cx, None, path, hunk_index)
    }

    pub(in crate::app) fn git_stage_hunk_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let hunk = shown_hunk(session.store, path, hunk_index, false)?;
        let path_owned = path.to_owned();
        let msg = format!("已暂存 {path} 变更块 #{}", hunk_index + 1);
        let write = GitWrite::new("success").lanes(Lanes::Index);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            h.workspace_git_stage_hunk(pid, &path_owned, &hunk)
                .map(|_| msg)
        })
    }

    pub fn git_unstage_hunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        self.git_unstage_hunk_with_ctx(window_id, cx, None, path, hunk_index)
    }

    pub(in crate::app) fn git_unstage_hunk_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let hunk = shown_hunk(session.store, path, hunk_index, true)?;
        let path_owned = path.to_owned();
        let msg = format!("已取消暂存 {path} 变更块 #{}", hunk_index + 1);
        let write = GitWrite::new("info").lanes(Lanes::Index);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            h.workspace_git_unstage_hunk(pid, &path_owned, &hunk)
                .map(|_| msg)
        })
    }

    pub fn git_revert_hunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        let action = PendingConfirmAction::GitRevertHunk {
            path: path.to_owned(),
            hunk_index,
        };
        self.run_shown_git_target(window_id, cx, &action)
    }

    fn run_shown_git_target(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        action: &PendingConfirmAction,
    ) -> Result<(), DesktopError> {
        match self.shown_git_target(window_id, action)? {
            Some(target) => self.run_git_target(window_id, cx, target),
            None => Ok(()),
        }
    }

    /// Pins what the user is about to confirm. The write refuses to touch anything else.
    pub(in crate::app) fn shown_git_target(
        &self,
        window_id: WindowId,
        action: &PendingConfirmAction,
    ) -> Result<Option<GitTarget>, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(None);
        };
        let store = session.store;
        let target = match action {
            PendingConfirmAction::GitDiscardFile(path) => Some(ShownTarget::DiscardFile {
                file: self.file_version(store, path)?,
                shown: shown_file(store, path, false),
            }),
            PendingConfirmAction::GitRevertHunk { path, hunk_index } => {
                Some(ShownTarget::RevertHunk {
                    file: self.file_version(store, path)?,
                    hunk_index: *hunk_index,
                    hunk: shown_hunk(store, path, *hunk_index, false)?,
                })
            }
            PendingConfirmAction::GitStashPop(index) => Some(ShownTarget::PopStash {
                index: *index,
                commit: shown_stash(store, *index)?,
            }),
            _ => None,
        };
        Ok(target.map(|shown| GitTarget {
            project_id: active_workspace_id(store),
            shown,
        }))
    }

    pub(in crate::app) fn run_git_target(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        target: GitTarget,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if active_workspace_id(session.store) != target.project_id {
            return Err(git_error("当前项目已切换，请重新操作").into());
        }
        match target.shown {
            ShownTarget::DiscardFile { file, shown } => {
                if shown_file(session.store, &file.path, false) != shown {
                    return Err(changed().into());
                }
                let write = GitWrite::new("info")
                    .changes(GitChange::Files)
                    .lanes(Lanes::Index)
                    .immediate(true);
                self.run_git_write(window_id, cx, None, write, move |h, pid| {
                    file.ensure_unchanged()?;
                    h.workspace_git_discard_file(pid, &file.path)
                        .map(|_| format!("已放弃更改：{}", file.path))
                })
            }
            ShownTarget::RevertHunk {
                file,
                hunk_index,
                hunk,
            } => {
                let write = GitWrite::new("info").lanes(Lanes::Index);
                self.run_git_write(window_id, cx, None, write, move |h, pid| {
                    if !hunk.is_whole() {
                        file.ensure_unchanged()?;
                    }
                    h.workspace_git_revert_hunk(pid, &file.path, &hunk)
                        .map(|_| format!("已还原 {} 变更块 #{}", file.path, hunk_index + 1))
                })
            }
            ShownTarget::PopStash { index, commit } => {
                self.pop_stash(window_id, cx, None, index, commit)
            }
        }
    }

    fn file_version(
        &self,
        store: Store<WorkbenchStore>,
        path: &str,
    ) -> Result<FileVersion, DesktopError> {
        let root = self.active_workspace_root(store)?.unwrap_or_default();
        Ok(FileVersion::read(root, path))
    }

    pub fn git_stage_all_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.run_git_action(
            window_id,
            cx,
            context,
            GitWrite::new("success").lanes(Lanes::Index),
            String::from("已暂存全部更改"),
            move |h, pid| h.workspace_git_stage_all(pid).map(|_| ()),
        )
    }

    pub fn git_unstage_all_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.run_git_action(
            window_id,
            cx,
            context,
            GitWrite::new("info").lanes(Lanes::Index),
            String::from("已取消暂存全部更改"),
            move |h, pid| h.workspace_git_unstage_all(pid).map(|_| ()),
        )
    }

    pub fn load_untracked_diff_preview_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = rel_path.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let active_project = active_workspace_id(store);
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let task = Task::new(
            window_id,
            TaskKey::window(window_id, "git.untracked_preview").viewing(&active_project),
            Policy::ReplacePrevious,
            move |_| {
                let (lines, is_binary, truncated) = read_untracked_preview_lines(&root, &trimmed);
                TaskOutcome::done(CodingMsg::UntrackedDiffPreviewLoaded {
                    project_id: active_project,
                    rel_path: trimmed,
                    lines,
                    is_binary,
                    truncated,
                })
            },
        );
        self.run_task(cx, context, task)
    }

    pub fn git_commit_changes(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.git_commit_changes_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn git_commit_changes_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let message = store.tools().git().draft_commit_message().get_untracked();
        if message.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入提交说明",
            ))));
        }
        let amend = store.tools().git().git_commit_amend().get_untracked();
        let trimmed_msg = message.trim().to_owned();
        let write = GitWrite::new("success").commits(&trimmed_msg).slow();
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            let committed = h.workspace_git_commit_with_options(pid, &trimmed_msg, amend)?;
            let short_hash: String = committed.commit_hash.chars().take(8).collect();
            let verb = if amend {
                "修订提交成功"
            } else {
                "提交成功"
            };
            Ok(format!("{verb} ({short_hash})：{}", committed.summary))
        })
    }

    pub(super) fn commit_with_lanes(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: &str,
        commit: impl FnOnce(&LiliaHarnessRuntime) -> Result<String, HarnessError> + Send + 'static,
    ) -> Result<(), DesktopError> {
        let write = GitWrite::new("success").commits(message).slow();
        self.run_git_write(window_id, cx, context, write, move |h, _| commit(h))
    }

    pub(super) fn auto_load_focused_untracked_preview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.tools().git().diff_view_staged().get_untracked() {
            return Ok(());
        }
        let focus = store.shell().activity_focus_id().get_untracked();
        if focus.is_empty() || store.tools().git().untracked_preview_path().get_untracked() == focus
        {
            return Ok(());
        }
        let is_untracked = store
            .tools()
            .git()
            .git_entries()
            .get_untracked()
            .iter()
            .any(|e| e.bucket == "Untracked" && e.path == focus);
        if is_untracked {
            self.load_untracked_diff_preview_with_ctx(window_id, cx, context, &focus)?;
        }
        Ok(())
    }

    pub(super) fn git_transfer_action_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        op: &'static str,
    ) -> Result<(), DesktopError> {
        let write = GitWrite::new("success").transfer();
        let write = match op {
            "fetch" => write.changes(GitChange::RemoteRefs).lanes(Lanes::Fetch),
            "pull" => write.lanes(Lanes::Pull),
            _ => write.changes(GitChange::RemoteRefs).lanes(Lanes::Refs),
        };
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            let transfer = match op {
                "fetch" => h.workspace_git_fetch(pid, None, false),
                "pull" => h.workspace_git_pull(pid, None, None, false),
                _ => h.workspace_git_push(pid, None, None, false),
            }?;
            Ok(format_git_transfer_toast(op, &transfer.summary))
        })
    }

    pub(super) fn git_stash_push_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: Option<String>,
    ) -> Result<(), DesktopError> {
        let cleaned = message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let write = GitWrite::new("success").changes(GitChange::Stashes);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            h.workspace_git_stash_push(pid, cleaned.as_deref(), false)
                .map(|_| String::from("已将工作区更改暂存到 Stash"))
        })
    }

    pub(super) fn git_stash_pop_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let commit = shown_stash(session.store, index)?;
        self.pop_stash(window_id, cx, context, index, commit)
    }

    fn pop_stash(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
        commit: Option<String>,
    ) -> Result<(), DesktopError> {
        let msg = match index {
            Some(idx) => format!("已恢复并弹出 stash@{{{idx}}}"),
            None => String::from("已恢复并弹出最新 Stash"),
        };
        let write = stash_write("success", index);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            let index = find_stash(h, pid, commit.as_deref())?;
            h.workspace_git_stash_pop(pid, index).map(|_| msg)
        })
    }

    pub(super) fn git_stash_apply_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let commit = shown_stash(session.store, index)?;
        let msg = match index {
            Some(idx) => format!("已应用 stash@{{{idx}}}"),
            None => String::from("已应用最新 Stash"),
        };
        let write = stash_write("success", index);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            let index = find_stash(h, pid, commit.as_deref())?;
            h.workspace_git_stash_apply(pid, index).map(|_| msg)
        })
    }

    pub(super) fn git_stash_drop_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let commit = shown_stash(session.store, index)?;
        self.drop_stash(window_id, cx, context, index, commit)
    }

    fn drop_stash(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
        commit: Option<String>,
    ) -> Result<(), DesktopError> {
        let msg = match index {
            Some(idx) => format!("已删除 stash@{{{idx}}}"),
            None => String::from("已删除最新 Stash"),
        };
        let write = stash_write("info", index);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            let index = find_stash(h, pid, commit.as_deref())?;
            h.workspace_git_stash_drop(pid, index).map(|_| msg)
        })
    }

    /// Every change of the shown directory goes through here, so that no stashes of the old one
    /// stay.
    pub(in crate::app) fn show_workspace(
        &self,
        store: Store<WorkbenchStore>,
        project_id: &str,
        worktree_conversation_id: &str,
    ) {
        store.shell().active_project_id().set(project_id.to_owned());
        store
            .shell()
            .worktree_conversation_id()
            .set(worktree_conversation_id.to_owned());
        store.tools().git().git_stashes().set(Vec::new());
        self.reload_visible_stashes(store);
    }

    pub(in crate::app) fn reload_visible_stashes(&self, store: Store<WorkbenchStore>) {
        if store.tools().git().diff_subtab().get_untracked() != "stashes"
            || !is_dock_pane_front_untracked(store, WorkbenchTab::Diff)
        {
            return;
        }
        let window = self
            .windows
            .iter()
            .find(|(_, session)| session.store.store() == store.store());
        if let Some((window, _)) = window {
            self.tasks.dispatch(*window, CodingMsg::GitRefreshStashes);
        }
    }

    pub(super) fn refresh_git_stashes_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Ok(project_id) = self.active_workspace_ref(store) else {
            store.tools().git().git_stashes().set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        };
        let task = self.git_read(
            window_id,
            &project_id,
            "git.stashes",
            |harness, project_id, _| match load_git_stash_rows(harness, project_id) {
                Ok(rows) => TaskOutcome::done(CodingMsg::GitStashesLoaded {
                    project_id: project_id.key(),
                    result: Ok(rows),
                }),
                Err(err) => TaskOutcome::failed(err),
            },
        );
        self.run_task(cx, context, task)
    }

    pub(super) fn refresh_git_log_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Ok(project_id) = self.active_workspace_ref(store) else {
            store.tools().git().git_log_entries().set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        };
        let task = self.git_read(
            window_id,
            &project_id,
            "git.log",
            |harness, project_id, _| match load_git_log_rows(harness, project_id) {
                Ok(rows) => TaskOutcome::done(CodingMsg::GitLogLoaded {
                    project_id: project_id.key(),
                    result: Ok(rows),
                }),
                Err(err) => TaskOutcome::failed(err),
            },
        );
        self.run_task(cx, context, task)
    }

    pub(super) fn refresh_git_worktrees_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Ok(project_id) = self.active_workspace_ref(store) else {
            store.tools().git().git_worktrees().set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        };
        let task = self.git_read(
            window_id,
            &project_id,
            "git.worktrees",
            |harness, project_id, _| match load_git_worktree_rows(harness, project_id) {
                Ok(rows) => TaskOutcome::done(CodingMsg::GitWorktreesLoaded {
                    project_id: project_id.key(),
                    result: Ok(rows),
                }),
                Err(err) => TaskOutcome::failed(err),
            },
        );
        self.run_task(cx, context, task)
    }

    pub(super) fn git_worktree_add_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: String,
        branch: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed_path = path.trim().to_owned();
        if trimmed_path.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入工作树路径",
            ))));
        }
        let trimmed_branch = branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        store.tools().git().draft_worktree_path().set(String::new());
        store
            .tools()
            .git()
            .draft_worktree_branch()
            .set(String::new());
        let msg = format!("已创建工作树：{trimmed_path}");
        let write = GitWrite::new("success").changes(GitChange::Worktrees);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            let approved_root = h.paths().home().join("worktrees");
            h.workspace_git_worktree_add_under(
                pid,
                &approved_root,
                Path::new(&trimmed_path),
                trimmed_branch.as_deref(),
            )
            .map(|_| msg)
        })
    }

    /// The worktree of a conversation goes the way of that conversation, which also resets it, and
    /// one at work stays. Returns `false` for any other worktree, which the user is asked about here.
    pub(super) fn removal_goes_elsewhere(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(true);
        };
        let store = session.store;
        let real = |path: &str| Path::new(path.trim()).canonicalize().ok();
        let removed = real(path);
        let mut owners = Vec::new();
        let mut others = Vec::new();
        for conversation in self.harness_read().list_conversations()? {
            if let ConversationWorkspace::Worktree(worktree) = &conversation.workspace {
                if worktree.path == path.trim()
                    || removed.is_some() && real(&worktree.path) == removed
                {
                    owners.push(conversation);
                } else {
                    others.extend(real(&worktree.path));
                }
            }
        }
        let rows = store.tools().git().git_worktrees().get_untracked();
        others.extend(rows.iter().filter_map(|row| real(&row.path)));
        let contains_others = removed.as_ref().is_some_and(|removed| {
            others
                .iter()
                .any(|other| other != removed && other.starts_with(removed))
        });
        let is_main = rows
            .iter()
            .any(|row| row.is_main && removed.is_some() && real(&row.path) == removed);
        let refusal = if is_main {
            String::from("这是仓库的主工作树，不能移除")
        } else if contains_others {
            String::from("目录中还有其他工作树，不能移除")
        } else if owners.len() > 1 {
            let count = owners.len();
            let titles: Vec<String> = owners.into_iter().map(|owner| owner.title).collect();
            let titles = crate::app::workplace::quoted_titles(&titles);
            format!(
                "有 {count} 个会话在使用这个工作树：{titles}。请先在这些会话自己的菜单中删除会话，或删除工作树并选择“不再使用”"
            )
        } else if self.directory_in_use(store, path)? {
            String::from("会话正在运行，请先停止")
        } else if let Some(owner) = owners.first() {
            let end = WorkplaceMsg::EndWorktree {
                conversation_id: owner.id.as_str().to_owned(),
                end: WorktreeEnd::Remove,
            };
            self.handle_workplace_message(window_id, cx, context, end)?;
            return Ok(true);
        } else {
            return Ok(false);
        };
        self.show_toast(store, "warning", refusal);
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(true)
    }

    pub(super) fn git_worktree_remove_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        told_unsaved: Vec<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let force = session
            .store
            .tools()
            .git()
            .git_worktree_force_remove()
            .get_untracked();
        let trimmed = path.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let msg = if force {
            format!("已强制移除工作树：{trimmed}")
        } else {
            format!("已移除工作树：{trimmed}")
        };
        let write = GitWrite::new("info")
            .changes(GitChange::Worktrees)
            .removes(RemovedWorktree {
                workspaces: self.workspaces_under(&trimmed)?,
                told_unsaved,
                kept_for: Vec::new(),
            })
            .immediate(force);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            let approved_root = h.paths().home().join("worktrees");
            let path = Path::new(&trimmed);
            h.workspace_git_worktree_remove_under(pid, &approved_root, path, force)
                .map(|()| msg)
                .map_err(|error| {
                    if path.is_dir() && !path.join(".git").exists() {
                        git_error(
                            "该文件夹已不是工作树，无法移除。如不再需要它的记录，请在仓库中运行 git worktree prune 清理",
                        )
                    } else {
                        error
                    }
                })
        })
    }

    pub(super) fn expand_full_diff_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        const EXPANDED_DIFF_LIMIT: usize = 4 * 1024 * 1024;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = active_workspace_id(store);
        if project_id.is_empty() {
            return Ok(());
        }
        let parsed_project = WorkspaceRef::parse(&project_id)?;
        let task = self.git_read(
            window_id,
            &parsed_project,
            "git.full_diff",
            move |harness, pid, cancel| {
                let load = || {
                    let unstaged =
                        harness.workspace_git_diff_unstaged_with_limit(pid, EXPANDED_DIFF_LIMIT)?;
                    if cancel.is_cancelled() {
                        return Ok(TaskOutcome::default());
                    }
                    let staged =
                        harness.workspace_git_diff_staged_with_limit(pid, EXPANDED_DIFF_LIMIT)?;
                    let (files, truncated) = diff_file_rows_from_result_with_truncated(&unstaged);
                    let (staged_files, staged_truncated) =
                        diff_file_rows_from_result_with_truncated(&staged);
                    Ok(TaskOutcome::done(CodingMsg::FullDiffLoaded {
                        project_id,
                        files,
                        truncated,
                        staged_files,
                        staged_truncated,
                    }))
                };
                load().unwrap_or_else(TaskOutcome::failed)
            },
        );
        self.run_task(cx, context, task)
    }

    pub(super) fn inspect_git_commit_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        hash: &str,
    ) -> Result<(), DesktopError> {
        const COMMIT_PREVIEW_LIMIT: usize = 256 * 1024;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = active_workspace_id(store);
        if project_id.is_empty() || hash.trim().is_empty() {
            return Ok(());
        }
        let parsed_project = WorkspaceRef::parse(&project_id)?;
        let hash_owned = hash.trim().to_owned();
        let task = self.git_read(
            window_id,
            &parsed_project,
            "git.show_commit",
            move |harness, pid, _| {
                let shown =
                    harness.workspace_git_show_commit(pid, &hash_owned, COMMIT_PREVIEW_LIMIT);
                let (outcome, content, truncated, error) = match shown {
                    Ok((content, truncated)) => (TaskOutcome::default(), content, truncated, None),
                    Err(err) => {
                        let message = err.to_string();
                        let outcome = TaskOutcome::failed(err).shown_by_messages();
                        (outcome, String::new(), false, Some(message))
                    }
                };
                outcome.with(CodingMsg::GitCommitInspected {
                    project_id,
                    hash: hash_owned,
                    content,
                    truncated,
                    error,
                })
            },
        );
        self.run_task(cx, context, task)
    }

    pub(super) fn git_generate_commit_message_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_workspace_ref(store)?;
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let chosen = self.files_being_committed(store);
        store.tools().git().git_commit_generating().set(true);
        cx.flush_reactive()?;
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "git.commit_message").viewing(project_id.key());
        let task = Task::new(window_id, key, Policy::IgnoreNew, move |cancel| {
            let prepared = {
                let guard = harness.read().expect("harness lock poisoned");
                prepare_commit_message_request(
                    &guard,
                    &project_id,
                    (!active_conversation.is_empty()).then_some(active_conversation.as_str()),
                    chosen,
                )
            };
            if cancel.is_cancelled() {
                return TaskOutcome::default();
            }
            let result = prepared.and_then(|(turn_executor, profile_id, prompt, model)| {
                execute_commit_message_summary(
                    &turn_executor,
                    &profile_id,
                    &prompt,
                    model.as_deref(),
                )
            });
            TaskOutcome::done(CodingMsg::GitCommitMessageGenerated {
                project_id: project_id.key(),
                result,
            })
        })
        .slow(true)
        .after(move |app, _| {
            if let Some(session) = app.windows.get(&window_id) {
                let git = session.store.tools().git();
                git.git_commit_generating().set(false);
            }
        });
        self.run_task(cx, context, task)
    }

    pub(super) fn git_push_with_upstream_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let write = GitWrite::new("success")
            .changes(GitChange::RemoteRefs)
            .lanes(Lanes::Refs)
            .transfer();
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            let pushed = h.workspace_git_push(pid, None, None, true)?;
            Ok(format!(
                "已推送到 {}/{}",
                pushed.remote.unwrap_or_default(),
                pushed.branch.unwrap_or_default()
            ))
        })
    }

    pub(super) fn git_resolve_conflict_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        ours: bool,
    ) -> Result<(), DesktopError> {
        let path_owned = path.trim().to_owned();
        if path_owned.is_empty() {
            return Ok(());
        }
        let side = if ours {
            GitConflictSide::Ours
        } else {
            GitConflictSide::Theirs
        };
        let side_label = if ours {
            "当前 (Ours)"
        } else {
            "传入 (Theirs)"
        };
        let msg = format!("已使用{side_label}解决冲突：{path_owned}");
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let file = self.file_version(session.store, &path_owned)?;
        let write = GitWrite::new("success").lanes(Lanes::Index);
        self.run_git_write(window_id, cx, context, write, move |h, pid| {
            file.ensure_unchanged()?;
            h.workspace_git_resolve_conflict(pid, &path_owned, side)
                .map(|_| msg)
        })
    }

    pub(super) fn git_merge_abort_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.run_git_action(
            window_id,
            cx,
            context,
            GitWrite::new("info").immediate(true),
            String::from("已中止合并"),
            move |h, pid| h.workspace_git_merge_abort(pid).map(|_| ()),
        )
    }

    pub(super) fn git_rebase_continue_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.run_git_action(
            window_id,
            cx,
            context,
            GitWrite::new("success"),
            String::from("已继续变基"),
            move |h, pid| h.workspace_git_rebase_continue(pid).map(|_| ()),
        )
    }

    pub(super) fn git_delete_branch_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        branch: &str,
        force: bool,
    ) -> Result<(), DesktopError> {
        let branch_owned = branch.trim().to_owned();
        if branch_owned.is_empty() {
            return Ok(());
        }
        let msg = format!("已删除分支：{branch_owned}");
        self.run_git_action(
            window_id,
            cx,
            context,
            GitWrite::new("info").immediate(force),
            msg,
            move |h, pid| {
                h.workspace_git_branch_delete(pid, &branch_owned, force)
                    .map(|_| ())
            },
        )
    }

    pub(super) fn git_checkout_remote_branch_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        remote_ref: &str,
    ) -> Result<(), DesktopError> {
        let trimmed = remote_ref.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let local_name = trimmed
            .split_once('/')
            .map(|(_, b)| b)
            .unwrap_or(trimmed.as_str())
            .to_owned();
        let msg = format!("已检出远端分支：{local_name}");
        self.run_git_action(
            window_id,
            cx,
            context,
            GitWrite::new("success"),
            msg,
            move |h, pid| {
                h.workspace_git_checkout_branch(pid, &local_name, false)
                    .map(|_| ())
            },
        )
    }

    pub(super) fn git_stash_show_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_workspace_ref(store)?;
        let stash_ref = index
            .map(|i| format!("stash@{{{i}}}"))
            .unwrap_or_else(|| String::from("stash@{0}"));
        let task = self.git_read(
            window_id,
            &project_id,
            "git.stash_preview",
            move |harness, pid, _| match harness.workspace_git_stash_show(pid, index, 256 * 1024) {
                Ok(diff) => {
                    let (files, capped) = diff_file_rows_from_result_with_truncated(&diff);
                    TaskOutcome::done(CodingMsg::GitStashPreviewLoaded {
                        project_id: pid.key(),
                        stash_ref,
                        files,
                        truncated: diff.truncated || capped,
                        error: None,
                    })
                }
                Err(err) => TaskOutcome::failed(err),
            },
        );
        self.run_task(cx, context, task)
    }

    pub(super) fn confirm_git_inline_action_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let kind = store
            .tools()
            .git()
            .pending_git_confirm_kind()
            .get_untracked();
        let target = store
            .tools()
            .git()
            .pending_git_confirm_target()
            .get_untracked();
        store
            .tools()
            .git()
            .pending_git_confirm_kind()
            .set(String::new());
        store
            .tools()
            .git()
            .pending_git_confirm_target()
            .set(String::new());
        cx.flush_reactive()?;
        match kind.as_str() {
            "delete_branch" => {
                self.git_delete_branch_with_ctx(window_id, cx, context, &target, false)
            }
            "force_delete_branch" => {
                self.git_delete_branch_with_ctx(window_id, cx, context, &target, true)
            }
            "drop_stash" => {
                let idx = target.parse::<usize>().ok();
                let git = store.tools().git();
                let commit = git.pending_git_confirm_commit().get_untracked();
                self.drop_stash(window_id, cx, context, idx, Some(commit))
            }
            "remove_worktree" => {
                if self.removal_goes_elsewhere(window_id, cx, context, &target)? {
                    return Ok(());
                }
                let git = store.tools().git();
                let told = git.pending_git_confirm_unsaved().get_untracked();
                let unsaved = self.unsaved_files_under(&target)?;
                // Another window may have edited files that the question did not name.
                if unsaved.iter().any(|path| !told.contains(path)) {
                    let ask = CodingMsg::RequestGitInlineConfirm { kind, target };
                    return self.handle_coding_message(window_id, cx, context, ask);
                }
                self.git_worktree_remove_with_ctx(window_id, cx, context, &target, told)
            }
            "merge_abort" => self.git_merge_abort_with_ctx(window_id, cx, context),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GitChange {
    Index,
    Files,
    Commit,
    Stashes,
    Worktrees,
    /// A fetch or push: no index or working tree changes.
    RemoteRefs,
}

/// What a write touches. Writes sharing a lane run one at a time in order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum Lanes {
    /// Index and working tree only.
    Index,
    /// A push: moves remote refs, and must not publish commits made after it was requested.
    Refs,
    IndexAndRefs,
    /// A plain fetch. Git's ref locks make it safe next to the others.
    Fetch,
    /// Also reads `FETCH_HEAD`, which a fetch overwrites.
    Pull,
}

impl Lanes {
    pub(in crate::app) fn key(self, project_id: &str) -> TaskKey {
        let lane = |operation| TaskKey::project(project_id, operation);
        match self {
            Self::Index => lane("git.index"),
            Self::Refs => lane("git.refs"),
            Self::IndexAndRefs => lane("git.index").also("git.refs"),
            Self::Fetch => lane("git.fetch"),
            Self::Pull => lane("git.index").also("git.refs").also("git.fetch"),
        }
    }
}

struct GitWrite {
    change: GitChange,
    lanes: Lanes,
    toast_tone: &'static str,
    slow: bool,
    transfer: bool,
    immediate: bool,
    commit_message: String,
    removed: Option<RemovedWorktree>,
}

impl GitWrite {
    fn new(toast_tone: &'static str) -> Self {
        Self {
            change: GitChange::Index,
            lanes: Lanes::IndexAndRefs,
            toast_tone,
            slow: false,
            transfer: false,
            immediate: false,
            commit_message: String::new(),
            removed: None,
        }
    }

    fn removes(mut self, worktree: RemovedWorktree) -> Self {
        self.removed = Some(worktree);
        self
    }

    fn changes(mut self, change: GitChange) -> Self {
        self.change = change;
        self
    }

    fn commits(mut self, message: &str) -> Self {
        self.commit_message = message.to_owned();
        self.changes(GitChange::Commit)
    }

    fn lanes(mut self, lanes: Lanes) -> Self {
        self.lanes = lanes;
        self
    }

    /// Refused while other writes are unfinished, for writes that destroy work and cannot check
    /// that it is still the work the user saw.
    fn immediate(mut self, immediate: bool) -> Self {
        self.immediate = immediate;
        self
    }

    fn slow(mut self) -> Self {
        self.slow = true;
        self
    }

    fn transfer(mut self) -> Self {
        self.transfer = true;
        self.slow()
    }
}

pub(in crate::app) struct GitTarget {
    project_id: String,
    shown: ShownTarget,
}

enum ShownTarget {
    DiscardFile {
        file: FileVersion,
        shown: Option<DiffFileRow>,
    },
    RevertHunk {
        file: FileVersion,
        hunk_index: usize,
        hunk: ShownHunk,
    },
    PopStash {
        index: Option<usize>,
        commit: Option<String>,
    },
}

struct FileVersion {
    root: PathBuf,
    path: String,
    version: Option<(u128, u64)>,
}

impl FileVersion {
    fn read(root: PathBuf, path: &str) -> Self {
        Self {
            version: compute_workspace_file_mtime_and_hash(&root, path).ok(),
            path: path.to_owned(),
            root,
        }
    }

    fn ensure_unchanged(&self) -> Result<(), HarnessError> {
        let now = compute_workspace_file_mtime_and_hash(&self.root, &self.path).ok();
        (now == self.version).then_some(()).ok_or_else(changed)
    }
}

fn git_error(message: &str) -> HarnessError {
    HarnessError::Agent(message.to_owned())
}

fn changed() -> HarnessError {
    git_error("该改动已发生变化，请核对后重试")
}

fn stash_changed() -> HarnessError {
    git_error("暂存记录已发生变化，请核对后重试")
}

fn shown_file(store: Store<WorkbenchStore>, path: &str, staged: bool) -> Option<DiffFileRow> {
    let git = store.tools().git();
    let files = if staged {
        git.staged_diff_files().get_untracked()
    } else {
        git.diff_files().get_untracked()
    };
    files.into_iter().find(|file| file.path == path)
}

fn shown_hunk(
    store: Store<WorkbenchStore>,
    path: &str,
    index: usize,
    staged: bool,
) -> Result<ShownHunk, HarnessError> {
    let file = shown_file(store, path, staged).ok_or_else(changed)?;
    let hunk = file.hunks.into_iter().nth(index).ok_or_else(changed)?;
    Ok(ShownHunk {
        header: hunk.header,
        lines: hunk
            .lines
            .into_iter()
            .map(|line| line.prefix + &line.text)
            .collect(),
    })
}

pub(super) fn shown_stash_commit(store: Store<WorkbenchStore>, index: usize) -> Option<String> {
    let stashes = store.tools().git().git_stashes().get_untracked();
    let entry = stashes.into_iter().find(|entry| entry.index == index)?;
    Some(entry.commit)
}

/// The commit behind `index`. The latest entry is whichever is on top when the write runs.
fn shown_stash(
    store: Store<WorkbenchStore>,
    index: Option<usize>,
) -> Result<Option<String>, HarnessError> {
    index
        .map(|index| shown_stash_commit(store, index).ok_or_else(stash_changed))
        .transpose()
}

fn stash_write(toast_tone: &'static str, index: Option<usize>) -> GitWrite {
    GitWrite::new(toast_tone)
        .changes(GitChange::Stashes)
        .immediate(index.is_none())
}

fn find_stash(
    harness: &LiliaHarnessRuntime,
    project_id: &WorkspaceRef,
    commit: Option<&str>,
) -> Result<Option<usize>, HarnessError> {
    let Some(commit) = commit else {
        return Ok(None);
    };
    let stashes = harness.workspace_git_stash_list(project_id)?;
    let entry = stashes.into_iter().find(|entry| entry.commit == commit);
    entry
        .map(|entry| Some(entry.index))
        .ok_or_else(stash_changed)
}

fn git_state_outcome(
    harness: &LiliaHarnessRuntime,
    project_id: &WorkspaceRef,
    cancel: &CancelToken,
) -> TaskOutcome {
    let result = compute_git_refresh_payload(harness, project_id, cancel).map(Box::new);
    let outcome = match &result {
        Ok(_) => TaskOutcome::default(),
        Err(err) => TaskOutcome::failed(HarnessError::Agent(err.clone())).shown_by_messages(),
    };
    outcome.with(CodingMsg::GitStateRefreshed {
        project_id: project_id.key(),
        result,
    })
}

/// A failed write can still have changed the repository, so the state is reloaded either way.
fn write_outcome(
    harness: &LiliaHarnessRuntime,
    project_id: &WorkspaceRef,
    write: GitWrite,
    result: Result<String, HarnessError>,
) -> TaskOutcome {
    let project = project_id.key();
    let git =
        compute_git_refresh_payload(harness, project_id, &CancelToken::default()).map(Box::new);
    let toast_msg = match result {
        Ok(toast_msg) => toast_msg,
        Err(err) => {
            let outcome = TaskOutcome::failed(err).with(CodingMsg::GitStateRefreshed {
                project_id: project.clone(),
                result: git,
            });
            return match write.change {
                GitChange::Index | GitChange::Files | GitChange::Commit | GitChange::RemoteRefs => {
                    outcome
                }
                GitChange::Stashes => {
                    let outcome = outcome.with(CodingMsg::GitStashPreviewLoaded {
                        project_id: project.clone(),
                        stash_ref: String::new(),
                        files: Vec::new(),
                        truncated: false,
                        error: None,
                    });
                    match load_git_stash_rows(harness, project_id) {
                        Ok(rows) => outcome.with(CodingMsg::GitStashesLoaded {
                            project_id: project,
                            result: Ok(rows),
                        }),
                        Err(_) => outcome,
                    }
                }
                GitChange::Worktrees => match load_git_worktree_rows(harness, project_id) {
                    Ok(rows) => outcome.with(CodingMsg::GitWorktreesLoaded {
                        project_id: project,
                        result: Ok(rows),
                    }),
                    Err(_) => outcome,
                },
            };
        }
    };
    let toast_tone = write.toast_tone;
    match write.change {
        GitChange::Index | GitChange::Files | GitChange::RemoteRefs => {
            let outcome = TaskOutcome::done(CodingMsg::GitActionCompleted {
                project_id: project,
                toast_tone,
                toast_msg,
                git,
            });
            if write.change == GitChange::Files {
                outcome.with(CodingMsg::RefreshWorkspaceFiles)
            } else {
                outcome
            }
        }
        GitChange::Commit => TaskOutcome::done(CodingMsg::GitCommitCompleted {
            project_id: project,
            message: write.commit_message,
            toast_tone,
            toast_msg,
            git,
        }),
        GitChange::Stashes => TaskOutcome::done(CodingMsg::GitStashActionCompleted {
            project_id: project,
            toast_tone,
            toast_msg,
            git,
            stashes: load_git_stash_rows(harness, project_id).map_err(|err| err.to_string()),
        }),
        GitChange::Worktrees => TaskOutcome::done(CodingMsg::GitWorktreeActionCompleted {
            project_id: project,
            toast_tone,
            toast_msg,
            git,
            worktrees: load_git_worktree_rows(harness, project_id).map_err(|err| err.to_string()),
            removed: write.removed,
        }),
    }
}

/// The git directory shared by every worktree of the repository containing `root`.
pub(in crate::app) fn repository_dir(root: &Path) -> PathBuf {
    let root = &root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let read = |path: PathBuf| std::fs::read_to_string(path).ok();
    let found = root.ancestors().find_map(|dir| {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        let git_dir = dir.join(read(dot_git)?.trim().strip_prefix("gitdir:")?.trim());
        Some(match read(git_dir.join("commondir")) {
            Some(common) => git_dir.join(common.trim()),
            None => git_dir,
        })
    });
    let dir = found.unwrap_or_else(|| root.to_path_buf());
    dir.canonicalize().unwrap_or(dir)
}

fn load_git_stash_rows(
    harness: &LiliaHarnessRuntime,
    project_id: &WorkspaceRef,
) -> Result<Vec<GitStashEntryRow>, HarnessError> {
    harness.workspace_git_stash_list(project_id).map(|items| {
        items
            .into_iter()
            .map(|entry| GitStashEntryRow {
                index: entry.index,
                commit: entry.commit,
                reference: entry.reference,
                branch: entry.branch.unwrap_or_default(),
                message: entry.message,
            })
            .collect()
    })
}

fn load_git_worktree_rows(
    harness: &LiliaHarnessRuntime,
    project_id: &WorkspaceRef,
) -> Result<Vec<GitWorktreeRow>, HarnessError> {
    harness
        .workspace_git_worktree_list(project_id)
        .map(|items| {
            items
                .into_iter()
                .enumerate()
                .map(|(index, wt)| GitWorktreeRow {
                    // Git lists the main worktree first.
                    is_main: index == 0,
                    path: wt.path,
                    branch: wt.branch.unwrap_or_default(),
                    head: wt.head.unwrap_or_default(),
                    is_bare: wt.is_bare,
                    is_detached: wt.is_detached,
                    is_locked: wt.is_locked,
                    is_prunable: wt.is_prunable,
                })
                .collect()
        })
}

fn load_git_log_rows(
    harness: &LiliaHarnessRuntime,
    project_id: &WorkspaceRef,
) -> Result<Vec<GitLogEntryRow>, HarnessError> {
    harness
        .workspace_git_log(project_id, 50, None)
        .map(|items| {
            items
                .into_iter()
                .map(|entry| GitLogEntryRow {
                    hash: entry.hash,
                    short_hash: entry.short_hash,
                    author_name: entry.author_name,
                    timestamp: entry.timestamp,
                    subject: entry.subject,
                })
                .collect()
        })
}

pub(super) fn prepare_commit_message_request(
    harness: &LiliaHarnessRuntime,
    project_id: &WorkspaceRef,
    conversation_id: Option<&str>,
    chosen: Option<GitDiffResult>,
) -> Result<
    (
        lilia_harness::LiliaTurnExecutor,
        String,
        String,
        Option<String>,
    ),
    String,
> {
    let diff = match chosen {
        Some(chosen) => chosen,
        None => {
            let staged = harness
                .workspace_git_diff_staged(project_id)
                .map_err(|e| e.to_string())?;
            if staged.files.is_empty() {
                harness
                    .workspace_git_diff_unstaged(project_id)
                    .map_err(|e| e.to_string())?
            } else {
                staged
            }
        }
    };
    if diff.files.is_empty() {
        return Err(String::from("当前没有可用于生成提交说明的改动差异"));
    }
    let diff_snippet = format_diff_for_commit_prompt(&diff);
    let prompt = format!(
        "请根据以下 Git diff 生成一条简洁、准确的提交说明（仅输出最终提交说明文本，不要包含代码块标记或额外解释；第一行为简短主题句，如有必要可空一行附简明要点）：\n\n{diff_snippet}"
    );
    let profile_id = harness.active_profile_spec().profile_id.clone();
    let model_override = conversation_id
        .and_then(|tid| ConversationId::new(tid).ok())
        .and_then(|tid| harness.conversation_model_override(&tid));
    Ok((harness.turn_executor(), profile_id, prompt, model_override))
}

pub(super) fn execute_commit_message_summary(
    turn_executor: &lilia_harness::LiliaTurnExecutor,
    profile_id: &str,
    prompt: &str,
    model_override: Option<&str>,
) -> Result<String, String> {
    let raw = turn_executor
        .summarize_messages_with_model_override(profile_id, prompt, model_override)
        .map_err(|e| e.to_string())?;
    let cleaned = raw
        .trim()
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim()
        .to_owned();
    if cleaned.is_empty() {
        return Err(String::from("模型未返回有效的提交说明"));
    }
    Ok(cleaned)
}

pub(super) fn format_diff_for_commit_prompt(diff: &GitDiffResult) -> String {
    const MAX_PROMPT_CHARS: usize = 6000;
    let mut out = String::new();
    for file in &diff.files {
        out.push_str(&format!("--- {}\n", file.path));
        for hunk in &file.hunks {
            out.push_str(&format!("{}\n", hunk.header));
            for line in &hunk.lines {
                match line {
                    lilia_harness::DiffLine::Context(t) => out.push_str(&format!(" {t}\n")),
                    lilia_harness::DiffLine::Added(t) => out.push_str(&format!("+{t}\n")),
                    lilia_harness::DiffLine::Removed(t) => out.push_str(&format!("-{t}\n")),
                }
                if out.len() >= MAX_PROMPT_CHARS {
                    out.push_str("\n...(diff truncated)\n");
                    return out;
                }
            }
        }
    }
    out
}

pub(super) fn format_git_transfer_toast(op: &str, summary: &str) -> String {
    let verb = match op {
        "fetch" => "拉取远端索引",
        "pull" => "拉取并合并",
        "push" => "推送至远端",
        _ => op,
    };
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        format!("{verb}完成")
    } else {
        format!("{verb}完成：{trimmed}")
    }
}

fn check_running(cancel: &CancelToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err(String::from("已取消"));
    }
    Ok(())
}

pub(in crate::app) fn compute_git_refresh_payload(
    harness: &LiliaHarnessRuntime,
    project_id: &WorkspaceRef,
    cancel: &CancelToken,
) -> Result<GitRefreshPayload, String> {
    let snapshot = harness
        .workspace_git_status_detailed(project_id)
        .map_err(|err| err.to_string())?;
    check_running(cancel)?;
    let diff = harness
        .workspace_git_diff_unstaged(project_id)
        .map_err(|err| err.to_string())?;
    let summary = git_detailed_status_summary_text(&snapshot);
    let branch = snapshot.branch.clone().unwrap_or_default();
    let upstream = snapshot.upstream.clone();
    let ahead = snapshot.ahead;
    let behind = snapshot.behind;
    let conflicts: Vec<GitConflictEntryRow> = snapshot
        .unmerged
        .iter()
        .map(|entry| GitConflictEntryRow {
            path: entry.path.clone(),
            status: entry.status.clone(),
        })
        .collect();
    check_running(cancel)?;
    let branch_details: Vec<GitBranchDetailRow> = if snapshot.is_git_repo {
        harness
            .workspace_git_list_branch_details(project_id)
            .map(|list| {
                list.into_iter()
                    .map(|detail| GitBranchDetailRow {
                        name: detail.name,
                        is_current: detail.is_current,
                        upstream: detail.upstream.unwrap_or_default(),
                        ahead: detail.ahead,
                        behind: detail.behind,
                        gone: detail.gone,
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    check_running(cancel)?;
    let branches: Vec<String> = if !branch_details.is_empty() {
        branch_details.iter().map(|b| b.name.clone()).collect()
    } else if snapshot.is_git_repo {
        harness
            .workspace_git_list_branches(project_id)
            .map(|list| list.into_iter().map(|info| info.name).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    check_running(cancel)?;
    let remote_branches: Vec<GitRemoteBranchRow> = if snapshot.is_git_repo {
        harness
            .workspace_git_list_remote_branches(project_id, None)
            .map(|list| {
                list.into_iter()
                    .map(|rb| GitRemoteBranchRow {
                        name: rb.name,
                        remote: rb.remote,
                        branch: rb.branch,
                        commit: rb.commit,
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let (entries, entries_capped) =
        git_detailed_status_entries_from_snapshot_with_truncated(&snapshot);
    let (files, unstaged_capped) = diff_file_rows_from_result_with_truncated(&diff);
    check_running(cancel)?;
    let (staged_files, staged_truncated) = harness
        .workspace_git_diff_staged(project_id)
        .map(|d| {
            let (rows, capped) = diff_file_rows_from_result_with_truncated(&d);
            (rows, d.truncated || capped)
        })
        .unwrap_or_default();
    Ok(GitRefreshPayload {
        is_repo: snapshot.is_git_repo,
        has_commits: snapshot.has_commits,
        branch,
        branches,
        upstream,
        ahead,
        behind,
        conflicts,
        branch_details,
        remote_branches,
        summary,
        truncated: diff.truncated || unstaged_capped || entries_capped,
        entries,
        files,
        staged_truncated,
        staged_files,
    })
}

fn read_untracked_preview_lines(root: &Path, rel_path: &str) -> (Vec<String>, bool, bool) {
    const MAX_PREVIEW_BYTES: usize = 64 * 1024;
    const MAX_PREVIEW_LINES: usize = 200;

    let Ok(sandbox) = WorkspaceSandbox::new(root) else {
        return (Vec::new(), false, false);
    };
    let Ok(target) = sandbox.resolve_existing(rel_path) else {
        return (Vec::new(), false, false);
    };
    if !target.is_file() {
        return (Vec::new(), false, false);
    }
    let Ok(file) = std::fs::File::open(&target) else {
        return (Vec::new(), false, false);
    };
    let mut buf = Vec::with_capacity(MAX_PREVIEW_BYTES.min(8192));
    if file
        .take((MAX_PREVIEW_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return (Vec::new(), false, false);
    }
    let bytes_truncated = buf.len() > MAX_PREVIEW_BYTES;
    if bytes_truncated {
        buf.truncate(MAX_PREVIEW_BYTES);
    }
    if buf.contains(&0) {
        return (Vec::new(), true, false);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = Vec::new();
    let mut lines_truncated = false;
    for line in text.lines() {
        if lines.len() >= MAX_PREVIEW_LINES {
            lines_truncated = true;
            break;
        }
        lines.push(line.to_owned());
    }
    (lines, false, bytes_truncated || lines_truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untracked_preview_handles_text_truncation_and_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let small = dir.path().join("notes.txt");
        std::fs::write(&small, "hello\nworld\n").expect("write small");
        let (lines, is_binary, truncated) = read_untracked_preview_lines(dir.path(), "notes.txt");
        assert!(!is_binary);
        assert!(!truncated);
        assert_eq!(lines, vec!["hello", "world"]);

        let long_text: String = (1..=250).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.path().join("long.txt"), long_text).expect("write long");
        let (lines, is_binary, truncated) = read_untracked_preview_lines(dir.path(), "long.txt");
        assert!(!is_binary);
        assert!(truncated);
        assert_eq!(lines.len(), 200);

        std::fs::write(dir.path().join("bin.dat"), b"\x00\x01\x02hello").expect("write bin");
        let (lines, is_binary, truncated) = read_untracked_preview_lines(dir.path(), "bin.dat");
        assert!(is_binary);
        assert!(!truncated);
        assert!(lines.is_empty());
    }

    #[test]
    fn git_refresh_payload_lists_branches_and_tracks_branch_creation() {
        let home = tempfile::tempdir().expect("home tempdir");
        let repo = tempfile::tempdir().expect("repo tempdir");
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .env("GIT_TERMINAL_PROMPT", "0")
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "test@lilia.dev"]);
        run_git(&["config", "user.name", "Lilia Test"]);
        std::fs::write(repo.path().join("README.md"), "# Lilia\n").expect("write readme");
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-m", "init"]);

        let runtime = crate::tests::open_runtime(home.path(), lilia_harness::LiliaMode::Code)
            .expect("open harness runtime");
        let project = runtime
            .create_project(
                "git-branch-test",
                Some(repo.path().to_string_lossy().as_ref()),
            )
            .expect("create project");

        let before =
            compute_git_refresh_payload(&runtime, &(&project.id).into(), &CancelToken::default())
                .expect("initial refresh");
        assert!(before.is_repo);
        assert!(!before.branch.is_empty());
        assert!(before.branches.contains(&before.branch));

        runtime
            .workspace_git_checkout_branch(&project.id, "feat/p2-branch-switcher", true)
            .expect("create and checkout branch");
        let after =
            compute_git_refresh_payload(&runtime, &(&project.id).into(), &CancelToken::default())
                .expect("after checkout");
        assert_eq!(after.branch, "feat/p2-branch-switcher");
        assert!(
            after
                .branches
                .iter()
                .any(|b| b == "feat/p2-branch-switcher")
        );
        assert!(after.branches.iter().any(|b| b == &before.branch));
    }

    #[test]
    fn worktrees_and_links_into_a_repository_share_its_identity() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("sub")).expect("create repo");
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@lilia.dev"])
                .args(args)
                .current_dir(&repo)
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init"]);
        run_git(&["commit", "--allow-empty", "-m", "init"]);
        run_git(&["worktree", "add", "../linked"]);
        let identity = repository_dir(&repo);
        assert_eq!(repository_dir(&repo.join("sub")), identity);
        assert_eq!(repository_dir(&dir.path().join("linked")), identity);
        assert_ne!(repository_dir(dir.path()), identity);
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(repo.join("sub"), &link).expect("symlink");
            assert_eq!(repository_dir(&link), identity);
        }
    }
}
