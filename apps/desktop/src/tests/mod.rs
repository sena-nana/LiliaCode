mod added_files;
mod approvals;
mod code_hints;
mod desk;
pub(crate) mod editor;
mod found_messages;
mod git_entries;
mod m8_m10;
mod message_text_size;
mod new_conversation;
mod persisted_json;
mod plugin_interface;
mod project_commands;
mod project_page;
mod replace_answers;
mod review;
mod session;
mod snapshots;
mod stop_generation;
mod subagents;
#[path = "../../../../crates/lilia-harness/tests/support/mod.rs"]
mod support;
mod turn_result;
mod undos;
mod unreadable_history;
mod user_plugins;
mod windows;
mod workbench;
mod workplace;

use lilia_contracts::{TerminalCellColor, TerminalGridCell, TerminalGridSnapshot};
use lilia_harness::{AgentMessage, LiliaMode, LiliaTrajectoryView, PermissionRequest};
use nana_ui::runtime::HeadlessInput;
use nana_ui::runtime::host::RuntimeDocument;
use nana_ui_platform::{
    InputModifiers, InputPayload, KeyInput, KeyState, LogicalKey, PhysicalKey, WindowId,
};

use crate::app::LiliaDesktopApp;
use crate::messages::DesktopMessage;
use crate::store::WorkbenchStore;

/// Opens a runtime that keeps credentials in memory, away from the keyring of the machine.
pub(super) fn open_runtime(
    home: &std::path::Path,
    mode: LiliaMode,
) -> Result<lilia_harness::LiliaHarnessRuntime, lilia_harness::HarnessError> {
    use_in_memory_credentials();
    lilia_harness::LiliaHarnessRuntime::open_in_dir(home, mode)
}

pub(super) fn use_in_memory_credentials() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        lilia_platform::set_credential_store(
            keyring_core::mock::Store::new().expect("in-memory credential store"),
        );
    });
}

/// A document as the real host prepares it for a window.
pub(crate) fn open_document(id: nana_ui::runtime::DocumentId) -> nana_ui::runtime::RuntimeDocument {
    let mut document = nana_ui::runtime::RuntimeDocument::new(id);
    nana_ui::runtime::register_builtins(document.context_mut());
    document
}

/// Opens a home that a just-dropped app used. Its background threads may keep the runtime, and with
/// it the home, for a moment longer.
pub(super) fn reopen_runtime(
    home: &std::path::Path,
    mode: LiliaMode,
) -> lilia_harness::LiliaHarnessRuntime {
    use lilia_harness::HarnessError;
    use lilia_storage::HomeWriterError;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match open_runtime(home, mode) {
            Err(HarnessError::HomeWriter(HomeWriterError::Busy { .. }))
                if std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => return result.expect("reopen"),
        }
    }
}

/// Escape on its way through NanaUI, which closes what is open there.
pub(super) fn press_escape(app: &mut LiliaDesktopApp, document: &mut RuntimeDocument) {
    let session = app.window_session(WindowId::PRIMARY).expect("session");
    let key = KeyInput {
        physical: PhysicalKey("Escape".into()),
        logical: LogicalKey("Escape".into()),
        modifiers: InputModifiers::default(),
        state: KeyState::Pressed,
        repeat: false,
    };
    let cx = document.context_mut();
    let mut input = HeadlessInput::bind(cx, session.document);
    let routed = input.route(cx, InputPayload::Key(key)).expect("route");
    assert!(routed.handled);
    for message in cx.take_program_messages() {
        let message = message.downcast::<DesktopMessage>().expect("message");
        app.process_desktop_message(WindowId::PRIMARY, cx, None, *message)
            .expect("handle");
    }
}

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
    view.pending_approvals
        .push(sample_permission_request().into());

    let messages = vec![
        AgentMessage::user("Update README.md with build instructions"),
        AgentMessage::assistant("Preparing workspace.write_file for README.md."),
    ];

    let mut store = WorkbenchStore::from_persisted(
        LiliaMode::Code,
        &[],
        &[],
        &lilia_harness::ConversationRunStates::default(),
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
