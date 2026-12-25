use nana_ui::runtime::view::Store;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ConversationOverlaysStore {
    pub checkpoint_restore_open: bool,
    pub checkpoint_restore_turn_id: String,
    pub checkpoint_restore_reverted_turns: Vec<String>,
    pub checkpoint_restore_files: Vec<String>,
    pub checkpoint_restore_kept: Vec<String>,
    pub checkpoint_restore_diff_summary: String,
    pub checkpoint_restore_error: String,
    pub checkpoint_restore_loading: bool,
    pub checkpoint_restore_rewind_conversation: bool,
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
            checkpoint_restore_reverted_turns: Vec::new(),
            checkpoint_restore_files: Vec::new(),
            checkpoint_restore_kept: Vec::new(),
            checkpoint_restore_diff_summary: String::new(),
            checkpoint_restore_error: String::new(),
            checkpoint_restore_loading: false,
            checkpoint_restore_rewind_conversation: false,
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
