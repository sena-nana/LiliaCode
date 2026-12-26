use lilia_harness::RestoreAnyway;
use nana_ui::runtime::view::Store;

use super::{AnswerReplacement, CheckpointPreview};

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ConversationOverlaysStore {
    pub checkpoint_restore_open: bool,
    pub checkpoint_restore_turn_id: String,
    pub checkpoint_restore_preview: CheckpointPreview,
    pub checkpoint_restore_error: String,
    pub checkpoint_restore_loading: bool,
    pub checkpoint_restore_rewind_conversation: bool,
    /// What the user wants restored although it would stay.
    pub checkpoint_restore_anyway: Vec<RestoreAnyway>,
    /// Something of that had changed, so that nothing was restored and the preview is a new one.
    pub checkpoint_restore_is_outdated: bool,
    pub answer_replacement: Option<AnswerReplacement>,
    pub markdown_lightbox_open: bool,
    pub markdown_lightbox_title: String,
    pub markdown_lightbox_slot: String,
    pub markdown_lightbox_size: Option<(u32, u32)>,
    pub markdown_lightbox_mermaid: String,
    pub artifact_preview_open: bool,
    pub artifact_preview_title: String,
    pub artifact_preview_kind: String,
    pub artifact_preview_source: String,
}

impl ConversationOverlaysStore {
    pub fn initial() -> Self {
        Self {
            checkpoint_restore_open: false,
            checkpoint_restore_turn_id: String::new(),
            checkpoint_restore_preview: CheckpointPreview::default(),
            checkpoint_restore_error: String::new(),
            checkpoint_restore_loading: false,
            checkpoint_restore_rewind_conversation: false,
            checkpoint_restore_anyway: Vec::new(),
            checkpoint_restore_is_outdated: false,
            answer_replacement: None,
            markdown_lightbox_open: false,
            markdown_lightbox_title: String::new(),
            markdown_lightbox_slot: String::new(),
            markdown_lightbox_size: None,
            markdown_lightbox_mermaid: String::new(),
            artifact_preview_open: false,
            artifact_preview_title: String::new(),
            artifact_preview_kind: String::new(),
            artifact_preview_source: String::new(),
        }
    }
}
