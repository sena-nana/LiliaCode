use std::collections::BTreeSet;

use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentMessage, PermissionRequest, SessionTrajectory,
    SessionTrajectoryGroup, TrajectoryMetrics, derive_model_messages, project_session_trajectory,
};
use serde::{Deserialize, Serialize};

/// UI-friendly summary projection over Mutsuki's append-only [`SessionTrajectory`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiliaTrajectoryView {
    pub session_id: String,
    pub total_events: usize,
    pub last_sequence: Option<u64>,
    pub groups: Vec<SessionTrajectoryGroup>,
    #[serde(default)]
    pub pending_approvals: Vec<PermissionRequest>,
    #[serde(default)]
    pub metrics: TrajectoryMetrics,
}

impl LiliaTrajectoryView {
    pub fn empty(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            total_events: 0,
            last_sequence: None,
            groups: Vec::new(),
            pending_approvals: Vec::new(),
            metrics: TrajectoryMetrics::default(),
        }
    }

    pub fn from_events(session_id: &str, events: &[AgentEventEnvelope]) -> Self {
        let trajectory: SessionTrajectory = project_session_trajectory(session_id, events);
        let last_sequence = events.iter().map(|env| env.sequence).max();
        let pending_approvals = pending_approvals_from_events(events);
        Self {
            session_id: trajectory.session_id,
            total_events: events.len(),
            last_sequence,
            groups: trajectory.groups,
            pending_approvals,
            metrics: trajectory.metrics,
        }
    }

    pub fn pending_approval_count(&self) -> usize {
        self.pending_approvals.len()
    }

    pub fn cache_hit_ratio(&self) -> Option<f64> {
        self.metrics.cache_hit_ratio
    }

    pub fn total_tokens(&self) -> u64 {
        self.metrics.usage.total_tokens
    }

    pub fn cache_read_tokens(&self) -> u64 {
        self.metrics.usage.cache_read_tokens
    }

    pub fn cache_creation_tokens(&self) -> u64 {
        self.metrics.usage.cache_creation_tokens
    }

    pub fn total_duration_ms(&self) -> Option<u64> {
        self.metrics.duration_ms
    }

    pub fn reconstruct_model_messages(
        events: &[AgentEventEnvelope],
        turn_id: &str,
        transcript: &[AgentMessage],
    ) -> Vec<AgentMessage> {
        derive_model_messages(events, turn_id, transcript)
    }

    pub fn project_timeline_events(
        &self,
        task_id: &lilia_contracts::TaskId,
        agent_session: &lilia_contracts::AgentSessionRef,
        messages: &[AgentMessage],
    ) -> Vec<lilia_contracts::TimelineProjectionEvent> {
        crate::timeline_projection::project_trajectory_to_timeline_events(
            task_id,
            agent_session,
            messages,
            Some(self),
        )
    }
}

/// Extracts unresolved [`PermissionRequest`]s when the latest turn state is `waiting_approval`.
pub fn pending_approvals_from_events(events: &[AgentEventEnvelope]) -> Vec<PermissionRequest> {
    let latest_turn = events.iter().rev().find_map(|env| match &env.event {
        AgentEvent::TurnState { turn_id, status } => Some((turn_id.as_str(), status.as_str())),
        _ => None,
    });
    let Some((active_turn_id, "waiting_approval")) = latest_turn else {
        return Vec::new();
    };

    let completed_calls: BTreeSet<&str> = events
        .iter()
        .filter_map(|env| match &env.event {
            AgentEvent::ToolCallCompleted {
                turn_id, call_id, ..
            }
            | AgentEvent::ToolResult {
                turn_id, call_id, ..
            } if turn_id == active_turn_id => Some(call_id.as_str()),
            _ => None,
        })
        .collect();

    events
        .iter()
        .filter_map(|env| match &env.event {
            AgentEvent::ApprovalRequest { request }
                if (request.turn_id == active_turn_id
                    || env.meta.turn_id.as_deref() == Some(active_turn_id))
                    && !completed_calls.contains(request.action_id.as_str()) =>
            {
                Some(request.clone())
            }
            _ => None,
        })
        .collect()
}
