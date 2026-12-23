use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use mutsuki_agent_contracts::{PermissionDecisionKind, PermissionRequest};
use serde_json::Value;

use crate::subagent::SubagentApprovalBroker;

const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// A subagent tool call that waits for the user.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingSubagentApproval {
    pub id: u64,
    pub parent_session_id: String,
    pub subagent_id: String,
    pub request: PermissionRequest,
    pub input: Value,
}

struct QueueEntry {
    approval: PendingSubagentApproval,
    decision: Option<PermissionDecisionKind>,
}

/// Hands approval requests from running subagents to an interactive host.
#[derive(Default)]
pub struct SubagentApprovalQueue {
    next_id: AtomicU64,
    entries: Mutex<Vec<QueueEntry>>,
    decided: Condvar,
}

impl SubagentApprovalQueue {
    /// Undecided requests, oldest first.
    pub fn pending(&self) -> Vec<PendingSubagentApproval> {
        self.entries
            .lock()
            .map(|entries| {
                entries
                    .iter()
                    .filter(|entry| entry.decision.is_none())
                    .map(|entry| entry.approval.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns `false` when the request was already decided or its subagent has stopped.
    pub fn decide(&self, id: u64, decision: PermissionDecisionKind) -> bool {
        let Ok(mut entries) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = entries
            .iter_mut()
            .find(|entry| entry.approval.id == id && entry.decision.is_none())
        else {
            return false;
        };
        entry.decision = Some(decision);
        self.decided.notify_all();
        true
    }
}

impl SubagentApprovalBroker for SubagentApprovalQueue {
    fn request_approval(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
        request: &PermissionRequest,
        input: &Value,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Option<PermissionDecisionKind> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let mut entries = self.entries.lock().ok()?;
        entries.push(QueueEntry {
            approval: PendingSubagentApproval {
                id,
                parent_session_id: parent_session_id.to_owned(),
                subagent_id: subagent_id.to_owned(),
                request: request.clone(),
                input: input.clone(),
            },
            decision: None,
        });
        loop {
            let index = entries.iter().position(|entry| entry.approval.id == id)?;
            if entries[index].decision.is_some() || is_cancelled() {
                return entries
                    .remove(index)
                    .decision
                    .or(Some(PermissionDecisionKind::Rejected));
            }
            entries = self
                .decided
                .wait_timeout(entries, CANCEL_POLL_INTERVAL)
                .ok()?
                .0;
        }
    }
}
