//! Tasks as the model reads them. Everything is bounded, and what was left out is said.

use lilia_contracts::{ProductConversation, ProductMilestone, ProductTask};
use lilia_product::{
    MilestoneProgress, NoteState, ProductService, milestone_progress, note_basis, note_state,
    readiness,
};
use mutsuki_agent_contracts::{AgentError, AgentResult};
use serde_json::{Map, Value, json};

use crate::TaskScope;
use crate::input::{
    GetInput, ListInput, MAX_CRITERION, MAX_DESCRIPTION, MAX_REASON, MAX_TAG, MAX_TAGS, MAX_TITLE,
    MilestonesInput,
};
use crate::scope::{milestone, milestones_in_scope, product_error, task_in_scope};
use crate::text::{block, line};

const DEFAULT_PAGE: usize = 20;
const MAX_PAGE: usize = 50;
/// Titles of tasks and conversations that are only mentioned.
const MAX_NAME: usize = 100;
const MAX_RELATED: usize = 20;
const MAX_CRITERIA: usize = 50;
/// The length of all criteria of a page as JSON. With the other limits, one answer stays below
/// 40 000 characters whatever the task holds.
const MAX_CRITERIA_LENGTH: usize = 8_000;
const MAX_RECEIPT_CRITERIA: usize = 100;

pub(crate) fn list(
    service: &ProductService,
    scope: &TaskScope,
    input: &ListInput,
) -> AgentResult<Value> {
    let limit = input.limit.unwrap_or(DEFAULT_PAGE);
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(AgentError::invalid_input(format!(
            "limit must be between 1 and {MAX_PAGE}"
        )));
    }
    if let Some(id) = &input.milestone_id {
        milestone(&milestones_in_scope(service, scope)?, id)?;
    }
    let all = service
        .tasks_in_project(&scope.project_id)
        .map_err(product_error)?;
    let unreadable = service
        .unreadable_tasks_in_project(&scope.project_id)
        .map_err(product_error)?
        .len();
    let matching: Vec<&ProductTask> = all
        .iter()
        .filter(|task| input.include_archived || !task.archived)
        .filter(|task| input.status.is_none_or(|status| task.status == status))
        .filter(|task| input.milestone_id.is_none() || task.milestone_id == input.milestone_id)
        .collect();
    let tasks: Vec<Value> = matching
        .iter()
        .skip(input.offset)
        .take(limit)
        .map(|task| {
            let readiness = readiness(task, &all);
            json!({
                "id": task.id,
                "title": cut(&line(&task.title), MAX_NAME),
                "status": task.status,
                "priority": task.priority,
                "archived": task.archived,
                "milestone_id": task.milestone_id,
                "criteria_checked": checked(task),
                "criteria_total": task.completion_criteria.len(),
                "can_start": readiness.can_start,
                "waiting_for_count": readiness.waiting_for.len(),
            })
        })
        .collect();
    let end = input.offset.saturating_add(tasks.len());
    let mut result = json!({
        "tasks": tasks,
        "total": matching.len(),
        "current_task_id": scope.task_id,
    });
    if end < matching.len() && !tasks.is_empty() {
        result["next_offset"] = json!(end);
    }
    if unreadable > 0 {
        result["unreadable_tasks"] = json!(unreadable);
    }
    Ok(result)
}

pub(crate) fn get(
    service: &ProductService,
    scope: &TaskScope,
    input: &GetInput,
) -> AgentResult<Value> {
    let id = input
        .task_id
        .as_ref()
        .or(scope.task_id.as_ref())
        .ok_or_else(|| {
            AgentError::invalid_input(
                "this conversation is not linked to a task, so task_id is needed",
            )
        })?;
    let task = task_in_scope(service, scope, id)?;
    let siblings = service
        .tasks_in_project(&scope.project_id)
        .map_err(product_error)?;
    let conversations = service.conversations_of_task(id).map_err(product_error)?;
    let readiness = readiness(&task, &siblings);

    let mut result = full_task(&task, input.description_offset, input.criteria_offset);
    result["can_start"] = json!(readiness.can_start);
    result["depends_on"] = limited(&task.depends_on, |id| {
        let known = siblings.iter().find(|other| &other.id == id);
        json!({
            "id": id,
            "title": known.map(|other| cut(&line(&other.title), MAX_NAME)),
            "status": known.map(|other| other.status),
        })
    });
    if let Some(id) = &task.milestone_id {
        let milestones = milestones_in_scope(service, scope)?;
        let known = milestones.iter().find(|milestone| &milestone.id == id);
        result["milestone"] = json!({
            "id": id,
            "title": known.map(|milestone| cut(&milestone.title, MAX_NAME)),
            "status": known.map(|milestone| milestone.status),
        });
    }
    result["waiting_for"] = limited(&readiness.waiting_for, |id| json!(id));
    result["conversations"] = limited(&conversations, |other: &ProductConversation| {
        json!({
            "id": other.id,
            "title": cut(&line(&other.title), MAX_NAME),
            "archived": other.archived,
            "current": other.id == scope.conversation_id,
        })
    });
    Ok(result)
}

/// One milestone in full, or all of them without their descriptions.
pub(crate) fn milestones(
    service: &ProductService,
    scope: &TaskScope,
    input: &MilestonesInput,
) -> AgentResult<Value> {
    let milestones = milestones_in_scope(service, scope)?;
    let tasks = service
        .tasks_in_project(&scope.project_id)
        .map_err(product_error)?;
    let progress = |milestone: &ProductMilestone| milestone_progress(&milestone.id, &tasks);
    if let Some(id) = &input.milestone_id {
        let milestone = milestone(&milestones, id)?;
        let mut fields = milestone_fields(milestone, MAX_TITLE, &progress(milestone));
        let mut set = |name: &str, value: Value| {
            fields.insert(name.into(), value);
        };
        set_description(
            &mut set,
            milestone.description.as_deref().unwrap_or_default(),
            input.description_offset,
        );
        set("basis", json!(note_basis(milestone, &tasks)));
        let notes = service
            .milestone_notes(&scope.project_id)
            .map_err(product_error)?;
        if let Some(note) = notes.iter().find(|note| &note.milestone_id == id) {
            set(
                "last_note",
                json!({
                    "text": block(&note.text),
                    "still_fits": note_state(note, milestone, &tasks) == NoteState::Current,
                }),
            );
        }
        return Ok(json!({ "milestone": fields }));
    }
    let shown: Vec<_> = milestones
        .iter()
        .skip(input.offset)
        .take(MAX_PAGE)
        .map(|milestone| milestone_fields(milestone, MAX_NAME, &progress(milestone)))
        .collect();
    let end = input.offset.saturating_add(shown.len());
    let more = end < milestones.len() && !shown.is_empty();
    let mut result = json!({ "milestones": shown, "total": milestones.len() });
    if more {
        result["next_offset"] = json!(end);
    }
    Ok(result)
}

fn milestone_fields(
    milestone: &ProductMilestone,
    max_title: usize,
    progress: &MilestoneProgress,
) -> Map<String, Value> {
    let fields = json!({
        "id": milestone.id,
        "title": cut(&milestone.title, max_title),
        "status": milestone.status,
        "start_date": milestone.start_date,
        "due_date": milestone.due_date,
        "tasks_done": progress.counts.map(|counts| counts.done),
        "tasks_total": progress.counts.map(|counts| counts.total),
        "tasks_blocked": progress.blocked.len(),
        "tasks_waiting": progress.waiting.len(),
    });
    match fields {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

/// What a write leaves behind, enough for the next one.
pub(crate) fn receipt(task: &ProductTask) -> Value {
    let criteria: Vec<Value> = task
        .completion_criteria
        .iter()
        .take(MAX_RECEIPT_CRITERIA)
        .map(|criterion| json!({ "id": criterion.id, "checked": criterion.checked_at.is_some() }))
        .collect();
    json!({
        "id": task.id,
        "revision": task.revision,
        "status": task.status,
        "completion_criteria": criteria,
        "criteria_total": task.completion_criteria.len(),
    })
}

/// As [`receipt`], for one of several tasks.
pub(crate) fn named_receipt(task: &ProductTask) -> Value {
    let mut shown = receipt(task);
    shown["title"] = json!(cut(&line(&task.title), MAX_NAME));
    shown
}

/// The task without what depends on other records. It must have passed [`crate::text::shown`].
pub(crate) fn task(task: &ProductTask) -> Value {
    full_task(task, 0, 0)
}

fn full_task(task: &ProductTask, description_offset: usize, criteria_offset: usize) -> Value {
    let mut fields = Map::new();
    let mut set = |name: &str, value: Value| {
        fields.insert(name.into(), value);
    };
    set("id", json!(task.id));
    set("revision", json!(task.revision));
    set("title", json!(cut(&task.title, MAX_TITLE)));
    set("status", json!(task.status));
    if let Some(reason) = &task.blocked_reason {
        set("blocked_reason", json!(cut(reason, MAX_REASON)));
    }
    set("priority", json!(task.priority));
    set("archived", json!(task.archived));
    set(
        "tags",
        limited_to(&task.tags, MAX_TAGS, |tag| json!(cut(tag, MAX_TAG))),
    );

    set_description(
        &mut set,
        task.description.as_deref().unwrap_or_default(),
        description_offset,
    );

    let mut length = 0;
    let criteria: Vec<Value> = task
        .completion_criteria
        .iter()
        .skip(criteria_offset)
        .take(MAX_CRITERIA)
        .map(|criterion| {
            json!({
                "id": criterion.id,
                "text": cut(&criterion.text, MAX_CRITERION),
                "checked": criterion.checked_at.is_some(),
            })
        })
        .take_while(|criterion| {
            length += criterion.to_string().chars().count();
            length <= MAX_CRITERIA_LENGTH
        })
        .collect();
    let end = criteria_offset.saturating_add(criteria.len());
    let total = task.completion_criteria.len();
    let more = end < total && !criteria.is_empty();
    set("completion_criteria", json!(criteria));
    set("criteria_checked", json!(checked(task)));
    set("criteria_total", json!(total));
    if more {
        set("next_criteria_offset", json!(end));
    }
    Value::Object(fields)
}

fn set_description(set: &mut impl FnMut(&str, Value), description: &str, offset: usize) {
    let shown: String = description
        .chars()
        .skip(offset)
        .take(MAX_DESCRIPTION)
        .collect();
    let length = description.chars().count();
    let end = offset.saturating_add(shown.chars().count());
    set("description", json!(shown));
    if end < length && end > offset {
        set("description_length", json!(length));
        set("next_description_offset", json!(end));
    }
}

pub(crate) fn checked(task: &ProductTask) -> usize {
    task.completion_criteria
        .iter()
        .filter(|criterion| criterion.checked_at.is_some())
        .count()
}

fn limited<T>(all: &[T], show: impl Fn(&T) -> Value) -> Value {
    limited_to(all, MAX_RELATED, show)
}

fn limited_to<T>(all: &[T], max: usize, show: impl Fn(&T) -> Value) -> Value {
    let mut shown: Vec<Value> = all.iter().take(max).map(show).collect();
    if all.len() > max {
        shown.push(json!({ "omitted": all.len() - max }));
    }
    Value::Array(shown)
}

pub(crate) fn cut(text: &str, max: usize) -> String {
    let length = text.chars().count();
    if length <= max {
        return text.to_owned();
    }
    let start: String = text.chars().take(max).collect();
    format!("{start}… [truncated, {length} characters in total]")
}
