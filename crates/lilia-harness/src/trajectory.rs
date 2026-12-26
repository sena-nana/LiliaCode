use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use lilia_contracts::{TimelineAttachedFile, TimelineUsedPrinciple};
use lilia_plugin_project::{PRINCIPLE_SOURCE, used_principle};
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentMessage, AgentRole, AgentUsage, PermissionRequest,
    SessionTrajectory, SessionTrajectoryGroup, TrajectoryMetrics, derive_model_messages,
    project_session_trajectory,
};
use serde::{Deserialize, Serialize};

use crate::compact::ContextBudgetPlan;
use crate::conversation_bridge::is_criteria_only_note;
use crate::editor_context::EditorContext;
use crate::pricing::{
    ResolvedModelLimits, estimate_usage_cost_usd_for_protocol,
    input_tokens_exclude_cache_for_protocol, resolve_model_limits,
};
use crate::sent_message::sent_message;
use crate::session_digest::with_usage_increases;
use crate::timeline_projection::started_input;
use crate::waiting_approval::PendingApproval;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RecalledMemoryRef {
    pub scope: String,
    pub title: String,
}

/// UI-friendly summary projection over Mutsuki's append-only [`SessionTrajectory`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiliaTrajectoryView {
    pub session_id: String,
    pub total_events: usize,
    pub last_sequence: Option<u64>,
    pub groups: Vec<SessionTrajectoryGroup>,
    #[serde(default)]
    pub pending_approvals: Vec<PendingApproval>,
    #[serde(default)]
    pub metrics: TrajectoryMetrics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_utilization: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_usage: Option<AgentUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub settled_turn_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub interrupted_turn_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub recalled_memories_by_turn: BTreeMap<String, Vec<RecalledMemoryRef>>,
    /// The design principles that each turn worked with, in the version of that time. Without a turn
    /// that the agent added on its own and that worked with the same as the one before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub principles_by_turn: BTreeMap<String, Vec<TimelineUsedPrinciple>>,
    /// The events of approvals whose call did not run, waiting ones included.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub approvals_not_run: BTreeSet<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attached_files_by_turn: BTreeMap<String, Vec<TimelineAttachedFile>>,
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
            model_id: None,
            estimated_cost_usd: None,
            context_window: None,
            auto_compact_threshold: None,
            context_utilization: None,
            subagent_usage: None,
            subagent_cost_usd: None,
            settled_turn_ids: BTreeSet::new(),
            interrupted_turn_ids: BTreeSet::new(),
            recalled_memories_by_turn: BTreeMap::new(),
            principles_by_turn: BTreeMap::new(),
            approvals_not_run: BTreeSet::new(),
            attached_files_by_turn: BTreeMap::new(),
        }
    }

    pub(crate) fn has_approvals(&self) -> bool {
        self.groups
            .iter()
            .any(|group| group.source_kind == "approval")
    }

    /// Shows what each approval was about; `lines` has it by the sequence of the event.
    pub(crate) fn name_approvals(&mut self, lines: &BTreeMap<u64, String>) {
        for group in &mut self.groups {
            if group.source_kind != "approval" {
                continue;
            }
            for item in &mut group.items {
                if let Some(line) = item.sequence.and_then(|sequence| lines.get(&sequence)) {
                    item.summary.clone_from(line);
                }
            }
        }
    }

    pub fn from_events(session_id: &str, events: &[AgentEventEnvelope]) -> Self {
        // The projection adds up what the events report.
        let shown = with_usage_increases(without_choices_never_applied(events));
        let trajectory: SessionTrajectory = project_session_trajectory(session_id, &shown);
        let last_sequence = events.iter().map(|env| env.sequence).max();
        let pending_approvals = pending_approvals_from_events(events)
            .into_iter()
            .map(PendingApproval::from)
            .collect();
        let (settled_turn_ids, interrupted_turn_ids) = turn_settlement_from_events(events);
        let recalled_memories_by_turn = recalled_memories_from_events(events);
        let approvals_not_run = (1..)
            .zip(events)
            .filter_map(|(next, envelope)| match &envelope.event {
                AgentEvent::ApprovalRequest { request } => {
                    started_input(&events[next..], &request.turn_id, &request.action_id)
                        .is_none()
                        .then_some(envelope.sequence)
                }
                _ => None,
            })
            .collect();
        Self {
            session_id: trajectory.session_id,
            total_events: events.len(),
            last_sequence,
            groups: trajectory.groups,
            pending_approvals,
            metrics: trajectory.metrics,
            model_id: None,
            estimated_cost_usd: None,
            context_window: None,
            auto_compact_threshold: None,
            context_utilization: None,
            subagent_usage: None,
            subagent_cost_usd: None,
            settled_turn_ids,
            interrupted_turn_ids,
            recalled_memories_by_turn,
            principles_by_turn: principles_from_events(events),
            approvals_not_run,
            attached_files_by_turn: attached_files_from_events(events),
        }
    }

    pub fn from_events_with_telemetry(
        session_id: &str,
        events: &[AgentEventEnvelope],
        model_id: Option<&str>,
        context_window_override: Option<u64>,
        subagent_usage: Option<AgentUsage>,
        subagent_cost_usd: Option<f64>,
    ) -> Self {
        Self::from_events_with_protocol_telemetry(
            session_id,
            events,
            model_id,
            None,
            context_window_override,
            subagent_usage,
            subagent_cost_usd,
        )
    }

    pub fn from_events_with_protocol_telemetry(
        session_id: &str,
        events: &[AgentEventEnvelope],
        model_id: Option<&str>,
        protocol_family: Option<&str>,
        context_window_override: Option<u64>,
        subagent_usage: Option<AgentUsage>,
        subagent_cost_usd: Option<f64>,
    ) -> Self {
        let clean_model = model_id
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let limits = resolve_model_limits(clean_model, context_window_override, None, None);
        Self::from_events_with_context_telemetry(
            session_id,
            events,
            clean_model,
            protocol_family,
            limits,
            None,
            None,
            subagent_usage,
            subagent_cost_usd,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_events_with_context_telemetry(
        session_id: &str,
        events: &[AgentEventEnvelope],
        model_id: Option<&str>,
        protocol_family: Option<&str>,
        limits: ResolvedModelLimits,
        last_step_input_tokens: Option<u64>,
        transcript_estimated_tokens: Option<u64>,
        subagent_usage: Option<AgentUsage>,
        subagent_cost_usd: Option<f64>,
    ) -> Self {
        let mut view = Self::from_events(session_id, events);
        let clean_model = model_id
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToOwned::to_owned);
        let cw = limits.context_window;
        let budget_plan = ContextBudgetPlan::for_limits(cw, limits.max_output_tokens);
        view.model_id = clean_model.clone();
        view.context_window = Some(cw);
        view.auto_compact_threshold = Some(budget_plan.auto_compact_threshold);

        let latest_turn_context_tokens = if let Some(anchor_tokens) =
            last_step_input_tokens.filter(|&t| t > 0)
        {
            anchor_tokens
        } else {
            events
                .iter()
                .rev()
                .find_map(|env| match &env.event {
                    // A summary for compaction belongs to no turn.
                    AgentEvent::Usage { turn_id, usage } if !turn_id.is_empty() => {
                        let raw_input = if input_tokens_exclude_cache_for_protocol(
                            protocol_family,
                            clean_model.as_deref(),
                            usage,
                        ) {
                            usage
                                .input_tokens
                                .saturating_add(usage.cache_read_tokens)
                                .saturating_add(usage.cache_creation_tokens)
                        } else {
                            usage.input_tokens
                        };
                        let completed_steps = events
                            .iter()
                            .filter(|step_env| {
                                matches!(
                                    &step_env.event,
                                    AgentEvent::StepState {
                                        turn_id: step_turn,
                                        status,
                                        ..
                                    } if step_turn == turn_id && status == "model_completed"
                                )
                            })
                            .count();
                        if completed_steps > 1 {
                            Some(
                                transcript_estimated_tokens
                                    .filter(|&est| est > 0)
                                    .map_or_else(
                                        || (raw_input / completed_steps as u64).max(1),
                                        |est| est.min(raw_input),
                                    ),
                            )
                        } else {
                            Some(raw_input)
                        }
                    }
                    _ => None,
                })
                .unwrap_or(0)
        };
        if cw > 0 {
            view.context_utilization =
                Some((latest_turn_context_tokens as f64 / cw as f64).clamp(0.0, 2.0));
        }

        if let Some(ref model) = clean_model {
            view.estimated_cost_usd = Some(estimate_usage_cost_usd_for_protocol(
                protocol_family,
                Some(model.as_str()),
                &view.metrics.usage,
            ));
        }
        view.subagent_usage = subagent_usage;
        view.subagent_cost_usd = subagent_cost_usd;
        view
    }

    pub fn total_cost_usd(&self) -> Option<f64> {
        match (self.estimated_cost_usd, self.subagent_cost_usd) {
            (Some(a), Some(b)) => Some(a + b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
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
        conversation_id: &lilia_contracts::ConversationId,
        agent_session: &lilia_contracts::AgentSessionRef,
        messages: &[AgentMessage],
    ) -> Vec<lilia_contracts::TimelineProjectionEvent> {
        crate::timeline_projection::project_trajectory_to_timeline_events(
            conversation_id,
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

    // A turn may repeat a call id, so only a completion that follows the request answers it.
    let mut completed_later = BTreeSet::new();
    let mut pending = Vec::new();
    for env in events.iter().rev() {
        match &env.event {
            AgentEvent::ToolCallCompleted {
                turn_id, call_id, ..
            }
            | AgentEvent::ToolResult {
                turn_id, call_id, ..
            } if turn_id == active_turn_id => {
                completed_later.insert(call_id.as_str());
            }
            AgentEvent::ApprovalRequest { request }
                if (request.turn_id == active_turn_id
                    || env.meta.turn_id.as_deref() == Some(active_turn_id))
                    && !completed_later.contains(request.action_id.as_str())
                    && !pending.contains(request) =>
            {
                pending.push(request.clone());
            }
            _ => {}
        }
    }
    pending.reverse();
    pending
}

/// The events without the notes that only the criteria of a task call were approved, where the
/// call neither ran nor still waits. A fork copies such notes.
pub(crate) fn without_choices_never_applied(
    events: &[AgentEventEnvelope],
) -> Cow<'_, [AgentEventEnvelope]> {
    let is_note = |envelope: &AgentEventEnvelope| {
        matches!(&envelope.event, AgentEvent::ContextInjected { provenance, .. }
            if is_criteria_only_note(provenance))
    };
    if !events.iter().any(is_note) {
        return Cow::Borrowed(events);
    }
    let pending = pending_approvals_from_events(events);
    let counts = |(next, envelope): &(usize, &AgentEventEnvelope)| match &envelope.event {
        AgentEvent::ContextInjected {
            turn_id,
            provenance,
            ..
        } if is_note(envelope) => {
            let call_id = &provenance.source_id;
            let is_waiting = pending
                .iter()
                .any(|request| request.turn_id == *turn_id && request.action_id == *call_id);
            is_waiting || started_input(&events[*next..], turn_id, call_id).is_some()
        }
        _ => true,
    };
    let kept = (1..).zip(events).filter(counts);
    Cow::Owned(kept.map(|(_, envelope)| envelope.clone()).collect())
}

fn turn_settlement_from_events(
    events: &[AgentEventEnvelope],
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut latest_states: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    let mut settled = BTreeSet::new();
    let mut interrupted = BTreeSet::new();
    for env in events {
        match &env.event {
            AgentEvent::TurnState { turn_id, status } => {
                latest_states.insert(turn_id.as_str(), status.as_str());
            }
            AgentEvent::FinalResponse { turn_id, .. } => {
                latest_states.insert(turn_id.as_str(), "completed");
            }
            AgentEvent::Cancelled { turn_id } => {
                latest_states.insert(turn_id.as_str(), "cancelled");
            }
            AgentEvent::Failed {
                turn_id: Some(turn_id),
                ..
            } => {
                latest_states.insert(turn_id.as_str(), "failed");
            }
            _ => {}
        }
    }
    for (turn_id, status) in latest_states {
        if matches!(status, "completed" | "failed" | "cancelled" | "interrupted") {
            settled.insert(turn_id.to_owned());
        }
        if matches!(status, "failed" | "cancelled" | "interrupted") {
            interrupted.insert(turn_id.to_owned());
        }
    }
    (settled, interrupted)
}

/// Serializes session events into JSON Lines (JSONL) suitable for external audit/replay.
pub fn export_trajectory_jsonl(events: &[AgentEventEnvelope]) -> String {
    let mut out = String::new();
    for env in events {
        if let Ok(line) = serde_json::to_string(env) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn attached_files_from_events(
    events: &[AgentEventEnvelope],
) -> BTreeMap<String, Vec<TimelineAttachedFile>> {
    events
        .iter()
        .filter_map(|env| match &env.event {
            AgentEvent::UserMessage {
                turn_id, metadata, ..
            } => Some((
                turn_id.clone(),
                EditorContext::from_metadata(metadata.as_ref())?.files,
            )),
            _ => None,
        })
        .collect()
}

fn principles_from_events(
    events: &[AgentEventEnvelope],
) -> BTreeMap<String, Vec<TimelineUsedPrinciple>> {
    let mut turns: Vec<(&str, bool, Vec<TimelineUsedPrinciple>)> = Vec::new();
    // A turn that went on after an approval has them again.
    let mut known = HashSet::new();
    for envelope in events {
        if let AgentEvent::UserMessage { turn_id, .. } = &envelope.event
            && let Some((sent, _)) = sent_message(envelope)
        {
            match turns.iter_mut().rev().find(|(turn, ..)| turn == turn_id) {
                Some((_, goes_on, _)) => *goes_on = sent.goes_on(),
                None => turns.push((turn_id, sent.goes_on(), Vec::new())),
            }
        } else if let AgentEvent::ContextInjected {
            turn_id,
            text,
            provenance,
            ..
        } = &envelope.event
            && provenance.source_kind == PRINCIPLE_SOURCE
            && known.insert((turn_id, &provenance.source_id))
            && let Some(used) = used_principle(&provenance.source_id, text)
        {
            let used = TimelineUsedPrinciple {
                title: used.title,
                version: used.version,
            };
            match turns.iter_mut().rev().find(|(turn, ..)| turn == turn_id) {
                Some((.., all)) => all.push(used),
                None => turns.push((turn_id, false, vec![used])),
            }
        }
    }
    let mut by_turn = BTreeMap::new();
    let mut before = Vec::new();
    for (turn, goes_on, used) in turns {
        // The user sent nothing in between, so this would be the same line again.
        if !used.is_empty() && !(goes_on && used == before) {
            by_turn.insert(turn.to_owned(), used.clone());
        }
        before = used;
    }
    by_turn
}

fn recalled_memories_from_events(
    events: &[AgentEventEnvelope],
) -> BTreeMap<String, Vec<RecalledMemoryRef>> {
    let mut by_turn: BTreeMap<String, Vec<RecalledMemoryRef>> = BTreeMap::new();
    for env in events {
        let AgentEvent::ContextInjected {
            turn_id,
            text,
            provenance,
            ..
        } = &env.event
        else {
            continue;
        };
        if provenance.provider_id != "lilia.context.memory" && provenance.source_kind != "memory" {
            continue;
        }
        let target_turn = if !turn_id.trim().is_empty() {
            turn_id.trim().to_owned()
        } else if let Some(tid) = env.meta.turn_id.as_deref().filter(|s| !s.trim().is_empty()) {
            tid.trim().to_owned()
        } else {
            continue;
        };
        let entry = by_turn.entry(target_turn).or_default();
        for line in text.lines() {
            let trimmed = line.trim();
            let Some(rest) = trimmed.strip_prefix("- [") else {
                continue;
            };
            let Some((scope, tail)) = rest.split_once("] ") else {
                continue;
            };
            let Some((title, _content)) = tail.split_once(':') else {
                continue;
            };
            let scope = scope.trim().to_owned();
            let title = title.trim().to_owned();
            if scope.is_empty() || title.is_empty() {
                continue;
            }
            let item = RecalledMemoryRef { scope, title };
            if !entry.contains(&item) {
                entry.push(item);
            }
        }
        if entry.is_empty() {
            by_turn.remove(&if !turn_id.trim().is_empty() {
                turn_id.trim().to_owned()
            } else {
                env.meta.turn_id.clone().unwrap_or_default()
            });
        }
    }
    by_turn
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionReplayStep {
    pub sequence: u64,
    pub turn_id: Option<String>,
    pub kind: String,
    pub messages_so_far: Vec<AgentMessage>,
}

/// Reconstructs deterministic message-level replay snapshots step by step from session events.
pub fn replay_session_steps(events: &[AgentEventEnvelope]) -> Vec<SessionReplayStep> {
    let mut steps = Vec::with_capacity(events.len());
    let mut accumulated: Vec<AgentMessage> = Vec::new();
    for idx in 0..events.len() {
        let prefix = &events[..=idx];
        let env = &events[idx];
        match &env.event {
            AgentEvent::UserMessage {
                content, metadata, ..
            } => {
                accumulated.push(AgentMessage {
                    role: AgentRole::User,
                    content: content.clone(),
                    name: None,
                    metadata: metadata.clone(),
                    parts: Vec::new(),
                });
            }
            AgentEvent::FinalResponse { summary, .. } if !summary.trim().is_empty() => {
                accumulated.push(AgentMessage::assistant(summary.clone()));
            }
            _ => {}
        }
        let kind = serde_json::to_value(&env.event)
            .ok()
            .and_then(|v| {
                v.get("type")
                    .and_then(|t| t.as_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| "event".to_owned());
        let messages_so_far = match env.meta.turn_id.as_deref() {
            Some(tid) => derive_model_messages(prefix, tid, &accumulated),
            None => accumulated.clone(),
        };
        steps.push(SessionReplayStep {
            sequence: env.sequence,
            turn_id: env.meta.turn_id.clone(),
            kind,
            messages_so_far,
        });
    }
    steps
}
