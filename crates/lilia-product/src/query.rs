//! What follows from the stored data and is therefore not stored.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};

use lilia_contracts::{ProductTask, ProductTaskStatus, TaskId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readiness {
    /// The dependencies that are not done, a cancelled one included.
    pub waiting_for: Vec<TaskId>,
    /// The task is still to do, not archived and waits for nothing.
    pub can_start: bool,
    /// The user is still to be told that the task, which had to wait, can start.
    pub remind: bool,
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
    let can_start =
        task.status == ProductTaskStatus::Todo && !task.archived && waiting_for.is_empty();
    Readiness {
        can_start,
        remind: can_start && task.remind_when_ready && task.ready_notice,
        waiting_for,
    }
}

/// Everything that waits for `task`, directly or through others, each with the next task on its way
/// there, which is `None` for one that depends on it directly. `task` cannot depend on any of them.
/// `tasks` are those of its project.
pub fn waiting_tasks<'a>(
    task: &'a TaskId,
    tasks: &'a [ProductTask],
) -> HashMap<&'a TaskId, Option<&'a ProductTask>> {
    let mut dependents: HashMap<&TaskId, Vec<&ProductTask>> = HashMap::new();
    for other in tasks {
        for dependency in &other.depends_on {
            dependents.entry(dependency).or_default().push(other);
        }
    }
    let mut waiting = HashMap::new();
    let mut open = VecDeque::from([(task, None)]);
    while let Some((id, next)) = open.pop_front() {
        for other in dependents.get(id).into_iter().flatten() {
            if let Entry::Vacant(entry) = waiting.entry(&other.id) {
                entry.insert(next);
                open.push_back((&other.id, Some(*other)));
            }
        }
    }
    waiting
}
