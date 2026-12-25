//! Asks before answers that changed files or ran commands are replaced.

use nana_ui::runtime::view::Store;

use super::*;
use crate::store::{AnswerReplacement, FilesLeft, ReplacementStage, WorkbenchStore};
use lilia_harness::{DroppedAnswers, DroppedFilesRestore};

const CHANGED: &str = "对话已有变化，请再试一次";

type Replacement = Option<AnswerReplacement>;

fn current(store: Store<WorkbenchStore>) -> Replacement {
    let replacement = store.conversation().overlays().answer_replacement();
    replacement.get_untracked()
}

fn set(store: Store<WorkbenchStore>, replacement: Replacement) {
    let shown = store.conversation().overlays().answer_replacement();
    shown.set(replacement);
}

impl LiliaDesktopApp {
    /// The answers from `user_turn_index` on, once they may be replaced. Before that this looks
    /// into what they did, asks if necessary and then fulfils `wish` again.
    pub(super) fn replaceable_answers(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        conversation_id: &str,
        user_turn_index: usize,
        wish: ReplacementWish,
    ) -> Result<Option<Arc<DroppedAnswers>>, DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(None);
        };
        if self.is_conversation_running(store, conversation_id) {
            self.end_replacement(
                window_id,
                cx,
                "warning",
                "当前会话正在生成回复，请等待完成或先点击停止",
            )?;
            return Ok(None);
        }
        let asked = AnswerReplacement {
            conversation_id: conversation_id.to_owned(),
            user_turn_index,
            wish,
            stage: ReplacementStage::Checking,
        };
        if let Some(known) = current(store).filter(|known| known.is_same_wish(&asked)) {
            return Ok(match known.stage {
                ReplacementStage::Accepted { dropped } => Some(dropped),
                _ => None,
            });
        }
        let conversation = ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        set(store, Some(asked.clone()));
        let executor = self.harness_read().turn_executor();
        let context = context.clone();
        std::thread::spawn(move || {
            let dropped = executor.dropped_answers(&conversation, user_turn_index);
            let read = ConversationMsg::DroppedAnswersRead {
                replacement: asked,
                dropped: dropped.ok().map(Arc::new),
            };
            context.dispatch(read.into());
        });
        Ok(None)
    }

    pub(super) fn handle_dropped_answers(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        replacement: &AnswerReplacement,
        dropped: Option<Arc<DroppedAnswers>>,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        if current(store).as_ref() != Some(replacement) {
            return Ok(());
        }
        match dropped {
            Some(dropped)
                if dropped.had_effects()
                    && !self.is_conversation_running(store, &replacement.conversation_id) =>
            {
                set(
                    store,
                    Some(AnswerReplacement {
                        stage: ReplacementStage::Asking {
                            dropped,
                            left: None,
                        },
                        ..replacement.clone()
                    }),
                );
                cx.flush_reactive()?;
                Ok(())
            }
            Some(dropped) => self.fulfil(window_id, cx, context, replacement, dropped),
            None => self.end_replacement(window_id, cx, "warning", CHANGED),
        }
    }

    pub(super) fn replace_answers(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        restore_files: bool,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let Some(replacement) = current(store) else {
            return Ok(());
        };
        let ReplacementStage::Asking { dropped, left } = &replacement.stage else {
            return Ok(());
        };
        let running = self.is_conversation_running(store, &replacement.conversation_id);
        if !restore_files || running {
            let dropped = Arc::clone(dropped);
            return self.fulfil(window_id, cx, context, &replacement, dropped);
        }
        let Some(context) = self.dispatch_context_for(window_id, context) else {
            return Ok(());
        };
        let conversation =
            ConversationId::new(&replacement.conversation_id).map_err(HarnessError::from)?;
        let Some(undoing) = self.begin_undoing(window_id, cx, &replacement.conversation_id)? else {
            // What was asked about is changing.
            set(store, None);
            cx.flush_reactive()?;
            return Ok(());
        };
        let restoring = AnswerReplacement {
            stage: ReplacementStage::Restoring {
                dropped: Arc::clone(dropped),
                left: left.clone(),
            },
            ..replacement.clone()
        };
        set(store, Some(restoring.clone()));
        cx.flush_reactive()?;
        let executor = self.harness_read().turn_executor();
        let dropped = Arc::clone(dropped);
        std::thread::spawn(move || {
            let restored = executor.restore_dropped_answers(&conversation, &dropped);
            drop(undoing);
            let changed = ConversationMsg::UndosChanged(conversation.as_str().to_owned());
            context.dispatch(changed.into());
            let restored = ConversationMsg::DroppedFilesRestored {
                replacement: restoring,
                restored: restored.ok(),
            };
            context.dispatch(restored.into());
        });
        Ok(())
    }

    pub(super) fn handle_dropped_files_restored(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        replacement: &AnswerReplacement,
        restored: Option<DroppedFilesRestore>,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        self.refresh_diff_with_ctx(window_id, cx, context)?;
        self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
        let ReplacementStage::Restoring { dropped, .. } = &replacement.stage else {
            return Ok(());
        };
        if current(store).as_ref() != Some(replacement) {
            return Ok(());
        }
        let dropped = Arc::clone(dropped);
        let left = match restored {
            Some(DroppedFilesRestore::Done) => {
                return self.fulfil(window_id, cx, context, replacement, dropped);
            }
            Some(DroppedFilesRestore::Left(left))
                if left
                    .iter()
                    .all(|path| dropped.not_restorable.contains(path)) =>
            {
                // That was said before.
                return self.fulfil(window_id, cx, context, replacement, dropped);
            }
            Some(DroppedFilesRestore::Left(left)) => FilesLeft::Known(left),
            Some(DroppedFilesRestore::Unknown(reason)) => FilesLeft::Unknown(reason),
            None => return self.end_replacement(window_id, cx, "warning", CHANGED),
        };
        set(
            store,
            Some(AnswerReplacement {
                stage: ReplacementStage::Asking {
                    dropped,
                    left: Some(left),
                },
                ..replacement.clone()
            }),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn cancel_replacement(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get(&window_id)
            && !current(session.store).is_some_and(|replacement| replacement.is_restoring())
        {
            set(session.store, None);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    /// Does what was wished for, with every check that applies to it.
    fn fulfil(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        replacement: &AnswerReplacement,
        dropped: Arc<DroppedAnswers>,
    ) -> Result<(), DesktopError> {
        let (Some(context), Some(store)) = (
            self.dispatch_context_for(window_id, context),
            self.windows.get(&window_id).map(|session| session.store),
        ) else {
            return Ok(());
        };
        set(
            store,
            Some(AnswerReplacement {
                stage: ReplacementStage::Accepted { dropped },
                ..replacement.clone()
            }),
        );
        let started = match &replacement.wish {
            ReplacementWish::Regenerate { row_id } => {
                self.start_async_regenerate(window_id, cx, &context, row_id)
            }
            ReplacementWish::Retry { row_id } => {
                self.retry_timeline_entry(window_id, cx, Some(&context), row_id)
            }
            ReplacementWish::ResendEdited => {
                self.start_async_submit_prompt(window_id, cx, &context, None, true)
            }
        };
        // The user may still have to say where a resent message runs.
        let place = store.conversation().workplace();
        if place.parallel().get_untracked().is_none() {
            set(store, None);
        }
        cx.flush_reactive()?;
        started
    }

    fn end_replacement(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        tone: &str,
        message: &str,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            set(store, None);
            self.show_toast(store, tone, message);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
        }
        Ok(())
    }
}
