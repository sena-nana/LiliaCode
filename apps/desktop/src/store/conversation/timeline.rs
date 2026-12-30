use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::SystemTime;

use nana_ui::runtime::view::Store;

use crate::messages::ConversationCheckpointInfo;
use crate::pictures::Picture;
use crate::timeline::TimelineEntryRow;

/// A message found by a search, to be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwaitedMessage {
    pub conversation_id: String,
    pub message_id: String,
    pub query: String,
}

/// A state of an image file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFile {
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub length: u64,
}

impl ImageFile {
    pub fn at(path: PathBuf) -> Option<Self> {
        let meta = std::fs::metadata(&path).ok()?;
        Some(Self {
            path,
            modified: meta.modified().ok(),
            length: meta.len(),
        })
    }
}

/// A picture in the messages of a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineImage {
    pub file: ImageFile,
    /// Empty until it is read. What a rewritten file showed before stays until then.
    pub picture: Option<Picture>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TimelineStore {
    pub timeline_entries: Vec<TimelineEntryRow>,
    pub checkpoints: Vec<ConversationCheckpointInfo>,
    pub timeline_event_count: usize,
    /// By how the messages name them.
    pub inline_markdown_images: BTreeMap<String, InlineImage>,
    pub search_open: bool,
    pub search_query: String,
    pub search_match_ids: Vec<String>,
    pub search_active_index: usize,
    /// Shown as soon as its conversation is.
    pub awaited_message: Option<AwaitedMessage>,
    /// Of a fork, if known.
    pub last_copied_turn: Option<String>,
    pub telemetry_context_used_tokens: u64,
    pub telemetry_context_window: u64,
    pub telemetry_auto_compact_threshold: u64,
    pub telemetry_context_percent: Option<u16>,
    pub telemetry_cost_label: String,
}

impl TimelineStore {
    pub fn initial() -> Self {
        Self {
            timeline_entries: Vec::new(),
            checkpoints: Vec::new(),
            timeline_event_count: 0,
            inline_markdown_images: BTreeMap::new(),
            search_open: false,
            search_query: String::new(),
            search_match_ids: Vec::new(),
            search_active_index: 0,
            awaited_message: None,
            last_copied_turn: None,
            telemetry_context_used_tokens: 0,
            telemetry_context_window: 0,
            telemetry_auto_compact_threshold: 0,
            telemetry_context_percent: None,
            telemetry_cost_label: String::from("$0.00"),
        }
    }
}
