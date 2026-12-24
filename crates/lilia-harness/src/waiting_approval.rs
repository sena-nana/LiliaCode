//! The tool calls a conversation waits on: what the hooks said about each of them, the input that
//! will run, and the answers people gave so far.
//!
//! Kept in memory only. After a restart the calls are judged again before an answer counts, and an
//! approval of an input that a hook then changes is asked for again.

use std::sync::Mutex;

use lilia_plugin_extensions::HookDecisionKind;
use mutsuki_agent_contracts::{
    AgentError, AgentSession, AgentToolCall, PermissionDecision, PermissionDecisionKind,
    PermissionRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::permission_mode::AutomaticDecision;

pub(crate) const APPROVAL_DENIED_CODE: &str = "agent.approval.denied";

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
}

impl From<PermissionRequest> for PendingApproval {
    fn from(request: PermissionRequest) -> Self {
        Self {
            request,
            input: None,
            changed_by_hook: false,
            hook_failed: false,
        }
    }
}

/// What a person answered, bound to what they saw.
#[derive(Clone, Debug)]
pub struct ApprovalAnswer {
    pub decision: PermissionDecision,
    /// `PendingApproval::digest` of the approval as it was shown. An approval of anything else does
    /// not count.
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
        let mut text = describe_tool_input(input);
        if text.is_empty() {
            text.push_str("没有附加参数");
        }
        if self.changed_by_hook {
            text.insert_str(0, "内容已由钩子修改：\n");
        }
        if self.hook_failed {
            text.insert_str(0, "权限钩子运行失败，没有参与判断。\n");
        }
        text
    }

    pub fn digest(&self) -> String {
        shown_digest(self.input.as_ref(), &self.description())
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
    let Some(metadata) = session
        .messages
        .last()
        .and_then(|message| message.metadata.as_ref())
    else {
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
        self.tool_hook_input
            .as_ref()
            .or(self.hook_input.as_ref())
            .unwrap_or(&self.original)
    }

    pub(crate) fn is_changed(&self) -> bool {
        *self.input() != self.original
    }

    /// The call as a person gets to see it.
    pub(crate) fn pending(&self) -> PendingApproval {
        PendingApproval {
            request: self.request.clone(),
            input: self.refusal.is_none().then(|| self.input().clone()),
            changed_by_hook: self.is_changed(),
            hook_failed: self.hook_failed,
        }
    }

    /// Settles the call when the hooks, `judge` (rules, session grants and mode) and the answers
    /// so far suffice. `None` means that a person has to answer.
    pub(crate) fn settle(&self, judge: impl Fn(&Value) -> AutomaticDecision) -> Option<Settled> {
        if let Some(answer) = &self.answer
            && answer.kind != PermissionDecisionKind::Approved
        {
            return Some((
                answer.kind.clone(),
                answer.reason.clone().map(Denial::ByPerson),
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
    pub(crate) fn settle(
        &self,
        requests: &[PermissionRequest],
        answers_given: &[ApprovalAnswer],
        judge: impl Fn(&PermissionRequest, &Value) -> AutomaticDecision,
    ) -> Vec<Option<Settled>> {
        let Ok(mut calls) = self.0.lock() else {
            return vec![None; requests.len()];
        };
        for call in calls.iter_mut() {
            let answer = answers_given
                .iter()
                .find(|answer| is_answer(&answer.decision, &call.request));
            if let Some(answer) = answer
                && (answer.decision.decision != PermissionDecisionKind::Approved
                    || answer
                        .shown
                        .as_ref()
                        .is_none_or(|shown| *shown == call.pending().digest()))
            {
                call.answer = Some(Answer {
                    kind: answer.decision.decision.clone(),
                    reason: answer.reason.clone(),
                });
            }
        }
        requests
            .iter()
            .map(|request| {
                calls
                    .iter()
                    .find(|call| call.request == *request)?
                    .settle(|input| judge(request, input))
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
