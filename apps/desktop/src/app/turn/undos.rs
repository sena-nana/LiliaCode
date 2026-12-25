//! Taking back what was undone in a conversation.

use std::collections::HashSet;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use lilia_harness::{CheckpointRestoreResult, visible};
use nana_ui::runtime::view::Store;

use super::*;
use crate::store::{ConversationUndos, WorkbenchStore};

/// The second click of a double click comes within this time.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Conversations {
    /// Something is being undone or taken back there.
    undoing: HashSet<String>,
    /// Something was just taken back there, and the next undo may be under the pointer now.
    settling: HashSet<String>,
    /// The user stopped the answer there.
    stopped: HashSet<String>,
}

/// Conversations in which something is being undone or taken back.
#[derive(Clone, Default)]
pub(crate) struct UndoingConversations(Arc<(Mutex<Conversations>, Condvar)>);

/// Ends with the worker that has it, whatever becomes of the window.
pub(crate) struct Undoing {
    all: UndoingConversations,
    conversation_id: String,
}

impl UndoingConversations {
    fn lock(&self) -> MutexGuard<'_, Conversations> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new answer begins, which `stop` is about from now on.
    pub(super) fn begin_answer(&self, conversation_id: &str) {
        self.lock().stopped.remove(conversation_id);
    }

    pub(super) fn stop(&self, conversation_id: &str) {
        self.lock().stopped.insert(conversation_id.to_owned());
        self.0.1.notify_all();
    }

    /// Returns once nothing is being undone or taken back there. `false` if the answer that waits
    /// for it was stopped.
    pub(super) fn wait_for(&self, conversation_id: &str) -> bool {
        let must_wait = |all: &mut Conversations| {
            all.undoing.contains(conversation_id) && !all.stopped.contains(conversation_id)
        };
        let all = self.0.1.wait_while(self.lock(), must_wait);
        let all = all.unwrap_or_else(PoisonError::into_inner);
        !all.stopped.contains(conversation_id)
    }

    pub(crate) fn begin(&self, conversation_id: &str) -> Option<Undoing> {
        let is_free = self.lock().undoing.insert(conversation_id.to_owned());
        is_free.then(|| Undoing {
            all: self.clone(),
            conversation_id: conversation_id.to_owned(),
        })
    }
}

impl Drop for Undoing {
    fn drop(&mut self) {
        self.all.lock().undoing.remove(&self.conversation_id);
        self.all.0.1.notify_all();
    }
}

/// `None` if there are no `paths`.
pub(super) fn named_paths(paths: &[String]) -> Option<String> {
    const SHOWN: usize = 3;
    let names: Vec<String> = paths.iter().take(SHOWN).map(|path| visible(path)).collect();
    let names = names.join("、");
    match paths.len() {
        0 => None,
        count if count > SHOWN => Some(format!("{names} 等 {count} 项")),
        _ => Some(names),
    }
}

impl LiliaDesktopApp {
    /// `None` if something is being undone there already or an answer is on its way. The user is
    /// told why.
    pub(super) fn begin_undoing(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<Option<Undoing>, DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(None);
        };
        let reason = if self.is_conversation_running(store, conversation_id) {
            "当前会话正在生成回复，请等待完成或先点击停止"
        } else if let Some(undoing) = self.undoing.begin(conversation_id) {
            return Ok(Some(undoing));
        } else {
            "这个会话的另一次还原正在进行，请完成后再试"
        };
        self.show_toast(store, "warning", reason);
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(None)
    }

    pub(super) fn show_undos(&self, store: Store<WorkbenchStore>, conversation_id: &str) {
        let known = ConversationId::new(conversation_id).ok();
        let is_busy = {
            let all = self.undoing.lock();
            all.undoing.contains(conversation_id) || all.settling.contains(conversation_id)
        };
        let undos = ConversationUndos {
            undos: known
                .and_then(|conversation| self.harness_read().undos(&conversation).ok())
                .unwrap_or_default(),
            is_busy,
        };
        let shown = store.conversation().undos();
        if shown.get_untracked() != undos {
            shown.set(undos);
        }
    }

    pub(super) fn sync_undos(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        if store.shell().active_conversation_id().get_untracked() == conversation_id {
            self.show_undos(store, conversation_id);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    /// Takes back the undo `undo_id`, if it is the last one.
    pub(super) fn take_back_undo(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        undo_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let id = store.shell().active_conversation_id().get_untracked();
        let Ok(conversation) = ConversationId::new(&id) else {
            return Ok(());
        };
        let Some(context) = self.dispatch_context_for(window_id, context) else {
            return Ok(());
        };
        if self.undoing.lock().settling.contains(&id) {
            return Ok(());
        }
        let Some(undoing) = self.begin_undoing(window_id, cx, &id)? else {
            return Ok(());
        };
        let all = self.undoing.clone();
        let undo_id = undo_id.to_owned();
        context.dispatch(ConversationMsg::UndosChanged(id.clone()).into());
        let executor = self.harness_read().turn_executor();
        std::thread::spawn(move || {
            let result = executor
                .undo_last_conversation_restore(&conversation, &undo_id)
                .map_err(|err| err.to_string());
            let is_taken_back = result.is_ok();
            if is_taken_back {
                all.lock().settling.insert(id.clone());
            }
            drop(undoing);
            context.dispatch(ConversationMsg::UndosChanged(id.clone()).into());
            context.dispatch(ConversationMsg::UndoTakenBack { result }.into());
            if is_taken_back {
                std::thread::sleep(DOUBLE_CLICK);
                all.lock().settling.remove(&id);
                context.dispatch(ConversationMsg::UndosChanged(id).into());
            }
        });
        Ok(())
    }

    pub(super) fn handle_undo_taken_back(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        result: Result<CheckpointRestoreResult, String>,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let (tone, message) = match result {
            Ok(back) => match named_paths(&back.not_undone) {
                None => ("success", String::from("已撤回这次还原")),
                Some(left) => ("warning", format!("只撤回了一部分。没有撤回：{left}")),
            },
            Err(err) => ("danger", format!("撤回失败：{err}")),
        };
        self.show_toast(store, tone, message);
        self.refresh_diff_with_ctx(window_id, cx, context)?;
        self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }
}
