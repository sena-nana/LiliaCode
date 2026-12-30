use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::ConversationId;
use lilia_storage::ProductRepository;

use crate::engine::{LiliaAgentEngine, ScannedSession, SessionScan};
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
    recover_missed_session(engine, products, conversation_id, session_id)?;
    recover_missed_subagents(engine, products, conversation_id, session_id)
}

/// Like [`recover_missed`], but the results of subagents may still be missing. That is enough to
/// read the conversation.
pub(crate) fn recover_missed_for_reading(
    engine: &LiliaAgentEngine,
    products: &dyn ProductRepository,
    conversation_id: &ConversationId,
    session_id: &str,
) -> Result<(), HarnessError> {
    recover_missed_session(engine, products, conversation_id, session_id)?;
    // Tried again before anything goes on.
    let _ = recover_missed_subagents(engine, products, conversation_id, session_id);
    Ok(())
}

fn recover_missed_session(
    engine: &LiliaAgentEngine,
    products: &dyn ProductRepository,
    conversation_id: &ConversationId,
    session_id: &str,
) -> Result<(), HarnessError> {
    let mut missed = engine.missed_at_startup();
    if !missed.sessions.contains(session_id) {
        return Ok(());
    }
    if engine.persistence().summary(session_id)?.is_some() {
        let scan = scan_with(engine, session_id)?;
        settle(engine, products, conversation_id, session_id, &scan)?;
        let mut waiting = engine.subagent_manager().waiting_for_logs(&scan);
        if let Some(logs) = waiting.remove(session_id) {
            missed.subagents.insert(session_id.to_owned(), logs);
        } else {
            engine.tell_recovered(conversation_id)?;
        }
    }
    missed.sessions.remove(session_id);
    Ok(())
}

fn recover_missed_subagents(
    engine: &LiliaAgentEngine,
    products: &dyn ProductRepository,
    conversation_id: &ConversationId,
    session_id: &str,
) -> Result<(), HarnessError> {
    let mut missed = engine.missed_at_startup();
    let Some(logs) = missed.subagents.get(session_id) else {
        return Ok(());
    };
    // Reading all sessions is of no use before these can be read.
    for log in logs {
        if let Err(error) = engine.persistence().summary(log)
            && !error.is_log_lost()
        {
            return Err(error);
        }
    }
    let mut scan = scan_with(engine, session_id)?;
    let mut waiting = engine.subagent_manager().waiting_for_logs(&scan);
    if let Some(logs) = waiting.remove(session_id) {
        // One that could be read until now.
        let failed = |(session, _): &(String, HarnessError)| logs.contains(session);
        if let Some(at) = scan.failed.iter().position(failed) {
            missed.subagents.insert(session_id.to_owned(), logs);
            return Err(scan.failed.swap_remove(at).1);
        }
    }
    // What stopped the reading may have stopped the writing at startup too.
    settle(engine, products, conversation_id, session_id, &scan)?;
    engine.tell_recovered(conversation_id)?;
    missed.subagents.remove(session_id);
    Ok(())
}

/// Reads all sessions. Fails if that one could not be read.
fn scan_with(engine: &LiliaAgentEngine, session_id: &str) -> Result<SessionScan, HarnessError> {
    let mut scan = engine.scan_sessions()?;
    let failed = scan.failed.iter().position(|(id, _)| id == session_id);
    failed.map_or(Ok(()), |at| Err(scan.failed.swap_remove(at).1))?;
    Ok(scan)
}

fn settle(
    engine: &LiliaAgentEngine,
    products: &dyn ProductRepository,
    conversation_id: &ConversationId,
    session_id: &str,
    scan: &SessionScan,
) -> Result<(), HarnessError> {
    let mut sessions = scan.sessions.iter();
    let Some(session) = sessions.find(|session| session.session_id == session_id) else {
        // It was deleted.
        return Ok(());
    };
    let mut failure = None;
    recover_session(engine, products, session, |err| failure = Some(err));
    if let Some(failure) = failure {
        return Err(failure);
    }
    let of = Some((conversation_id, session_id));
    engine.subagent_manager().settle_after_restart(scan, of)?;
    let conversation = products.get_conversation(conversation_id)?;
    if conversation.interrupted_at.is_some() {
        let failed = Some(ConversationRunState::Failed);
        engine.run_states().settle(conversation_id, failed);
    }
    Ok(())
}
