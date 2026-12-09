use std::collections::BTreeMap;

use nana_ui::runtime::view::Store;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveToolCallRow {
    pub call_id: String,
    pub tool_name: String,
    pub summary: String,
    pub status: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveTaskStreamState {
    pub task_id: String,
    pub status_label: String,
    pub reasoning_text: String,
    pub reply_text: String,
    pub handing_off: bool,
    pub live_tools: Vec<LiveToolCallRow>,
}

impl LiveTaskStreamState {
    pub fn empty(task_id: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            status_label: String::new(),
            reasoning_text: String::new(),
            reply_text: String::new(),
            handing_off: false,
            live_tools: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LiveStreamStore {
    pub generating_task_ids: Vec<String>,
    pub live_streams: BTreeMap<String, LiveTaskStreamState>,
    pub unread_task_ids: Vec<String>,
    pub expanded_live_tool_ids: Vec<String>,
}

impl LiveStreamStore {
    pub fn initial() -> Self {
        Self {
            generating_task_ids: Vec::new(),
            live_streams: BTreeMap::new(),
            unread_task_ids: Vec::new(),
            expanded_live_tool_ids: Vec::new(),
        }
    }
}
