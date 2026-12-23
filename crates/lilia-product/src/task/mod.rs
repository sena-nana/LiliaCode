//! Task commands: what they load, which rules apply and what they store.

mod dependencies;
mod rules;

use lilia_contracts::{
    CompletionCriterion, ConversationId, ExpectedRevision, ProductEntity, ProductEntityKind,
    ProductError, ProductResult, ProductRevision, ProductTask, ProjectArchiveState, TaskId,
};
use lilia_storage::{ProductTx, ensure_expected_revision};

use crate::service::{Applied, AppliedEvent, Context};
use crate::{CommandError, CommandValue, NewTask, TaskChange};

pub use rules::allowed_statuses;

const DEPENDENCIES_CHANGED: &str = "dependencies_changed";
const STATUS_CHANGED: &str = "status_changed";
const LINKED: &str = "linked_to_task";
const UNLINKED: &str = "unlinked_from_task";

pub(crate) fn create(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    new: &NewTask,
) -> Result<Applied, CommandError> {
    let project = tx
        .project(&new.project_id)?
        .ok_or_else(|| not_found("project", new.project_id.as_str()))?;
    if project.archive == ProjectArchiveState::Archived {
        return Err(refused("an archived project takes no new tasks"));
    }
    let id = TaskId::new(format!("task-{}", uuid::Uuid::new_v4()))?;
    let mut task = ProductTask::new(
        id.clone(),
        new.project_id.clone(),
        rules::title(&new.title)?,
    )?;
    task.description = rules::optional_text(new.description.as_deref());
    task.priority = new.priority;
    task.tags = rules::tags(&new.tags);
    task.completion_criteria = new
        .completion_criteria
        .iter()
        .map(|text| new_criterion(text))
        .collect::<ProductResult<_>>()?;
    if !new.depends_on.is_empty() {
        task.depends_on = dependencies::validate(
            &task.id,
            &task.project_id,
            &new.depends_on,
            &tx.task_dependencies()?,
        )?;
    }
    task.sort_order = tx.next_sort_order(&task.project_id, task.status)?;
    task.created_at = context.now;
    task.updated_at = context.now;
    tx.insert_task(&task)?;
    let mut events = vec![event(&task, "created")];
    if let Some(conversation) = &new.conversation {
        events.extend(link(tx, &task, conversation)?);
    }
    Ok(applied(task, events))
}

pub(crate) fn change(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    id: &TaskId,
    expected: Option<ExpectedRevision>,
    change: &TaskChange,
) -> Result<Applied, CommandError> {
    if matches!(change, TaskChange::Delete) && tx.task(id).is_err() {
        return delete_unreadable(tx, id, expected);
    }
    let stored = tx.task(id)?.ok_or_else(|| not_found("task", id.as_str()))?;
    let only_link = matches!(
        change,
        TaskChange::LinkConversation(_) | TaskChange::UnlinkConversation(_)
    );
    match expected {
        Some(expected) if !expected.matches(stored.revision) => {
            return Err(CommandError::Stale {
                current: Box::new(ProductEntity::Task(stored)),
            });
        }
        None if !only_link => return Err(no_revision()),
        _ => {}
    }
    if stored.archived
        && !matches!(
            change,
            TaskChange::SetArchived(_) | TaskChange::Delete | TaskChange::UnlinkConversation(_)
        )
    {
        return Err(refused("an archived task must be restored first"));
    }

    let mut task = stored.clone();
    let mut moved = false;
    let action = match change {
        TaskChange::Edit(patch) => {
            rules::edit(&mut task, patch)?;
            "edited"
        }
        TaskChange::SetStatus {
            status,
            blocked_reason,
        } => {
            rules::set_status(&mut task, *status, blocked_reason.as_deref())?;
            STATUS_CHANGED
        }
        TaskChange::AddCriterion { text } => {
            task.completion_criteria.push(new_criterion(text)?);
            "criterion_added"
        }
        TaskChange::EditCriterion { id, text } => {
            rules::edit_criterion(&mut task, id, text)?;
            "criterion_edited"
        }
        TaskChange::RemoveCriterion { id } => {
            rules::criterion(&mut task, id)?;
            task.completion_criteria.retain(|other| &other.id != id);
            "criterion_removed"
        }
        TaskChange::SetCriterionChecked { id, checked } => {
            rules::set_checked(&mut task, id, *checked, context.actor, context.now)?;
            if *checked {
                "criterion_checked"
            } else {
                "criterion_unchecked"
            }
        }
        TaskChange::SetProgress {
            check,
            uncheck,
            status,
            blocked_reason,
        } => {
            if let Some(id) = check.iter().find(|id| uncheck.contains(id)) {
                return Err(invalid(
                    "uncheck",
                    &format!("criterion `{id}` is also to be checked"),
                ));
            }
            for (ids, checked) in [(check, true), (uncheck, false)] {
                for id in ids {
                    rules::set_checked(&mut task, id, checked, context.actor, context.now)?;
                }
            }
            match status {
                Some(status) => {
                    rules::set_status(&mut task, *status, blocked_reason.as_deref())?;
                }
                None if blocked_reason.is_some() => {
                    return Err(invalid("blocked_reason", "goes with a status only"));
                }
                None => {}
            }
            if task.status == stored.status {
                "progress_changed"
            } else {
                STATUS_CHANGED
            }
        }
        TaskChange::SetDependencies(depends_on) => {
            task.depends_on =
                dependencies::validate(id, &task.project_id, depends_on, &tx.task_dependencies()?)?;
            DEPENDENCIES_CHANGED
        }
        TaskChange::Reorder { after } => {
            moved = reorder(tx, &mut task, after.as_ref())?;
            "reordered"
        }
        TaskChange::SetArchived(archived) => {
            task.archived = *archived;
            if *archived { "archived" } else { "restored" }
        }
        TaskChange::Delete => {
            return delete(tx, id);
        }
        TaskChange::LinkConversation(conversation) => {
            let events = link(tx, &stored, conversation)?.into_iter().collect();
            return Ok(applied(stored, events));
        }
        TaskChange::UnlinkConversation(conversation) => {
            let events = unlink(tx, id, conversation)?.into_iter().collect();
            return Ok(applied(stored, events));
        }
    };
    if task.status != stored.status {
        task.sort_order = tx.next_sort_order(&task.project_id, task.status)?;
    }
    // A task can move and keep its number, if others shared it.
    if task == stored && !moved {
        return Ok(applied(stored, Vec::new()));
    }
    task.updated_at = stored.updated_at.max(context.now);
    let task = tx.update_task(task, stored.revision)?;
    let events = vec![event(&task, action)];
    Ok(applied(task, events))
}

fn delete(tx: &ProductTx<'_>, id: &TaskId) -> Result<Applied, CommandError> {
    let unreferenced = tx.delete_task(id)?;
    let raised = |entity, action| {
        move |(entity_id, revision)| AppliedEvent {
            entity,
            entity_id,
            action,
            revision: Some(revision),
        }
    };
    let conversations = unreferenced
        .conversations
        .into_iter()
        .map(raised(ProductEntityKind::Conversation, UNLINKED));
    let dependents = unreferenced
        .tasks
        .into_iter()
        .map(raised(ProductEntityKind::Task, DEPENDENCIES_CHANGED));
    let deleted = AppliedEvent {
        entity: ProductEntityKind::Task,
        entity_id: id.as_str().into(),
        action: "deleted",
        revision: None,
    };
    Ok(Applied {
        value: CommandValue::Deleted {
            kind: ProductEntityKind::Task,
            id: id.as_str().into(),
        },
        events: std::iter::once(deleted)
            .chain(conversations)
            .chain(dependents)
            .collect(),
    })
}

/// There is no current task to show, so a wrong revision is an ordinary conflict.
fn delete_unreadable(
    tx: &ProductTx<'_>,
    id: &TaskId,
    expected: Option<ExpectedRevision>,
) -> Result<Applied, CommandError> {
    let stored = tx
        .task_revision(id)?
        .ok_or_else(|| not_found("task", id.as_str()))?;
    ensure_expected_revision(expected.ok_or_else(no_revision)?, stored)?;
    delete(tx, id)
}

/// Renumbers all tasks of the status. The others keep their order among themselves, so their
/// revisions stay and nobody editing them is disturbed. Returns whether the task moved.
fn reorder(
    tx: &ProductTx<'_>,
    task: &mut ProductTask,
    after: Option<&TaskId>,
) -> Result<bool, CommandError> {
    let mut group: Vec<ProductTask> = tx.project_tasks(&task.project_id)?;
    group.retain(|other| other.status == task.status);
    let from = group.iter().position(|other| other.id == task.id);
    group.retain(|other| other.id != task.id);
    let to = match after {
        None => 0,
        Some(after) => {
            let place = group.iter().position(|other| &other.id == after);
            place.ok_or_else(|| {
                invalid(
                    "after",
                    "must be another task of the project with this status",
                )
            })? + 1
        }
    };
    if from == Some(to) {
        return Ok(false);
    }
    for (index, other) in group.iter().enumerate() {
        let place = if index < to { index } else { index + 1 } as i64;
        if other.sort_order != place {
            tx.renumber_task(&other.id, place)?;
        }
    }
    task.sort_order = to as i64;
    Ok(true)
}

/// Returns nothing if the conversation is linked to the task already.
fn link(
    tx: &ProductTx<'_>,
    task: &ProductTask,
    conversation: &ConversationId,
) -> Result<Option<AppliedEvent>, CommandError> {
    let link = tx
        .conversation_link(conversation)?
        .ok_or_else(|| not_found("conversation", conversation.as_str()))?;
    if link.task_id.as_ref() == Some(&task.id) {
        return Ok(None);
    }
    if link.task_id.is_some() {
        return Err(refused("the conversation belongs to another task"));
    }
    if link.project_id != task.project_id {
        return Err(refused("the conversation belongs to another project"));
    }
    let revision = tx.set_conversation_task(conversation, Some(&task.id))?;
    Ok(Some(conversation_event(conversation, LINKED, revision)))
}

/// Returns nothing if the conversation is not linked to any task.
fn unlink(
    tx: &ProductTx<'_>,
    task: &TaskId,
    conversation: &ConversationId,
) -> Result<Option<AppliedEvent>, CommandError> {
    let link = tx
        .conversation_link(conversation)?
        .ok_or_else(|| not_found("conversation", conversation.as_str()))?;
    match link.task_id {
        None => Ok(None),
        Some(linked) if &linked != task => Err(refused("the conversation belongs to another task")),
        Some(_) => {
            let revision = tx.set_conversation_task(conversation, None)?;
            Ok(Some(conversation_event(conversation, UNLINKED, revision)))
        }
    }
}

fn conversation_event(
    id: &ConversationId,
    action: &'static str,
    revision: ProductRevision,
) -> AppliedEvent {
    AppliedEvent {
        entity: ProductEntityKind::Conversation,
        entity_id: id.as_str().into(),
        action,
        revision: Some(revision),
    }
}

fn new_criterion(text: &str) -> ProductResult<CompletionCriterion> {
    Ok(CompletionCriterion {
        id: format!("criterion-{}", uuid::Uuid::new_v4()),
        text: rules::criterion_text(text)?,
        checked_at: None,
        checked_by: None,
    })
}

fn event(task: &ProductTask, action: &'static str) -> AppliedEvent {
    AppliedEvent {
        entity: ProductEntityKind::Task,
        entity_id: task.id.as_str().into(),
        action,
        revision: Some(task.revision),
    }
}

fn applied(task: ProductTask, events: Vec<AppliedEvent>) -> Applied {
    Applied {
        value: CommandValue::Entity(Box::new(ProductEntity::Task(task))),
        events,
    }
}

fn no_revision() -> CommandError {
    invalid(
        "expected_revision",
        "changing a task needs the revision it was read at",
    )
}

fn not_found(entity: &str, id: &str) -> CommandError {
    CommandError::Product(ProductError::NotFound {
        entity: entity.into(),
        id: id.into(),
    })
}

fn refused(message: &str) -> CommandError {
    CommandError::Product(ProductError::InvalidState {
        message: message.into(),
    })
}

fn invalid(field: &str, message: &str) -> CommandError {
    CommandError::Product(rules::invalid(field, message))
}
