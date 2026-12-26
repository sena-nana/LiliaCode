use std::sync::Arc;

use lilia_contracts::{
    ConflictKind, ConversationId, MilestoneId, ProductConversation, ProductError, ProductMilestone,
    ProductResult, ProductTask, ProjectId, TaskId,
};
use lilia_product::{CommandError, ProductService, accepts_tasks};
use mutsuki_agent_contracts::{AgentError, AgentResult};

use crate::text::{block, line, shown};

/// Where a session works, as the host has stored it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskScope {
    pub project_id: ProjectId,
    pub conversation_id: ConversationId,
    /// The task the conversation is linked to.
    pub task_id: Option<TaskId>,
}

impl From<&ProductConversation> for TaskScope {
    fn from(conversation: &ProductConversation) -> Self {
        Self {
            project_id: conversation.project_id.clone(),
            conversation_id: conversation.id.clone(),
            task_id: conversation.task_id.clone(),
        }
    }
}

/// Finds the scope of an agent session. It is asked for every call, because the link of the
/// conversation can change in between. `None` for a session without a conversation.
pub type ScopeResolver = Arc<dyn Fn(&str) -> ProductResult<Option<TaskScope>> + Send + Sync>;

pub(crate) fn resolve(scopes: &ScopeResolver, session: Option<&str>) -> AgentResult<TaskScope> {
    let session = session
        .map(str::trim)
        .filter(|session| !session.is_empty())
        .ok_or_else(no_scope)?;
    scopes(session).map_err(product_error)?.ok_or_else(no_scope)
}

fn no_scope() -> AgentError {
    AgentError::new(
        "task.scope.missing",
        "task tools work only in a conversation of a project",
    )
}

pub(crate) fn task_in_scope(
    service: &ProductService,
    scope: &TaskScope,
    id: &TaskId,
) -> AgentResult<ProductTask> {
    let task = service.task(id).map_err(product_error)?;
    if task.project_id != scope.project_id {
        return Err(AgentError::new(
            "task.scope.other_project",
            format!(
                "task `{id}` belongs to another project; only tasks of this conversation's \
                 project can be read or changed"
            ),
        ));
    }
    Ok(shown(task))
}

/// All milestones of the project, with text that is safe to show.
pub(crate) fn milestones_in_scope(
    service: &ProductService,
    scope: &TaskScope,
) -> AgentResult<Vec<ProductMilestone>> {
    let mut milestones = service
        .milestones_in_project(&scope.project_id)
        .map_err(product_error)?;
    for milestone in &mut milestones {
        milestone.title = line(&milestone.title);
        milestone.description = milestone.description.as_deref().map(block);
    }
    Ok(milestones)
}

pub(crate) fn milestone<'a>(
    milestones: &'a [ProductMilestone],
    id: &MilestoneId,
) -> AgentResult<&'a ProductMilestone> {
    let found = milestones.iter().find(|milestone| &milestone.id == id);
    found.ok_or_else(|| AgentError::not_found(format!("the project has no milestone `{id}`")))
}

/// `None` for a milestone that takes no tasks of the project, whatever the reason.
pub(crate) fn open_milestone<'a>(
    milestones: &'a [ProductMilestone],
    id: &MilestoneId,
) -> Option<&'a ProductMilestone> {
    let mut open = milestones.iter().filter(|one| accepts_tasks(one));
    open.find(|milestone| &milestone.id == id)
}

pub(crate) fn product_error(error: ProductError) -> AgentError {
    let message = error.to_string();
    match error {
        ProductError::InvalidInput { .. } => AgentError::invalid_input(message),
        ProductError::NotFound { .. } => AgentError::not_found(message),
        ProductError::Conflict {
            conflict: ConflictKind::DuplicateIdempotency,
            ..
        } => AgentError::new(
            "task.call_reused",
            "another change was already made under this call; nothing was written, make a new call",
        ),
        ProductError::Conflict { .. } => AgentError::new("task.conflict", message),
        ProductError::InvalidState { .. } => AgentError::new("task.invalid_state", message),
        ProductError::PermissionDenied { .. } => AgentError::new("task.denied", message),
        ProductError::Unavailable { .. } => AgentError::new("task.unavailable", message),
    }
}

pub(crate) fn command_error(error: CommandError) -> AgentError {
    match error {
        CommandError::Product(error) => product_error(error),
        CommandError::DependencyCycle { .. } => {
            AgentError::new("task.dependency_cycle", error.to_string())
        }
        CommandError::UnfinishedTasks { .. } => {
            AgentError::new("task.invalid_state", error.to_string())
        }
        CommandError::NoteOutdated => AgentError::new("task.stale", error.to_string()),
        CommandError::Stale { .. } => AgentError::new("task.stale", error.to_string()),
    }
}
