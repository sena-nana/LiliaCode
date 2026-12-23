//! Rules about one task that need nothing but the task.

use lilia_contracts::{
    Actor, CompletionCriterion, ProductError, ProductResult, ProductTask, ProductTaskStatus,
};

use crate::TaskPatch;

/// The statuses a user may choose for a task that has `status` now. A finished or cancelled task
/// must be taken up again before anything else can happen to it.
pub fn allowed_statuses(status: ProductTaskStatus) -> &'static [ProductTaskStatus] {
    use ProductTaskStatus::{Blocked, Cancelled, Done, InProgress, Todo};
    match status {
        Todo => &[InProgress, Blocked, Done, Cancelled],
        InProgress => &[Todo, Blocked, Done, Cancelled],
        Blocked => &[Todo, InProgress, Done, Cancelled],
        Done | Cancelled => &[Todo, InProgress],
    }
}

/// Also accepts the status the task already has, which changes the reason of a blocked one.
pub(super) fn set_status(
    task: &mut ProductTask,
    status: ProductTaskStatus,
    blocked_reason: Option<&str>,
) -> ProductResult<()> {
    let blocked_reason = optional_text(blocked_reason);
    if blocked_reason.is_some() && status != ProductTaskStatus::Blocked {
        return Err(invalid(
            "blocked_reason",
            "only a blocked task has a reason for it",
        ));
    }
    if status != task.status && !allowed_statuses(task.status).contains(&status) {
        return Err(ProductError::InvalidState {
            message: "a finished or cancelled task must be reopened first".into(),
        });
    }
    task.status = status;
    task.blocked_reason = blocked_reason;
    Ok(())
}

pub(super) fn edit(task: &mut ProductTask, patch: &TaskPatch) -> ProductResult<()> {
    if let Some(new) = &patch.title {
        task.title = title(new)?;
    }
    if let Some(description) = &patch.description {
        task.description = optional_text(description.as_deref());
    }
    if let Some(priority) = patch.priority {
        task.priority = priority;
    }
    if let Some(new) = &patch.tags {
        task.tags = tags(new);
    }
    Ok(())
}

pub(super) fn criterion<'a>(
    task: &'a mut ProductTask,
    id: &str,
) -> ProductResult<&'a mut CompletionCriterion> {
    task.completion_criteria
        .iter_mut()
        .find(|criterion| criterion.id == id)
        .ok_or_else(|| ProductError::NotFound {
            entity: "completion_criterion".into(),
            id: id.into(),
        })
}

/// What was confirmed is the old text, so a different one is unchecked.
pub(super) fn edit_criterion(task: &mut ProductTask, id: &str, text: &str) -> ProductResult<()> {
    let text = criterion_text(text)?;
    let criterion = criterion(task, id)?;
    if criterion.text != text {
        criterion.text = text;
        criterion.checked_at = None;
        criterion.checked_by = None;
    }
    Ok(())
}

/// Checking a checked criterion keeps who did it first.
pub(super) fn set_checked(
    task: &mut ProductTask,
    id: &str,
    checked: bool,
    actor: &Actor,
    now: i64,
) -> ProductResult<()> {
    let criterion = criterion(task, id)?;
    if criterion.checked_at.is_some() != checked {
        criterion.checked_at = checked.then_some(now);
        criterion.checked_by = checked.then(|| actor.clone());
    }
    Ok(())
}

pub(super) fn title(text: &str) -> ProductResult<String> {
    optional_text(Some(text)).ok_or_else(|| invalid("title", "task title must not be empty"))
}

pub(super) fn criterion_text(text: &str) -> ProductResult<String> {
    optional_text(Some(text))
        .ok_or_else(|| invalid("text", "completion criterion must not be empty"))
}

pub(super) fn optional_text(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Without empty ones and repetitions.
pub(super) fn tags(tags: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for tag in tags.iter().filter_map(|tag| optional_text(Some(tag))) {
        if !kept.contains(&tag) {
            kept.push(tag);
        }
    }
    kept
}

pub(super) fn invalid(field: &str, message: &str) -> ProductError {
    ProductError::InvalidInput {
        field: field.into(),
        message: message.into(),
    }
}
