use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use lilia_contracts::{
    AgentSessionRef, ConversationId, ProjectionEventId, TimelineProjectionEvent,
    normalize_timeline_status, sanitize_timeline_payload, timeline_action_kind_for_event,
    timeline_contract, truncate_timeline_text,
};
pub use lilia_contracts::{
    TimelineAttachedFile, TimelineDisplayPayload, TimelineRecalledMemory, TimelineRole,
    TimelineStepKind, TimelineTone, TimelineUsedPrinciple,
};
use lilia_plugin_project::{PRINCIPLE_SOURCE, TaskTools, describe_approval};
use lilia_product::show_hidden_characters;
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentMessage, AgentRole, AgentSession, PermissionRequest,
};
use serde_json::{Value as JsonValue, json};

use crate::editor_context::EditorContext;
use crate::engine::LiliaAgentEngine;
use crate::permission_mode::extract_command_and_paths_from_args;
use crate::provided_memories::is_memory_source;
use crate::trajectory::LiliaTrajectoryView;
use crate::waiting_approval::calls_to_approve;

struct TrajItemView<'a> {
    sequence: Option<u64>,
    turn_id: Option<&'a str>,
    summary: &'a str,
    event_id: Option<&'a str>,
    call_id: Option<&'a str>,
    subagent_id: Option<&'a str>,
}

/// Projects harness [`AgentMessage`] transcript + [`LiliaTrajectoryView`] into canonical
/// [`TimelineProjectionEvent`] rows matching `timeline-contract.json`.
pub fn project_trajectory_to_timeline_events(
    conversation_id: &ConversationId,
    agent_session: &AgentSessionRef,
    messages: &[AgentMessage],
    trajectory: Option<&LiliaTrajectoryView>,
) -> Vec<TimelineProjectionEvent> {
    let limits = &timeline_contract().display_text_limits;
    let transcript_user_messages: Vec<&AgentMessage> = messages
        .iter()
        .filter(|m| m.role == AgentRole::User)
        .collect();
    let mut projected_user_ordinal = 0usize;
    let mut out = Vec::new();
    let mut covered_user: HashMap<String, usize> = HashMap::new();
    let mut covered_reply: HashMap<String, usize> = HashMap::new();
    let mut has_trajectory_steps = false;
    let mut next_synthetic_seq: u64 = trajectory
        .and_then(|v| v.last_sequence)
        .unwrap_or(0)
        .saturating_add(1);

    let tool_citations_by_call = collect_tool_citations_by_call(messages);
    let mut alloc_seq = |seq: Option<u64>| -> u64 {
        if let Some(s) = seq {
            next_synthetic_seq = next_synthetic_seq.max(s.saturating_add(1));
            s
        } else {
            let s = next_synthetic_seq;
            next_synthetic_seq = next_synthetic_seq.saturating_add(1);
            s
        }
    };

    if let Some(view) = trajectory {
        let pending_action_ids: HashSet<&str> = view
            .pending_approvals
            .iter()
            .map(|pending| pending.request.action_id.as_str())
            .collect();
        let mut settled_turns: HashSet<&str> = view
            .groups
            .iter()
            .filter(|group| {
                matches!(
                    group.source_kind.as_str(),
                    "assistant" | "error" | "failed" | "cancelled"
                )
            })
            .flat_map(|group| group.items.iter())
            .filter_map(|item| item.turn_id.as_deref())
            .filter(|tid| !tid.is_empty())
            .collect();
        for tid in &view.settled_turn_ids {
            if !tid.is_empty() {
                settled_turns.insert(tid.as_str());
            }
        }
        let mut interrupted_turns: HashSet<&str> = view
            .groups
            .iter()
            .filter(|group| matches!(group.source_kind.as_str(), "error" | "failed" | "cancelled"))
            .flat_map(|group| group.items.iter())
            .filter_map(|item| item.turn_id.as_deref())
            .filter(|tid| !tid.is_empty())
            .collect();
        for tid in &view.interrupted_turn_ids {
            if !tid.is_empty() {
                interrupted_turns.insert(tid.as_str());
            }
        }

        let mut turns_with_principles = HashSet::new();
        for (group_idx, group) in view.groups.iter().enumerate() {
            let items: Vec<TrajItemView<'_>> = group
                .items
                .iter()
                .map(|item| TrajItemView {
                    sequence: item.sequence,
                    turn_id: item.turn_id.as_deref(),
                    summary: item.summary.as_str(),
                    event_id: item.event_id.as_deref(),
                    call_id: item.call_id.as_deref(),
                    subagent_id: item.subagent_id.as_deref(),
                })
                .collect();

            match group.source_kind.as_str() {
                "user" => {
                    for (item_idx, item) in items.iter().enumerate() {
                        let content_owned: String;
                        let effective_content: &str = if !item.summary.trim().is_empty() {
                            item.summary
                        } else if let Some(msg) =
                            transcript_user_messages.get(projected_user_ordinal)
                        {
                            content_owned = effective_message_content(msg);
                            content_owned.as_str()
                        } else {
                            ""
                        };
                        let trimmed = effective_content.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        projected_user_ordinal += 1;
                        let id = stable_item_id("user", group_idx, item_idx, item);
                        let seq = alloc_seq(item.sequence);
                        *covered_user.entry(trimmed.to_owned()).or_default() += 1;
                        out.push(build_user_projection(
                            id,
                            conversation_id,
                            agent_session,
                            seq,
                            item.turn_id.map(str::to_owned),
                            effective_content,
                            item.turn_id
                                .and_then(|turn| view.attached_files_by_turn.get(turn))
                                .cloned()
                                .unwrap_or_default(),
                            true,
                        ));
                    }
                }
                "assistant" => {
                    let entries = project_assistant_group(
                        conversation_id,
                        agent_session,
                        group_idx,
                        &items,
                        trajectory.map(|v| &v.recalled_memories_by_turn),
                        &mut covered_reply,
                        &mut alloc_seq,
                    );
                    out.extend(entries);
                }
                PRINCIPLE_SOURCE => {
                    let turn = items.iter().find_map(|item| item.turn_id);
                    let used = turn.and_then(|turn| view.principles_by_turn.get_key_value(turn));
                    if let Some((turn, used)) = used
                        && turns_with_principles.insert(turn)
                    {
                        let sequence = alloc_seq(items[0].sequence);
                        out.push(build_principles_projection(
                            conversation_id,
                            agent_session,
                            sequence,
                            turn,
                            used,
                        ));
                    }
                }
                _ => {
                    if is_internal_context_assembly_group(&group.source_kind) {
                        continue;
                    }
                    let source_id = group.provenance.as_ref().map(|p| p.source_id.as_str());
                    let steps = project_process_group(
                        conversation_id,
                        agent_session,
                        group_idx,
                        &group.source_kind,
                        source_id,
                        &items,
                        &pending_action_ids,
                        &view.approvals_not_run,
                        &settled_turns,
                        &interrupted_turns,
                        &tool_citations_by_call,
                        &mut alloc_seq,
                    );
                    if !steps.is_empty() {
                        has_trajectory_steps = true;
                        out.extend(steps);
                    }
                }
            }
        }
        ensure_user_leads_same_turn(&mut out);
    }

    for (index, message) in messages.iter().enumerate() {
        let content = effective_message_content(message);
        let trimmed = content.trim();
        match message.role {
            AgentRole::User => {
                if !trimmed.is_empty()
                    && let Some(count) = covered_user.get_mut(trimmed)
                    && *count > 0
                {
                    *count -= 1;
                    continue;
                }
                if !trimmed.is_empty() {
                    let seq = alloc_seq(None);
                    out.push(build_user_projection(
                        format!("msg-user-{index}"),
                        conversation_id,
                        agent_session,
                        seq,
                        None,
                        &content,
                        EditorContext::from_metadata(message.metadata.as_ref())
                            .map(|editor| editor.files)
                            .unwrap_or_default(),
                        false,
                    ));
                }
            }
            AgentRole::Assistant => {
                if !trimmed.is_empty()
                    && let Some(count) = covered_reply.get_mut(trimmed)
                    && *count > 0
                {
                    *count -= 1;
                    continue;
                }
                if !trimmed.is_empty() {
                    let seq = alloc_seq(None);
                    let empty_memories: &[TimelineRecalledMemory] = &[];
                    out.push(build_reply_projection(ReplyProjectionArgs {
                        id: format!("msg-reply-{index}"),
                        conversation_id,
                        agent_session,
                        sequence: seq,
                        turn_id: None,
                        content: &content,
                        projected: false,
                        recalled_memories: empty_memories,
                    }));
                }
            }
            AgentRole::Tool => {
                if has_trajectory_steps {
                    continue;
                }
                let tool_name = message.name.as_deref().or_else(|| {
                    message
                        .metadata
                        .as_ref()
                        .and_then(|meta| meta.get("tool"))
                        .and_then(|v| v.as_str())
                });
                let kind = TimelineStepKind::classify("tool", tool_name, "completed");
                let detail = single_line_summary(tool_name.unwrap_or(trimmed), limits.tiny);
                let markdown = if trimmed.is_empty() || trimmed == detail {
                    String::new()
                } else {
                    truncate_timeline_text(&content, limits.detail)
                };
                let seq = alloc_seq(None);
                out.push(build_step_projection(StepProjectionArgs {
                    id: format!("msg-tool-{index}"),
                    conversation_id,
                    agent_session,
                    sequence: seq,
                    turn_id: None,
                    kind,
                    raw_status: "completed",
                    tone: "settled",
                    detail,
                    markdown,
                    tool_name: tool_name.map(str::to_owned),
                    call_id: None,
                    subagent_id: None,
                    projected: false,
                }));
            }
            AgentRole::System => {
                if has_trajectory_steps || trimmed.is_empty() {
                    continue;
                }
                let detail = single_line_summary(trimmed, limits.tiny);
                let markdown = if trimmed == detail {
                    String::new()
                } else {
                    truncate_timeline_text(&content, limits.detail)
                };
                let seq = alloc_seq(None);
                out.push(build_step_projection(StepProjectionArgs {
                    id: format!("msg-system-{index}"),
                    conversation_id,
                    agent_session,
                    sequence: seq,
                    turn_id: None,
                    kind: TimelineStepKind::Context,
                    raw_status: "completed",
                    tone: "settled",
                    detail,
                    markdown,
                    tool_name: None,
                    call_id: None,
                    subagent_id: None,
                    projected: false,
                }));
            }
        }
    }

    // Annotate userTurnIndex and branch capabilities across chronological turns.
    let mut user_turn = 0usize;
    let mut last_user_turn: Option<usize> = None;
    for event in &mut out {
        if let Some(obj) = event.payload.as_object_mut() {
            match event.kind.as_str() {
                "user_message" => {
                    obj.insert(String::from("userTurnIndex"), json!(user_turn));
                    obj.insert(String::from("canBranch"), json!(true));
                    last_user_turn = Some(user_turn);
                    user_turn += 1;
                }
                "assistant_message" => {
                    if let Some(turn_idx) = last_user_turn {
                        obj.insert(String::from("userTurnIndex"), json!(turn_idx));
                        obj.insert(String::from("canBranch"), json!(true));
                    }
                }
                _ => {}
            }
        }
    }

    out
}

fn is_internal_context_assembly_group(source_kind: &str) -> bool {
    matches!(source_kind, "persona" | "context_provider" | "prompt")
        || is_memory_source(source_kind)
}

fn ensure_user_leads_same_turn(events: &mut Vec<TimelineProjectionEvent>) {
    for idx in 0..events.len() {
        if events[idx].kind != "user_message" {
            continue;
        }
        let Some(tid) = events[idx].turn_id.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut first_same_turn = None;
        for j in (0..idx).rev() {
            if events[j].kind == "user_message" {
                break;
            }
            if events[j].turn_id.as_deref() == Some(tid) {
                first_same_turn = Some(j);
            }
        }
        if let Some(target_idx) = first_same_turn
            && target_idx < idx
        {
            let user_event = events.remove(idx);
            events.insert(target_idx, user_event);
        }
    }
}

fn stable_item_id(
    prefix: &str,
    group_idx: usize,
    item_idx: usize,
    item: &TrajItemView<'_>,
) -> String {
    if let Some(event_id) = item.event_id.filter(|s| !s.is_empty()) {
        format!("{prefix}:{event_id}")
    } else if let Some(seq) = item.sequence {
        format!("{prefix}:seq-{seq}")
    } else {
        format!("{prefix}:g{group_idx}-i{item_idx}")
    }
}

#[allow(clippy::too_many_arguments)]
fn build_user_projection(
    id: String,
    conversation_id: &ConversationId,
    agent_session: &AgentSessionRef,
    sequence: u64,
    turn_id: Option<String>,
    content: &str,
    attached_files: Vec<TimelineAttachedFile>,
    projected: bool,
) -> TimelineProjectionEvent {
    let limits = &timeline_contract().display_text_limits;
    let has_text = !content.trim().is_empty();
    let summary_text = single_line_summary(content, limits.summary);
    let markdown = truncate_timeline_text(content, limits.plan_text);
    let payload = TimelineDisplayPayload {
        role: TimelineRole::User,
        tone: TimelineTone::Settled,
        detail: String::new(),
        markdown,
        can_expand: false,
        can_retry: has_text,
        can_copy: has_text,
        can_branch: false,
        key_node: true,
        user_turn_index: None,
        recalled_memories: Vec::new(),
        used_principles: Vec::new(),
        attached_files,
    };

    TimelineProjectionEvent {
        id: ProjectionEventId::new(id),
        conversation_id: conversation_id.clone(),
        agent_session: agent_session.clone(),
        sequence,
        turn_id,
        kind: String::from("user_message"),
        status: normalize_timeline_status("completed"),
        title: truncate_timeline_text("我", limits.title),
        summary: (!summary_text.is_empty()).then_some(summary_text),
        payload: sanitize_timeline_payload(payload.to_json_value()),
        projected,
    }
}

struct ReplyProjectionArgs<'a> {
    id: String,
    conversation_id: &'a ConversationId,
    agent_session: &'a AgentSessionRef,
    sequence: u64,
    turn_id: Option<String>,
    content: &'a str,
    projected: bool,
    recalled_memories: &'a [TimelineRecalledMemory],
}

fn build_reply_projection(args: ReplyProjectionArgs<'_>) -> TimelineProjectionEvent {
    let ReplyProjectionArgs {
        id,
        conversation_id,
        agent_session,
        sequence,
        turn_id,
        content,
        projected,
        recalled_memories,
    } = args;
    let limits = &timeline_contract().display_text_limits;
    let has_text = !content.trim().is_empty();
    let summary_text = single_line_summary(content, limits.summary);
    let markdown = truncate_timeline_text(content, limits.plan_text);
    let payload = TimelineDisplayPayload {
        role: TimelineRole::Reply,
        tone: TimelineTone::Settled,
        detail: String::new(),
        markdown,
        can_expand: false,
        can_retry: false,
        can_copy: has_text,
        can_branch: false,
        key_node: true,
        user_turn_index: None,
        recalled_memories: recalled_memories.to_vec(),
        used_principles: Vec::new(),
        attached_files: Vec::new(),
    };

    TimelineProjectionEvent {
        id: ProjectionEventId::new(id),
        conversation_id: conversation_id.clone(),
        agent_session: agent_session.clone(),
        sequence,
        turn_id,
        kind: String::from("assistant_message"),
        status: normalize_timeline_status("completed"),
        title: truncate_timeline_text("LiliaCode", limits.title),
        summary: (!summary_text.is_empty()).then_some(summary_text),
        payload: sanitize_timeline_payload(payload.to_json_value()),
        projected,
    }
}

struct StepProjectionArgs<'a> {
    id: String,
    conversation_id: &'a ConversationId,
    agent_session: &'a AgentSessionRef,
    sequence: u64,
    turn_id: Option<String>,
    kind: TimelineStepKind,
    raw_status: &'a str,
    tone: &'a str,
    detail: String,
    markdown: String,
    tool_name: Option<String>,
    call_id: Option<String>,
    subagent_id: Option<String>,
    projected: bool,
}

fn build_step_projection(args: StepProjectionArgs<'_>) -> TimelineProjectionEvent {
    let limits = &timeline_contract().display_text_limits;
    let contract_kind = args.kind.contract_kind();
    let has_body = !args.markdown.trim().is_empty();
    let can_expand = has_body && args.kind != TimelineStepKind::Error;

    let display = TimelineDisplayPayload {
        role: TimelineRole::Step(args.kind),
        tone: TimelineTone::from_key(args.tone),
        detail: args.detail.clone(),
        markdown: args.markdown,
        can_expand,
        can_retry: false,
        can_copy: has_body,
        can_branch: false,
        key_node: false,
        user_turn_index: None,
        recalled_memories: Vec::new(),
        used_principles: Vec::new(),
        attached_files: Vec::new(),
    };
    let mut payload = display.to_json_object();
    if let Some(tool) = args.tool_name {
        payload.insert(String::from("toolName"), json!(tool));
    }
    if let Some(call_id) = args.call_id {
        payload.insert(String::from("callId"), json!(call_id));
    }
    if let Some(subagent_id) = args.subagent_id {
        payload.insert(String::from("subagentId"), json!(subagent_id));
    }
    if let Some(action_kind) = timeline_action_kind_for_event(contract_kind) {
        payload.insert(String::from("actionKind"), json!(action_kind));
    }

    TimelineProjectionEvent {
        id: ProjectionEventId::new(args.id),
        conversation_id: args.conversation_id.clone(),
        agent_session: args.agent_session.clone(),
        sequence: args.sequence,
        turn_id: args.turn_id,
        kind: contract_kind.to_owned(),
        status: normalize_timeline_status(args.raw_status),
        title: truncate_timeline_text(args.kind.label(), limits.title),
        summary: (!args.detail.is_empty())
            .then(|| truncate_timeline_text(&args.detail, limits.summary)),
        payload: sanitize_timeline_payload(JsonValue::Object(payload)),
        projected: args.projected,
    }
}

fn build_principles_projection(
    conversation_id: &ConversationId,
    agent_session: &AgentSessionRef,
    sequence: u64,
    turn_id: &str,
    used: &[TimelineUsedPrinciple],
) -> TimelineProjectionEvent {
    let kind = TimelineStepKind::Principles;
    let display = TimelineDisplayPayload {
        role: TimelineRole::Step(kind),
        tone: TimelineTone::Settled,
        detail: String::new(),
        markdown: String::new(),
        can_expand: true,
        can_retry: false,
        can_copy: false,
        can_branch: false,
        key_node: false,
        user_turn_index: None,
        recalled_memories: Vec::new(),
        used_principles: used.to_vec(),
        attached_files: Vec::new(),
    };
    TimelineProjectionEvent {
        id: ProjectionEventId::new(format!("principles:{turn_id}")),
        conversation_id: conversation_id.clone(),
        agent_session: agent_session.clone(),
        sequence,
        turn_id: Some(turn_id.to_owned()),
        kind: kind.contract_kind().to_owned(),
        status: normalize_timeline_status("completed"),
        title: format!("使用了 {} 条设计原则", used.len()),
        summary: None,
        payload: sanitize_timeline_payload(display.to_json_value()),
        projected: true,
    }
}

fn project_assistant_group(
    conversation_id: &ConversationId,
    agent_session: &AgentSessionRef,
    group_idx: usize,
    items: &[TrajItemView<'_>],
    recalled_by_turn: Option<&std::collections::BTreeMap<String, Vec<TimelineRecalledMemory>>>,
    covered_reply: &mut HashMap<String, usize>,
    alloc_seq: &mut impl FnMut(Option<u64>) -> u64,
) -> Vec<TimelineProjectionEvent> {
    let non_empty: Vec<(usize, &TrajItemView<'_>)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| !item.summary.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return Vec::new();
    }

    // Deduplicate streaming delta chunks when the final consolidated item matches their concatenation.
    if non_empty.len() > 1 {
        let last = non_empty[non_empty.len() - 1];
        let delta_concat: String = non_empty[..non_empty.len() - 1]
            .iter()
            .map(|(_, item)| item.summary)
            .collect();
        if delta_concat.trim() == last.1.summary.trim() {
            let trimmed = last.1.summary.trim().to_owned();
            *covered_reply.entry(trimmed).or_default() += 1;
            let id = stable_item_id("reply", group_idx, last.0, last.1);
            let seq = alloc_seq(last.1.sequence);
            let recalled = last
                .1
                .turn_id
                .and_then(|tid| recalled_by_turn.and_then(|m| m.get(tid)))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            return vec![build_reply_projection(ReplyProjectionArgs {
                id,
                conversation_id,
                agent_session,
                sequence: seq,
                turn_id: last.1.turn_id.map(str::to_owned),
                content: last.1.summary,
                projected: true,
                recalled_memories: recalled,
            })];
        }
    }

    non_empty
        .into_iter()
        .map(|(item_idx, item)| {
            let trimmed = item.summary.trim().to_owned();
            *covered_reply.entry(trimmed).or_default() += 1;
            let id = stable_item_id("reply", group_idx, item_idx, item);
            let seq = alloc_seq(item.sequence);
            let recalled = item
                .turn_id
                .and_then(|tid| recalled_by_turn.and_then(|m| m.get(tid)))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            build_reply_projection(ReplyProjectionArgs {
                id,
                conversation_id,
                agent_session,
                sequence: seq,
                turn_id: item.turn_id.map(str::to_owned),
                content: item.summary,
                projected: true,
                recalled_memories: recalled,
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn project_process_group(
    conversation_id: &ConversationId,
    agent_session: &AgentSessionRef,
    group_idx: usize,
    source_kind: &str,
    source_id: Option<&str>,
    items: &[TrajItemView<'_>],
    pending_action_ids: &HashSet<&str>,
    approvals_not_run: &BTreeSet<u64>,
    settled_turns: &HashSet<&str>,
    interrupted_turns: &HashSet<&str>,
    tool_citations_by_call: &HashMap<String, String>,
    alloc_seq: &mut impl FnMut(Option<u64>) -> u64,
) -> Vec<TimelineProjectionEvent> {
    let mut merged: Vec<(usize, &TrajItemView<'_>, Option<&TrajItemView<'_>>)> = Vec::new();
    let mut call_index_by_id: HashMap<&str, usize> = HashMap::new();

    for (item_idx, item) in items.iter().enumerate() {
        if let Some(call_id) = item.call_id.filter(|id| !id.is_empty())
            && matches!(source_kind, "tool" | "tool_call" | "tool_result")
        {
            if let Some(&existing_idx) = call_index_by_id.get(call_id) {
                merged[existing_idx].2 = Some(item);
                continue;
            }
            call_index_by_id.insert(call_id, merged.len());
        }
        merged.push((item_idx, item, None));
    }

    let mut out = Vec::with_capacity(merged.len());
    for (item_idx, first, second) in merged {
        let inferred_tool = extract_tool_hint(source_kind, first.summary, first.call_id);
        let (raw_status, tone) = infer_step_status(
            source_kind,
            first,
            second,
            pending_action_ids,
            approvals_not_run,
            settled_turns,
            interrupted_turns,
        );
        let kind = TimelineStepKind::classify(source_kind, inferred_tool.as_deref(), raw_status);
        let id = stable_item_id("step", group_idx, item_idx, first);
        let seq = alloc_seq(second.and_then(|s| s.sequence).or(first.sequence));
        let turn_id = second
            .and_then(|s| s.turn_id)
            .or(first.turn_id)
            .map(str::to_owned);

        let (detail, mut markdown) = build_step_detail_and_markdown(
            kind,
            source_kind,
            source_id,
            first,
            second,
            inferred_tool.as_deref(),
        );
        if let Some(cid) = first.call_id
            && let Some(citations_md) = tool_citations_by_call.get(cid)
        {
            if markdown.is_empty() {
                markdown = citations_md.clone();
            } else {
                markdown.push_str("\n\n");
                markdown.push_str(citations_md);
            }
            markdown =
                truncate_timeline_text(&markdown, timeline_contract().display_text_limits.detail);
        }
        out.push(build_step_projection(StepProjectionArgs {
            id,
            conversation_id,
            agent_session,
            sequence: seq,
            turn_id,
            kind,
            raw_status,
            tone,
            detail,
            markdown,
            tool_name: inferred_tool,
            call_id: first.call_id.map(str::to_owned),
            subagent_id: first.subagent_id.map(str::to_owned),
            projected: true,
        }));
    }
    out
}

/// What each approval that `session` asked for was about, by the sequence of its event.
pub(crate) fn approval_lines(
    engine: &LiliaAgentEngine,
    session: &AgentSession,
) -> BTreeMap<u64, String> {
    let asked = || {
        let events = session.events.iter().enumerate();
        events.filter_map(|(index, envelope)| match &envelope.event {
            AgentEvent::ApprovalRequest { request } => Some((index, envelope.sequence, request)),
            _ => None,
        })
    };
    if asked().next().is_none() {
        return BTreeMap::new();
    }
    let sent: Vec<_> = session.messages.iter().flat_map(calls_to_approve).collect();
    asked()
        .map(|(index, sequence, request)| {
            let later = &session.events[index + 1..];
            let input = started_input(later, &request.turn_id, &request.action_id)
                .cloned()
                .or_else(|| {
                    let (session_id, turn_id) = (&session.session_id, &request.turn_id);
                    let judged = engine.judged_calls();
                    judged.input_of(session_id, turn_id, &request.action_id)
                })
                .or_else(|| {
                    let is_same = |known: &PermissionRequest| {
                        known.turn_id == request.turn_id
                            && known.action_id == request.action_id
                            && known.version == request.version
                    };
                    sent.iter()
                        .find(|(known, _)| is_same(known))
                        .and_then(|(_, input)| input.clone())
                });
            let line = approval_line(engine.task_tools(), request, input.as_ref());
            (sequence, line)
        })
        .collect()
}

/// The input that a call ran with, if it ran. A call id may come back within a turn.
pub(crate) fn started_input<'a>(
    later: &'a [AgentEventEnvelope],
    asked_turn: &str,
    asked_call: &str,
) -> Option<&'a JsonValue> {
    let is_same = |turn_id: &str, call_id: &str| turn_id == asked_turn && call_id == asked_call;
    later.iter().find_map(|envelope| match &envelope.event {
        AgentEvent::ToolCallStarted {
            turn_id,
            call_id,
            input,
            ..
        } if is_same(turn_id, call_id) => Some(Some(input)),
        AgentEvent::ToolCallCompleted {
            turn_id, call_id, ..
        }
        | AgentEvent::ToolResult {
            turn_id, call_id, ..
        } if is_same(turn_id, call_id) => Some(None),
        AgentEvent::ApprovalRequest { request }
            if is_same(&request.turn_id, &request.action_id) =>
        {
            Some(None)
        }
        _ => None,
    })?
}

/// The question for a change of a task, otherwise the words of a tool step.
pub(crate) fn approval_line(
    tools: Option<&TaskTools>,
    request: &PermissionRequest,
    input: Option<&JsonValue>,
) -> String {
    if let (Some(tools), Some(input)) = (tools, input)
        && let Ok(Some(described)) = describe_approval(tools, request, input)
    {
        return described.title;
    }
    tool_line(&request.tool, input)
}

pub(crate) fn tool_line(tool: &str, input: Option<&JsonValue>) -> String {
    let subject = input.and_then(|input| {
        let (command, paths) = extract_command_and_paths_from_args(input);
        let field = |key: &&str| Some(input.get(key)?.as_str()?.to_owned());
        command
            .filter(|command| !command.is_empty())
            .or_else(|| paths.into_iter().next())
            .or_else(|| ["query", "url", "pattern"].iter().find_map(field))
    });
    let subject = subject.unwrap_or_else(|| tool.to_owned());
    let subject: Vec<&str> = subject
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let subject = subject.join(" ⏎ ");
    let label = TimelineStepKind::from_tool(tool).label();
    single_line_summary(
        &format!("{label} {}", show_hidden_characters(&subject)),
        timeline_contract().display_text_limits.summary,
    )
}

fn extract_tool_hint(source_kind: &str, summary: &str, call_id: Option<&str>) -> Option<String> {
    if !matches!(
        source_kind,
        "tool" | "tool_call" | "tool_result" | "ptc" | "creator" | "coding"
    ) {
        return None;
    }
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return call_id.map(str::to_owned);
    }
    let head = trimmed
        .split(['(', ' ', '\n', ':'])
        .next()
        .unwrap_or(trimmed)
        .trim();
    if !head.is_empty() {
        Some(head.to_owned())
    } else {
        Some(trimmed.to_owned())
    }
}

fn infer_step_status(
    source_kind: &str,
    first: &TrajItemView<'_>,
    second: Option<&TrajItemView<'_>>,
    pending_action_ids: &HashSet<&str>,
    approvals_not_run: &BTreeSet<u64>,
    settled_turns: &HashSet<&str>,
    interrupted_turns: &HashSet<&str>,
) -> (&'static str, &'static str) {
    if matches!(source_kind, "error" | "failed") {
        return ("failed", "failed");
    }
    if source_kind == "cancelled" {
        return ("cancelled", "failed");
    }
    if matches!(source_kind, "approval" | "interaction" | "ask_user")
        && first
            .call_id
            .is_some_and(|id| pending_action_ids.contains(id))
    {
        return ("pending", "waiting");
    }
    if source_kind == "approval" {
        // Its text is that of the call and says nothing about the outcome.
        let did_not_run = first
            .sequence
            .is_some_and(|sequence| approvals_not_run.contains(&sequence));
        return (if did_not_run { "info" } else { "completed" }, "settled");
    }
    let active_summary = second.map(|s| s.summary).unwrap_or(first.summary);
    let lower = active_summary.to_ascii_lowercase();
    if lower.contains("failed") || lower.starts_with("error:") {
        ("failed", "failed")
    } else if lower.contains("cancelled") || lower.contains("interrupted") {
        ("cancelled", "failed")
    } else if matches!(source_kind, "tool" | "tool_call")
        && second.is_none()
        && first.call_id.is_some()
        && !first.turn_id.is_some_and(|tid| settled_turns.contains(tid))
        && first
            .summary
            .contains(&format!("({})", first.call_id.unwrap_or_default()))
    {
        ("running", "running")
    } else if matches!(source_kind, "tool" | "tool_call")
        && second.is_none()
        && first
            .turn_id
            .is_some_and(|tid| interrupted_turns.contains(tid))
        && first.call_id.is_some()
        && first
            .summary
            .contains(&format!("({})", first.call_id.unwrap_or_default()))
    {
        ("cancelled", "failed")
    } else {
        ("completed", "settled")
    }
}

fn build_step_detail_and_markdown(
    kind: TimelineStepKind,
    source_kind: &str,
    source_id: Option<&str>,
    first: &TrajItemView<'_>,
    second: Option<&TrajItemView<'_>>,
    tool_hint: Option<&str>,
) -> (String, String) {
    let limits = &timeline_contract().display_text_limits;
    let primary = second
        .map(|s| s.summary.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| first.summary.trim());

    let detail_raw = if source_kind == "compaction" {
        String::from("已压缩早期对话上下文")
    } else if let Some(src) =
        source_id.filter(|s| !s.is_empty() && kind == TimelineStepKind::Context)
    {
        if primary.is_empty() {
            src.to_owned()
        } else {
            format!("{src} · {primary}")
        }
    } else if primary.is_empty() {
        first.turn_id.unwrap_or_default().to_owned()
    } else {
        primary.to_owned()
    };

    let detail = single_line_summary(&detail_raw, limits.tiny);

    let markdown_raw = if kind == TimelineStepKind::Error {
        if primary.is_empty() {
            detail.clone()
        } else {
            primary.to_owned()
        }
    } else if let Some(done) = second {
        let call_line = first.summary.trim();
        let done_text = done.summary.trim();
        if done_text.is_empty() {
            call_line.to_owned()
        } else if call_line.is_empty() || call_line == done_text {
            if done_text.contains('\n') || done_text.chars().count() > limits.tiny {
                done_text.to_owned()
            } else {
                String::new()
            }
        } else if let Some(tool) = tool_hint.filter(|t| !t.is_empty()) {
            format!("`{tool}`\n\n{done_text}")
        } else {
            format!("{call_line}\n\n{done_text}")
        }
    } else if primary.contains('\n') || primary.chars().count() > limits.tiny || source_id.is_some()
    {
        primary.to_owned()
    } else if let Some(sub_id) = first.subagent_id.filter(|s| !s.is_empty()) {
        format!("子代理 `{sub_id}`\n\n{primary}")
    } else {
        String::new()
    };

    let markdown = if markdown_raw.is_empty() {
        String::new()
    } else {
        truncate_timeline_text(&markdown_raw, limits.detail)
    };
    (detail, markdown)
}

fn effective_message_content(message: &AgentMessage) -> String {
    if !message.content.trim().is_empty() {
        return message.content.clone();
    }
    if let Some(name) = &message.name {
        return name.clone();
    }
    if !message.parts.is_empty() {
        return format!("{} part(s)", message.parts.len());
    }
    String::new()
}

fn collect_tool_citations_by_call(messages: &[AgentMessage]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for msg in messages {
        if msg.role != AgentRole::Tool {
            continue;
        }
        let Some(call_id) = msg
            .metadata
            .as_ref()
            .and_then(|m| m.get("call_id"))
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<JsonValue>(msg.content.trim()) else {
            continue;
        };
        let Some(citations) = val.get("citations").and_then(JsonValue::as_array) else {
            continue;
        };
        let mut lines = Vec::new();
        for c in citations.iter().take(6) {
            let Some(url) = c
                .get("url")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            else {
                continue;
            };
            let title = c
                .get("title")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or(url)
                .replace(['[', ']', '\r', '\n'], " ");
            let snippet = c
                .get("snippet")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!(" — {}", truncate_timeline_text(s, 120)))
                .unwrap_or_default();
            lines.push(format!("- [{title}]({url}){snippet}"));
        }
        if !lines.is_empty() {
            map.insert(
                call_id.to_owned(),
                format!("引用来源：\n{}", lines.join("\n")),
            );
        }
    }
    map
}

fn single_line_summary(text: &str, max_chars: usize) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let normalized: String = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_timeline_text(&normalized, max_chars)
}

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::{
        AgentEvent, AgentEventEnvelope, AgentEventMeta, ContextProvenance,
    };

    use super::*;

    #[test]
    fn projects_trajectory_and_merges_tool_calls_to_contract_events() {
        let conversation_id = ConversationId::new("task-1").unwrap();
        let session = AgentSessionRef::new("sess-1").unwrap();
        let events = vec![
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 1,
                meta: AgentEventMeta::new("e1", "test"),
                event: AgentEvent::UserMessage {
                    turn_id: "t1".into(),
                    content: "Check files".into(),
                    metadata: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 2,
                meta: AgentEventMeta::new("e2", "test"),
                event: AgentEvent::ContextInjected {
                    turn_id: "t1".into(),
                    text: "workspace rules".into(),
                    provenance: ContextProvenance::new("p", "workspace", "AGENTS.md", "1"),
                    placement: mutsuki_agent_contracts::ContextInjectionPlacement::Prefix,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 3,
                meta: AgentEventMeta::new("e3", "test"),
                event: AgentEvent::ToolCall {
                    turn_id: "t1".into(),
                    call_id: "c1".into(),
                    name: "read_file".into(),
                    input: json!({"path": "Cargo.toml"}),
                },
            },
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 4,
                meta: AgentEventMeta::new("e4", "test"),
                event: AgentEvent::ToolResult {
                    turn_id: "t1".into(),
                    call_id: "c1".into(),
                    summary: "read_file ok".into(),
                    details: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-1".into(),
                sequence: 5,
                meta: AgentEventMeta::new("e5", "test"),
                event: AgentEvent::FinalResponse {
                    turn_id: "t1".into(),
                    summary: "Done".into(),
                    result: None,
                },
            },
        ];

        let view = LiliaTrajectoryView::from_events("sess-1", &events);
        let messages = vec![
            AgentMessage::user("Check files"),
            AgentMessage::assistant("Done"),
        ];
        let projected = project_trajectory_to_timeline_events(
            &conversation_id,
            &session,
            &messages,
            Some(&view),
        );

        assert_eq!(projected.len(), 4);
        assert_eq!(projected[0].kind, "user_message");
        assert_eq!(projected[0].status, "success");
        assert_eq!(projected[0].payload["userTurnIndex"], 0);
        assert_eq!(projected[1].kind, "context");
        assert_eq!(projected[2].kind, "file_read");
        assert_eq!(projected[2].status, "success");
        assert_eq!(projected[2].payload["callId"], "c1");
        assert_eq!(projected[3].kind, "assistant_message");
        assert_eq!(projected[3].payload["userTurnIndex"], 0);
    }

    #[test]
    fn projects_fallback_messages_when_trajectory_is_absent() {
        let conversation_id = ConversationId::new("task-2").unwrap();
        let session = AgentSessionRef::new("sess-2").unwrap();
        let messages = vec![
            AgentMessage::user("Hello"),
            AgentMessage::assistant("Hi there"),
        ];
        let projected =
            project_trajectory_to_timeline_events(&conversation_id, &session, &messages, None);
        assert_eq!(projected.len(), 2);
        assert!(!projected[0].projected);
        assert_eq!(projected[0].kind, "user_message");
        assert_eq!(projected[1].kind, "assistant_message");
    }

    #[test]
    fn projects_recalled_memories_from_memory_context_injection() {
        let conversation_id = ConversationId::new("task-mem").unwrap();
        let session = AgentSessionRef::new("sess-mem").unwrap();
        let events = vec![
            AgentEventEnvelope {
                session_id: "sess-mem".into(),
                sequence: 1,
                meta: AgentEventMeta::new("e1", "test"),
                event: AgentEvent::UserMessage {
                    turn_id: "t1".into(),
                    content: "Check WAL settings".into(),
                    metadata: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-mem".into(),
                sequence: 2,
                meta: AgentEventMeta::new("e2", "test"),
                event: AgentEvent::ContextInjected {
                    turn_id: "t1".into(),
                    text: "Relevant saved memories:\n- [project] SQLite WAL: Enable synchronous NORMAL".into(),
                    provenance: ContextProvenance::new(
                        "lilia.context.memory",
                        "memory",
                        "mem-1",
                        "1",
                    ),
                    placement: mutsuki_agent_contracts::ContextInjectionPlacement::Trailing,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-mem".into(),
                sequence: 3,
                meta: AgentEventMeta::new("e3", "test"),
                event: AgentEvent::FinalResponse {
                    turn_id: "t1".into(),
                    summary: "WAL is configured.".into(),
                    result: None,
                },
            },
        ];
        let view = LiliaTrajectoryView::from_events("sess-mem", &events);
        let projected = project_trajectory_to_timeline_events(
            &conversation_id,
            &session,
            &[
                AgentMessage::user("Check WAL settings"),
                AgentMessage::assistant("WAL is configured."),
            ],
            Some(&view),
        );
        let reply = projected
            .iter()
            .find(|e| e.kind == "assistant_message")
            .expect("reply event");
        assert_eq!(
            reply.payload["recalledMemories"],
            json!([{ "scope": "project", "title": "SQLite WAL" }])
        );
    }

    #[test]
    fn filters_internal_context_assembly_and_keeps_chronological_thinking_order() {
        let conversation_id = ConversationId::new("task-chrono").unwrap();
        let session = AgentSessionRef::new("sess-chrono").unwrap();
        let events = vec![
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 1,
                meta: AgentEventMeta::new("e1", "test").with_turn("t1"),
                event: AgentEvent::ContextInjected {
                    turn_id: "t1".into(),
                    text: "system persona".into(),
                    provenance: ContextProvenance::new(
                        "mutsuki.agent.context.conversation",
                        "persona",
                        "builtin.000.core",
                        "0",
                    ),
                    placement: mutsuki_agent_contracts::ContextInjectionPlacement::Prefix,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 2,
                meta: AgentEventMeta::new("e2", "test").with_turn("t1"),
                event: AgentEvent::ContextInjected {
                    turn_id: "t1".into(),
                    text: "workspace tree".into(),
                    provenance: ContextProvenance::new(
                        "lilia.context.workspace_tree",
                        "context_provider",
                        "lilia.context.workspace_tree",
                        "0",
                    ),
                    placement: mutsuki_agent_contracts::ContextInjectionPlacement::Trailing,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 3,
                meta: AgentEventMeta::new("e3", "test").with_turn("t1"),
                event: AgentEvent::ContextInjected {
                    turn_id: "t1".into(),
                    text: "prompt fragment".into(),
                    provenance: ContextProvenance::new("rules", "prompt", "rules.1", "0"),
                    placement: mutsuki_agent_contracts::ContextInjectionPlacement::Trailing,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 4,
                meta: AgentEventMeta::new("e4", "test").with_turn("t1"),
                event: AgentEvent::UserMessage {
                    turn_id: "t1".into(),
                    content: "Check Cargo.toml".into(),
                    metadata: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 5,
                meta: AgentEventMeta::new("e5", "test").with_turn("t1"),
                event: AgentEvent::ReasoningDelta {
                    turn_id: "t1".into(),
                    text: "First thought".into(),
                },
            },
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 6,
                meta: AgentEventMeta::new("e6", "test").with_turn("t1"),
                event: AgentEvent::ToolCall {
                    turn_id: "t1".into(),
                    call_id: "c1".into(),
                    name: "read_file".into(),
                    input: json!({ "path": "Cargo.toml" }),
                },
            },
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 7,
                meta: AgentEventMeta::new("e7", "test").with_turn("t1"),
                event: AgentEvent::ToolResult {
                    turn_id: "t1".into(),
                    call_id: "c1".into(),
                    summary: "read Cargo.toml".into(),
                    details: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 8,
                meta: AgentEventMeta::new("e8", "test").with_turn("t1"),
                event: AgentEvent::ReasoningDelta {
                    turn_id: "t1".into(),
                    text: "Second thought".into(),
                },
            },
            AgentEventEnvelope {
                session_id: "sess-chrono".into(),
                sequence: 9,
                meta: AgentEventMeta::new("e9", "test").with_turn("t1"),
                event: AgentEvent::FinalResponse {
                    turn_id: "t1".into(),
                    summary: "All good.".into(),
                    result: None,
                },
            },
        ];

        let view = LiliaTrajectoryView::from_events("sess-chrono", &events);
        let projected = project_trajectory_to_timeline_events(
            &conversation_id,
            &session,
            &[
                AgentMessage::user("Check Cargo.toml"),
                AgentMessage::assistant("All good."),
            ],
            Some(&view),
        );
        let kinds: Vec<&str> = projected.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec![
                "user_message",
                "thinking",
                "file_read",
                "thinking",
                "assistant_message",
            ]
        );
    }

    #[test]
    fn keeps_attachment_only_user_message_before_thinking_and_reply() {
        let conversation_id = ConversationId::new("task-attach").unwrap();
        let session = AgentSessionRef::new("sess-attach").unwrap();
        let events = vec![
            AgentEventEnvelope {
                session_id: "sess-attach".into(),
                sequence: 1,
                meta: AgentEventMeta::new("e1", "test").with_turn("t1"),
                event: AgentEvent::UserMessage {
                    turn_id: "t1".into(),
                    content: String::new(),
                    metadata: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-attach".into(),
                sequence: 2,
                meta: AgentEventMeta::new("e2", "test").with_turn("t1"),
                event: AgentEvent::ReasoningDelta {
                    turn_id: "t1".into(),
                    text: "Inspecting attached image".into(),
                },
            },
            AgentEventEnvelope {
                session_id: "sess-attach".into(),
                sequence: 3,
                meta: AgentEventMeta::new("e3", "test").with_turn("t1"),
                event: AgentEvent::FinalResponse {
                    turn_id: "t1".into(),
                    summary: "Done inspecting.".into(),
                    result: None,
                },
            },
        ];
        let view = LiliaTrajectoryView::from_events("sess-attach", &events);
        let messages = vec![
            AgentMessage::user("").with_parts(vec![
                mutsuki_agent_contracts::AgentContentPart::Text {
                    text: "image".into(),
                },
            ]),
            AgentMessage::assistant("Done inspecting."),
        ];
        let projected = project_trajectory_to_timeline_events(
            &conversation_id,
            &session,
            &messages,
            Some(&view),
        );
        let kinds: Vec<&str> = projected.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, vec!["user_message", "thinking", "assistant_message"]);
    }

    #[test]
    fn hoists_same_turn_user_message_before_pre_turn_visible_context_without_moving_compaction() {
        let conversation_id = ConversationId::new("task-hoist").unwrap();
        let session = AgentSessionRef::new("sess-hoist").unwrap();
        let events = vec![
            AgentEventEnvelope {
                session_id: "sess-hoist".into(),
                sequence: 1,
                meta: AgentEventMeta::new("e0", "test").with_turn("compact-origin"),
                event: AgentEvent::ContextInjected {
                    turn_id: "compact-origin".into(),
                    text: "Earlier summary".into(),
                    provenance: ContextProvenance::new(
                        "lilia.compaction",
                        "compaction",
                        "sess-prev",
                        "2",
                    ),
                    placement: mutsuki_agent_contracts::ContextInjectionPlacement::Prefix,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-hoist".into(),
                sequence: 2,
                meta: AgentEventMeta::new("e1", "test").with_turn("t1"),
                event: AgentEvent::ContextInjected {
                    turn_id: "t1".into(),
                    text: "workspace rules".into(),
                    provenance: ContextProvenance::new("p", "workspace", "AGENTS.md", "1"),
                    placement: mutsuki_agent_contracts::ContextInjectionPlacement::Prefix,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-hoist".into(),
                sequence: 3,
                meta: AgentEventMeta::new("e2", "test").with_turn("t1"),
                event: AgentEvent::UserMessage {
                    turn_id: "t1".into(),
                    content: "Question".into(),
                    metadata: None,
                },
            },
            AgentEventEnvelope {
                session_id: "sess-hoist".into(),
                sequence: 4,
                meta: AgentEventMeta::new("e3", "test").with_turn("t1"),
                event: AgentEvent::ReasoningDelta {
                    turn_id: "t1".into(),
                    text: "Thinking".into(),
                },
            },
        ];
        let view = LiliaTrajectoryView::from_events("sess-hoist", &events);
        let projected = project_trajectory_to_timeline_events(
            &conversation_id,
            &session,
            &[AgentMessage::user("Question")],
            Some(&view),
        );
        let kinds: Vec<&str> = projected.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, vec!["note", "user_message", "context", "thinking"]);
        assert_eq!(projected[0].turn_id.as_deref(), Some("compact-origin"));
        assert_eq!(projected[1].turn_id.as_deref(), Some("t1"));
        assert_eq!(projected[2].turn_id.as_deref(), Some("t1"));
    }
}
