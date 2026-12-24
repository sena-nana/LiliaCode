use lilia_contracts::{ConversationId, ProductTaskPriority, ProductTaskStatus, ProjectId, TaskId};
use serde::Serialize;

/// What someone wants to change. Who wants it is in [`lilia_contracts::ProductCommandMeta`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductCommand {
    /// Takes no expected revision.
    CreateTask(NewTask),
    ChangeTask {
        id: TaskId,
        change: TaskChange,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewTask {
    pub project_id: ProjectId,
    pub title: String,
    pub description: Option<String>,
    pub priority: ProductTaskPriority,
    pub tags: Vec<String>,
    pub completion_criteria: Vec<String>,
    pub depends_on: Vec<TaskId>,
    /// The conversation the task is made from. It is linked together with the creation.
    pub conversation: Option<ConversationId>,
}

impl NewTask {
    pub fn new(project_id: ProjectId, title: impl Into<String>) -> Self {
        Self {
            project_id,
            title: title.into(),
            description: None,
            priority: ProductTaskPriority::Normal,
            tags: Vec::new(),
            completion_criteria: Vec::new(),
            depends_on: Vec::new(),
            conversation: None,
        }
    }
}

/// Fields left at `None` stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TaskPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `Some(None)` removes the description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<ProductTaskPriority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

/// Every change needs the expected revision of the task, except for the two that change only the
/// link of a conversation and the two about the notice that it can start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskChange {
    Edit(TaskPatch),
    /// The task goes to the end of its new status. See [`crate::allowed_statuses`].
    SetStatus {
        status: ProductTaskStatus,
        /// Only with [`ProductTaskStatus::Blocked`].
        blocked_reason: Option<String>,
    },
    /// The new criterion is the last one.
    AddCriterion {
        text: String,
    },
    /// A different text clears the check.
    EditCriterion {
        id: String,
        text: String,
    },
    RemoveCriterion {
        id: String,
    },
    SetCriterionChecked {
        id: String,
        checked: bool,
    },
    /// Checks criteria and sets the status in one step: either all of it happens or nothing.
    SetProgress {
        check: Vec<String>,
        uncheck: Vec<String>,
        /// `None` keeps it, also when all criteria are checked.
        status: Option<ProductTaskStatus>,
        /// Only with [`ProductTaskStatus::Blocked`].
        blocked_reason: Option<String>,
    },
    /// Replaces all dependencies.
    SetDependencies(Vec<TaskId>),
    /// Whether to tell the user once everything the task depends on is done.
    SetReadyReminder(bool),
    /// The user knows that the task can start. Does nothing while it cannot, and leaves the
    /// revision as it is.
    SeeReady,
    /// The user started the task although it waits, so the end of that wait is no news. A later wait
    /// is announced again. Leaves the revision as it is.
    ForgoReadyNotice,
    /// Moves the task behind `after`, which has the same status, or to the front.
    Reorder {
        after: Option<TaskId>,
    },
    SetArchived(bool),
    Delete,
    LinkConversation(ConversationId),
    UnlinkConversation(ConversationId),
}
