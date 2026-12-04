use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use lilia_harness::{BrowserScope, ProjectId, TaskId};
use nana_ui::runtime::view::{StoreList, StorePath};
use nana_ui::runtime::{ActionId, AppContext, StableNodeId, UiWorld};
use nana_ui::theme::ThemeAppearance;
use nana_ui::{RuntimeProgramContext, RuntimeProgramUpdate};
use nana_ui_platform::WindowId;
use nana_ui_platform::host::WindowCommand;
use serde_json::{Value, json};

use crate::actions::{ACTION_NEW_TASK, action_id_for_mode};
use crate::app::{ApprovalResolution, LiliaDesktopApp};
use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab, effective_right_panel};
use crate::target_ids::{self, TargetRegistry};
use crate::view::DesktopMessage;

pub const AGENT_DEBUG_PROTOCOL_V2: &str = "lilia-agent-debug-v2";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
static OFFSCREEN_HOST_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn mark_offscreen_host_active() {
    OFFSCREEN_HOST_ACTIVE.store(true, Ordering::Release);
}

#[derive(Debug)]
pub struct DebugRequestEnvelope {
    pub request: Value,
    pub responder: mpsc::Sender<Value>,
}

pub struct PendingFrameProbe {
    pub window_id: WindowId,
    pub started: Instant,
    pub responder: mpsc::Sender<Value>,
    pub observation: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotTarget {
    pub id: String,
    pub kind: &'static str,
    pub visible: bool,
    pub enabled: bool,
    pub node_id: Option<StableNodeId>,
}

impl SnapshotTarget {
    fn new(id: impl Into<String>, kind: &'static str, enabled: bool) -> Self {
        Self {
            id: id.into(),
            kind,
            visible: true,
            enabled,
            node_id: None,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert(String::from("id"), json!(self.id));
        map.insert(String::from("kind"), json!(self.kind));
        map.insert(String::from("visible"), json!(self.visible));
        map.insert(String::from("enabled"), json!(self.enabled));
        if let Some(node_id) = self.node_id {
            map.insert(String::from("nodeId"), json!(format!("{node_id:?}")));
        }
        Value::Object(map)
    }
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

    let response = match serde_json::from_str::<Value>(line.trim()) {
        Ok(request) => {
            let (tx, rx) = mpsc::channel();
            context.dispatch(DesktopMessage::AgentDebug(DebugRequestEnvelope {
                request,
                responder: tx,
            }));
            rx.recv_timeout(REQUEST_TIMEOUT).unwrap_or_else(|_| {
                json!({
                    "ok": false,
                    "error": "agent debug request timed out",
                })
            })
        }
        Err(err) => json!({
            "ok": false,
            "error": format!("invalid agent debug JSON request: {err}"),
        }),
    };

    if let Ok(encoded) = serde_json::to_string(&response) {
        let _ = writeln!(stream, "{encoded}");
        let _ = stream.flush();
    }
}

pub fn live_snapshot_targets(
    store: nana_ui::runtime::view::Store<WorkbenchStore>,
) -> Vec<SnapshotTarget> {
    let mut targets = Vec::new();

    for mode in lilia_harness::LiliaMode::ALL {
        targets.push(SnapshotTarget::new(
            target_ids::mode_target_id(mode),
            "button",
            true,
        ));
    }
    targets.push(SnapshotTarget::new(target_ids::THEME_LIGHT, "button", true));
    targets.push(SnapshotTarget::new(target_ids::THEME_DARK, "button", true));
    targets.push(SnapshotTarget::new(target_ids::NEW_TASK, "button", true));
    targets.push(SnapshotTarget::new(
        target_ids::PROJECT_OPEN,
        "button",
        true,
    ));

    for project in store.projects().get_untracked() {
        targets.push(SnapshotTarget::new(
            target_ids::project_target_id(&project.id),
            "button",
            true,
        ));
    }
    for task in store.tasks().get_untracked() {
        targets.push(SnapshotTarget::new(
            target_ids::task_target_id(&task.id),
            "button",
            true,
        ));
    }

    for tab in WorkbenchTab::ALL {
        targets.push(SnapshotTarget::new(
            target_ids::tab_target_id(tab),
            "tab",
            true,
        ));
    }
    targets.push(SnapshotTarget::new(
        target_ids::INSPECTOR_TOGGLE,
        "button",
        true,
    ));

    let active_tab = store.active_tab().get_untracked();
    if !active_tab.is_full_page() {
        targets.push(SnapshotTarget::new(target_ids::TIMELINE, "list", true));
        targets.push(SnapshotTarget::new(
            target_ids::COMPOSER_INPUT,
            "text-input",
            true,
        ));
        let active_generating = store.is_generating().get_untracked()
            && store.generating_task_id().get_untracked()
                == store.active_task_id().get_untracked();
        if active_generating {
            targets.push(SnapshotTarget::new(
                target_ids::STREAMING_REPLY_ROW,
                "panel",
                true,
            ));
            targets.push(SnapshotTarget::new(
                target_ids::COMPOSER_STOP,
                "button",
                true,
            ));
        } else {
            let blocked = crate::store::has_blocking_interaction_untracked(store);
            let has_payload = !store.draft_prompt().get_untracked().trim().is_empty()
                || !store.composer_attachments().is_empty();
            targets.push(SnapshotTarget::new(
                target_ids::COMPOSER_SEND,
                "button",
                !blocked && has_payload,
            ));
        }
        for approval in store.approvals().get_untracked() {
            targets.push(SnapshotTarget::new(
                target_ids::approval_approve_target_id(&approval.action_id),
                "button",
                true,
            ));
            targets.push(SnapshotTarget::new(
                target_ids::approval_deny_target_id(&approval.action_id),
                "button",
                true,
            ));
        }

        if store.inspector_visible().get_untracked() {
            targets.push(SnapshotTarget::new(target_ids::INSPECTOR, "panel", true));
            match effective_right_panel(store) {
                WorkbenchTab::Diff => {
                    let enabled = !store.active_project_id().get_untracked().is_empty();
                    targets.push(SnapshotTarget::new(
                        target_ids::DIFF_REFRESH,
                        "button",
                        enabled,
                    ));
                }
                WorkbenchTab::Files => {
                    let enabled = !store.active_project_id().get_untracked().is_empty();
                    targets.push(SnapshotTarget::new(
                        target_ids::FILES_REFRESH,
                        "button",
                        enabled,
                    ));
                }
                WorkbenchTab::Browser => {
                    for tab in store.browser_tabs().get_untracked() {
                        targets.push(SnapshotTarget::new(
                            target_ids::browser_takeover_target_id(&tab.tab_id),
                            "button",
                            !tab.is_human_control,
                        ));
                        targets.push(SnapshotTarget::new(
                            target_ids::browser_resume_target_id(&tab.tab_id),
                            "button",
                            tab.is_human_control,
                        ));
                        targets.push(SnapshotTarget::new(
                            target_ids::browser_close_target_id(&tab.tab_id),
                            "button",
                            true,
                        ));
                    }
                }
                _ => {}
            }
        }
    } else {
        let save_enabled = !store.draft_provider_id().get_untracked().trim().is_empty()
            && !store
                .draft_protocol_family()
                .get_untracked()
                .trim()
                .is_empty()
            && !store.draft_endpoint().get_untracked().trim().is_empty()
            && !store.draft_model().get_untracked().trim().is_empty();
        targets.push(SnapshotTarget::new(
            target_ids::SETTINGS_PROVIDER_SAVE,
            "button",
            save_enabled,
        ));
        targets.push(SnapshotTarget::new(
            target_ids::SETTINGS_REMOTE_TOGGLE,
            "button",
            true,
        ));
        let host_enabled = store.remote_host_enabled().get_untracked();
        let pairing_empty = store.remote_pairing_uri().get_untracked().is_empty();
        targets.push(SnapshotTarget::new(
            target_ids::SETTINGS_REMOTE_START_PAIRING,
            "button",
            host_enabled && pairing_empty,
        ));
        targets.push(SnapshotTarget::new(
            target_ids::SETTINGS_REMOTE_CANCEL_PAIRING,
            "button",
            !pairing_empty,
        ));
        for device in store.remote_devices().get_untracked() {
            targets.push(SnapshotTarget::new(
                target_ids::remote_revoke_target_id(&device.device_id),
                "button",
                true,
            ));
        }
        targets.push(SnapshotTarget::new(
            target_ids::PLUGINS_REFRESH,
            "button",
            true,
        ));
        let scaffold_enabled = !store.draft_plugin_id().get_untracked().trim().is_empty()
            && !store.draft_plugin_name().get_untracked().trim().is_empty()
            && !store
                .draft_plugin_description()
                .get_untracked()
                .trim()
                .is_empty();
        targets.push(SnapshotTarget::new(
            target_ids::PLUGINS_SCAFFOLD,
            "button",
            scaffold_enabled,
        ));
    }

    if store.toast_visible().get_untracked() {
        targets.push(SnapshotTarget::new(
            target_ids::TOAST_DISMISS,
            "button",
            true,
        ));
    }

    if store.confirm_open().get_untracked() {
        targets.push(SnapshotTarget::new(
            target_ids::CONFIRM_DIALOG_CONFIRM,
            "button",
            true,
        ));
        targets.push(SnapshotTarget::new(
            target_ids::CONFIRM_DIALOG_CANCEL,
            "button",
            true,
        ));
    }

    if store.command_palette_open().get_untracked() {
        targets.push(SnapshotTarget::new(
            target_ids::COMMAND_PALETTE,
            "dialog",
            true,
        ));
    }

    targets
}

pub fn live_snapshot_targets_for_window(
    store: nana_ui::runtime::view::Store<WorkbenchStore>,
    registry: &TargetRegistry,
    world: &UiWorld,
) -> Vec<SnapshotTarget> {
    let mut targets = live_snapshot_targets(store);
    for target in &mut targets {
        if let Some(node_id) = registry.mounted_node_id(world, &target.id) {
            target.node_id = Some(node_id);
        }
    }
    targets
}

pub fn build_observation(app: &LiliaDesktopApp, window_id: WindowId) -> Result<Value, String> {
    let Some(session) = app.window_session(window_id) else {
        return Err(String::from("window session is not mounted"));
    };
    let store = session.store;
    let draft = store.draft_prompt().get_untracked();
    let pairing_uri = store.remote_pairing_uri().get_untracked();
    Ok(json!({
        "activeMode": store.active_mode().get_untracked(),
        "activeTab": store.active_tab().get_untracked().as_str(),
        "activeSettingsSection": store.active_settings_section().get_untracked().as_str(),
        "theme": store.theme_name().get_untracked(),
        "activeProjectId": store.active_project_id().get_untracked(),
        "activeTaskId": store.active_task_id().get_untracked(),
        "projectCount": store.projects().len(),
        "taskCount": store.tasks().len(),
        "messageCount": store.messages().len(),
        "timelineEventCount": store.timeline_event_count().get_untracked(),
        "pendingApprovalCount": store.pending_approval_count().get_untracked(),
        "providerReady": store.provider_ready().get_untracked(),
        "cacheHitLabel": store.cache_hit_label().get_untracked(),
        "draftLength": draft.chars().count(),
        "inspectorVisible": store.inspector_visible().get_untracked(),
        "inspectorWidthPx": store.inspector_width_px().get_untracked(),
        "activityFocusId": store.activity_focus_id().get_untracked(),
        "diffSplitLayout": store.diff_split_layout().get_untracked(),
        "workspaceFileCount": store.workspace_files().len(),
        "toastVisible": store.toast_visible().get_untracked(),
        "browserAvailable": store.browser_available().get_untracked(),
        "browserTabCount": store.browser_tabs().len(),
        "remoteHostEnabled": store.remote_host_enabled().get_untracked(),
        "remoteState": store.remote_state_label().get_untracked(),
        "remotePairingActive": !pairing_uri.is_empty(),
        "remoteDeviceCount": store.remote_devices().len(),
        "pluginCount": store.user_plugins().len(),
        "runtimeScopeCount": store.runtime_scopes().len(),
        "statusText": store.status_text().get_untracked(),
        "errors": app.debug_errors(),
    }))
}

pub fn prepare_frame_probe_request(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &Value,
) -> Result<Value, String> {
    let command = request.get("command").and_then(Value::as_str).unwrap_or("");
    match command {
        "ui-input-frame" => apply_composer_input(app, window_id, cx, request),
        "resize-panel-frame" => apply_panel_resize(app, window_id, cx, request),
        other => Err(format!("unsupported frame probe command `{other}`")),
    }
}

pub fn handle_debug_envelope(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    envelope: DebugRequestEnvelope,
) -> RuntimeProgramUpdate {
    let command = envelope
        .request
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("");
    if command == "quit" {
        let _ = envelope.responder.send(json!({ "ok": true }));
        return RuntimeProgramUpdate {
            window_commands: vec![WindowCommand::Close(WindowId::PRIMARY)],
            ..RuntimeProgramUpdate::default()
        };
    }

    if matches!(command, "ui-input-frame" | "resize-panel-frame") {
        let started = Instant::now();
        let prep_result = prepare_frame_probe_request(app, window_id, cx, &envelope.request);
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
                let _ = envelope
                    .responder
                    .send(json!({ "ok": false, "error": error }));
                return RuntimeProgramUpdate::default();
            }
        }
    }

    let reply = handle_sync_request(app, window_id, cx, &envelope.request);
    let _ = envelope.responder.send(reply);
    RuntimeProgramUpdate::redraw(window_id)
}

pub fn handle_sync_request(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &Value,
) -> Value {
    let Some(command) = request.get("command").and_then(Value::as_str) else {
        return json!({
            "ok": false,
            "error": "missing `command` string field",
        });
    };

    match command {
        "observe" => match build_observation(app, window_id) {
            Ok(observation) => json!({
                "ok": true,
                "protocol": AGENT_DEBUG_PROTOCOL_V2,
                "observation": observation,
            }),
            Err(error) => json!({ "ok": false, "error": error }),
        },
        "ui-snapshot" => {
            let Some(session) = app.window_session(window_id) else {
                return json!({ "ok": false, "error": "window session is not mounted" });
            };
            let targets: Vec<Value> = live_snapshot_targets_for_window(
                session.store,
                &session.targets,
                cx.world(),
            )
            .into_iter()
            .map(|target| target.to_json())
            .collect();
            json!({
                "ok": true,
                "snapshot": {
                    "targets": targets,
                },
            })
        }
        "ui-click" => match execute_ui_click(app, window_id, cx, request) {
            Ok(observation) => json!({
                "ok": true,
                "observation": observation,
            }),
            Err(error) => json!({
                "ok": false,
                "error": error,
            }),
        },
        "ui-input" => match apply_composer_input(app, window_id, cx, request) {
            Ok(observation) => json!({
                "ok": true,
                "observation": observation,
            }),
            Err(error) => json!({
                "ok": false,
                "error": error,
            }),
        },
        "set-theme" => {
            let Some(theme_raw) = request.get("theme").and_then(Value::as_str) else {
                return json!({
                    "ok": false,
                    "error": "missing `theme` string field",
                });
            };
            let appearance = match theme_raw {
                "light" => ThemeAppearance::Light,
                "dark" => ThemeAppearance::Dark,
                other => {
                    return json!({
                        "ok": false,
                        "error": format!("unsupported theme `{other}`; expected `light` or `dark`"),
                    });
                }
            };
            if let Err(err) = app.set_theme(window_id, cx, appearance) {
                app.record_error_status(window_id, cx, &err);
                return json!({
                    "ok": false,
                    "error": err.to_string(),
                });
            }
            match build_observation(app, window_id) {
                Ok(observation) => json!({
                    "ok": true,
                    "observation": observation,
                }),
                Err(error) => json!({ "ok": false, "error": error }),
            }
        }
        other => json!({
            "ok": false,
            "error": format!("unsupported agent-debug command `{other}`"),
        }),
    }
}

fn apply_composer_input(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &Value,
) -> Result<Value, String> {
    let target_id = request
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or_else(|| String::from("missing `targetId` string field"))?;
    if target_id != target_ids::COMPOSER_INPUT {
        return Err(format!(
            "target `{target_id}` does not accept text input; expected `{}`",
            target_ids::COMPOSER_INPUT
        ));
    }
    let text = request
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| String::from("missing `text` string field"))?;

    let store = app
        .window_session(window_id)
        .map(|session| session.store)
        .ok_or_else(|| String::from("window session is not mounted"))?;
    if store.active_tab().get_untracked().is_full_page() {
        return Err(format!(
            "target `{}` is not currently visible",
            target_ids::COMPOSER_INPUT
        ));
    }
    store.draft_prompt().set(text.to_owned());
    cx.flush_reactive().map_err(|err| err.to_string())?;
    build_observation(app, window_id)
}

fn apply_panel_resize(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &Value,
) -> Result<Value, String> {
    let extent_str = request
        .get("extent")
        .and_then(Value::as_str)
        .ok_or_else(|| String::from("missing `extent` string field"))?;
    let px = extent_str
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("invalid `extent` float string `{extent_str}`"))?;
    app.resize_inspector(window_id, cx, px).map_err(|err| {
        app.record_error_status(window_id, cx, &err);
        err.to_string()
    })?;
    build_observation(app, window_id)
}

fn execute_ui_click(
    app: &mut LiliaDesktopApp,
    window_id: WindowId,
    cx: &mut AppContext,
    request: &Value,
) -> Result<Value, String> {
    let target_id = request
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or_else(|| String::from("missing `targetId` string field"))?;
    let store = app
        .window_session(window_id)
        .map(|session| session.store)
        .ok_or_else(|| String::from("window session is not mounted"))?;
    let targets = live_snapshot_targets(store);
    let target = targets
        .iter()
        .find(|candidate| candidate.id == target_id)
        .ok_or_else(|| format!("target `{target_id}` is not visible or does not exist"))?;
    if !target.enabled {
        return Err(format!("target `{target_id}` is currently disabled"));
    }

    let result = if let Some(tab) = target_ids::tab_for_target_id(target_id) {
        app.select_tab(window_id, cx, tab)
    } else if let Some(mode) = target_ids::mode_for_target_id(target_id) {
        let action_id = ActionId::new(action_id_for_mode(mode));
        app.dispatch_window_action(window_id, cx, &action_id)
    } else if let Some(appearance) = target_ids::theme_for_target_id(target_id) {
        app.set_theme(window_id, cx, appearance)
    } else if target_id == target_ids::NEW_TASK {
        app.dispatch_window_action(window_id, cx, &ActionId::new(ACTION_NEW_TASK))
    } else if target_id == target_ids::PROJECT_OPEN {
        if let Some(path) = request.get("path").and_then(Value::as_str) {
            app.open_project_folder(window_id, cx, path)
        } else {
            Ok(())
        }
    } else if let Some(project_id) = target_id.strip_prefix(target_ids::PROJECT_PREFIX) {
        app.select_project(window_id, cx, project_id)
    } else if let Some(task_id) = target_id.strip_prefix(target_ids::TASK_PREFIX) {
        app.select_task(window_id, cx, task_id)
    } else if target_id == target_ids::COMPOSER_SEND {
        app.submit_prompt(window_id, cx)
    } else if target_id == target_ids::INSPECTOR_TOGGLE {
        app.toggle_inspector(window_id, cx)
    } else if target_id == target_ids::DIFF_REFRESH {
        app.refresh_diff(window_id, cx)
    } else if target_id == target_ids::FILES_REFRESH {
        app.refresh_workspace_files(window_id, cx)
    } else if target_id == target_ids::CONFIRM_DIALOG_CONFIRM {
        app.confirm_pending_action(window_id, cx)
    } else if target_id == target_ids::CONFIRM_DIALOG_CANCEL {
        app.cancel_pending_action(window_id, cx)
    } else if target_id == target_ids::TOAST_DISMISS {
        app.dismiss_toast(window_id, cx)
    } else if target_id == target_ids::PLUGINS_REFRESH {
        app.refresh_runtime(window_id, cx)
    } else if target_id == target_ids::PLUGINS_SCAFFOLD {
        app.scaffold_plugin(window_id, cx)
    } else if target_id == target_ids::SETTINGS_PROVIDER_SAVE {
        app.save_provider_profile(window_id, cx)
    } else if target_id == target_ids::SETTINGS_REMOTE_TOGGLE {
        app.remote_toggle_host(window_id, cx)
    } else if target_id == target_ids::SETTINGS_REMOTE_START_PAIRING {
        app.remote_start_pairing(window_id, cx)
    } else if target_id == target_ids::SETTINGS_REMOTE_CANCEL_PAIRING {
        app.remote_cancel_pairing(window_id, cx)
    } else if let Some(device_id) =
        target_id.strip_prefix(target_ids::SETTINGS_REMOTE_REVOKE_PREFIX)
    {
        app.remote_revoke_device(window_id, cx, device_id)
    } else if let Some(tab_id) = target_id.strip_prefix(target_ids::BROWSER_TAKEOVER_PREFIX) {
        let scope = find_browser_scope(store, tab_id)?;
        app.browser_take_over(window_id, cx, &scope)
    } else if let Some(tab_id) = target_id.strip_prefix(target_ids::BROWSER_RESUME_PREFIX) {
        let scope = find_browser_scope(store, tab_id)?;
        app.browser_resume_agent(window_id, cx, &scope)
    } else if let Some(tab_id) = target_id.strip_prefix(target_ids::BROWSER_CLOSE_PREFIX) {
        let scope = find_browser_scope(store, tab_id)?;
        app.browser_close_tab(window_id, cx, &scope)
    } else if let Some(action_id) = target_id.strip_prefix(target_ids::APPROVAL_APPROVE_PREFIX) {
        let resolution = find_approval_resolution(store, action_id, true)?;
        app.resolve_approval(window_id, cx, resolution)
    } else if let Some(action_id) = target_id.strip_prefix(target_ids::APPROVAL_DENY_PREFIX) {
        let resolution = find_approval_resolution(store, action_id, false)?;
        app.resolve_approval(window_id, cx, resolution)
    } else {
        return Err(format!("target `{target_id}` is not clickable"));
    };

    if let Err(err) = result {
        app.record_error_status(window_id, cx, &err);
        return Err(err.to_string());
    }

    build_observation(app, window_id)
}

fn find_browser_scope(
    store: nana_ui::runtime::view::Store<WorkbenchStore>,
    tab_id: &str,
) -> Result<BrowserScope, String> {
    let row = store
        .browser_tabs()
        .get_untracked()
        .into_iter()
        .find(|tab| tab.tab_id == tab_id)
        .ok_or_else(|| format!("browser tab `{tab_id}` not found"))?;
    let project_id = ProjectId::new(&row.project_id).map_err(|err| err.to_string())?;
    let task_id = TaskId::new(&row.task_id).map_err(|err| err.to_string())?;
    Ok(BrowserScope {
        project_id,
        task_id,
        tab_id: row.tab_id,
    })
}

fn find_approval_resolution(
    store: nana_ui::runtime::view::Store<WorkbenchStore>,
    action_id: &str,
    approved: bool,
) -> Result<ApprovalResolution, String> {
    let row = store
        .approvals()
        .get_untracked()
        .into_iter()
        .find(|approval| approval.action_id == action_id)
        .ok_or_else(|| format!("approval action `{action_id}` not found"))?;
    Ok(ApprovalResolution {
        session_id: row.session_id,
        turn_id: row.turn_id,
        action_id: row.action_id,
        version: row.version,
        approved,
    })
}
