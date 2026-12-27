//! The names of sent messages. A message keeps its name when other turns answer it: after an error,
//! when its answer is made anew, and when it was summarized.

use lilia_contracts::MemoryId;
use mutsuki_agent_contracts::{AgentEvent, AgentEventEnvelope, AgentSession};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::compact::summarized_messages;
use crate::provided_memories::memories_of_turn;

const SENT_META: &str = "sent";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SentMessage {
    id: String,
    /// The log does not hold the text as it was sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_rewritten: bool,
    /// Nobody sent it: the agent went on with the work of the turn before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    goes_on: bool,
    /// When the message was sent first, if this is an answer to it that replaced another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) first_sent_at: Option<i64>,
    /// The memories that an answer to it was given and that count as provided for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) counted_memories: Vec<MemoryId>,
    /// What the user typed, if a skill put its own text around it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) typed: Option<String>,
    #[serde(skip)]
    is_of_run: bool,
}

impl SentMessage {
    pub(crate) fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            is_rewritten: false,
            goes_on: false,
            first_sent_at: None,
            counted_memories: Vec::new(),
            typed: None,
            is_of_run: false,
        }
    }

    /// The prompt of a run. Nobody sends it again, so its name is not kept.
    pub(crate) fn of_run(turn_id: &str) -> Self {
        Self {
            is_of_run: true,
            ..Self::new(turn_id)
        }
    }

    pub(crate) fn going_on(turn_id: &str) -> Self {
        Self {
            goes_on: true,
            ..Self::new(turn_id)
        }
    }

    pub(crate) fn goes_on(&self) -> bool {
        self.goes_on
    }

    /// The message of this name that takes the place of the one in `turn_id`.
    pub(crate) fn in_place_of(
        id: String,
        session: &AgentSession,
        turn_id: &str,
        metadata: Option<&Value>,
        sent_at: u64,
    ) -> Self {
        let before = Self::of(turn_id, metadata);
        let mut counted_memories = before.counted_memories;
        for memory in memories_of_turn(&session.events, turn_id) {
            if !counted_memories.contains(&memory) {
                counted_memories.push(memory);
            }
        }
        // Old logs do not tell the time.
        let sent_at = i64::try_from(sent_at).ok().filter(|at| *at > 0);
        Self {
            first_sent_at: before.first_sent_at.or(sent_at),
            counted_memories,
            ..Self::new(id)
        }
    }

    pub(crate) fn with_history_of(self, other: Self) -> Self {
        Self {
            first_sent_at: other.first_sent_at,
            counted_memories: other.counted_memories,
            ..self
        }
    }

    pub(crate) fn renamed(self, id: String) -> Self {
        Self {
            id,
            is_rewritten: false,
            ..self
        }
    }

    pub(crate) fn or_rewritten(mut self, is_rewritten: bool) -> Self {
        self.is_rewritten |= is_rewritten;
        self
    }

    /// Adds to the message what its turn does not tell.
    pub(crate) fn note_in(&self, turn_id: &str, metadata: &mut Option<Value>) {
        if !self.is_of_run
            && *self != Self::new(turn_id)
            && let Some(metadata) = metadata.get_or_insert_with(|| json!({})).as_object_mut()
        {
            metadata.insert(SENT_META.into(), json!(self));
        }
    }

    pub(crate) fn of(turn_id: &str, metadata: Option<&Value>) -> Self {
        metadata
            .and_then(|metadata| metadata.get(SENT_META))
            .and_then(|sent| Self::deserialize(sent).ok())
            .unwrap_or_else(|| Self::new(turn_id))
    }

    pub(crate) fn into_id(self) -> String {
        self.id
    }
}

/// The message that the event holds, and its text there.
pub(crate) fn sent_message(event: &AgentEventEnvelope) -> Option<(SentMessage, &str)> {
    match &event.event {
        AgentEvent::UserMessage {
            turn_id,
            content,
            metadata,
        } => Some((SentMessage::of(turn_id, metadata.as_ref()), content)),
        _ => None,
    }
}

pub(crate) fn has_message(session: &AgentSession, id: &str) -> bool {
    find(session, id).is_some()
}

/// Whether a message of this name cannot have been `text`.
pub(crate) fn differs(session: &AgentSession, id: &str, text: &str) -> bool {
    matches!(find(session, id), Some(Some(known)) if known.trim() != text.trim())
}

/// The text of the message, if that is still known as it was sent.
fn find<'a>(session: &'a AgentSession, id: &str) -> Option<Option<&'a str>> {
    let messages = session.events.iter().filter_map(sent_message);
    let mut named = messages.filter(|(sent, _)| sent.id == id);
    match named.next() {
        Some((sent, text)) => Some((!sent.is_rewritten).then_some(text)),
        None => summarized_messages(session)
            .any(|one| one == id)
            .then_some(None),
    }
}
