//! The names of sent messages. A message keeps its name when other turns answer it: after an error,
//! when its answer is made anew, and when it was summarized.

use mutsuki_agent_contracts::{AgentEvent, AgentEventEnvelope, AgentSession};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::compact::summarized_messages;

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
    #[serde(skip)]
    is_of_run: bool,
}

impl SentMessage {
    pub(crate) fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            is_rewritten: false,
            goes_on: false,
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
