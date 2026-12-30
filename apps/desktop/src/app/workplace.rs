//! 会话的工作位置、同目录并行与合入，见 `docs/design/v1-product-plan.md` 第 3.1、3.5 节。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lilia_contracts::ConversationWorkspace;
use lilia_harness::{
    ConversationId, ConversationRunState, ConversationWorkspaces, HarnessError, LiliaTurnExecutor,
    MergeOverview, PullRequestOutcome, PullRequestSupport, WorktreeRemoval, WorktreeUnfinished,
    directory_size,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use super::coding::{Lanes, forget_skipped_editor_files, repository_dir, skip_editor_files};
use super::tasks::{Policy, Task, TaskKey, TaskOutcome};
use super::{DesktopError, LiliaDesktopApp};
use crate::messages::{
    CodingMsg, DesktopMessage, MergeDone, ParallelChoice, PendingConfirmAction, RemovedWorktree,
    ShellMsg, WorkplaceMsg, WorktreeEnd, WorktreeLeft,
};
use crate::store::{
    ChangeView, ComposerStoreStoreFields, ConversationStoreStoreFields, GitStoreStoreFields,
    MergeStore, MergeStoreStoreFields, MergeTarget, ParallelWork, SelectionLoad,
    SettingsStoreStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, WorkplaceStore, WorkplaceStoreStoreFields,
    WorktreeRow,
};

/// Creates the planned worktree of a conversation, if any, and names the directory it works in.
pub(super) fn prepare_directory(
    executor: &LiliaTurnExecutor,
    conversation: &ConversationId,
    prompt: &str,
    context: &RuntimeProgramContext<DesktopMessage>,
) -> Result<Option<PathBuf>, HarnessError> {
    let prepared = executor.prepare_conversation_workspace(conversation, prompt);
    // A failure may have changed the plan too.
    if prepared.as_ref().map_or(true, |prepared| prepared.created) {
        context.dispatch(WorkplaceMsg::PlaceSettled(conversation.as_str().to_owned()).into());
    }
    Ok(prepared?.directory)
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

const NAMED_FILES: usize = 3;

/// Names the files that only the worktree has although Git does not count them as changes.
pub(crate) fn ignored_files_note(files: &[String]) -> Option<String> {
    named_files(files).map(|files| format!("删除工作树会一起删除没有纳入 Git 的内容：{files}。"))
}

pub(crate) fn kept_worktree_note(shared_with: &[String]) -> String {
    let titles = quoted_titles(shared_with);
    format!("工作树和分支会保留，因为会话{titles}也在使用")
}

/// Names each title once, however many conversations have it.
pub(super) fn quoted_titles(titles: &[String]) -> String {
    titles
        .iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|title| format!("“{title}”"))
        .collect::<Vec<_>>()
        .join("、")
}

/// What to do with a worktree after the user agreed to lose what is `left`, or to leave it to the
/// conversations it is `shared_with`.
pub(super) fn removal_as_told(left: WorktreeLeft, shared_with: &[String]) -> WorktreeRemoval {
    if !shared_with.is_empty() {
        return WorktreeRemoval::KeepForOthers;
    }
    match left {
        Ok(Some(left)) if left.is_finished() => WorktreeRemoval::Finished {
            ignored: left.ignored_files,
        },
        Ok(Some(left)) => WorktreeRemoval::Discard(*left),
        Ok(None) => WorktreeRemoval::Finished {
            ignored: Vec::new(),
        },
        Err(_) => WorktreeRemoval::LeaveBehind,
    }
}

pub(super) fn forked_message(title: &str) -> String {
    format!("已分叉新会话：{title}")
}

pub(crate) fn unsaved_files_note(files: &[String]) -> Option<String> {
    named_files(files).map(|files| format!("这些文件的修改还没有保存，会一起丢失：{files}。"))
}

fn named_files(files: &[String]) -> Option<String> {
    let named = files
        .iter()
        .take(NAMED_FILES)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("、");
    match files.len() {
        0 => None,
        count if count > NAMED_FILES => Some(format!("{named} 等 {count} 项")),
        _ => Some(named),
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
            WorkplaceMsg::WorktreeUnavailable(conversation_id) => {
                let conversation =
                    ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
                // Nothing to take back once a message found the same reason.
                let _ = self
                    .harness_read()
                    .choose_conversation_workspace(&conversation, false);
                self.show_workplace(window_id, &conversation_id);
            }
            WorkplaceMsg::PlaceChanged(conversation_id) => {
                let shell = store.shell();
                if shell.active_conversation_id().get_untracked() == conversation_id {
                    let project = shell.active_project_id().get_untracked();
                    let project = (!project.is_empty()).then_some(project);
                    self.sync_store_from_harness(
                        window_id,
                        project.as_deref(),
                        Some(&conversation_id),
                        None,
                    )?;
                }
            }
            WorkplaceMsg::SetBranch(branch) => {
                place.branch().set(branch.clone());
                let conversation = self.active_conversation(store)?;
                self.harness_read()
                    .name_planned_branch(&conversation, &branch)?;
            }
            WorkplaceMsg::PlaceSettled(conversation_id) => {
                self.reload_after_place_change(window_id, context, &conversation_id)?;
            }
            WorkplaceMsg::Parallel(choice) => {
                self.answer_parallel_work(window_id, cx, context, choice)?
            }
            WorkplaceMsg::ParallelReady(conversation_id) => {
                if store.shell().active_conversation_id().get_untracked() == conversation_id
                    && place.parallel().get_untracked().is_some()
                {
                    self.set_workplace(window_id, &conversation_id, true)?;
                    self.send_held_prompt(window_id, cx, context)?;
                }
            }
            WorkplaceMsg::OpenMerge => self.open_merge(window_id, cx, context)?,
            WorkplaceMsg::CloseMerge => merge.set(MergeStore::default()),
            WorkplaceMsg::MergeLoaded {
                conversation_id,
                result,
            } => {
                if merge.conversation_id().get_untracked() == conversation_id {
                    let unsaved = self.unsaved_files_beside(&conversation_id);
                    show_overview(store, result, unsaved.into_iter().collect());
                }
            }
            WorkplaceMsg::SetMergeTarget(target) => {
                merge.target().set(target);
                merge.pull_request_lost().set(false);
                merge
                    .remove_worktree()
                    .set(merge.get_untracked().removes_by_default());
                merge.error().set(String::new());
            }
            WorkplaceMsg::SetMergeRemovesWorktree(remove) => merge.remove_worktree().set(remove),
            WorkplaceMsg::SetPullRequestTitle(title) => merge.pull_request_title().set(title),
            WorkplaceMsg::ConfirmMerge => self.merge_conversation(window_id, cx, context)?,
            WorkplaceMsg::MergeDone {
                conversation_id,
                result,
            } => {
                self.finish_merge(window_id, cx, context, &conversation_id, result)?;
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
            WorkplaceMsg::EndWorktree {
                conversation_id,
                end,
            } => {
                self.check_worktree(window_id, cx, context, &conversation_id, end)?;
            }
            WorkplaceMsg::WorktreeChecked {
                conversation_id,
                end,
                left,
                shared_with,
            } => {
                // The user has turned to another question since.
                if !store.shell().confirm_open().get_untracked() {
                    self.end_checked_worktree(
                        window_id,
                        cx,
                        &conversation_id,
                        end,
                        left,
                        shared_with,
                    )?;
                }
            }
            WorkplaceMsg::WorktreeRemoved {
                conversation_id,
                end,
                left_behind,
                removed,
            } => {
                let lost = self.drop_removed_files(&removed);
                if end == WorktreeEnd::Delete {
                    self.delete_conversation_noting(window_id, cx, &conversation_id, lost)?;
                } else {
                    let done = if !removed.kept_for.is_empty() {
                        let titles = quoted_titles(&removed.kept_for);
                        format!("已不再使用该工作树，会话{titles}仍在使用")
                    } else if left_behind {
                        String::from("已不再使用该工作树")
                    } else {
                        String::from("已删除工作树")
                    };
                    self.show_done(store, "success", &done, lost);
                    self.reload_after_place_change(window_id, context, &conversation_id)?;
                }
                if store.settings().worktrees().get_untracked().is_some() {
                    self.load_worktree_rows(window_id, cx, context)?;
                }
                if !store
                    .tools()
                    .git()
                    .git_worktrees()
                    .get_untracked()
                    .is_empty()
                {
                    let refresh = CodingMsg::GitRefreshWorktrees;
                    self.handle_coding_message(window_id, cx, context, refresh)?;
                }
            }
            WorkplaceMsg::Forked {
                title,
                uncommitted_files,
            } => {
                let forked = forked_message(&title);
                match named_files(&uncommitted_files) {
                    Some(files) => self.show_toast(
                        store,
                        "warning",
                        format!("{forked}。原工作树中没有提交的修改不会带过去：{files}"),
                    ),
                    None => self.show_toast(store, "success", forked),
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
            ConversationId::new(store.shell().active_conversation_id().get_untracked())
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
            .map(|(conversation, _)| conversation.as_str().to_owned())
            .collect();
        if store.shell().worktree_conversation_ids().get_untracked() != worktrees {
            store.shell().worktree_conversation_ids().set(worktrees);
        }
    }

    fn show_workplace(&self, window_id: WindowId, conversation_id: &str) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        if store.shell().active_conversation_id().get_untracked() != conversation_id {
            return;
        }
        if let Ok(conversation) = ConversationId::new(conversation_id)
            && let Ok(workspace) = self.harness_read().conversation_workspace(&conversation)
        {
            let started = store.conversation().workplace().started().get_untracked();
            self.sync_workplace(store, &workspace, started, false);
        }
    }

    /// Shows the directory `conversation_id` now works in, in every window that shows the conversation.
    fn reload_after_place_change(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.tell_other_windows(window_id, || {
            WorkplaceMsg::PlaceChanged(conversation_id.to_owned()).into()
        });
        let active = store.shell().active_conversation_id().get_untracked();
        let project = store.shell().active_project_id().get_untracked();
        let project = (!project.is_empty()).then_some(project);
        let shown = if active.is_empty() {
            conversation_id
        } else {
            &active
        };
        match self.dispatch_context_for(window_id, context) {
            Some(context) => {
                let shown = SelectionLoad {
                    project_id: project,
                    conversation_id: Some(shown.to_owned()),
                    current_conversation_id: None,
                };
                self.spawn_reload_selection(context, store, shown);
                Ok(())
            }
            None => self.sync_store_from_harness(window_id, project.as_deref(), Some(shown), None),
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
        conversation_id: &str,
        worktree: bool,
    ) -> Result<(), DesktopError> {
        let conversation = ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        self.harness_read()
            .choose_conversation_workspace(&conversation, worktree)?;
        self.show_workplace(window_id, conversation_id);
        self.tell_other_windows(window_id, || {
            WorkplaceMsg::PlaceChanged(conversation_id.to_owned()).into()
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
        let Some(conversation_id) = self.ensure_active_conversation(window_id, cx)? else {
            return Ok(());
        };
        // Recorded right away: the next message may follow at once.
        self.set_workplace(window_id, &conversation_id, worktree)?;
        if worktree {
            self.check_worktree_base(window_id, cx, context, conversation_id, None)?;
        }
        Ok(())
    }

    /// Finds out whether the project of `conversation_id` can have a worktree, then goes on with `ready`.
    fn check_worktree_base(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        conversation_id: String,
        ready: Option<WorkplaceMsg>,
    ) -> Result<(), DesktopError> {
        let conversation = ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let project = self
            .harness_read()
            .product_store()
            .get_conversation(&conversation);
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
                            failed.with(WorkplaceMsg::WorktreeUnavailable(conversation_id))
                        }
                    }
                }
            }),
        )
    }

    /// The shown conversation, created first when the window shows none yet.
    pub(super) fn ensure_active_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<Option<String>, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(None);
        };
        let store = session.store;
        let active = store.shell().active_conversation_id().get_untracked();
        if !active.is_empty() {
            return Ok(Some(active));
        }
        let project = store.shell().active_project_id().get_untracked();
        let (project, conversation) = self.begin_conversation(window_id, &project)?;
        let composer = store.conversation().composer();
        let prompt = composer.draft_prompt().get_untracked();
        let attachments = composer.composer_attachments().get_untracked();
        let parallel = store.conversation().workplace().parallel().get_untracked();
        // Shows the draft of the conversation that is selected.
        self.persistence
            .set_conversation_draft(&conversation, prompt, attachments);
        self.activate_created_conversation(window_id, cx, &project, &conversation)?;
        self.remove_new_conversation_draft(window_id);
        self.persist_drafts_sync();
        store.conversation().workplace().parallel().set(parallel);
        let skipped = forget_skipped_editor_files(store, &active);
        skip_editor_files(store, &conversation, skipped);
        Ok(Some(conversation))
    }

    /// Another conversation that is at work in the project directory `conversation_id` would use.
    fn parallel_work(
        &self,
        store: Store<WorkbenchStore>,
        conversation_id: &str,
    ) -> Option<ParallelWork> {
        let guard = self.harness_read();
        let place = |id: &str| {
            let conversation = ConversationId::new(id).ok()?;
            guard.conversation_workspace(&conversation).ok()
        };
        if !conversation_id.is_empty()
            && place(conversation_id)? != ConversationWorkspace::ProjectDirectory
        {
            return None;
        }
        let conversations = store.shell().conversations().get_untracked();
        let archived = store.shell().archived_conversation_ids().get_untracked();
        let project = conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id)
            .map_or_else(
                || store.shell().active_project_id().get_untracked(),
                |conversation| conversation.project_id.clone(),
            );
        super::coding::workspace_root(&guard, &project).ok()??;
        // A turn that waits for an answer goes on in the same directory once it has one.
        let at_work = |id: &str| {
            self.windows
                .values()
                .any(|session| Self::is_conversation_generating(session.store, id))
                || ConversationId::new(id).is_ok_and(|conversation| {
                    matches!(
                        guard.run_states().state(&conversation),
                        ConversationRunState::Running | ConversationRunState::WaitingUser
                    )
                })
        };
        conversations
            .iter()
            .find(|conversation| {
                conversation.id != conversation_id
                    && !archived.contains(&conversation.id)
                    && conversation.project_id == project
                    && at_work(&conversation.id)
                    && place(&conversation.id) == Some(ConversationWorkspace::ProjectDirectory)
            })
            .map(|conversation| ParallelWork {
                conversation_id: conversation.id.clone(),
                title: conversation.title.clone(),
            })
    }

    /// Holds a message back while another conversation works in the same directory. A `prompt` that
    /// does not come from the composer is kept there until the user decided.
    pub(super) fn hold_for_parallel_work(
        &mut self,
        window_id: WindowId,
        cx: &AppContext,
        store: Store<WorkbenchStore>,
        conversation_id: &str,
        prompt: Option<&str>,
    ) -> bool {
        let place = store.conversation().workplace();
        if self.composer.parallel_accepted.remove(&window_id) {
            place.parallel().set(None);
            return false;
        }
        let Some(parallel) = self.parallel_work(store, conversation_id) else {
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
                let Some(conversation_id) = self.ensure_active_conversation(window_id, cx)? else {
                    return Ok(());
                };
                let ready = WorkplaceMsg::ParallelReady(conversation_id.clone());
                self.check_worktree_base(window_id, cx, context, conversation_id, Some(ready))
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
        let Some(conversation_id) = self.ensure_active_conversation(window_id, cx)? else {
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
        self.hold_to_shown_modes(store)?;
        let editor = self.capture_editor_context(window_id, cx);
        self.clear_active_draft(window_id, cx);
        self.persistence.remove_conversation_draft(&conversation_id);
        store.conversation().workplace().parallel().set(None);
        self.enqueue_prompt(store, &conversation_id, prompt, attachments, editor);
        forget_skipped_editor_files(store, &conversation_id);
        self.composer
            .waiting_for_directory
            .insert(conversation_id, window_id);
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
        self.tasks.dispatch(window_id, ShellMsg::RunStatesChanged);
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
        let parallel = store.conversation().workplace().parallel();
        if parallel.get_untracked().is_some() {
            let active = store.shell().active_conversation_id().get_untracked();
            let current = self.parallel_work(store, &active);
            if parallel.get_untracked() != current {
                parallel.set(current);
            }
        }
        let waiting = self.composer.waiting_for_directory.clone();
        for (conversation_id, owner) in waiting {
            let is_mine = if self.windows.contains_key(&owner) {
                owner == window_id
            } else {
                self.is_first_window(window_id)
            };
            if !is_mine
                || self.is_conversation_running(store, &conversation_id)
                || self.parallel_work(store, &conversation_id).is_some()
            {
                continue;
            }
            self.composer.waiting_for_directory.remove(&conversation_id);
            if self
                .conversation_read_only_reason(store, &conversation_id)
                .is_some()
            {
                continue;
            }
            let Some(item) = self.take_next_queued_prompt(store, &conversation_id) else {
                continue;
            };
            let sent = match self.dispatch_context_for(window_id, context) {
                Some(context) => self.dispatch_queued_prompt_async(
                    window_id,
                    cx,
                    &context,
                    &conversation_id,
                    item,
                ),
                None => self.dispatch_queued_prompt_sync(window_id, cx, &conversation_id, item),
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
        let conversation = self.active_conversation(store)?;
        if self.is_conversation_running(store, conversation.as_str()) {
            self.show_toast(store, "warning", "会话正在运行，结束后再合入");
            return Ok(());
        }
        let title = store
            .shell()
            .conversations()
            .get_untracked()
            .into_iter()
            .find(|row| row.id == conversation.as_str())
            .map(|row| row.title)
            .unwrap_or_default();
        store.conversation().workplace().merge().set(MergeStore {
            open: true,
            conversation_id: conversation.as_str().to_owned(),
            pull_request_title: title.clone(),
            title,
            ..MergeStore::default()
        });
        self.load_merge_overview(window_id, cx, context, conversation)
    }

    fn load_merge_overview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        conversation: ConversationId,
    ) -> Result<(), DesktopError> {
        let workspaces = self.harness_read().workspaces();
        let key = TaskKey::window(window_id, "workplace.merge.load");
        self.run_task(
            cx,
            context,
            Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
                let overview = workspaces
                    .merge_overview(&conversation)
                    .map(|mut overview| {
                        if let Some(remote) = &overview.remote {
                            overview.pull_request =
                                workspaces.pull_request_support(&conversation, remote).ok();
                        }
                        Box::new(overview)
                    });
                TaskOutcome::done(WorkplaceMsg::MergeLoaded {
                    conversation_id: conversation.as_str().to_owned(),
                    result: overview.map_err(|error| error.to_string()),
                })
            }),
        )
    }

    /// Work that changes the repository of the project `conversation` belongs to.
    fn repository_key(&self, conversation: &ConversationId) -> Result<TaskKey, DesktopError> {
        let guard = self.harness_read();
        let workspace = guard.conversation_workspace_ref(conversation)?;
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
        let running = if request.remove_worktree {
            self.worktree_in_use(session.store, &request.conversation_id)?
        } else {
            self.is_conversation_running(session.store, &request.conversation_id)
        };
        if running {
            merge
                .error()
                .set(String::from("会话正在运行，结束后再合入"));
            return Ok(());
        }
        if request.remove_worktree {
            let unsaved = self.unsaved_files_beside(&request.conversation_id);
            if unsaved
                .iter()
                .any(|path| !request.unsaved_files.contains(path))
            {
                merge
                    .unsaved_files()
                    .set(unsaved.into_iter().collect::<Vec<_>>());
                merge
                    .error()
                    .set(String::from("工作树中又有文件没有保存，请确认后再合入"));
                return Ok(());
            }
        }
        merge.busy().set(true);
        merge.error().set(String::new());
        let conversation =
            ConversationId::new(&request.conversation_id).map_err(HarnessError::from)?;
        let key = self.repository_key(&conversation)?;
        let workspaces = self.harness_read().workspaces();
        let removed = RemovedWorktree {
            workspaces: self.workspaces_beside(&request.conversation_id),
            told_unsaved: request.unsaved_files.clone(),
            kept_for: Vec::new(),
        };
        let transfer = request.target != MergeTarget::BaseBranch;
        self.run_task(
            cx,
            context,
            Task::new(window_id, key, Policy::Queue, move |_| {
                TaskOutcome::done(WorkplaceMsg::MergeDone {
                    conversation_id: request.conversation_id.clone(),
                    result: carry_out(&workspaces, &conversation, &request, &overview, removed),
                })
            })
            .slow(true)
            .transfer(transfer),
        )
    }

    fn finish_merge(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        conversation_id: &str,
        result: Result<MergeDone, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let merge = store.conversation().workplace().merge();
        let shown = merge.conversation_id().get_untracked() == conversation_id;
        match result {
            Err(error) if shown => {
                merge.busy().set(false);
                // The branches may have moved, so what the dialog shows is read again.
                let conversation =
                    ConversationId::new(conversation_id).map_err(HarnessError::from)?;
                self.load_merge_overview(window_id, cx, context, conversation)?;
                merge.error().set(error);
                return Ok(());
            }
            Err(error) => self.show_toast(store, "danger", error),
            Ok(done) => {
                if shown {
                    merge.set(MergeStore::default());
                }
                // One toast, since a second would cover that the merge went through.
                let mut told = done.message;
                let mut tone = "success";
                let lost = match done.removal {
                    Some(Ok(removed)) => {
                        if !removed.kept_for.is_empty() {
                            told = format!("{told}，{}", kept_worktree_note(&removed.kept_for));
                        }
                        self.drop_removed_files(&removed)
                    }
                    Some(Err(error)) => {
                        told = format!("{told}，但工作树没有删除：{error}");
                        tone = "warning";
                        None
                    }
                    None => None,
                };
                self.show_done(store, tone, &told, lost);
                if let Some(address) = done.pull_request
                    && let Err(error) = (self.open_address)(&address)
                {
                    self.show_toast(store, "warning", format!("无法打开 {address}：{error}"));
                }
            }
        }
        self.reload_after_place_change(window_id, context, conversation_id)?;
        self.refresh_diff_with_ctx(window_id, cx, context)
    }

    /// Forgets the open files of a worktree that is gone, and names those edited since the user was
    /// told.
    pub(super) fn drop_removed_files(&mut self, removed: &RemovedWorktree) -> Option<String> {
        let mut late = BTreeSet::new();
        for workspace in &removed.workspaces {
            late.extend(self.unsaved_files_in(workspace));
            self.drop_open_files_of(workspace);
        }
        late.retain(|path| !removed.told_unsaved.contains(path));
        named_files(&late.into_iter().collect::<Vec<_>>())
    }

    pub(super) fn show_done(
        &mut self,
        store: Store<WorkbenchStore>,
        tone: &str,
        done: &str,
        lost: Option<String>,
    ) {
        match lost {
            Some(files) => self.show_toast(
                store,
                "warning",
                format!("{done}，但期间编辑的文件没有保存：{files}"),
            ),
            None => self.show_toast(store, tone, done),
        }
    }

    /// Whether ending `conversation_id` first needs a look at its worktree. That look then goes on with
    /// `end`, after asking if something would be left behind.
    pub(super) fn worktree_needs_check(&self, conversation_id: &str) -> bool {
        ConversationId::new(conversation_id).is_ok_and(|conversation| {
            matches!(
                self.harness_read().conversation_workspace(&conversation),
                Ok(ConversationWorkspace::Worktree(_))
            )
        })
    }

    /// Tells about the fork once it is known what the worktree of `source` keeps for itself.
    pub(super) fn tell_fork_leaves_out(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        source: ConversationId,
        title: String,
    ) -> Result<(), DesktopError> {
        let workspaces = self.harness_read().workspaces();
        let key = TaskKey::window(window_id, "workplace.forked");
        self.run_task(
            cx,
            None,
            Task::new(window_id, key, Policy::Queue, move |_| {
                let left = workspaces.unfinished(&source).ok().flatten();
                TaskOutcome::done(WorkplaceMsg::Forked {
                    title,
                    uncommitted_files: left.map(|left| left.uncommitted_files).unwrap_or_default(),
                })
            })
            .only_reads(true),
        )
    }

    fn worktree_in_use(
        &self,
        store: Store<WorkbenchStore>,
        conversation_id: &str,
    ) -> Result<bool, DesktopError> {
        Ok(self.is_conversation_running(store, conversation_id)
            || self.sharing_worktree(conversation_id).is_empty()
                && match self.worktree_path(conversation_id) {
                    Some(path) => self.directory_in_use(store, &path)?,
                    None => false,
                })
    }

    fn check_worktree(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        conversation_id: &str,
        end: WorktreeEnd,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if end != WorktreeEnd::Archive && self.worktree_in_use(store, conversation_id)? {
            self.show_toast(store, "warning", "会话正在运行，请先停止");
            return Ok(());
        }
        let conversation = ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        let conversation_id = conversation_id.to_owned();
        let workspaces = self.harness_read().workspaces();
        let key = TaskKey::window(window_id, "workplace.check");
        self.run_task(
            cx,
            context,
            Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
                TaskOutcome::done(WorkplaceMsg::WorktreeChecked {
                    left: workspaces
                        .unfinished(&conversation)
                        .map(|left| left.map(Box::new))
                        .map_err(|error| error.to_string()),
                    shared_with: workspaces
                        .sharing_worktree(&conversation)
                        .unwrap_or_default(),
                    conversation_id,
                    end,
                })
            }),
        )
    }

    fn end_checked_worktree(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        end: WorktreeEnd,
        left: WorktreeLeft,
        shared_with: Vec<String>,
    ) -> Result<(), DesktopError> {
        let finished =
            matches!(&left, Ok(left) if left.as_ref().is_none_or(|left| left.is_finished()));
        if end == WorktreeEnd::Archive && finished {
            return self.archive_conversation_immediately(window_id, cx, conversation_id);
        }
        self.request_confirm(
            window_id,
            cx,
            PendingConfirmAction::EndWorktree {
                conversation_id: conversation_id.to_owned(),
                end,
                left,
                shared_with,
            },
        )
    }

    pub(super) fn end_worktree(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        end: WorktreeEnd,
        removal: WorktreeRemoval,
        told_unsaved: Vec<String>,
    ) -> Result<(), DesktopError> {
        if end == WorktreeEnd::Archive {
            return self.archive_conversation_immediately(window_id, cx, conversation_id);
        }
        let store = self.windows.get(&window_id).map(|session| session.store);
        if let Some(store) = store
            && self.worktree_in_use(store, conversation_id)?
        {
            self.show_toast(store, "warning", "会话正在运行，请先停止");
            return Ok(());
        }
        let removed = RemovedWorktree {
            workspaces: self.workspaces_beside(conversation_id),
            told_unsaved,
            kept_for: Vec::new(),
        };
        let conversation = ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        let left_behind = removal == WorktreeRemoval::LeaveBehind;
        let key = self.repository_key(&conversation)?;
        let conversation_id = conversation_id.to_owned();
        let workspaces = self.harness_read().workspaces();
        self.run_task(
            cx,
            None,
            Task::new(window_id, key, Policy::Queue, move |_| {
                match workspaces.remove(&conversation, removal) {
                    Ok(kept_for) => TaskOutcome::done(WorkplaceMsg::WorktreeRemoved {
                        removed: removed.or_kept_for(kept_for, &conversation),
                        conversation_id,
                        end,
                        left_behind,
                    }),
                    Err(error) => TaskOutcome::failed(error),
                }
            })
            .slow(true),
        )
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
                        .and_then(|worktrees| Ok((worktrees, guard.list_conversations()?)))
                };
                match listed {
                    Ok((worktrees, conversations)) => {
                        TaskOutcome::done(WorkplaceMsg::WorktreesLoaded(
                            worktrees
                                .into_iter()
                                .filter(|(_, worktree)| Path::new(&worktree.path).exists())
                                .map(|(id, worktree)| WorktreeRow {
                                    title: conversations
                                        .iter()
                                        .find(|conversation| conversation.id == id)
                                        .map(|conversation| conversation.title.clone())
                                        .unwrap_or_default(),
                                    conversation_id: id.as_str().to_owned(),
                                    bytes: directory_size(Path::new(&worktree.path)),
                                    branch: worktree.branch,
                                })
                                .collect(),
                        ))
                    }
                    Err(error) => TaskOutcome::failed(error),
                }
            }),
        )
    }
}

impl RemovedWorktree {
    /// When `conversation` only gave up a worktree that others keep, their files stay open.
    fn or_kept_for(mut self, kept_for: Vec<String>, conversation: &ConversationId) -> Self {
        if !kept_for.is_empty() {
            self.workspaces =
                vec![lilia_harness::WorkspaceRef::Conversation(conversation.clone()).key()];
        }
        self.kept_for = kept_for;
        self
    }
}

fn show_overview(
    store: Store<WorkbenchStore>,
    result: Result<Box<MergeOverview>, String>,
    unsaved: Vec<String>,
) {
    let merge = store.conversation().workplace().merge();
    let told = merge.unsaved_files().get_untracked();
    let more_unsaved = unsaved.iter().any(|path| !told.contains(path));
    merge.unsaved_files().set(unsaved);
    match result {
        Ok(overview) => {
            let without_gh = matches!(
                overview.pull_request,
                Some(PullRequestSupport::NotInstalled | PullRequestSupport::NotSignedIn { .. })
            );
            if without_gh && merge.target().get_untracked() == MergeTarget::PullRequest {
                // Pushing is what is left of it, while merging was not asked for.
                merge.target().set(MergeTarget::Push);
                merge.pull_request_lost().set(true);
            }
            let mut state = merge.get_untracked();
            state.suggest_text(&overview);
            merge
                .pull_request_text()
                .set_if_changed(state.pull_request_text);
            let shown = merge.overview().get_untracked();
            let ignored = overview.ignored_files.clone();
            merge.overview().set(Some(Arc::new(*overview)));
            let Some(shown) = shown else {
                merge
                    .remove_worktree()
                    .set(merge.get_untracked().removes_by_default());
                return;
            };
            let more_ignored = ignored
                .iter()
                .any(|path| !shown.ignored_files.contains(path));
            if more_ignored || more_unsaved {
                merge.remove_worktree().set(false);
            }
        }
        Err(error) => merge.error().set(error),
    }
}

fn carry_out(
    workspaces: &ConversationWorkspaces,
    conversation: &ConversationId,
    request: &MergeStore,
    overview: &MergeOverview,
    removed: RemovedWorktree,
) -> Result<MergeDone, String> {
    let text = |error: HarnessError| error.to_string();
    // What the program said, without the command that LiliaCode ran.
    let said = |error: HarnessError| match error {
        HarnessError::Coding(error) => error.said().unwrap_or_else(|| error.to_string()),
        error => error.to_string(),
    };
    let missing = || text(HarnessError::NoWorktree);
    let push = || {
        let remote = overview.remote.as_deref().ok_or_else(missing)?;
        workspaces
            .push(conversation, remote, &overview.source_commit)
            .map_err(|error| format!("没有推送：{}", said(error)))?;
        Ok::<_, String>(remote)
    };
    let ignored = overview.ignored_files.clone();
    let (message, pull_request, removal) = match request.target {
        MergeTarget::BaseBranch => {
            let preflight = overview.preflight.as_ref().map_err(|_| missing())?;
            workspaces.merge(conversation, preflight).map_err(text)?;
            (
                format!("已合入 {}", overview.base_branch),
                None,
                WorktreeRemoval::Finished { ignored },
            )
        }
        MergeTarget::PullRequest => {
            let title = request.pull_request_title.trim();
            let text = request.pull_request_text.trim();
            let pull_request = workspaces
                .create_pull_request(conversation, push()?, &overview.source_commit, title, text)
                .map_err(|error| format!("分支已推送，但没有创建 PR：{}", said(error)))?;
            let message = match pull_request.outcome {
                PullRequestOutcome::Created => "已创建 PR",
                PullRequestOutcome::Updated => "已更新 PR",
                PullRequestOutcome::Ended => "这些提交的 PR 已经关闭或合并",
            };
            (
                String::from(message),
                Some(pull_request.url),
                WorktreeRemoval::KeepBranch { ignored },
            )
        }
        MergeTarget::Push => {
            push()?;
            (
                format!("已推送 {}", overview.branch),
                None,
                WorktreeRemoval::KeepBranch { ignored },
            )
        }
    };
    let removal = request
        .remove_worktree
        .then(|| match workspaces.remove(conversation, removal) {
            Ok(kept_for) => Ok(removed.or_kept_for(kept_for, conversation)),
            Err(error) => Err(text(error)),
        });
    Ok(MergeDone {
        message,
        pull_request,
        removal,
    })
}
