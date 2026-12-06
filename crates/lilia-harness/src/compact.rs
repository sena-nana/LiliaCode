use lilia_contracts::TaskId;
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentMessage, AgentRole, AgentSession,
    ContextInjectionPlacement, ContextProvenance,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const COMPACTION_PROVIDER_ID: &str = "lilia.compaction";
pub const COMPACTION_MESSAGE_NAME: &str = "lilia.compaction.summary";
pub const DEFAULT_MODEL_COMPACTION_INPUT_CHARS: usize = 48_000;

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
    pub task_id: TaskId,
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
/// recent tail of `keep_recent_turns` user turns to preserve verbatim.
pub(crate) fn partition_session_for_compaction(
    session: &AgentSession,
    keep_recent_turns: usize,
) -> Option<CompactionSplit> {
    let user_msg_indices: Vec<usize> = session
        .messages
        .iter()
        .enumerate()
        .filter_map(|(idx, msg)| (msg.role == AgentRole::User).then_some(idx))
        .collect();
    let total_turns = user_msg_indices.len();
    if total_turns == 0 || total_turns <= keep_recent_turns {
        return None;
    }

    let summarized_turns = total_turns - keep_recent_turns;
    let split_msg_idx = if keep_recent_turns == 0 {
        session.messages.len()
    } else {
        user_msg_indices[summarized_turns]
    };

    let earlier_messages = session.messages[..split_msg_idx].to_vec();
    let recent_messages = session.messages[split_msg_idx..].to_vec();

    // Find the event sequence boundary corresponding to the first kept user turn.
    let recent_events = if keep_recent_turns == 0 {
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
        preserved_turns: keep_recent_turns,
    })
}

/// Produces a deterministic structured summary of earlier conversation turns within `max_chars`.
pub fn build_deterministic_summary(messages: &[AgentMessage], max_chars: usize) -> String {
    let mut lines = Vec::new();
    let mut turn_num = 0usize;
    let mut tool_names: Vec<String> = Vec::new();

    for msg in messages {
        let trimmed = msg.content.trim();
        if trimmed.is_empty() && msg.role != AgentRole::Tool {
            continue;
        }
        match msg.role {
            AgentRole::System => {
                if msg.name.as_deref() == Some(COMPACTION_MESSAGE_NAME) {
                    lines.push(format!("Prior Summary: {}", condense_line(trimmed, 320)));
                }
            }
            AgentRole::User => {
                turn_num += 1;
                lines.push(format!(
                    "- Turn {turn_num} User: {}",
                    condense_line(trimmed, 220)
                ));
            }
            AgentRole::Assistant => {
                lines.push(format!("  Assistant: {}", condense_line(trimmed, 160)));
            }
            AgentRole::Tool => {
                if let Some(name) = msg.name.as_deref()
                    && !tool_names.iter().any(|existing| existing == name)
                {
                    tool_names.push(name.to_owned());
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
    let header = "Summarize the following earlier conversation turns concisely so work can continue seamlessly. Preserve user goals, key technical decisions, file paths, errors resolved, and pending open items.\n\n";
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
        if !snippet.is_empty() {
            let mut line = String::from(role);
            if let Some(name) = msg.name.as_deref() {
                line.push('(');
                line.push_str(name);
                line.push(')');
            }
            line.push_str(": ");
            line.push_str(&snippet);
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
            }
        })),
        parts: Vec::new(),
    }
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

pub fn estimate_messages_tokens(messages: &[AgentMessage]) -> u64 {
    messages
        .iter()
        .map(|msg| {
            let content_chars = msg.content.chars().count() as u64;
            let parts_chars: u64 = msg
                .parts
                .iter()
                .map(|part| match part {
                    mutsuki_agent_contracts::AgentContentPart::Text { text } => {
                        text.chars().count() as u64
                    }
                    mutsuki_agent_contracts::AgentContentPart::Document { size_bytes, .. } => {
                        size_bytes.unwrap_or(0).min(128 * 1024)
                    }
                    mutsuki_agent_contracts::AgentContentPart::Image { .. }
                    | mutsuki_agent_contracts::AgentContentPart::Audio { .. }
                    | mutsuki_agent_contracts::AgentContentPart::RemoteUrl { .. } => 1_024,
                })
                .sum();
            (content_chars.saturating_add(parts_chars))
                .div_ceil(4)
                .saturating_add(4)
        })
        .sum()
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
}
