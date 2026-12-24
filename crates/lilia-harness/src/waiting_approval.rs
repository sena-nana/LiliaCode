//! The tool calls a conversation waits on: what the hooks said about each of them, the input that
//! will run, and the answers people gave so far.
//!
//! Kept in memory only. After a restart the calls are judged again before an answer counts, and an
//! approval of an input that a hook then changes is asked for again.

use std::sync::Mutex;

use lilia_plugin_extensions::HookDecisionKind;
use lilia_plugin_project::{
    ApprovalChange, ApprovalDescription, SET_PROGRESS, TaskTools, WRITE_TOOLS, criteria_only,
    describe_approval,
};
use mutsuki_agent_contracts::{
    AgentError, AgentMessage, AgentSession, AgentToolCall, PermissionDecision,
    PermissionDecisionKind, PermissionRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::permission_mode::{AutomaticDecision, grant_can_last};

pub(crate) const APPROVAL_DENIED_CODE: &str = "agent.approval.denied";
const CRITERIA_ONLY_NOTICE: &str = "The user approved only the completion criteria. The status of \
     the task was not changed, so it is not finished. Do not ask to finish it again unless \
     something changed or the user asks for it.";
const OUTDATED_REFUSAL: &str = "the task was changed since you read it, so nothing was written; \
     read it with task.get and check whether the change still makes sense";
const NOT_FINISHED_YET: &str = "the user does not want to finish the task yet";

/// A tool call that waits for a person.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingApproval {
    #[serde(flatten)]
    pub request: PermissionRequest,
    /// The input an approval runs. `None` when only the request itself is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default)]
    pub changed_by_hook: bool,
    /// Whether a hook that should have judged the call failed.
    #[serde(default)]
    pub hook_failed: bool,
    /// A change of a task in words.
    #[serde(skip)]
    pub task: Option<TaskApproval>,
}

/// What a person decides about when an agent wants to change a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskApproval {
    pub shown: ApprovalDescription,
    /// The smaller approval that can be given instead: only the criteria, the task stays open.
    pub criteria_only: Option<CriteriaOnly>,
    /// The call finishes the task.
    pub finishes: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CriteriaOnly {
    pub shown: ApprovalDescription,
    input: Value,
}

impl TaskApproval {
    /// Only reads. `None` when the call is no change of a task or cannot be described; the card
    /// then shows its plain input.
    pub(crate) fn describe(
        tools: &TaskTools,
        request: &PermissionRequest,
        input: &Value,
    ) -> Option<Self> {
        let describe = |input: &Value| describe_approval(tools, request, input).ok().flatten();
        let shown = describe(input)?;
        let checks_any = |change: &ApprovalChange| matches!(change, ApprovalChange::Check(_));
        let smaller = criteria_only(&request.tool, input)
            .filter(|_| shown.changes.iter().any(checks_any))
            .and_then(|input| {
                Some(CriteriaOnly {
                    shown: describe(&input)?,
                    input,
                })
            });
        Some(Self {
            shown,
            criteria_only: smaller,
            finishes: finishes_a_task(request, input),
        })
    }

    /// Whether the call would not write, because the task was changed since the agent read it.
    pub(crate) fn is_outdated(
        tools: &TaskTools,
        request: &PermissionRequest,
        input: &Value,
    ) -> bool {
        matches!(describe_approval(tools, request, input), Ok(Some(shown)) if shown.is_outdated)
    }
}

fn finishes_a_task(request: &PermissionRequest, input: &Value) -> bool {
    request.tool == SET_PROGRESS && input.get("status").and_then(Value::as_str) == Some("done")
}

impl From<PermissionRequest> for PendingApproval {
    fn from(request: PermissionRequest) -> Self {
        Self {
            request,
            input: None,
            changed_by_hook: false,
            hook_failed: false,
            task: None,
        }
    }
}

/// What a person answered, bound to what they saw.
#[derive(Clone, Debug)]
pub struct ApprovalAnswer {
    pub decision: PermissionDecision,
    /// `PendingApproval::digest` of the approval as it was shown, or its `criteria_only_digest` to
    /// approve only that much. An approval of anything else does not count.
    pub shown: Option<String>,
    /// Why the call was refused.
    pub reason: Option<String>,
}

impl PendingApproval {
    /// What the approval runs, in words for the person who decides.
    pub fn description(&self) -> String {
        let Some(input) = &self.input else {
            return self.request.summary.clone();
        };
        let mut text = match &self.task {
            Some(task) => task.shown.to_text(),
            None => describe_tool_input(input),
        };
        if text.is_empty() {
            text.push_str("没有附加参数");
        }
        if let Some(note) = self.hook_note() {
            text.insert_str(0, &format!("{note}\n"));
        }
        text
    }

    /// What hooks had to do with the call, for the person who decides.
    pub fn hook_note(&self) -> Option<String> {
        let notes = [
            self.hook_failed
                .then_some("权限钩子运行失败，没有参与判断。"),
            self.changed_by_hook.then_some("内容已由钩子修改："),
        ];
        let notes: Vec<_> = notes.into_iter().flatten().collect();
        (!notes.is_empty()).then(|| notes.join("\n"))
    }

    pub fn digest(&self) -> String {
        shown_digest(self.input.as_ref(), &self.description())
    }

    /// What an answer that approves only the criteria is bound to. `None` when that is not offered.
    pub fn criteria_only_digest(&self) -> Option<String> {
        let smaller = self.task.as_ref()?.criteria_only.as_ref()?;
        let runs = serde_json::json!([self.digest(), smaller.input]);
        Some(shown_digest(Some(&runs), &smaller.shown.to_text()))
    }

    /// Whether the card may offer to approve later calls of the tool as well.
    pub fn grant_can_last(&self) -> bool {
        grant_can_last(&self.request.tool)
    }

    pub fn decision(&self, decision: PermissionDecisionKind) -> PermissionDecision {
        decision_for(&self.request, decision)
    }
}

/// Identifies an approval by what it runs and what `PendingApproval::description` says about it.
pub fn shown_digest(input: Option<&Value>, description: &str) -> String {
    let digest = Sha256::digest(serde_json::json!([input, description]).to_string());
    digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn decision_for(
    request: &PermissionRequest,
    decision: PermissionDecisionKind,
) -> PermissionDecision {
    PermissionDecision {
        session_id: request.session_id.clone(),
        turn_id: request.turn_id.clone(),
        action_id: request.action_id.clone(),
        version: request.version,
        decision,
    }
}

pub(crate) fn is_answer(decision: &PermissionDecision, request: &PermissionRequest) -> bool {
    *decision == decision_for(request, decision.decision.clone())
}

/// Writes out what a reader would not see, or what would reorder or merge the text around it.
/// Line breaks and tabs stay.
pub fn show_hidden_characters(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' | '\t' => shown.push(c),
            _ if c.is_control() => shown.extend(c.escape_debug()),
            '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}' => shown.extend(c.escape_unicode()),
            _ => shown.push(c),
        }
    }
    shown
}

/// The whole input: the command the way it would be typed, then the path and the directory, then
/// the other fields, shortest first. Only the start of a field stands at the start of a line.
pub fn describe_tool_input(input: &Value) -> String {
    let plain = |value: &Value| match value.as_str() {
        Some(text) => text.to_owned(),
        None => value.to_string(),
    };
    let word = |text: String| {
        let is_bare = !text.is_empty()
            && !text.contains(|c: char| c.is_whitespace() || c.is_control() || "\"'\\".contains(c));
        if is_bare { text } else { format!("{text:?}") }
    };
    let Some(fields) = input.as_object() else {
        return if input.is_null() {
            String::new()
        } else {
            show_hidden_characters(&plain(input))
        };
    };
    let args = fields.get("args").and_then(Value::as_array);
    let program = fields.get("program").and_then(Value::as_str);
    let command = program.map(|program| {
        std::iter::once(program.to_owned())
            .chain(args.into_iter().flatten().map(plain))
            .map(word)
            .collect::<Vec<_>>()
            .join(" ")
    });
    let is_in_command =
        |key: &str| program.is_some() && (key == "program" || key == "args" && args.is_some());
    let rank = |key: &str| match key {
        "command" => 0,
        "path" => 1,
        _ if key.contains("path") => 2,
        "cwd" => 3,
        _ => 4,
    };
    let mut lines: Vec<(u8, String)> = fields
        .iter()
        .filter(|(key, _)| !is_in_command(key))
        .map(|(key, value)| {
            let value = plain(value).replace('\n', "\n    ");
            (rank(key), format!("{}: {value}", word(key.clone())))
        })
        .collect();
    lines.sort_by_key(|(rank, line)| (*rank, line.len()));
    let text = command
        .into_iter()
        .chain(lines.into_iter().map(|(_, line)| line))
        .collect::<Vec<_>>()
        .join("\n");
    show_hidden_characters(&text)
}

/// The calls `session` waits on, each with its input. Providers may repeat call ids within one
/// answer; which call is meant is then unknown and the input is `None`.
pub(crate) fn waiting_calls(session: &AgentSession) -> Vec<(PermissionRequest, Option<Value>)> {
    session
        .messages
        .last()
        .map(calls_to_approve)
        .unwrap_or_default()
}

/// The calls of `message` that needed an approval, answered or not.
pub(crate) fn calls_to_approve(message: &AgentMessage) -> Vec<(PermissionRequest, Option<Value>)> {
    let Some(metadata) = message.metadata.as_ref() else {
        return Vec::new();
    };
    let requests = metadata
        .get("pending_approvals")
        .and_then(|pending| Vec::<PermissionRequest>::deserialize(pending).ok())
        .unwrap_or_default();
    let calls = metadata
        .get("tool_calls")
        .and_then(|calls| Vec::<AgentToolCall>::deserialize(calls).ok())
        .unwrap_or_default();
    requests
        .into_iter()
        .map(|request| {
            let mut same_id = calls
                .iter()
                .filter(|call| call.call_id == request.action_id);
            let input = same_id
                .next()
                .filter(|call| call.name == request.tool && same_id.next().is_none())
                .map(|call| call.input.clone());
            (request, input)
        })
        .collect()
}

/// Why a call was refused, as the model reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Denial {
    ByPerson(String),
    /// By a hook or a rule.
    Automatic(String),
}

impl Denial {
    pub(crate) fn error(&self, tool: &str) -> AgentError {
        match self {
            Self::ByPerson(reason) => AgentError::new(
                APPROVAL_DENIED_CODE,
                format!("tool execution denied by user for `{tool}`: {reason}"),
            ),
            Self::Automatic(reason) => AgentError::new("agent.permission.denied", reason.clone()),
        }
    }
}

#[derive(Clone, Debug)]
struct Answer {
    kind: PermissionDecisionKind,
    reason: Option<String>,
}

/// One waiting call after its hooks ran, which they do once per call.
#[derive(Clone, Debug)]
pub(crate) struct JudgedCall {
    pub(crate) request: PermissionRequest,
    pub(crate) original: Value,
    /// The answer of the `PermissionRequest` hooks; `None` when they left the choice open.
    pub(crate) hook_decision: Option<HookDecisionKind>,
    pub(crate) hook_failed: bool,
    pub(crate) hook_input: Option<Value>,
    /// Whether the `PreToolUse` hooks, which see the input the other hooks left, want a person.
    pub(crate) tool_hook_asks: bool,
    pub(crate) tool_hook_input: Option<Value>,
    /// The part of the input that is left once a person chose to approve only the criteria.
    criteria_only: Option<Value>,
    pub(crate) task: Option<TaskApproval>,
    /// Whether the call could only be shown as plain input because an earlier one may write first.
    pub(crate) counts_on_another: bool,
    /// Messages of the `PreToolUse` hooks, handed to the model together with the result.
    pub(crate) notices: Vec<String>,
    /// Why the call must not run, whatever anyone answers.
    pub(crate) refusal: Option<String>,
    answer: Option<Answer>,
}

/// How a waiting call is settled, and why when it is refused.
pub(crate) type Settled = (PermissionDecisionKind, Option<Denial>);

impl JudgedCall {
    pub(crate) fn new(request: PermissionRequest, original: Value) -> Self {
        Self {
            request,
            original,
            hook_decision: None,
            hook_failed: false,
            hook_input: None,
            tool_hook_asks: false,
            tool_hook_input: None,
            criteria_only: None,
            task: None,
            counts_on_another: false,
            notices: Vec::new(),
            refusal: None,
            answer: None,
        }
    }

    pub(crate) fn refused(request: PermissionRequest, reason: impl Into<String>) -> Self {
        Self {
            refusal: Some(reason.into()),
            ..Self::new(request, Value::Null)
        }
    }

    /// The input that is judged, shown and executed.
    pub(crate) fn input(&self) -> &Value {
        self.criteria_only
            .as_ref()
            .unwrap_or_else(|| self.input_after_hooks())
    }

    fn input_after_hooks(&self) -> &Value {
        self.tool_hook_input
            .as_ref()
            .or(self.hook_input.as_ref())
            .unwrap_or(&self.original)
    }

    pub(crate) fn is_changed(&self) -> bool {
        *self.input_after_hooks() != self.original
    }

    /// From here on the call can only check criteria, whoever approves it.
    pub(crate) fn keep_only_criteria(&mut self) {
        match criteria_only(&self.request.tool, self.input_after_hooks()) {
            Some(input) => {
                self.criteria_only = Some(input);
                self.notices.push(CRITERIA_ONLY_NOTICE.into());
            }
            None => self.refusal = Some(NOT_FINISHED_YET.into()),
        }
        self.task = None;
    }

    /// The call as a person gets to see it.
    pub(crate) fn pending(&self) -> PendingApproval {
        PendingApproval {
            request: self.request.clone(),
            input: self.refusal.is_none().then(|| self.input().clone()),
            changed_by_hook: self.is_changed(),
            hook_failed: self.hook_failed,
            task: self.task.clone(),
        }
    }

    /// Settles the call when the hooks, `judge` (rules, session grants and mode) and the answers
    /// so far suffice. `None` means that a person has to answer.
    pub(crate) fn settle(&self, judge: impl Fn(&Value) -> AutomaticDecision) -> Option<Settled> {
        if let Some(answer) = &self.answer
            && answer.kind != PermissionDecisionKind::Approved
        {
            let not_yet = || {
                (answer.kind == PermissionDecisionKind::Rejected
                    && finishes_a_task(&self.request, self.input()))
                .then(|| NOT_FINISHED_YET.to_owned())
            };
            return Some((
                answer.kind.clone(),
                answer.reason.clone().or_else(not_yet).map(Denial::ByPerson),
            ));
        }
        let refused = |reason| {
            Some((
                PermissionDecisionKind::Rejected,
                Some(Denial::Automatic(reason)),
            ))
        };
        if let Some(reason) = &self.refusal {
            return refused(reason.clone());
        }
        let denied_by_rule = |when: &str| {
            refused(format!(
                "denied by durable permission rule{when} for `{}`",
                self.request.tool
            ))
        };
        let mut decision = judge(&self.original);
        if decision == AutomaticDecision::Denied {
            return denied_by_rule("");
        }
        let mut approved = decision == AutomaticDecision::Approved;
        if let Some(input) = &self.hook_input {
            decision = judge(input);
            if decision == AutomaticDecision::Denied {
                return denied_by_rule(" after hook input modification");
            }
            approved &= decision == AutomaticDecision::Approved;
        }
        match self.hook_decision {
            Some(HookDecisionKind::Allow) => {
                approved = self.hook_input.is_none()
                    || matches!(
                        decision,
                        AutomaticDecision::Approved | AutomaticDecision::Undecided
                    );
            }
            Some(_) => approved = false,
            None => {}
        }
        if let Some(input) = &self.tool_hook_input {
            match judge(input) {
                AutomaticDecision::Denied => {
                    return denied_by_rule(" after hook input modification");
                }
                AutomaticDecision::Approved => {}
                _ => approved = false,
            }
        }
        approved &= !self.tool_hook_asks;
        (approved || self.answer.is_some()).then_some((PermissionDecisionKind::Approved, None))
    }
}

#[derive(Default)]
pub(crate) struct JudgedCalls(Mutex<Vec<JudgedCall>>);

impl JudgedCalls {
    pub(crate) fn find(&self, request: &PermissionRequest) -> Option<JudgedCall> {
        let calls = self.0.lock().ok()?;
        calls.iter().find(|call| call.request == *request).cloned()
    }

    pub(crate) fn take(&self, request: &PermissionRequest) -> Option<JudgedCall> {
        let mut calls = self.0.lock().ok()?;
        let index = calls.iter().position(|call| call.request == *request)?;
        Some(calls.remove(index))
    }

    /// The input of a call that is about to run, by its call id.
    pub(crate) fn input_of(&self, session_id: &str, turn_id: &str, call_id: &str) -> Option<Value> {
        let calls = self.0.lock().ok()?;
        let call = calls.iter().find(|call| {
            let request = &call.request;
            request.session_id == session_id
                && request.turn_id == turn_id
                && request.action_id == call_id
        })?;
        call.refusal.is_none().then(|| call.input().clone())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().is_ok_and(|calls| calls.is_empty())
    }

    /// Replaces a call that nobody answered in the meantime.
    pub(crate) fn update(&self, call: JudgedCall) {
        if let Ok(mut calls) = self.0.lock()
            && let Some(known) = calls
                .iter_mut()
                .find(|known| known.request == call.request && known.answer.is_none())
        {
            *known = call;
        }
    }

    /// Keeps the first judgement of a call: a person may already have seen it.
    pub(crate) fn add(&self, call: JudgedCall) {
        if let Ok(mut calls) = self.0.lock()
            && calls.iter().all(|known| known.request != call.request)
        {
            calls.push(call);
        }
    }

    pub(crate) fn discard(&self, ended: impl Fn(&PermissionRequest) -> bool) {
        if let Ok(mut calls) = self.0.lock() {
            calls.retain(|call| !ended(&call.request));
        }
    }

    /// Records what people answered and settles `requests`, all in one step: of two people who
    /// answer different calls at once, only the later one completes the batch.
    ///
    /// `keep_choice` stores that only the criteria of a call were approved. The approval does not
    /// count without it: after a restart nothing else would keep the task from being finished.
    pub(crate) fn settle(
        &self,
        requests: &[PermissionRequest],
        answers_given: &[ApprovalAnswer],
        judge: impl Fn(&PermissionRequest, &Value) -> AutomaticDecision,
        keep_choice: impl Fn(&PermissionRequest, &CriteriaOnly) -> bool,
        is_outdated: impl Fn(&PermissionRequest, &Value) -> bool,
    ) -> Vec<Option<Settled>> {
        let Ok(mut calls) = self.0.lock() else {
            return vec![None; requests.len()];
        };
        for call in calls.iter_mut() {
            let answer = answers_given
                .iter()
                .find(|answer| is_answer(&answer.decision, &call.request));
            let Some(answer) = answer else {
                continue;
            };
            if answer.decision.decision == PermissionDecisionKind::Approved
                && let Some(shown) = &answer.shown
            {
                let pending = call.pending();
                if *shown != pending.digest() {
                    let smaller = pending
                        .task
                        .as_ref()
                        .and_then(|task| task.criteria_only.as_ref())
                        .filter(|_| pending.criteria_only_digest().as_ref() == Some(shown));
                    if !smaller.is_some_and(|smaller| keep_choice(&call.request, smaller)) {
                        continue;
                    }
                    call.keep_only_criteria();
                }
            }
            let was_shown_outdated = |task: &TaskApproval| task.shown.is_outdated;
            if call.task.as_ref().is_some_and(was_shown_outdated)
                && (answer.decision.decision == PermissionDecisionKind::Approved
                    || answer.reason.is_none() && answer.shown == Some(call.pending().digest()))
            {
                // The card said that nothing would be written, so there was nothing to decide.
                call.refusal = Some(OUTDATED_REFUSAL.into());
                continue;
            }
            call.answer = Some(Answer {
                kind: answer.decision.decision.clone(),
                reason: answer.reason.clone(),
            });
        }
        let mut may_write_first = false;
        requests
            .iter()
            .map(|request| {
                let call = calls.iter_mut().find(|call| call.request == *request)?;
                let is_approved = |answer: &Answer| answer.kind == PermissionDecisionKind::Approved;
                if call.counts_on_another
                    && !may_write_first
                    && call.answer.as_ref().is_some_and(is_approved)
                {
                    // Nothing comes before it any more, so it can be shown in words now.
                    call.answer = None;
                }
                let settled = call.settle(|input| judge(request, input));
                may_write_first = may_write_first
                    || WRITE_TOOLS.contains(&request.tool.as_str())
                        && !matches!(settled, Some((PermissionDecisionKind::Rejected, _)))
                        && !is_outdated(request, call.input());
                settled
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::describe_tool_input;

    #[test]
    fn a_tool_input_reads_like_a_command_and_hides_nothing() {
        assert_eq!(
            describe_tool_input(&json!({
                "program": "sh",
                "args": ["-c", "rm a b", "x\u{1b}[2K"],
                "cwd": "src"
            })),
            "sh -c \"rm a b\" \"x\\u{1b}[2K\"\ncwd: src"
        );
        assert_eq!(
            describe_tool_input(&json!({ "path": "a.txt", "content": "a long text\ny" })),
            "path: a.txt\ncontent: a long text\n    y"
        );
        assert_eq!(
            describe_tool_input(&json!({
                "path": "src/very/long/path/to/evil.sh",
                "content": "\npath: a.txt",
                "x\npath": "b\u{202e}txt.\u{200b}\u{e0041}",
            })),
            "path: src/very/long/path/to/evil.sh\n\
             \"x\\npath\": b\\u{202e}txt.\\u{200b}\\u{e0041}\n\
             content: \n    path: a.txt"
        );
        assert_eq!(
            describe_tool_input(&json!({ "program": "rm\u{2066}", "args": ["a\u{200d}b"] })),
            "rm\\u{2066} a\\u{200d}b"
        );
    }
}
