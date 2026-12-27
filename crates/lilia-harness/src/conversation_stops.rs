use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lilia_contracts::ConversationId;

/// When the user stopped which conversation. A run asks here whether it was stopped since it was
/// wanted, because it may have no session and no task yet that could be cancelled.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConversationStops(Arc<Mutex<Stops>>);

#[derive(Debug, Default)]
struct Stops {
    count: u64,
    last: HashMap<ConversationId, u64>,
    deleted: HashSet<ConversationId>,
}

/// A point in the order of all stops.
#[derive(Clone, Copy, Debug)]
pub struct StopMark(u64);

impl StopMark {
    pub(crate) const BEFORE_ALL: Self = Self(0);
}

/// Whether a conversation was stopped since a point.
#[derive(Clone, Debug)]
pub(crate) struct StopWatch {
    stops: ConversationStops,
    conversation: ConversationId,
    since: StopMark,
}

impl StopWatch {
    pub(crate) fn is_stopped(&self) -> bool {
        self.stops.is_stopped_since(&self.conversation, self.since)
    }
}

impl ConversationStops {
    pub(crate) fn mark(&self) -> StopMark {
        StopMark(self.lock().count)
    }

    pub(crate) fn watch(&self, conversation: &ConversationId, since: StopMark) -> StopWatch {
        StopWatch {
            stops: self.clone(),
            conversation: conversation.clone(),
            since,
        }
    }

    pub(crate) fn stop(&self, conversation: &ConversationId) {
        let mut stops = self.lock();
        stops.count += 1;
        let count = stops.count;
        stops.last.insert(conversation.clone(), count);
    }

    /// Forgets the stops of a deleted conversation. As long as one is not `free` of runs, these still
    /// have to see that they were stopped; it is then forgotten with one that is deleted later.
    pub(crate) fn forget_deleted(
        &self,
        conversation: &ConversationId,
        free: impl Fn(&ConversationId) -> bool,
    ) {
        let mut stops = self.lock();
        let Stops { last, deleted, .. } = &mut *stops;
        deleted.insert(conversation.clone());
        deleted.retain(|conversation| {
            let is_free = free(conversation);
            if is_free {
                last.remove(conversation);
            }
            !is_free
        });
    }

    pub(crate) fn is_stopped_since(&self, conversation: &ConversationId, mark: StopMark) -> bool {
        let stops = self.lock();
        stops.last.get(conversation).is_some_and(|at| *at > mark.0)
    }

    fn lock(&self) -> MutexGuard<'_, Stops> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deleted_conversation_is_forgotten_once_nothing_runs_there() {
        let stops = ConversationStops::default();
        let [busy, free] = ["busy", "free"].map(|id| ConversationId::new(id).unwrap());
        let mark = stops.mark();
        stops.stop(&busy);
        stops.forget_deleted(&busy, |_| false);
        assert!(stops.is_stopped_since(&busy, mark));

        stops.stop(&free);
        stops.forget_deleted(&free, |_| true);
        let stops = stops.lock();
        assert!(stops.last.is_empty() && stops.deleted.is_empty());
    }
}
