//! The last note about each milestone. The rules are in `lilia-product`.

use std::collections::HashMap;

use lilia_contracts::{
    ConversationId, MilestoneId, MilestoneNote, MilestoneNoteTask, ProductResult, ProjectId, TaskId,
};
use rusqlite::{Row, params};

use crate::product::{db_err, invalid_id, milestone_field};
use crate::{ProductTx, SqliteProductStore};

/// Those of the milestones of project `?1`.
const OF_PROJECT: &str = concat!(
    "milestone_id IN (SELECT id FROM product_entities WHERE kind = 'milestone' AND ",
    milestone_field!("projectId"),
    " = ?1)"
);

impl SqliteProductStore {
    /// The notes of the milestones of a project, without those that cannot be read.
    pub fn list_milestone_notes(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<MilestoneNote>> {
        self.with_conn(|conn| {
            let mut tasks: HashMap<String, Vec<Option<MilestoneNoteTask>>> = HashMap::new();
            conn.prepare(&format!(
                "SELECT milestone_id, task_id, title, state FROM milestone_note_tasks
                 WHERE {OF_PROJECT} ORDER BY milestone_id, position"
            ))
            .and_then(|mut statement| {
                let rows = statement.query_map([project_id.as_str()], |row| {
                    Ok((row.get(0)?, map_task(row).ok()))
                })?;
                for row in rows {
                    let (milestone, task) = row?;
                    tasks.entry(milestone).or_default().push(task);
                }
                Ok(())
            })
            .map_err(db_err)?;
            conn.prepare(&format!(
                "SELECT milestone_id, text, milestone_state, conversation_id, created_at
                 FROM milestone_notes WHERE {OF_PROJECT} ORDER BY milestone_id"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map([project_id.as_str()], |row| {
                        let tasks = tasks.remove(&row.get::<_, String>(0)?);
                        let tasks: Option<Vec<_>> = tasks.unwrap_or_default().into_iter().collect();
                        Ok(tasks.and_then(|tasks| map_note(row, tasks).ok()))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map(|notes| notes.into_iter().flatten().collect())
            .map_err(db_err)
        })
    }
}

impl ProductTx<'_> {
    /// Takes the place of the note the milestone has.
    pub fn put_milestone_note(&self, note: &MilestoneNote) -> ProductResult<()> {
        self.delete_milestone_note(&note.milestone_id)?;
        self.conn
            .execute(
                "INSERT INTO milestone_notes(
                   milestone_id, text, milestone_state, conversation_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    note.milestone_id.as_str(),
                    note.text,
                    note.milestone_state,
                    note.conversation_id.as_str(),
                    note.created_at,
                ],
            )
            .map_err(db_err)?;
        for (position, task) in note.tasks.iter().enumerate() {
            self.conn
                .execute(
                    "INSERT INTO milestone_note_tasks(
                       milestone_id, position, task_id, title, state
                     ) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        note.milestone_id.as_str(),
                        position as i64,
                        task.id.as_str(),
                        task.title,
                        task.state,
                    ],
                )
                .map_err(db_err)?;
        }
        Ok(())
    }

    pub(crate) fn delete_milestone_note(&self, id: &MilestoneId) -> ProductResult<()> {
        self.conn
            .execute(
                "DELETE FROM milestone_notes WHERE milestone_id = ?1",
                [id.as_str()],
            )
            .map_err(db_err)?;
        Ok(())
    }
}

fn map_note(row: &Row<'_>, tasks: Vec<MilestoneNoteTask>) -> rusqlite::Result<MilestoneNote> {
    Ok(MilestoneNote {
        milestone_id: MilestoneId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        text: row.get(1)?,
        milestone_state: row.get(2)?,
        tasks,
        conversation_id: ConversationId::new(row.get::<_, String>(3)?).map_err(invalid_id)?,
        created_at: row.get(4)?,
    })
}

fn map_task(row: &Row<'_>) -> rusqlite::Result<MilestoneNoteTask> {
    Ok(MilestoneNoteTask {
        id: TaskId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
        title: row.get(2)?,
        state: row.get(3)?,
    })
}
