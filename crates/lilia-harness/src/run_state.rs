//! What a conversation is doing right now.
//!
//! The session log is the source; this index only spares readers from loading every session. It is
//! never stored.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use lilia_contracts::{ConversationId, ProductConversation};
use mutsuki_agent_contracts::{AgentEvent, AgentRunResult, AgentRunStatus, AgentSession};

use crate::HarnessError;
use crate::conversation_bridge::now_unix_ms;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ConversationRunState {
    Running,
    /// Waits for an approval or an answer.
    WaitingUser,
    #[default]
    Idle,
    /// The last turn failed or was cut off.
    Failed,
}

impl ConversationRunState {
    /// `None` while nothing was said yet.
    pub(crate) fn from_session(session: &AgentSession) -> Option<Self> {
        let last_turn = session
            .events
            .iter()
            .rev()
            .find_map(|envelope| match &envelope.event {
                AgentEvent::TurnState { status, .. } => Some(status.as_str()),
                _ => None,
            });
        match last_turn {
            Some("running" | "started") => Some(Self::Running),
            Some("waiting_approval" | "waiting_interaction") => Some(Self::WaitingUser),
            Some("failed" | "budget_exceeded") => Some(Self::Failed),
            Some(_) => Some(Self::Idle),
            None => (!session.messages.is_empty()).then_some(Self::Idle),
        }
    }

    pub(crate) fn after_run(result: &Result<AgentRunResult, HarnessError>) -> Self {
        match result {
            Ok(result) => match result.status {
                AgentRunStatus::Completed | AgentRunStatus::Cancelled => Self::Idle,
                AgentRunStatus::WaitingApproval | AgentRunStatus::WaitingInteraction => {
                    Self::WaitingUser
                }
                AgentRunStatus::Failed | AgentRunStatus::BudgetExceeded => Self::Failed,
            },
            Err(HarnessError::Cancelled { .. }) => Self::Idle,
            Err(_) => Self::Failed,
        }
    }
}

/// The status phones and the service listing show, in the words released phones know. They refuse to
/// send to a "blocked" conversation, so a failed one is reported as waiting.
pub(crate) fn reported_status(state: Option<ConversationRunState>) -> &'static str {
    match state {
        None => "draft",
        Some(ConversationRunState::Running) => "running",
        Some(ConversationRunState::WaitingUser | ConversationRunState::Failed) => "waiting",
        Some(ConversationRunState::Idle) => "done",
    }
}

type Listener = Arc<dyn Fn() + Send + Sync>;
type Settled = Arc<dyn Fn(&ConversationId) + Send + Sync>;

#[derive(Default)]
pub struct ConversationRunStates {
    entries: Mutex<HashMap<ConversationId, Entry>>,
    listener: Mutex<Option<Listener>>,
    settled: Mutex<Vec<Settled>>,
}

impl std::fmt::Debug for ConversationRunStates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConversationRunStates")
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Entry {
    active_runs: usize,
    settled: Option<ConversationRunState>,
    new_turn_started_at: i64,
}

impl Entry {
    fn state(&self) -> Option<ConversationRunState> {
        if self.active_runs > 0 {
            return Some(ConversationRunState::Running);
        }
        self.settled
    }
}

impl ConversationRunStates {
    /// Called after a state changed, from the thread that changed it.
    pub fn set_listener(&self, listener: Option<Listener>) {
        *lock(&self.listener) = listener;
    }

    /// Something that is shown with the states changed during a run.
    pub(crate) fn report_change(&self) {
        let listener = lock(&self.listener).clone();
        if let Some(listener) = listener {
            listener();
        }
    }

    /// Called like the listener when a conversation neither runs nor waits for the user any more.
    pub(crate) fn on_settled(&self, settled: Settled) {
        lock(&self.settled).push(settled);
    }

    /// Whether the conversation runs or waits for the user.
    pub(crate) fn is_busy(&self, conversation_id: &ConversationId) -> bool {
        matches!(
            self.state(conversation_id),
            ConversationRunState::Running | ConversationRunState::WaitingUser
        )
    }

    pub fn state(&self, conversation_id: &ConversationId) -> ConversationRunState {
        self.known_state(conversation_id).unwrap_or_default()
    }

    /// When the last run that did not resume a turn started, 0 if none did since the program was
    /// opened.
    pub(crate) fn new_turn_started_at(&self, conversation_id: &ConversationId) -> i64 {
        lock(&self.entries)
            .get(conversation_id)
            .map_or(0, |entry| entry.new_turn_started_at)
    }

    /// Whether no turn of the conversation is known. An imported one is unknown until it is opened.
    pub fn is_unused(&self, conversation_id: &ConversationId) -> bool {
        self.known_state(conversation_id).is_none()
    }

    /// Runs `change` unless the conversation was used. No turn is marked as
    /// running in the meantime, but one may already be preparing its prompt.
    pub(crate) fn while_unused<T>(
        &self,
        conversation_id: &ConversationId,
        change: impl FnOnce() -> T,
    ) -> Option<T> {
        let entries = lock(&self.entries);
        let unused = entries
            .get(conversation_id)
            .and_then(Entry::state)
            .is_none();
        unused.then(change)
    }

    fn known_state(&self, conversation_id: &ConversationId) -> Option<ConversationRunState> {
        lock(&self.entries)
            .get(conversation_id)
            .and_then(Entry::state)
    }

    pub(crate) fn reported_status(&self, conversation: &ProductConversation) -> &'static str {
        reported_status(
            self.known_state(&conversation.id)
                .or_else(|| imported_state(conversation)),
        )
    }

    /// Sets the state of a conversation no run is working on. A log that ends inside a turn is one
    /// that was cut off, so it settles as idle.
    pub(crate) fn settle(
        &self,
        conversation_id: &ConversationId,
        state: Option<ConversationRunState>,
    ) {
        let state = state.map(|state| match state {
            ConversationRunState::Running => ConversationRunState::Idle,
            state => state,
        });
        self.change(conversation_id, |entry| entry.settled = state);
    }

    pub(crate) fn forget(&self, conversation_id: &ConversationId) {
        lock(&self.entries).remove(conversation_id);
        self.report_settled(conversation_id);
    }

    /// Marks the conversation as running until the returned value is finished or dropped. Runs can
    /// nest: a resumed turn may start another one.
    pub(crate) fn start(
        self: &Arc<Self>,
        conversation_id: &ConversationId,
        resuming: bool,
    ) -> ActiveRun {
        self.change(conversation_id, |entry| {
            entry.active_runs += 1;
            if !resuming {
                entry.new_turn_started_at = now_unix_ms();
            }
        });
        ActiveRun {
            states: Arc::clone(self),
            conversation_id: conversation_id.clone(),
            outcome: Some(ConversationRunState::Failed),
        }
    }

    /// A run waits behind another one. The conversation counts as running until the returned value
    /// is dropped, so that it does not settle between the two.
    pub(crate) fn expect_run(self: &Arc<Self>, conversation_id: &ConversationId) -> ActiveRun {
        self.change(conversation_id, |entry| entry.active_runs += 1);
        ActiveRun {
            states: Arc::clone(self),
            conversation_id: conversation_id.clone(),
            outcome: None,
        }
    }

    fn change(&self, conversation_id: &ConversationId, change: impl FnOnce(&mut Entry)) {
        let changed = {
            let mut entries = lock(&self.entries);
            let entry = entries.entry(conversation_id.clone()).or_default();
            let before = entry.state();
            change(entry);
            before != entry.state()
        };
        let listener = lock(&self.listener).clone();
        if let Some(listener) = listener.filter(|_| changed) {
            listener();
        }
        if changed && !self.is_busy(conversation_id) {
            self.report_settled(conversation_id);
        }
    }

    fn report_settled(&self, conversation_id: &ConversationId) {
        let settled = lock(&self.settled).clone();
        for settled in settled {
            settled(conversation_id);
        }
    }
}

/// Imported conversations have messages but no session until they are opened.
pub(crate) fn imported_state(conversation: &ProductConversation) -> Option<ConversationRunState> {
    conversation
        .legacy_source
        .is_some()
        .then_some(ConversationRunState::Idle)
}

/// Settles as failed when dropped unfinished, so a panicking turn does not look like a running one.
#[derive(Debug)]
pub(crate) struct ActiveRun {
    states: Arc<ConversationRunStates>,
    conversation_id: ConversationId,
    /// `None` if it settles nothing.
    outcome: Option<ConversationRunState>,
}

impl ActiveRun {
    pub(crate) fn finish(mut self, outcome: ConversationRunState) {
        self.outcome = Some(outcome);
    }
}

impl Drop for ActiveRun {
    fn drop(&mut self) {
        let outcome = self.outcome;
        self.states.change(&self.conversation_id, |entry| {
            entry.active_runs = entry.active_runs.saturating_sub(1);
            entry.settled = outcome.or(entry.settled);
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
