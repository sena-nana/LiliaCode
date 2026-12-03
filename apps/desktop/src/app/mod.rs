mod coding;
mod settings_extensions;
mod terminal_browser;
mod turn;
mod workbench;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use lilia_harness::{
    AgentMessage, HarnessError, LiliaHarnessRuntime, LiliaMode, LiliaTrajectoryView, Project,
    RemoteBridgeServer, SubagentNode,
};
use lilia_platform::tray::SystemTrayHandle;
use lilia_storage::LiliaDataPaths;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{
    ActionRegistry, AppContext, Breadcrumb, DocumentId, Entity, FrameworkError, MountedView,
};
use nana_ui::theme::{CompiledTheme, ThemeAppearance, builtin_theme_arc};
use nana_ui::{
    ApplicationState, ApplicationWindow, RoutedInput, RuntimeProgramContext, RuntimeProgramUpdate,
};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{FileDragKind, InputPayload, WindowEvent, WindowId};
use thiserror::Error;

use crate::actions::{ACTION_OPEN_PROJECT, build_action_registry};
use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields};
use crate::view::{DesktopMessage, mount_workbench_view_with_handles};

#[cfg(test)]
pub(crate) use turn::build_ask_user_answers;
pub(crate) use turn::interaction_rows_from_requests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalResolution {
    pub session_id: String,
    pub turn_id: String,
    pub action_id: String,
    pub version: u64,
    pub approved: bool,
}

#[derive(Debug, Error)]
pub enum DesktopError {
    #[error(transparent)]
    Framework(#[from] FrameworkError),
    #[error(transparent)]
    Harness(#[from] HarnessError),
}

struct ResolvedSelection {
    project_id: String,
    task_id: String,
    messages: Vec<AgentMessage>,
    trajectory_view: Option<LiliaTrajectoryView>,
    subagents: Vec<SubagentNode>,
}

pub struct WindowSession {
    pub store: Store<WorkbenchStore>,
    pub registry: ActionRegistry,
    pub mounted: MountedView,
    pub breadcrumb: Entity<Breadcrumb>,
}

const WINDOW_STATE_DEBOUNCE: Duration = Duration::from_millis(500);
const TOAST_AUTO_DISMISS_DURATION: Duration = Duration::from_secs(4);
pub(super) const AUTOMATION_TICK_INTERVAL: Duration = Duration::from_secs(15);

pub struct LiliaDesktopApp {
    harness: LiliaHarnessRuntime,
    windows: HashMap<WindowId, WindowSession>,
    expanded_timeline_ids: HashSet<String>,
    next_task_seq: AtomicU64,
    next_browser_tab_seq: AtomicU64,
    remote_bridge: Option<RemoteBridgeServer>,
    tray_handle: Option<SystemTrayHandle>,
    keep_awake_guard: Option<lilia_platform::power::KeepAwakeGuard>,
    pty_reader_stops: HashMap<String, Arc<AtomicBool>>,
    appearance: ThemeAppearance,
    viewport_width_px: f32,
    window_size: (f32, f32),
    window_position: Option<(f32, f32)>,
    window_state_dirty: bool,
    window_state_flush_at: Option<Instant>,
    toast_dismiss_at: Option<Instant>,
    automation_tick_at: Option<Instant>,
    automation_tick_in_flight: Arc<AtomicBool>,
    #[cfg(debug_assertions)]
    debug_listener_started: bool,
    #[cfg(debug_assertions)]
    pending_frame_probes: Vec<crate::agent_debug::PendingFrameProbe>,
    #[cfg(debug_assertions)]
    debug_errors: Vec<String>,
}

impl LiliaDesktopApp {
    pub fn from_harness(harness: LiliaHarnessRuntime) -> Result<Self, DesktopError> {
        let existing_tasks = harness.list_tasks()?.len() as u64;
        let appearance = read_appearance_from_home(harness.paths().home());
        let (window_size, window_position) = read_window_geometry_from_home(harness.paths().home());
        let has_enabled_automations = harness
            .list_automations()
            .ok()
            .is_some_and(|list| list.iter().any(|spec| spec.enabled));
        let remote_bridge = if harness
            .remote_status()
            .is_ok_and(|status| status.host_enabled)
        {
            harness.start_lan_remote_bridge().ok()
        } else {
            None
        };
        Ok(Self {
            harness,
            windows: HashMap::new(),
            expanded_timeline_ids: HashSet::new(),
            next_task_seq: AtomicU64::new(existing_tasks + 1),
            next_browser_tab_seq: AtomicU64::new(1),
            remote_bridge,
            tray_handle: None,
            keep_awake_guard: None,
            pty_reader_stops: HashMap::new(),
            appearance,
            viewport_width_px: window_size.0,
            window_size,
            window_position,
            window_state_dirty: false,
            window_state_flush_at: None,
            toast_dismiss_at: None,
            automation_tick_at: has_enabled_automations
                .then(|| Instant::now() + AUTOMATION_TICK_INTERVAL),
            automation_tick_in_flight: Arc::new(AtomicBool::new(false)),
            #[cfg(debug_assertions)]
            debug_listener_started: false,
            #[cfg(debug_assertions)]
            pending_frame_probes: Vec::new(),
            #[cfg(debug_assertions)]
            debug_errors: Vec::new(),
        })
    }

    pub fn appearance(&self) -> ThemeAppearance {
        self.appearance
    }

    #[cfg(debug_assertions)]
    pub(crate) fn debug_errors(&self) -> &[String] {
        &self.debug_errors
    }

    #[cfg(debug_assertions)]
    pub(crate) fn push_pending_frame_probe(
        &mut self,
        probe: crate::agent_debug::PendingFrameProbe,
    ) {
        self.pending_frame_probes.push(probe);
    }

    #[cfg(debug_assertions)]
    pub fn complete_pending_frame_probes(&mut self, window_id: WindowId) {
        if self.pending_frame_probes.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut remaining = Vec::new();
        for probe in self.pending_frame_probes.drain(..) {
            if probe.window_id == window_id {
                let duration_ms = now.duration_since(probe.started).as_secs_f64() * 1000.0;
                let _ = probe.responder.send(serde_json::json!({
                    "ok": true,
                    "durationMs": duration_ms,
                    "observation": probe.observation,
                }));
            } else {
                remaining.push(probe);
            }
        }
        self.pending_frame_probes = remaining;
    }

    #[cfg(debug_assertions)]
    fn fail_pending_frame_probes_for_window(&mut self, window_id: WindowId) {
        if self.pending_frame_probes.is_empty() {
            return;
        }
        let mut remaining = Vec::new();
        for probe in self.pending_frame_probes.drain(..) {
            if probe.window_id == window_id {
                let _ = probe.responder.send(serde_json::json!({
                    "ok": false,
                    "error": "window closed before frame presented",
                }));
            } else {
                remaining.push(probe);
            }
        }
        self.pending_frame_probes = remaining;
    }

    pub fn harness(&self) -> &LiliaHarnessRuntime {
        &self.harness
    }

    pub fn window_session(&self, window_id: WindowId) -> Option<&WindowSession> {
        self.windows.get(&window_id)
    }

    pub fn mount_window(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        document: DocumentId,
    ) -> Result<(), DesktopError> {
        cx.set_theme_tokens(builtin_theme_arc(self.appearance))?;
        let initial_state = self.build_initial_store()?;
        let (mounted, store, breadcrumb) =
            mount_workbench_view_with_handles(cx, document, initial_state)?;
        let registry = build_action_registry();
        self.windows.insert(
            window_id,
            WindowSession {
                store,
                registry,
                mounted,
                breadcrumb,
            },
        );
        Ok(())
    }

    pub fn dismiss_toast(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.toast_dismiss_at = None;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if session.store.toast_visible().get_untracked() {
            session.store.toast_visible().set(false);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn show_toast(&mut self, store: Store<WorkbenchStore>, tone: &str, message: impl Into<String>) {
        let message = message.into();
        if store.toast_message().get_untracked() != message {
            store.toast_message().set(message);
        }
        if store.toast_tone().get_untracked() != tone {
            store.toast_tone().set(tone.to_owned());
        }
        if !store.toast_visible().get_untracked() {
            store.toast_visible().set(true);
        }
        if tone == "danger" || tone == "error" {
            self.toast_dismiss_at = None;
        } else {
            self.toast_dismiss_at = Some(Instant::now() + TOAST_AUTO_DISMISS_DURATION);
        }
    }

    pub fn toast_dismiss_deadline(&self) -> Option<Instant> {
        self.toast_dismiss_at
    }

    pub fn window_state_flush_deadline(&self) -> Option<Instant> {
        self.window_state_flush_at
    }

    pub fn automation_tick_deadline(&self) -> Option<Instant> {
        self.automation_tick_at
    }

    pub fn process_timers(
        &mut self,
        now: Instant,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let mut changed = false;
        if self.window_state_dirty
            && self
                .window_state_flush_at
                .is_some_and(|deadline| now >= deadline)
        {
            self.flush_window_state();
        }
        if self
            .toast_dismiss_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.toast_dismiss_at = None;
            if let Some(session) = self.windows.get(&window_id)
                && session.store.toast_visible().get_untracked()
            {
                session.store.toast_visible().set(false);
                cx.flush_reactive()?;
                changed = true;
            }
        }
        Ok(changed)
    }

    pub(crate) fn record_error_status(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        err: &DesktopError,
    ) {
        let message = err.to_string();
        #[cfg(debug_assertions)]
        {
            if self.debug_errors.len() >= 32 {
                self.debug_errors.remove(0);
            }
            self.debug_errors.push(message.clone());
        }
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            store.status_text().set(message.clone());
            self.show_toast(store, "danger", message);
            let _ = cx.flush_reactive();
        }
    }

    pub fn schedule_window_state_persist(&mut self, width: f32, height: f32) {
        if !width.is_finite() || !height.is_finite() || width <= 100.0 || height <= 100.0 {
            return;
        }
        self.window_size = (width, height);
        self.viewport_width_px = width;
        self.window_state_dirty = true;
        self.window_state_flush_at = Some(Instant::now() + WINDOW_STATE_DEBOUNCE);
    }

    pub fn schedule_window_position_persist(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        self.window_position = Some((x, y));
        self.window_state_dirty = true;
        self.window_state_flush_at = Some(Instant::now() + WINDOW_STATE_DEBOUNCE);
    }

    pub fn flush_window_state(&mut self) {
        if !self.window_state_dirty && self.window_state_flush_at.is_none() {
            return;
        }
        self.window_state_dirty = false;
        self.window_state_flush_at = None;
        let home = self.harness.paths().home();
        let _ = write_window_geometry_to_home(
            home,
            self.window_size.0,
            self.window_size.1,
            self.window_position,
        );
    }
}

pub fn read_window_geometry_from_home(home: &Path) -> ((f32, f32), Option<(f32, f32)>) {
    let default = (1440.0_f32, 900.0_f32);
    let path = home.join("main-window-state.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (default, None);
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (default, None);
    };
    let width = match json.get("width").and_then(serde_json::Value::as_f64) {
        Some(w) if w.is_finite() && w > 100.0 => w as f32,
        _ => return (default, None),
    };
    let height = match json.get("height").and_then(serde_json::Value::as_f64) {
        Some(h) if h.is_finite() && h > 100.0 => h as f32,
        _ => default.1,
    };
    let pos = match (
        json.get("x").and_then(serde_json::Value::as_f64),
        json.get("y").and_then(serde_json::Value::as_f64),
    ) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some((x as f32, y as f32)),
        _ => None,
    };
    ((width, height), pos)
}

pub fn read_window_size_from_home(home: &Path) -> (f32, f32) {
    read_window_geometry_from_home(home).0
}

pub fn write_window_geometry_to_home(
    home: &Path,
    width: f32,
    height: f32,
    position: Option<(f32, f32)>,
) -> std::io::Result<()> {
    if !width.is_finite() || !height.is_finite() || width <= 100.0 || height <= 100.0 {
        return Ok(());
    }
    std::fs::create_dir_all(home)?;
    let path = home.join("main-window-state.json");
    let tmp = home.join(".main-window-state.json.tmp");
    let mut payload = serde_json::json!({
        "width": (width.round() as u32),
        "height": (height.round() as u32),
    });
    if let Some((x, y)) = position
        && x.is_finite()
        && y.is_finite()
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("x".to_owned(), serde_json::json!(x.round() as i32));
        obj.insert("y".to_owned(), serde_json::json!(y.round() as i32));
    }
    std::fs::write(&tmp, serde_json::to_string_pretty(&payload)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn write_window_size_to_home(home: &Path, width: f32, height: f32) -> std::io::Result<()> {
    write_window_geometry_to_home(home, width, height, None)
}

fn appearance_name(appearance: ThemeAppearance) -> &'static str {
    match appearance {
        ThemeAppearance::Light => "light",
        ThemeAppearance::Dark | ThemeAppearance::Custom => "dark",
    }
}

fn read_appearance_from_home(home: &std::path::Path) -> ThemeAppearance {
    let path = home.join("appearance.theme");
    match std::fs::read_to_string(path) {
        Ok(raw) if raw.trim().eq_ignore_ascii_case("light") => ThemeAppearance::Light,
        _ => ThemeAppearance::Dark,
    }
}

fn has_bound_workspace(project: &Project) -> bool {
    project
        .workspace_path
        .as_deref()
        .is_some_and(|path| !path.trim().is_empty())
        || project
            .git_workspace
            .as_ref()
            .and_then(|git| git.worktree_path.as_deref().or(git.repository.as_deref()))
            .is_some_and(|path| !path.trim().is_empty())
}

impl ApplicationState for LiliaDesktopApp {
    type Message = DesktopMessage;
    type Error = DesktopError;

    fn initialize(_: &RuntimeProgramContext<Self::Message>) -> Result<Self, Self::Error> {
        let paths = LiliaDataPaths::resolve();
        let harness = LiliaHarnessRuntime::open(paths, LiliaMode::Standard)?;
        Self::from_harness(harness)
    }

    fn window_closed(&mut self, id: WindowId) {
        self.flush_window_state();
        if id == WindowId::PRIMARY {
            lilia_platform::launcher::set_launch_request_callback(None);
            for (_, stop) in self.pty_reader_stops.drain() {
                stop.store(true, Ordering::Release);
            }
            self.harness.pty_sessions().close_all();
            self.harness.shutdown_browser();
            self.keep_awake_guard.take();
            if let Some(tray) = self.tray_handle.take() {
                tray.shutdown();
            }
        }
        self.windows.remove(&id);
        #[cfg(debug_assertions)]
        self.fail_pending_frame_probes_for_window(id);
    }

    fn theme(&self) -> Arc<CompiledTheme> {
        builtin_theme_arc(self.appearance)
    }

    fn build(
        &mut self,
        window: &mut ApplicationWindow,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> Result<(), Self::Error> {
        let window_id = context.window_id();
        let document = window.document.document();
        self.mount_window(window_id, window.document.context_mut(), document)?;
        if window_id == WindowId::PRIMARY {
            let launch_ctx = context.clone();
            lilia_platform::launcher::set_launch_request_callback(Some(Arc::new(move |req| {
                launch_ctx.dispatch(DesktopMessage::ApplyLaunchRequest(req));
            })));
            self.start_system_tray(window_id, Some(context), cfg!(test));
        }
        #[cfg(debug_assertions)]
        if window_id == WindowId::PRIMARY && !self.debug_listener_started {
            self.debug_listener_started = crate::agent_debug::maybe_start_listener(context);
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn presented(
        &mut self,
        _window: &mut ApplicationWindow,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        self.complete_pending_frame_probes(context.window_id());
        RuntimeProgramUpdate::default()
    }

    fn window_event(
        &mut self,
        event: &WindowEvent,
        _context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        if let WindowEvent::Resized { geometry, .. } = event
            && !geometry.maximized
            && geometry.logical_size.0 > 100.0
            && geometry.logical_size.1 > 100.0
        {
            self.schedule_window_state_persist(geometry.logical_size.0, geometry.logical_size.1);
        }
        if let WindowEvent::Moved { geometry, .. } = event
            && !geometry.maximized
            && let Some((x, y)) = geometry.logical_position
        {
            self.schedule_window_position_persist(x, y);
        }
        RuntimeProgramUpdate::default()
    }

    fn input_event(
        &mut self,
        id: WindowId,
        input: RoutedInput<'_>,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> Result<RuntimeProgramUpdate, FrameworkError> {
        let Some(window) = windows.get_mut(&id) else {
            return Ok(RuntimeProgramUpdate::default());
        };
        let cx = window.document.context_mut();
        match &input.event.payload {
            InputPayload::Key(key) => {
                match self.handle_key_shortcut(
                    id,
                    cx,
                    Some(context),
                    key,
                    input.disposition.prevent_default,
                ) {
                    Ok(true) => return Ok(RuntimeProgramUpdate::redraw(id)),
                    Ok(false) => {}
                    Err(err) => {
                        self.record_error_status(id, cx, &err);
                        return Ok(RuntimeProgramUpdate::redraw(id));
                    }
                }
            }
            InputPayload::FileDrag(drag) => {
                let Some(session) = self.windows.get(&id) else {
                    return Ok(RuntimeProgramUpdate::default());
                };
                let store = session.store;
                match drag.kind {
                    FileDragKind::Hover => {
                        if !store.file_drag_hovering().get_untracked() {
                            store.file_drag_hovering().set(true);
                            let _ = cx.flush_reactive();
                            return Ok(RuntimeProgramUpdate::redraw(id));
                        }
                    }
                    FileDragKind::Cancel => {
                        if store.file_drag_hovering().get_untracked() {
                            store.file_drag_hovering().set(false);
                            let _ = cx.flush_reactive();
                            return Ok(RuntimeProgramUpdate::redraw(id));
                        }
                    }
                    FileDragKind::Drop => {
                        if store.file_drag_hovering().get_untracked() {
                            store.file_drag_hovering().set(false);
                        }
                        if !drag.paths.is_empty() {
                            if let Err(err) = self.attach_composer_files(id, cx, drag.paths.clone())
                            {
                                self.record_error_status(id, cx, &err);
                            }
                        } else {
                            let _ = cx.flush_reactive();
                        }
                        return Ok(RuntimeProgramUpdate::redraw(id));
                    }
                }
            }
            _ => {}
        }
        Ok(RuntimeProgramUpdate::default())
    }

    fn next_wakeup(&self) -> Option<Instant> {
        [
            self.window_state_flush_at,
            self.toast_dismiss_at,
            self.automation_tick_at,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn wake(
        &mut self,
        now: Instant,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        if self.window_state_dirty
            && self
                .window_state_flush_at
                .is_some_and(|deadline| now >= deadline)
        {
            self.flush_window_state();
        }
        if self
            .automation_tick_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.trigger_periodic_automation_tick(now, Some(context));
        }
        let mut redraw_window: Option<WindowId> = None;
        if self
            .toast_dismiss_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.toast_dismiss_at = None;
            for (&wid, window) in windows.iter_mut() {
                if let Some(session) = self.windows.get(&wid)
                    && session.store.toast_visible().get_untracked()
                {
                    session.store.toast_visible().set(false);
                    let _ = window.document.context_mut().flush_reactive();
                    redraw_window = Some(wid);
                }
            }
        }
        match redraw_window {
            Some(wid) => RuntimeProgramUpdate::redraw(wid),
            None => RuntimeProgramUpdate::default(),
        }
    }

    fn close_requested(
        &mut self,
        id: WindowId,
        _windows: &mut HashMap<WindowId, ApplicationWindow>,
        _context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        self.flush_window_state();
        let tray_native = self
            .tray_handle
            .as_ref()
            .is_some_and(|tray| tray.status().native_active);
        let background_active = self.remote_bridge.is_some() || self.automation_tick_at.is_some();
        if id == WindowId::PRIMARY && tray_native && background_active {
            return RuntimeProgramUpdate {
                window_commands: vec![
                    WindowCommand::SetMinimized {
                        id,
                        minimized: true,
                    },
                    WindowCommand::SetSkipTaskbar {
                        id,
                        skip_taskbar: true,
                    },
                ],
                ..RuntimeProgramUpdate::default()
            };
        }
        RuntimeProgramUpdate {
            window_commands: vec![WindowCommand::Close(id)],
            ..RuntimeProgramUpdate::default()
        }
    }

    fn update(
        &mut self,
        message: Self::Message,
        windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        let window_id = context.window_id();
        let Some(window) = windows.get_mut(&window_id) else {
            return RuntimeProgramUpdate::default();
        };
        let cx = window.document.context_mut();
        #[cfg(debug_assertions)]
        if let DesktopMessage::AgentDebug(envelope) = message {
            return crate::agent_debug::handle_debug_envelope(self, window_id, cx, envelope);
        }
        if let DesktopMessage::PickProjectFolder = message {
            let dispatch_ctx = context.clone();
            std::thread::spawn(move || {
                let picked = lilia_platform::dialog::pick(lilia_platform::FileDialogRequest {
                    title: Some(String::from("选择本地项目目录")),
                    select_directories: true,
                    ..Default::default()
                });
                if let Some(path) = picked.into_iter().next() {
                    dispatch_ctx.dispatch(DesktopMessage::OpenProjectFolder(
                        path.to_string_lossy().into_owned(),
                    ));
                }
            });
            return RuntimeProgramUpdate::default();
        }
        if let DesktopMessage::PickComposerAttachments = message {
            let dispatch_ctx = context.clone();
            std::thread::spawn(move || {
                let picked = lilia_platform::dialog::pick(lilia_platform::FileDialogRequest {
                    title: Some(String::from("选择文件或图片附件")),
                    multiple: true,
                    ..Default::default()
                });
                if !picked.is_empty() {
                    dispatch_ctx.dispatch(DesktopMessage::AttachComposerFiles(picked));
                }
            });
            return RuntimeProgramUpdate::default();
        }
        let result = match message {
            DesktopMessage::DispatchAction(action) => {
                if action.as_str() == ACTION_OPEN_PROJECT {
                    context.dispatch(DesktopMessage::PickProjectFolder);
                    Ok(())
                } else {
                    self.dispatch_window_action(window_id, cx, &action)
                }
            }
            DesktopMessage::SelectTab(tab) => self.select_tab(window_id, cx, tab),
            DesktopMessage::OpenActivityDetail { tab, focus_id } => {
                self.open_activity_detail(window_id, cx, tab, focus_id)
            }
            DesktopMessage::BackToActivityOverview => self.back_to_activity_overview(window_id, cx),
            DesktopMessage::ToggleRightCard(card) => self.toggle_right_card(window_id, cx, card),
            DesktopMessage::CloseRightCard(card) => self.close_right_card(window_id, cx, card),
            DesktopMessage::ToggleOverviewSection(section) => {
                self.toggle_overview_section(window_id, cx, section)
            }
            DesktopMessage::SelectProject(project_id) => {
                self.select_project(window_id, cx, &project_id)
            }
            DesktopMessage::SelectTask(task_id) => self.select_task(window_id, cx, &task_id),
            DesktopMessage::PickProjectFolder => unreachable!(),
            DesktopMessage::OpenProjectFolder(path) => {
                self.open_project_folder(window_id, cx, &path)
            }
            DesktopMessage::NewTaskInProject(project_id) => {
                self.new_task_in_project(window_id, cx, &project_id)
            }
            DesktopMessage::ToggleProjectCollapse(project_id) => {
                self.toggle_project_collapse(window_id, cx, &project_id)
            }
            DesktopMessage::SelectSettingsSection(section) => {
                self.select_settings_section(window_id, cx, section)
            }
            DesktopMessage::ApplyProviderPreset(preset) => {
                self.apply_provider_preset(window_id, cx, preset)
            }
            DesktopMessage::SelectWorkspaceFile(path) => {
                self.select_workspace_file(window_id, cx, &path)
            }
            DesktopMessage::RefreshWorkspaceFiles => self.refresh_workspace_files(window_id, cx),
            DesktopMessage::ToggleDiffLayout => self.toggle_diff_layout(window_id, cx),
            DesktopMessage::DismissToast => self.dismiss_toast(window_id, cx),
            DesktopMessage::ToggleCommandPalette => self.toggle_command_palette(window_id, cx),
            DesktopMessage::CloseCommandPalette => self.close_command_palette(window_id, cx),
            DesktopMessage::NavigateCommandPalette(delta) => {
                self.navigate_command_palette(window_id, cx, delta)
            }
            DesktopMessage::ConfirmCommandPalette => {
                self.confirm_command_palette(window_id, cx, Some(context))
            }
            DesktopMessage::ExecuteCommandPaletteAction(action) => {
                self.execute_command_palette_action(window_id, cx, Some(context), &action)
            }
            DesktopMessage::PickComposerAttachments => unreachable!(),
            DesktopMessage::AttachComposerFiles(paths) => {
                self.attach_composer_files(window_id, cx, paths).map(|_| ())
            }
            DesktopMessage::PasteClipboardAttachments => self
                .paste_clipboard_attachments(window_id, cx)
                .map(|attached| {
                    if !attached && let Some(session) = self.windows.get(&window_id) {
                        let store = session.store;
                        self.show_toast(store, "info", "剪贴板中没有可粘贴的图片或文件");
                        let _ = cx.flush_reactive();
                    }
                }),
            DesktopMessage::RemoveComposerAttachment(id) => {
                self.remove_composer_attachment(window_id, cx, &id)
            }
            DesktopMessage::SelectMentionFile(rel_path) => {
                self.select_mention_file(window_id, cx, &rel_path)
            }
            DesktopMessage::ExecuteSlashCommand(cmd) => self
                .execute_slash_command(window_id, cx, Some(context), &cmd)
                .map(|_| ()),
            DesktopMessage::SetTheme(appearance) => self.set_theme(window_id, cx, appearance),
            DesktopMessage::ToggleSidebar => self.toggle_sidebar(window_id, cx),
            DesktopMessage::ToggleInspector => self.toggle_inspector(window_id, cx),
            DesktopMessage::ResizeInspector(px) => self.resize_inspector(window_id, cx, px),
            DesktopMessage::RefreshDiff => self.refresh_diff(window_id, cx),
            DesktopMessage::RefreshRuntime => self.refresh_runtime(window_id, cx),
            DesktopMessage::ScaffoldPlugin => self.scaffold_plugin(window_id, cx),
            DesktopMessage::ValidatePlugin(plugin_id) => {
                self.validate_plugin(window_id, cx, &plugin_id)
            }
            DesktopMessage::ReloadPlugin(plugin_id) => {
                self.reload_plugin(window_id, cx, &plugin_id)
            }
            DesktopMessage::SaveProviderProfile => self.save_provider_profile(window_id, cx),
            DesktopMessage::EditProviderProfile(provider_id) => {
                self.edit_provider_profile(window_id, cx, &provider_id)
            }
            DesktopMessage::DeleteProviderProfile(provider_id) => {
                self.delete_provider_profile(window_id, cx, &provider_id)
            }
            DesktopMessage::SetDefaultProvider(provider_id) => {
                self.set_default_provider(window_id, cx, &provider_id)
            }
            DesktopMessage::TestProviderConnection(target_id) => {
                self.start_test_provider_connection(window_id, cx, context, target_id)
            }
            DesktopMessage::ProviderConnectionTested { label, result } => {
                self.handle_provider_connection_tested(window_id, cx, &label, result)
            }
            DesktopMessage::ImportEnvProvider(env_var) => {
                self.import_env_provider(window_id, cx, &env_var)
            }
            DesktopMessage::ResetProviderForm => self.reset_provider_form(window_id, cx),
            DesktopMessage::SubmitPrompt => {
                self.start_async_submit_prompt(window_id, cx, context, None, true)
            }
            DesktopMessage::StreamReasoningDelta { task_id, delta } => {
                self.handle_stream_reasoning_delta(window_id, cx, &task_id, &delta)
            }
            DesktopMessage::StreamTextDelta { task_id, delta } => {
                self.handle_stream_text_delta(window_id, cx, &task_id, &delta)
            }
            DesktopMessage::StreamStatusNote { task_id, note } => {
                self.handle_stream_status_note(window_id, cx, &task_id, &note)
            }
            DesktopMessage::TurnFinished {
                task_id,
                status_note,
                error,
                cancelled,
            } => self.handle_turn_finished(window_id, cx, &task_id, status_note, error, cancelled),
            DesktopMessage::StopGeneration => self.stop_generation(window_id, cx),
            DesktopMessage::TogglePlanMode => self.toggle_plan_mode(window_id, cx),
            DesktopMessage::CompactActiveSession => self.compact_active_session(window_id, cx),
            DesktopMessage::ForkActiveSession => self.fork_task_at_turn(window_id, cx, None),
            DesktopMessage::TimelineToggleExpand(row_id) => {
                self.timeline_toggle_expand(window_id, cx, &row_id)
            }
            DesktopMessage::TimelineInspect(row_id) => {
                self.timeline_inspect(window_id, cx, &row_id)
            }
            DesktopMessage::TimelineQuote(row_id) => self.timeline_quote(window_id, cx, &row_id),
            DesktopMessage::TimelineCopy(row_id) => self.timeline_copy(window_id, cx, &row_id),
            DesktopMessage::TimelineRetry(row_id) => {
                let prompt = self
                    .windows
                    .get(&window_id)
                    .and_then(|session| {
                        session
                            .store
                            .timeline_entries()
                            .get_untracked()
                            .into_iter()
                            .find(|item| item.id == row_id && item.can_retry)
                    })
                    .map(|entry| entry.copy_text());
                match prompt {
                    Some(text) => {
                        self.start_async_submit_prompt(window_id, cx, context, Some(text), false)
                    }
                    None => Ok(()),
                }
            }
            DesktopMessage::TimelineRegenerate(row_id) => {
                self.start_async_regenerate(window_id, cx, context, &row_id)
            }
            DesktopMessage::TimelineFork(row_id) => self.timeline_fork(window_id, cx, &row_id),
            DesktopMessage::TimelineStartEdit(row_id) => {
                self.timeline_start_edit(window_id, cx, &row_id)
            }
            DesktopMessage::CancelEditUserMessage => self.cancel_edit_user_message(window_id, cx),
            DesktopMessage::ToggleAskUserOption {
                interaction_id,
                question_id,
                value,
                multi_select,
            } => self.toggle_ask_user_option(
                window_id,
                cx,
                &interaction_id,
                &question_id,
                &value,
                multi_select,
            ),
            DesktopMessage::SetAskUserFreeText { key, value } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let mut map = session.store.ask_user_free_texts().get_untracked();
                    map.insert(key, value);
                    session.store.ask_user_free_texts().set(map);
                }
                Ok(())
            }
            DesktopMessage::SubmitAskUser { interaction_id } => {
                self.start_async_submit_ask_user(window_id, cx, context, &interaction_id)
            }
            DesktopMessage::ApprovePlan { interaction_id } => {
                self.start_async_approve_plan(window_id, cx, context, &interaction_id)
            }
            DesktopMessage::RevisePlan { interaction_id } => {
                self.start_async_revise_plan(window_id, cx, context, &interaction_id)
            }
            DesktopMessage::CancelInteraction { interaction_id } => {
                self.start_async_cancel_interaction(window_id, cx, context, &interaction_id)
            }
            DesktopMessage::ApplyLaunchRequest(request) => {
                match self.apply_launch_request(window_id, cx, request) {
                    Ok(()) => {
                        let mut update = RuntimeProgramUpdate::redraw(window_id);
                        update.window_commands = vec![
                            WindowCommand::SetSkipTaskbar {
                                id: window_id,
                                skip_taskbar: false,
                            },
                            WindowCommand::SetMinimized {
                                id: window_id,
                                minimized: false,
                            },
                            WindowCommand::Focus(window_id),
                        ];
                        return update;
                    }
                    Err(err) => Err(err),
                }
            }
            DesktopMessage::StartRenameProject(project_id) => {
                self.start_rename_project(window_id, cx, &project_id)
            }
            DesktopMessage::StartRenameTask(task_id) => {
                self.start_rename_task(window_id, cx, &task_id)
            }
            DesktopMessage::CommitRename => self.commit_rename(window_id, cx),
            DesktopMessage::CancelRename => self.cancel_rename(window_id, cx),
            DesktopMessage::DeleteProject(project_id) => {
                self.delete_project(window_id, cx, &project_id)
            }
            DesktopMessage::DeleteTask(task_id) => self.delete_task(window_id, cx, &task_id),
            DesktopMessage::ResolveApproval {
                session_id,
                turn_id,
                action_id,
                version,
                approved,
            } => self.start_async_approval(
                window_id,
                cx,
                context,
                ApprovalResolution {
                    session_id,
                    turn_id,
                    action_id,
                    version,
                    approved,
                },
            ),
            DesktopMessage::BrowserTakeOver(scope) => self.browser_take_over(window_id, cx, &scope),
            DesktopMessage::BrowserResumeAgent(scope) => {
                self.browser_resume_agent(window_id, cx, &scope)
            }
            DesktopMessage::BrowserCloseTab(scope) => self.browser_close_tab(window_id, cx, &scope),
            DesktopMessage::BrowserRejectHostRequest(request_id) => {
                self.browser_reject_host_request(window_id, cx, request_id)
            }
            DesktopMessage::RemoteToggleHost => self.remote_toggle_host(window_id, cx),
            DesktopMessage::RemoteStartPairing => self.remote_start_pairing(window_id, cx),
            DesktopMessage::RemoteCancelPairing => self.remote_cancel_pairing(window_id, cx),
            DesktopMessage::RemoteRevokeDevice(device_id) => {
                self.remote_revoke_device(window_id, cx, &device_id)
            }
            DesktopMessage::SetDraftMcpTransport(transport) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .draft_mcp_transport()
                        .set(transport.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            DesktopMessage::SaveMcpServer => self.save_mcp_server(window_id, cx),
            DesktopMessage::EditMcpServer(name) => self.edit_mcp_server(window_id, cx, &name),
            DesktopMessage::ToggleMcpServer {
                name,
                scope,
                enabled,
            } => self.toggle_mcp_server(window_id, cx, &name, &scope, enabled),
            DesktopMessage::DeleteMcpServer { name, scope } => {
                self.delete_mcp_server(window_id, cx, &name, &scope)
            }
            DesktopMessage::SetDraftHookEvent(event) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.draft_hook_event().set(event.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            DesktopMessage::SaveHookRule => self.save_hook_rule(window_id, cx),
            DesktopMessage::ToggleHookRule { id, scope, enabled } => {
                self.toggle_hook_rule(window_id, cx, &id, &scope, enabled)
            }
            DesktopMessage::DeleteHookRule { id, scope } => {
                self.delete_hook_rule(window_id, cx, &id, &scope)
            }
            DesktopMessage::CreateGlobalSkill => self.create_global_skill_action(window_id, cx),
            DesktopMessage::DeleteGlobalSkill(name) => {
                self.delete_global_skill_action(window_id, cx, &name)
            }
            DesktopMessage::UseSkillInComposer(name) => {
                self.use_skill_in_composer(window_id, cx, &name)
            }
            DesktopMessage::SelectWebSearchProvider(provider) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.web_search_provider().set(provider.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            DesktopMessage::SaveWebSearchConfig => {
                self.save_web_search_config_action(window_id, cx)
            }
            DesktopMessage::MarkWorkspaceFileDirty => self.mark_workspace_file_dirty(window_id, cx),
            DesktopMessage::SaveWorkspaceFile => {
                self.save_workspace_file(window_id, cx, Some(context))
            }
            DesktopMessage::LspDiagnosticsUpdated {
                project_id,
                diagnostics,
            } => self.handle_lsp_diagnostics_updated(window_id, cx, &project_id, diagnostics),
            DesktopMessage::ToggleNewFileForm => self.toggle_new_file_form(window_id, cx),
            DesktopMessage::CreateWorkspaceFile => self.create_workspace_file(window_id, cx),
            DesktopMessage::DeleteWorkspaceFile(path) => {
                self.delete_workspace_file(window_id, cx, &path)
            }
            DesktopMessage::SetDiffViewStaged(staged) => {
                self.set_diff_view_staged(window_id, cx, staged)
            }
            DesktopMessage::GitStageFile(path) => self.git_stage_file(window_id, cx, &path),
            DesktopMessage::GitUnstageFile(path) => self.git_unstage_file(window_id, cx, &path),
            DesktopMessage::GitDiscardFile(path) => self.git_discard_file(window_id, cx, &path),
            DesktopMessage::GitStageHunk { path, hunk_index } => {
                self.git_stage_hunk(window_id, cx, &path, hunk_index)
            }
            DesktopMessage::GitUnstageHunk { path, hunk_index } => {
                self.git_unstage_hunk(window_id, cx, &path, hunk_index)
            }
            DesktopMessage::GitRevertHunk { path, hunk_index } => {
                self.git_revert_hunk(window_id, cx, &path, hunk_index)
            }
            DesktopMessage::GitCommitChanges => self.git_commit_changes(window_id, cx),
            DesktopMessage::SetTerminalSubtab(tab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.terminal_subtab().set(tab.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            DesktopMessage::PtySpawnTab => {
                self.pty_spawn_tab(window_id, cx, Some(context)).map(|_| ())
            }
            DesktopMessage::PtySelectTab(sid) => self.pty_select_tab(window_id, cx, &sid),
            DesktopMessage::PtyCloseTab(sid) => self.pty_close_tab(window_id, cx, &sid),
            DesktopMessage::PtySendInput { session_id, bytes } => {
                self.pty_send_input(window_id, cx, &session_id, &bytes)
            }
            DesktopMessage::PtySendCommandLine => self.pty_send_command_line(window_id, cx),
            DesktopMessage::PtySendInterrupt => {
                let active_id = self
                    .windows
                    .get(&window_id)
                    .map(|s| s.store.active_pty_id().get_untracked())
                    .unwrap_or_default();
                if !active_id.is_empty() {
                    self.pty_send_input(window_id, cx, &active_id, b"\x03")
                } else {
                    Ok(())
                }
            }
            DesktopMessage::PtyResize {
                session_id,
                cols,
                rows,
            } => self.pty_resize(window_id, cx, &session_id, cols, rows),
            DesktopMessage::PtyOutputUpdated(sid) => self.pty_refresh_output(window_id, cx, &sid),
            DesktopMessage::LiveTerminalChunkReceived {
                call_id,
                is_stderr,
                text,
                elapsed_ms,
            } => self
                .handle_live_terminal_chunk(window_id, cx, &call_id, is_stderr, &text, elapsed_ms),
            DesktopMessage::CancelActiveAgentTerminal => {
                self.cancel_active_agent_terminal(window_id, cx)
            }
            DesktopMessage::BrowserNewTab => self.browser_new_tab(window_id, cx, Some(context)),
            DesktopMessage::BrowserSelectTab(key) => self.browser_select_tab(window_id, cx, &key),
            DesktopMessage::BrowserHostNavigate => {
                self.browser_host_navigate(window_id, cx, Some(context))
            }
            DesktopMessage::BrowserHostBack(scope) => {
                self.browser_host_back(window_id, cx, Some(context), &scope)
            }
            DesktopMessage::BrowserHostForward(scope) => {
                self.browser_host_forward(window_id, cx, Some(context), &scope)
            }
            DesktopMessage::BrowserHostReload(scope) => {
                self.browser_host_reload(window_id, cx, Some(context), &scope)
            }
            DesktopMessage::BrowserHostScreenshot(scope) => {
                self.browser_host_screenshot(window_id, cx, Some(context), &scope)
            }
            DesktopMessage::BrowserHostClick => {
                self.browser_host_click(window_id, cx, Some(context))
            }
            DesktopMessage::BrowserHostType => self.browser_host_type(window_id, cx, Some(context)),
            DesktopMessage::BrowserHostScroll(x, y) => {
                self.browser_host_scroll(window_id, cx, Some(context), x, y)
            }
            DesktopMessage::BrowserHostResult {
                scope,
                result,
                toast_on_success,
            } => self.handle_browser_host_result(window_id, cx, &scope, result, toast_on_success),
            DesktopMessage::BrowserApproveHostRequest(req_id) => {
                self.browser_approve_host_request(window_id, cx, Some(context), req_id)
            }
            DesktopMessage::BrowserUploadFilesPicked { request_id, paths } => self
                .browser_approve_host_request_with_paths(
                    window_id,
                    cx,
                    Some(context),
                    request_id,
                    Some(paths),
                ),
            DesktopMessage::BrowserHostDecisionApplied { request_id, result } => {
                self.handle_browser_host_decision_applied(window_id, cx, request_id, result)
            }
            DesktopMessage::SetSubagentsSubtab(subtab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.subagents_subtab().set(subtab.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            DesktopMessage::ExportTrajectoryJsonl => self.export_trajectory_jsonl(window_id, cx),
            DesktopMessage::AbortSubagent(sub_id) => self.abort_subagent(window_id, cx, &sub_id),
            DesktopMessage::ToggleSubagentTranscript(sub_id) => {
                self.toggle_subagent_transcript(window_id, cx, &sub_id)
            }
            DesktopMessage::SetDraftPluginKind(kind) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.draft_plugin_kind().set(kind.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            DesktopMessage::SetDraftMemoryScope(scope) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.draft_memory_scope().set(scope.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            DesktopMessage::SaveMemory => self.save_memory_action(window_id, cx),
            DesktopMessage::EditMemory(id) => self.edit_memory_action(window_id, cx, &id),
            DesktopMessage::CancelEditMemory => self.cancel_edit_memory_action(window_id, cx),
            DesktopMessage::DeleteMemory(id) => self.delete_memory_action(window_id, cx, &id),
            DesktopMessage::SaveAutomation => self.save_automation_action(window_id, cx),
            DesktopMessage::EditAutomation(id) => self.edit_automation_action(window_id, cx, &id),
            DesktopMessage::CancelEditAutomation => {
                self.cancel_edit_automation_action(window_id, cx)
            }
            DesktopMessage::ToggleAutomation { id, enabled } => {
                self.toggle_automation_action(window_id, cx, &id, enabled)
            }
            DesktopMessage::RunAutomationNow(id) => {
                self.run_automation_now_action(window_id, cx, Some(context), &id)
            }
            DesktopMessage::DeleteAutomation(id) => {
                self.delete_automation_action(window_id, cx, &id)
            }
            DesktopMessage::AutomationTickCompleted { runs, error } => {
                self.handle_automation_tick_completed(window_id, cx, runs, error)
            }
            DesktopMessage::SetDraftProfileBaseMode(mode) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.draft_profile_base_mode().set(mode.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            DesktopMessage::SaveCustomProfile => self.save_custom_profile_action(window_id, cx),
            DesktopMessage::EditCustomProfile(name) => {
                self.edit_custom_profile_action(window_id, cx, &name)
            }
            DesktopMessage::ActivateCustomProfile(name) => {
                self.activate_custom_profile_action(window_id, cx, &name)
            }
            DesktopMessage::DeleteCustomProfile(name) => {
                self.delete_custom_profile_action(window_id, cx, &name)
            }
            DesktopMessage::PickLegacyDbFile => self.pick_legacy_db_file(context),
            DesktopMessage::LegacyDbPicked(path) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.draft_legacy_db_path().set(path);
                }
                self.preview_legacy_import_action(window_id, cx)
            }
            DesktopMessage::PreviewLegacyImport => self.preview_legacy_import_action(window_id, cx),
            DesktopMessage::ExecuteLegacyImport => self.execute_legacy_import_action(window_id, cx),
            DesktopMessage::TrayEventReceived(tray_event) => {
                match self.handle_tray_event(window_id, cx, tray_event) {
                    Ok(commands) => {
                        let mut update = RuntimeProgramUpdate::redraw(window_id);
                        update.window_commands = commands;
                        return update;
                    }
                    Err(err) => Err(err),
                }
            }
            #[cfg(debug_assertions)]
            DesktopMessage::AgentDebug(_) => unreachable!(),
        };
        if let Err(err) = result {
            self.record_error_status(window_id, cx, &err);
        }
        RuntimeProgramUpdate::redraw(window_id)
    }
}
