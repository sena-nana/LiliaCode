mod coding;
mod settings;
mod terminal_browser;
mod tray;
mod turn;
mod workbench;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use lilia_harness::{
    AgentMessage, HarnessError, LiliaHarnessRuntime, LiliaMode, LiliaTrajectoryView, Project,
    RemoteBridgeServer, SubagentNode,
};
use lilia_platform::tray::SystemTrayHandle;
use lilia_storage::LiliaDataPaths;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{
    ActionRegistry, AppContext, Breadcrumb, CommandPalette, ConfirmDialog, DesktopShell,
    DocumentId, Entity, FrameworkError, ImageViewer, Keymap, KeymapState, MountedView,
    StableNodeId, Toast, ToastDismissed, ToastStack, ToastTone,
};
use nana_ui::settings::AppearanceSettings;
use nana_ui::theme::{
    CompiledTheme, ThemeAppearance, ThemeDefinition, ThemeTokens, builtin_theme_arc,
    install_theme_tokens,
};
use nana_ui::{
    ApplicationState, ApplicationWindow, RegionId, RoutedInput, RuntimeProgramContext,
    RuntimeProgramUpdate,
};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{FileDragKind, InputPayload, PointerPhase, WindowEvent, WindowId};
use serde::Deserialize;
use thiserror::Error;

use crate::actions::{build_action_keymap, build_action_registry};
use crate::messages::{DesktopMessage, PendingConfirmAction, ShellMsg, TerminalBrowserMsg};
use crate::store::{
    ConversationStoreStoreFields, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkspaceLayoutPrefs,
};
use crate::view::{mount_workbench_view_with_handles, place_toast_stack, toast_tone_from_str};

#[cfg(test)]
pub(crate) use terminal_browser::{browser_texture_slot_for_tab, decode_browser_png_bytes};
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
    pub document: DocumentId,
    pub store: Store<WorkbenchStore>,
    pub registry: ActionRegistry,
    pub keymap: Keymap,
    pub keymap_state: KeymapState,
    pub mounted: MountedView,
    pub breadcrumb: Entity<Breadcrumb>,
    pub shell: Entity<DesktopShell>,
    pub toast_stack: Entity<ToastStack>,
    pub active_toasts: Vec<Entity<Toast>>,
    pub toast_viewport_size: (f32, f32),
    pub confirm_dialog: Entity<ConfirmDialog>,
    pub command_palette: Entity<CommandPalette>,
    pub image_viewer: Entity<ImageViewer>,
    pub targets: crate::target_ids::TargetRegistry,
    pub dispatcher: crate::view::DesktopDispatcher,
    pub program_context: Option<RuntimeProgramContext<DesktopMessage>>,
    pub live_terminal_call_id: String,
}

pub const DEFAULT_WINDOW_WIDTH: f32 = 1280.0;
pub const DEFAULT_WINDOW_HEIGHT: f32 = 800.0;
const MIN_VALID_WINDOW_EXTENT: f32 = 100.0;
const WINDOW_STATE_DEBOUNCE: Duration = Duration::new(0, 500_000_000);

pub(super) fn compute_next_automation_wakeup_from_specs(
    specs: &[lilia_harness::AutomationSpec],
) -> Option<Instant> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut min_due: Option<u64> = None;
    let mut has_enabled = false;
    for spec in specs {
        if !spec.enabled {
            continue;
        }
        has_enabled = true;
        let due = spec.next_run_at_ms.unwrap_or(now_ms);
        min_due = Some(min_due.map_or(due, |prev| prev.min(due)));
    }
    if !has_enabled {
        return None;
    }
    let due_ms = min_due.unwrap_or(now_ms);
    if due_ms <= now_ms {
        Some(Instant::now())
    } else {
        let delta_ms = due_ms - now_ms;
        let secs = delta_ms / 1000;
        let nanos = ((delta_ms % 1000) * 1_000_000) as u32;
        Some(Instant::now() + Duration::new(secs, nanos))
    }
}

pub struct LiliaDesktopApp {
    harness: Arc<RwLock<LiliaHarnessRuntime>>,
    windows: HashMap<WindowId, WindowSession>,
    expanded_timeline_ids: HashSet<String>,
    next_task_seq: AtomicU64,
    next_browser_tab_seq: AtomicU64,
    remote_bridge: Arc<std::sync::Mutex<Option<RemoteBridgeServer>>>,
    tray_handle: Option<SystemTrayHandle>,
    keep_awake_guard: Option<lilia_platform::power::KeepAwakeGuard>,
    appearance: ThemeAppearance,
    appearance_settings: AppearanceSettings,
    layout_prefs: WorkspaceLayoutPrefs,
    viewport_width_px: f32,
    window_size: (f32, f32),
    window_position: Option<(f32, f32)>,
    window_state_dirty: bool,
    window_state_flush_at: Option<Instant>,
    pending_toasts: VecDeque<(String, String)>,
    pending_confirm_action: Option<PendingConfirmAction>,
    automation_tick_at: Option<Instant>,
    automation_tick_in_flight: Arc<AtomicBool>,
    host_textures: HashMap<WindowId, nana_ui::HostTextureRegistry>,
    gpu_context: Option<nana_ui::GpuContext>,
    browser_texture_cache: Vec<terminal_browser::CachedBrowserTexture>,
    browser_pending_decodes: HashSet<(String, String, u64)>,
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
        let appearance_settings = read_appearance_settings_from_home(harness.paths().home());
        let layout_prefs = read_workspace_layout_prefs_from_home(harness.paths().home());
        let (window_size, window_position) = read_window_geometry_from_home(harness.paths().home());
        let automation_tick_at = harness
            .list_automations()
            .ok()
            .and_then(|list| compute_next_automation_wakeup_from_specs(&list));
        let remote_bridge = if harness
            .remote_status()
            .is_ok_and(|status| status.host_enabled)
        {
            harness.start_lan_remote_bridge().ok()
        } else {
            None
        };
        Ok(Self {
            harness: Arc::new(RwLock::new(harness)),
            windows: HashMap::new(),
            expanded_timeline_ids: HashSet::new(),
            next_task_seq: AtomicU64::new(existing_tasks + 1),
            next_browser_tab_seq: AtomicU64::new(1),
            remote_bridge: Arc::new(std::sync::Mutex::new(remote_bridge)),
            tray_handle: None,
            keep_awake_guard: None,
            appearance,
            appearance_settings,
            layout_prefs,
            viewport_width_px: window_size.0,
            window_size,
            window_position,
            window_state_dirty: false,
            window_state_flush_at: None,
            pending_toasts: VecDeque::new(),
            pending_confirm_action: None,
            automation_tick_at,
            automation_tick_in_flight: Arc::new(AtomicBool::new(false)),
            host_textures: HashMap::new(),
            gpu_context: None,
            browser_texture_cache: Vec::new(),
            browser_pending_decodes: HashSet::new(),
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

    pub fn appearance_settings(&self) -> AppearanceSettings {
        self.appearance_settings
    }

    pub(crate) fn theme_tokens(&self) -> ThemeTokens {
        let base = ThemeDefinition::for_appearance(self.appearance);
        let mut tokens = ThemeTokens::from_definition(&base)
            .with_workspace_corners(self.appearance_settings.workspace_corners_enabled())
            .with_backdrop(
                self.appearance_settings
                    .window_material()
                    .wants_transparent_surface(),
                self.appearance_settings.backdrop_target(),
                self.appearance_settings.backdrop_opacity(),
                self.appearance_settings.titlebar_follows_sidebar(),
            );
        tokens.metrics = self.appearance_settings.metrics();
        tokens
    }

    pub(crate) fn compiled_theme(&self) -> Arc<CompiledTheme> {
        self.theme_tokens()
            .definition(self.appearance)
            .compile()
            .map(Arc::new)
            .unwrap_or_else(|_| builtin_theme_arc(self.appearance))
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
                let _ = probe.responder.send(
                    crate::agent_debug::AgentDebugResponse::ok()
                        .with_duration_ms(duration_ms)
                        .with_observation(probe.observation),
                );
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
                let _ = probe.responder.send(crate::agent_debug::AgentDebugResponse::err(
                    "window closed before frame presented",
                ));
            } else {
                remaining.push(probe);
            }
        }
        self.pending_frame_probes = remaining;
    }

    pub fn harness(&self) -> RwLockReadGuard<'_, LiliaHarnessRuntime> {
        self.harness.read().expect("harness lock poisoned")
    }

    pub(super) fn harness_read(&self) -> RwLockReadGuard<'_, LiliaHarnessRuntime> {
        self.harness.read().expect("harness lock poisoned")
    }

    pub(super) fn harness_write(&self) -> RwLockWriteGuard<'_, LiliaHarnessRuntime> {
        self.harness.write().expect("harness lock poisoned")
    }

    pub(super) fn harness_arc(&self) -> Arc<RwLock<LiliaHarnessRuntime>> {
        Arc::clone(&self.harness)
    }

    pub(super) fn dispatch_context_for(
        &self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Option<RuntimeProgramContext<DesktopMessage>> {
        context.cloned().or_else(|| {
            self.windows
                .get(&window_id)
                .and_then(|s| s.program_context.clone())
        })
    }

    fn kick_initial_background_sync(
        &mut self,
        window_id: WindowId,
        context: &RuntimeProgramContext<DesktopMessage>,
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
        let dispatch_ctx = context.clone();
        let harness = self.harness_arc();
        std::thread::spawn(move || {
            let guard = harness.read().expect("harness lock poisoned");
            if !active_project.is_empty()
                && let Ok(pid) = lilia_harness::ProjectId::new(&active_project)
            {
                if let Ok(projects) = guard.list_projects()
                    && let Some(root) = projects
                        .iter()
                        .find(|p| p.id == pid)
                        .and_then(coding::project_workspace_root)
                {
                    let files = if root.is_dir() {
                        coding::collect_workspace_files(&root)
                    } else {
                        Vec::new()
                    };
                    dispatch_ctx.dispatch(
                        crate::messages::CodingMsg::WorkspaceFilesLoaded {
                            project_id: active_project.clone(),
                            files,
                        }
                        .into(),
                    );
                }
                let git = coding::compute_git_refresh_payload(&guard, &pid).map(Box::new);
                dispatch_ctx.dispatch(
                    crate::messages::CodingMsg::GitStateRefreshed {
                        project_id: active_project.clone(),
                        result: git,
                    }
                    .into(),
                );
            }
            if let Ok(providers) = settings::collect_providers_sync_payload(&guard) {
                dispatch_ctx.dispatch(
                    crate::messages::SettingsMsg::ProvidersSynced {
                        payload: Box::new(providers),
                        toast: None,
                        reset_form: false,
                        error: None,
                    }
                    .into(),
                );
            }
            let mcp_rows = settings::collect_mcp_server_rows(&guard);
            dispatch_ctx.dispatch(
                crate::messages::SettingsMsg::McpRowsLoaded {
                    rows: mcp_rows,
                    toast: None,
                    clear_draft: false,
                }
                .into(),
            );
            let m10 = settings::collect_m10_settings_payload(&guard);
            dispatch_ctx.dispatch(
                crate::messages::SettingsMsg::M10SettingsLoaded(Box::new(m10)).into(),
            );
            let _ = active_task;
        });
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
        self.mount_window_inner(window_id, cx, document, false)
    }

    fn mount_window_inner(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        document: DocumentId,
        defer_heavy_io: bool,
    ) -> Result<(), DesktopError> {
        install_theme_tokens(cx, self.appearance, self.theme_tokens())?;
        let initial_state = self.build_initial_store_inner(defer_heavy_io)?;
        let initial_toast = initial_state.shell.toast_visible.then(|| {
            (
                initial_state.shell.toast_tone.clone(),
                initial_state.shell.toast_message.clone(),
            )
        });
        let handles = mount_workbench_view_with_handles(cx, document, initial_state)?;
        let registry = build_action_registry();
        let keymap = build_action_keymap();
        let toast_viewport_size = self.window_size;
        cx.update_component(handles.toast_stack, |stack, _| {
            place_toast_stack(stack, toast_viewport_size);
        })?;
        self.windows.insert(
            window_id,
            WindowSession {
                document,
                store: handles.store,
                registry,
                keymap,
                keymap_state: KeymapState::default(),
                mounted: handles.mounted,
                breadcrumb: handles.breadcrumb,
                shell: handles.shell,
                toast_stack: handles.toast_stack,
                active_toasts: Vec::new(),
                toast_viewport_size,
                confirm_dialog: handles.confirm_dialog,
                command_palette: handles.command_palette,
                image_viewer: handles.image_viewer,
                targets: handles.targets,
                dispatcher: handles.dispatcher,
                program_context: None,
                live_terminal_call_id: String::new(),
            },
        );
        if let Some((tone, message)) = initial_toast {
            self.pending_toasts.push_back((tone, message));
            self.sync_window_toast(window_id, cx)?;
        }
        Ok(())
    }

    pub(crate) fn sync_window_toast(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        if session.toast_viewport_size != self.window_size {
            let viewport = self.window_size;
            cx.update_component(session.toast_stack, |stack, _| {
                place_toast_stack(stack, viewport);
            })?;
            session.toast_viewport_size = viewport;
        }
        while let Some((tone, message)) = self.pending_toasts.pop_front() {
            let tone_val = toast_tone_from_str(&tone);
            let mut toast = Toast::new(message, tone_val)
                .dismissible(true)
                .close_label("关闭提示");
            if tone_val != ToastTone::Danger {
                toast = toast.timeout(Duration::from_secs(4));
            }
            let entity = cx.push_toast(session.toast_stack, toast)?;
            let toast_id = entity.stable_id();
            cx.on(entity, move |_, _: &ToastDismissed, view_cx| {
                view_cx.dispatch_program_all(crate::messages::DesktopMessage::from(ShellMsg::DismissToastNode(toast_id)));
            })?;
            session.active_toasts.push(entity);
        }
        let has_toasts = !session.active_toasts.is_empty();
        if session.store.shell().toast_visible().get_untracked() != has_toasts {
            session.store.shell().toast_visible().set(has_toasts);
        }
        Ok(())
    }

    pub fn dismiss_toast(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get_mut(&window_id) {
            cx.clear_toasts(session.toast_stack)?;
            session.active_toasts.clear();
            if session.store.shell().toast_visible().get_untracked() {
                session.store.shell().toast_visible().set(false);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn dismiss_toast_node(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        toast_id: StableNodeId,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get_mut(&window_id) {
            if let Some(pos) = session
                .active_toasts
                .iter()
                .position(|item| item.stable_id() == toast_id)
            {
                let entity = session.active_toasts.remove(pos);
                let _ = cx.remove_toast(session.toast_stack, entity)?;
            }
            let has_toasts = !session.active_toasts.is_empty();
            if session.store.shell().toast_visible().get_untracked() != has_toasts {
                session.store.shell().toast_visible().set(has_toasts);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn show_toast(&mut self, store: Store<WorkbenchStore>, tone: &str, message: impl Into<String>) {
        let message = message.into();
        let shell = store.shell();
        if shell.toast_message().get_untracked() != message {
            shell.toast_message().set(message.clone());
        }
        if shell.toast_tone().get_untracked() != tone {
            shell.toast_tone().set(tone.to_owned());
        }
        if !shell.toast_visible().get_untracked() {
            shell.toast_visible().set(true);
        }
        self.pending_toasts.push_back((tone.to_owned(), message));
    }

    pub fn window_state_flush_deadline(&self) -> Option<Instant> {
        self.window_state_flush_at
    }

    pub fn automation_tick_deadline(&self) -> Option<Instant> {
        self.automation_tick_at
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
            self.show_toast(store, "danger", message);
            let _ = cx.flush_reactive();
            let _ = self.sync_window_toast(window_id, cx);
        }
    }

    pub fn request_confirm(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        action: PendingConfirmAction,
    ) -> Result<(), DesktopError> {
        let palette_open = self.windows.get(&window_id).is_some_and(|session| {
            session
                .store
                .shell()
                .command_palette_open()
                .get_untracked()
        });
        if palette_open {
            let _ = self.close_command_palette(window_id, cx);
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let shell = session.store.shell();
        let (title, message, action_label) = confirm_copy_for_action(&action);
        self.pending_confirm_action = Some(action);
        shell.confirm_title().set(title);
        shell.confirm_message().set(message);
        shell.confirm_action_label().set(action_label);
        shell.confirm_danger().set(true);
        shell.confirm_open().set(true);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_pending_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.pending_confirm_action = None;
        if let Some(session) = self.windows.get(&window_id)
            && session.store.shell().confirm_open().get_untracked()
        {
            session.store.shell().confirm_open().set(false);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn confirm_pending_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(action) = self.pending_confirm_action.take() else {
            return self.cancel_pending_action(window_id, cx);
        };
        if let Some(session) = self.windows.get(&window_id)
            && session.store.shell().confirm_open().get_untracked()
        {
            session.store.shell().confirm_open().set(false);
        }
        match action {
            PendingConfirmAction::DeleteProject(id) => self.delete_project(window_id, cx, &id),
            PendingConfirmAction::DeleteTask(id) => self.delete_task(window_id, cx, &id),
            PendingConfirmAction::GitDiscardFile(path) => {
                self.git_discard_file(window_id, cx, &path)
            }
            PendingConfirmAction::GitRevertHunk { path, hunk_index } => {
                self.git_revert_hunk(window_id, cx, &path, hunk_index)
            }
            PendingConfirmAction::DeleteWorkspaceFile(path) => {
                self.delete_workspace_file(window_id, cx, &path)
            }
            PendingConfirmAction::DeleteProviderProfile(id) => {
                self.delete_provider_profile(window_id, cx, &id)
            }
            PendingConfirmAction::DeleteMcpServer { name, scope } => {
                self.delete_mcp_server(window_id, cx, &name, &scope)
            }
            PendingConfirmAction::DeleteHookRule { id, scope } => {
                self.delete_hook_rule(window_id, cx, &id, &scope)
            }
            PendingConfirmAction::DeleteGlobalSkill(name) => {
                self.delete_global_skill_action(window_id, cx, &name)
            }
            PendingConfirmAction::DeleteMemory(id) => self.delete_memory_action(window_id, cx, &id),
            PendingConfirmAction::DeleteAutomation(id) => {
                self.delete_automation_action(window_id, cx, &id)
            }
            PendingConfirmAction::DeleteCustomProfile(name) => {
                self.delete_custom_profile_action(window_id, cx, &name)
            }
            PendingConfirmAction::UninstallPlugin(id) => self.uninstall_plugin(window_id, cx, &id),
            PendingConfirmAction::RemoteRevokeDevice(device_id) => {
                self.remote_revoke_device(window_id, cx, &device_id)
            }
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
        let home = self.harness_read().paths().home().to_path_buf();
        let _ = write_window_geometry_to_home(
            &home,
            self.window_size.0,
            self.window_size.1,
            self.window_position,
        );
    }

    fn flush_window_state_async(&mut self) {
        if !self.window_state_dirty && self.window_state_flush_at.is_none() {
            return;
        }
        self.window_state_dirty = false;
        self.window_state_flush_at = None;
        let home = self.harness_read().paths().home().to_path_buf();
        let width = self.window_size.0;
        let height = self.window_size.1;
        let position = self.window_position;
        std::thread::spawn(move || {
            let _ = write_window_geometry_to_home(&home, width, height, position);
        });
    }
}

#[derive(Deserialize)]
struct MainWindowState {
    width: Option<f32>,
    height: Option<f32>,
    x: Option<f32>,
    y: Option<f32>,
}

pub fn read_window_geometry_from_home(home: &Path) -> ((f32, f32), Option<(f32, f32)>) {
    let default = (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
    let path = home.join("main-window-state.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (default, None);
    };
    let Ok(state) = serde_json::from_str::<MainWindowState>(&raw) else {
        return (default, None);
    };
    let size = match (state.width, state.height) {
        (Some(w), Some(h))
            if w.is_finite()
                && h.is_finite()
                && w > MIN_VALID_WINDOW_EXTENT
                && h > MIN_VALID_WINDOW_EXTENT =>
        {
            (w, h)
        }
        _ => default,
    };
    let pos = match (state.x, state.y) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some((x, y)),
        _ => None,
    };
    (size, pos)
}

pub fn write_window_geometry_to_home(
    home: &Path,
    width: f32,
    height: f32,
    position: Option<(f32, f32)>,
) -> std::io::Result<()> {
    if !width.is_finite()
        || !height.is_finite()
        || width <= MIN_VALID_WINDOW_EXTENT
        || height <= MIN_VALID_WINDOW_EXTENT
    {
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

pub(crate) fn read_appearance_settings_from_home(home: &Path) -> AppearanceSettings {
    let mut settings = AppearanceSettings::default();
    let path = home.join("appearance-settings.json");
    if let Ok(raw) = std::fs::read_to_string(path) {
        let _ = settings.restore_json(&raw);
    }
    settings
}

pub(crate) fn write_appearance_settings_to_home(
    home: &Path,
    settings: &AppearanceSettings,
) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    let json = settings
        .to_json()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let path = home.join("appearance-settings.json");
    let tmp = home.join(".appearance-settings.json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub(crate) fn read_workspace_layout_prefs_from_home(home: &Path) -> WorkspaceLayoutPrefs {
    let path = home.join("workspace-layout.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<WorkspaceLayoutPrefs>(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn write_workspace_layout_prefs_to_home(
    home: &Path,
    prefs: &WorkspaceLayoutPrefs,
) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    let json = serde_json::to_string_pretty(prefs)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let path = home.join("workspace-layout.json");
    let tmp = home.join(".workspace-layout.json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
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
            let terminal_service = self.harness_read().terminal_service();
            terminal_service.set_wakeup_sink(None);
            terminal_service.close_all();
            self.harness_read().shutdown_browser();
            self.shutdown_tray_and_keep_awake();
        }
        self.windows.remove(&id);
        self.host_textures.remove(&id);
        self.forget_browser_texture_window(id);
        #[cfg(debug_assertions)]
        self.fail_pending_frame_probes_for_window(id);
    }

    fn theme(&self) -> Arc<CompiledTheme> {
        self.compiled_theme()
    }

    fn window_material_mode_for(&self, _id: WindowId) -> nana_ui::MaterialEffect {
        nana_ui::settings::window_material_effect(self.appearance_settings.window_material())
    }

    fn appearance_backdrop_opacity_for(&self, _id: WindowId) -> f32 {
        self.appearance_settings.backdrop_opacity()
    }

    fn build(
        &mut self,
        window: &mut ApplicationWindow,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> Result<(), Self::Error> {
        let window_id = context.window_id();
        self.host_textures.insert(window_id, window.textures.clone());
        self.gpu_context = Some(context.gpu().clone());
        let textures = window.textures.clone();
        self.upload_cached_browser_textures_to(window_id, &textures);
        let document = window.document.document();
        self.mount_window_inner(window_id, window.document.context_mut(), document, true)?;
        if let Some(session) = self.windows.get_mut(&window_id) {
            session.program_context = Some(context.clone());
            session.dispatcher.set_context(context.clone());
        }
        if window_id == WindowId::PRIMARY {
            let launch_ctx = context.clone();
            lilia_platform::launcher::set_launch_request_callback(Some(Arc::new(move |req| {
                launch_ctx.dispatch(ShellMsg::ApplyLaunchRequest(req).into());
            })));
            let pty_ctx = context.clone();
            self.harness_read()
                .terminal_service()
                .set_wakeup_sink(Some(Arc::new(move |ev| {
                    pty_ctx.dispatch(TerminalBrowserMsg::PtyWakeup(ev).into());
                })));
            self.start_system_tray(window_id, Some(context), cfg!(test));
            self.kick_initial_background_sync(window_id, context);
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
                let conversation = session.store.conversation();
                match drag.kind {
                    FileDragKind::Hover => {
                        if !conversation.file_drag_hovering().get_untracked() {
                            conversation.file_drag_hovering().set(true);
                            let _ = cx.flush_reactive();
                            return Ok(RuntimeProgramUpdate::redraw(id));
                        }
                    }
                    FileDragKind::Cancel => {
                        if conversation.file_drag_hovering().get_untracked() {
                            conversation.file_drag_hovering().set(false);
                            let _ = cx.flush_reactive();
                            return Ok(RuntimeProgramUpdate::redraw(id));
                        }
                    }
                    FileDragKind::Drop => {
                        if conversation.file_drag_hovering().get_untracked() {
                            conversation.file_drag_hovering().set(false);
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
            InputPayload::Pointer(pointer) => {
                if matches!(pointer.phase, PointerPhase::Move | PointerPhase::Up)
                    && let Some(session) = self.windows.get(&id)
                    && session.store.shell().inspector_visible().get_untracked()
                    && !session
                        .store
                        .shell()
                        .active_tab()
                        .get_untracked()
                        .is_full_page()
                    && let Ok(extent) =
                        cx.read(session.shell, |s| s.model.region_extent(&RegionId::Inspector))
                {
                    let width = extent
                        .clamp(
                            crate::view::INSPECTOR_MIN_WIDTH_PX,
                            crate::view::INSPECTOR_MAX_WIDTH_PX,
                        )
                        .round() as u32;
                    if width > 0
                        && session
                            .store
                            .shell()
                            .inspector_width_px()
                            .get_untracked()
                            != width
                    {
                        session.store.shell().inspector_width_px().set(width);
                        session.store.shell().inspector_user_resized().set(true);
                        let _ = cx.flush_reactive();
                        return Ok(RuntimeProgramUpdate::redraw(id));
                    }
                }
            }
            _ => {}
        }
        Ok(RuntimeProgramUpdate::default())
    }

    fn next_wakeup(&self) -> Option<Instant> {
        [self.window_state_flush_at, self.automation_tick_at]
            .into_iter()
            .flatten()
            .min()
    }

    fn wake(
        &mut self,
        now: Instant,
        _windows: &mut HashMap<WindowId, ApplicationWindow>,
        context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        if self.window_state_dirty
            && self
                .window_state_flush_at
                .is_some_and(|deadline| now >= deadline)
        {
            self.flush_window_state_async();
        }
        if self
            .automation_tick_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.trigger_periodic_automation_tick(now, Some(context));
        }
        RuntimeProgramUpdate::default()
    }

    fn close_requested(
        &mut self,
        id: WindowId,
        _windows: &mut HashMap<WindowId, ApplicationWindow>,
        _context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        self.flush_window_state();
        let tray_native = self.is_tray_native_active();
        let has_remote_bridge = self
            .remote_bridge
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false);
        let background_active = has_remote_bridge || self.automation_tick_at.is_some();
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
        match self.process_desktop_message(window_id, cx, Some(context), message) {
            Ok(window_commands) => {
                let mut update = RuntimeProgramUpdate::redraw(window_id);
                update.window_commands = window_commands;
                update
            }
            Err(err) => {
                self.record_error_status(window_id, cx, &err);
                RuntimeProgramUpdate::redraw(window_id)
            }
        }
    }
}

impl LiliaDesktopApp {
    pub(crate) fn process_desktop_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: DesktopMessage,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        let mut window_commands = Vec::new();
        match message {
            DesktopMessage::Shell(msg) => {
                window_commands = self.handle_shell_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Conversation(msg) => {
                self.handle_conversation_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Coding(msg) => {
                self.handle_coding_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::TerminalBrowser(msg) => {
                self.handle_terminal_browser_message(window_id, cx, context, msg)?;
            }
            DesktopMessage::Settings(msg) => {
                self.handle_settings_message(window_id, cx, context, msg)?;
            }
            #[cfg(debug_assertions)]
            DesktopMessage::AgentDebug(_) => unreachable!(),
        }
        self.sync_window_toast(window_id, cx)?;
        Ok(window_commands)
    }
}

fn confirm_copy_for_action(action: &PendingConfirmAction) -> (String, String, String) {
    match action {
        PendingConfirmAction::DeleteProject(_) => (
            String::from("删除项目"),
            String::from("确定从工作区移除该项目及其会话索引吗？本地磁盘文件不会被删除。"),
            String::from("删除项目"),
        ),
        PendingConfirmAction::DeleteTask(_) => (
            String::from("删除会话"),
            String::from("确定删除该会话及历史轨迹吗？此操作不可撤销。"),
            String::from("删除会话"),
        ),
        PendingConfirmAction::GitDiscardFile(path) => (
            String::from("放弃文件更改"),
            format!("确定放弃 `{path}` 的未暂存修改吗？该文件中的未提交改动将永久丢失。"),
            String::from("放弃更改"),
        ),
        PendingConfirmAction::GitRevertHunk { path, hunk_index } => (
            String::from("还原代码块"),
            format!(
                "确定还原 `{path}` 的第 #{} 处变更块吗？此操作不可撤销。",
                hunk_index + 1
            ),
            String::from("还原块"),
        ),
        PendingConfirmAction::DeleteWorkspaceFile(path) => (
            String::from("删除工作区文件"),
            format!("确定从磁盘删除文件 `{path}` 吗？此操作不可撤销。"),
            String::from("删除文件"),
        ),
        PendingConfirmAction::DeleteProviderProfile(id) => (
            String::from("删除模型服务"),
            format!("确定删除模型服务配置 `{id}` 及其系统钥匙串凭据吗？"),
            String::from("删除配置"),
        ),
        PendingConfirmAction::DeleteMcpServer { name, .. } => (
            String::from("删除 MCP 服务"),
            format!("确定移除 MCP 服务 `{name}` 吗？"),
            String::from("删除服务"),
        ),
        PendingConfirmAction::DeleteHookRule { id, .. } => (
            String::from("删除 Hook 规则"),
            format!("确定删除生命周期 Hook `{id}` 吗？"),
            String::from("删除规则"),
        ),
        PendingConfirmAction::DeleteGlobalSkill(name) => (
            String::from("删除全局技能"),
            format!("确定删除全局技能 `/{name}` 吗？"),
            String::from("删除技能"),
        ),
        PendingConfirmAction::DeleteMemory(_) => (
            String::from("删除长期记忆"),
            String::from("确定删除该条长期记忆吗？删除后无法恢复。"),
            String::from("删除记忆"),
        ),
        PendingConfirmAction::DeleteAutomation(_) => (
            String::from("删除定时任务"),
            String::from("确定删除该定时自动化任务吗？"),
            String::from("删除任务"),
        ),
        PendingConfirmAction::DeleteCustomProfile(name) => (
            String::from("删除自定义配置"),
            format!("确定删除自定义配置 `{name}` 吗？"),
            String::from("删除配置"),
        ),
        PendingConfirmAction::UninstallPlugin(id) => (
            String::from("卸载扩展插件"),
            format!("确定卸载扩展 `{id}` 吗？"),
            String::from("卸载插件"),
        ),
        PendingConfirmAction::RemoteRevokeDevice(device_id) => (
            String::from("撤销已授权设备"),
            format!("确定撤销设备 `{device_id}` 的远程访问权限吗？"),
            String::from("撤销授权"),
        ),
    }
}
