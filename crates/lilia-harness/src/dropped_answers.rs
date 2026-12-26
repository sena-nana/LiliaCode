//! What is left of the answers that regenerating or resending a message drops. See
//! `docs/design/product-domain-architecture.md`.

use lilia_contracts::ConversationId;
use lilia_storage::ProductRepository;
use mutsuki_agent_contracts::AgentEvent;

use crate::checkpoint::{WorkspaceCheckpointSummary, reason_in_words};
use crate::engine::LiliaAgentEngine;
use crate::{HarnessError, KeptPath, LiliaConversationBridge, RestoreChange};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedAnswers {
    session_id: String,
    user_turn_index: usize,
    turns: Vec<String>,
    /// The first dropped turn whose files can be put back.
    restore_from: Option<String>,
    /// `None` when it cannot be read what changed.
    pub files: Option<Vec<RestoreChange>>,
    /// What they changed that cannot be put back.
    pub not_restorable: Vec<String>,
    /// What they changed that stays because others changed it as well.
    pub kept: Vec<KeptPath>,
    /// Everything that stays, by the names in a restore.
    staying: Vec<String>,
    /// Empty text for a command whose text was not kept.
    pub commands: Vec<String>,
    /// More may have run than `commands` says.
    pub commands_unknown: bool,
    /// Files that can be put back were changed again after the answers.
    pub changed_later: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DroppedFilesRestore {
    /// Only what [`DroppedAnswers`] had named may still differ from what it was.
    Done,
    /// These still differ, and some of them had not been named.
    Left(Vec<String>),
    /// It is not known what is left. With the reason in words for the user, if there are any.
    Unknown(Option<String>),
}

impl DroppedAnswers {
    pub fn answers(&self) -> usize {
        self.turns.len()
    }

    /// Whether replacing the answers would leave something behind or repeat it.
    pub fn had_effects(&self) -> bool {
        !self.commands.is_empty()
            || self.commands_unknown
            || !self.staying.is_empty()
            || self.files.as_ref().is_none_or(|files| !files.is_empty())
    }
}

fn dropped_turns(
    store: &dyn ProductRepository,
    engine: &LiliaAgentEngine,
    conversation: &ConversationId,
    user_turn_index: usize,
) -> Result<(String, Vec<String>), HarnessError> {
    let bindings = store.list_bindings_for_conversation(conversation)?;
    let session_id = bindings
        .first()
        .map(|binding| binding.agent_session.as_str().to_owned())
        .ok_or_else(changed)?;
    let turns: Vec<String> = engine
        .get_session(&session_id)?
        .events
        .into_iter()
        .filter_map(|envelope| match envelope.event {
            AgentEvent::UserMessage { turn_id, .. } => Some(turn_id),
            _ => None,
        })
        .skip(user_turn_index)
        .collect();
    if turns.is_empty() {
        return Err(changed());
    }
    Ok((session_id, turns))
}

fn changed() -> HarnessError {
    HarnessError::AnswersChanged
}

pub(crate) fn find(
    bridge: &LiliaConversationBridge<'_>,
    store: &dyn ProductRepository,
    engine: &LiliaAgentEngine,
    conversation: &ConversationId,
    user_turn_index: usize,
) -> Result<DroppedAnswers, HarnessError> {
    let (session_id, turns) = dropped_turns(store, engine, conversation, user_turn_index)?;
    let checkpoints = engine.checkpoint_store();
    let mut commands = Vec::new();
    let mut commands_unknown = false;
    for turn in &turns {
        let ran = checkpoints.commands_of_turn(&session_id, turn);
        commands_unknown |= ran.is_err();
        for command in ran.unwrap_or_default() {
            if command.is_empty() || !commands.contains(&command) {
                commands.push(command);
            }
        }
    }
    let kept: Result<Vec<WorkspaceCheckpointSummary>, _> =
        engine.list_session_checkpoints(&session_id).map(|all| {
            all.into_iter()
                .filter(|c| turns.contains(&c.turn_id))
                .collect()
        });
    let restore_from = kept.as_ref().ok().and_then(|kept| {
        let has = |turn: &&String| kept.iter().any(|c| c.turn_id == **turn);
        turns.iter().find(has).cloned()
    });
    let readable = kept.is_ok()
        && turns
            .iter()
            .all(|turn| checkpoints.can_read_turn(&session_id, turn));
    let mut dropped = DroppedAnswers {
        session_id,
        user_turn_index,
        turns,
        restore_from,
        files: readable.then(Vec::new),
        not_restorable: Vec::new(),
        kept: Vec::new(),
        staying: Vec::new(),
        commands,
        commands_unknown,
        changed_later: false,
    };
    if let Some(turn) = dropped.restore_from.as_deref().filter(|_| readable) {
        let preview = bridge.preview_conversation_checkpoint_restore(conversation, turn);
        dropped.files = None;
        if let Ok(preview) = preview {
            dropped.not_restorable = preview.not_restorable();
            dropped.files = Some(preview.changes);
            dropped.kept = preview.kept;
            dropped.staying = preview.not_undone;
            dropped.changed_later = preview.changed_later;
        }
    }
    Ok(dropped)
}

pub(crate) fn check(
    store: &dyn ProductRepository,
    engine: &LiliaAgentEngine,
    conversation: &ConversationId,
    dropped: &DroppedAnswers,
) -> Result<(), HarnessError> {
    let (session_id, turns) = dropped_turns(store, engine, conversation, dropped.user_turn_index)?;
    if session_id == dropped.session_id && turns == dropped.turns {
        Ok(())
    } else {
        Err(changed())
    }
}

pub(crate) fn restore(
    bridge: &LiliaConversationBridge<'_>,
    conversation: &ConversationId,
    dropped: &DroppedAnswers,
) -> DroppedFilesRestore {
    let Some(turn) = &dropped.restore_from else {
        return DroppedFilesRestore::Done;
    };
    match bridge.restore_conversation_checkpoint(conversation, turn) {
        Err(err) => DroppedFilesRestore::Unknown(reason_in_words(&err)),
        Ok(restored) if restored.is_as_told(&dropped.staying) => DroppedFilesRestore::Done,
        Ok(restored) => DroppedFilesRestore::Left(restored.not_undone),
    }
}
