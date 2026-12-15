use std::collections::BTreeMap;

use nana_ui::runtime::view::Store;

use super::usage::GlobalUsageOverview;
use crate::timeline::TimelineEntryRow;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TimelineStore {
    pub timeline_entries: Vec<TimelineEntryRow>,
    pub timeline_event_count: usize,
    pub inline_markdown_images: BTreeMap<String, (String, u32, u32)>,
    pub search_open: bool,
    pub search_query: String,
    pub search_match_ids: Vec<String>,
    pub search_active_index: usize,
    pub telemetry_context_used_tokens: u64,
    pub telemetry_context_window: u64,
    pub telemetry_auto_compact_threshold: u64,
    pub telemetry_context_percent: Option<u16>,
    pub telemetry_cost_label: String,
    pub global_usage: GlobalUsageOverview,
}

impl TimelineStore {
    pub fn initial() -> Self {
        Self {
            timeline_entries: Vec::new(),
            timeline_event_count: 0,
            inline_markdown_images: BTreeMap::new(),
            search_open: false,
            search_query: String::new(),
            search_match_ids: Vec::new(),
            search_active_index: 0,
            telemetry_context_used_tokens: 0,
            telemetry_context_window: 0,
            telemetry_auto_compact_threshold: 0,
            telemetry_context_percent: None,
            telemetry_cost_label: String::from("$0.00"),
            global_usage: GlobalUsageOverview::empty_grid_now(),
        }
    }
}
