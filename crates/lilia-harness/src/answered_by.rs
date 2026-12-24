//! Which model gave the answers of a turn. The log says it with each report of usage, so that a
//! price does not change when another model is chosen later.

use std::collections::HashMap;
use std::sync::Mutex;

use mutsuki_agent_contracts::{AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentUsage};
use serde::{Deserialize, Serialize};

use crate::automation_service::now_unix_ms;
use crate::usage_stats::{add_usage, usage_tokens};

/// Marks a usage event that says only what was used since the last one, while a turn that ends by
/// itself reports all it used.
pub(crate) const USAGE_INCREASE: &str = "lilia.harness.usage_increase";

/// A model and the protocol of its provider, as far as they are known.
pub(crate) type PricedModel = (Option<String>, Option<String>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AnsweredBy {
    pub(crate) model: String,
    pub(crate) provider: Option<String>,
    /// That of the provider when it answered: it can change or be removed later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) protocol: Option<String>,
}

/// The price of an answer. `otherwise` applies if the log does not say which model gave it.
pub(crate) fn priced_model(
    answered_by: Option<&AnsweredBy>,
    otherwise: &PricedModel,
    protocol_of: impl Fn(&str) -> Option<String>,
) -> PricedModel {
    let Some(by) = answered_by else {
        return otherwise.clone();
    };
    let of_provider = || by.provider.as_deref().and_then(protocol_of);
    let protocol = by.protocol.clone().or_else(of_provider);
    (Some(by.model.clone()), protocol)
}

/// How the runner of a usage event is stored. The last one gave all answers that are left.
#[derive(Serialize, Deserialize)]
struct Answers {
    #[serde(flatten)]
    by: AnsweredBy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usage: Option<AgentUsage>,
}

/// By session and turn, what answered since the turn last reported its usage. The last model is at
/// the end. A fork has a turn of the same name.
#[derive(Default)]
pub(crate) struct AnsweringModels(Mutex<HashMap<(String, String), UnreportedAnswers>>);

pub(crate) type UnreportedAnswers = Vec<(AnsweredBy, AgentUsage)>;

impl AnsweringModels {
    pub(crate) fn add(&self, session_id: &str, turn_id: &str, by: AnsweredBy, usage: &AgentUsage) {
        let Ok(mut turns) = self.0.lock() else {
            return;
        };
        let answers = turns
            .entry((session_id.to_owned(), turn_id.to_owned()))
            .or_default();
        let known = answers.iter().position(|(known, _)| *known == by);
        let mut answer = known.map_or_else(
            || (by, AgentUsage::default()),
            |index| answers.remove(index),
        );
        add_usage(&mut answer.1, usage);
        answers.push(answer);
    }

    pub(crate) fn has_session(&self, session_id: &str) -> bool {
        let turns = self.0.lock();
        turns.is_ok_and(|turns| turns.keys().any(|(session, _)| session == session_id))
    }

    /// Writes to a usage event what answered. Returns whether the event changed.
    pub(crate) fn record_in(&self, envelope: &mut AgentEventEnvelope) -> bool {
        let AgentEvent::Usage { turn_id, .. } = &envelope.event else {
            return false;
        };
        let Some(answers) = self.take(&envelope.session_id, turn_id) else {
            return false;
        };
        envelope.meta.runner_id = to_runner_id(answers);
        envelope.meta.runner_id.is_some()
    }

    /// The report a turn owes when it reaches `state`: one that fails or is cancelled does not say
    /// what it used. It takes the place of `state` in the log.
    pub(crate) fn owed_before(&self, state: &AgentEventEnvelope) -> Option<AgentEventEnvelope> {
        let AgentEvent::TurnState { turn_id, status } = &state.event else {
            return None;
        };
        if matches!(status.as_str(), "running" | "started") {
            return None;
        }
        let mut owed = self.owed_by_turn(&state.session_id, turn_id, &state.meta.event_id)?;
        owed.sequence = state.sequence;
        Some(owed)
    }

    /// Like `owed`, for a turn that ends with `end_event`.
    pub(crate) fn owed_by_turn(
        &self,
        session_id: &str,
        turn_id: &str,
        end_event: &str,
    ) -> Option<AgentEventEnvelope> {
        let mut owed = self.owed(session_id, turn_id, &format!("{end_event}:usage"))?;
        owed.meta.turn_id = Some(turn_id.to_owned());
        if let AgentEvent::Usage { turn_id: of, .. } = &mut owed.event {
            turn_id.clone_into(of);
        }
        Some(owed)
    }

    /// Reports what answered under `asked_as` since the last report. The event has no turn and no
    /// number yet.
    pub(crate) fn owed(
        &self,
        session_id: &str,
        asked_as: &str,
        event_id: &str,
    ) -> Option<AgentEventEnvelope> {
        let answers = self.take(session_id, asked_as)?;
        let mut usage = AgentUsage::default();
        for (_, share) in &answers {
            add_usage(&mut usage, share);
        }
        Some(AgentEventEnvelope {
            session_id: session_id.to_owned(),
            sequence: 0,
            meta: AgentEventMeta {
                timestamp_unix_ms: now_unix_ms(),
                runner_id: to_runner_id(answers),
                ..AgentEventMeta::new(event_id, USAGE_INCREASE)
            },
            event: AgentEvent::Usage {
                turn_id: String::new(),
                usage,
            },
        })
    }

    /// What a turn has not reported yet, to give it back if the report cannot be stored.
    pub(crate) fn unreported(&self, session_id: &str, turn_id: &str) -> Option<UnreportedAnswers> {
        let key = (session_id.to_owned(), turn_id.to_owned());
        self.0.lock().ok()?.get(&key).cloned()
    }

    pub(crate) fn give_back(&self, session_id: &str, turn_id: &str, answers: UnreportedAnswers) {
        let since = self.take(session_id, turn_id).unwrap_or_default();
        for (by, usage) in answers.into_iter().chain(since) {
            self.add(session_id, turn_id, by, &usage);
        }
    }

    fn take(&self, session_id: &str, turn_id: &str) -> Option<UnreportedAnswers> {
        let key = (session_id.to_owned(), turn_id.to_owned());
        self.0.lock().ok()?.remove(&key)
    }
}

fn to_runner_id(answers: UnreportedAnswers) -> Option<String> {
    let last = answers.len().checked_sub(1)?;
    let answers: Vec<_> = answers
        .into_iter()
        .enumerate()
        .map(|(index, (by, usage))| Answers {
            by,
            usage: (index < last).then_some(usage),
        })
        .collect();
    serde_json::to_string(&answers).ok()
}

/// Splits what a usage event adds by the model that answered; `None` if the log does not say it.
pub(crate) fn by_answering_model(
    envelope: &AgentEventEnvelope,
    mut increase: AgentUsage,
) -> Vec<(Option<AnsweredBy>, AgentUsage)> {
    let recorded = envelope.meta.runner_id.as_deref();
    let answers: Vec<Answers> = recorded
        .and_then(|answers| serde_json::from_str(answers).ok())
        .unwrap_or_default();
    let mut shares = Vec::new();
    let mut rest = None;
    for Answers { by, usage } in answers {
        let by = (!by.model.trim().is_empty()).then_some(by);
        match usage {
            Some(usage) => shares.push((by, take_usage(&mut increase, &usage))),
            None => rest = by,
        }
    }
    shares.push((rest, increase));
    shares.retain(|(_, usage)| usage_tokens(usage) > 0);
    shares
}

fn take_usage(from: &mut AgentUsage, wanted: &AgentUsage) -> AgentUsage {
    let take = |from: &mut u64, wanted: u64| {
        let taken = wanted.min(*from);
        *from -= taken;
        taken
    };
    AgentUsage {
        input_tokens: take(&mut from.input_tokens, wanted.input_tokens),
        output_tokens: take(&mut from.output_tokens, wanted.output_tokens),
        total_tokens: take(&mut from.total_tokens, wanted.total_tokens),
        cache_read_tokens: take(&mut from.cache_read_tokens, wanted.cache_read_tokens),
        cache_creation_tokens: take(
            &mut from.cache_creation_tokens,
            wanted.cache_creation_tokens,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by(model: &str, provider: &str) -> AnsweredBy {
        AnsweredBy {
            model: model.into(),
            provider: Some(provider.into()),
            protocol: Some(format!("protocol of {provider}")),
        }
    }

    #[test]
    fn the_log_says_what_answered_without_the_provider() {
        let models = AnsweringModels::default();
        models.add(
            "session",
            "turn",
            by("one", "first"),
            &AgentUsage::new(1, 0),
        );
        models.add(
            "session",
            "turn",
            by("two", "second"),
            &AgentUsage::new(2, 0),
        );
        let owed = models.owed("session", "turn", "event").unwrap();
        assert!(models.owed("session", "turn", "event").is_none());

        let shares = by_answering_model(&owed, AgentUsage::new(3, 0));
        let priced: Vec<_> = shares
            .iter()
            .map(|(by, usage)| {
                let (model, protocol) = priced_model(by.as_ref(), &(None, None), |_| None);
                (model.unwrap(), protocol.unwrap(), usage.input_tokens)
            })
            .collect();
        let expect = |model: &str, provider, tokens| {
            (model.to_owned(), format!("protocol of {provider}"), tokens)
        };
        let expected = [expect("one", "first", 1), expect("two", "second", 2)];
        assert_eq!(priced, expected);
    }

    #[test]
    fn a_model_without_a_name_is_not_a_record() {
        let models = AnsweringModels::default();
        models.add("session", "turn", by(" ", "first"), &AgentUsage::new(1, 0));
        models.add("session", "turn", by("", "first"), &AgentUsage::new(2, 0));
        let owed = models.owed("session", "turn", "event").unwrap();
        let shares = by_answering_model(&owed, AgentUsage::new(3, 0));
        assert_eq!(shares.len(), 2);
        assert!(shares.iter().all(|(by, _)| by.is_none()));
    }
}
