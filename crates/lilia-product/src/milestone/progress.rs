use lilia_contracts::{
    LocalDate, MilestoneId, ProductMilestone, ProductTask, ProductTaskStatus, TaskId,
};

use super::accepts_tasks;
use crate::readiness;

/// How far the tasks of a milestone are. An archived task counts by its status like any other: it
/// was put out of sight, not finished or given up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MilestoneProgress {
    /// `None` if there is no task or only cancelled ones.
    pub counts: Option<TaskCounts>,
    /// Neither done nor cancelled.
    pub unfinished: Vec<TaskId>,
    /// The unfinished ones that the user marked as blocked.
    pub blocked: Vec<TaskId>,
    /// The unfinished ones that wait for tasks they depend on. They can be blocked as well.
    pub waiting: Vec<TaskId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TaskCounts {
    pub done: usize,
    /// All that are not cancelled.
    pub total: usize,
}

/// A milestone with everything that follows from its tasks and the date.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MilestoneOverview {
    pub milestone: ProductMilestone,
    pub progress: MilestoneProgress,
    /// How many days ago the last day of the milestone was, from 1. Only while it is open.
    pub overdue_days: Option<u32>,
    /// Every task is done and only the user has yet to complete the milestone.
    pub can_complete: bool,
}

/// `tasks` are those of the project, archived ones included. `today` is the date where the user is.
pub fn milestone_overview(
    milestone: ProductMilestone,
    tasks: &[ProductTask],
    today: LocalDate,
) -> MilestoneOverview {
    let is_open = accepts_tasks(&milestone);
    let progress = milestone_progress(&milestone.id, tasks);
    let days = milestone.due_date.map_or(0, |due| due.days_until(today));
    MilestoneOverview {
        overdue_days: u32::try_from(days).ok().filter(|days| is_open && *days > 0),
        can_complete: is_open && progress.counts.is_some() && progress.unfinished.is_empty(),
        milestone,
        progress,
    }
}

/// `tasks` are those of the project, archived ones included.
pub fn milestone_progress(id: &MilestoneId, tasks: &[ProductTask]) -> MilestoneProgress {
    let mut progress = MilestoneProgress::default();
    for task in tasks
        .iter()
        .filter(|task| task.milestone_id.as_ref() == Some(id))
        .filter(|task| task.status != ProductTaskStatus::Cancelled)
    {
        let counts = progress.counts.get_or_insert_default();
        counts.total += 1;
        if task.status == ProductTaskStatus::Done {
            counts.done += 1;
            continue;
        }
        progress.unfinished.push(task.id.clone());
        if task.status == ProductTaskStatus::Blocked {
            progress.blocked.push(task.id.clone());
        }
        if !readiness(task, tasks).waiting_for.is_empty() {
            progress.waiting.push(task.id.clone());
        }
    }
    progress
}

/// The tasks a user can put into a milestone, in the order of `tasks`, which are those of the
/// project. One that is in another milestone would move.
pub fn tasks_to_add<'a>(id: &MilestoneId, tasks: &'a [ProductTask]) -> Vec<&'a ProductTask> {
    tasks
        .iter()
        .filter(|task| !task.archived && task.milestone_id.as_ref() != Some(id))
        .collect()
}
