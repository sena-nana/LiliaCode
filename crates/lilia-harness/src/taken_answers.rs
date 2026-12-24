use std::sync::{Mutex, MutexGuard, PoisonError};

use lilia_contracts::ConversationId;
use mutsuki_agent_contracts::InteractionResolution;

/// The questions and plans that somebody is just answering. Of several answers only the first may
/// have any effect, and until its turn ends the log may not show yet that it was given.
#[derive(Default)]
pub(crate) struct TakenAnswers(Mutex<Vec<Key>>);

#[derive(Clone, PartialEq, Eq)]
struct Key {
    conversation: ConversationId,
    turn: String,
    version: u64,
    interaction: String,
}

/// Holds its interactions until it is dropped.
pub(crate) struct Taken<'a> {
    all: &'a TakenAnswers,
    keys: Vec<Key>,
}

impl TakenAnswers {
    /// `None` if any of the interactions is taken. Whoever holds them must then look into the log:
    /// an answer that was dropped before has left its trace there.
    pub(crate) fn take(
        &self,
        conversation: &ConversationId,
        resolutions: &[InteractionResolution],
    ) -> Option<Taken<'_>> {
        let keys: Vec<Key> = resolutions
            .iter()
            .map(|resolution| Key {
                conversation: conversation.clone(),
                turn: resolution.turn_id.clone(),
                version: resolution.version,
                interaction: resolution.interaction_id.clone(),
            })
            .collect();
        let mut taken = self.lock();
        if keys.iter().any(|key| taken.contains(key)) {
            return None;
        }
        taken.extend(keys.iter().cloned());
        Some(Taken { all: self, keys })
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Key>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        self.all.lock().retain(|key| !self.keys.contains(key));
    }
}
