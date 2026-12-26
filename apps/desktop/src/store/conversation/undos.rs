use std::collections::BTreeSet;

use lilia_harness::{KeptPath, RestoreAnyway, RestoreChange, RestoreChangeKind, StoredUndo};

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

/// Whether `kept` is still what the user saw when choosing `wanted`.
pub fn is_about(wanted: &RestoreAnyway, kept: &KeptPath) -> bool {
    wanted.path == kept.path && wanted.digest == kept.digest
}

/// What the dialog shows before a checkpoint is restored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckpointPreview {
    pub answers: usize,
    pub changes: Vec<RestoreChange>,
    pub not_restorable: Vec<String>,
    /// What stays because others changed it, unless the user wants it restored all the same.
    pub kept: Vec<KeptPath>,
    /// Some of the files were changed again after the answers.
    pub changed_later: bool,
}

impl CheckpointPreview {
    /// What is restored, with what `anyway` names.
    fn wanted<'a>(
        &'a self,
        anyway: &'a [RestoreAnyway],
    ) -> impl Iterator<Item = &'a RestoreChange> {
        let is_wanted = |kept: &&KeptPath| anyway.iter().any(|wanted| is_about(wanted, kept));
        let kept = self.kept.iter().filter(is_wanted);
        self.changes
            .iter()
            .chain(kept.flat_map(|kept| &kept.changes))
    }

    /// How many files and folders are restored.
    pub fn count(&self, anyway: &[RestoreAnyway]) -> usize {
        // Another file may be where one moves back to.
        let paths: BTreeSet<&str> = self
            .wanted(anyway)
            .map(|change| change.path.as_str())
            .collect();
        paths.len()
    }

    pub fn has_folders(&self, anyway: &[RestoreAnyway]) -> bool {
        self.wanted(anyway)
            .any(|change| change.kind == RestoreChangeKind::RemoveFolder)
    }

    /// Whether the files are as they were before, so that only messages may be left.
    pub fn is_done(&self) -> bool {
        self.changes.is_empty() && self.kept.is_empty() && self.not_restorable.is_empty()
    }

    /// Whether the messages can go.
    pub fn can_rewind(&self) -> bool {
        self.not_restorable.is_empty()
    }

    /// What stays, as the user can see, if the files in `anyway` do not.
    pub fn staying(&self, anyway: &[RestoreAnyway]) -> Vec<String> {
        let stays = |kept: &&KeptPath| !anyway.iter().any(|wanted| is_about(wanted, kept));
        let kept = self.kept.iter().filter(stays);
        kept.flat_map(|kept| kept.names.clone()).collect()
    }
}
