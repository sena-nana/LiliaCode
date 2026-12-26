use lilia_contracts::ConversationId;
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentMessage, AgentRole, AgentSession,
    ContextInjectionPlacement, ContextProvenance,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const COMPACTION_PROVIDER_ID: &str = "lilia.compaction";
pub const COMPACTION_MESSAGE_NAME: &str = "lilia.compaction.summary";
pub const DEFAULT_MODEL_COMPACTION_INPUT_CHARS: usize = 48_000;
const MICRO_COMPACT_MARKER: &str = "[tool output micro-compacted";

/// Dynamic context budget plan derived from a model's context window and max output capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudgetPlan {
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub output_reserve: u64,
    pub effective_input_budget: u64,
    pub safety_buffer: u64,
    pub auto_compact_threshold: u64,
    pub intra_turn_guard_threshold: u64,
    pub target_post_compact_tokens: u64,
    pub tail_token_budget: u64,
}

impl ContextBudgetPlan {
    pub fn for_limits(context_window: u64, max_output_tokens: u64) -> Self {
        let cw = context_window.max(2_048);
        let max_reserve = (cw / 4).clamp(512, 32_768);
        let min_reserve = 4_096u64.min(max_reserve);
        let output_reserve = max_output_tokens.clamp(min_reserve, max_reserve);
        let effective_input_budget = cw.saturating_sub(output_reserve).max(1_024);

        let min_buffer = (effective_input_budget / 4).clamp(256, 2_048);
        let raw_buffer = ((effective_input_budget as f64) * 0.12).round() as u64;
        let safety_buffer = raw_buffer.clamp(min_buffer, 24_576);

        let ratio_cap = ((effective_input_budget as f64) * 0.85).round() as u64;
        let auto_compact_threshold = effective_input_budget
            .saturating_sub(safety_buffer)
            .min(ratio_cap)
            .max(512);
        let intra_turn_guard_threshold = effective_input_budget
            .saturating_sub(safety_buffer / 2)
            .max(auto_compact_threshold);
        let target_post_compact_tokens = ((effective_input_budget as f64) * 0.40).round() as u64;
        let tail_token_budget = ((effective_input_budget as f64) * 0.28).round() as u64;

        Self {
            context_window: cw,
            max_output_tokens,
            output_reserve,
            effective_input_budget,
            safety_buffer,
            auto_compact_threshold,
            intra_turn_guard_threshold,
            target_post_compact_tokens,
            tail_token_budget,
        }
    }

    pub fn model_compaction_input_chars(&self) -> usize {
        (usize::try_from(self.effective_input_budget).unwrap_or(usize::MAX))
            .saturating_mul(2)
            .clamp(24_000, 120_000)
    }

    pub fn max_summary_chars(&self) -> usize {
        (usize::try_from(self.effective_input_budget).unwrap_or(usize::MAX) / 16)
            .clamp(4_000, 12_000)
    }

    pub fn summary_max_output_tokens(&self) -> u64 {
        ((self.max_summary_chars() as u64) / 2)
            .clamp(1_024, 4_096)
            .min(self.output_reserve)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicroCompactionOutcome {
    pub compacted_tool_messages: usize,
    pub saved_estimated_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCompactionOptions {
    /// Number of most recent user turns (including their assistant & tool messages) kept verbatim.
    pub keep_recent_turns: usize,
    /// Maximum character budget for the compacted summary text.
    pub max_summary_chars: usize,
    /// When `true` and a model provider is registered, request a semantic summary via the model
    /// before falling back to structured deterministic compaction.
    pub use_model_summary: bool,
}

impl Default for ContextCompactionOptions {
    fn default() -> Self {
        Self {
            keep_recent_turns: 2,
            max_summary_chars: 4_000,
            use_model_summary: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCompactionReport {
    #[serde(rename = "task_id")]
    pub conversation_id: ConversationId,
    pub source_session_id: String,
    pub compacted_session_id: String,
    pub compacted: bool,
    pub summarized_turns: usize,
    pub preserved_turns: usize,
    pub original_message_count: usize,
    pub compacted_message_count: usize,
    pub original_estimated_tokens: u64,
    pub compacted_estimated_tokens: u64,
    pub summary: String,
}

#[derive(Clone, Debug)]
pub(crate) struct CompactionSplit {
    pub earlier_messages: Vec<AgentMessage>,
    pub recent_messages: Vec<AgentMessage>,
    pub recent_events: Vec<AgentEventEnvelope>,
    pub summarized_turns: usize,
    pub preserved_turns: usize,
}

/// Partitions a session's messages and durable events into an earlier segment to summarize and a
/// recent tail. When `force_intra_turn` is `true` and `total_turns <= keep_recent_turns`, falls
/// back to summarizing earlier tool-call/result rounds inside the turn instead of returning `None`.
#[cfg(test)]
pub(crate) fn partition_session_for_compaction_with_force(
    session: &AgentSession,
    keep_recent_turns: usize,
    force_intra_turn: bool,
) -> Option<CompactionSplit> {
    partition_session_for_compaction_with_budget(
        session,
        keep_recent_turns,
        None,
        force_intra_turn,
    )
}

/// Token-budget-aware session partitioner. When `tail_token_budget` is `Some(budget)`, shrinks the
/// retained recent turn count so the preserved tail stays within `budget` (falling back to
/// intra-turn compaction if `force_intra_turn` is true and even the latest turn exceeds `budget`).
pub(crate) fn partition_session_for_compaction_with_budget(
    session: &AgentSession,
    keep_recent_turns: usize,
    tail_token_budget: Option<u64>,
    force_intra_turn: bool,
) -> Option<CompactionSplit> {
    let user_msg_indices: Vec<usize> = session
        .messages
        .iter()
        .enumerate()
        .filter_map(|(idx, msg)| (msg.role == AgentRole::User).then_some(idx))
        .collect();
    let total_turns = user_msg_indices.len();
    if total_turns == 0 {
        return None;
    }

    let mut effective_keep_turns = keep_recent_turns;
    let mut force_latest_turn_split = false;
    if let Some(budget) = tail_token_budget.filter(|&b| b > 0)
        && keep_recent_turns > 0
    {
        let mut fitted_turns = 0usize;
        let mut tail_tokens = 0u64;
        let max_turns_to_check = keep_recent_turns.min(total_turns);
        for offset in 1..=max_turns_to_check {
            let turn_idx = total_turns - offset;
            let start = user_msg_indices[turn_idx];
            let end = user_msg_indices
                .get(turn_idx + 1)
                .copied()
                .unwrap_or(session.messages.len());
            let turn_tokens = estimate_messages_tokens(&session.messages[start..end]);
            if fitted_turns == 0 {
                if turn_tokens > budget && force_intra_turn {
                    force_latest_turn_split = true;
                    break;
                }
                tail_tokens = turn_tokens;
                fitted_turns = 1;
            } else if tail_tokens.saturating_add(turn_tokens) <= budget {
                tail_tokens = tail_tokens.saturating_add(turn_tokens);
                fitted_turns += 1;
            } else {
                break;
            }
        }
        if !force_latest_turn_split && fitted_turns > 0 {
            effective_keep_turns = effective_keep_turns.min(fitted_turns);
        }
    }

    if force_latest_turn_split || total_turns <= effective_keep_turns {
        if !force_intra_turn && !force_latest_turn_split {
            return None;
        }
        if !force_latest_turn_split && total_turns > 1 {
            return partition_session_for_compaction_with_budget(
                session,
                1,
                tail_token_budget,
                false,
            );
        }
        // Single-turn (or oversized latest-turn) overflow compaction: preserve the user prompt +
        // most recent assistant/tool round(s), summarizing earlier turns & earlier tool rounds.
        let last_user_idx = user_msg_indices[total_turns - 1];
        let asst_indices: Vec<usize> = session
            .messages
            .iter()
            .enumerate()
            .skip(last_user_idx + 1)
            .filter_map(|(idx, msg)| (msg.role == AgentRole::Assistant).then_some(idx))
            .collect();
        let (earlier_messages, recent_messages) = if asst_indices.len() >= 2 {
            let split_msg_idx = if asst_indices.len() >= 3 {
                asst_indices[asst_indices.len() - 2]
            } else {
                asst_indices[asst_indices.len() - 1]
            };
            let earlier = session.messages[..split_msg_idx].to_vec();
            let mut recent = Vec::with_capacity(session.messages.len() - split_msg_idx + 1);
            recent.push(session.messages[last_user_idx].clone());
            recent.extend(session.messages[split_msg_idx..].iter().cloned());
            (earlier, recent)
        } else if asst_indices.len() == 1 {
            let asst_idx = asst_indices[0];
            let tool_indices: Vec<usize> = session
                .messages
                .iter()
                .enumerate()
                .skip(asst_idx + 1)
                .filter_map(|(idx, msg)| (msg.role == AgentRole::Tool).then_some(idx))
                .collect();
            if tool_indices.len() >= 2 {
                let split_msg_idx = if tool_indices.len() >= 4 {
                    tool_indices[tool_indices.len() - 2]
                } else {
                    tool_indices[tool_indices.len() - 1]
                };
                let kept_tool_ids: std::collections::BTreeSet<String> = session.messages
                    [split_msg_idx..]
                    .iter()
                    .filter_map(|msg| {
                        msg.metadata
                            .as_ref()
                            .and_then(|meta| {
                                meta.get("call_id").or_else(|| meta.get("tool_call_id"))
                            })
                            .and_then(serde_json::Value::as_str)
                            .map(ToOwned::to_owned)
                    })
                    .collect();
                let mut kept_asst = session.messages[asst_idx].clone();
                if !kept_tool_ids.is_empty()
                    && let Some(meta) = kept_asst.metadata.as_mut()
                    && let Some(calls) = meta
                        .get_mut("tool_calls")
                        .and_then(serde_json::Value::as_array_mut)
                {
                    calls.retain(|call| {
                        call.get("call_id")
                            .or_else(|| call.get("id"))
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|cid| kept_tool_ids.contains(cid))
                    });
                }
                let earlier = session.messages[..split_msg_idx].to_vec();
                let mut recent = Vec::with_capacity(session.messages.len() - split_msg_idx + 2);
                recent.push(session.messages[last_user_idx].clone());
                recent.push(kept_asst);
                recent.extend(session.messages[split_msg_idx..].iter().cloned());
                (earlier, recent)
            } else if tool_indices.len() == 1 {
                let tool_idx = tool_indices[0];
                let tool_chars = session.messages[tool_idx].content.chars().count();
                let can_shrink_single_tool = tool_chars > 2_000
                    || (tail_token_budget.is_some_and(|b| {
                        estimate_messages_tokens(&session.messages[last_user_idx..]) > b
                    }) && tool_chars > 600);
                if !can_shrink_single_tool && total_turns <= 1 {
                    return None;
                }
                let earlier = session.messages[..=tool_idx].to_vec();
                let mut condensed_tool = session.messages[tool_idx].clone();
                if can_shrink_single_tool {
                    condensed_tool.content = compact_tool_excerpt(
                        condensed_tool.name.as_deref(),
                        &condensed_tool.content,
                        400,
                        400,
                        "compacted into session summary",
                    );
                }
                let mut recent = Vec::with_capacity(session.messages.len() - tool_idx + 2);
                recent.push(session.messages[last_user_idx].clone());
                recent.push(session.messages[asst_idx].clone());
                recent.push(condensed_tool);
                recent.extend(session.messages[tool_idx + 1..].iter().cloned());
                (earlier, recent)
            } else if total_turns > 1 {
                let earlier = session.messages[..last_user_idx].to_vec();
                let recent = session.messages[last_user_idx..].to_vec();
                (earlier, recent)
            } else {
                return None;
            }
        } else if total_turns > 1 {
            let earlier = session.messages[..last_user_idx].to_vec();
            let recent = session.messages[last_user_idx..].to_vec();
            (earlier, recent)
        } else {
            return None;
        };

        let mut kept_call_ids: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for msg in &recent_messages {
            let Some(meta) = msg.metadata.as_ref() else {
                continue;
            };
            if let Some(cid) = meta
                .get("call_id")
                .or_else(|| meta.get("tool_call_id"))
                .and_then(serde_json::Value::as_str)
            {
                kept_call_ids.insert(cid.to_owned());
            }
            if let Some(calls) = meta.get("tool_calls").and_then(serde_json::Value::as_array) {
                for call in calls {
                    if let Some(cid) = call
                        .get("call_id")
                        .or_else(|| call.get("id"))
                        .and_then(serde_json::Value::as_str)
                    {
                        kept_call_ids.insert(cid.to_owned());
                    }
                }
            }
        }
        let last_user_turn_id = session
            .events
            .iter()
            .rev()
            .find_map(|env| match &env.event {
                AgentEvent::UserMessage { turn_id, .. } => Some(turn_id.as_str()),
                _ => None,
            });
        let recent_events = session
            .events
            .iter()
            .filter(|env| {
                let matches_kept_turn =
                    |turn_id: &str| last_user_turn_id.is_some_and(|tid| tid == turn_id);
                match &env.event {
                    AgentEvent::UserMessage { turn_id, .. }
                    | AgentEvent::FinalResponse { turn_id, .. }
                    | AgentEvent::TurnState { turn_id, .. }
                    | AgentEvent::Usage { turn_id, .. }
                    | AgentEvent::ModelDelta { turn_id, .. }
                    | AgentEvent::Cancelled { turn_id } => matches_kept_turn(turn_id),
                    AgentEvent::Failed {
                        turn_id: Some(turn_id),
                        ..
                    } => matches_kept_turn(turn_id),
                    AgentEvent::ToolCall { call_id, .. }
                    | AgentEvent::ToolCallStarted { call_id, .. }
                    | AgentEvent::ToolCallCompleted { call_id, .. }
                    | AgentEvent::ToolResult { call_id, .. } => {
                        kept_call_ids.contains(call_id.as_str())
                    }
                    _ => false,
                }
            })
            .cloned()
            .collect();

        return Some(CompactionSplit {
            earlier_messages,
            recent_messages,
            recent_events,
            summarized_turns: total_turns,
            preserved_turns: 1,
        });
    }

    let summarized_turns = total_turns - effective_keep_turns;
    let split_msg_idx = if effective_keep_turns == 0 {
        session.messages.len()
    } else {
        user_msg_indices[summarized_turns]
    };

    let earlier_messages = session.messages[..split_msg_idx].to_vec();
    let recent_messages = session.messages[split_msg_idx..].to_vec();

    // Find the event sequence boundary corresponding to the first kept user turn.
    let recent_events = if effective_keep_turns == 0 {
        Vec::new()
    } else {
        let user_turn_ids: Vec<&str> = session
            .events
            .iter()
            .filter_map(|env| match &env.event {
                AgentEvent::UserMessage { turn_id, .. } => Some(turn_id.as_str()),
                _ => None,
            })
            .collect();
        if let Some(first_kept_turn_id) = user_turn_ids.get(summarized_turns).copied() {
            let start_pos = session
                .events
                .iter()
                .position(|env| {
                    env.meta.turn_id.as_deref() == Some(first_kept_turn_id)
                        || match &env.event {
                            AgentEvent::UserMessage { turn_id, .. }
                            | AgentEvent::TurnState { turn_id, .. } => {
                                turn_id.as_str() == first_kept_turn_id
                            }
                            _ => false,
                        }
                })
                .unwrap_or(session.events.len());
            session.events[start_pos..].to_vec()
        } else {
            Vec::new()
        }
    };

    Some(CompactionSplit {
        earlier_messages,
        recent_messages,
        recent_events,
        summarized_turns,
        preserved_turns: effective_keep_turns,
    })
}

/// Produces a deterministic structured summary of earlier conversation turns within `max_chars`.
pub fn build_deterministic_summary(messages: &[AgentMessage], max_chars: usize) -> String {
    let mut lines = Vec::new();
    let mut turn_num = 0usize;
    let mut tool_names: Vec<String> = Vec::new();

    for msg in messages {
        let trimmed = msg.content.trim();
        let parts_desc = summarize_message_parts(&msg.parts);
        if trimmed.is_empty() && parts_desc.is_none() && msg.role != AgentRole::Tool {
            continue;
        }
        let body = match (trimmed.is_empty(), parts_desc.as_deref()) {
            (false, Some(p)) => format!("{trimmed} [{p}]"),
            (false, None) => trimmed.to_owned(),
            (true, Some(p)) => format!("[{p}]"),
            (true, None) => String::new(),
        };
        match msg.role {
            AgentRole::System => {
                if msg.name.as_deref() == Some(COMPACTION_MESSAGE_NAME) {
                    lines.push(format!("Prior Summary: {}", condense_line(&body, 800)));
                }
            }
            AgentRole::User => {
                turn_num += 1;
                lines.push(format!(
                    "- Turn {turn_num} User: {}",
                    condense_line(&body, 220)
                ));
            }
            AgentRole::Assistant => {
                lines.push(format!("  Assistant: {}", condense_line(&body, 180)));
            }
            AgentRole::Tool => {
                if let Some(name) = msg.name.as_deref()
                    && !tool_names.iter().any(|existing| existing == name)
                {
                    tool_names.push(name.to_owned());
                }
                let lower = body.to_ascii_lowercase();
                if lower.contains("error") || lower.contains("failed") || lower.contains("denied") {
                    let tool_label = msg.name.as_deref().unwrap_or("tool");
                    lines.push(format!(
                        "  Tool({tool_label}) issue: {}",
                        condense_line(&body, 140)
                    ));
                }
            }
        }
    }

    if !tool_names.is_empty() {
        lines.push(format!(
            "Tools used in earlier turns: {}",
            tool_names.join(", ")
        ));
    }

    let joined = if lines.is_empty() {
        "Earlier conversation context compacted.".to_owned()
    } else {
        lines.join("\n")
    };
    truncate_chars(&joined, max_chars.max(128))
}

/// Builds the prompt sent to an optional semantic summarization model call with a bounded
/// input window so oversized sessions cannot overflow the summarization request.
pub fn build_model_compaction_prompt(messages: &[AgentMessage], max_chars: usize) -> String {
    build_model_compaction_prompt_bounded(messages, max_chars, DEFAULT_MODEL_COMPACTION_INPUT_CHARS)
}

/// Builds a bounded semantic summarization prompt capped at `max_input_chars`, preserving
/// prior compaction summaries plus the earliest and latest turns if truncation is required.
pub fn build_model_compaction_prompt_bounded(
    messages: &[AgentMessage],
    max_summary_chars: usize,
    max_input_chars: usize,
) -> String {
    let header = format!(
        "{}\n\n",
        lilia_contracts::harness_compaction_request_instruction().trim()
    );
    let footer = format!("\nKeep the summary under {max_summary_chars} characters.");
    let body_budget = max_input_chars
        .saturating_sub(header.len() + footer.len() + 64)
        .max(512);

    let mut rendered_lines = Vec::with_capacity(messages.len());
    for msg in messages {
        let role = match msg.role {
            AgentRole::System => "System",
            AgentRole::User => "User",
            AgentRole::Assistant => "Assistant",
            AgentRole::Tool => "Tool",
        };
        let snippet = condense_line(msg.content.trim(), 600);
        let parts_desc = summarize_message_parts(&msg.parts);
        if !snippet.is_empty() || parts_desc.is_some() {
            let mut line = String::from(role);
            if let Some(name) = msg.name.as_deref() {
                line.push('(');
                line.push_str(name);
                line.push(')');
            }
            line.push_str(": ");
            line.push_str(&snippet);
            if let Some(p) = parts_desc {
                if !snippet.is_empty() {
                    line.push(' ');
                }
                line.push('[');
                line.push_str(&p);
                line.push(']');
            }
            rendered_lines.push(line);
        }
    }

    let total_chars: usize = rendered_lines.iter().map(|l| l.chars().count() + 1).sum();
    let mut selected_body = String::new();
    if total_chars <= body_budget {
        for line in rendered_lines {
            selected_body.push_str(&line);
            selected_body.push('\n');
        }
    } else if !rendered_lines.is_empty() {
        // Keep earliest lines (including prior summary / initial goal) and latest turns.
        let half_budget = body_budget / 2;
        let mut head = Vec::new();
        let mut head_chars = 0usize;
        for line in &rendered_lines {
            let cost = line.chars().count() + 1;
            if head_chars + cost > half_budget && !head.is_empty() {
                break;
            }
            head.push(line.clone());
            head_chars += cost;
        }
        let mut tail = Vec::new();
        let mut tail_chars = 0usize;
        for line in rendered_lines.iter().skip(head.len()).rev() {
            let cost = line.chars().count() + 1;
            if tail_chars + cost > body_budget.saturating_sub(head_chars + 48) {
                break;
            }
            tail.push(line.clone());
            tail_chars += cost;
        }
        tail.reverse();
        let omitted = rendered_lines.len().saturating_sub(head.len() + tail.len());
        for line in head {
            selected_body.push_str(&line);
            selected_body.push('\n');
        }
        if omitted > 0 {
            selected_body.push_str(&format!(
                "[... {omitted} intermediate messages truncated to fit compaction input budget ...]\n"
            ));
        }
        for line in tail {
            selected_body.push_str(&line);
            selected_body.push('\n');
        }
    }

    format!("{header}{selected_body}{footer}")
}

pub(crate) fn build_compaction_summary_message(
    source_session_id: &str,
    summarized_turns: usize,
    preserved_turns: usize,
    original_message_count: usize,
    message_ids: &[String],
    summary: &str,
) -> AgentMessage {
    AgentMessage {
        role: AgentRole::System,
        content: format!(
            "[Compacted context from session `{source_session_id}` ({summarized_turns} earlier turns summarized, {preserved_turns} recent turns preserved)]\n\n{summary}"
        ),
        name: Some(COMPACTION_MESSAGE_NAME.to_owned()),
        metadata: Some(json!({
            "context_compaction": {
                "source_session_id": source_session_id,
                "summarized_turns": summarized_turns,
                "preserved_turns": preserved_turns,
                "original_message_count": original_message_count,
                "message_ids": message_ids,
            }
        })),
        parts: Vec::new(),
    }
}

/// The names of the messages that were summarized.
pub(crate) fn summarized_messages(session: &AgentSession) -> impl Iterator<Item = &str> {
    let summaries = session
        .messages
        .iter()
        .filter(|message| message.name.as_deref() == Some(COMPACTION_MESSAGE_NAME))
        .filter_map(|message| message.metadata.as_ref());
    summaries
        .filter_map(|metadata| metadata["context_compaction"]["message_ids"].as_array())
        .flatten()
        .filter_map(|id| id.as_str())
}

/// The sessions whose earlier turns were summarized in a log.
pub(crate) fn compacted_from(events: &[AgentEventEnvelope]) -> impl Iterator<Item = &str> {
    events.iter().filter_map(|envelope| match &envelope.event {
        AgentEvent::ContextInjected { provenance, .. }
            if provenance.provider_id == COMPACTION_PROVIDER_ID =>
        {
            Some(provenance.source_id.as_str())
        }
        _ => None,
    })
}

pub(crate) fn build_compacted_events(
    target_session_id: &str,
    source_session_id: &str,
    summarized_turns: usize,
    summary: &str,
    recent_events: &[AgentEventEnvelope],
) -> Vec<AgentEventEnvelope> {
    let mut out = Vec::with_capacity(recent_events.len() + 1);
    out.push(AgentEventEnvelope {
        session_id: target_session_id.to_owned(),
        sequence: 1,
        meta: AgentEventMeta::new("compact-origin", COMPACTION_PROVIDER_ID)
            .with_turn("compact-origin"),
        event: AgentEvent::ContextInjected {
            turn_id: "compact-origin".to_owned(),
            text: summary.to_owned(),
            provenance: ContextProvenance::new(
                COMPACTION_PROVIDER_ID,
                "compaction",
                source_session_id.to_owned(),
                summarized_turns.to_string(),
            ),
            placement: ContextInjectionPlacement::Prefix,
        },
    });
    for (offset, env) in recent_events.iter().enumerate() {
        let mut cloned = env.clone();
        cloned.session_id = target_session_id.to_owned();
        cloned.sequence = (offset as u64) + 2;
        out.push(cloned);
    }
    out
}

/// Estimates token count for `text`, accounting for CJK / non-ASCII density (~1.5 tokens/char)
/// vs ASCII text (~0.25 tokens/char).
pub fn estimate_text_tokens(text: &str) -> u64 {
    let mut ascii = 0u64;
    let mut non_ascii = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    ascii
        .saturating_add(non_ascii.saturating_mul(6))
        .div_ceil(4)
}

/// Estimates static prompt overhead (system instructions + tool schema definitions) in tokens.
pub fn estimate_prompt_overhead_tokens(
    system_instructions: &[String],
    tools: &[mutsuki_agent_contracts::AgentToolDescriptor],
) -> u64 {
    let sys_tokens: u64 = system_instructions
        .iter()
        .map(|s| estimate_text_tokens(s).saturating_add(4))
        .sum();
    let tool_tokens: u64 = tools
        .iter()
        .map(|tool| {
            serde_json::to_string(tool)
                .map(|raw| estimate_text_tokens(&raw).saturating_add(8))
                .unwrap_or(64)
        })
        .sum();
    sys_tokens.saturating_add(tool_tokens)
}

pub fn estimate_messages_tokens(messages: &[AgentMessage]) -> u64 {
    messages
        .iter()
        .map(|msg| {
            let content_tokens = estimate_text_tokens(&msg.content);
            let parts_tokens: u64 = msg
                .parts
                .iter()
                .map(|part| match part {
                    mutsuki_agent_contracts::AgentContentPart::Text { text } => {
                        estimate_text_tokens(text)
                    }
                    mutsuki_agent_contracts::AgentContentPart::Document { size_bytes, .. } => {
                        size_bytes.unwrap_or(0).min(128 * 1024).div_ceil(4)
                    }
                    mutsuki_agent_contracts::AgentContentPart::Image { width, height, .. } => {
                        match (width, height) {
                            (Some(w), Some(h)) if *w > 0 && *h > 0 => {
                                let tiles =
                                    ((*w as u64).div_ceil(512) * (*h as u64).div_ceil(512)).max(1);
                                tiles
                                    .saturating_mul(170)
                                    .saturating_add(85)
                                    .clamp(256, 2_048)
                            }
                            _ => 512,
                        }
                    }
                    mutsuki_agent_contracts::AgentContentPart::Audio { .. }
                    | mutsuki_agent_contracts::AgentContentPart::RemoteUrl { .. } => 256,
                })
                .sum();
            let tool_calls_tokens = msg
                .metadata
                .as_ref()
                .and_then(|meta| meta.get("tool_calls"))
                .map(|calls| estimate_text_tokens(&calls.to_string()))
                .unwrap_or(0);
            content_tokens
                .saturating_add(parts_tokens)
                .saturating_add(tool_calls_tokens)
                .saturating_add(4)
        })
        .sum()
}

fn summarize_message_parts(parts: &[mutsuki_agent_contracts::AgentContentPart]) -> Option<String> {
    if parts.is_empty() {
        return None;
    }
    let labels: Vec<String> = parts
        .iter()
        .map(|part| match part {
            mutsuki_agent_contracts::AgentContentPart::Image { mime_type, .. } => {
                format!("image:{mime_type}")
            }
            mutsuki_agent_contracts::AgentContentPart::Document {
                filename,
                mime_type,
                ..
            } => format!(
                "doc:{}:{}",
                filename.as_deref().unwrap_or("file"),
                mime_type
            ),
            mutsuki_agent_contracts::AgentContentPart::Audio { mime_type, .. } => {
                format!("audio:{mime_type}")
            }
            mutsuki_agent_contracts::AgentContentPart::RemoteUrl { url, .. } => {
                format!("url:{}", condense_line(url, 48))
            }
            mutsuki_agent_contracts::AgentContentPart::Text { text } => {
                format!("text:{}", condense_line(text, 48))
            }
        })
        .collect();
    Some(format!("attachments: {}", labels.join(", ")))
}

/// Non-destructively compacts earlier oversized `Tool` message bodies in a single model request
/// while strictly preserving message ordering, `tool_call_id` pairing, and recent tool rounds.
pub fn micro_compact_request_messages(
    messages: &mut [AgentMessage],
    current_estimated_tokens: u64,
    target_tokens: u64,
    protect_recent_tool_rounds: usize,
) -> MicroCompactionOutcome {
    if current_estimated_tokens <= target_tokens {
        return MicroCompactionOutcome::default();
    }

    let mut tool_rounds: Vec<Vec<usize>> = Vec::new();
    let mut current_round: Vec<usize> = Vec::new();
    for (idx, msg) in messages.iter().enumerate() {
        match msg.role {
            AgentRole::Tool => current_round.push(idx),
            _ => {
                if !current_round.is_empty() {
                    tool_rounds.push(std::mem::take(&mut current_round));
                }
            }
        }
    }
    if !current_round.is_empty() {
        tool_rounds.push(current_round);
    }
    if tool_rounds.is_empty() {
        return MicroCompactionOutcome::default();
    }

    let protected_start_round = tool_rounds.len().saturating_sub(protect_recent_tool_rounds);
    let mut compacted_tool_messages = 0usize;
    let mut saved_estimated_tokens = 0u64;

    for round in &tool_rounds[..protected_start_round] {
        for &idx in round {
            if current_estimated_tokens.saturating_sub(saved_estimated_tokens) <= target_tokens {
                return MicroCompactionOutcome {
                    compacted_tool_messages,
                    saved_estimated_tokens,
                };
            }
            let msg = &mut messages[idx];
            if msg.content.starts_with(MICRO_COMPACT_MARKER) || msg.content.chars().count() <= 1_200
            {
                continue;
            }
            let before_tokens = estimate_text_tokens(&msg.content);
            let replacement = compact_tool_excerpt(
                msg.name.as_deref(),
                &msg.content,
                300,
                300,
                "omitted during intra-turn context guard; full output preserved in session history",
            );
            let after_tokens = estimate_text_tokens(&replacement);
            if after_tokens < before_tokens {
                msg.content = replacement;
                compacted_tool_messages += 1;
                saved_estimated_tokens =
                    saved_estimated_tokens.saturating_add(before_tokens - after_tokens);
            }
        }
    }

    // Emergency pass: if protected recent tool outputs still blow past the target, trim giant blobs.
    if current_estimated_tokens.saturating_sub(saved_estimated_tokens) > target_tokens {
        for round in &tool_rounds[protected_start_round..] {
            for &idx in round {
                if current_estimated_tokens.saturating_sub(saved_estimated_tokens) <= target_tokens {
                    return MicroCompactionOutcome {
                        compacted_tool_messages,
                        saved_estimated_tokens,
                    };
                }
                let msg = &mut messages[idx];
                if msg.content.chars().count() <= 12_000 {
                    continue;
                }
                let before_tokens = estimate_text_tokens(&msg.content);
                let replacement = compact_tool_excerpt(
                    msg.name.as_deref(),
                    &msg.content,
                    2_000,
                    1_000,
                    "trimmed to fit intra-turn context guard; full output preserved in session history",
                );
                let after_tokens = estimate_text_tokens(&replacement);
                if after_tokens < before_tokens {
                    msg.content = replacement;
                    compacted_tool_messages += 1;
                    saved_estimated_tokens =
                        saved_estimated_tokens.saturating_add(before_tokens - after_tokens);
                }
            }
        }
    }

    MicroCompactionOutcome {
        compacted_tool_messages,
        saved_estimated_tokens,
    }
}

fn compact_tool_excerpt(
    tool_name: Option<&str>,
    content: &str,
    head_chars: usize,
    tail_chars: usize,
    note: &str,
) -> String {
    let total_chars = content.chars().count();
    if total_chars <= head_chars.saturating_add(tail_chars).saturating_add(64) {
        return content.to_owned();
    }
    let head: String = content.chars().take(head_chars).collect();
    let tail: String = content
        .chars()
        .skip(total_chars.saturating_sub(tail_chars))
        .collect();
    let omitted = total_chars.saturating_sub(head_chars + tail_chars);
    let label = tool_name.unwrap_or("tool");
    format!(
        "{MICRO_COMPACT_MARKER} ({label}, {total_chars} chars)]\n{head}\n[... {omitted} chars {note} ...]\n{tail}"
    )
}

fn condense_line(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_summary_extracts_turns_and_tools_within_budget() {
        let messages = vec![
            AgentMessage::user("Investigate startup crash in engine.rs"),
            AgentMessage {
                role: AgentRole::Tool,
                content: "file contents".into(),
                name: Some("workspace.read_file".into()),
                metadata: None,
                parts: Vec::new(),
            },
            AgentMessage::assistant("Found missing null check in engine::boot."),
            AgentMessage::user("Add regression test for it"),
            AgentMessage::assistant("Added unit test and verified green."),
        ];
        let summary = build_deterministic_summary(&messages, 500);
        assert!(summary.contains("Turn 1 User: Investigate startup crash"));
        assert!(summary.contains("Turn 2 User: Add regression test"));
        assert!(summary.contains("workspace.read_file"));
        assert!(summary.chars().count() <= 500);
    }

    #[test]
    fn bounded_compaction_prompt_truncates_oversized_history() {
        let mut messages = Vec::new();
        messages.push(AgentMessage::user("Initial primary objective"));
        for idx in 0..80 {
            messages.push(AgentMessage::assistant(format!(
                "Step {idx}: {}",
                "x".repeat(400)
            )));
        }
        messages.push(AgentMessage::user("Latest instruction"));
        let prompt = build_model_compaction_prompt_bounded(&messages, 1_500, 4_000);
        assert!(prompt.len() <= 4_200);
        assert!(prompt.contains("Initial primary objective"));
        assert!(prompt.contains("Latest instruction"));
        assert!(prompt.contains("intermediate messages truncated"));
    }

    #[test]
    fn single_turn_multi_tool_compaction_keeps_latest_round_and_turn_events() {
        use mutsuki_agent_sdk::{session_cell_ref, session_resource_ref};

        let big_payload = "x".repeat(400);
        let mut session = AgentSession::new(
            "sess-compact-single",
            "profile",
            session_resource_ref("test", "sess-compact-single"),
            session_cell_ref("test", "sess-compact-single"),
        );
        session.messages = vec![
            AgentMessage::user("Inspect multiple files"),
            AgentMessage {
                role: AgentRole::Assistant,
                content: "Checking first file".into(),
                name: None,
                metadata: Some(json!({
                    "tool_calls": [{ "call_id": "call-old", "name": "workspace.read_file" }]
                })),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: big_payload.clone(),
                name: Some("workspace.read_file".into()),
                metadata: Some(json!({ "call_id": "call-old" })),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Assistant,
                content: "Checking second file".into(),
                name: None,
                metadata: Some(json!({
                    "tool_calls": [{ "call_id": "call-new", "name": "workspace.read_file" }]
                })),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: big_payload.clone(),
                name: Some("workspace.read_file".into()),
                metadata: Some(json!({ "call_id": "call-new" })),
                parts: Vec::new(),
            },
            AgentMessage::assistant("Done inspecting"),
        ];
        session.events = vec![
            AgentEventEnvelope {
                session_id: "sess-compact-single".into(),
                sequence: 1,
                meta: AgentEventMeta::new("e1", "test").with_turn("turn-1"),
                event: AgentEvent::UserMessage {
                    turn_id: "turn-1".into(),
                    content: "Inspect multiple files".into(),
                    metadata: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-compact-single".into(),
                sequence: 2,
                meta: AgentEventMeta::new("e2", "test").with_turn("turn-1"),
                event: AgentEvent::ToolResult {
                    turn_id: "turn-1".into(),
                    call_id: "call-old".into(),
                    summary: "ok old".into(),
                    details: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-compact-single".into(),
                sequence: 3,
                meta: AgentEventMeta::new("e3", "test").with_turn("turn-1"),
                event: AgentEvent::ToolResult {
                    turn_id: "turn-1".into(),
                    call_id: "call-new".into(),
                    summary: "ok new".into(),
                    details: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-compact-single".into(),
                sequence: 4,
                meta: AgentEventMeta::new("e4", "test").with_turn("turn-1"),
                event: AgentEvent::FinalResponse {
                    turn_id: "turn-1".into(),
                    summary: "Done inspecting".into(),
                    result: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-compact-single".into(),
                sequence: 5,
                meta: AgentEventMeta::new("e5", "test").with_turn("turn-1"),
                event: AgentEvent::TurnState {
                    turn_id: "turn-1".into(),
                    status: "completed".into(),
                },
            },
        ];

        // Overflow budget enough to trigger compaction on this single oversized turn.
        let plan = partition_session_for_compaction_with_force(&session, 2, true)
            .expect("single-turn multi-tool session must compact cleanly");
        assert!(!plan.earlier_messages.is_empty());
        assert!(plan.recent_messages.iter().any(|m| {
            m.metadata
                .as_ref()
                .and_then(|meta| meta.get("call_id"))
                .and_then(serde_json::Value::as_str)
                == Some("call-new")
        }));
        assert!(plan.recent_events.iter().any(|e| matches!(
            &e.event,
            AgentEvent::FinalResponse { turn_id, .. } if turn_id == "turn-1"
        )));
        assert!(plan.recent_events.iter().any(|e| matches!(
            &e.event,
            AgentEvent::TurnState { turn_id, status } if turn_id == "turn-1" && status == "completed"
        )));
        assert!(!plan.recent_events.iter().any(|e| matches!(
            &e.event,
            AgentEvent::ToolResult { call_id, .. } if call_id == "call-old"
        )));

        // Single assistant emitting 2 parallel tool calls whose results overflow context.
        let mut single_asst = AgentSession::new(
            "sess-compact-1a",
            "profile",
            session_resource_ref("test", "sess-compact-1a"),
            session_cell_ref("test", "sess-compact-1a"),
        );
        single_asst.messages = vec![
            AgentMessage::user("Read two big files"),
            AgentMessage {
                role: AgentRole::Assistant,
                content: "Calling both tools".into(),
                name: None,
                metadata: Some(json!({
                    "tool_calls": [
                        { "call_id": "c-first", "name": "workspace.read_file" },
                        { "call_id": "c-last", "name": "workspace.read_file" }
                    ]
                })),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: big_payload.clone(),
                name: Some("workspace.read_file".into()),
                metadata: Some(json!({ "call_id": "c-first" })),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: big_payload,
                name: Some("workspace.read_file".into()),
                metadata: Some(json!({ "call_id": "c-last" })),
                parts: Vec::new(),
            },
        ];
        let plan_1a = partition_session_for_compaction_with_force(&single_asst, 2, true)
            .expect("single-assistant multi-tool results must compact");
        assert!(!plan_1a.earlier_messages.is_empty());
        let kept_calls = plan_1a.recent_messages[1]
            .metadata
            .as_ref()
            .and_then(|m| m.get("tool_calls"))
            .and_then(serde_json::Value::as_array)
            .expect("kept assistant tool_calls");
        assert_eq!(kept_calls.len(), 1);
        assert_eq!(kept_calls[0]["call_id"], "c-last");
    }

    #[test]
    fn context_budget_plan_scales_across_window_sizes() {
        let small = ContextBudgetPlan::for_limits(32_000, 8_192);
        let mid = ContextBudgetPlan::for_limits(128_000, 8_192);
        let claude = ContextBudgetPlan::for_limits(200_000, 32_000);
        let gpt5 = ContextBudgetPlan::for_limits(400_000, 128_000);
        let gemini = ContextBudgetPlan::for_limits(1_048_576, 65_536);

        assert!(small.auto_compact_threshold < small.intra_turn_guard_threshold);
        assert!(small.intra_turn_guard_threshold < small.effective_input_budget);
        assert!(mid.auto_compact_threshold > small.auto_compact_threshold);
        assert!(claude.auto_compact_threshold > mid.auto_compact_threshold);
        assert!(gpt5.auto_compact_threshold > claude.auto_compact_threshold);
        assert!(gemini.auto_compact_threshold > 800_000);
        assert!(gemini.intra_turn_guard_threshold < gemini.effective_input_budget);
        assert!(gemini.model_compaction_input_chars() > small.model_compaction_input_chars());
    }

    #[test]
    fn token_budget_tail_retention_and_single_oversized_tool_result_compaction() {
        use mutsuki_agent_sdk::{session_cell_ref, session_resource_ref};

        // 2 turns where turn 0 is huge and turn 1 is small; keep_recent_turns=2 with tight tail
        // budget must shrink to keeping only turn 1!
        let mut two_turn = AgentSession::new(
            "sess-tail-budget",
            "profile",
            session_resource_ref("test", "sess-tail-budget"),
            session_cell_ref("test", "sess-tail-budget"),
        );
        two_turn.messages = vec![
            AgentMessage::user("Turn 0 big prompt"),
            AgentMessage::assistant("big ".repeat(1_200)),
            AgentMessage::user("Turn 1 small prompt"),
            AgentMessage::assistant("Small reply"),
        ];
        let split = partition_session_for_compaction_with_budget(&two_turn, 2, Some(200), true)
            .expect("budget-aware split should summarize turn 0");
        assert_eq!(split.preserved_turns, 1);
        assert_eq!(split.summarized_turns, 1);
        assert_eq!(split.recent_messages.len(), 2);
        assert_eq!(split.recent_messages[0].content, "Turn 1 small prompt");

        // Single turn with 1 assistant + 1 giant tool result (>2000 chars) must compact while
        // preserving call_id pairing.
        let mut single_giant_tool = AgentSession::new(
            "sess-single-tool-giant",
            "profile",
            session_resource_ref("test", "sess-single-tool-giant"),
            session_cell_ref("test", "sess-single-tool-giant"),
        );
        single_giant_tool.messages = vec![
            AgentMessage::user("Read a giant file"),
            AgentMessage {
                role: AgentRole::Assistant,
                content: String::new(),
                name: None,
                metadata: Some(json!({
                    "tool_calls": [{ "call_id": "call-giant", "name": "workspace.read_file" }]
                })),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: "A".repeat(8_000),
                name: Some("workspace.read_file".into()),
                metadata: Some(json!({ "call_id": "call-giant" })),
                parts: Vec::new(),
            },
        ];
        let giant_split =
            partition_session_for_compaction_with_budget(&single_giant_tool, 2, Some(400), true)
                .expect("single oversized tool result must compact");
        assert_eq!(giant_split.recent_messages.len(), 3);
        assert_eq!(giant_split.recent_messages[1].role, AgentRole::Assistant);
        assert_eq!(giant_split.recent_messages[2].role, AgentRole::Tool);
        assert!(giant_split.recent_messages[2].content.len() < 1_200);
        assert_eq!(
            giant_split.recent_messages[2]
                .metadata
                .as_ref()
                .and_then(|m| m.get("call_id"))
                .and_then(|v| v.as_str()),
            Some("call-giant")
        );
    }

    #[test]
    fn micro_compact_preserves_recent_rounds_and_pairing_while_shrinking_old_tool_outputs() {
        let mut messages = vec![
            AgentMessage::system("sys"),
            AgentMessage::user("Inspect 3 files"),
            AgentMessage {
                role: AgentRole::Assistant,
                content: String::new(),
                name: None,
                metadata: Some(json!({"tool_calls": [{"call_id": "c1"}]})),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: "old-tool-data ".repeat(500),
                name: Some("workspace.read_file".into()),
                metadata: Some(json!({"call_id": "c1"})),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Assistant,
                content: String::new(),
                name: None,
                metadata: Some(json!({"tool_calls": [{"call_id": "c2"}]})),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: "mid-tool-data ".repeat(300),
                name: Some("workspace.read_file".into()),
                metadata: Some(json!({"call_id": "c2"})),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Assistant,
                content: String::new(),
                name: None,
                metadata: Some(json!({"tool_calls": [{"call_id": "c3"}]})),
                parts: Vec::new(),
            },
            AgentMessage {
                role: AgentRole::Tool,
                content: "recent-tool-data ".repeat(300),
                name: Some("workspace.read_file".into()),
                metadata: Some(json!({"call_id": "c3"})),
                parts: Vec::new(),
            },
        ];
        let before = estimate_messages_tokens(&messages);
        let outcome = micro_compact_request_messages(&mut messages, before, before / 2, 2);
        let after = estimate_messages_tokens(&messages);
        assert_eq!(outcome.compacted_tool_messages, 1);
        assert!(after < before);
        assert_eq!(messages.len(), 8);
        assert!(messages[3].content.contains("micro-compacted"));
        assert!(messages[5].content.starts_with("mid-tool-data"));
        assert!(messages[7].content.starts_with("recent-tool-data"));
    }
}
