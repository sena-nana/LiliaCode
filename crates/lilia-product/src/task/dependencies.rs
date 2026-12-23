use std::collections::HashMap;

use lilia_contracts::{ProjectId, TaskId};
use lilia_storage::TaskDependencies;

use crate::{CommandError, TaskName};

/// The valid form of `depends_on` for a task, in the order storage returns it. `all` are the stored
/// tasks; the one in question may be missing because it is new.
pub(super) fn validate(
    id: &TaskId,
    project_id: &ProjectId,
    depends_on: &[TaskId],
    all: &[TaskDependencies],
) -> Result<Vec<TaskId>, CommandError> {
    let by_id: HashMap<&TaskId, &TaskDependencies> =
        all.iter().map(|task| (&task.id, task)).collect();
    let mut valid = depends_on.to_vec();
    valid.sort();
    valid.dedup();
    for dependency in &valid {
        if dependency == id {
            return Err(super::invalid(
                "depends_on",
                "a task cannot depend on itself",
            ));
        }
        let Some(task) = by_id.get(dependency) else {
            return Err(super::not_found("task", dependency.as_str()));
        };
        if &task.project_id != project_id {
            return Err(super::invalid(
                "depends_on",
                "a dependency must belong to the same project",
            ));
        }
        if let Some(cycle) = path(dependency, id, &by_id) {
            let name = |id: &TaskId| TaskName {
                id: id.clone(),
                title: by_id
                    .get(id)
                    .map(|task| task.title.clone())
                    .unwrap_or_default(),
            };
            return Err(CommandError::DependencyCycle {
                tasks: cycle.into_iter().map(name).collect(),
            });
        }
    }
    Ok(valid)
}

/// The tasks from `to` over `from` up to the last one before `to` again, if `from` depends on `to`
/// directly or through others.
fn path<'a>(
    from: &'a TaskId,
    to: &'a TaskId,
    by_id: &HashMap<&'a TaskId, &'a TaskDependencies>,
) -> Option<Vec<&'a TaskId>> {
    let mut reached_from: HashMap<&TaskId, Option<&TaskId>> = HashMap::from([(from, None)]);
    let mut open = vec![from];
    while let Some(task) = open.pop() {
        for next in by_id.get(task).map_or(&[][..], |task| &task.depends_on) {
            if next == to {
                let mut path: Vec<&TaskId> =
                    std::iter::successors(Some(task), |task| reached_from[*task]).collect();
                path.push(to);
                path.reverse();
                return Some(path);
            }
            reached_from.entry(next).or_insert_with(|| {
                open.push(next);
                Some(task)
            });
        }
    }
    None
}
