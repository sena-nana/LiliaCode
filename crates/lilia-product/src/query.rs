//! What follows from the stored data and is therefore not stored.

use lilia_contracts::{ProductTask, ProductTaskStatus, TaskId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readiness {
    /// The dependencies that are not done, a cancelled one included.
    pub waiting_for: Vec<TaskId>,
    /// The task is still to do, not archived and waits for nothing.
    pub can_start: bool,
}

/// `tasks` are those of the project of `task`. Not to be confused with
/// [`ProductTaskStatus::Blocked`], which the user sets.
pub fn readiness(task: &ProductTask, tasks: &[ProductTask]) -> Readiness {
    let is_done = |id: &TaskId| {
        tasks
            .iter()
            .any(|other| &other.id == id && other.status == ProductTaskStatus::Done)
    };
    let waiting_for: Vec<TaskId> = task
        .depends_on
        .iter()
        .filter(|id| !is_done(id))
        .cloned()
        .collect();
    Readiness {
        can_start: task.status == ProductTaskStatus::Todo
            && !task.archived
            && waiting_for.is_empty(),
        waiting_for,
    }
}
