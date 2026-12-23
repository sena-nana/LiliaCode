//! 会话的工作位置、同目录并行与合入，见 `docs/design/v1-product-plan.md` 第 3.1、3.5 节。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lilia_contracts::ConversationWorkspace;
use lilia_harness::{
    ConversationId, ConversationRunState, ConversationWorkspaces, HarnessError, LiliaTurnExecutor,
    MergeOverview, WorktreeRemoval, WorktreeUnfinished, directory_size,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use super::coding::{Lanes, repository_dir};
use super::tasks::{Policy, Task, TaskKey, TaskOutcome};
use super::{DesktopError, LiliaDesktopApp};
use crate::messages::{
    CodingMsg, DesktopMessage, MergeDone, ParallelChoice, PendingConfirmAction, ShellMsg,
    WorkplaceMsg, WorktreeEnd,
};
use crate::store::{
    ChangeView, ComposerStoreStoreFields, ConversationStoreStoreFields, GitStoreStoreFields,
    MergeStore, MergeStoreStoreFields, MergeTarget, ParallelWork, SettingsStoreStoreFields,
    ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab, WorkplaceStore, WorkplaceStoreStoreFields, WorktreeRow,
};

/// Creates the planned worktree of a conversation, if any, and names the directory it works in.
pub(super) fn prepare_directory(
    executor: &LiliaTurnExecutor,
    task: &ConversationId,
    prompt: &str,
    context: &RuntimeProgramContext<DesktopMessage>,
) -> Result<Option<PathBuf>, HarnessError> {
    let prepared = executor.prepare_conversation_workspace(task, prompt)?;
    if prepared.created {
        context.dispatch(WorkplaceMsg::WorktreeCreated(task.as_str().to_owned()).into());
    }
    Ok(prepared.directory)
}

/// Says what is still only in the worktree; `None` when nothing is.
pub(super) fn unfinished_summary(unfinished: &WorktreeUnfinished) -> Option<String> {
    if unfinished.is_finished() {
        return None;
    }
    let mut parts = Vec::new();
    if !unfinished.uncommitted_files.is_empty() {
        parts.push(format!(
            "{} 处未提交的改动",
            unfinished.uncommitted_files.len()
        ));
    }
    match unfinished.unmerged_commits {
        Some(0) => {}
        Some(commits) => parts.push(format!("{commits} 个未合入的提交")),
        None => parts.push(String::from("来源分支已不存在，无法确认提交是否已合入")),
    }
    Some(parts.join("、"))
}

const NAMED_IGNORED_FILES: usize = 3;

/// Names the files that only the worktree has although Git does not count them as changes.
pub(crate) fn ignored_files_note(files: &[String]) -> Option<String> {
    let named = files
        .iter()
        .take(NAMED_IGNORED_FILES)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("、");
    match files.len() {
        0 => None,
        count if count > NAMED_IGNORED_FILES => {
            Some(format!("被忽略的文件会一起删除：{named} 等 {count} 个。"))
        }
        _ => Some(format!("被忽略的文件会一起删除：{named}。")),
    }
}

impl LiliaDesktopApp {
    pub(super) fn handle_workplace_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: WorkplaceMsg,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let place = store.conversation().workplace();
        let merge = place.merge();
        match message {
            WorkplaceMsg::Choose { worktree } => {
                self.choose_workplace(window_id, cx, context, worktree)?
            }
            WorkplaceMsg::WorktreeUnavailable(task_id) => {
                let task = ConversationId::new(&task_id).map_err(HarnessError::from)?;
                // Nothing to take back once a message found the same reason.
                let _ = self
                    .harness_read()
                    .choose_conversation_workspace(&task, false);
                self.show_workplace(window_id, &task_id);
            }
            WorkplaceMsg::PlaceChanged(task_id) => {
                let shell = store.shell();
                if shell.active_task_id().get_untracked() == task_id {
                    let project = shell.active_project_id().get_untracked();
                    let project = (!project.is_empty()).then_some(project);
                    self.sync_store_from_harness(store, project.as_deref(), Some(&task_id), None)?;
                }
            }
            WorkplaceMsg::SetBranch(branch) => {
                place.branch().set(branch.clone());
                let task = self.active_conversation(store)?;
                self.harness_read().name_planned_branch(&task, &branch)?;
            }
            WorkplaceMsg::WorktreeCreated(task_id) => {
                self.reload_after_place_change(window_id, context, &task_id)?;
            }
            WorkplaceMsg::Parallel(choice) => {
                self.answer_parallel_work(window_id, cx, context, choice)?
            }
            WorkplaceMsg::ParallelReady(task_id) => {
                if store.shell().active_task_id().get_untracked() == task_id
                    && place.parallel().get_untracked().is_some()
                {
                    self.set_workplace(window_id, &task_id, true)?;
                    self.send_held_prompt(window_id, cx, context)?;
                }
            }
            WorkplaceMsg::OpenMerge => self.open_merge(window_id, cx, context)?,
            WorkplaceMsg::CloseMerge => merge.set(MergeStore::default()),
            WorkplaceMsg::MergeLoaded { task_id, result } => {
                if merge.task_id().get_untracked() == task_id {
                    show_overview(store, result);
                }
            }
            WorkplaceMsg::SetMergeTarget(target) => {
                merge.target().set(target);
                merge
                    .remove_worktree()
                    .set(target == MergeTarget::BaseBranch);
                merge.error().set(String::new());
            }
            WorkplaceMsg::SetMergeRemovesWorktree(remove) => merge.remove_worktree().set(remove),
            WorkplaceMsg::SetPullRequestTitle(title) => merge.pull_request_title().set(title),
            WorkplaceMsg::ConfirmMerge => self.merge_conversation(window_id, cx, context)?,
            WorkplaceMsg::MergeDone { task_id, result } => {
                self.finish_merge(window_id, cx, context, &task_id, result)?;
            }
            WorkplaceMsg::CommitBeforeMerge => {
                merge.set(MergeStore::default());
                let git = store.tools().git();
                if git.diff_subtab().get_untracked() != "changes" {
                    git.diff_subtab().set(String::from("changes"));
                }
                self.open_activity_detail(window_id, cx, WorkbenchTab::Diff, None)?;
                self.handle_coding_message(
                    window_id,
                    cx,
                    context,
                    CodingMsg::SetChangeView(ChangeView::Conversation),
                )?;
            }
            WorkplaceMsg::DraftConflictPrompt => {
                let base = place.base_branch().get_untracked();
                let conflicts = merge
                    .overview()
                    .get_untracked()
                    .and_then(|overview| {
                        overview
                            .preflight
                            .as_ref()
                            .ok()
                            .map(|preflight| preflight.conflicts.join("、"))
                    })
                    .unwrap_or_default();
                merge.set(MergeStore::default());
                self.set_active_draft_prompt(
                    window_id,
                    cx,
                    format!("把 {base} 合并到当前分支，解决这些文件的冲突后提交：{conflicts}"),
                );
            }
            WorkplaceMsg::EndWorktree { task_id, end } => {
                self.check_worktree(window_id, cx, context, &task_id, end)?;
            }
            WorkplaceMsg::WorktreeChecked {
                task_id,
                end,
                unfinished,
            } => {
                // The user has turned to another question since.
                if !store.shell().confirm_open().get_untracked() {
                    self.end_checked_worktree(window_id, cx, &task_id, end, unfinished)?;
                }
            }
            WorkplaceMsg::WorktreeRemoved { task_id, end } => {
                if end == WorktreeEnd::Delete {
                    self.delete_task(window_id, cx, &task_id)?;
                } else {
                    self.show_toast(store, "success", "已删除工作树");
                    self.reload_after_place_change(window_id, context, &task_id)?;
                }
                if store.settings().worktrees().get_untracked().is_some() {
                    self.load_worktree_rows(window_id, cx, context)?;
                }
            }
            WorkplaceMsg::LoadWorktrees => self.load_worktree_rows(window_id, cx, context)?,
            WorkplaceMsg::WorktreesLoaded(rows) => {
                store.settings().worktrees().set(Some(rows));
            }
        }
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)
    }

    fn active_conversation(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<ConversationId, DesktopError> {
        Ok(
            ConversationId::new(store.shell().active_task_id().get_untracked())
                .map_err(HarnessError::from)?,
        )
    }

    pub(super) fn sync_workplace(
        &self,
        store: Store<WorkbenchStore>,
        workspace: &ConversationWorkspace,
        started: bool,
        switched: bool,
    ) {
        let place = store.conversation().workplace();
        let mut next = WorkplaceStore::new(workspace, started);
        next.merge = place.merge().get_untracked();
        if !switched {
            next.parallel = place.parallel().get_untracked();
        }
        if place.get_untracked() != next {
            place.set(next);
        }
        let worktrees: BTreeSet<String> = self
            .harness_read()
            .conversation_worktrees()
            .unwrap_or_default()
            .into_iter()
            .map(|(task, _)| task.as_str().to_owned())
            .collect();
        if store.shell().worktree_task_ids().get_untracked() != worktrees {
            store.shell().worktree_task_ids().set(worktrees);
        }
    }

    fn show_workplace(&self, window_id: WindowId, task_id: &str) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        if store.shell().active_task_id().get_untracked() != task_id {
            return;
        }
        if let Ok(task) = ConversationId::new(task_id)
            && let Ok(workspace) = self.harness_read().conversation_workspace(&task)
        {
            let started = store.conversation().workplace().started().get_untracked();
            self.sync_workplace(store, &workspace, started, false);
        }
    }

    /// Shows the directory `task_id` now works in, in every window that shows the conversation.
    fn reload_after_place_change(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.tell_other_windows(window_id, || {
            WorkplaceMsg::PlaceChanged(task_id.to_owned()).into()
        });
        let active = store.shell().active_task_id().get_untracked();
        let project = store.shell().active_project_id().get_untracked();
        let project = (!project.is_empty()).then_some(project);
        let shown = if active.is_empty() { task_id } else { &active };
        match self.dispatch_context_for(window_id, context) {
            Some(context) => {
                self.spawn_load_task_selection(context, project, Some(shown.to_owned()), None);
                Ok(())
            }
            None => self.sync_store_from_harness(store, project.as_deref(), Some(shown), None),
        }
    }

    pub(super) fn tell_other_windows(
        &self,
        window_id: WindowId,
        message: impl Fn() -> DesktopMessage,
    ) {
        for (id, session) in &self.windows {
            if *id != window_id
                && let Some(context) = &session.program_context
            {
                context.dispatch(message());
            }
        }
    }

    fn set_workplace(
        &self,
        window_id: WindowId,
        task_id: &str,
        worktree: bool,
    ) -> Result<(), DesktopError> {
        let task = ConversationId::new(task_id).map_err(HarnessError::from)?;
        self.harness_read()
            .choose_conversation_workspace(&task, worktree)?;
        self.show_workplace(window_id, task_id);
        self.tell_other_windows(window_id, || {
            WorkplaceMsg::PlaceChanged(task_id.to_owned()).into()
        });
        Ok(())
    }

    fn choose_workplace(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        worktree: bool,
    ) -> Result<(), DesktopError> {
        let Some(task_id) = self.ensure_active_conversation(window_id)? else {
            return Ok(());
        };
        // Recorded right away: the next message may follow at once.
        self.set_workplace(window_id, &task_id, worktree)?;
        if worktree {
            self.check_worktree_base(window_id, cx, context, task_id, None)?;
        }
        Ok(())
    }

    /// Finds out whether the project of `task_id` can have a worktree, then goes on with `ready`.
    fn check_worktree_base(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task_id: String,
        ready: Option<WorkplaceMsg>,
    ) -> Result<(), DesktopError> {
        let task = ConversationId::new(&task_id).map_err(HarnessError::from)?;
        let project = self.harness_read().product_store().get_conversation(&task);
        let project = project.map_err(HarnessError::from)?.project_id;
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "workplace.choose");
        self.run_task(
            cx,
            context,
            Task::new(window_id, key, Policy::Queue, move |_| {
                let base = harness
                    .read()
                    .expect("harness lock poisoned")
                    .worktree_base(&project);
                match (base, ready) {
                    (Ok(_), Some(ready)) => TaskOutcome::done(ready),
                    (Ok(_), None) => TaskOutcome::default(),
                    (Err(error), ready) => {
                        let failed = TaskOutcome::failed(error);
                        if ready.is_some() {
                            failed
                        } else {
                            failed.with(WorkplaceMsg::WorktreeUnavailable(task_id))
                        }
                    }
                }
            }),
        )
    }

    /// The shown conversation, created first when the window shows none yet.
    fn ensure_active_conversation(
        &mut self,
        window_id: WindowId,
    ) -> Result<Option<String>, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(None);
        };
        let store = session.store;
        let active = store.shell().active_task_id().get_untracked();
        if !active.is_empty() {
            return Ok(Some(active));
        }
        let project = store.shell().active_project_id().get_untracked();
        let (project, task) = self.create_bound_task(&project)?;
        // Selecting another conversation replaces the draft with that conversation's own.
        let composer = store.conversation().composer();
        let prompt = composer.draft_prompt().get_untracked();
        let attachments = composer.composer_attachments().get_untracked();
        let parallel = store.conversation().workplace().parallel().get_untracked();
        self.sync_active_task_projection(window_id, store, Some(&project), Some(&task))?;
        composer.draft_prompt().set(prompt);
        composer.composer_attachments().set(attachments);
        store.conversation().workplace().parallel().set(parallel);
        Ok(Some(task))
    }

    /// Another conversation that is at work in the project directory `task_id` would use.
    fn parallel_work(&self, store: Store<WorkbenchStore>, task_id: &str) -> Option<ParallelWork> {
        let guard = self.harness_read();
        let place = |id: &str| {
            let task = ConversationId::new(id).ok()?;
            guard.conversation_workspace(&task).ok()
        };
        if !task_id.is_empty() && place(task_id)? != ConversationWorkspace::ProjectDirectory {
            return None;
        }
        let tasks = store.shell().tasks().get_untracked();
        let archived = store.shell().archived_task_ids().get_untracked();
        let project = tasks.iter().find(|task| task.id == task_id).map_or_else(
            || store.shell().active_project_id().get_untracked(),
            |task| task.project_id.clone(),
        );
        super::coding::workspace_root(&guard, &project).ok()??;
        // A turn that waits for an answer goes on in the same directory once it has one.
        let at_work = |id: &str| {
            self.windows
                .values()
                .any(|session| Self::is_task_generating(session.store, id))
                || ConversationId::new(id).is_ok_and(|task| {
                    matches!(
                        guard.run_states().state(&task),
                        ConversationRunState::Running | ConversationRunState::WaitingUser
                    )
                })
        };
        tasks
            .iter()
            .find(|task| {
                task.id != task_id
                    && !archived.contains(&task.id)
                    && task.project_id == project
                    && at_work(&task.id)
                    && place(&task.id) == Some(ConversationWorkspace::ProjectDirectory)
            })
            .map(|task| ParallelWork {
                task_id: task.id.clone(),
                title: task.title.clone(),
            })
    }

    /// Holds a message back while another conversation works in the same directory. A `prompt` that
    /// does not come from the composer is kept there until the user decided.
    pub(super) fn hold_for_parallel_work(
        &mut self,
        window_id: WindowId,
        cx: &AppContext,
        store: Store<WorkbenchStore>,
        task_id: &str,
        prompt: Option<&str>,
    ) -> bool {
        let place = store.conversation().workplace();
        if self.composer.parallel_accepted.remove(&window_id) {
            place.parallel().set(None);
            return false;
        }
        let Some(parallel) = self.parallel_work(store, task_id) else {
            place.parallel().set(None);
            return false;
        };
        place.parallel().set(Some(parallel));
        if let Some(prompt) = prompt {
            let draft = store.conversation().composer().draft_prompt();
            let draft = draft.get_untracked();
            let joined = if draft.trim().is_empty() {
                prompt.to_owned()
            } else {
                format!("{}\n\n{prompt}", draft.trim_end())
            };
            self.set_active_draft_prompt(window_id, cx, joined);
        }
        true
    }

    fn answer_parallel_work(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        choice: ParallelChoice,
    ) -> Result<(), DesktopError> {
        match choice {
            ParallelChoice::ProjectDirectory => self.send_held_prompt(window_id, cx, context),
            ParallelChoice::Worktree => {
                let Some(task_id) = self.ensure_active_conversation(window_id)? else {
                    return Ok(());
                };
                let ready = WorkplaceMsg::ParallelReady(task_id.clone());
                self.check_worktree_base(window_id, cx, context, task_id, Some(ready))
            }
            ParallelChoice::Wait => self.queue_held_prompt(window_id, cx),
        }
    }

    fn send_held_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let still_asked = self.windows.get(&window_id).is_some_and(|session| {
            let place = session.store.conversation().workplace();
            place.parallel().get_untracked().is_some()
        });
        if !still_asked {
            return Ok(());
        }
        self.composer.parallel_accepted.insert(window_id);
        let sent = match self.dispatch_context_for(window_id, context) {
            Some(context) => self.start_async_submit_prompt(window_id, cx, &context, None, true),
            None => self.submit_prompt(window_id, cx),
        };
        self.composer.parallel_accepted.remove(&window_id);
        sent
    }

    fn queue_held_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(task_id) = self.ensure_active_conversation(window_id)? else {
            return Ok(());
        };
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let composer = store.conversation().composer();
        let place = store.conversation().workplace();
        if place.parallel().get_untracked().is_none()
            || composer.editing_user_turn_index().get_untracked().is_some()
        {
            return Ok(());
        }
        let prompt = composer.draft_prompt().get_untracked();
        let attachments = composer.composer_attachments().get_untracked();
        if prompt.trim().is_empty() && attachments.is_empty() {
            return Ok(());
        }
        self.clear_active_draft(window_id, cx);
        self.persistence.remove_task_draft(&task_id);
        store.conversation().workplace().parallel().set(None);
        self.enqueue_prompt(store, &task_id, prompt, attachments);
        self.composer
            .waiting_for_directory
            .insert(task_id, window_id);
        self.show_toast(store, "info", "已加入待发送队列，另一个会话结束后自动发送");
        // The other conversation may have ended while the card was open.
        self.send_waiting_prompt(window_id, cx, None)
    }

    /// For a conversation that left its directory without a turn that ended.
    pub(super) fn directory_may_be_free(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.send_waiting_prompt(window_id, cx, None)?;
        self.tell_other_windows(window_id, || ShellMsg::RunStatesChanged.into());
        Ok(())
    }

    /// Sends the messages of this window that waited for the project directory, if it is free now.
    pub(super) fn send_waiting_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        for session in self.windows.values() {
            let shown = session.store;
            let parallel = shown.conversation().workplace().parallel();
            if parallel.get_untracked().is_some() {
                let active = shown.shell().active_task_id().get_untracked();
                let current = self.parallel_work(shown, &active);
                if parallel.get_untracked() != current {
                    parallel.set(current);
                }
            }
        }
        let waiting = self.composer.waiting_for_directory.clone();
        for (task_id, owner) in waiting {
            let owner = if self.windows.contains_key(&owner) {
                owner
            } else {
                WindowId::PRIMARY
            };
            if owner != window_id
                || self.is_task_running(store, &task_id)
                || self.parallel_work(store, &task_id).is_some()
            {
                continue;
            }
            self.composer.waiting_for_directory.remove(&task_id);
            if self.task_read_only_reason(store, &task_id).is_some() {
                continue;
            }
            let Some(item) = self.take_next_queued_prompt(store, &task_id) else {
                continue;
            };
            let sent = match self.dispatch_context_for(window_id, context) {
                Some(context) => {
                    self.dispatch_queued_prompt_async(window_id, cx, &context, &task_id, item)
                }
                None => self.dispatch_queued_prompt_sync(window_id, cx, &task_id, item),
            };
            if let Err(error) = sent {
                self.show_toast(store, "danger", error.to_string());
            }
        }
        Ok(())
    }

    fn open_merge(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let task = self.active_conversation(store)?;
        if self.is_task_running(store, task.as_str()) {
            self.show_toast(store, "warning", "会话正在运行，结束后再合入");
            return Ok(());
        }
        let title = store
            .shell()
            .tasks()
            .get_untracked()
            .into_iter()
            .find(|row| row.id == task.as_str())
            .map(|row| row.title)
            .unwrap_or_default();
        store.conversation().workplace().merge().set(MergeStore {
            open: true,
            task_id: task.as_str().to_owned(),
            pull_request_title: title.clone(),
            title,
            remove_worktree: true,
            ..MergeStore::default()
        });
        self.load_merge_overview(window_id, cx, context, task)
    }

    fn load_merge_overview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task: ConversationId,
    ) -> Result<(), DesktopError> {
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "workplace.merge.load");
        self.run_task(
            cx,
            context,
            Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
                let (overview, workspaces) = {
                    let guard = harness.read().expect("harness lock poisoned");
                    (guard.conversation_merge_overview(&task), guard.workspaces())
                };
                let overview = overview.map(|mut overview| {
                    if let Some(remote) = &overview.remote {
                        overview.pull_request = workspaces.supports_pull_request(&task, remote);
                    }
                    Box::new(overview)
                });
                TaskOutcome::done(WorkplaceMsg::MergeLoaded {
                    task_id: task.as_str().to_owned(),
                    result: overview.map_err(|error| error.to_string()),
                })
            }),
        )
    }

    /// Work that changes the repository of the project `task` belongs to.
    fn repository_key(&self, task: &ConversationId) -> Result<TaskKey, DesktopError> {
        let guard = self.harness_read();
        let workspace = guard.conversation_workspace_ref(task)?;
        let key = Lanes::IndexAndRefs.key(&workspace.key());
        Ok(
            match super::coding::workspace_root(&guard, &workspace.key())? {
                Some(root) => key.exclusive_on(repository_dir(&root)),
                None => key,
            },
        )
    }

    fn merge_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let merge = session.store.conversation().workplace().merge();
        let request = merge.get_untracked();
        let Some(overview) = request.overview.clone().filter(|_| request.can_confirm()) else {
            return Ok(());
        };
        if self.is_task_running(session.store, &request.task_id) {
            merge
                .error()
                .set(String::from("会话正在运行，结束后再合入"));
            return Ok(());
        }
        merge.busy().set(true);
        merge.error().set(String::new());
        let task = ConversationId::new(&request.task_id).map_err(HarnessError::from)?;
        let key = self.repository_key(&task)?;
        let workspaces = self.harness_read().workspaces();
        if request.remove_worktree {
            self.release_worktree(&task)?;
        }
        self.run_task(
            cx,
            context,
            Task::new(window_id, key, Policy::Queue, move |_| {
                TaskOutcome::done(WorkplaceMsg::MergeDone {
                    task_id: request.task_id.clone(),
                    result: carry_out(&workspaces, &task, &request, &overview),
                })
            })
            .slow(true),
        )
    }

    fn finish_merge(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task_id: &str,
        result: Result<MergeDone, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let merge = store.conversation().workplace().merge();
        let shown = merge.task_id().get_untracked() == task_id;
        match result {
            Err(error) if shown => {
                merge.busy().set(false);
                // The branches may have moved, so what the dialog shows is read again.
                let task = ConversationId::new(task_id).map_err(HarnessError::from)?;
                self.load_merge_overview(window_id, cx, context, task)?;
                merge.error().set(error);
                return Ok(());
            }
            Err(error) => self.show_toast(store, "danger", error),
            Ok(done) => {
                if shown {
                    merge.set(MergeStore::default());
                }
                self.show_toast(store, "success", done.message);
                if let Some(address) = done.pull_request
                    && let Err(error) = lilia_platform::launcher::open_external(&address)
                {
                    self.show_toast(store, "warning", format!("无法打开 {address}：{error}"));
                }
                if let Some(error) = done.removal_error {
                    self.show_toast(store, "warning", format!("工作树没有删除：{error}"));
                }
            }
        }
        self.reload_after_place_change(window_id, context, task_id)?;
        self.refresh_diff_with_ctx(window_id, cx, context)
    }

    /// Whether ending `task_id` first needs a look at its worktree. That look then goes on with
    /// `end`, after asking if something would be left behind.
    pub(super) fn worktree_needs_check(&self, task_id: &str) -> bool {
        ConversationId::new(task_id).is_ok_and(|task| {
            matches!(
                self.harness_read().conversation_workspace(&task),
                Ok(ConversationWorkspace::Worktree(worktree)) if Path::new(&worktree.path).exists()
            )
        })
    }

    fn check_worktree(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task_id: &str,
        end: WorktreeEnd,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if end != WorktreeEnd::Archive && self.is_task_running(store, task_id) {
            self.show_toast(store, "warning", "会话正在运行，请先停止");
            return Ok(());
        }
        let task = ConversationId::new(task_id).map_err(HarnessError::from)?;
        let task_id = task_id.to_owned();
        let workspaces = self.harness_read().workspaces();
        let key = TaskKey::window(window_id, "workplace.check");
        self.run_task(
            cx,
            context,
            Task::new(
                window_id,
                key,
                Policy::ReplacePrevious,
                move |_| match workspaces.unfinished(&task) {
                    Ok(unfinished) => TaskOutcome::done(WorkplaceMsg::WorktreeChecked {
                        task_id,
                        end,
                        unfinished: unfinished.map(Box::new),
                    }),
                    Err(error) => TaskOutcome::failed(error),
                },
            ),
        )
    }

    fn end_checked_worktree(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        end: WorktreeEnd,
        unfinished: Option<Box<WorktreeUnfinished>>,
    ) -> Result<(), DesktopError> {
        let finished = unfinished.as_ref().is_none_or(|left| left.is_finished());
        if end == WorktreeEnd::Archive && finished {
            return self.archive_task_immediately(window_id, cx, task_id);
        }
        self.request_confirm(
            window_id,
            cx,
            PendingConfirmAction::EndWorktree {
                task_id: task_id.to_owned(),
                end,
                unfinished,
            },
        )
    }

    /// Also removes what is `unfinished`, as the user was told.
    pub(super) fn end_worktree(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        end: WorktreeEnd,
        unfinished: Option<Box<WorktreeUnfinished>>,
    ) -> Result<(), DesktopError> {
        if end == WorktreeEnd::Archive {
            return self.archive_task_immediately(window_id, cx, task_id);
        }
        let task = ConversationId::new(task_id).map_err(HarnessError::from)?;
        let removal = match unfinished {
            Some(unfinished) if !unfinished.is_finished() => WorktreeRemoval::Discard(*unfinished),
            _ => WorktreeRemoval::Finished,
        };
        self.release_worktree(&task)?;
        let key = self.repository_key(&task)?;
        let task_id = task_id.to_owned();
        let workspaces = self.harness_read().workspaces();
        self.run_task(
            cx,
            None,
            Task::new(window_id, key, Policy::Queue, move |_| {
                match workspaces.remove(&task, removal) {
                    Ok(()) => TaskOutcome::done(WorkplaceMsg::WorktreeRemoved { task_id, end }),
                    Err(error) => TaskOutcome::failed(error),
                }
            })
            .slow(true),
        )
    }

    /// Ends the terminals and background processes in the worktree of `task`. Windows does not
    /// remove a directory that a process works in.
    fn release_worktree(&self, task: &ConversationId) -> Result<(), DesktopError> {
        let guard = self.harness_read();
        let ConversationWorkspace::Worktree(worktree) = guard.conversation_workspace(task)? else {
            return Ok(());
        };
        guard.agent_processes().stop_session(task.as_str());
        let Ok(root) = Path::new(&worktree.path).canonicalize() else {
            return Ok(());
        };
        let terminals = guard.terminal_service();
        for terminal in terminals.list_sessions() {
            if Path::new(&terminal.cwd)
                .canonicalize()
                .is_ok_and(|cwd| cwd.starts_with(&root))
            {
                let _ = terminals.close_session(&terminal.session_id);
            }
        }
        Ok(())
    }

    fn load_worktree_rows(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "workplace.worktrees");
        self.run_task(
            cx,
            context,
            Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
                let listed = {
                    let guard = harness.read().expect("harness lock poisoned");
                    guard
                        .conversation_worktrees()
                        .and_then(|worktrees| Ok((worktrees, guard.list_tasks()?)))
                };
                match listed {
                    Ok((worktrees, tasks)) => TaskOutcome::done(WorkplaceMsg::WorktreesLoaded(
                        worktrees
                            .into_iter()
                            .filter(|(_, worktree)| Path::new(&worktree.path).exists())
                            .map(|(id, worktree)| WorktreeRow {
                                title: tasks
                                    .iter()
                                    .find(|task| task.id == id)
                                    .map(|task| task.title.clone())
                                    .unwrap_or_default(),
                                task_id: id.as_str().to_owned(),
                                bytes: directory_size(Path::new(&worktree.path)),
                                branch: worktree.branch,
                            })
                            .collect(),
                    )),
                    Err(error) => TaskOutcome::failed(error),
                }
            }),
        )
    }
}

fn show_overview(store: Store<WorkbenchStore>, result: Result<Box<MergeOverview>, String>) {
    let merge = store.conversation().workplace().merge();
    match result {
        Ok(overview) => {
            let target = merge.target().get_untracked();
            let gone = match target {
                MergeTarget::BaseBranch => false,
                MergeTarget::PullRequest => !overview.pull_request,
                MergeTarget::Push => overview.remote.is_none() || overview.pull_request,
            };
            if gone {
                merge.target().set(MergeTarget::BaseBranch);
                merge.remove_worktree().set(true);
            }
            merge.overview().set(Some(Arc::new(*overview)));
        }
        Err(error) => merge.error().set(error),
    }
}

fn carry_out(
    workspaces: &ConversationWorkspaces,
    task: &ConversationId,
    request: &MergeStore,
    overview: &MergeOverview,
) -> Result<MergeDone, String> {
    let text = |error: HarnessError| error.to_string();
    let missing = || text(HarnessError::NoWorktree);
    let push = || {
        let remote = overview.remote.as_deref().ok_or_else(missing)?;
        workspaces.push(task, remote).map_err(text)?;
        Ok::<_, String>(remote)
    };
    let (message, pull_request, removal) = match request.target {
        MergeTarget::BaseBranch => {
            let preflight = overview.preflight.as_ref().map_err(|_| missing())?;
            workspaces.merge(task, preflight).map_err(text)?;
            (
                format!("已合入 {}", overview.base_branch),
                None,
                WorktreeRemoval::Finished,
            )
        }
        MergeTarget::PullRequest => {
            let title = request.pull_request_title.trim();
            let pull_request = workspaces
                .create_pull_request(task, push()?, title, "")
                .map_err(|error| format!("分支已推送，但没有创建 PR：{error}"))?;
            let message = if pull_request.created {
                "已创建 PR"
            } else {
                "已更新 PR"
            };
            (
                String::from(message),
                Some(pull_request.url),
                WorktreeRemoval::KeepBranch,
            )
        }
        MergeTarget::Push => {
            push()?;
            (
                format!("已推送 {}", overview.branch),
                None,
                WorktreeRemoval::KeepBranch,
            )
        }
    };
    let removal_error = request
        .remove_worktree
        .then(|| workspaces.remove(task, removal).err())
        .flatten()
        .map(text);
    Ok(MergeDone {
        message,
        pull_request,
        removal_error,
    })
}
