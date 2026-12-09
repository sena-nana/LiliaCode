use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub use lilia_contracts::{
    AGENT_DEBUG_PROTOCOL_V2, AgentDebugObservation, AgentDebugRequest, AgentDebugResponse,
    AgentDebugSnapshotTarget, AgentDebugTargetKind, AgentDebugTheme, AgentDebugUiSnapshot,
};
use nana_ui::runtime::view::{StoreList, StorePath};
use nana_ui::runtime::{
    AccessibilityAction, AccessibilityActionRequest, AccessibilityRole, AppContext, StableNodeId,
    TextSelection, UiWorld,
};
use nana_ui::theme::ThemeAppearance;
use nana_ui::{RuntimeProgramContext, RuntimeProgramUpdate};
use nana_ui_platform::WindowId;
use nana_ui_platform::host::WindowCommand;
use serde_json::Value;

use crate::app::{DesktopError, LiliaDesktopApp};
use crate::store::{
    BrowserStoreStoreFields, ComposerStoreStoreFields, ConversationStoreStoreFields,
    FilesStoreStoreFields, InteractionsStoreStoreFields, SettingsStoreStoreFields,
    ShellStoreStoreFields, TimelineStoreStoreFields, ToolsStoreStoreFields,
    WorkbenchStoreStoreFields,
};
use crate::target_ids::{self, TargetRegistry};
use crate::view::DesktopMessage;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
static OFFSCREEN_HOST_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn mark_offscreen_host_active() {
    OFFSCREEN_HOST_ACTIVE.store(true, Ordering::Release);
}

#[derive(Debug)]
pub struct DebugRequestEnvelope {
    pub request: AgentDebugRequest,
    pub responder: mpsc::Sender<AgentDebugResponse>,
}

pub struct PendingFrameProbe {
    pub window_id: WindowId,
    pub started: Instant,
    pub responder: mpsc::Sender<AgentDebugResponse>,
    pub observation: AgentDebugObservation,
}

pub fn maybe_start_listener(context: &RuntimeProgramContext<DesktopMessage>) -> bool {
    if OFFSCREEN_HOST_ACTIVE.load(Ordering::Acquire)
        || std::env::var("LILIA_AGENT_DEBUG_OFFSCREEN").ok().as_deref() == Some("1")
    {
        return false;
    }
    if std::env::var("LILIA_AGENT_DEBUG").ok().as_deref() != Some("1") {
        return false;
    }
    let addr = std::env::var("LILIA_AGENT_DEBUG_ADDR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| String::from("127.0.0.1:0"));
    let Ok(listener) = TcpListener::bind(&addr) else {
        return false;
    };
    let Ok(bound_addr) = listener.local_addr() else {
        return false;
    };

    if let Ok(ready_path) = std::env::var("LILIA_AGENT_DEBUG_READY") {
        let trimmed = ready_path.trim();
        if !trimmed.is_empty() {
            let path = Path::new(trimmed);
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(path, bound_addr.to_string());
        }
    }

    let dispatch_ctx = context.clone();
    thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(stream) = incoming else {
                continue;
            };
            let client_ctx = dispatch_ctx.clone();
            thread::spawn(move || handle_client_stream(stream, client_ctx));
        }
    });
    true
}

fn handle_client_stream(mut stream: TcpStream, context: RuntimeProgramContext<DesktopMessage>) {
    let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => return,
        Ok(_) => {}
    }

    let response = match serde_json::from_str::<AgentDebugRequest>(line.trim()) {
        Ok(request) => {
            let (tx, rx) = mpsc::channel();
            context.dispatch(DesktopMessage::AgentDebug(DebugRequestEnvelope {
                request,
                responder: tx,
            }));
            rx.recv_timeout(REQUEST_TIMEOUT)
                .unwrap_or_else(|_| AgentDebugResponse::err("agent debug request timed out"))
        }
        Err(err) => AgentDebugResponse::err(format!("invalid agent debug JSON request: {err}")),
    };

    if let Ok(encoded) = serde_json::to_string(&response) {
        let _ = writeln!(stream, "{encoded}");
        let _ = stream.flush();
    }
}

fn infer_target_kind(id: &str, world: &UiWorld, node: StableNodeId) -> AgentDebugTargetKind {
    if let Some(a11y) = world.accessibility(node) {
        match a11y.role {
            AccessibilityRole::Dialog | AccessibilityRole::AlertDialog => {
                return AgentDebugTargetKind::Dialog;
            }
            AccessibilityRole::Tab => return AgentDebugTargetKind::Tab,
            AccessibilityRole::TextInput | AccessibilityRole::Search => {
                return AgentDebugTargetKind::TextInput;
            }
            AccessibilityRole::List | AccessibilityRole::Tree => {
                return AgentDebugTargetKind::List;
            }
            AccessibilityRole::Region
            | AccessibilityRole::Complementary
            | AccessibilityRole::Main
            | AccessibilityRole::Form => return AgentDebugTargetKind::Panel,
            AccessibilityRole::Switch => return AgentDebugTargetKind::Switch,
            AccessibilityRole::Checkbox => return AgentDebugTargetKind::Checkbox,
            AccessibilityRole::Slider => return AgentDebugTargetKind::Slider,
            AccessibilityRole::ComboBox => return AgentDebugTargetKind::Combobox,
            AccessibilityRole::Button
            | AccessibilityRole::MenuItem
            | AccessibilityRole::ListItem
            | AccessibilityRole::TreeItem => return AgentDebugTargetKind::Button,
            _ => {}
        }
    }
    if id == target_ids::COMMAND_PALETTE || id == target_ids::BROWSER_IMAGE_VIEWER {
        AgentDebugTargetKind::Dialog
    } else if id == target_ids::TIMELINE || id == target_ids::FILES_TREE {
        AgentDebugTargetKind::List
    } else if id == target_ids::INSPECTOR
        || id == target_ids::STREAMING_REPLY_ROW
        || id == target_ids::DIFF_VIEW
        || id == target_ids::TERMINAL_PTY_VIEW
        || id == target_ids::SETTINGS_APPEARANCE_SECTION
    {
        AgentDebugTargetKind::Panel
    } else if id.ends_with(".input")
        || id == target_ids::SIDEBAR_SEARCH
        || id == target_ids::FILES_EDITOR
    {
        AgentDebugTargetKind::TextInput
    } else if id.starts_with("lilia.workbench.tab.") {
        AgentDebugTargetKind::Tab
    } else {
        AgentDebugTargetKind::Button
    }
}

pub fn live_snapshot_targets_for_window(
    registry: &TargetRegistry,
    world: &UiWorld,
) -> Vec<AgentDebugSnapshotTarget> {
    registry
        .mounted_target_entries(world)
        .into_iter()
        .map(|(id, node_id, enabled)| AgentDebugSnapshotTarget {
            kind: infer_target_kind(&id, world, node_id),
            id,
            visible: true,
            enabled,
            node_id: Some(format!("{node_id:?}")),
        })
        .collect()
}

pub fn build_observation_typed(
    app: &LiliaDesktopApp,
    window_id: WindowId,
) -> Result<AgentDebugObservation, String> {
    let Some(session) = app.window_session(window_id) else {
        return Err(String::from("window session is not mounted"));
    };
    let store = session.store;
    let shell = store.shell();
    let conversation = store.conversation();
    let tools = store.tools();
    let settings = store.settings();
    let draft = conversation.composer().draft_prompt().get_untracked();
    let pairing_uri = shell.remote_pairing_uri().get_untracked();
    Ok(AgentDebugObservation {
        active_mode: conversation.composer().active_mode().get_untracked(),
        active_tab: shell.active_tab().get_untracked().as_str().to_owned(),
        active_settings_section: settings
            .active_settings_section()
            .get_untracked()
            .as_str()
            .to_owned(),
        theme: shell.theme_name().get_untracked(),
        active_project_id: shell.active_project_id().get_untracked(),
        active_task_id: shell.active_task_id().get_untracked(),
        project_count: shell.projects().len(),
        task_count: shell.tasks().len(),
        timeline_entry_count: conversation.timeline().timeline_entries().len(),
        timeline_event_count: conversation
            .timeline()
            .timeline_event_count()
            .get_untracked(),
        pending_approval_count: conversation
            .interactions()
            .pending_approval_count()
            .get_untracked(),
        provider_ready: settings.provider_ready().get_untracked(),
        cache_hit_label: settings.cache_hit_label().get_untracked(),
        draft_length: draft.chars().count(),
        inspector_visible: shell.inspector_visible().get_untracked(),
        inspector_width_px: shell.inspector_width_px().get_untracked(),
        activity_focus_id: shell.activity_focus_id().get_untracked(),
        diff_split_layout: shell.diff_split_layout().get_untracked(),
        workspace_file_count: tools.files().workspace_files().len(),
        toast_visible: shell.toast_visible().get_untracked(),
        toast_message: shell.toast_message().get_untracked(),
        browser_available: tools.browser().browser_available().get_untracked(),
        browser_tab_count: tools.browser().browser_tabs().len(),
        remote_host_enabled: shell.remote_host_enabled().get_untracked(),
        remote_state: shell.remote_state_label().get_untracked(),
        remote_pairing_active: !pairing_uri.is_empty(),
        remote_device_count: shell.remote_devices().len(),
        plugin_count: settings.user_plugins().len(),
        runtime_scope_count: settings.runtime_scopes().len(),
        errors: app.debug_errors().to_vec(),
    })
}

pub fn build_observation(app: &LiliaDesktopApp, window_id: WindowId) -> Result<Value, String> {
    let obs = build_observation_typed(app, window_id)?;
    serde_json::to_value(&obs).map_err(|err| err.to_string())
}

pub fn prepare_frame_probe_typed(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &AgentDebugRequest,
) -> Result<AgentDebugObservation, String> {
    match request {
        AgentDebugRequest::UiInputFrame { target_id, text } => {
            apply_composer_input(app, window_id, cx, target_id, text)
        }
        AgentDebugRequest::ResizePanelFrame { extent } => {
            apply_panel_resize(app, window_id, cx, extent)
        }
        _ => Err(String::from("unsupported frame probe command")),
    }
}

pub fn prepare_frame_probe_request(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &Value,
) -> Result<Value, String> {
    let parsed: AgentDebugRequest = serde_json::from_value(request.clone())
        .map_err(|err| format!("invalid agent debug JSON request: {err}"))?;
    let obs = prepare_frame_probe_typed(app, window_id, cx, &parsed)?;
    serde_json::to_value(&obs).map_err(|err| err.to_string())
}

pub fn handle_debug_envelope(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    envelope: DebugRequestEnvelope,
) -> RuntimeProgramUpdate {
    if matches!(envelope.request, AgentDebugRequest::Quit) {
        let _ = envelope.responder.send(AgentDebugResponse::ok());
        return RuntimeProgramUpdate {
            window_commands: vec![WindowCommand::Close(WindowId::PRIMARY)],
            ..RuntimeProgramUpdate::default()
        };
    }

    if matches!(
        envelope.request,
        AgentDebugRequest::UiInputFrame { .. } | AgentDebugRequest::ResizePanelFrame { .. }
    ) {
        let started = Instant::now();
        let prep_result = prepare_frame_probe_typed(app, window_id, cx, &envelope.request);
        match prep_result {
            Ok(observation) => {
                app.push_pending_frame_probe(PendingFrameProbe {
                    window_id,
                    started,
                    responder: envelope.responder,
                    observation,
                });
                return RuntimeProgramUpdate::redraw(window_id);
            }
            Err(error) => {
                let _ = envelope.responder.send(AgentDebugResponse::err(error));
                return RuntimeProgramUpdate::default();
            }
        }
    }

    let reply = handle_typed_request(app, window_id, cx, &envelope.request);
    let _ = envelope.responder.send(reply);
    RuntimeProgramUpdate::redraw(window_id)
}

pub fn handle_typed_request(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &AgentDebugRequest,
) -> AgentDebugResponse {
    match request {
        AgentDebugRequest::Observe => match build_observation_typed(app, window_id) {
            Ok(observation) => AgentDebugResponse::ok()
                .with_protocol(AGENT_DEBUG_PROTOCOL_V2)
                .with_observation(observation),
            Err(error) => AgentDebugResponse::err(error),
        },
        AgentDebugRequest::UiSnapshot => {
            let Some(session) = app.window_session(window_id) else {
                return AgentDebugResponse::err("window session is not mounted");
            };
            let targets = live_snapshot_targets_for_window(&session.targets, cx.world());
            AgentDebugResponse::ok().with_snapshot(AgentDebugUiSnapshot { targets })
        }
        AgentDebugRequest::UiClick { target_id, path } => {
            match execute_ui_click(app, window_id, cx, target_id, path.as_deref()) {
                Ok(observation) => AgentDebugResponse::ok().with_observation(observation),
                Err(error) => AgentDebugResponse::err(error),
            }
        }
        AgentDebugRequest::UiInput { target_id, text } => {
            match apply_composer_input(app, window_id, cx, target_id, text) {
                Ok(observation) => AgentDebugResponse::ok().with_observation(observation),
                Err(error) => AgentDebugResponse::err(error),
            }
        }
        AgentDebugRequest::SetTheme { theme } => {
            let appearance = match AgentDebugTheme::parse(theme) {
                Some(AgentDebugTheme::Light) => ThemeAppearance::Light,
                Some(AgentDebugTheme::Dark) => ThemeAppearance::Dark,
                None => {
                    return AgentDebugResponse::err(format!(
                        "unsupported theme `{theme}`; expected `light` or `dark`"
                    ));
                }
            };
            if let Err(err) = app.set_theme(window_id, cx, appearance) {
                app.record_error_status(window_id, cx, &err);
                return AgentDebugResponse::err(err.to_string());
            }
            match build_observation_typed(app, window_id) {
                Ok(observation) => AgentDebugResponse::ok().with_observation(observation),
                Err(error) => AgentDebugResponse::err(error),
            }
        }
        AgentDebugRequest::UiInputFrame { .. }
        | AgentDebugRequest::ResizePanelFrame { .. }
        | AgentDebugRequest::Capture { .. }
        | AgentDebugRequest::Quit => {
            AgentDebugResponse::err("command is not supported in sync debug path")
        }
    }
}

pub fn handle_sync_request(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &Value,
) -> Value {
    let resp = match serde_json::from_value::<AgentDebugRequest>(request.clone()) {
        Ok(parsed) => handle_typed_request(app, window_id, cx, &parsed),
        Err(err) => AgentDebugResponse::err(format!("invalid agent debug JSON request: {err}")),
    };
    serde_json::to_value(&resp).unwrap_or_else(|err| {
        serde_json::json!({
            "ok": false,
            "error": err.to_string(),
        })
    })
}

fn drain_queued_messages(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
) -> Result<(), DesktopError> {
    let Some(session) = app.window_session(window_id) else {
        return Ok(());
    };
    let dispatcher = session.dispatcher.clone();
    let context = session.program_context.clone();
    for _ in 0..8 {
        let mut messages = Vec::new();
        for boxed in cx.take_program_messages() {
            if let Ok(msg) = boxed.downcast::<DesktopMessage>() {
                messages.push(*msg);
            }
        }
        messages.extend(dispatcher.take_pending());
        if messages.is_empty() {
            break;
        }
        for msg in messages {
            let _ = app.process_desktop_message(window_id, cx, context.as_ref(), msg)?;
        }
        cx.flush_reactive()?;
    }
    Ok(())
}

fn resolve_mounted_enabled_node(
    app: &LiliaDesktopApp,
    window_id: WindowId,
    cx: &AppContext,
    target_id: &str,
) -> Result<(nana_ui::runtime::DocumentId, StableNodeId), String> {
    let session = app
        .window_session(window_id)
        .ok_or_else(|| String::from("window session is not mounted"))?;
    let node = session
        .targets
        .mounted_node_id(cx.world(), target_id)
        .ok_or_else(|| format!("target `{target_id}` is not visible or does not exist"))?;
    if cx.world().is_disabled_in_chain(node) {
        return Err(format!("target `{target_id}` is currently disabled"));
    }
    Ok((session.document, node))
}

fn apply_composer_input(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    target_id: &str,
    text: &str,
) -> Result<AgentDebugObservation, String> {
    let (document, node) = resolve_mounted_enabled_node(app, window_id, cx, target_id)?;
    let handled = cx
        .apply_accessibility_action(
            document,
            AccessibilityActionRequest {
                target: node,
                action: AccessibilityAction::SetValue(text.to_owned()),
            },
        )
        .map_err(|err| err.to_string())?;
    if !handled {
        return Err(format!("target `{target_id}` does not accept text input"));
    }
    // `SetValue` keeps `caret(0)` when replacing an empty editor; advance the caret to
    // the end explicitly via `SetSelection` so completion triggers reflect the typed tail.
    let _ = cx.apply_accessibility_action(
        document,
        AccessibilityActionRequest {
            target: node,
            action: AccessibilityAction::SetSelection(TextSelection::caret(text.len())),
        },
    );
    cx.flush_reactive().map_err(|err| err.to_string())?;
    drain_queued_messages(app, window_id, cx).map_err(|err| {
        app.record_error_status(window_id, cx, &err);
        err.to_string()
    })?;
    build_observation_typed(app, window_id)
}

fn apply_panel_resize(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    extent_str: &str,
) -> Result<AgentDebugObservation, String> {
    let px = extent_str
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("invalid `extent` float string `{extent_str}`"))?;
    app.resize_inspector(window_id, cx, px).map_err(|err| {
        app.record_error_status(window_id, cx, &err);
        err.to_string()
    })?;
    build_observation_typed(app, window_id)
}

fn execute_ui_click(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    target_id: &str,
    path: Option<&str>,
) -> Result<AgentDebugObservation, String> {
    let (document, node) = resolve_mounted_enabled_node(app, window_id, cx, target_id)?;

    if matches!(
        target_id,
        target_ids::PROJECT_OPEN
            | target_ids::STATUS_PROJECT_OPEN
            | target_ids::WELCOME_OPEN_PROJECT
    ) && let Some(path) = path
    {
        app.open_project_folder(window_id, cx, path)
            .map_err(|err| {
                app.record_error_status(window_id, cx, &err);
                err.to_string()
            })?;
        return build_observation_typed(app, window_id);
    }

    let handled = cx
        .apply_accessibility_action(
            document,
            AccessibilityActionRequest {
                target: node,
                action: AccessibilityAction::Click,
            },
        )
        .map_err(|err| err.to_string())?;
    if !handled {
        return Err(format!("target `{target_id}` is not clickable"));
    }
    cx.flush_reactive().map_err(|err| err.to_string())?;
    drain_queued_messages(app, window_id, cx).map_err(|err| {
        app.record_error_status(window_id, cx, &err);
        err.to_string()
    })?;
    build_observation_typed(app, window_id)
}
