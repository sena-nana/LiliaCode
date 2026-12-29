use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::ConversationId;
use lilia_storage::ProductRepository;

use crate::engine::{LiliaAgentEngine, ScannedSession};
use crate::{ConversationRunState, HarnessError};

/// Marks a session as interrupted and ends its turns if an unexpected exit cut it off, and fills
/// the run state of its conversation. What goes wrong is told to `report`.
pub(crate) fn recover_session(
    engine: &LiliaAgentEngine,
    products: &dyn ProductRepository,
    session: &ScannedSession,
    mut report: impl FnMut(HarnessError),
) {
    let session_id = session.session_id.as_str();
    let conversation_id = products
        .find_conversation_by_session(session_id)
        .unwrap_or_else(|err| {
            report(err.into());
            None
        });
    let turns = &session.open_turns;
    // Marked before the turns are closed, so that an exit in between loses nothing.
    if !turns.is_empty()
        && let Some(conversation_id) = &conversation_id
        && let Err(err) = mark_interrupted(products, conversation_id)
    {
        report(err);
    }
    let closed = if session.subagents.own.is_some() {
        engine.close_turns_of_subagent(session_id, turns)
    } else {
        let reason = "Interrupted by unexpected application exit.";
        engine.close_turns(session_id, turns, reason)
    };
    if let Err(err) = closed {
        report(err);
    }
    if let Some(conversation_id) = &conversation_id {
        let state = if turns.is_empty() {
            session.state
        } else {
            Some(ConversationRunState::Failed)
        };
        engine.run_states().settle(conversation_id, state);
    }
}

fn mark_interrupted(
    products: &dyn ProductRepository,
    conversation_id: &ConversationId,
) -> Result<(), HarnessError> {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    let mut conversation = products.get_conversation(conversation_id)?;
    let expected = conversation.revision.into();
    conversation.interrupted_at = Some(since_epoch.map_or(0, |passed| passed.as_millis() as i64));
    products.update_conversation(conversation, expected)?;
    products.set_failure_seen(conversation_id, false)?;
    Ok(())
}

/// Recovers the session of a conversation if the database did not give it at startup, or the log of
/// one of its subagents. Fails as long as it does not, so that nothing goes on after a turn that was
/// cut off or without a result.
pub(crate) fn recover_missed(
    engine: &LiliaAgentEngine,
    products: &dyn ProductRepository,
    conversation_id: &ConversationId,
    session_id: &str,
) -> Result<(), HarnessError> {
    let mut missed = engine.missed_at_startup();
    if !missed.contains(session_id) {
        return Ok(());
    }
    if let Some((_, session)) = engine.persistence().summary(session_id)? {
        let scan = engine.scan_sessions()?;
        let subagents = engine.subagent_manager();
        if let Some(error) = subagents.waiting_for_logs(&scan).get(session_id) {
            return Err(HarnessError::Persistence(error.to_string()));
        }
        let mut failure = None;
        recover_session(engine, products, &session, |err| failure = Some(err));
        if let Some(failure) = failure {
            return Err(failure);
        }
        let of = Some((conversation_id, session_id));
        subagents.settle_after_restart(&scan, of)?;
        if products
            .get_conversation(conversation_id)?
            .interrupted_at
            .is_some()
        {
            let failed = Some(ConversationRunState::Failed);
            engine.run_states().settle(conversation_id, failed);
        }
        engine.tell_recovered(conversation_id)?;
    }
    missed.remove(session_id);
    Ok(())
}
