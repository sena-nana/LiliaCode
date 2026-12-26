use serde::{Deserialize, Serialize};

use crate::{ConversationId, LocalDate, MilestoneId, ProductRevision, ProjectId, TaskId};

/// Set by the user, never by the state of the tasks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductMilestoneStatus {
    Planned,
    Active,
    Completed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductMilestone {
    pub id: MilestoneId,
    pub project_id: ProjectId,
    pub title: String,
    pub description: Option<String>,
    pub status: ProductMilestoneStatus,
    /// Position among the milestones of the project, whatever their status.
    pub sort_order: i64,
    pub start_date: Option<LocalDate>,
    /// The last day, not before `start_date`.
    pub due_date: Option<LocalDate>,
    pub revision: ProductRevision,
}

impl ProductMilestone {
    pub fn new(
        id: MilestoneId,
        project_id: ProjectId,
        title: impl Into<String>,
    ) -> Result<Self, crate::ProductError> {
        let title = title.into();
        if title.trim().is_empty() {
            return Err(crate::ProductError::InvalidInput {
                field: "title".into(),
                message: "milestone title must not be empty".into(),
            });
        }
        Ok(Self {
            id,
            project_id,
            title,
            description: None,
            status: ProductMilestoneStatus::Planned,
            sort_order: 0,
            start_date: None,
            due_date: None,
            revision: ProductRevision::INITIAL,
        })
    }
}

/// What an agent last wrote about how a milestone is going. A newer one takes its place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MilestoneNote {
    pub milestone_id: MilestoneId,
    pub text: String,
    /// Stands for what the milestone said then, see `note_state` in `lilia-product`.
    pub milestone_state: String,
    /// The tasks the text rests on: all that were in the milestone, in their order.
    pub tasks: Vec<MilestoneNoteTask>,
    /// Where it was written. It may be gone.
    pub conversation_id: ConversationId,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MilestoneNoteTask {
    pub id: TaskId,
    /// As it was then, for when the task is gone.
    pub title: String,
    /// Stands for how the task was then.
    pub state: String,
}
