use std::sync::Arc;

use lilia_harness::DroppedAnswers;

/// Answers that make room for a new one, from the wish on until the new run starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerReplacement {
    pub conversation_id: String,
    pub user_turn_index: usize,
    pub wish: ReplacementWish,
    pub stage: ReplacementStage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplacementWish {
    Regenerate { row_id: String },
    Retry { row_id: String },
    ResendEdited,
}

/// Files that still differ from what they were.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilesLeft {
    Known(Vec<String>),
    /// With the reason, if there is one for the user.
    Unknown(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplacementStage {
    /// Reading what the answers did.
    Checking,
    Asking {
        dropped: Arc<DroppedAnswers>,
        /// After trying to restore them.
        left: Option<FilesLeft>,
    },
    Restoring {
        dropped: Arc<DroppedAnswers>,
        /// From the attempt before this one.
        left: Option<FilesLeft>,
    },
    Accepted {
        dropped: Arc<DroppedAnswers>,
    },
}

impl AnswerReplacement {
    pub fn is_same_wish(&self, other: &Self) -> bool {
        self.conversation_id == other.conversation_id
            && self.user_turn_index == other.user_turn_index
            && self.wish == other.wish
    }

    /// What the open dialog is about.
    pub fn asked(&self) -> Option<(&Arc<DroppedAnswers>, Option<&FilesLeft>)> {
        match &self.stage {
            ReplacementStage::Asking { dropped, left }
            | ReplacementStage::Restoring { dropped, left } => Some((dropped, left.as_ref())),
            ReplacementStage::Checking | ReplacementStage::Accepted { .. } => None,
        }
    }

    pub fn is_restoring(&self) -> bool {
        matches!(self.stage, ReplacementStage::Restoring { .. })
    }

    pub fn can_restore(&self) -> bool {
        self.asked().is_some_and(|(dropped, _)| {
            let files = dropped.files.as_ref();
            files.is_some_and(|files| !files.is_empty())
        })
    }
}
