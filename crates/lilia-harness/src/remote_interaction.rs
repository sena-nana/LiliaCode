//! Questions and plan reviews in the shape the Android app reads, and its answers mapped back.
//!
//! The app shows only the first question of a request and fills in the others by itself, so a
//! request with several questions is sent one question at a time.

use lilia_plugin_remote::RemoteError;
use mutsuki_agent_contracts::{InteractionRequest, InteractionResolution};
use serde_json::{Value, json};

use crate::ask_user::{
    AskUserAnswer, AskUserQuestion, build_ask_user_resolution, cancel_interaction_resolution,
    parse_ask_user_form,
};
use crate::plan_mode::{
    PlanSubmission, approve_plan_resolution, parse_plan_submission,
    reject_plan_with_feedback_resolution,
};
use crate::remote_bridge::remote_request_id;
use crate::waiting_approval::show_hidden_characters;

const PLAN_QUESTION_ID: &str = "plan";
/// What the app calls the choice to type an answer.
const OTHER: &str = "other";
/// The app sends the first option when nothing was typed. A question without options gets this one,
/// which the app never shows, to tell an empty answer from a real one.
const UNANSWERED: &str = "unanswered";

pub(crate) enum PhoneAnswer {
    /// The answers so far; more questions are left.
    Next(Vec<AskUserAnswer>),
    Resolved(InteractionResolution),
}

/// Names the request and, after the first one, the question that is shown.
pub(crate) fn interaction_request_id(request: &InteractionRequest, answered: usize) -> String {
    let id = remote_request_id(&request.turn_id, &request.interaction_id, request.version);
    if answered == 0 {
        id
    } else {
        format!("{id}:{answered}")
    }
}

pub(crate) fn pending_interaction_json(
    task_id: &str,
    request: &InteractionRequest,
    answered: usize,
) -> Value {
    let (kind, title, question) = if let Some(plan) = parse_plan_submission(request) {
        let question = json!({
            "id": PLAN_QUESTION_ID,
            "question": show_hidden_characters(&plan_text(&plan)),
            "mode": "confirm",
        });
        ("plan_approval", plan.title, Some(question))
    } else {
        let form = parse_ask_user_form(request);
        let question = form.as_ref().and_then(|form| form.questions.get(answered));
        // Without a heading of its own, a request is named after one of its questions.
        let heading = form.as_ref().and_then(|form| {
            let prompt = form.prompt.clone()?;
            (!form.questions.iter().any(|q| q.question == prompt)).then_some(prompt)
        });
        let mut title = heading.unwrap_or_else(|| "问题".to_owned());
        if let Some(count) = form.as_ref().map(|form| form.questions.len())
            && count > 1
        {
            title.push_str(&format!("（{}/{count}）", answered + 1));
        }
        ("ask_user", title, question.map(question_json))
    };
    json!({
        "taskId": task_id,
        "requestId": interaction_request_id(request, answered),
        "interactionId": request.interaction_id,
        "turnId": request.turn_id,
        "version": request.version,
        "kind": kind,
        "backend": "mutsuki-harness",
        "payload": {
            "title": show_hidden_characters(&title),
            "sourceTool": request.source_tool,
            "questions": Vec::from_iter(question),
        },
    })
}

fn question_json(question: &AskUserQuestion) -> Value {
    if question.options.is_empty() {
        return json!({
            "id": question.id,
            "question": show_hidden_characters(&question.question),
            "mode": "text",
            "options": [{ "id": UNANSWERED, "label": UNANSWERED }],
            "allowOther": true,
        });
    }
    let options = question
        .options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            json!({
                "id": option_id(index),
                "label": show_hidden_characters(&option.label),
                "description": show_hidden_characters(
                    option.description.as_deref().unwrap_or_default(),
                ),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "id": question.id,
        "question": show_hidden_characters(&question.question),
        "mode": if question.multi_select { "multi" } else { "single" },
        "options": options,
        "allowOther": question.allow_free_text,
    })
}

/// By place, because values may repeat or read `other`.
fn option_id(index: usize) -> String {
    format!("option-{}", index + 1)
}

fn plan_text(plan: &PlanSubmission) -> String {
    let mut parts = Vec::from_iter(plan.summary.clone());
    parts.push(plan.plan.clone());
    if !plan.steps.is_empty() {
        let steps = plan.steps.iter().enumerate().map(|(index, step)| {
            let detail = step.detail.as_deref();
            let detail = detail.map_or_else(String::new, |detail| format!("：{detail}"));
            format!("{}. {}{detail}", index + 1, step.title)
        });
        parts.push(format!("步骤\n{}", Vec::from_iter(steps).join("\n")));
    }
    if !plan.risks.is_empty() {
        let risks = plan.risks.iter().map(|risk| format!("- {risk}"));
        parts.push(format!("风险\n{}", Vec::from_iter(risks).join("\n")));
    }
    parts.join("\n\n")
}

/// `answered` are the questions of this request that already have an answer.
pub(crate) fn read_answer(
    request: &InteractionRequest,
    mut answered: Vec<AskUserAnswer>,
    response: &Value,
) -> Result<PhoneAnswer, RemoteError> {
    let result = response.get("result").unwrap_or(response);
    let declined = result.get("cancelled").and_then(Value::as_bool) == Some(true);
    if parse_plan_submission(request).is_some() {
        let answer = &result["answers"][PLAN_QUESTION_ID];
        let resolution = match answer["value"].as_str() {
            _ if declined => reject_plan_with_feedback_resolution(request, ""),
            Some("yes") => approve_plan_resolution(request, None),
            Some("revision_request") => {
                reject_plan_with_feedback_resolution(request, notes(answer).unwrap_or_default())
            }
            _ => {
                return Err(RemoteError::invalid_request(
                    "没有收到对计划的决定，请刷新后重试。",
                ));
            }
        };
        return Ok(PhoneAnswer::Resolved(resolution));
    }
    if declined {
        let resolution = cancel_interaction_resolution(request, None);
        return Ok(PhoneAnswer::Resolved(resolution));
    }
    let questions = parse_ask_user_form(request).map_or_else(Vec::new, |form| form.questions);
    let Some(question) = questions.get(answered.len()) else {
        return Err(RemoteError::invalid_request("这个请求只能在电脑上处理。"));
    };
    answered.push(answer_to(question, &result["answers"][&question.id])?);
    Ok(if answered.len() < questions.len() {
        PhoneAnswer::Next(answered)
    } else {
        PhoneAnswer::Resolved(build_ask_user_resolution(request, answered))
    })
}

fn answer_to(question: &AskUserQuestion, answer: &Value) -> Result<AskUserAnswer, RemoteError> {
    let values = match &answer["value"] {
        Value::String(value) => vec![value.as_str()],
        Value::Array(values) => values.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let chosen = values
        .into_iter()
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != OTHER && *value != UNANSWERED);
    let (selected_options, free_text) = if question.options.is_empty() {
        let typed = notes(answer).or_else(|| chosen.map(str::to_owned).next());
        (Vec::new(), typed)
    } else {
        let selected = chosen
            .map(|id| {
                let index = (0..question.options.len()).find(|index| option_id(*index) == id);
                index
                    .map(|index| question.options[index].effective_value().to_owned())
                    .ok_or_else(|| RemoteError::invalid_request("选项已变化，请刷新后重新选择。"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        (selected, notes(answer).filter(|_| question.allow_free_text))
    };
    if selected_options.is_empty() && free_text.is_none() {
        return Err(RemoteError::invalid_request(format!(
            "请先回答「{}」再提交。",
            show_hidden_characters(&question.question)
        )));
    }
    Ok(AskUserAnswer {
        question_id: question.id.clone(),
        selected_options,
        free_text,
    })
}

fn notes(answer: &Value) -> Option<String> {
    let text = answer["notes"].as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Android tests read the same file, so both sides agree on requests and answers.
    const CASES: &str =
        include_str!("../../../apps/android/remote-core/src/test/resources/interactions.json");

    #[test]
    fn requests_and_answers_have_the_shape_the_android_app_uses() {
        for case in serde_json::from_str::<Vec<Value>>(CASES).unwrap() {
            let name = &case["name"];
            let request = serde_json::from_value(case["request"].clone()).unwrap();
            let answered: Vec<AskUserAnswer> =
                serde_json::from_value(case["answered"].clone()).unwrap();
            let pending = pending_interaction_json("conversation-1", &request, answered.len());
            assert_eq!(pending, case["pending"], "{name}");
            for action in case["actions"].as_array().unwrap() {
                let response = json!({ "result": action["result"] });
                let outcome = match read_answer(&request, answered.clone(), &response) {
                    Ok(PhoneAnswer::Next(answers)) => json!({ "next": answers }),
                    Ok(PhoneAnswer::Resolved(resolution)) => json!({
                        "accepted": resolution.accepted,
                        "response": resolution.response,
                    }),
                    Err(error) => json!({ "error": error.to_string() }),
                };
                assert_eq!(outcome, action["outcome"], "{name}: {action}");
            }
        }
    }
}
