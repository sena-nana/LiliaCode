//! What the logs say about a subagent, so that a later start of the program can settle and continue
//! it.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use lilia_contracts::{
    SubagentContinueRefusal, SubagentEndCause, harness_subagent_lost_result,
    harness_subagent_not_run, harness_subagent_unknown_result,
};
use mutsuki_agent_contracts::{
    AgentEvent, AgentRole, AgentSession, AgentToolCall, AgentToolResultMetadata, AgentUsage,
    ResourceRef, SubAgentRunStatus,
};
use mutsuki_agent_sdk::session_resource_ref;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::LiliaPermissionMode;
use crate::subagent::{
    CHILD_SESSION_PREFIX, DEFAULT_ROLE, INTERRUPTED_CALL, SUBAGENT_PLUGIN_ID,
    SUBAGENT_SEND_MESSAGE_TOOL_NAME, SUBAGENT_SPAWN_TOOL_NAME, role_in_title,
};
use crate::timeline_projection::tool_line;

/// Next to the model in the metadata of the message that starts a subagent.
pub(crate) const SUBAGENT_RUN_META: &str = "subagent_run";
const RESULT_DELIVERED: &str = "subagent_result_delivered";
const RUN_ENDED: &str = "subagent_run_ended ";
const END_CAUSE_KIND: &str = "lilia.subagent.end";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DefinitionSource {
    /// A file of the user or the project.
    Custom,
    Builtin,
    /// The role is only a name.
    Unnamed,
}

/// How a subagent was started. Written before it asks the model for the first time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SubagentRun {
    pub parent_session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_call: Option<String>,
    /// The conversation, or the parent session if that belongs to none.
    pub owner: String,
    /// Whose run started it, `None` for a turn of the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<String>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub definition: DefinitionSource,
    pub tools: Vec<String>,
    pub mode: LiliaPermissionMode,
    pub max_steps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    /// What the worktree was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
}

impl SubagentRun {
    pub(crate) fn of(session: &AgentSession) -> Option<Self> {
        session
            .events
            .iter()
            .rev()
            .find_map(|envelope| match &envelope.event {
                AgentEvent::UserMessage { metadata, .. } => Some(metadata.as_ref()),
                _ => None,
            })?
            .and_then(|metadata| Self::deserialize(metadata.get(SUBAGENT_RUN_META)?).ok())
    }
}

/// What a subagent is about and how far it got since it was started or continued last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentProgress {
    pub title: Option<String>,
    pub role: Option<String>,
    /// The answers of the model.
    pub steps: u32,
    /// `None` where older versions did not record it.
    pub max_steps: Option<u32>,
    pub tokens: u64,
    pub max_total_tokens: Option<u64>,
}

impl SubagentProgress {
    pub(crate) fn of(session: &AgentSession) -> Self {
        let run = SubagentRun::of(session);
        let mut progress = Self {
            role: session
                .title
                .as_deref()
                .and_then(role_in_title)
                .and_then(telling_role),
            title: run.as_ref().and_then(|run| run.title.clone()),
            max_steps: run.as_ref().map(|run| run.max_steps),
            max_total_tokens: run.and_then(|run| run.max_total_tokens),
            ..Self::default()
        };
        for envelope in &session.events {
            match &envelope.event {
                AgentEvent::UserMessage { .. } => (progress.steps, progress.tokens) = (0, 0),
                AgentEvent::Usage { usage, .. } => progress.note_answer(usage),
                _ => {}
            }
        }
        progress
    }

    pub(crate) fn note_answer(&mut self, usage: &AgentUsage) {
        self.steps += 1;
        self.tokens = self.tokens.saturating_add(usage.total_tokens);
    }
}

/// `None` for the one that a subagent has when nothing else was asked for.
pub(crate) fn telling_role(role: &str) -> Option<String> {
    (role != DEFAULT_ROLE).then(|| role.to_owned())
}

/// What the user sees of a subagent besides its status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentOverview {
    pub progress: SubagentProgress,
    /// Its worktree is there and nobody works in it.
    pub has_worktree: bool,
    /// The conversation was forked from the one where it can be stopped.
    pub is_of_other: bool,
    /// Why it cannot be continued, if it did not finish.
    pub refusal: Option<SubagentContinueRefusal>,
}

/// The details of a status that says how a subagent ended.
pub(crate) fn details_of(cause: SubagentEndCause) -> ResourceRef {
    let mut details = session_resource_ref(SUBAGENT_PLUGIN_ID, cause.as_str());
    details.ref_id = format!("{END_CAUSE_KIND}:{}", cause.as_str()).into();
    details.resource_id.kind_id = END_CAUSE_KIND.into();
    details.resource_kind = END_CAUSE_KIND.into();
    details.schema = format!("{END_CAUSE_KIND}.v1");
    details
}

pub(crate) fn cause_in(details: Option<&ResourceRef>) -> Option<SubagentEndCause> {
    let details = details.filter(|details| details.resource_kind == END_CAUSE_KIND)?;
    SubagentEndCause::parse(&details.resource_id.slot_id)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct FinalAnswer {
    pub summary: String,
    pub output: String,
    pub is_delivered: bool,
}

/// How the last run in a log ended without an answer. Written by the subagent itself, since its
/// parent hears of it only after its own turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RunEnd {
    pub cause: SubagentEndCause,
    pub summary: String,
    /// The worktree was removed, but there was nothing in it that is not in the commit it was made
    /// from.
    #[serde(default)]
    pub is_worktree_unchanged: bool,
}

impl RunEnd {
    pub(crate) fn of(session: &AgentSession) -> Option<Self> {
        for envelope in session.events.iter().rev() {
            match &envelope.event {
                AgentEvent::UserMessage { .. } => return None,
                AgentEvent::ContextStatus { status, .. } => {
                    if let Some(end) = status.strip_prefix(RUN_ENDED) {
                        return serde_json::from_str(end).ok();
                    }
                }
                _ => {}
            }
        }
        None
    }

    pub(crate) fn event(&self, session: &AgentSession) -> AgentEvent {
        let end = serde_json::to_string(self).unwrap_or_default();
        status_event(session, format!("{RUN_ENDED}{end}"))
    }
}

/// The last run in the log of a subagent that does not work.
#[derive(Clone, Default)]
pub(crate) struct EndedRun {
    pub run: Option<SubagentRun>,
    pub progress: SubagentProgress,
    pub is_worktree_unchanged: bool,
}

impl EndedRun {
    pub(crate) fn of(session: &AgentSession) -> Self {
        Self {
            run: SubagentRun::of(session),
            progress: SubagentProgress::of(session),
            is_worktree_unchanged: RunEnd::of(session).is_some_and(|end| end.is_worktree_unchanged),
        }
    }
}

/// What the log of a subagent says at startup.
#[derive(Serialize, Deserialize)]
pub(crate) struct SubagentLog {
    pub run: Option<SubagentRun>,
    /// `None` if it did not get that far.
    pub answer: Option<FinalAnswer>,
    pub end: Option<RunEnd>,
    pub last_event_ms: Option<i64>,
}

impl SubagentLog {
    pub(crate) fn of(session: &AgentSession) -> Self {
        let events = &session.events;
        let is_start = |event: &AgentEvent| matches!(event, AgentEvent::UserMessage { .. });
        let start = events
            .iter()
            .rposition(|envelope| is_start(&envelope.event));
        let last_run = &events[start.unwrap_or(events.len())..];
        let summary = last_run.iter().find_map(|envelope| match &envelope.event {
            AgentEvent::FinalResponse { summary, .. } => Some(summary.clone()),
            _ => None,
        });
        let last = events.last();
        let end = RunEnd::of(session);
        Self {
            run: SubagentRun::of(session),
            answer: summary
                .filter(|_| end.is_none())
                .map(|summary| FinalAnswer {
                    summary,
                    output: last_answer(session),
                    is_delivered: last_run.iter().any(|envelope| {
                        matches!(&envelope.event, AgentEvent::ContextStatus { status, .. }
                        if status == RESULT_DELIVERED)
                    }),
                }),
            end,
            last_event_ms: last
                .and_then(|envelope| i64::try_from(envelope.meta.timestamp_unix_ms).ok())
                .filter(|at| *at > 0),
        }
    }
}

fn last_answer(session: &AgentSession) -> String {
    let mut messages = session.messages.iter().rev();
    messages
        .find(|message| message.role == AgentRole::Assistant)
        .map(|message| message.content.trim().to_owned())
        .unwrap_or_default()
}

/// Marks that the result of the last run in the log was handed over. Whoever starts the program
/// again must not hand it over once more.
pub(crate) fn delivered(session: &AgentSession) -> AgentEvent {
    status_event(session, RESULT_DELIVERED.into())
}

fn status_event(session: &AgentSession, status: String) -> AgentEvent {
    let turn_id = session
        .events
        .iter()
        .rev()
        .find_map(|envelope| envelope.meta.turn_id.clone())
        .unwrap_or_default();
    AgentEvent::ContextStatus { turn_id, status }
}

/// Whether the conversation that is at `session_id` now still goes on from where `parent` started
/// the subagent. `look` tells of a session whether it names the subagent, and which ones it was
/// compacted from.
pub(crate) fn goes_on_from(
    session_id: &str,
    parent: &str,
    look: impl Fn(&str) -> Option<(bool, Vec<String>)>,
) -> bool {
    let mut next = vec![session_id.to_owned()];
    let mut seen = HashSet::new();
    while let Some(session_id) = next.pop() {
        if session_id == parent {
            return true;
        }
        if !seen.insert(session_id.clone()) {
            continue;
        }
        if let Some((names_it, compacted_from)) = look(&session_id) {
            if names_it {
                return true;
            }
            next.extend(compacted_from);
        }
    }
    false
}

/// The last status of a subagent in the log of its parent.
#[derive(Serialize, Deserialize)]
pub(crate) struct NamedSubagent {
    pub status: SubAgentRunStatus,
    pub summary: String,
    pub end_cause: Option<SubagentEndCause>,
    pub turn_id: String,
    /// When the log first named it. A fork copies the time.
    pub since_ms: u64,
}

/// Whether the agent of `session` was told the result of its subagent `id`, or that it is lost.
pub(crate) fn tells_result(session: &AgentSession, id: &str) -> bool {
    let start = format!("<subagent-result id=\"{id}\"");
    let lost = harness_subagent_lost_result();
    session.messages.iter().any(|message| match message.role {
        AgentRole::User => message.content.split(&start).skip(1).any(|report| {
            let report = report.split("</subagent-result>").next().unwrap_or(report);
            let head = report.lines().next().unwrap_or_default();
            head.contains("status=\"Completed\"") || report.contains(lost)
        }),
        // Only what a compaction copied is shortened; the log before it has the whole.
        AgentRole::Tool if message.content.contains(id) => {
            let output = serde_json::from_str::<Value>(&message.content).unwrap_or_default();
            let runs = ["finished", "runs"].map(|key| output[key].as_array());
            runs.into_iter().flatten().flatten().any(|run| {
                run["subagent_id"] == id && (run["status"] == "completed" || run["output"] == lost)
            })
        }
        _ => false,
    })
}

/// What a log says about the subagents of its session at startup, and about its own if it is one.
#[derive(Serialize, Deserialize)]
pub(crate) struct ScannedSubagents {
    pub named: BTreeMap<String, NamedSubagent>,
    pub own: Option<SubagentLog>,
    pub compacted_from: Vec<String>,
}

impl ScannedSubagents {
    pub(crate) fn of(session: &AgentSession) -> Self {
        let mut named = started_by_calls(session);
        for envelope in &session.events {
            let AgentEvent::SubAgentStatus { turn_id, status } = &envelope.event else {
                continue;
            };
            let known = named.get(&status.child_run_id);
            let since_ms = known.map_or(envelope.meta.timestamp_unix_ms, |known| known.since_ms);
            let now = NamedSubagent {
                status: status.status.clone(),
                summary: status.summary.clone(),
                end_cause: cause_in(status.details.as_ref()),
                turn_id: turn_id.clone(),
                since_ms,
            };
            named.insert(status.child_run_id.clone(), now);
        }
        let is_subagent = session.session_id.starts_with(CHILD_SESSION_PREFIX);
        Self {
            named,
            own: is_subagent.then(|| SubagentLog::of(session)),
            compacted_from: crate::compact::compacted_from(&session.events)
                .map(str::to_owned)
                .collect(),
        }
    }
}

/// The subagents in the results of the calls that started them. The program may have died before
/// the log got a status of them.
fn started_by_calls(session: &AgentSession) -> BTreeMap<String, NamedSubagent> {
    let calls = session.events.iter().filter_map(|envelope| {
        let AgentEvent::ToolCallStarted {
            turn_id,
            call_id,
            name,
            ..
        } = &envelope.event
        else {
            return None;
        };
        let starts = [SUBAGENT_SPAWN_TOOL_NAME, SUBAGENT_SEND_MESSAGE_TOOL_NAME];
        let starts = starts.contains(&name.as_str());
        starts.then_some((call_id.as_str(), (turn_id, envelope.meta.timestamp_unix_ms)))
    });
    let calls: BTreeMap<_, _> = calls.collect();
    let mut started = BTreeMap::new();
    if calls.is_empty() {
        return started;
    }
    for message in &session.messages {
        let result = message.metadata.as_ref();
        let result = result.filter(|_| message.role == AgentRole::Tool);
        let Some((turn_id, since_ms)) =
            result.and_then(|result| calls.get(result["call_id"].as_str()?))
        else {
            continue;
        };
        let output = serde_json::from_str::<Value>(&message.content).unwrap_or_default();
        let ids = output["subagent_ids"].as_array().into_iter().flatten();
        for id in ids
            .chain([&output["subagent_id"]])
            .filter_map(Value::as_str)
        {
            let queued = NamedSubagent {
                status: SubAgentRunStatus::Queued,
                summary: String::new(),
                end_cause: None,
                turn_id: (*turn_id).clone(),
                since_ms: *since_ms,
            };
            started.insert(id.to_owned(), queued);
        }
    }
    started
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentStepState {
    Running,
    Done,
    Failed,
    /// It may have run completely, partly or not at all.
    Unknown,
}

/// What a subagent said or did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentTranscriptEntry {
    Text(String),
    Step {
        text: String,
        state: SubagentStepState,
    },
}

/// The answers and tool calls in the log of a subagent, without what it was told.
pub(crate) fn transcript(session: &AgentSession, is_at_work: bool) -> Vec<SubagentTranscriptEntry> {
    let mut entries = Vec::new();
    let mut started = session
        .events
        .iter()
        .filter_map(|envelope| match &envelope.event {
            AgentEvent::ToolCallStarted {
                call_id,
                name,
                input,
                ..
            } => Some((call_id.as_str(), name.as_str(), input)),
            _ => None,
        })
        .peekable();
    // The step of each call that has no result yet, by its id.
    let mut open: BTreeMap<&str, usize> = BTreeMap::new();
    let open_state = match is_at_work {
        true => SubagentStepState::Running,
        false => SubagentStepState::Unknown,
    };
    for message in &session.messages {
        match message.role {
            AgentRole::Assistant => {
                let said = message.content.trim();
                if !said.is_empty() {
                    entries.push(SubagentTranscriptEntry::Text(said.to_owned()));
                }
                let calls = message.metadata.as_ref();
                let calls = calls.and_then(|metadata| metadata.get("tool_calls"));
                let calls = calls.and_then(|calls| Vec::<AgentToolCall>::deserialize(calls).ok());
                for call in calls.unwrap_or_default() {
                    let Some((id, name, input)) =
                        started.next_if(|(id, ..)| *id == call.call_id.as_str())
                    else {
                        break;
                    };
                    open.insert(id, entries.len());
                    entries.push(SubagentTranscriptEntry::Step {
                        text: tool_line(name, Some(input)),
                        state: open_state,
                    });
                }
            }
            AgentRole::Tool if message.content == harness_subagent_not_run() => {}
            AgentRole::Tool => {
                let result = message.metadata.as_ref();
                let result =
                    result.and_then(|result| AgentToolResultMetadata::deserialize(result).ok());
                let (call_id, is_error, error) = result.map_or_else(Default::default, |result| {
                    (result.call_id, result.is_error, result.error)
                });
                let is_missing = error.is_some_and(|error| error.code == INTERRUPTED_CALL);
                // Older versions did not store the calls with the answer.
                let begun = started.next_if(|(id, ..)| *id == call_id.as_str());
                let is_unknown = message.content.contains(harness_subagent_unknown_result());
                let state = if is_missing || is_unknown {
                    SubagentStepState::Unknown
                } else if is_error {
                    SubagentStepState::Failed
                } else {
                    SubagentStepState::Done
                };
                let count = found_in(&message.content);
                let count = count.map(|count| format!("，{count} 处结果"));
                if let Some(SubagentTranscriptEntry::Step { text, state: known }) = open
                    .remove(call_id.as_str())
                    .and_then(|index| entries.get_mut(index))
                {
                    text.push_str(&count.unwrap_or_default());
                    *known = state;
                } else if begun.is_some() || state != SubagentStepState::Unknown {
                    let name = message.name.as_deref().unwrap_or_default();
                    let line = tool_line(name, begun.map(|(.., input)| input));
                    entries.push(SubagentTranscriptEntry::Step {
                        text: line + &count.unwrap_or_default(),
                        state,
                    });
                }
            }
            AgentRole::User | AgentRole::System => {}
        }
    }
    entries
}

fn found_in(output: &str) -> Option<usize> {
    if !output.contains("\"matches\"") {
        return None;
    }
    let output: Value = serde_json::from_str(output).ok()?;
    let is_all = output.get("truncated").and_then(Value::as_bool) != Some(true);
    let matches = output.get("matches")?.as_array()?;
    is_all.then_some(matches.len())
}
