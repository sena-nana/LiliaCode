mod m8_m10;
mod session;
mod snapshots;
mod workbench;

use lilia_contracts::{TerminalCellColor, TerminalGridCell, TerminalGridSnapshot};
use lilia_harness::{AgentMessage, LiliaMode, LiliaTrajectoryView, PermissionRequest};

use crate::store::WorkbenchStore;

pub(super) fn write_sample_png(
    path: &std::path::Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Vec<u8> {
    nana_ui_devtools::offscreen::write_png(
        path,
        nana_ui_devtools::offscreen::Size::new(width, height),
        rgba,
    )
    .expect("encode sample png");
    std::fs::read(path).expect("read sample png")
}

pub(super) fn sample_grid_snapshot(
    columns: u16,
    rows: u16,
    spans: &[(u16, u16, &str, TerminalCellColor)],
) -> TerminalGridSnapshot {
    let mut snapshot = TerminalGridSnapshot::blank(columns, rows);
    for &(row, start_col, text, foreground) in spans {
        for (offset, ch) in text.chars().enumerate() {
            let col = usize::from(start_col) + offset;
            if usize::from(row) < usize::from(rows) && col < usize::from(columns) {
                let idx = usize::from(row) * usize::from(columns) + col;
                snapshot.cells[idx] = TerminalGridCell {
                    text: ch.to_string(),
                    width: 1,
                    foreground,
                    ..TerminalGridCell::default()
                };
            }
        }
    }
    snapshot
}

pub(super) fn sample_permission_request() -> PermissionRequest {
    serde_json::from_value(serde_json::json!({
        "session_id": "sess-1",
        "turn_id": "turn-1",
        "action_id": "act-1",
        "tool": "workspace.write_file",
        "side_effect": "workspace_write",
        "summary": "Write README.md",
        "version": 2
    }))
    .expect("valid permission request")
}

pub(super) fn populated_sample_store() -> WorkbenchStore {
    let mut view = LiliaTrajectoryView::empty("sess-1");
    view.total_events = 3;
    view.last_sequence = Some(3);
    view.metrics.total_events = 3;
    view.metrics.turn_count = 1;
    view.metrics.usage.input_tokens = 250;
    view.metrics.usage.output_tokens = 50;
    view.metrics.usage.total_tokens = 300;
    view.metrics.usage.cache_read_tokens = 200;
    view.metrics.usage.cache_creation_tokens = 40;
    view.metrics.cache_hit_ratio = Some(0.8);
    view.pending_approvals.push(sample_permission_request());

    let messages = vec![
        AgentMessage::user("Update README.md with build instructions"),
        AgentMessage::assistant("Preparing workspace.write_file for README.md."),
    ];

    let mut store = WorkbenchStore::from_persisted(
        LiliaMode::Code,
        &[],
        &[],
        String::from("proj-demo"),
        String::from("task-demo"),
        &messages,
        Some(&view),
        true,
    );
    store.conversation.composer.draft_prompt = String::from("Continue refactoring");
    store
}

pub(super) fn run_git(repo: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}
