//! Milestone commands. Which tasks belong to a milestone is a field of the tasks, see
//! [`crate::TaskChange::SetMilestone`].

mod note;
mod progress;
mod prompt;

use lilia_contracts::{
    ExpectedRevision, MilestoneId, ProductEntity, ProductEntityKind, ProductMilestone,
    ProductMilestoneStatus, ProductTask, ProjectArchiveState, ProjectId,
};
use lilia_storage::ProductTx;

use crate::service::{Applied, AppliedEvent};
use crate::task::{MILESTONE_CHANGED, invalid, not_found, optional_text, refused};
use crate::{CommandError, CommandValue, MilestoneChange, MilestonePatch, NewMilestone, TaskName};

pub(crate) use note::save as save_note;
pub use note::{MILESTONE_NOTE_MAX_CHARS, MILESTONE_NOTE_SAVED, NoteState, note_basis, note_state};
pub use progress::{
    MilestoneOverview, MilestoneProgress, TaskCounts, milestone_overview, milestone_progress,
    tasks_to_add,
};
pub use prompt::{milestone_note_prompt, milestone_prompt};

/// The statuses a user may choose for a milestone that has `status` now. A completed or cancelled
/// one must be reopened first.
pub fn allowed_milestone_statuses(
    status: ProductMilestoneStatus,
) -> &'static [ProductMilestoneStatus] {
    use ProductMilestoneStatus::{Active, Cancelled, Completed, Planned};
    match status {
        Planned => &[Active, Completed, Cancelled],
        Active => &[Planned, Completed, Cancelled],
        Completed | Cancelled => &[Planned, Active],
    }
}

pub(crate) fn create(tx: &ProductTx<'_>, new: &NewMilestone) -> Result<Applied, CommandError> {
    let project = tx
        .project(&new.project_id)?
        .ok_or_else(|| not_found("project", new.project_id.as_str()))?;
    if project.archive == ProjectArchiveState::Archived {
        return Err(refused("an archived project takes no new milestones"));
    }
    let id = MilestoneId::new(format!("milestone-{}", uuid::Uuid::new_v4()))?;
    let mut milestone = ProductMilestone::new(id, new.project_id.clone(), title(&new.title)?)?;
    milestone.description = optional_text(new.description.as_deref());
    milestone.start_date = new.start_date;
    milestone.due_date = new.due_date;
    expect_dates_in_order(&milestone)?;
    let last = tx.project_milestones(&milestone.project_id)?.pop();
    milestone.sort_order = last.map_or(0, |last| last.sort_order + 1);
    tx.insert_milestone(&milestone)?;
    let events = vec![event(&milestone, "created")];
    Ok(applied(milestone, events))
}

pub(crate) fn change(
    tx: &ProductTx<'_>,
    id: &MilestoneId,
    expected: Option<ExpectedRevision>,
    change: &MilestoneChange,
) -> Result<Applied, CommandError> {
    let stored = tx
        .milestone(id)?
        .ok_or_else(|| not_found("milestone", id.as_str()))?;
    let expected = expected.ok_or_else(|| {
        invalid(
            "expected_revision",
            "changing a milestone needs the revision it was read at",
        )
    })?;
    if !expected.matches(stored.revision) {
        return Err(CommandError::Stale {
            current: Box::new(ProductEntity::Milestone(stored)),
        });
    }

    let mut milestone = stored.clone();
    let mut moved = false;
    let action = match change {
        MilestoneChange::Edit(patch) => {
            edit(&mut milestone, patch)?;
            "edited"
        }
        MilestoneChange::SetStatus {
            status,
            despite_unfinished,
        } => {
            if *status != stored.status {
                if !allowed_milestone_statuses(stored.status).contains(status) {
                    return Err(closed());
                }
                if *status == ProductMilestoneStatus::Completed && !despite_unfinished {
                    expect_no_unfinished_tasks(tx, &stored)?;
                }
            }
            milestone.status = *status;
            "status_changed"
        }
        MilestoneChange::Reorder { after } => {
            moved = reorder(tx, &mut milestone, after.as_ref())?;
            "reordered"
        }
        MilestoneChange::Delete => return delete(tx, id),
    };
    // A milestone can move and keep its number, if others shared it.
    if milestone == stored && !moved {
        return Ok(applied(stored, Vec::new()));
    }
    let milestone = tx.update_milestone(milestone, stored.revision)?;
    let events = vec![event(&milestone, action)];
    Ok(applied(milestone, events))
}

pub(crate) fn expect_open(
    tx: &ProductTx<'_>,
    project: &ProjectId,
    id: &MilestoneId,
) -> Result<(), CommandError> {
    let milestone = tx
        .milestone(id)?
        .ok_or_else(|| not_found("milestone", id.as_str()))?;
    if &milestone.project_id != project {
        return Err(invalid(
            "milestone_id",
            "a task and its milestone must belong to the same project",
        ));
    }
    if !accepts_tasks(&milestone) {
        return Err(closed());
    }
    Ok(())
}

/// Whether tasks can be put into the milestone. Those of a completed or cancelled one stay in it.
pub fn accepts_tasks(milestone: &ProductMilestone) -> bool {
    use ProductMilestoneStatus::{Active, Planned};
    matches!(milestone.status, Planned | Active)
}

fn edit(milestone: &mut ProductMilestone, patch: &MilestonePatch) -> Result<(), CommandError> {
    if let Some(new) = &patch.title {
        milestone.title = title(new)?;
    }
    if let Some(description) = &patch.description {
        milestone.description = optional_text(description.as_deref());
    }
    if let Some(date) = patch.start_date {
        milestone.start_date = date;
    }
    if let Some(date) = patch.due_date {
        milestone.due_date = date;
    }
    expect_dates_in_order(milestone)
}

fn title(text: &str) -> Result<String, CommandError> {
    optional_text(Some(text)).ok_or_else(|| invalid("title", "milestone title must not be empty"))
}

fn expect_dates_in_order(milestone: &ProductMilestone) -> Result<(), CommandError> {
    match (milestone.start_date, milestone.due_date) {
        (Some(start), Some(due)) if due < start => Err(invalid(
            "due_date",
            &format!("the end date {due} is before the start date {start}"),
        )),
        _ => Ok(()),
    }
}

fn expect_no_unfinished_tasks(
    tx: &ProductTx<'_>,
    milestone: &ProductMilestone,
) -> Result<(), CommandError> {
    let mut tasks = tx.project_tasks(&milestone.project_id)?;
    let unfinished = milestone_progress(&milestone.id, &tasks).unfinished;
    tasks.retain(|task| unfinished.contains(&task.id));
    if tasks.is_empty() {
        return Ok(());
    }
    let name = |task: ProductTask| TaskName {
        id: task.id,
        title: task.title,
    };
    Err(CommandError::UnfinishedTasks {
        tasks: tasks.into_iter().map(name).collect(),
    })
}

/// As with tasks, the others keep their revisions. Returns whether the milestone moved.
fn reorder(
    tx: &ProductTx<'_>,
    milestone: &mut ProductMilestone,
    after: Option<&MilestoneId>,
) -> Result<bool, CommandError> {
    let mut others = tx.project_milestones(&milestone.project_id)?;
    let from = others.iter().position(|other| other.id == milestone.id);
    others.retain(|other| other.id != milestone.id);
    let to = match after {
        None => 0,
        Some(after) => {
            let place = others.iter().position(|other| &other.id == after);
            place.ok_or_else(|| invalid("after", "must be another milestone of the project"))? + 1
        }
    };
    if from == Some(to) {
        return Ok(false);
    }
    for (index, other) in others.into_iter().enumerate() {
        let place = if index < to { index } else { index + 1 } as i64;
        if other.sort_order != place {
            tx.renumber_milestone(other, place)?;
        }
    }
    milestone.sort_order = to as i64;
    Ok(true)
}

fn delete(tx: &ProductTx<'_>, id: &MilestoneId) -> Result<Applied, CommandError> {
    let tasks = tx.delete_milestone(id)?.into_iter();
    let deleted = AppliedEvent {
        entity: ProductEntityKind::Milestone,
        entity_id: id.as_str().into(),
        action: "deleted",
        revision: None,
        signals: Vec::new(),
    };
    let unlinked = tasks.map(|(entity_id, revision)| AppliedEvent {
        entity: ProductEntityKind::Task,
        entity_id,
        action: MILESTONE_CHANGED,
        revision: Some(revision),
        signals: Vec::new(),
    });
    Ok(Applied {
        value: CommandValue::Deleted {
            kind: ProductEntityKind::Milestone,
            id: id.as_str().into(),
        },
        events: std::iter::once(deleted).chain(unlinked).collect(),
    })
}

fn event(milestone: &ProductMilestone, action: &'static str) -> AppliedEvent {
    AppliedEvent {
        entity: ProductEntityKind::Milestone,
        entity_id: milestone.id.as_str().into(),
        action,
        revision: Some(milestone.revision),
        signals: Vec::new(),
    }
}

fn applied(milestone: ProductMilestone, events: Vec<AppliedEvent>) -> Applied {
    Applied {
        value: CommandValue::Entity(Box::new(ProductEntity::Milestone(milestone))),
        events,
    }
}

fn closed() -> CommandError {
    refused("a completed or cancelled milestone must be reopened first")
}
