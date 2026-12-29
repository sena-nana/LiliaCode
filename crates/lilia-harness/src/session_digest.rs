//! The little that overviews and statistics need of a session, whose log can be megabytes.

use std::borrow::Cow;
use std::collections::HashMap;

use lilia_product::RunFailure;
use mutsuki_agent_contracts::{AgentEvent, AgentEventEnvelope, AgentSession, AgentUsage};
use serde::{Deserialize, Serialize};

use crate::answered_by::{AnsweredBy, USAGE_INCREASE, by_answering_model};
use crate::compact::compacted_from;
use crate::subagent::{SUBAGENT_PLUGIN_ID, SubagentModel, child_session_id};
use crate::usage_stats::usage_tokens;

/// Stored in the summaries, whose version has to be raised when [`Self::of`] tells something else.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct SessionDigest {
    pub(crate) profile_id: String,
    /// What the subagent of this session was started with.
    pub(crate) subagent_model: SubagentModel,
    pub(crate) usage: Vec<RecordedUsage>,
    /// Turns that used more than they reported, each with the last time they did.
    pub(crate) unreported: Vec<(String, i64)>,
    /// The turn the log ends in, if it did not end.
    pub(crate) open_turn: Option<String>,
    /// The messages of the user.
    pub(crate) sent: Vec<RecordedMessage>,
    /// The final answers.
    pub(crate) answered: Vec<RecordedMessage>,
    /// All that the model is given, with the results of tools.
    pub(crate) message_count: usize,
    /// Each with the time it was started.
    pub(crate) subagent_sessions: Vec<(String, i64)>,
    /// The sessions whose earlier turns were summarized in this one.
    pub(crate) compacted_from: Vec<String>,
    /// Unix epoch milliseconds, 0 if no event has a time.
    pub(crate) last_event_at: i64,
    /// When the last turn started, was resumed or ended.
    pub(crate) last_turn_at: i64,
    pub(crate) end: TurnEnd,
}

/// Copies of an event in other sessions have the same ids and time.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RecordedMessage {
    pub(crate) turn_id: String,
    pub(crate) event_id: String,
    /// Unix epoch milliseconds, 0 if it was not recorded.
    pub(crate) at_ms: i64,
}

/// Has the ids and the time of [`RecordedMessage`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RecordedUsage {
    pub(crate) turn_id: String,
    pub(crate) event_id: String,
    /// Unix epoch milliseconds, 0 if it was not recorded.
    pub(crate) at_ms: i64,
    /// By the model that answered, if it was recorded.
    pub(crate) usage: Vec<(Option<AnsweredBy>, AgentUsage)>,
}

/// Reads what each usage event of a log adds. A turn that is resumed reports what it used before
/// again, while a subagent reports every step on its own and a turn that did not complete only what
/// it had not reported.
#[derive(Default)]
pub(crate) struct UsageIncreases<'a> {
    reported: HashMap<&'a str, &'a AgentUsage>,
}

impl<'a> UsageIncreases<'a> {
    /// `None` if the event reports no usage. The events must be passed in the order of the log.
    pub(crate) fn next(&mut self, envelope: &'a AgentEventEnvelope) -> Option<AgentUsage> {
        let AgentEvent::Usage { turn_id, usage } = &envelope.event else {
            return None;
        };
        if [SUBAGENT_PLUGIN_ID, USAGE_INCREASE].contains(&envelope.meta.summary.as_str()) {
            return Some(usage.clone());
        }
        let before = self.reported.insert(turn_id, usage);
        let increase = before.and_then(|before| {
            Some(AgentUsage {
                input_tokens: usage.input_tokens.checked_sub(before.input_tokens)?,
                output_tokens: usage.output_tokens.checked_sub(before.output_tokens)?,
                total_tokens: usage.total_tokens.checked_sub(before.total_tokens)?,
                cache_read_tokens: usage
                    .cache_read_tokens
                    .checked_sub(before.cache_read_tokens)?,
                cache_creation_tokens: usage
                    .cache_creation_tokens
                    .checked_sub(before.cache_creation_tokens)?,
            })
        });
        Some(increase.unwrap_or_else(|| usage.clone()))
    }
}

/// The same log with usage events that say what they add.
pub(crate) fn with_usage_increases(
    mut events: Cow<'_, [AgentEventEnvelope]>,
) -> Cow<'_, [AgentEventEnvelope]> {
    let mut increases = UsageIncreases::default();
    let mut changed = Vec::new();
    for (index, envelope) in events.iter().enumerate() {
        if let AgentEvent::Usage { usage, .. } = &envelope.event
            && let Some(increase) = increases.next(envelope)
            && *usage != increase
        {
            changed.push((index, increase));
        }
    }
    for (index, increase) in changed {
        if let AgentEvent::Usage { usage, .. } = &mut events.to_mut()[index].event {
            *usage = increase;
        }
    }
    events
}

/// What a turn did since it last reported its usage.
#[derive(Default)]
struct Unreported {
    has_reported: bool,
    answered_at: Option<i64>,
    resumed_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum TurnEnd {
    #[default]
    Other,
    LimitReached,
    Failed(Option<RunFailure>),
}

impl SessionDigest {
    pub(crate) fn of(session: &AgentSession) -> Self {
        let mut digest = Self {
            profile_id: session.profile_id.clone(),
            subagent_model: SubagentModel::of(session),
            message_count: session.messages.len(),
            compacted_from: compacted_from(&session.events).map(str::to_owned).collect(),
            ..Self::default()
        };
        let mut increases = UsageIncreases::default();
        let mut turns: HashMap<&str, Unreported> = HashMap::new();
        let (mut error, mut last_turn) = (None, None);
        for envelope in &session.events {
            let at_ms = i64::try_from(envelope.meta.timestamp_unix_ms).unwrap_or(0);
            digest.last_event_at = digest.last_event_at.max(at_ms);
            let message = |turn_id: &String| RecordedMessage {
                turn_id: turn_id.clone(),
                event_id: envelope.meta.event_id.clone(),
                at_ms,
            };
            match &envelope.event {
                AgentEvent::UserMessage { turn_id, .. } => digest.sent.push(message(turn_id)),
                AgentEvent::FinalResponse { turn_id, .. } => {
                    digest.answered.push(message(turn_id));
                }
                AgentEvent::Usage { turn_id, .. } => {
                    let usage = increases.next(envelope).unwrap_or_default();
                    let turn = turns.entry(turn_id).or_default();
                    turn.has_reported = true;
                    turn.resumed_at = None;
                    if usage_tokens(&usage) > 0 {
                        turn.answered_at = None;
                        digest.usage.push(RecordedUsage {
                            turn_id: turn_id.clone(),
                            event_id: envelope.meta.event_id.clone(),
                            at_ms,
                            usage: by_answering_model(envelope, usage),
                        });
                    }
                }
                AgentEvent::StepState {
                    turn_id, status, ..
                } if status == "model_completed" => {
                    turns.entry(turn_id).or_default().answered_at = Some(at_ms);
                }
                AgentEvent::SubAgentStatus { status, .. } => {
                    let session = child_session_id(&status.child_run_id);
                    let subagents = &mut digest.subagent_sessions;
                    if !subagents.iter().any(|(known, _)| known == &session) {
                        // Older versions recorded no time, but the turn around it has one.
                        let started_at = if at_ms > 0 {
                            at_ms
                        } else {
                            digest.last_event_at
                        };
                        subagents.push((session, started_at));
                    }
                }
                AgentEvent::Failed {
                    turn_id,
                    error: failed,
                } => {
                    let failure = RunFailure {
                        code: failed.code.clone(),
                        message: failed.message.clone(),
                    };
                    error = Some((turn_id.clone(), failure));
                }
                AgentEvent::TurnState { turn_id, status } => {
                    last_turn = Some(turn_id.clone());
                    if at_ms > 0 {
                        digest.last_turn_at = at_ms;
                    }
                    let is_open = matches!(status.as_str(), "running" | "started");
                    digest.open_turn = is_open.then(|| turn_id.clone());
                    if is_open {
                        error = None;
                        let turn = turns.entry(turn_id).or_default();
                        turn.resumed_at = turn.has_reported.then_some(at_ms);
                    }
                    digest.end = match status.as_str() {
                        "failed" => TurnEnd::Failed(None),
                        "budget_exceeded" => TurnEnd::LimitReached,
                        _ => TurnEnd::Other,
                    };
                }
                _ => {}
            }
        }
        // The error is recorded before or after the state of its turn.
        if let (TurnEnd::Failed(shown), Some((turn_id, failure))) = (&mut digest.end, error)
            && (turn_id.is_none() || turn_id == last_turn)
        {
            *shown = Some(failure);
        }
        digest.unreported = turns
            .into_iter()
            .filter_map(|(turn_id, turn)| {
                let at_ms = turn.answered_at.max(turn.resumed_at)?;
                Some((turn_id.to_owned(), at_ms))
            })
            .collect();
        digest
    }
}
