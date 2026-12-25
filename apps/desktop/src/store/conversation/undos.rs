use lilia_harness::{RestoreChange, RestoreChangeKind, StoredUndo};

use crate::timeline::{TimelineEntryRow, end_of_turn};

/// What was undone in the open conversation and can be taken back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversationUndos {
    /// The last one can be taken back first.
    pub undos: Vec<StoredUndo>,
    /// Something is being undone or taken back.
    pub is_busy: bool,
}

/// The row below which `undo` is shown. `None` puts it before all rows.
pub fn row_before_undo<'a>(rows: &'a [TimelineEntryRow], undo: &StoredUndo) -> Option<&'a str> {
    let turn = undo.after_turn.as_deref()?;
    end_of_turn(rows, turn).map(|row| row.id.as_str())
}

/// What the dialog shows before a checkpoint is restored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckpointPreview {
    pub answers: usize,
    pub changes: Vec<RestoreChange>,
    pub not_restorable: Vec<String>,
    /// Some of the files were changed again after the answers.
    pub changed_later: bool,
}

impl CheckpointPreview {
    /// Folders do not count, like in the row that tells about the undo afterwards.
    pub fn files(&self) -> usize {
        let mut paths: Vec<&str> = self
            .changes
            .iter()
            .filter(|change| change.kind != RestoreChangeKind::RemoveFolder)
            .map(|change| change.path.as_str())
            .collect();
        // Another file may be where one moves back to.
        paths.dedup();
        paths.len()
    }

    /// Whether the files are as they were before, so that only messages may be left.
    pub fn is_done(&self) -> bool {
        self.changes.is_empty() && self.not_restorable.is_empty()
    }
}
