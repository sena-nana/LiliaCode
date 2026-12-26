//! Task commands: what they load, which rules apply and what they store.

mod dependencies;
mod rules;

use lilia_contracts::{
    Actor, AssignmentId, AssignmentStatus, CompletionCriterion, ConversationId, ExpectedRevision,
    ProductAssignment, ProductEntity, ProductEntityKind, ProductError, ProductResult,
    ProductRevision, ProductRole, ProductTask, ProductTaskStatus, ProjectArchiveState, TaskEvent,
    TaskId, TaskSignal,
};
use lilia_storage::{ProductTx, ensure_expected_revision};

use crate::service::{Applied, AppliedEvent, Context};
use crate::{CommandError, CommandValue, NewTask, TaskChange, asset, milestone, readiness};

pub use rules::allowed_statuses;
pub(crate) use rules::optional_text;

const DEPENDENCIES_CHANGED: &str = "dependencies_changed";
pub(crate) const MILESTONE_CHANGED: &str = "milestone_changed";
const STATUS_CHANGED: &str = "status_changed";
const LINKED: &str = "linked_to_task";
const AGENT_ASSIGNEE: &str = "agent";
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
        let tasks = tx.project_tasks(&task.project_id)?;
        task.ready_notice = !readiness(&task, &tasks).waiting_for.is_empty();
    }
    if let Some(id) = &new.milestone_id {
        milestone::expect_open(tx, &task.project_id, id)?;
        task.milestone_id = Some(id.clone());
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

/// How many tasks one command may create.
pub const NEW_TASKS_MAX: usize = 20;
/// How long all texts of the tasks of one command may be together. A person has to read them before
/// they agree.
pub const NEW_TASKS_MAX_CHARS: usize = 20_000;

pub(crate) fn create_many(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    new: &[NewTask],
) -> Result<Applied, CommandError> {
    if !(1..=NEW_TASKS_MAX).contains(&new.len()) {
        let message = format!("must be between 1 and {NEW_TASKS_MAX} tasks");
        return Err(invalid("tasks", &message));
    }
    let chars: usize = new
        .iter()
        .flat_map(|task| {
            let texts = [&task.title].into_iter().chain(&task.description);
            texts.chain(&task.tags).chain(&task.completion_criteria)
        })
        .map(|text| text.trim().chars().count())
        .sum();
    if chars > NEW_TASKS_MAX_CHARS {
        let message =
            format!("have {chars} characters together, at most {NEW_TASKS_MAX_CHARS} are possible");
        return Err(invalid("tasks", &message));
    }
    let (mut created, mut events) = (Vec::new(), Vec::new());
    for new in new {
        let applied = create(tx, context, new)?;
        if let CommandValue::Entity(task) = applied.value {
            created.push(*task);
        }
        events.extend(applied.events);
    }
    Ok(Applied {
        value: CommandValue::Entities(created),
        events,
    })
}

pub(crate) fn change(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    id: &TaskId,
    expected: Option<ExpectedRevision>,
    change: &TaskChange,
) -> Result<Applied, CommandError> {
    if matches!(change, TaskChange::Delete) && tx.task(id).is_err() {
        return delete_unreadable(tx, context, id, expected);
    }
    let stored = tx.task(id)?.ok_or_else(|| not_found("task", id.as_str()))?;
    let any_revision = matches!(
        change,
        TaskChange::LinkConversation(_)
            | TaskChange::UnlinkConversation(_)
            | TaskChange::SeeReady
            | TaskChange::ForgoReadyNotice
            | TaskChange::SetRoleAgent { .. }
    );
    match expected {
        Some(expected) if !expected.matches(stored.revision) => {
            return Err(CommandError::Stale {
                current: Box::new(ProductEntity::Task(stored)),
            });
        }
        None if !any_revision => return Err(no_revision()),
        _ => {}
    }
    if stored.archived
        && !matches!(
            change,
            TaskChange::SetArchived(_)
                | TaskChange::Delete
                | TaskChange::UnlinkConversation(_)
                | TaskChange::SeeReady
                | TaskChange::ForgoReadyNotice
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
        TaskChange::SetMilestone(milestone) => {
            if let Some(id) = milestone
                && task.milestone_id != *milestone
            {
                milestone::expect_open(tx, &task.project_id, id)?;
            }
            task.milestone_id = milestone.clone();
            MILESTONE_CHANGED
        }
        TaskChange::SetPrinciples(chosen) => {
            task.principle_ids =
                asset::validate_choice(tx, &task.project_id, chosen, &stored.principle_ids)?;
            asset::PRINCIPLES_CHANGED
        }
        TaskChange::SetReadyReminder(remind) => {
            task.remind_when_ready = *remind;
            "ready_reminder_changed"
        }
        TaskChange::SeeReady => return forget_notice(tx, stored, false),
        TaskChange::ForgoReadyNotice => return forget_notice(tx, stored, true),
        TaskChange::Reorder { after } => {
            moved = reorder(tx, &mut task, after.as_ref())?;
            "reordered"
        }
        TaskChange::SetArchived(archived) => {
            task.archived = *archived;
            if *archived { "archived" } else { "restored" }
        }
        TaskChange::Delete => {
            let open = stored.status != ProductTaskStatus::Done;
            return delete(tx, context, id, open);
        }
        TaskChange::LinkConversation(conversation) => {
            let events = link(tx, &stored, conversation)?.into_iter().collect();
            return Ok(applied(stored, events));
        }
        TaskChange::UnlinkConversation(conversation) => {
            let events = unlink(tx, id, conversation)?.into_iter().collect();
            return Ok(applied(stored, events));
        }
        TaskChange::SetRoleAgent { role, agent } => {
            let events = set_role_agent(tx, id, *role, agent.as_deref())?;
            return Ok(applied(stored, events.into_iter().collect()));
        }
    };
    if task.status != stored.status {
        task.sort_order = tx.next_sort_order(&task.project_id, task.status)?;
        if stored.status == ProductTaskStatus::Done {
            tx.owe_ready_notice_to_dependents(id)?;
        }
    }
    if (task.status, task.archived) != (stored.status, stored.archived)
        || task.depends_on != stored.depends_on
    {
        task.ready_notice = notice_after(tx, context, &stored, &task)?;
    }
    // A task can move and keep its number, if others shared it.
    if task == stored && !moved {
        return Ok(applied(stored, Vec::new()));
    }
    task.updated_at = stored.updated_at.max(context.now);
    let task = tx.update_task(task, stored.revision)?;
    let mut event = event(&task, action);
    event.signals = signals(&stored, &task, &tx.project_tasks(&task.project_id)?);
    Ok(applied(task, vec![event]))
}

/// What workflows can wait for in the change of `task`, which was `before`. `tasks` are those of
/// its project after the change.
fn signals(before: &ProductTask, task: &ProductTask, tasks: &[ProductTask]) -> Vec<TaskSignal> {
    let mut signals = Vec::new();
    if task.status == ProductTaskStatus::Done && before.status != ProductTaskStatus::Done {
        signals.push(TaskSignal {
            task_id: task.id.clone(),
            event: TaskEvent::Done,
        });
        signals.extend(ready_without(&task.id, tasks));
    }
    if before.depends_on != task.depends_on
        && readiness(task, tasks).can_start
        && !readiness(before, tasks).waiting_for.is_empty()
    {
        signals.push(ready(&task.id));
    }
    signals
}

/// The tasks that depend on `id` and wait for nothing else.
fn ready_without(id: &TaskId, tasks: &[ProductTask]) -> Vec<TaskSignal> {
    let waited = |task: &&ProductTask| task.depends_on.contains(id);
    let ready_now = |task: &&ProductTask| readiness(task, tasks).can_start;
    let tasks = tasks.iter().filter(waited).filter(ready_now);
    tasks.map(|task| ready(&task.id)).collect()
}

fn ready(id: &TaskId) -> TaskSignal {
    TaskSignal {
        task_id: id.clone(),
        event: TaskEvent::Ready,
    }
}

/// Returns nothing if the role has this agent already.
fn set_role_agent(
    tx: &ProductTx<'_>,
    task: &TaskId,
    role: ProductRole,
    agent: Option<&str>,
) -> Result<Option<AppliedEvent>, CommandError> {
    let agent = optional_text(agent);
    let assigned = tx.task_assignments(task)?;
    let assigned = assigned.into_iter().find(|one| one.role == role.as_str());
    if assigned
        .as_ref()
        .and_then(|one| one.agent_profile_id.as_ref())
        == agent.as_ref()
    {
        return Ok(None);
    }
    let (assignment, revision) = match (assigned, agent) {
        (None, None) => return Ok(None),
        (Some(assignment), None) => {
            tx.delete_assignment(&assignment.id)?;
            (assignment, None)
        }
        (Some(mut assignment), Some(agent)) => {
            assignment.agent_profile_id = Some(agent);
            let assignment = tx.update_assignment(assignment)?;
            let revision = assignment.revision;
            (assignment, Some(revision))
        }
        (None, Some(agent)) => {
            let id = AssignmentId::new(format!("{task}:{}", role.as_str()))?;
            let mut assignment =
                ProductAssignment::new(id, task.clone(), role.as_str(), AGENT_ASSIGNEE)?;
            assignment.agent_profile_id = Some(agent);
            assignment.status = AssignmentStatus::Active;
            tx.insert_assignment(&assignment)?;
            let revision = assignment.revision;
            (assignment, Some(revision))
        }
    };
    Ok(Some(AppliedEvent {
        entity: ProductEntityKind::Assignment,
        entity_id: assignment.id.as_str().into(),
        action: "agent_changed",
        revision,
        signals: Vec::new(),
    }))
}

/// Whether the user is still to be told once `task`, which was `before`, can start.
fn notice_after(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    before: &ProductTask,
    task: &ProductTask,
) -> ProductResult<bool> {
    let tasks = tx.project_tasks(&task.project_id)?;
    let (before, after) = (readiness(before, &tasks), readiness(task, &tasks));
    let waited_for = &before.waiting_for;
    if after.waiting_for.iter().any(|id| !waited_for.contains(id)) {
        return Ok(true);
    }
    if !after.waiting_for.is_empty() {
        return Ok(task.ready_notice);
    }
    // It was started or put away, or the user made it ready.
    let known = before.can_start != after.can_start
        && (before.can_start || matches!(context.actor, Actor::User));
    Ok(task.ready_notice && !known)
}

/// Nothing happens to a task that cannot start, unless `also_while_waiting`.
fn forget_notice(
    tx: &ProductTx<'_>,
    mut task: ProductTask,
    also_while_waiting: bool,
) -> Result<Applied, CommandError> {
    let tasks = tx.project_tasks(&task.project_id)?;
    if !task.ready_notice || !(also_while_waiting || readiness(&task, &tasks).can_start) {
        return Ok(applied(task, Vec::new()));
    }
    tx.set_ready_notice(&task.id, false)?;
    task.ready_notice = false;
    let events = vec![event(&task, "ready_seen")];
    Ok(applied(task, events))
}

/// `open` says that others that depend on the task had to wait for it.
fn delete(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    id: &TaskId,
    open: bool,
) -> Result<Applied, CommandError> {
    let unreferenced = tx.delete_task(id)?;
    if open && matches!(context.actor, Actor::User) {
        // The user made these ready and knows it.
        for (dependent, _) in &unreferenced.tasks {
            let dependent = TaskId::new(dependent.as_str())?;
            // One that cannot be read cannot be announced either.
            if let Ok(Some(task)) = tx.task(&dependent) {
                forget_notice(tx, task, false)?;
            }
        }
    }
    let mut signals = Vec::new();
    for (dependent, _) in unreferenced.tasks.iter().filter(|_| open) {
        if let Ok(Some(task)) = tx.task(&TaskId::new(dependent.as_str())?)
            && readiness(&task, &tx.project_tasks(&task.project_id)?).can_start
        {
            signals.push(ready(&task.id));
        }
    }
    let raised = |entity, action| {
        move |(entity_id, revision)| AppliedEvent {
            entity,
            entity_id,
            action,
            revision: Some(revision),
            signals: Vec::new(),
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
        signals,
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
    context: &Context<'_>,
    id: &TaskId,
    expected: Option<ExpectedRevision>,
) -> Result<Applied, CommandError> {
    let stored = tx
        .task_revision(id)?
        .ok_or_else(|| not_found("task", id.as_str()))?;
    ensure_expected_revision(expected.ok_or_else(no_revision)?, stored)?;
    delete(tx, context, id, true)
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
        signals: Vec::new(),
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
        signals: Vec::new(),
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

pub(crate) fn not_found(entity: &str, id: &str) -> CommandError {
    CommandError::Product(ProductError::NotFound {
        entity: entity.into(),
        id: id.into(),
    })
}

pub(crate) fn refused(message: &str) -> CommandError {
    CommandError::Product(ProductError::InvalidState {
        message: message.into(),
    })
}

pub(crate) fn invalid(field: &str, message: &str) -> CommandError {
    CommandError::Product(rules::invalid(field, message))
}
