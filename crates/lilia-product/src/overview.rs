//! Where a project stands. Everything follows from what is stored already.

use std::cmp::Reverse;

use lilia_contracts::{
    ConversationId, LocalDate, MilestoneId, ProductMilestoneStatus, ProductTask, ProductTaskStatus,
    TaskId, WorkflowRunId,
};

use crate::{MilestoneOverview, TaskName, readiness, visible_line};

const UNREADABLE_TASK: &str = "无法读取的任务";

/// Something that does not go on without the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attention {
    pub subject: AttentionSubject,
    pub title: String,
    pub reason: AttentionReason,
    /// Unix epoch milliseconds: when the conversation stopped, or when the task was last changed.
    /// `None` for a milestone, whose reason has a date.
    pub since: Option<i64>,
}

/// What to open.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AttentionSubject {
    Conversation(ConversationId),
    Task(TaskId),
    Milestone(MilestoneId),
    /// A run of an automation.
    Run(WorkflowRunId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttentionReason {
    Approval {
        tool: String,
        /// What the first waiting call does, on one line.
        text: String,
        /// How many calls wait besides that one.
        more: usize,
    },
    /// What the agent asks, on one line.
    Question(String),
    /// What the user is to confirm, on one line.
    Confirmation(String),
    /// A step did not say clearly whether it found problems.
    UnclearResult,
    /// A step still finds problems after the most rounds. What it found, on one line.
    TooManyRounds(Option<String>),
    /// The error of the last run, if one was recorded.
    Failed(Option<RunFailure>),
    /// The last run used up its limit.
    LimitReached,
    /// The program exited during the last run.
    Interrupted,
    /// Why, if the user said so.
    Blocked(Option<String>),
    WaitsFor(Vec<TaskName>),
    Overdue {
        days: u32,
        due: LocalDate,
        unfinished: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunFailure {
    /// The kind of the error, such as `agent.adapter.timeout`.
    pub code: String,
    pub message: String,
}

impl AttentionReason {
    fn rank(&self) -> u8 {
        match self {
            Self::Approval { .. }
            | Self::Question(_)
            | Self::Confirmation(_)
            | Self::UnclearResult
            | Self::TooManyRounds(_) => 0,
            Self::Failed(_) | Self::LimitReached | Self::Interrupted => 1,
            Self::Blocked(_) => 2,
            Self::WaitsFor(_) => 3,
            Self::Overdue { .. } => 4,
        }
    }
}

/// The tasks of a project by status, without archived ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusCounts {
    pub todo: usize,
    pub in_progress: usize,
    pub blocked: usize,
    pub done: usize,
    pub cancelled: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectOverview {
    /// The most urgent kind first, the latest first within a kind.
    pub attention: Vec<Attention>,
    pub tasks: StatusCounts,
    /// The active ones, in the order the user gave them.
    pub active_milestones: Vec<MilestoneOverview>,
}

/// `conversations` are the ones and the runs that need attention. `tasks` and `milestones` are
/// those of the project, archived tasks included.
pub fn project_overview(
    conversations: Vec<Attention>,
    tasks: &[ProductTask],
    milestones: Vec<MilestoneOverview>,
) -> ProjectOverview {
    let mut attention = conversations;
    let mut counts = StatusCounts::default();
    for task in tasks.iter().filter(|task| !task.archived) {
        *match task.status {
            ProductTaskStatus::Todo => &mut counts.todo,
            ProductTaskStatus::InProgress => &mut counts.in_progress,
            ProductTaskStatus::Blocked => &mut counts.blocked,
            ProductTaskStatus::Done => &mut counts.done,
            ProductTaskStatus::Cancelled => &mut counts.cancelled,
        } += 1;
        attention.extend(task_attention(task, tasks));
    }
    attention.extend(milestones.iter().filter_map(milestone_attention));
    for item in &mut attention {
        item.title = visible_line(&item.title);
    }
    attention.sort_by_key(|item| {
        let due = match item.reason {
            AttentionReason::Overdue { due, .. } => Some(due),
            _ => None,
        };
        (item.reason.rank(), Reverse(item.since), Reverse(due))
    });
    ProjectOverview {
        attention,
        tasks: counts,
        active_milestones: milestones
            .into_iter()
            .filter(|one| one.milestone.status == ProductMilestoneStatus::Active)
            .collect(),
    }
}

fn task_attention(task: &ProductTask, tasks: &[ProductTask]) -> Option<Attention> {
    let reason = match task.status {
        ProductTaskStatus::Done | ProductTaskStatus::Cancelled => return None,
        ProductTaskStatus::Blocked => {
            let reason = task.blocked_reason.as_deref().map(visible_line);
            AttentionReason::Blocked(reason.filter(|reason| !reason.is_empty()))
        }
        ProductTaskStatus::Todo | ProductTaskStatus::InProgress => {
            let waiting_for = readiness(task, tasks).waiting_for;
            if waiting_for.is_empty() {
                return None;
            }
            let name = |id: TaskId| TaskName {
                title: tasks.iter().find(|other| other.id == id).map_or_else(
                    || UNREADABLE_TASK.into(),
                    |other| visible_line(&other.title),
                ),
                id,
            };
            AttentionReason::WaitsFor(waiting_for.into_iter().map(name).collect())
        }
    };
    Some(Attention {
        subject: AttentionSubject::Task(task.id.clone()),
        title: task.title.clone(),
        reason,
        since: Some(task.updated_at),
    })
}

fn milestone_attention(overview: &MilestoneOverview) -> Option<Attention> {
    Some(Attention {
        subject: AttentionSubject::Milestone(overview.milestone.id.clone()),
        title: overview.milestone.title.clone(),
        reason: AttentionReason::Overdue {
            days: overview.overdue_days?,
            due: overview.milestone.due_date?,
            unfinished: overview.progress.unfinished.len(),
        },
        since: None,
    })
}
