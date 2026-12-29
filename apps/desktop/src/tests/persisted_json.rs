use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::app::PersistedDraftsState;
use crate::store::WorkspaceLayoutPrefs;

fn load<T: Serialize + DeserializeOwned>(stored: Value) -> T {
    let value: T = serde_json::from_value(stored.clone()).expect("stored JSON loads");
    assert_eq!(serde_json::to_value(&value).expect("serialize"), stored);
    value
}

#[test]
fn view_state_files_keep_their_json() {
    let prefs: WorkspaceLayoutPrefs = load(json!({
        "sidebar_visible": false,
        "inspector_visible": true,
        "diff_split_layout": true,
        "active_project_id": "project-1",
        "active_task_id": "task-1",
        "active_right_panel": "Terminal",
        "inspector_width_px": 500,
        "sidebar_width_px": 260,
        "right_terminal_dock_height_px": 300,
        "active_mode": "code",
        "task_sort_mode": "title",
        "close_to_tray": true,
        "browser_allow_localhost": true,
        "message_text_size": "large"
    }));
    assert_eq!(prefs.active_project_id, "project-1");
    assert_eq!(prefs.active_conversation_id, "task-1");
    assert_eq!(prefs.conversation_sort_mode, "title");
    let newer = json!({ "active_task_id": "task-1", "message_text_size": "huge" });
    let prefs: WorkspaceLayoutPrefs = serde_json::from_value(newer).expect("the rest is kept");
    assert_eq!(prefs.active_conversation_id, "task-1");
    assert_eq!(prefs.message_text_size, Default::default());

    let drafts: PersistedDraftsState = load(json!({
        "task_drafts": { "task-1": ["Unsent text", []] },
        "queued_prompts": { "task-1": [] },
        "review_comments": { "task-1": [{
            "id": "1",
            "path": "a.txt",
            "line": 3,
            "removed": false,
            "quote": "text",
            "body": "why",
            "moved": false,
            "before": "above",
            "after": null
        }] }
    }));
    assert_eq!(drafts.conversation_drafts["task-1"].0, "Unsent text");
    assert!(drafts.queued_prompts.contains_key("task-1"));
}
