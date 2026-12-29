use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;

use crate::plugin_results::PanelKey;
use crate::store::{
    ComposerAttachmentRow, QueuedPromptItem, ReviewComment, WorkbenchStore, WorkspaceLayoutPrefs,
};

use super::{PersistedDraftsState, write_drafts_to_home, write_workspace_layout_prefs_to_home};

enum PersistCommand {
    WriteLayoutPrefs(WorkspaceLayoutPrefs),
    WriteDrafts(PersistedDraftsState),
    Flush(mpsc::SyncSender<()>),
    Shutdown,
}

struct PersistWorker {
    tx: mpsc::Sender<PersistCommand>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PersistWorker {
    fn start(home: PathBuf) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<PersistCommand>();
        let handle = std::thread::Builder::new()
            .name(String::from("lilia-persistence"))
            .spawn(move || {
                loop {
                    let first = match rx.recv() {
                        Ok(cmd) => cmd,
                        Err(_) => break,
                    };
                    let mut latest_prefs: Option<WorkspaceLayoutPrefs> = None;
                    let mut latest_drafts: Option<PersistedDraftsState> = None;
                    let mut flush_acks: Vec<mpsc::SyncSender<()>> = Vec::new();
                    let mut should_shutdown = false;

                    let mut collect = |cmd: PersistCommand| match cmd {
                        PersistCommand::WriteLayoutPrefs(prefs) => latest_prefs = Some(prefs),
                        PersistCommand::WriteDrafts(drafts) => latest_drafts = Some(drafts),
                        PersistCommand::Flush(ack) => flush_acks.push(ack),
                        PersistCommand::Shutdown => should_shutdown = true,
                    };

                    collect(first);
                    while let Ok(next) = rx.try_recv() {
                        collect(next);
                    }

                    if let Some(prefs) = latest_prefs {
                        let _ = write_workspace_layout_prefs_to_home(&home, &prefs);
                    }
                    if let Some(drafts) = latest_drafts {
                        let _ = write_drafts_to_home(&home, &drafts);
                    }
                    for ack in flush_acks {
                        let _ = ack.send(());
                    }
                    if should_shutdown {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            tx,
            handle: Some(handle),
        })
    }

    fn send(&self, cmd: PersistCommand) -> bool {
        self.tx.send(cmd).is_ok()
    }

    fn flush_barrier(&self) -> bool {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(PersistCommand::Flush(ack_tx)).is_err() {
            return false;
        }
        ack_rx.recv().is_ok()
    }

    fn shutdown(&mut self) {
        let _ = self.tx.send(PersistCommand::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PersistWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Owns the authoritative in-memory domain state for workspace layout
/// preferences, conversation composer drafts, and queued prompts, decoupling
/// persistence from window-scoped reactive `Store` signals.
pub(crate) struct AppPersistence {
    home: PathBuf,
    layout_prefs: WorkspaceLayoutPrefs,
    layout_prefs_dirty: bool,
    conversation_drafts: HashMap<String, (String, Vec<ComposerAttachmentRow>)>,
    queued_prompts: HashMap<String, Vec<QueuedPromptItem>>,
    review_comments: HashMap<String, Vec<ReviewComment>>,
    drafts_dirty: bool,
    worker: Option<PersistWorker>,
}

impl AppPersistence {
    pub(crate) fn new(
        home: PathBuf,
        layout_prefs: WorkspaceLayoutPrefs,
        drafts: PersistedDraftsState,
    ) -> Self {
        Self {
            home,
            layout_prefs,
            layout_prefs_dirty: false,
            conversation_drafts: drafts.conversation_drafts,
            queued_prompts: drafts.queued_prompts,
            review_comments: drafts.review_comments,
            drafts_dirty: false,
            worker: None,
        }
    }

    pub(crate) fn layout_prefs(&self) -> &WorkspaceLayoutPrefs {
        &self.layout_prefs
    }

    /// Aligns the initial in-memory preferences with resolved startup selection
    /// and migrated conversation metadata without marking disk state dirty.
    pub(crate) fn sync_initial_layout_prefs(
        &mut self,
        initial: &WorkbenchStore,
        browser_allow_localhost: bool,
    ) {
        self.layout_prefs = WorkspaceLayoutPrefs {
            sidebar_visible: initial.shell.sidebar_visible,
            inspector_visible: initial.shell.inspector_visible,
            diff_split_layout: initial.shell.diff_split_layout,
            active_project_id: initial.shell.active_project_id.clone(),
            active_conversation_id: initial.shell.active_conversation_id.clone(),
            active_right_panel: initial.shell.active_right_panel.as_str().to_owned(),
            plugin_panel: initial.plugins.panel.as_ref().map(PanelKey::text),
            inspector_width_px: initial
                .shell
                .inspector_user_resized
                .then_some(initial.shell.inspector_width_px),
            sidebar_width_px: initial
                .shell
                .sidebar_user_resized
                .then_some(initial.shell.sidebar_width_px),
            right_terminal_dock_height_px: Some(
                initial.tools.terminal.right_terminal_dock_height_px,
            ),
            active_mode: initial.conversation.composer.active_mode.clone(),
            conversation_sort_mode: initial.shell.conversation_sort_mode.clone(),
            close_to_tray: initial.shell.close_to_tray,
            browser_allow_localhost,
            message_text_size: initial.shell.message_text_size,
        };
        self.layout_prefs_dirty = false;
    }

    pub(crate) fn update_layout_prefs(
        &mut self,
        mutate: impl FnOnce(&mut WorkspaceLayoutPrefs),
        persist_now: bool,
        async_write: bool,
    ) {
        let mut next = self.layout_prefs.clone();
        mutate(&mut next);
        if next != self.layout_prefs {
            self.layout_prefs = next;
            self.layout_prefs_dirty = true;
        }
        if persist_now && self.layout_prefs_dirty {
            self.write_layout_prefs(async_write);
        }
    }

    pub(crate) fn schedule_layout_prefs_write(&mut self, async_write: bool) {
        if self.layout_prefs_dirty {
            self.write_layout_prefs(async_write);
        }
    }

    #[cfg(test)]
    pub(crate) fn flush_layout_prefs_sync(&mut self) {
        if self.layout_prefs_dirty {
            self.write_layout_prefs(false);
        } else if let Some(worker) = &self.worker {
            let _ = worker.flush_barrier();
        }
    }

    fn write_layout_prefs(&mut self, async_write: bool) {
        let snapshot = self.layout_prefs.clone();
        if async_write {
            let worker = self.ensure_worker();
            if let Some(worker) = worker
                && worker.send(PersistCommand::WriteLayoutPrefs(snapshot.clone()))
            {
                self.layout_prefs_dirty = false;
                return;
            }
        }
        if let Some(worker) = &self.worker
            && worker.send(PersistCommand::WriteLayoutPrefs(snapshot.clone()))
            && worker.flush_barrier()
        {
            self.layout_prefs_dirty = false;
            return;
        }
        let _ = write_workspace_layout_prefs_to_home(&self.home, &snapshot);
        self.layout_prefs_dirty = false;
    }

    pub(crate) fn conversation_draft(
        &self,
        key: &str,
    ) -> Option<&(String, Vec<ComposerAttachmentRow>)> {
        self.conversation_drafts.get(key)
    }

    pub(crate) fn set_conversation_draft(
        &mut self,
        key: &str,
        prompt: String,
        attachments: Vec<ComposerAttachmentRow>,
    ) {
        if prompt.is_empty() && attachments.is_empty() {
            if self.conversation_drafts.remove(key).is_some() {
                self.drafts_dirty = true;
            }
            return;
        }
        let entry = (prompt, attachments);
        if self.conversation_drafts.get(key) != Some(&entry) {
            self.conversation_drafts.insert(key.to_owned(), entry);
            self.drafts_dirty = true;
        }
    }

    pub(crate) fn set_conversation_draft_prompt(&mut self, key: &str, prompt: String) {
        let attachments = self
            .conversation_drafts
            .get(key)
            .map(|(_, atts)| atts.clone())
            .unwrap_or_default();
        self.set_conversation_draft(key, prompt, attachments);
    }

    pub(crate) fn set_conversation_draft_attachments(
        &mut self,
        key: &str,
        attachments: Vec<ComposerAttachmentRow>,
    ) {
        let prompt = self
            .conversation_drafts
            .get(key)
            .map(|(text, _)| text.clone())
            .unwrap_or_default();
        self.set_conversation_draft(key, prompt, attachments);
    }

    pub(crate) fn has_conversation_draft(&self, key: &str) -> bool {
        self.conversation_drafts.contains_key(key)
    }

    pub(crate) fn remove_conversation_draft(&mut self, key: &str) -> bool {
        let removed = self.conversation_drafts.remove(key).is_some();
        if removed {
            self.drafts_dirty = true;
        }
        removed
    }

    pub(crate) fn queued_prompts(&self) -> &HashMap<String, Vec<QueuedPromptItem>> {
        &self.queued_prompts
    }

    pub(crate) fn queued_prompts_mut(&mut self) -> &mut HashMap<String, Vec<QueuedPromptItem>> {
        self.drafts_dirty = true;
        &mut self.queued_prompts
    }

    pub(crate) fn review_comments(&self, conversation_id: &str) -> Vec<ReviewComment> {
        self.review_comments
            .get(conversation_id)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn set_review_comments(
        &mut self,
        conversation_id: &str,
        comments: Vec<ReviewComment>,
    ) {
        if comments.is_empty() {
            self.review_comments.remove(conversation_id);
        } else {
            self.review_comments
                .insert(conversation_id.to_owned(), comments);
        }
        self.drafts_dirty = true;
    }

    fn drafts_state(&self) -> PersistedDraftsState {
        PersistedDraftsState {
            conversation_drafts: self.conversation_drafts.clone(),
            queued_prompts: self.queued_prompts.clone(),
            review_comments: self.review_comments.clone(),
        }
    }

    pub(crate) fn flush_drafts_sync(&mut self) {
        let state = self.drafts_state();
        if let Some(worker) = &self.worker
            && worker.send(PersistCommand::WriteDrafts(state.clone()))
            && worker.flush_barrier()
        {
            self.drafts_dirty = false;
            return;
        }
        let _ = write_drafts_to_home(&self.home, &state);
        self.drafts_dirty = false;
    }

    pub(crate) fn flush_all_sync(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            if self.layout_prefs_dirty {
                let _ = worker.send(PersistCommand::WriteLayoutPrefs(self.layout_prefs.clone()));
                self.layout_prefs_dirty = false;
            }
            if self.drafts_dirty {
                let _ = worker.send(PersistCommand::WriteDrafts(self.drafts_state()));
                self.drafts_dirty = false;
            }
            worker.shutdown();
            return;
        }
        if self.layout_prefs_dirty {
            let _ = write_workspace_layout_prefs_to_home(&self.home, &self.layout_prefs);
            self.layout_prefs_dirty = false;
        }
        if self.drafts_dirty {
            let state = self.drafts_state();
            let _ = write_drafts_to_home(&self.home, &state);
            self.drafts_dirty = false;
        }
    }

    fn ensure_worker(&mut self) -> Option<&PersistWorker> {
        if self.worker.is_none() {
            self.worker = PersistWorker::start(self.home.clone());
        }
        self.worker.as_ref()
    }
}
