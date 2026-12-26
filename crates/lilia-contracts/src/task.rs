use serde::{Deserialize, Serialize};

use crate::{
    Actor, AssignmentId, MilestoneId, ProductError, ProductResult, ProductRevision, ProjectAssetId,
    ProjectId, TaskId, WorkflowId,
};

/// Set by the user, never by a finished turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductTaskStatus {
    Todo,
    InProgress,
    Blocked,
    Done,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductTaskPriority {
    Low,
    Normal,
    High,
    Urgent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionCriterion {
    /// Unique within its task. It survives reordering and edits of the text.
    pub id: String,
    pub text: String,
    /// Unix epoch milliseconds. `None` while the criterion is unchecked.
    #[serde(default)]
    pub checked_at: Option<i64>,
    #[serde(default)]
    pub checked_by: Option<Actor>,
}

/// Something to get done in a project. Conversations may link to it, see
/// [`crate::ProductConversation::task_id`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductTask {
    pub id: TaskId,
    pub project_id: ProjectId,
    pub title: String,
    pub description: Option<String>,
    pub status: ProductTaskStatus,
    pub priority: ProductTaskPriority,
    pub assignment_id: Option<AssignmentId>,
    pub completion_criteria: Vec<CompletionCriterion>,
    pub milestone_id: Option<MilestoneId>,
    pub workflow_id: Option<WorkflowId>,
    pub agent_profile_id: Option<String>,
    pub blocked_reason: Option<String>,
    pub depends_on: Vec<TaskId>,
    /// Whether the user wants to be told once the task can start.
    #[serde(default = "yes")]
    pub remind_when_ready: bool,
    /// Set while the task waits for others and until the user knows that it can start.
    #[serde(default)]
    pub ready_notice: bool,
    /// Position among the tasks of the same status.
    pub sort_order: i64,
    pub archived: bool,
    pub tags: Vec<String>,
    /// The design principles chosen for the task, in the order of the choice.
    #[serde(default)]
    pub principle_ids: Vec<ProjectAssetId>,
    /// Unix epoch milliseconds. Hosts set this through their clock port.
    pub created_at: i64,
    /// Unix epoch milliseconds.
    pub updated_at: i64,
    pub revision: ProductRevision,
}

fn yes() -> bool {
    true
}

impl ProductTask {
    pub fn new(id: TaskId, project_id: ProjectId, title: impl Into<String>) -> ProductResult<Self> {
        let title = title.into();
        if title.trim().is_empty() {
            return Err(ProductError::InvalidInput {
                field: "title".into(),
                message: "task title must not be empty".into(),
            });
        }
        Ok(Self {
            id,
            project_id,
            title,
            description: None,
            status: ProductTaskStatus::Todo,
            priority: ProductTaskPriority::Normal,
            assignment_id: None,
            completion_criteria: Vec::new(),
            milestone_id: None,
            workflow_id: None,
            agent_profile_id: None,
            blocked_reason: None,
            depends_on: Vec::new(),
            remind_when_ready: true,
            ready_notice: false,
            sort_order: 0,
            archived: false,
            tags: Vec::new(),
            principle_ids: Vec::new(),
            created_at: 0,
            updated_at: 0,
            revision: ProductRevision::INITIAL,
        })
    }
}
