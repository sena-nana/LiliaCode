use lilia_contracts::{
    Actor, AgentSessionRef, CompletionCriterion, ExpectedRevision, IdempotencyKey,
    ProductCommandMeta, ProductTask, ProductTaskPriority,
};
use lilia_product::{
    CommandError, CommandOutcome, NewTask, ProductCommand, ProductService, TaskChange, TaskPatch,
};
use mutsuki_agent_contracts::{AgentError, AgentResult, PermissionRequest};
use serde_json::{Value, json};

use crate::input::{CreateInput, UpdateAction, WriteInput};
use crate::scope::{
    command_error, milestones_in_scope, open_milestone, product_error, task_in_scope,
};
use crate::text::shown;
use crate::view;
use crate::{Outdated, TaskScope};

/// A call to be approved. The same call always yields the same key, however often it runs.
pub(crate) struct Call {
    actor: Actor,
    identity: String,
}

impl Call {
    /// The call id alone would not do: some providers number the calls of every answer from zero.
    /// The turn and the version of the approval tell those apart and survive a resumed turn.
    pub fn new(request: &PermissionRequest) -> AgentResult<Self> {
        let session = AgentSessionRef::new(&request.session_id).map_err(product_error)?;
        Ok(Self {
            identity: json!([
                "agent-call",
                request.session_id,
                request.turn_id,
                request.version,
                request.action_id
            ])
            .to_string(),
            actor: Actor::Agent { session },
        })
    }

    fn meta(&self, expected_revision: Option<ExpectedRevision>) -> AgentResult<ProductCommandMeta> {
        let key = IdempotencyKey::new(&self.identity).map_err(product_error)?;
        let mut meta = ProductCommandMeta::create(&self.identity, key).map_err(product_error)?;
        meta.actor = Some(self.actor.clone());
        meta.expected_revision = expected_revision;
        Ok(meta)
    }
}

pub(crate) fn run(
    service: &ProductService,
    scope: &TaskScope,
    call: &Call,
    input: WriteInput,
) -> AgentResult<Value> {
    let (command, revision) = command(scope, input);
    let done = match &command {
        ProductCommand::CreateTask(_) => "created",
        ProductCommand::ChangeTask { id, .. } => {
            task_in_scope(service, scope, id)?;
            "updated"
        }
        ProductCommand::CreateMilestone(_)
        | ProductCommand::ChangeMilestone { .. }
        | ProductCommand::ChangeConversation { .. } => {
            unreachable!("no tool changes milestones or conversations")
        }
    };
    match service.execute(&call.meta(revision)?, &command) {
        Ok(outcome) => Ok(written(&outcome, done)),
        Err(error) => match error.current_task() {
            Some(current) => Ok(json!({
                "result": "stale",
                "message": "Nothing was written, because the task was changed since you read it. \
                            `task` is how it is now. Check whether the change still makes sense, \
                            then call again with its revision.",
                "task": view::task(&shown(current.clone())),
            })),
            None => Err(refusal(service, scope, &command, error)),
        },
    }
}

/// Refuses what [`run`] would refuse now. A task that was changed since the model read it is no
/// refusal: the model then gets the current one. A revision that the task never had is one.
pub(crate) fn would_apply(
    service: &ProductService,
    scope: &TaskScope,
    call: &Call,
    input: WriteInput,
) -> AgentResult<()> {
    let (command, revision) = command(scope, input);
    let Err(error) = service.check(&call.meta(revision)?, &command) else {
        return Ok(());
    };
    match (revision, error.current_task()) {
        (Some(given), Some(task)) if given.get() > task.revision.get() => {
            Err(unknown_revision(given, task))
        }
        (_, Some(_)) => Ok(()),
        _ => Err(refusal(service, scope, &command, error)),
    }
}

fn refusal(
    service: &ProductService,
    scope: &TaskScope,
    command: &ProductCommand,
    error: CommandError,
) -> AgentError {
    let target = match command {
        ProductCommand::CreateTask(new) => new.milestone_id.as_ref(),
        ProductCommand::ChangeTask {
            change: TaskChange::SetMilestone(id),
            ..
        } => id.as_ref(),
        _ => None,
    };
    if let Some(id) = target
        && let Ok(milestones) = milestones_in_scope(service, scope)
        && open_milestone(&milestones, id).is_none()
    {
        return AgentError::new("task.milestone_closed", Outdated::Milestone.refusal());
    }
    command_error(error)
}

pub(crate) fn unknown_revision(given: ExpectedRevision, task: &ProductTask) -> AgentError {
    AgentError::new(
        "task.revision_unknown",
        format!(
            "revision {} of the task does not exist yet, it is at {}; read it with task.get",
            given.get(),
            task.revision.get()
        ),
    )
}

fn command(scope: &TaskScope, input: WriteInput) -> (ProductCommand, Option<ExpectedRevision>) {
    let (id, revision, change) = match input {
        WriteInput::Create(input) => {
            return (ProductCommand::CreateTask(new_task(scope, input)), None);
        }
        WriteInput::Update(input) => (
            input.task_id,
            input.revision,
            update_change(scope, input.action),
        ),
        WriteInput::Progress(input) => (
            input.task_id,
            input.revision,
            TaskChange::SetProgress {
                check: input.check,
                uncheck: input.uncheck,
                status: input.status,
                blocked_reason: input.blocked_reason,
            },
        ),
    };
    (ProductCommand::ChangeTask { id, change }, Some(revision))
}

fn new_task(scope: &TaskScope, input: CreateInput) -> NewTask {
    NewTask {
        project_id: scope.project_id.clone(),
        title: input.title,
        description: input.description,
        priority: input.priority.unwrap_or(ProductTaskPriority::Normal),
        tags: input.tags,
        completion_criteria: input.completion_criteria,
        depends_on: input.depends_on,
        milestone_id: input.milestone_id,
        conversation: input
            .link_conversation
            .then(|| scope.conversation_id.clone()),
    }
}

/// The task is as the command left it, also when the command ran before. With a newer revision the
/// model could overwrite changes it has not read.
fn written(outcome: &CommandOutcome, done: &str) -> Value {
    let result = if outcome.duplicate {
        "already_applied"
    } else if outcome.events.is_empty() {
        "unchanged"
    } else {
        done
    };
    json!({ "result": result, "task": outcome.task().map(view::receipt) })
}

fn update_change(scope: &TaskScope, action: UpdateAction) -> TaskChange {
    match action {
        UpdateAction::Edit {
            title,
            description,
            priority,
            tags,
        } => TaskChange::Edit(TaskPatch {
            title,
            description: description.map(Some),
            priority,
            tags,
        }),
        UpdateAction::SetDependencies { depends_on } => TaskChange::SetDependencies(depends_on),
        UpdateAction::SetMilestone { milestone_id } => TaskChange::SetMilestone(milestone_id),
        UpdateAction::AddCriterion { text } => TaskChange::AddCriterion { text },
        UpdateAction::EditCriterion { criterion_id, text } => TaskChange::EditCriterion {
            id: criterion_id,
            text,
        },
        UpdateAction::RemoveCriterion { criterion_id } => {
            TaskChange::RemoveCriterion { id: criterion_id }
        }
        UpdateAction::LinkConversation {} => {
            TaskChange::LinkConversation(scope.conversation_id.clone())
        }
    }
}

pub(crate) fn criterion<'a>(
    task: &'a ProductTask,
    id: &str,
) -> AgentResult<&'a CompletionCriterion> {
    task.completion_criteria
        .iter()
        .find(|criterion| criterion.id == id)
        .ok_or_else(|| {
            AgentError::not_found(format!("the task has no completion criterion `{id}`"))
        })
}
