use lilia_contracts::{
    ConversationId, LocalDate, MilestoneId, ProductMilestoneStatus, ProductRole,
    ProductTaskPriority, ProductTaskStatus, ProjectId, TaskId,
};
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
    /// Takes no expected revision. The new milestone is the last one of its project.
    CreateMilestone(NewMilestone),
    ChangeMilestone {
        id: MilestoneId,
        change: MilestoneChange,
    },
    ChangeConversation {
        id: ConversationId,
        change: ConversationChange,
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
    /// Of the same project and still open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<MilestoneId>,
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
            milestone_id: None,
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

/// Every change needs the expected revision of the task, except for those that leave it as it is:
/// the two about the link of a conversation, the two about the notice that the task can start and
/// the one about the agent of a role.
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
    /// Puts the task into a milestone of its project that is still open, in place of the one it has,
    /// or into none.
    SetMilestone(Option<MilestoneId>),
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
    /// Which agent has a role in the task, by the name of its configuration. `None` is the default
    /// one. Runs that started keep the agents they have.
    SetRoleAgent {
        role: ProductRole,
        agent: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewMilestone {
    pub project_id: ProjectId,
    pub title: String,
    pub description: Option<String>,
    pub start_date: Option<LocalDate>,
    pub due_date: Option<LocalDate>,
}

impl NewMilestone {
    pub fn new(project_id: ProjectId, title: impl Into<String>) -> Self {
        Self {
            project_id,
            title: title.into(),
            description: None,
            start_date: None,
            due_date: None,
        }
    }
}

/// Fields left at `None` stay as they are, `Some(None)` removes the value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MilestonePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_date: Option<Option<LocalDate>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_date: Option<Option<LocalDate>>,
}

/// Every change needs the expected revision of the milestone. None of them changes a task, except
/// that [`MilestoneChange::Delete`] takes its tasks out of the milestone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneChange {
    Edit(MilestonePatch),
    /// See [`crate::allowed_milestone_statuses`].
    SetStatus {
        status: ProductMilestoneStatus,
        /// The user knows that tasks are unfinished and completes the milestone all the same.
        /// Without it that is [`crate::CommandError::UnfinishedTasks`].
        despite_unfinished: bool,
    },
    /// Moves the milestone behind `after`, which is of the same project, or to the front.
    Reorder {
        after: Option<MilestoneId>,
    },
    Delete,
}

/// Every change needs the expected revision of the conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationChange {
    /// Replaces all labels. One that differs only in case from a label in use is that label.
    SetLabels(Vec<String>),
}
