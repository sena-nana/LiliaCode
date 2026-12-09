use std::collections::BTreeMap;

use mutsuki_agent_contracts::{
    AGENT_RUN_PROTOCOL, AgentEvent, AgentEventEnvelope, AgentToolDescriptor, AgentToolExecution,
    InteractionKind, InteractionRequest, InteractionResolution, ToolSideEffect,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const ASK_USER_TOOL_NAME: &str = "ask_user";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl AskUserOption {
    pub fn effective_value(&self) -> &str {
        self.value
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(self.label.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserQuestion {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<AskUserOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default = "default_allow_free_text")]
    pub allow_free_text: bool,
}

fn default_allow_free_text() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserForm {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub questions: Vec<AskUserQuestion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserAnswer {
    pub question_id: String,
    #[serde(default)]
    pub selected_options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserResponsePayload {
    pub answers: Vec<AskUserAnswer>,
}

/// Builds the Mutsuki [`AgentToolDescriptor`] for `ask_user` using
/// `AgentToolExecution::Interaction { interaction_kind: InteractionKind::Clarification }`.
pub fn ask_user_tool_descriptor() -> AgentToolDescriptor {
    let mut descriptor = AgentToolDescriptor::new(
        ASK_USER_TOOL_NAME,
        AGENT_RUN_PROTOCOL,
        "Ask the user one or more structured clarifying questions (reserve for high-cost ambiguity or cross-boundary architectural trade-offs, putting the recommended option first).",
    );
    descriptor.side_effect = ToolSideEffect::None;
    descriptor.requires_approval = false;
    descriptor.execution = AgentToolExecution::Interaction {
        interaction_kind: InteractionKind::Clarification,
    };
    descriptor.input_schema = json!({
        "type": "object",
        "required": ["questions"],
        "properties": {
            "prompt": {
                "type": "string",
                "description": "Optional overall context or heading shown above the questions."
            },
            "questions": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["id", "question"],
                    "properties": {
                        "id": {
                            "type": "string",
                            "description": "Stable identifier for this question."
                        },
                        "question": {
                            "type": "string",
                            "description": "Question text shown to the user."
                        },
                        "options": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["label"],
                                "properties": {
                                    "label": { "type": "string" },
                                    "description": { "type": "string" },
                                    "value": { "type": "string" }
                                }
                            }
                        },
                        "multi_select": {
                            "type": "boolean",
                            "default": false
                        },
                        "allow_free_text": {
                            "type": "boolean",
                            "default": true
                        }
                    }
                }
            }
        }
    });
    descriptor.output_schema = json!({
        "type": "object",
        "properties": {
            "answers": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["question_id"],
                    "properties": {
                        "question_id": { "type": "string" },
                        "selected_options": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "free_text": { "type": "string" }
                    }
                }
            }
        }
    });
    descriptor
}

/// Parses an [`InteractionRequest`] into a structured [`AskUserForm`] when it represents a
/// clarification / `ask_user` interaction.
pub fn parse_ask_user_form(request: &InteractionRequest) -> Option<AskUserForm> {
    if request.kind != InteractionKind::Clarification
        && request.source_tool.as_deref() != Some(ASK_USER_TOOL_NAME)
    {
        return None;
    }

    let prompt = request
        .options
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let trimmed = request.prompt.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });

    if let Some(raw_questions) = request.options.get("questions").and_then(Value::as_array) {
        let mut questions = Vec::new();
        for (idx, item) in raw_questions.iter().enumerate() {
            if let Some(parsed) = parse_question_item(item, idx) {
                questions.push(parsed);
            }
        }
        if !questions.is_empty() {
            return Some(AskUserForm { prompt, questions });
        }
    }

    // Single-question fallback payload (`{ question, options, multi_select, allow_free_text }`).
    let single_text = request
        .options
        .get("question")
        .or_else(|| request.options.get("text"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(request.prompt.trim());
    if single_text.is_empty() {
        return None;
    }
    let options = request
        .options
        .get("options")
        .or_else(|| request.options.get("choices"))
        .and_then(Value::as_array)
        .map(|arr| parse_option_list(arr))
        .unwrap_or_default();
    let multi_select = request
        .options
        .get("multi_select")
        .or_else(|| request.options.get("multiSelect"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_free_text = request
        .options
        .get("allow_free_text")
        .or_else(|| request.options.get("allowFreeText"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    Some(AskUserForm {
        prompt,
        questions: vec![AskUserQuestion {
            id: "q1".to_owned(),
            question: single_text.to_owned(),
            options,
            multi_select,
            allow_free_text,
        }],
    })
}

fn parse_question_item(item: &Value, index: usize) -> Option<AskUserQuestion> {
    let question = item
        .get("question")
        .or_else(|| item.get("text"))
        .or_else(|| item.get("prompt"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("q{}", index + 1));
    let options = item
        .get("options")
        .or_else(|| item.get("choices"))
        .and_then(Value::as_array)
        .map(|arr| parse_option_list(arr))
        .unwrap_or_default();
    let multi_select = item
        .get("multi_select")
        .or_else(|| item.get("multiSelect"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_free_text = item
        .get("allow_free_text")
        .or_else(|| item.get("allowFreeText"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    Some(AskUserQuestion {
        id,
        question: question.to_owned(),
        options,
        multi_select,
        allow_free_text,
    })
}

fn parse_option_list(raw: &[Value]) -> Vec<AskUserOption> {
    let mut out = Vec::new();
    for item in raw {
        if let Some(text) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            out.push(AskUserOption {
                label: text.to_owned(),
                description: None,
                value: Some(text.to_owned()),
            });
            continue;
        }
        if let Some(label) = item
            .get("label")
            .or_else(|| item.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let value = item
                .get("value")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            out.push(AskUserOption {
                label: label.to_owned(),
                description,
                value,
            });
        }
    }
    out
}

/// Builds a version-bound [`InteractionResolution`] answering an [`InteractionRequest`] from `ask_user`.
pub fn build_ask_user_resolution(
    request: &InteractionRequest,
    answers: Vec<AskUserAnswer>,
) -> InteractionResolution {
    let payload = AskUserResponsePayload { answers };
    InteractionResolution {
        session_id: request.session_id.clone(),
        turn_id: request.turn_id.clone(),
        version: request.version,
        interaction_id: request.interaction_id.clone(),
        accepted: true,
        response: serde_json::to_value(&payload).unwrap_or_else(|_| json!({ "answers": [] })),
    }
}

/// Builds a cancellation [`InteractionResolution`] for any pending [`InteractionRequest`].
pub fn cancel_interaction_resolution(
    request: &InteractionRequest,
    reason: Option<String>,
) -> InteractionResolution {
    InteractionResolution {
        session_id: request.session_id.clone(),
        turn_id: request.turn_id.clone(),
        version: request.version,
        interaction_id: request.interaction_id.clone(),
        accepted: false,
        response: match reason.filter(|r| !r.trim().is_empty()) {
            Some(reason) => json!({ "cancelled": true, "reason": reason }),
            None => json!({ "cancelled": true }),
        },
    }
}

/// Extracts unresolved [`InteractionRequest`]s when the latest turn state is `waiting_interaction`.
pub fn pending_interactions_from_events(events: &[AgentEventEnvelope]) -> Vec<InteractionRequest> {
    let latest_turn = events.iter().rev().find_map(|env| match &env.event {
        AgentEvent::TurnState { turn_id, status } => Some((turn_id.as_str(), status.as_str())),
        _ => None,
    });
    let Some((active_turn_id, "waiting_interaction")) = latest_turn else {
        return Vec::new();
    };

    let mut pending: BTreeMap<String, (usize, InteractionRequest)> = BTreeMap::new();
    for (idx, env) in events.iter().enumerate() {
        match &env.event {
            AgentEvent::InteractionRequested {
                turn_id,
                interaction,
            } if turn_id == active_turn_id
                || interaction.turn_id == active_turn_id
                || env.meta.turn_id.as_deref() == Some(active_turn_id) =>
            {
                pending.insert(
                    interaction.interaction_id.clone(),
                    (idx, interaction.clone()),
                );
            }
            AgentEvent::InteractionResolved {
                turn_id,
                resolution,
            } if turn_id == active_turn_id
                || resolution.turn_id == active_turn_id
                || env.meta.turn_id.as_deref() == Some(active_turn_id) =>
            {
                pending.remove(&resolution.interaction_id);
            }
            _ => {}
        }
    }

    let mut ordered: Vec<(usize, InteractionRequest)> = pending.into_values().collect();
    ordered.sort_by_key(|(idx, _)| *idx);
    ordered.into_iter().map(|(_, req)| req).collect()
}

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::AgentPermissionMode;

    use super::*;

    #[test]
    fn parses_structured_multi_question_and_builds_resolution() {
        let req = InteractionRequest {
            session_id: "sess-1".into(),
            turn_id: "turn-1".into(),
            version: 5,
            interaction_id: "call-ask-1".into(),
            kind: InteractionKind::Clarification,
            source_tool: Some(ASK_USER_TOOL_NAME.into()),
            permission_mode: AgentPermissionMode::Ask,
            prompt: "Choose target architecture".into(),
            options: json!({
                "prompt": "Need a few decisions before editing",
                "questions": [
                    {
                        "id": "storage",
                        "question": "Which storage backend?",
                        "options": [
                            { "label": "SQLite", "description": "Local single file", "value": "sqlite" },
                            { "label": "JSON", "value": "json" }
                        ],
                        "multi_select": false,
                        "allow_free_text": true
                    },
                    {
                        "id": "features",
                        "question": "Which extras?",
                        "options": ["metrics", "tracing"],
                        "multi_select": true
                    }
                ]
            }),
            context: None,
            details: None,
        };

        let form = parse_ask_user_form(&req).expect("form parses");
        assert_eq!(
            form.prompt.as_deref(),
            Some("Need a few decisions before editing")
        );
        assert_eq!(form.questions.len(), 2);
        assert_eq!(form.questions[0].id, "storage");
        assert_eq!(form.questions[0].options[0].effective_value(), "sqlite");
        assert!(!form.questions[0].multi_select);
        assert!(form.questions[1].multi_select);
        assert_eq!(form.questions[1].options.len(), 2);

        let resolution = build_ask_user_resolution(
            &req,
            vec![
                AskUserAnswer {
                    question_id: "storage".into(),
                    selected_options: vec!["sqlite".into()],
                    free_text: Some("with WAL mode".into()),
                },
                AskUserAnswer {
                    question_id: "features".into(),
                    selected_options: vec!["metrics".into(), "tracing".into()],
                    free_text: None,
                },
            ],
        );
        assert!(resolution.accepted);
        assert_eq!(resolution.session_id, "sess-1");
        assert_eq!(resolution.turn_id, "turn-1");
        assert_eq!(resolution.version, 5);
        assert_eq!(resolution.interaction_id, "call-ask-1");
        let decoded: AskUserResponsePayload =
            serde_json::from_value(resolution.response).expect("decode payload");
        assert_eq!(decoded.answers.len(), 2);
        assert_eq!(
            decoded.answers[0].free_text.as_deref(),
            Some("with WAL mode")
        );
    }
}
