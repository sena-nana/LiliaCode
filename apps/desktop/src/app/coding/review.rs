//! 会话变更与差异行留言，见 `docs/design/v1-product-plan.md` 第 3.2、3.3 节。

use std::sync::Arc;

use lilia_harness::{ChangeScope, ConversationChanges, LineAnchor};

use super::*;
use crate::app::tasks::{Policy, Task, TaskKey, TaskOutcome};
use crate::store::{
    ChangeView, ChangesStore, ReviewComment, WorkbenchTab, files_to_commit,
    has_blocking_interaction_untracked, is_dock_pane_front_untracked,
};

impl LiliaDesktopApp {
    pub(super) fn update_changes(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        update: impl FnOnce(Store<WorkbenchStore>),
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get(&window_id) {
            update(session.store);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    /// Replaces what the panel shows once the window shows another conversation.
    fn follow_active_conversation(&self, store: Store<WorkbenchStore>) {
        let active = store.shell().active_conversation_id().get_untracked();
        let changes = store.tools().changes();
        if changes.conversation_id().get_untracked() != active {
            let comments = self.persistence.review_comments(&active);
            let mut kept_drafts = changes.kept_drafts().get_untracked();
            if let Some(editing) = changes.editing().get_untracked() {
                kept_drafts.insert(
                    changes.conversation_id().get_untracked(),
                    (editing, changes.draft_body().get_untracked()),
                );
            }
            let (editing, draft_body) = kept_drafts
                .remove(&active)
                .map_or_else(Default::default, |(editing, body)| (Some(editing), body));
            changes.set(ChangesStore {
                editing,
                draft_body,
                kept_drafts,
                view: changes.view().get_untracked(),
                conversation_id: active,
                comments,
                ..ChangesStore::initial()
            });
        }
    }

    pub(in crate::app) fn reload_visible_changes(&self, store: Store<WorkbenchStore>) {
        self.follow_active_conversation(store);
        if !shows_conversation_changes(store) {
            return;
        }
        let window = self
            .windows
            .iter()
            .find(|(_, session)| session.store.store() == store.store());
        if let Some((window, _)) = window {
            self.tasks
                .dispatch(*window, CodingMsg::RefreshConversationChanges);
        }
    }

    pub(super) fn set_change_view(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        view: ChangeView,
    ) -> Result<(), DesktopError> {
        self.update_changes(window_id, cx, |store| {
            let changes = store.tools().changes();
            if changes.view().get_untracked() != view {
                changes.view().set(view);
                changes.files().set(Arc::default());
                changes.loaded().set(false);
            }
        })?;
        if view == ChangeView::Repository {
            return self.refresh_diff_with_ctx(window_id, cx, context);
        }
        self.refresh_conversation_changes(window_id, cx, context)
    }

    pub(super) fn open_turn_changes(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        turn_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation =
            ConversationId::new(store.shell().active_conversation_id().get_untracked())
                .map_err(HarnessError::from)?;
        let latest = self
            .harness_read()
            .workspaces()
            .latest_conversation_turn(&conversation)?;
        let view = if latest.as_deref() == Some(turn_id) {
            ChangeView::LastTurn
        } else {
            ChangeView::Conversation
        };
        let git = store.tools().git();
        if git.diff_subtab().get_untracked() != "changes" {
            git.diff_subtab().set(String::from("changes"));
        }
        self.open_activity_detail(window_id, cx, WorkbenchTab::Diff, None)?;
        self.set_change_view(window_id, cx, None, view)
    }

    pub(super) fn refresh_conversation_changes(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.follow_active_conversation(store);
        if !shows_conversation_changes(store) {
            return Ok(());
        }
        let changes = store.tools().changes();
        let view = changes.view().get_untracked();
        let scope = match view {
            ChangeView::LastTurn => ChangeScope::LastTurn,
            ChangeView::Conversation | ChangeView::Repository => ChangeScope::Conversation,
        };
        let conversation_id = changes.conversation_id().get_untracked();
        let conversation = ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let comments = changes.comments().get_untracked();
        let anchors: Vec<LineAnchor> = comments
            .iter()
            .map(|comment| LineAnchor {
                path: comment.path.clone(),
                line: comment.line,
                removed: comment.removed,
                text: comment.quote.clone(),
                before: comment.before.clone(),
                after: comment.after.clone(),
            })
            .collect();
        let project = active_workspace_id(store);
        let workspaces = self.harness_read().workspaces();
        let key = TaskKey::window(window_id, "changes.refresh").viewing(project);
        let task = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let result = workspaces
                .conversation_changes(&conversation, scope)
                .map_err(|error| error.to_string());
            let lines = workspaces
                .locate_lines(&conversation, &anchors)
                .unwrap_or_default();
            TaskOutcome::done(CodingMsg::ConversationChangesLoaded {
                conversation_id,
                view,
                result,
                located: comments
                    .into_iter()
                    .map(|comment| comment.id)
                    .zip(lines)
                    .collect(),
            })
        });
        self.run_task(cx, context, task)
    }

    pub(super) fn show_conversation_changes(
        &mut self,
        window_id: WindowId,
        conversation_id: &str,
        view: ChangeView,
        result: Result<ConversationChanges, String>,
        located: &[(String, Option<u32>)],
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let changes = session.store.tools().changes();
        if changes.conversation_id().get_untracked() != conversation_id
            || changes.view().get_untracked() != view
        {
            return;
        }
        let (loaded, error) = match result {
            Ok(loaded) => (loaded, String::new()),
            Err(error) => (ConversationChanges::default(), error),
        };
        if *changes.files().get_untracked() != loaded.files {
            changes.files().set(Arc::new(loaded.files));
        }
        changes.incomplete().set(loaded.incomplete);
        changes.load_error().set(error);
        changes.loaded().set(true);

        let mut comments = self.persistence.review_comments(conversation_id);
        let before = comments.clone();
        for comment in &mut comments {
            if let Some((_, line)) = located.iter().find(|(id, _)| *id == comment.id) {
                comment.moved = line.is_none();
                comment.line = line.unwrap_or(comment.line);
            }
        }
        if comments != before {
            self.set_review_comments(conversation_id, comments);
        }
    }

    fn set_review_comments(&mut self, conversation_id: &str, comments: Vec<ReviewComment>) {
        for session in self.windows.values() {
            let changes = session.store.tools().changes();
            if changes.conversation_id().get_untracked() == conversation_id {
                changes.comments().set(comments.clone());
            }
        }
        self.persistence
            .set_review_comments(conversation_id, comments);
        self.persist_drafts_sync();
    }

    pub(super) fn save_review_comment(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let changes = session.store.tools().changes();
        let body = changes.draft_body().get_untracked().trim().to_owned();
        let Some(mut comment) = changes
            .editing()
            .get_untracked()
            .filter(|_| !body.is_empty())
        else {
            return Ok(());
        };
        comment.body = body;
        let conversation_id = changes.conversation_id().get_untracked();
        let mut comments = self.persistence.review_comments(&conversation_id);
        match comments.iter_mut().find(|saved| saved.id == comment.id) {
            // The line may have been followed while the editor was open.
            Some(saved) => saved.body = comment.body,
            None => {
                let last = comments
                    .iter()
                    .filter_map(|saved| saved.id.parse::<u64>().ok())
                    .max();
                // Never reused: a refresh may still answer for a comment that was sent since.
                let next = u64::try_from(crate::store::current_unix_ms()).unwrap_or(0);
                comment.id = next.max(last.unwrap_or(0) + 1).to_string();
                comments.push(comment);
            }
        }
        changes.editing().set(None);
        self.set_review_comments(&conversation_id, comments);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn delete_review_comment(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let changes = session.store.tools().changes();
        let conversation_id = changes.conversation_id().get_untracked();
        if changes
            .editing()
            .get_untracked()
            .is_some_and(|editing| editing.id == id)
        {
            changes.editing().set(None);
        }
        let mut comments = self.persistence.review_comments(&conversation_id);
        comments.retain(|comment| comment.id != id);
        self.set_review_comments(&conversation_id, comments);
        cx.flush_reactive()?;
        Ok(())
    }

    /// Sends every comment as one message, after the current reply when one is running.
    pub(super) fn send_review_comments(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.tools().changes().conversation_id().get_untracked();
        let comments = self.persistence.review_comments(&conversation_id);
        if comments.is_empty()
            || self.guard_conversation_writable(window_id, cx, &conversation_id)?
        {
            return Ok(());
        }
        if has_blocking_interaction_untracked(store) {
            self.show_toast(store, "warning", "请先处理当前待确认的审批或交互请求");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let prompt = review_prompt(&comments);
        if !Self::is_conversation_generating(store, &conversation_id)
            && self.hold_for_parallel_work(window_id, cx, store, &conversation_id, Some(&prompt))
        {
            self.set_review_comments(&conversation_id, Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        }
        let id = self.enqueue_prompt(store, &conversation_id, prompt, Vec::new(), None);
        self.set_review_comments(&conversation_id, Vec::new());
        if Self::is_conversation_generating(store, &conversation_id) {
            self.show_toast(store, "info", "已加入待发送队列，当前回复完成后将自动发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        cx.flush_reactive()?;
        self.steer_queued_prompt(window_id, cx, context, &id)
    }

    /// The files chosen in the commit form of the conversation view, when that is what is shown.
    pub(super) fn files_being_committed(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Option<GitDiffResult> {
        let changes = store.tools().changes();
        if changes.view().get_untracked() == ChangeView::Repository
            || !changes.commit_open().get_untracked()
        {
            return None;
        }
        let files = changes.files().get_untracked();
        let chosen = files_to_commit(&files, &changes.commit_excluded().get_untracked());
        Some(GitDiffResult {
            is_git_repo: true,
            raw_diff: String::new(),
            truncated: false,
            files: files
                .iter()
                .filter(|file| chosen.contains(&file.diff.path))
                .map(|file| file.diff.clone())
                .collect(),
        })
    }

    pub(super) fn commit_conversation_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let tools = session.store.tools();
        let changes = tools.changes();
        let message = tools.git().draft_commit_message().get_untracked();
        let message = message.trim().to_owned();
        let files = files_to_commit(
            &changes.files().get_untracked(),
            &changes.commit_excluded().get_untracked(),
        );
        if message.is_empty() || files.is_empty() {
            return Ok(());
        }
        let conversation = ConversationId::new(changes.conversation_id().get_untracked())
            .map_err(HarnessError::from)?;
        self.commit_with_lanes(window_id, cx, context, &message.clone(), move |harness| {
            let committed =
                harness
                    .workspaces()
                    .commit_conversation_files(&conversation, &files, &message)?;
            Ok(format!(
                "已提交 {} 个文件：{}",
                files.len(),
                committed.summary
            ))
        })
    }
}

fn shows_conversation_changes(store: Store<WorkbenchStore>) -> bool {
    !store
        .shell()
        .active_conversation_id()
        .get_untracked()
        .is_empty()
        && store.tools().changes().view().get_untracked() != ChangeView::Repository
        && is_dock_pane_front_untracked(store, WorkbenchTab::Diff)
}

fn review_prompt(comments: &[ReviewComment]) -> String {
    let mut prompt = String::from("请处理以下对改动的留言：");
    for (index, comment) in (1..).zip(comments) {
        let side = if comment.removed {
            "，修改前的行"
        } else {
            ""
        };
        let moved = if comment.moved {
            "，位置已变化，请按原文查找"
        } else {
            ""
        };
        prompt.push_str(&format!(
            "\n\n{index}. `{}` 第 {} 行{side}{moved}\n   原文：`{}`\n   留言：{}",
            comment.path,
            comment.line,
            comment.quote,
            comment.body.replace('\n', "\n   "),
        ));
    }
    prompt
}
