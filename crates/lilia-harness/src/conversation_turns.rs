use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use lilia_contracts::ConversationId;

/// Runs of one conversation follow one another in the order in which they came. Each writes to the
/// log also before and after its turn, which would fail the turn of another run.
#[derive(Debug, Default)]
pub(crate) struct ConversationTurns {
    turns: Mutex<Turns>,
    moved: Condvar,
}

#[derive(Debug, Default)]
struct Turns {
    /// For each conversation the turn at work and those that wait.
    queues: HashMap<ConversationId, VecDeque<Place>>,
    next_ticket: u64,
    /// Turns that are not to go on, although the user did not stop their conversation.
    ended: HashSet<String>,
}

#[derive(Debug)]
struct Place {
    ticket: u64,
    turn: String,
    /// It, or one that it went on from, may have changed something.
    did_something: bool,
}

impl Turns {
    fn at_work(&self, conversation: &ConversationId) -> Option<&Place> {
        self.queues.get(conversation)?.front()
    }

    fn join(&mut self, conversation: &ConversationId, turn: &str) -> u64 {
        self.next_ticket += 1;
        let ticket = self.next_ticket;
        let queue = self.queues.entry(conversation.clone()).or_default();
        queue.push_back(Place {
            ticket,
            turn: turn.to_owned(),
            did_something: false,
        });
        ticket
    }
}

impl ConversationTurns {
    /// Waits until the runs that came before `turn` are over. The run of `turn` lasts until the
    /// returned value is dropped.
    pub(crate) fn enter(
        self: &Arc<Self>,
        conversation: &ConversationId,
        turn: &str,
    ) -> ConversationTurn {
        let mut turns = self.lock();
        let ticket = turns.join(conversation, turn);
        let is_behind = |turns: &mut Turns| {
            let first = turns.at_work(conversation);
            first.is_some_and(|first| first.ticket != ticket)
        };
        drop(
            self.moved
                .wait_while(turns, is_behind)
                .unwrap_or_else(PoisonError::into_inner),
        );
        self.place(conversation, ticket)
    }

    /// Like [`Self::enter`], but `None` if it would have to wait.
    pub(crate) fn try_enter(
        self: &Arc<Self>,
        conversation: &ConversationId,
        turn: &str,
    ) -> Option<ConversationTurn> {
        let mut turns = self.lock();
        if turns.at_work(conversation).is_some() {
            return None;
        }
        let ticket = turns.join(conversation, turn);
        drop(turns);
        Some(self.place(conversation, ticket))
    }

    /// The run of `turn` goes on with the turn `next`.
    pub(crate) fn follow(&self, conversation: &ConversationId, turn: &str, next: &str) {
        let mut turns = self.lock();
        let queue = turns.queues.get_mut(conversation);
        if let Some(first) = queue.and_then(|queue| queue.front_mut())
            && first.turn == turn
        {
            next.clone_into(&mut first.turn);
        }
        if turns.ended.remove(turn) {
            turns.ended.insert(next.to_owned());
        }
    }

    /// Ends `turn` if it is at work or waits here. If it is at work, no other one begins until the
    /// returned value is dropped, so that the caller can interrupt it.
    pub(crate) fn end(
        self: &Arc<Self>,
        conversation: &ConversationId,
        turn: &str,
    ) -> Option<ConversationTurn> {
        let mut guard = self.lock();
        let turns = &mut *guard;
        let queue = turns.queues.get_mut(conversation)?;
        let at = queue.iter().position(|place| place.turn == turn)?;
        turns.ended.insert(turn.to_owned());
        if at > 0 {
            return None;
        }
        turns.next_ticket += 1;
        let ticket = turns.next_ticket;
        let place = Place {
            ticket,
            turn: String::new(),
            did_something: false,
        };
        queue.insert(1, place);
        drop(guard);
        Some(self.place(conversation, ticket))
    }

    /// Whether the turn at work was ended.
    pub(crate) fn is_ended(&self, conversation: &ConversationId) -> bool {
        let turns = self.lock();
        let first = turns.at_work(conversation);
        first.is_some_and(|first| turns.ended.contains(&first.turn))
    }

    /// Notes that the run at work may have changed something.
    pub(crate) fn note_effect(&self, conversation: &ConversationId) {
        let mut turns = self.lock();
        let queue = turns.queues.get_mut(conversation);
        if let Some(first) = queue.and_then(|queue| queue.front_mut()) {
            first.did_something = true;
        }
    }

    /// Whether [`Self::note_effect`] was called for the run at work.
    pub(crate) fn has_effect(&self, conversation: &ConversationId) -> bool {
        let turns = self.lock();
        let first = turns.at_work(conversation);
        first.is_some_and(|first| first.did_something)
    }

    /// Whether no run of the conversation is at work.
    pub(crate) fn is_free(&self, conversation: &ConversationId) -> bool {
        self.lock().at_work(conversation).is_none()
    }

    fn place(self: &Arc<Self>, conversation: &ConversationId, ticket: u64) -> ConversationTurn {
        ConversationTurn {
            turns: Arc::clone(self),
            conversation: conversation.clone(),
            ticket,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Turns> {
        self.turns.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub(crate) struct ConversationTurn {
    turns: Arc<ConversationTurns>,
    conversation: ConversationId,
    ticket: u64,
}

impl ConversationTurn {
    /// The id of the turn.
    pub(crate) fn id(&self) -> String {
        let turns = self.turns.lock();
        let queue = turns.queues.get(&self.conversation);
        let own = queue.and_then(|queue| queue.iter().find(|one| one.ticket == self.ticket));
        own.map(|own| own.turn.clone()).unwrap_or_default()
    }
}

impl Drop for ConversationTurn {
    fn drop(&mut self) {
        let mut turns = self.turns.lock();
        let Some(queue) = turns.queues.get_mut(&self.conversation) else {
            return;
        };
        let at = queue.iter().position(|one| one.ticket == self.ticket);
        let left = at.and_then(|at| queue.remove(at));
        if queue.is_empty() {
            turns.queues.remove(&self.conversation);
        }
        if let Some(left) = left {
            turns.ended.remove(&left.turn);
        }
        drop(turns);
        self.turns.moved.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    fn conversation(id: &str) -> ConversationId {
        ConversationId::new(id).unwrap()
    }

    fn wait_until(is_so: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !is_so() {
            assert!(Instant::now() < end, "it took too long");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn waiting(turns: &ConversationTurns, id: &str) -> usize {
        let turns = turns.lock();
        turns.queues.get(&conversation(id)).map_or(0, VecDeque::len)
    }

    #[test]
    fn runs_of_a_conversation_begin_in_the_order_in_which_they_came() {
        let turns = Arc::new(ConversationTurns::default());
        let order = Arc::new(Mutex::new(Vec::new()));
        let first = turns.enter(&conversation("a"), "first");
        let _other = turns.enter(&conversation("b"), "other");
        let mut runs = Vec::new();
        for number in 0..20 {
            let (own, order) = (Arc::clone(&turns), Arc::clone(&order));
            runs.push(thread::spawn(move || {
                let _turn = own.enter(&conversation("a"), &format!("turn-{number}"));
                order.lock().unwrap().push(number);
            }));
            wait_until(|| waiting(&turns, "a") == number + 2);
        }
        assert!(turns.try_enter(&conversation("a"), "late").is_none());
        drop(first);
        for run in runs {
            run.join().unwrap();
        }
        assert_eq!(*order.lock().unwrap(), (0..20).collect::<Vec<_>>());
        assert_eq!(waiting(&turns, "a"), 0);
        assert!(turns.try_enter(&conversation("a"), "late").is_some());
    }

    #[test]
    fn ending_a_turn_leaves_the_others_alone() {
        let turns = Arc::new(ConversationTurns::default());
        let id = conversation("a");
        assert!(turns.end(&id, "of-the-run").is_none());
        let own = turns.enter(&id, "own");
        thread::scope(|scope| {
            let of_the_run = scope.spawn(|| {
                let _turn = turns.enter(&id, "of-the-run");
                turns.is_ended(&id)
            });
            wait_until(|| waiting(&turns, "a") == 2);
            // It is over when it begins.
            assert!(turns.end(&id, "of-the-run").is_none());
            assert!(!turns.is_ended(&id));
            drop(own);
            assert!(of_the_run.join().unwrap());
        });

        let retried = turns.enter(&id, "one");
        assert!(turns.end(&id, "one").is_some());
        turns.follow(&id, "one", "two");
        assert!(turns.is_ended(&id));
        drop(retried);
        let _next = turns.enter(&id, "next");
        assert!(!turns.is_ended(&id));
        assert_eq!(turns.lock().ended.len(), 0);
    }
}
