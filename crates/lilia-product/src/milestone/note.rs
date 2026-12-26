//! What an agent wrote about how a milestone is going, and whether that still fits.

use std::collections::BTreeMap;

use lilia_contracts::{
    MilestoneId, MilestoneNote, MilestoneNoteTask, ProductMilestone, ProductTask, TaskId,
};
use lilia_storage::ProductTx;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{applied, event};
use crate::service::{Applied, Context};
use crate::task::{invalid, not_found, optional_text};
use crate::{CommandError, NewMilestoneNote, readiness};

pub const MILESTONE_NOTE_MAX_CHARS: usize = 2_000;
/// The action of the event about a saved note. The milestone itself is then unchanged.
pub const MILESTONE_NOTE_SAVED: &str = "note_saved";
/// Goes into every digest. Raise it when a digest covers something else or means something else, so
/// that older notes count as outdated and never as current by mistake.
const DIGEST_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteState {
    Current,
    /// A task of the milestone was changed, or one was added or taken away.
    TasksChanged,
    /// Only the milestone itself was changed.
    MilestoneChanged,
}

/// `tasks` are those of the project, archived ones included.
pub fn note_state(
    note: &MilestoneNote,
    milestone: &ProductMilestone,
    tasks: &[ProductTask],
) -> NoteState {
    let noted = note.tasks.iter().map(|task| (&task.id, task.state.clone()));
    let noted: BTreeMap<&TaskId, String> = noted.collect();
    if noted != task_states(&milestone.id, tasks) {
        NoteState::TasksChanged
    } else if note.milestone_state != milestone_state(milestone) {
        NoteState::MilestoneChanged
    } else {
        NoteState::Current
    }
}

/// Stands for the milestone and its tasks as they are. Whoever writes a note takes it before they
/// read them and hands it over with the note. `tasks` as in [`note_state`].
pub fn note_basis(milestone: &ProductMilestone, tasks: &[ProductTask]) -> String {
    let tasks = task_states(&milestone.id, tasks);
    digest(&json!([milestone_state(milestone), tasks]))
}

fn milestone_state(milestone: &ProductMilestone) -> String {
    digest(&json!([
        milestone.title,
        milestone.description,
        milestone.status,
        milestone.start_date,
        milestone.due_date,
    ]))
}

fn task_states<'a>(id: &'a MilestoneId, tasks: &'a [ProductTask]) -> BTreeMap<&'a TaskId, String> {
    inside(id, tasks)
        .map(|task| (&task.id, task_state(task, tasks)))
        .collect()
}

/// What a text about the progress can speak of. The place in the order, reminders, principles and
/// whether the task is archived are left out: the milestone goes on all the same.
fn task_state(task: &ProductTask, tasks: &[ProductTask]) -> String {
    let criteria = task.completion_criteria.iter();
    let criteria: Vec<_> = criteria
        .map(|criterion| (&criterion.text, criterion.checked_at.is_some()))
        .collect();
    let mut waiting_for = readiness(task, tasks).waiting_for;
    waiting_for.sort();
    digest(&json!([
        task.title,
        task.description,
        task.status,
        task.priority,
        task.blocked_reason,
        task.tags,
        criteria,
        waiting_for,
    ]))
}

/// JSON quotes its texts, so different contents never read the same.
fn digest(value: &Value) -> String {
    let hash = Sha256::digest(json!([DIGEST_VERSION, value]).to_string());
    hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

fn inside<'a>(
    id: &'a MilestoneId,
    tasks: &'a [ProductTask],
) -> impl Iterator<Item = &'a ProductTask> {
    tasks
        .iter()
        .filter(move |task| task.milestone_id.as_ref() == Some(id))
}

pub(crate) fn save(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    new: &NewMilestoneNote,
) -> Result<Applied, CommandError> {
    let id = &new.milestone_id;
    let milestone = tx
        .milestone(id)?
        .ok_or_else(|| not_found("milestone", id.as_str()))?;
    let conversation = tx
        .conversation_link(&new.conversation)?
        .ok_or_else(|| not_found("conversation", new.conversation.as_str()))?;
    if conversation.project_id != milestone.project_id {
        return Err(invalid(
            "conversation",
            "a note and its milestone must belong to the same project",
        ));
    }
    let text = optional_text(Some(&new.text))
        .ok_or_else(|| invalid("text", "a note must not be empty"))?;
    if text.chars().count() > MILESTONE_NOTE_MAX_CHARS {
        let message = format!("must have at most {MILESTONE_NOTE_MAX_CHARS} characters");
        return Err(invalid("text", &message));
    }
    let tasks = tx.project_tasks(&milestone.project_id)?;
    if note_basis(&milestone, &tasks) != new.basis {
        return Err(CommandError::NoteOutdated);
    }
    tx.put_milestone_note(&MilestoneNote {
        milestone_id: id.clone(),
        text,
        milestone_state: milestone_state(&milestone),
        tasks: inside(id, &tasks)
            .map(|task| MilestoneNoteTask {
                id: task.id.clone(),
                title: task.title.clone(),
                state: task_state(task, &tasks),
            })
            .collect(),
        conversation_id: new.conversation.clone(),
        created_at: context.now,
    })?;
    let events = vec![event(&milestone, MILESTONE_NOTE_SAVED)];
    Ok(applied(milestone, events))
}
