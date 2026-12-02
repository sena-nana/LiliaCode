use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
#[cfg(debug_assertions)]
use std::time::Instant;

use lilia_harness::{
    AgentEvent, AgentMessage, BrowserHostDecision, BrowserScope, DomainSummary, HarnessError,
    LiliaHarnessRuntime, LiliaMode, LiliaProviderProfile, LiliaTrajectoryView, ModelStreamEvent,
    PermissionDecision, PermissionDecisionKind, ProductTask, Project, ProjectId,
    ProviderConnectionTestResult, RemoteBridgeServer, RemoteControlStatus, RuntimeIntrospection,
    ScaffoldPluginRequest, SubagentNode, TaskId, default_credential_key_for_provider,
    test_provider_connection,
};
use lilia_storage::LiliaDataPaths;
use nana_ui::runtime::view::{Store, StoreList, StorePath};
use nana_ui::runtime::{
    ActionId, ActionRegistry, AppContext, Breadcrumb, DocumentId, Entity, FrameworkError,
    KeyContext, MountedView,
};
use nana_ui::theme::{CompiledTheme, ThemeAppearance, builtin_theme_arc};
use nana_ui::{ApplicationState, ApplicationWindow, RuntimeProgramContext, RuntimeProgramUpdate};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{WindowEvent, WindowId};
use thiserror::Error;

use crate::actions::{
    ACTION_NEW_TASK, ACTION_REFRESH_DIFF, build_action_registry, mode_for_action_id,
    tab_for_action_id,
};
use crate::store::{
    ApprovalRow, BrowserHostRequestRow, BrowserTabRow, ContextProviderRow, DiffFileRow,
    DomainItemRow, GitStatusEntryRow, MessageRow, ProjectRow, RemoteDeviceRow, RuntimeScopeRow,
    RuntimeToolRow, SettingsSection, SubagentRow, TaskRow, TelemetrySnapshot, TerminalRecordRow,
    TrajectoryRow, UserPluginRow, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    WorkspaceFileEntryRow, approval_rows_from_view, browser_host_request_rows_from_requests,
    browser_tab_rows_from_states, build_ready_status, context_provider_rows_from_introspection,
    detected_env_rows_from_harness, diff_file_rows_from_result, domain_item_rows_from_summary,
    effective_open_right_cards_untracked, fallback_right_card_for_tab,
    format_browser_backend_label, git_status_entries_from_snapshot, git_status_summary_text,
    message_rows_from_agent, provider_rows_from_profiles, remote_device_rows_from_status,
    runtime_scope_rows_from_introspection, runtime_tool_rows_from_introspection,
    subagent_rows_from_nodes, terminal_rows_from_task, trajectory_rows_from_view,
    user_plugin_rows_from_summaries,
};
use crate::timeline::{StepKind, TimelineRole, timeline_entries_from_harness};
use crate::view::{
    DesktopMessage, INSPECTOR_MAX_WIDTH_PX, INSPECTOR_MIN_WIDTH_PX, INSPECTOR_OVERVIEW_WIDTH_PX,
    compute_breadcrumb_items, default_detail_width_for_viewport, mount_workbench_view_with_handles,
};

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

pub struct LiliaDesktopApp {
    harness: LiliaHarnessRuntime,
    windows: HashMap<WindowId, WindowSession>,
    expanded_timeline_ids: HashSet<String>,
    next_task_seq: AtomicU64,
    remote_bridge: Option<RemoteBridgeServer>,
    appearance: ThemeAppearance,
    viewport_width_px: f32,
    window_size: (f32, f32),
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
        let window_size = read_window_size_from_home(harness.paths().home());
        Ok(Self {
            harness,
            windows: HashMap::new(),
            expanded_timeline_ids: HashSet::new(),
            next_task_seq: AtomicU64::new(existing_tasks + 1),
            remote_bridge: None,
            appearance,
            viewport_width_px: window_size.0,
            window_size,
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

    pub fn dispatch_window_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        action: &ActionId,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let key_ctx = KeyContext::new(["workbench"]);
        if !session.registry.is_available(action, &key_ctx) {
            return Ok(());
        }
        let store = session.store;
        let current_project = store.active_project_id().get_untracked();
        let current_task = store.active_task_id().get_untracked();

        if let Some(mode) = mode_for_action_id(action) {
            self.harness.switch_mode(mode)?;
            self.sync_store_from_harness(
                store,
                (!current_project.is_empty()).then_some(current_project.as_str()),
                (!current_task.is_empty()).then_some(current_task.as_str()),
                Some(format!("Switched to {} mode", mode.label())),
            )?;
            cx.flush_reactive()?;
            return Ok(());
        }

        if let Some(tab) = tab_for_action_id(action) {
            return self.select_tab(window_id, cx, tab);
        }

        if action.as_str() == ACTION_REFRESH_DIFF {
            return self.refresh_diff(window_id, cx);
        }

        if action.as_str() == ACTION_NEW_TASK {
            let (project_id, task_id, title) = self.create_bound_task(&current_project)?;
            self.sync_store_from_harness(
                store,
                Some(&project_id),
                Some(&task_id),
                Some(format!("Created {title} ({task_id})")),
            )?;
            self.sync_breadcrumb(window_id, cx)?;
            cx.flush_reactive()?;
        }

        Ok(())
    }

    pub fn select_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        tab: WorkbenchTab,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.active_tab().get_untracked() != tab {
            store.active_tab().set(tab);
        }
        if !store.activity_focus_id().get_untracked().is_empty() {
            store.activity_focus_id().set(String::new());
        }
        if tab.is_inspector_detail() {
            store.open_right_cards().set(vec![tab]);
            if !store.inspector_visible().get_untracked() {
                store.inspector_visible().set(true);
            }
            self.apply_inspector_width_for_open_cards(store);
        } else if tab == WorkbenchTab::Conversation {
            if store.inspector_visible().get_untracked() {
                store
                    .open_right_cards()
                    .set(vec![WorkbenchTab::Conversation]);
            }
            self.apply_inspector_width_for_tab(store, tab);
        }
        self.sync_tab_passive_data(store, tab)?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_activity_detail(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        tab: WorkbenchTab,
        focus_id: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let focus = focus_id.unwrap_or_default();
        if store.active_tab().get_untracked() != tab {
            store.active_tab().set(tab);
        }
        if store.activity_focus_id().get_untracked() != focus {
            store.activity_focus_id().set(focus);
        }
        if !tab.is_full_page() {
            let mut open = effective_open_right_cards_untracked(store);
            let card = fallback_right_card_for_tab(tab);
            if !open.contains(&card) {
                open.push(card);
            }
            store.open_right_cards().set(open);
            if !store.inspector_visible().get_untracked() {
                store.inspector_visible().set(true);
            }
        }
        self.apply_inspector_width_for_open_cards(store);
        self.sync_tab_passive_data(store, tab)?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn back_to_activity_overview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.active_tab().set(WorkbenchTab::Conversation);
        }
        if !store.activity_focus_id().get_untracked().is_empty() {
            store.activity_focus_id().set(String::new());
        }
        store
            .open_right_cards()
            .set(vec![WorkbenchTab::Conversation]);
        if !store.inspector_visible().get_untracked() {
            store.inspector_visible().set(true);
        }
        self.apply_inspector_width_for_open_cards(store);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_right_card(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        card: WorkbenchTab,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let card = fallback_right_card_for_tab(card);
        let mut open = effective_open_right_cards_untracked(store);
        if let Some(pos) = open.iter().position(|existing| *existing == card) {
            open.remove(pos);
            store.open_right_cards().set(open.clone());
            if open.is_empty() {
                store.inspector_visible().set(false);
                if !store.active_tab().get_untracked().is_full_page() {
                    store.active_tab().set(WorkbenchTab::Conversation);
                }
                self.apply_inspector_width_for_tab(store, WorkbenchTab::Conversation);
            } else {
                if store.active_tab().get_untracked() == card
                    && let Some(last) = open.last().copied()
                {
                    store.active_tab().set(last);
                }
                self.apply_inspector_width_for_open_cards(store);
            }
        } else {
            open.push(card);
            store.open_right_cards().set(open);
            store.inspector_visible().set(true);
            store.active_tab().set(card);
            self.sync_tab_passive_data(store, card)?;
            self.apply_inspector_width_for_open_cards(store);
        }
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn close_right_card(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        card: WorkbenchTab,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let card = fallback_right_card_for_tab(card);
        let mut open = effective_open_right_cards_untracked(store);
        if let Some(pos) = open.iter().position(|existing| *existing == card) {
            open.remove(pos);
        }
        store.open_right_cards().set(open.clone());
        if open.is_empty() {
            store.inspector_visible().set(false);
            if !store.active_tab().get_untracked().is_full_page() {
                store.active_tab().set(WorkbenchTab::Conversation);
            }
            self.apply_inspector_width_for_tab(store, WorkbenchTab::Conversation);
        } else {
            if store.active_tab().get_untracked() == card
                && let Some(last) = open.last().copied()
            {
                store.active_tab().set(last);
            }
            self.apply_inspector_width_for_open_cards(store);
        }
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_overview_section(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        section: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        match section {
            "changes" => {
                let next = !store.overview_changes_expanded().get_untracked();
                store.overview_changes_expanded().set(next);
            }
            "live" => {
                let next = !store.overview_live_expanded().get_untracked();
                store.overview_live_expanded().set(next);
            }
            "outputs" => {
                let next = !store.overview_outputs_expanded().get_untracked();
                store.overview_outputs_expanded().set(next);
            }
            "context" => {
                let next = !store.overview_context_expanded().get_untracked();
                store.overview_context_expanded().set(next);
            }
            _ => {}
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn apply_inspector_width_for_open_cards(&self, store: Store<WorkbenchStore>) {
        if store.inspector_user_resized().get_untracked() {
            return;
        }
        let open = effective_open_right_cards_untracked(store);
        let has_detail = open.iter().any(|tab| tab.is_inspector_detail());
        let target_width = if has_detail {
            default_detail_width_for_viewport(self.viewport_width_px)
        } else {
            INSPECTOR_OVERVIEW_WIDTH_PX
        };
        if store.inspector_width_px().get_untracked() != target_width {
            store.inspector_width_px().set(target_width);
        }
    }

    fn apply_inspector_width_for_tab(&self, store: Store<WorkbenchStore>, tab: WorkbenchTab) {
        if store.inspector_user_resized().get_untracked() {
            return;
        }
        let target_width = if tab.is_inspector_detail() {
            default_detail_width_for_viewport(self.viewport_width_px)
        } else if tab == WorkbenchTab::Conversation {
            INSPECTOR_OVERVIEW_WIDTH_PX
        } else {
            return;
        };
        if store.inspector_width_px().get_untracked() != target_width {
            store.inspector_width_px().set(target_width);
        }
    }

    fn sync_tab_passive_data(
        &self,
        store: Store<WorkbenchStore>,
        tab: WorkbenchTab,
    ) -> Result<(), DesktopError> {
        match tab {
            WorkbenchTab::Diff => {
                let project_id = store.active_project_id().get_untracked();
                self.sync_git_passive(store, &project_id)?;
                Self::sync_overview_auto_expand(store, false);
            }
            WorkbenchTab::Files => {
                self.refresh_workspace_files_in_store(store)?;
            }
            WorkbenchTab::Subagents => {
                let task_id = store.active_task_id().get_untracked();
                self.sync_subagents_and_domain(store, &task_id)?;
            }
            WorkbenchTab::Browser => {
                self.sync_browser(store);
            }
            WorkbenchTab::Plugins => {
                self.sync_runtime_introspection(store)?;
            }
            WorkbenchTab::Settings => {
                self.sync_providers(store)?;
                self.sync_remote(store)?;
            }
            WorkbenchTab::Conversation | WorkbenchTab::Terminal => {}
        }
        Ok(())
    }

    pub fn toggle_sidebar(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let next = !session.store.sidebar_visible().get_untracked();
        session.store.sidebar_visible().set(next);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn set_theme(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        appearance: ThemeAppearance,
    ) -> Result<(), DesktopError> {
        self.appearance = appearance;
        let theme_str = appearance_name(appearance);
        let _ = std::fs::write(
            self.harness.paths().home().join("appearance.theme"),
            theme_str,
        );
        cx.set_theme_tokens(builtin_theme_arc(appearance))?;
        if let Some(session) = self.windows.get(&window_id) {
            if session.store.theme_name().get_untracked() != theme_str {
                session.store.theme_name().set(theme_str.to_owned());
            }
            session
                .store
                .status_text()
                .set(format!("Switched to {theme_str} theme"));
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_inspector(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let next = !session.store.inspector_visible().get_untracked();
        session.store.inspector_visible().set(next);
        if next {
            if session.store.open_right_cards().get_untracked().is_empty() {
                let fallback =
                    fallback_right_card_for_tab(session.store.active_tab().get_untracked());
                session.store.open_right_cards().set(vec![fallback]);
            }
            self.apply_inspector_width_for_open_cards(session.store);
        }
        session.store.status_text().set(if next {
            String::from("Inspector shown")
        } else {
            String::from("Inspector hidden")
        });
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn resize_inspector(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        px: f32,
    ) -> Result<(), DesktopError> {
        if !px.is_finite() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "inspector width must be a finite number",
            ))));
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let clamped = px
            .clamp(INSPECTOR_MIN_WIDTH_PX, INSPECTOR_MAX_WIDTH_PX)
            .round() as u32;
        if store_mark_resized(session.store, clamped) {
            session.store.inspector_width_px().set(clamped);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn refresh_diff(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = store.active_project_id().get_untracked();
        if project_id.is_empty() {
            Self::clear_git_state(
                store,
                String::from("Select a project with a workspace to inspect diff"),
            );
            store
                .status_text()
                .set(String::from("No project selected for diff refresh"));
            cx.flush_reactive()?;
            return Ok(());
        }

        let parsed_project = ProjectId::new(&project_id).map_err(HarnessError::from)?;
        match (
            self.harness.workspace_git_status(&parsed_project),
            self.harness.workspace_git_diff(&parsed_project),
        ) {
            (Ok(snapshot), Ok(diff)) => {
                let summary = git_status_summary_text(&snapshot);
                let branch = snapshot.branch.clone().unwrap_or_default();
                let entries = git_status_entries_from_snapshot(&snapshot);
                let files = diff_file_rows_from_result(&diff);
                Self::apply_git_state(
                    store,
                    snapshot.is_git_repo,
                    branch,
                    summary.clone(),
                    diff.truncated,
                    entries,
                    files,
                );
                Self::sync_overview_auto_expand(store, false);
                store.status_text().set(summary);
                cx.flush_reactive()?;
                Ok(())
            }
            (Err(err), _) | (_, Err(err)) => {
                Self::clear_git_state(store, err.to_string());
                let desktop_err = DesktopError::Harness(err);
                store.status_text().set(desktop_err.to_string());
                cx.flush_reactive()?;
                Err(desktop_err)
            }
        }
    }

    pub fn save_provider_profile(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let id = store.draft_provider_id().get_untracked();
        let trimmed_id = id.trim().to_owned();
        let protocol_family = store.draft_protocol_family().get_untracked();
        let endpoint = store.draft_endpoint().get_untracked();
        let model = store.draft_model().get_untracked();
        let mut credential_key = store
            .draft_credential_key()
            .get_untracked()
            .trim()
            .to_owned();
        let api_key = store.draft_api_key().get_untracked();
        let trimmed_api_key = api_key.trim();
        let editing_id = store.editing_provider_id().get_untracked();
        if credential_key.is_empty()
            && !editing_id.trim().is_empty()
            && let Ok(existing) = self.harness.list_provider_profiles()
            && let Some(found) = existing.into_iter().find(|p| p.id == editing_id.trim())
        {
            credential_key = found.credential_key;
        }
        if credential_key.is_empty() && !trimmed_api_key.is_empty() {
            credential_key = default_credential_key_for_provider(&trimmed_id);
        }
        let is_default = store.draft_provider_is_default().get_untracked();

        let profile = LiliaProviderProfile {
            id: trimmed_id.clone(),
            label: trimmed_id.clone(),
            protocol_family,
            endpoint,
            model,
            credential_key,
            is_default,
        };
        let _saved = self.harness.save_provider_profile_with_secret(
            profile,
            (!trimmed_api_key.is_empty()).then_some(trimmed_api_key),
        )?;

        store.draft_api_key().set(String::new());
        store.editing_provider_id().set(String::new());
        store.draft_provider_id().set(String::new());
        store.draft_protocol_family().set(String::new());
        store.draft_endpoint().set(String::new());
        store.draft_model().set(String::new());
        store.draft_credential_key().set(String::new());
        store.provider_test_status().set(String::new());
        self.sync_providers(store)?;

        store
            .status_text()
            .set(format!("Saved provider profile `{trimmed_id}`"));
        Self::show_toast(store, "success", format!("已保存模型服务 `{trimmed_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_provider_profile(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let profiles = self.harness.list_provider_profiles()?;
        let Some(profile) = profiles.into_iter().find(|p| p.id == provider_id) else {
            return Ok(());
        };
        store.editing_provider_id().set(profile.id.clone());
        store.draft_provider_id().set(profile.id);
        store.draft_protocol_family().set(profile.protocol_family);
        store.draft_endpoint().set(profile.endpoint);
        store.draft_model().set(profile.model);
        store.draft_credential_key().set(profile.credential_key);
        store.draft_api_key().set(String::new());
        store.draft_provider_is_default().set(profile.is_default);
        store.provider_test_status().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn reset_provider_form(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.editing_provider_id().set(String::new());
        store.draft_provider_id().set(String::new());
        store.draft_protocol_family().set(String::new());
        store.draft_endpoint().set(String::new());
        store.draft_model().set(String::new());
        store.draft_credential_key().set(String::new());
        store.draft_api_key().set(String::new());
        store.provider_test_status().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_provider_profile(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let _ = self.harness.delete_provider_profile(provider_id)?;
        if store.editing_provider_id().get_untracked() == provider_id {
            store.editing_provider_id().set(String::new());
            store.draft_api_key().set(String::new());
        }
        self.sync_providers(store)?;
        store
            .status_text()
            .set(format!("Deleted provider `{provider_id}`"));
        Self::show_toast(store, "info", format!("已删除模型服务 `{provider_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn set_default_provider(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let _ = self.harness.set_default_provider_profile(provider_id)?;
        self.sync_providers(store)?;
        store.status_text().set(format!(
            "Switched default model provider to `{provider_id}`"
        ));
        Self::show_toast(
            store,
            "success",
            format!("已切换默认模型服务 `{provider_id}`"),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn import_env_provider(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        env_var: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let _ = self.harness.import_env_provider(env_var)?;
        self.sync_providers(store)?;
        store.status_text().set(format!(
            "Imported API credential from {env_var} to Keychain"
        ));
        Self::show_toast(store, "success", format!("已从 {env_var} 导入凭据到钥匙串"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn refresh_runtime(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let introspection = self.harness.inspect_runtime()?;
        Self::apply_runtime_introspection(store, &introspection);
        store.status_text().set(format!(
            "Runtime refreshed · Mode: {} · {} scope(s) · {} tool(s) · {} plugin(s)",
            introspection.active_mode,
            introspection.scopes.len(),
            introspection.registered_tools.len(),
            introspection.user_plugins.len()
        ));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn scaffold_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let plugin_id = store.draft_plugin_id().get_untracked();
        let name = store.draft_plugin_name().get_untracked();
        let description = store.draft_plugin_description().get_untracked();

        let request = ScaffoldPluginRequest::new(plugin_id.trim(), name.trim(), description.trim());
        let result = self.harness.scaffold_user_plugin(request)?;

        store.draft_plugin_id().set(String::new());
        store.draft_plugin_name().set(String::new());
        store.draft_plugin_description().set(String::new());

        self.sync_runtime_introspection(store)?;
        store.status_text().set(format!(
            "Scaffolded plugin `{}` ({} files)",
            result.plugin_id,
            result.files_created.len()
        ));
        Self::show_toast(
            store,
            "success",
            format!("已创建扩展 `{}`", result.plugin_id),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn validate_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        plugin_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let report = self.harness.validate_user_plugin(plugin_id)?;
        self.sync_runtime_introspection(store)?;

        let status = if report.valid {
            format!(
                "Validated plugin `{}` ({} checks passed)",
                report.plugin_id,
                report.checks.len()
            )
        } else {
            format!(
                "Plugin `{}` invalid: {}",
                report.plugin_id,
                report.errors.join("; ")
            )
        };
        store.status_text().set(status);
        Self::show_toast(
            store,
            if report.valid { "success" } else { "warning" },
            if report.valid {
                format!("扩展 `{}` 校验通过", report.plugin_id)
            } else {
                format!("扩展 `{}` 校验未通过", report.plugin_id)
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn reload_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        plugin_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let receipt = self.harness.reload_user_plugin(plugin_id)?;
        self.sync_runtime_introspection(store)?;

        store.status_text().set(format!(
            "Reloaded plugin `{}` (scope {}, gen {}, prev disposed: {})",
            receipt.plugin_id,
            receipt.scope_id,
            receipt.generation,
            receipt.previous_scope_disposed
        ));
        Self::show_toast(
            store,
            "success",
            format!("已重载扩展 `{}`", receipt.plugin_id),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn browser_take_over(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness.browser_human_takeover(scope)?;
        self.sync_browser(store);
        store.status_text().set(format!(
            "Human control active for browser tab `{}`",
            scope.tab_id
        ));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn browser_resume_agent(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness.browser_human_resume(scope)?;
        self.sync_browser(store);
        store.status_text().set(format!(
            "Agent control resumed for browser tab `{}`",
            scope.tab_id
        ));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn browser_close_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness.browser_close_scope(scope)?;
        self.sync_browser(store);
        store
            .status_text()
            .set(format!("Closed browser tab `{}`", scope.tab_id));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn browser_reject_host_request(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        request_id: u64,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness
            .browser_decide_host_request(request_id, BrowserHostDecision::Reject)?;
        self.sync_browser(store);
        store
            .status_text()
            .set(format!("Rejected browser host request #{request_id}"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_toggle_host(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current = self.harness.remote_status()?;
        let next_enabled = !current.host_enabled;
        if next_enabled && self.remote_bridge.is_none() {
            self.remote_bridge = Some(self.harness.start_local_remote_bridge()?);
        }
        let status = self.harness.remote_set_host_enabled(next_enabled)?;
        if !next_enabled {
            self.remote_bridge.take();
        }
        Self::apply_remote_status(store, &status);
        store.status_text().set(if next_enabled {
            String::from("Remote Control host enabled")
        } else {
            String::from("Remote Control host disabled")
        });
        Self::show_toast(
            store,
            "info",
            if next_enabled {
                "已启用远程控制"
            } else {
                "已停用远程控制"
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_start_pairing(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current = self.harness.remote_status()?;
        if current.host_enabled && self.remote_bridge.is_none() {
            self.remote_bridge = Some(self.harness.start_local_remote_bridge()?);
        }
        let bridge_url = self
            .remote_bridge
            .as_ref()
            .map(RemoteBridgeServer::bridge_url)
            .unwrap_or_else(|| String::from("http://127.0.0.1:41478"));
        self.harness.remote_start_pairing(&bridge_url)?;
        self.sync_remote(store)?;
        store
            .status_text()
            .set(String::from("Remote pairing started"));
        Self::show_toast(store, "info", "已开启远程配对");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_cancel_pairing(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let status = self.harness.remote_cancel_pairing()?;
        Self::apply_remote_status(store, &status);
        store
            .status_text()
            .set(String::from("Remote pairing cancelled"));
        Self::show_toast(store, "info", "已取消远程配对");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_revoke_device(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        device_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let status = self.harness.remote_revoke_device(device_id)?;
        Self::apply_remote_status(store, &status);
        store
            .status_text()
            .set(format!("Revoked remote device `{device_id}`"));
        Self::show_toast(store, "info", format!("已撤销设备 `{device_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn start_rename_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_name = store
            .projects()
            .get_untracked()
            .into_iter()
            .find(|p| p.id == project_id)
            .map(|p| p.name)
            .unwrap_or_default();
        store.renaming_task_id().set(String::new());
        store.renaming_project_id().set(project_id.to_owned());
        store.rename_draft().set(current_name);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn start_rename_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_title = store
            .tasks()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == task_id)
            .map(|t| t.title)
            .unwrap_or_default();
        store.renaming_project_id().set(String::new());
        store.renaming_task_id().set(task_id.to_owned());
        store.rename_draft().set(current_title);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_rename(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.renaming_project_id().set(String::new());
        store.renaming_task_id().set(String::new());
        store.rename_draft().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn commit_rename(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = store.renaming_project_id().get_untracked();
        let task_id = store.renaming_task_id().get_untracked();
        let draft = store.rename_draft().get_untracked();
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            return self.cancel_rename(window_id, cx);
        }

        if !project_id.is_empty() {
            let pid = ProjectId::new(&project_id).map_err(HarnessError::from)?;
            let _ = self.harness.rename_project(&pid, trimmed)?;
        } else if !task_id.is_empty() {
            let tid = TaskId::new(&task_id).map_err(HarnessError::from)?;
            let _ = self.harness.rename_task(&tid, trimmed)?;
        }
        store.renaming_project_id().set(String::new());
        store.renaming_task_id().set(String::new());
        store.rename_draft().set(String::new());

        let active_project = store.active_project_id().get_untracked();
        let active_task = store.active_task_id().get_untracked();
        self.sync_store_from_harness(
            store,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            (!active_task.is_empty()).then_some(active_task.as_str()),
            None,
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let pid = ProjectId::new(project_id).map_err(HarnessError::from)?;
        self.harness.delete_project(&pid)?;

        let active_project = store.active_project_id().get_untracked();
        let active_task = store.active_task_id().get_untracked();
        let preferred_project = (active_project != project_id && !active_project.is_empty())
            .then_some(active_project.as_str());
        self.sync_store_from_harness(
            store,
            preferred_project,
            (!active_task.is_empty()).then_some(active_task.as_str()),
            Some(format!("已删除项目 `{project_id}`")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        Self::show_toast(store, "info", "已删除项目");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let tid = TaskId::new(task_id).map_err(HarnessError::from)?;
        self.harness.delete_task(&tid)?;

        if store.generating_task_id().get_untracked() == task_id {
            store.is_generating().set(false);
            store.generating_task_id().set(String::new());
            store.streaming_reply_text().set(String::new());
            store.streaming_reasoning_text().set(String::new());
            store.streaming_status_label().set(String::new());
        }
        let active_project = store.active_project_id().get_untracked();
        let active_task = store.active_task_id().get_untracked();
        let preferred_task =
            (active_task != task_id && !active_task.is_empty()).then_some(active_task.as_str());
        self.sync_store_from_harness(
            store,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            preferred_task,
            Some(format!("已删除会话 `{task_id}`")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        Self::show_toast(store, "info", "已删除会话");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn select_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let tasks = self.harness.list_tasks()?;
        let current_task = store.active_task_id().get_untracked();
        let keep_current = tasks.iter().any(|task| {
            task.id.as_str() == current_task
                && task
                    .project_id
                    .as_ref()
                    .is_some_and(|pid| pid.as_str() == project_id)
        });
        let next_task = if keep_current {
            Some(current_task)
        } else {
            tasks
                .iter()
                .find(|task| {
                    task.project_id
                        .as_ref()
                        .is_some_and(|pid| pid.as_str() == project_id)
                })
                .map(|task| task.id.as_str().to_owned())
        };
        self.sync_store_from_harness(
            store,
            Some(project_id),
            next_task.as_deref(),
            Some(format!("Selected project {project_id}")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn select_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let tasks = self.harness.list_tasks()?;
        let project_id = tasks
            .iter()
            .find(|task| task.id.as_str() == task_id)
            .and_then(|task| task.project_id.as_ref())
            .map(|id| id.as_str().to_owned());
        self.sync_store_from_harness(
            store,
            project_id.as_deref(),
            Some(task_id),
            Some(format!("Selected {task_id}")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_project_folder(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "项目目录路径不能为空",
            ))));
        }
        let dir_path = Path::new(trimmed);
        if !dir_path.is_dir() {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "项目目录不存在或不可访问: {trimmed}"
            ))));
        }

        let canonical_target = std::fs::canonicalize(dir_path).ok();
        let existing = self.harness.list_projects()?.into_iter().find(|project| {
            let Some(existing_path) = project.workspace_path.as_deref() else {
                return false;
            };
            if existing_path == trimmed {
                return true;
            }
            match (&canonical_target, std::fs::canonicalize(existing_path).ok()) {
                (Some(a), Some(b)) => a == &b,
                _ => false,
            }
        });

        let project = if let Some(found) = existing {
            found
        } else {
            let folder_name = dir_path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or("Workspace");
            self.harness.create_project(folder_name, Some(trimmed))?
        };

        let tasks = self.harness.list_tasks()?;
        let next_task = tasks
            .iter()
            .find(|task| {
                task.project_id
                    .as_ref()
                    .is_some_and(|pid| pid.as_str() == project.id.as_str())
            })
            .map(|task| task.id.as_str().to_owned());

        if store.active_tab().get_untracked().is_full_page() {
            store.active_tab().set(WorkbenchTab::Conversation);
        }
        self.sync_store_from_harness(
            store,
            Some(project.id.as_str()),
            next_task.as_deref(),
            Some(format!("已打开项目 {}", project.name)),
        )?;
        self.refresh_workspace_files_in_store(store)?;
        self.sync_breadcrumb(window_id, cx)?;
        Self::show_toast(store, "success", format!("已打开项目 {}", project.name));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn new_task_in_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let (resolved_project_id, task_id, title) = self.create_bound_task(project_id)?;
        if store.active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.active_tab().set(WorkbenchTab::Conversation);
        }
        if !store.activity_focus_id().get_untracked().is_empty() {
            store.activity_focus_id().set(String::new());
        }
        self.apply_inspector_width_for_tab(store, WorkbenchTab::Conversation);
        self.sync_store_from_harness(
            store,
            Some(&resolved_project_id),
            Some(&task_id),
            Some(format!("已新建会话 {title}")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_project_collapse(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mut collapsed = store.collapsed_project_ids().get_untracked();
        if collapsed.iter().any(|id| id == project_id) {
            collapsed.retain(|id| id != project_id);
        } else {
            collapsed.push(project_id.to_owned());
        }
        store.collapsed_project_ids().set(collapsed);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn select_settings_section(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        section: SettingsSection,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.active_tab().get_untracked() != WorkbenchTab::Settings {
            store.active_tab().set(WorkbenchTab::Settings);
        }
        if store.active_settings_section().get_untracked() != section {
            store.active_settings_section().set(section);
        }
        if !store.activity_focus_id().get_untracked().is_empty() {
            store.activity_focus_id().set(String::new());
        }
        self.sync_providers(store)?;
        self.sync_remote(store)?;
        if section == SettingsSection::Telemetry {
            self.sync_runtime_introspection(store)?;
        }
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn apply_provider_preset(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        preset: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let (id, protocol, endpoint, model) = match preset {
            "openai" => (
                "openai-main",
                "openai.chat-completions",
                "https://api.openai.com/v1",
                "gpt-4o-mini",
            ),
            "anthropic" => (
                "anthropic-main",
                "anthropic.messages",
                "https://api.anthropic.com/v1",
                "claude-sonnet-4-20250514",
            ),
            "deepseek" => (
                "deepseek-main",
                "openai.chat-completions",
                "https://api.deepseek.com/v1",
                "deepseek-chat",
            ),
            "ollama" => (
                "ollama-local",
                "openai.chat-completions",
                "http://127.0.0.1:11434/v1",
                "qwen2.5-coder:7b",
            ),
            _ => ("custom-provider", "openai.chat-completions", "", ""),
        };
        store.editing_provider_id().set(String::new());
        store.draft_provider_id().set(id.to_owned());
        store.draft_protocol_family().set(protocol.to_owned());
        store.draft_endpoint().set(endpoint.to_owned());
        store.draft_model().set(model.to_owned());
        store.draft_credential_key().set(String::new());
        store.draft_api_key().set(String::new());
        store.provider_test_status().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn refresh_workspace_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.refresh_workspace_files_in_store(store)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn select_workspace_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        const MAX_FILE_PREVIEW_BYTES: usize = 64 * 1024;

        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = rel_path.trim();
        if trimmed.is_empty() {
            store.selected_file_path().set(String::new());
            store.selected_file_content().set(String::new());
            store.selected_file_truncated().set(false);
            cx.flush_reactive()?;
            return Ok(());
        }

        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let Some(target) = resolve_bounded_workspace_path(&root, trimmed) else {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "不允许访问工作区外路径: {trimmed}"
            ))));
        };

        if target.is_dir() {
            store.selected_file_path().set(trimmed.to_owned());
            store.selected_file_content().set(String::new());
            store.selected_file_truncated().set(false);
            cx.flush_reactive()?;
            return Ok(());
        }

        let file = std::fs::File::open(&target).map_err(|err| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "无法读取文件 {trimmed}: {err}"
            )))
        })?;
        let mut buf = Vec::with_capacity(MAX_FILE_PREVIEW_BYTES.min(8192));
        file.take((MAX_FILE_PREVIEW_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|err| {
                DesktopError::Harness(HarnessError::Agent(format!(
                    "读取文件失败 {trimmed}: {err}"
                )))
            })?;
        let truncated = buf.len() > MAX_FILE_PREVIEW_BYTES;
        if truncated {
            buf.truncate(MAX_FILE_PREVIEW_BYTES);
        }
        let content = if buf.contains(&0) {
            String::from("[二进制文件，不支持文本预览]")
        } else {
            String::from_utf8_lossy(&buf).into_owned()
        };

        store.selected_file_path().set(trimmed.to_owned());
        store.selected_file_content().set(content);
        store.selected_file_truncated().set(truncated);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_diff_layout(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let next = !session.store.diff_split_layout().get_untracked();
        session.store.diff_split_layout().set(next);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn dismiss_toast(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if session.store.toast_visible().get_untracked() {
            session.store.toast_visible().set(false);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn show_toast(store: Store<WorkbenchStore>, tone: &str, message: impl Into<String>) {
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
    }

    pub fn submit_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let prompt = session.store.draft_prompt().get_untracked();
        self.submit_prompt_text(window_id, cx, &prompt, true)
    }

    fn submit_prompt_text(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        prompt: &str,
        clear_draft: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if prompt.trim().is_empty() {
            store
                .status_text()
                .set(String::from("Enter a prompt before sending"));
            cx.flush_reactive()?;
            return Ok(());
        }

        if !self.harness.has_registered_provider() {
            store.provider_ready().set(false);
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "No model provider configured (provider_unavailable)",
            ))));
        }

        let current_project = store.active_project_id().get_untracked();
        let current_task = store.active_task_id().get_untracked();
        let (project_id, task_id) = if current_task.is_empty() {
            let (pid, tid, _) = self.create_bound_task(&current_project)?;
            (pid, tid)
        } else {
            (current_project, current_task)
        };

        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let result = self.harness.run_task_prompt(&parsed_task, prompt.trim())?;
        if clear_draft {
            store.draft_prompt().set(String::new());
        }
        let status = format!("Turn completed ({:?})", result.status);
        self.sync_store_from_harness(
            store,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&task_id),
            Some(status),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn timeline_toggle_expand(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if !self.expanded_timeline_ids.remove(row_id) {
            self.expanded_timeline_ids.insert(row_id.to_owned());
        }
        let store = session.store;
        let active_task_id = store.active_task_id().get_untracked();
        let mut reprojected = false;
        if !active_task_id.is_empty()
            && let Ok(task_id) = TaskId::new(&active_task_id)
            && let (Ok(messages), Ok(trajectory)) = (
                self.harness.task_messages(&task_id),
                self.harness.task_trajectory(&task_id),
            )
        {
            let next = timeline_entries_from_harness(
                &messages,
                Some(&trajectory),
                &self.expanded_timeline_ids,
            );
            if !next.is_empty() || store.timeline_entries().get_untracked().is_empty() {
                if store.timeline_entries().get_untracked() != next {
                    store.timeline_entries().set(next);
                }
                reprojected = true;
            }
        }
        if !reprojected {
            let mut entries = store.timeline_entries().get_untracked();
            for entry in &mut entries {
                if entry.id == row_id && entry.can_expand {
                    entry.expanded = self.expanded_timeline_ids.contains(row_id);
                }
            }
            store.timeline_entries().set(entries);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn timeline_quote(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Some(entry) = store
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };
        let body = entry.quote_text();
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let quoted = trimmed
            .lines()
            .map(|line| format!("> {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let existing = store.draft_prompt().get_untracked();
        let next = if existing.trim().is_empty() {
            format!("{quoted}\n\n")
        } else if existing.ends_with('\n') {
            format!("{existing}\n{quoted}\n\n")
        } else {
            format!("{existing}\n\n{quoted}\n\n")
        };
        store.draft_prompt().set(next);
        store.status_text().set(String::from("已引用到输入框"));
        Self::show_toast(store, "info", "已引用到输入框");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn timeline_copy(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Some(entry) = store
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };
        let text = entry.copy_text();
        if !text.trim().is_empty() {
            let _ = lilia_platform::clipboard::write_text(text);
        }
        store.status_text().set(String::from("已复制到剪贴板"));
        Self::show_toast(store, "info", "已复制到剪贴板");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn timeline_inspect(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Some(entry) = store
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };

        let target_tab = entry
            .inspect_target_tab()
            .unwrap_or(WorkbenchTab::Conversation);
        let haystack = format!("{} {} {}", entry.title, entry.detail, entry.markdown);
        let focus_id = match entry.role() {
            TimelineRole::Step(StepKind::Edit | StepKind::FileChange) => store
                .diff_files()
                .get_untracked()
                .into_iter()
                .map(|file| file.path)
                .chain(
                    store
                        .git_entries()
                        .get_untracked()
                        .into_iter()
                        .map(|entry| entry.path),
                )
                .find(|path| !path.is_empty() && haystack.contains(path.as_str())),
            TimelineRole::Step(StepKind::Run) => {
                let records = store.terminal_records().get_untracked();
                records
                    .iter()
                    .find(|record| {
                        !record.call_summary.is_empty()
                            && (haystack.contains(record.call_summary.as_str())
                                || record.call_summary.contains(entry.detail.trim()))
                    })
                    .or_else(|| records.last())
                    .map(|record| record.id.clone())
            }
            TimelineRole::Step(StepKind::Agent) => {
                let subagents = store.subagents().get_untracked();
                subagents
                    .iter()
                    .find(|node| {
                        !node.subagent_id.is_empty() && haystack.contains(node.subagent_id.as_str())
                    })
                    .or_else(|| subagents.last())
                    .map(|node| node.subagent_id.clone())
            }
            TimelineRole::Step(StepKind::Web) => {
                let tabs = store.browser_tabs().get_untracked();
                tabs.iter()
                    .find(|tab| {
                        (!tab.safe_url.is_empty() && haystack.contains(tab.safe_url.as_str()))
                            || (!tab.title.is_empty() && haystack.contains(tab.title.as_str()))
                    })
                    .or_else(|| tabs.first())
                    .map(|tab| tab.tab_id.clone())
            }
            _ => None,
        };

        self.open_activity_detail(window_id, cx, target_tab, focus_id)
    }

    pub fn timeline_retry(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let Some(entry) = session
            .store
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id && item.can_retry)
        else {
            return Ok(());
        };
        let prompt = entry.copy_text();
        self.submit_prompt_text(window_id, cx, &prompt, false)
    }

    pub fn timeline_regenerate(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        _row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.active_project_id().get_untracked();
        let current_task = store.active_task_id().get_untracked();
        if current_task.is_empty() {
            return Ok(());
        }
        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let result = self.harness.regenerate_last_reply(&parsed_task)?;
        self.sync_store_from_harness(
            store,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_task),
            Some(format!("Turn regenerated ({:?})", result.status)),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn timeline_start_edit(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Some(entry) = store
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };
        let Some(turn_idx) = entry.user_turn_index else {
            return Ok(());
        };
        store.editing_user_turn_index().set(Some(turn_idx));
        store.draft_prompt().set(entry.markdown);
        store.status_text().set(String::from("正在编辑历史消息"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_edit_user_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.editing_user_turn_index().set(None);
        store.draft_prompt().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn stop_generation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !store.is_generating().get_untracked() {
            return Ok(());
        }
        let task_id = store.generating_task_id().get_untracked();
        if !task_id.is_empty()
            && let Ok(parsed) = TaskId::new(&task_id)
        {
            let _ = self.harness.interrupt_task(&parsed);
        }
        store
            .streaming_status_label()
            .set(String::from("正在停止..."));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn resolve_approval(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        resolution: ApprovalResolution,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.active_project_id().get_untracked();
        let current_task = store.active_task_id().get_untracked();
        if current_task.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "No active task selected for approval",
            ))));
        }

        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let kind = if resolution.approved {
            PermissionDecisionKind::Approved
        } else {
            PermissionDecisionKind::Rejected
        };
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id.clone(),
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        let result =
            self.harness
                .submit_task_approval(&parsed_task, &resolution.turn_id, vec![decision])?;
        let verb = if resolution.approved {
            "Approved"
        } else {
            "Rejected"
        };
        self.sync_store_from_harness(
            store,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_task),
            Some(format!("{verb} action ({:?})", result.status)),
        )?;
        cx.flush_reactive()?;
        Ok(())
    }

    fn create_bound_task(
        &self,
        preferred_project_id: &str,
    ) -> Result<(String, String, String), DesktopError> {
        let project = self.ensure_target_project(preferred_project_id)?;
        let seq = self.next_task_seq.fetch_add(1, Ordering::Relaxed);
        let title = format!("Task #{seq}");
        let created_task = self.harness.create_task(Some(&project.id), &title)?;
        let _ = self.harness.ensure_task_session(&created_task.id)?;
        Ok((
            project.id.as_str().to_owned(),
            created_task.id.as_str().to_owned(),
            title,
        ))
    }

    fn ensure_target_project(&self, preferred_project_id: &str) -> Result<Project, DesktopError> {
        let projects = self.harness.list_projects()?;
        if !preferred_project_id.is_empty()
            && let Some(found) = projects
                .iter()
                .find(|project| project.id.as_str() == preferred_project_id)
        {
            return Ok(found.clone());
        }
        if let Some(first) = projects.into_iter().next() {
            return Ok(first);
        }
        let default_root = std::env::current_dir()
            .ok()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| self.harness.paths().home().display().to_string());
        Ok(self
            .harness
            .create_project("Default Workspace", Some(&default_root))?)
    }

    fn build_initial_store(&self) -> Result<WorkbenchStore, DesktopError> {
        let projects = self.harness.list_projects()?;
        let tasks = self.harness.list_tasks()?;
        let ResolvedSelection {
            project_id: active_project_id,
            task_id: active_task_id,
            messages,
            trajectory_view,
            subagents,
        } = self.resolve_selection(&projects, &tasks, None, None)?;
        let mut initial = WorkbenchStore::from_persisted(
            self.harness.active_mode(),
            &projects,
            &tasks,
            active_project_id.clone(),
            active_task_id,
            &messages,
            trajectory_view.as_ref(),
            self.harness.has_registered_provider(),
        );
        initial.theme_name = appearance_name(self.appearance).to_owned();

        let domain = self.harness.domain_summary()?;
        initial.domain_memory_count = domain.memory_count;
        initial.domain_milestone_count = domain.milestone_count;
        initial.domain_workflow_count = domain.workflow_count;
        initial.domain_asset_count = domain.asset_count;
        initial.domain_items = domain_item_rows_from_summary(&domain);
        initial.subagents = subagent_rows_from_nodes(&subagents);

        let providers = self.harness.list_provider_profiles()?;
        initial.providers = provider_rows_from_profiles(&providers);
        initial.detected_env_providers =
            detected_env_rows_from_harness(&self.harness.detect_env_providers());

        let introspection = self.harness.inspect_runtime()?;
        initial.runtime_active_mode = introspection.active_mode.clone();
        initial.runtime_scopes = runtime_scope_rows_from_introspection(&introspection);
        initial.runtime_tools = runtime_tool_rows_from_introspection(&introspection);
        initial.runtime_context_providers =
            context_provider_rows_from_introspection(&introspection);
        initial.user_plugins = user_plugin_rows_from_summaries(&introspection.user_plugins);

        let browser_available = self.harness.browser_available();
        let browser_backend_name = self.harness.browser_backend_name();
        initial.browser_available = browser_available;
        initial.browser_backend_label =
            format_browser_backend_label(browser_available, browser_backend_name);
        initial.browser_tabs = browser_tab_rows_from_states(&self.harness.browser_states());
        initial.browser_host_requests =
            browser_host_request_rows_from_requests(&self.harness.browser_pending_host_requests());

        let remote_status = self.harness.remote_status()?;
        initial.remote_host_enabled = remote_status.host_enabled;
        initial.remote_state_label = remote_status.state.clone();
        initial.remote_pc_name = remote_status.pc_name.clone();
        initial.remote_pairing_uri = remote_status
            .active_pairing
            .as_ref()
            .map(|pairing| pairing.pairing_uri.clone())
            .unwrap_or_default();
        initial.remote_devices = remote_device_rows_from_status(&remote_status);

        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        self.harness.set_active_workspace_root(active_workspace);

        if let Some(project) = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            && has_bound_workspace(project)
        {
            if let Some(root) = project_workspace_root(project).filter(|dir| dir.is_dir()) {
                initial.workspace_files = collect_workspace_files(&root);
            }
            if let (Ok(snapshot), Ok(diff)) = (
                self.harness.workspace_git_status(&project.id),
                self.harness.workspace_git_diff(&project.id),
            ) {
                initial.git_is_repo = snapshot.is_git_repo;
                initial.git_branch = snapshot.branch.clone().unwrap_or_default();
                initial.git_status_summary = git_status_summary_text(&snapshot);
                initial.git_diff_truncated = diff.truncated;
                initial.git_entries = git_status_entries_from_snapshot(&snapshot);
                initial.diff_files = diff_file_rows_from_result(&diff);
            }
        }

        initial.overview_changes_expanded =
            !initial.git_entries.is_empty() || !initial.diff_files.is_empty();
        initial.overview_live_expanded = !initial.terminal_records.is_empty()
            || !initial.subagents.is_empty()
            || !initial.browser_tabs.is_empty()
            || !initial.browser_host_requests.is_empty();
        initial.overview_outputs_expanded = !initial.domain_items.is_empty();
        initial.overview_context_expanded = true;
        if !initial.browser_host_requests.is_empty() {
            initial.inspector_visible = true;
        }

        Ok(initial)
    }

    fn sync_store_from_harness(
        &self,
        store: Store<WorkbenchStore>,
        preferred_project_id: Option<&str>,
        preferred_task_id: Option<&str>,
        status_override: Option<String>,
    ) -> Result<(), DesktopError> {
        let projects = self.harness.list_projects()?;
        let tasks = self.harness.list_tasks()?;
        let ResolvedSelection {
            project_id: active_project_id,
            task_id: active_task_id,
            messages,
            trajectory_view,
            subagents,
        } = self.resolve_selection(&projects, &tasks, preferred_project_id, preferred_task_id)?;

        let mode = self.harness.active_mode();
        let mode_str = mode.as_str().to_owned();
        if store.active_mode().get_untracked() != mode_str {
            store.active_mode().set(mode_str);
        }
        let project_switched = store.active_project_id().get_untracked() != active_project_id;
        if project_switched {
            store.active_project_id().set(active_project_id.clone());
            if !store.selected_file_path().get_untracked().is_empty() {
                store.selected_file_path().set(String::new());
            }
            if !store.selected_file_content().get_untracked().is_empty() {
                store.selected_file_content().set(String::new());
            }
            if store.selected_file_truncated().get_untracked() {
                store.selected_file_truncated().set(false);
            }
        }
        let task_switched = store.active_task_id().get_untracked() != active_task_id;
        if task_switched {
            store.active_task_id().set(active_task_id);
            if !store.activity_focus_id().get_untracked().is_empty() {
                store.activity_focus_id().set(String::new());
            }
        }

        let provider_ready = self.harness.has_registered_provider();
        if store.provider_ready().get_untracked() != provider_ready {
            store.provider_ready().set(provider_ready);
        }

        let pending_count = trajectory_view
            .as_ref()
            .map(LiliaTrajectoryView::pending_approval_count)
            .unwrap_or(0);
        if store.pending_approval_count().get_untracked() != pending_count {
            store.pending_approval_count().set(pending_count);
        }
        let total_events = trajectory_view
            .as_ref()
            .map(|view| view.total_events)
            .unwrap_or(0);
        if store.timeline_event_count().get_untracked() != total_events {
            store.timeline_event_count().set(total_events);
        }

        let telemetry = TelemetrySnapshot::from_view(trajectory_view.as_ref());
        if store.total_tokens().get_untracked() != telemetry.total_tokens {
            store.total_tokens().set(telemetry.total_tokens);
        }
        if store.cache_read_tokens().get_untracked() != telemetry.cache_read_tokens {
            store.cache_read_tokens().set(telemetry.cache_read_tokens);
        }
        if store.cache_creation_tokens().get_untracked() != telemetry.cache_creation_tokens {
            store
                .cache_creation_tokens()
                .set(telemetry.cache_creation_tokens);
        }
        if store.cache_hit_label().get_untracked() != telemetry.cache_hit_label {
            store.cache_hit_label().set(telemetry.cache_hit_label);
        }

        let project_rows: Vec<ProjectRow> = projects.iter().map(ProjectRow::from_project).collect();
        if store.projects().get_untracked() != project_rows {
            store.projects().set(project_rows);
        }

        let task_rows: Vec<TaskRow> = tasks.iter().map(TaskRow::from_task).collect();
        if store.tasks().get_untracked() != task_rows {
            store.tasks().set(task_rows);
        }

        let message_rows: Vec<MessageRow> = message_rows_from_agent(&messages);
        if store.messages().get_untracked() != message_rows {
            store.messages().set(message_rows);
        }

        let timeline_entries = timeline_entries_from_harness(
            &messages,
            trajectory_view.as_ref(),
            &self.expanded_timeline_ids,
        );
        if store.timeline_entries().get_untracked() != timeline_entries {
            store.timeline_entries().set(timeline_entries);
        }

        let approval_rows: Vec<ApprovalRow> = trajectory_view
            .as_ref()
            .map(approval_rows_from_view)
            .unwrap_or_default();
        if store.approvals().get_untracked() != approval_rows {
            store.approvals().set(approval_rows);
        }

        let trajectory_rows: Vec<TrajectoryRow> = trajectory_view
            .as_ref()
            .map(trajectory_rows_from_view)
            .unwrap_or_default();
        if store.trajectory().get_untracked() != trajectory_rows {
            store.trajectory().set(trajectory_rows);
        }

        let terminal_rows: Vec<TerminalRecordRow> =
            terminal_rows_from_task(&messages, trajectory_view.as_ref());
        if store.terminal_records().get_untracked() != terminal_rows {
            store.terminal_records().set(terminal_rows);
        }

        let subagent_rows: Vec<SubagentRow> = subagent_rows_from_nodes(&subagents);
        if store.subagents().get_untracked() != subagent_rows {
            store.subagents().set(subagent_rows);
        }

        let domain = self.harness.domain_summary()?;
        Self::apply_domain_summary(store, &domain);

        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        self.harness.set_active_workspace_root(active_workspace);

        self.sync_providers(store)?;
        self.sync_runtime_introspection(store)?;
        self.sync_browser(store);
        self.sync_remote(store)?;
        self.sync_git_with_projects(store, &projects, &active_project_id);
        if project_switched || store.active_tab().get_untracked() == WorkbenchTab::Files {
            self.sync_workspace_files_with_projects(store, &projects, &active_project_id);
        }
        Self::sync_overview_auto_expand(store, task_switched);

        let next_status = status_override.unwrap_or_else(|| {
            build_ready_status(mode, projects.len(), tasks.len(), provider_ready)
        });
        if store.status_text().get_untracked() != next_status {
            store.status_text().set(next_status);
        }

        Ok(())
    }

    fn sync_subagents_and_domain(
        &self,
        store: Store<WorkbenchStore>,
        active_task_id: &str,
    ) -> Result<(), DesktopError> {
        let subagents = if active_task_id.is_empty() {
            Vec::new()
        } else {
            let task_id = TaskId::new(active_task_id).map_err(HarnessError::from)?;
            self.harness.task_subagents(&task_id)?
        };
        let subagent_rows = subagent_rows_from_nodes(&subagents);
        if store.subagents().get_untracked() != subagent_rows {
            store.subagents().set(subagent_rows);
        }
        let domain = self.harness.domain_summary()?;
        Self::apply_domain_summary(store, &domain);
        Self::sync_overview_auto_expand(store, false);
        Ok(())
    }

    fn sync_providers(&self, store: Store<WorkbenchStore>) -> Result<(), DesktopError> {
        let providers = self.harness.list_provider_profiles()?;
        let rows = provider_rows_from_profiles(&providers);
        if store.providers().get_untracked() != rows {
            store.providers().set(rows);
        }
        let env_rows = detected_env_rows_from_harness(&self.harness.detect_env_providers());
        if store.detected_env_providers().get_untracked() != env_rows {
            store.detected_env_providers().set(env_rows);
        }
        let provider_ready = self.harness.has_registered_provider();
        if store.provider_ready().get_untracked() != provider_ready {
            store.provider_ready().set(provider_ready);
        }
        Ok(())
    }

    fn sync_browser(&self, store: Store<WorkbenchStore>) {
        let available = self.harness.browser_available();
        let backend_label =
            format_browser_backend_label(available, self.harness.browser_backend_name());
        if store.browser_available().get_untracked() != available {
            store.browser_available().set(available);
        }
        if store.browser_backend_label().get_untracked() != backend_label {
            store.browser_backend_label().set(backend_label);
        }
        let tabs: Vec<BrowserTabRow> = browser_tab_rows_from_states(&self.harness.browser_states());
        if store.browser_tabs().get_untracked() != tabs {
            store.browser_tabs().set(tabs);
        }
        let requests: Vec<BrowserHostRequestRow> =
            browser_host_request_rows_from_requests(&self.harness.browser_pending_host_requests());
        let has_host_requests = !requests.is_empty();
        if store.browser_host_requests().get_untracked() != requests {
            store.browser_host_requests().set(requests);
        }
        if has_host_requests {
            if !store.overview_live_expanded().get_untracked() {
                store.overview_live_expanded().set(true);
            }
            if !store.active_tab().get_untracked().is_full_page()
                && !store.inspector_visible().get_untracked()
            {
                store.inspector_visible().set(true);
            }
        }
    }

    fn sync_overview_auto_expand(store: Store<WorkbenchStore>, reset_empty: bool) {
        let has_changes = !store.git_entries().is_empty() || !store.diff_files().is_empty();
        if has_changes {
            if !store.overview_changes_expanded().get_untracked() {
                store.overview_changes_expanded().set(true);
            }
        } else if reset_empty && store.overview_changes_expanded().get_untracked() {
            store.overview_changes_expanded().set(false);
        }

        let has_live = !store.terminal_records().is_empty()
            || !store.subagents().is_empty()
            || !store.browser_tabs().is_empty()
            || !store.browser_host_requests().is_empty();
        if has_live {
            if !store.overview_live_expanded().get_untracked() {
                store.overview_live_expanded().set(true);
            }
        } else if reset_empty && store.overview_live_expanded().get_untracked() {
            store.overview_live_expanded().set(false);
        }

        let has_outputs = !store.domain_items().is_empty();
        if has_outputs {
            if !store.overview_outputs_expanded().get_untracked() {
                store.overview_outputs_expanded().set(true);
            }
        } else if reset_empty && store.overview_outputs_expanded().get_untracked() {
            store.overview_outputs_expanded().set(false);
        }
    }

    fn sync_remote(&self, store: Store<WorkbenchStore>) -> Result<(), DesktopError> {
        let status = self.harness.remote_status()?;
        Self::apply_remote_status(store, &status);
        Ok(())
    }

    fn apply_remote_status(store: Store<WorkbenchStore>, status: &RemoteControlStatus) {
        if store.remote_host_enabled().get_untracked() != status.host_enabled {
            store.remote_host_enabled().set(status.host_enabled);
        }
        if store.remote_state_label().get_untracked() != status.state {
            store.remote_state_label().set(status.state.clone());
        }
        if store.remote_pc_name().get_untracked() != status.pc_name {
            store.remote_pc_name().set(status.pc_name.clone());
        }
        let pairing_uri = status
            .active_pairing
            .as_ref()
            .map(|pairing| pairing.pairing_uri.clone())
            .unwrap_or_default();
        if store.remote_pairing_uri().get_untracked() != pairing_uri {
            store.remote_pairing_uri().set(pairing_uri);
        }
        let devices: Vec<RemoteDeviceRow> = remote_device_rows_from_status(status);
        if store.remote_devices().get_untracked() != devices {
            store.remote_devices().set(devices);
        }
    }

    fn sync_runtime_introspection(&self, store: Store<WorkbenchStore>) -> Result<(), DesktopError> {
        let introspection = self.harness.inspect_runtime()?;
        Self::apply_runtime_introspection(store, &introspection);
        Ok(())
    }

    fn apply_runtime_introspection(
        store: Store<WorkbenchStore>,
        introspection: &RuntimeIntrospection,
    ) {
        if store.runtime_active_mode().get_untracked() != introspection.active_mode {
            store
                .runtime_active_mode()
                .set(introspection.active_mode.clone());
        }
        let scopes: Vec<RuntimeScopeRow> = runtime_scope_rows_from_introspection(introspection);
        if store.runtime_scopes().get_untracked() != scopes {
            store.runtime_scopes().set(scopes);
        }
        let tools: Vec<RuntimeToolRow> = runtime_tool_rows_from_introspection(introspection);
        if store.runtime_tools().get_untracked() != tools {
            store.runtime_tools().set(tools);
        }
        let context_providers: Vec<ContextProviderRow> =
            context_provider_rows_from_introspection(introspection);
        if store.runtime_context_providers().get_untracked() != context_providers {
            store.runtime_context_providers().set(context_providers);
        }
        let user_plugins: Vec<UserPluginRow> =
            user_plugin_rows_from_summaries(&introspection.user_plugins);
        if store.user_plugins().get_untracked() != user_plugins {
            store.user_plugins().set(user_plugins);
        }
    }

    fn sync_git_passive(
        &self,
        store: Store<WorkbenchStore>,
        active_project_id: &str,
    ) -> Result<(), DesktopError> {
        let projects = self.harness.list_projects()?;
        self.sync_git_with_projects(store, &projects, active_project_id);
        Ok(())
    }

    fn active_workspace_root(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<Option<PathBuf>, DesktopError> {
        let active_project_id = store.active_project_id().get_untracked();
        if active_project_id.is_empty() {
            return Ok(None);
        }
        let projects = self.harness.list_projects()?;
        Ok(projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root))
    }

    fn refresh_workspace_files_in_store(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let projects = self.harness.list_projects()?;
        let active_project_id = store.active_project_id().get_untracked();
        self.sync_workspace_files_with_projects(store, &projects, &active_project_id);
        Ok(())
    }

    fn sync_workspace_files_with_projects(
        &self,
        store: Store<WorkbenchStore>,
        projects: &[Project],
        active_project_id: &str,
    ) {
        let root = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        let entries = match root {
            Some(dir) if dir.is_dir() => collect_workspace_files(&dir),
            _ => Vec::new(),
        };
        if store.workspace_files().get_untracked() != entries {
            store.workspace_files().set(entries);
        }
    }

    fn sync_git_with_projects(
        &self,
        store: Store<WorkbenchStore>,
        projects: &[Project],
        active_project_id: &str,
    ) {
        let Some(project) = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
        else {
            Self::clear_git_state(
                store,
                String::from("Select a project with a workspace to inspect git status"),
            );
            return;
        };
        if !has_bound_workspace(project) {
            Self::clear_git_state(
                store,
                String::from("Selected project has no bound workspace path"),
            );
            return;
        }
        match (
            self.harness.workspace_git_status(&project.id),
            self.harness.workspace_git_diff(&project.id),
        ) {
            (Ok(snapshot), Ok(diff)) => {
                let summary = git_status_summary_text(&snapshot);
                let branch = snapshot.branch.clone().unwrap_or_default();
                let entries = git_status_entries_from_snapshot(&snapshot);
                let files = diff_file_rows_from_result(&diff);
                Self::apply_git_state(
                    store,
                    snapshot.is_git_repo,
                    branch,
                    summary,
                    diff.truncated,
                    entries,
                    files,
                );
            }
            (Err(err), _) | (_, Err(err)) => {
                Self::clear_git_state(store, err.to_string());
            }
        }
    }

    fn apply_domain_summary(store: Store<WorkbenchStore>, domain: &DomainSummary) {
        if store.domain_memory_count().get_untracked() != domain.memory_count {
            store.domain_memory_count().set(domain.memory_count);
        }
        if store.domain_milestone_count().get_untracked() != domain.milestone_count {
            store.domain_milestone_count().set(domain.milestone_count);
        }
        if store.domain_workflow_count().get_untracked() != domain.workflow_count {
            store.domain_workflow_count().set(domain.workflow_count);
        }
        if store.domain_asset_count().get_untracked() != domain.asset_count {
            store.domain_asset_count().set(domain.asset_count);
        }
        let domain_rows: Vec<DomainItemRow> = domain_item_rows_from_summary(domain);
        if store.domain_items().get_untracked() != domain_rows {
            store.domain_items().set(domain_rows);
        }
    }

    fn apply_git_state(
        store: Store<WorkbenchStore>,
        is_repo: bool,
        branch: String,
        summary: String,
        truncated: bool,
        entries: Vec<GitStatusEntryRow>,
        files: Vec<DiffFileRow>,
    ) {
        if store.git_is_repo().get_untracked() != is_repo {
            store.git_is_repo().set(is_repo);
        }
        if store.git_branch().get_untracked() != branch {
            store.git_branch().set(branch);
        }
        if store.git_status_summary().get_untracked() != summary {
            store.git_status_summary().set(summary);
        }
        if store.git_diff_truncated().get_untracked() != truncated {
            store.git_diff_truncated().set(truncated);
        }
        if store.git_entries().get_untracked() != entries {
            store.git_entries().set(entries);
        }
        if store.diff_files().get_untracked() != files {
            store.diff_files().set(files);
        }
    }

    fn clear_git_state(store: Store<WorkbenchStore>, summary: String) {
        Self::apply_git_state(
            store,
            false,
            String::new(),
            summary,
            false,
            Vec::new(),
            Vec::new(),
        );
    }

    fn resolve_selection(
        &self,
        projects: &[Project],
        tasks: &[ProductTask],
        preferred_project_id: Option<&str>,
        preferred_task_id: Option<&str>,
    ) -> Result<ResolvedSelection, DesktopError> {
        let selected_task = preferred_task_id
            .and_then(|id| tasks.iter().find(|task| task.id.as_str() == id))
            .or_else(|| match preferred_project_id {
                Some(project_id) => tasks.iter().find(|task| {
                    task.project_id
                        .as_ref()
                        .is_some_and(|pid| pid.as_str() == project_id)
                }),
                None => tasks.first(),
            });

        let active_task_id = selected_task
            .map(|task| task.id.as_str().to_owned())
            .unwrap_or_default();

        let active_project_id = preferred_project_id
            .and_then(|id| projects.iter().find(|project| project.id.as_str() == id))
            .map(|project| project.id.as_str().to_owned())
            .or_else(|| {
                selected_task
                    .and_then(|task| task.project_id.as_ref())
                    .map(|id| id.as_str().to_owned())
            })
            .or_else(|| {
                projects
                    .first()
                    .map(|project| project.id.as_str().to_owned())
            })
            .unwrap_or_default();

        let (messages, trajectory_view, subagents) = if !active_task_id.is_empty() {
            let task_id = TaskId::new(&active_task_id).map_err(HarnessError::from)?;
            let messages = self.harness.task_messages(&task_id)?;
            let trajectory = self.harness.task_trajectory(&task_id)?;
            let subagents = self.harness.task_subagents(&task_id)?;
            (messages, Some(trajectory), subagents)
        } else {
            (Vec::new(), None, Vec::new())
        };

        Ok(ResolvedSelection {
            project_id: active_project_id,
            task_id: active_task_id,
            messages,
            trajectory_view,
            subagents,
        })
    }

    fn sync_breadcrumb(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let items = compute_breadcrumb_items(session.store);
        cx.set_breadcrumb_items(session.breadcrumb, items)?;
        Ok(())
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
            session.store.status_text().set(message.clone());
            Self::show_toast(session.store, "danger", message);
            let _ = cx.flush_reactive();
        }
    }

    fn spawn_turn_worker<F>(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        task_id: String,
        initial_status: &str,
        run_fn: F,
    ) -> Result<(), DesktopError>
    where
        F: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &TaskId,
            ) -> Result<lilia_harness::AgentRunResult, HarnessError>
            + Send
            + 'static,
    {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.is_generating().get_untracked() {
            return Ok(());
        }

        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        store.is_generating().set(true);
        store.generating_task_id().set(task_id.clone());
        store.streaming_reply_text().set(String::new());
        store.streaming_reasoning_text().set(String::new());
        store
            .streaming_status_label()
            .set(initial_status.to_owned());
        cx.flush_reactive()?;

        let turn_executor = self.harness.turn_executor();
        let dispatch_ctx = context.clone();
        std::thread::spawn(move || {
            let stop_flag = Arc::new(AtomicBool::new(false));
            let reader_handle = match turn_executor
                .ensure_task_session(&parsed_task)
                .and_then(|sess| turn_executor.subscribe_session_stream(&sess.session_id))
            {
                Ok(stream) => {
                    let reader_stop = Arc::clone(&stop_flag);
                    let reader_ctx = dispatch_ctx.clone();
                    let reader_task_id = task_id.clone();
                    Some(std::thread::spawn(move || {
                        let forward_live = |live: lilia_harness::LiveModelStreamEvent| match live
                            .event
                        {
                            ModelStreamEvent::ReasoningDelta { text, .. } if !text.is_empty() => {
                                reader_ctx.dispatch(DesktopMessage::StreamReasoningDelta {
                                    task_id: reader_task_id.clone(),
                                    delta: text,
                                });
                            }
                            ModelStreamEvent::MessageDelta { text, .. } if !text.is_empty() => {
                                reader_ctx.dispatch(DesktopMessage::StreamTextDelta {
                                    task_id: reader_task_id.clone(),
                                    delta: text,
                                });
                            }
                            _ => {}
                        };

                        let forward_durable =
                            |envelopes: Vec<lilia_harness::AgentEventEnvelope>| {
                                for env in envelopes {
                                    match env.event {
                                        AgentEvent::ToolCallStarted { name, .. } => {
                                            reader_ctx.dispatch(DesktopMessage::StreamStatusNote {
                                                task_id: reader_task_id.clone(),
                                                note: format!("正在执行 {name}..."),
                                            });
                                        }
                                        AgentEvent::ToolCallCompleted { .. } => {
                                            reader_ctx.dispatch(DesktopMessage::StreamStatusNote {
                                                task_id: reader_task_id.clone(),
                                                note: String::from("正在整理回复..."),
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                            };

                        while !reader_stop.load(Ordering::Acquire) {
                            if let Some(ev) = stream.live.recv_timeout(Duration::from_millis(16)) {
                                forward_live(ev);
                                while let Some(more) = stream.live.try_recv() {
                                    forward_live(more);
                                }
                            }
                            while let Ok(Some(envelopes)) =
                                stream.durable.next_timeout(Duration::ZERO)
                            {
                                forward_durable(envelopes);
                            }
                        }
                        while let Some(more) = stream.live.try_recv() {
                            forward_live(more);
                        }
                        while let Ok(Some(envelopes)) = stream.durable.next_timeout(Duration::ZERO)
                        {
                            forward_durable(envelopes);
                        }
                    }))
                }
                Err(_) => None,
            };

            let outcome = run_fn(&turn_executor, &parsed_task);
            stop_flag.store(true, Ordering::Release);
            if let Some(handle) = reader_handle {
                let _ = handle.join();
            }

            let finished = match outcome {
                Ok(run) => DesktopMessage::TurnFinished {
                    task_id,
                    status_note: Some(format!("Turn completed ({:?})", run.status)),
                    error: None,
                },
                Err(err) => DesktopMessage::TurnFinished {
                    task_id,
                    status_note: None,
                    error: Some(err.to_string()),
                },
            };
            dispatch_ctx.dispatch(finished);
        });

        Ok(())
    }

    fn start_async_submit_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        override_prompt: Option<String>,
        clear_draft: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.is_generating().get_untracked() {
            return Ok(());
        }
        let raw_prompt = override_prompt.unwrap_or_else(|| store.draft_prompt().get_untracked());
        let trimmed = raw_prompt.trim().to_owned();
        if trimmed.is_empty() {
            store
                .status_text()
                .set(String::from("Enter a prompt before sending"));
            cx.flush_reactive()?;
            return Ok(());
        }
        if !self.harness.has_registered_provider() {
            store.provider_ready().set(false);
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "No model provider configured (provider_unavailable)",
            ))));
        }

        let current_project = store.active_project_id().get_untracked();
        let current_task = store.active_task_id().get_untracked();
        let (project_id, task_id) = if current_task.is_empty() {
            let (pid, tid, _) = self.create_bound_task(&current_project)?;
            (pid, tid)
        } else {
            (current_project, current_task)
        };

        let editing_turn = store.editing_user_turn_index().get_untracked();
        if clear_draft {
            store.draft_prompt().set(String::new());
            store.editing_user_turn_index().set(None);
        }

        if editing_turn.is_none()
            && let Ok(parsed_task) = TaskId::new(&task_id)
        {
            let _ = self
                .harness
                .auto_title_task_if_default(&parsed_task, &trimmed);
        }
        self.sync_store_from_harness(
            store,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&task_id),
            Some(String::from("正在生成回复...")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;

        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            "正在连接模型...",
            move |exec, tid| {
                if let Some(user_turn_index) = editing_turn {
                    exec.edit_and_resend_user_message(tid, user_turn_index, &trimmed)
                } else {
                    exec.run_task_prompt(tid, &trimmed)
                }
            },
        )
    }

    fn start_async_regenerate(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.is_generating().get_untracked() {
            return Ok(());
        }
        if !self.harness.has_registered_provider() {
            store.provider_ready().set(false);
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "No model provider configured (provider_unavailable)",
            ))));
        }
        let task_id = store.active_task_id().get_untracked();
        if task_id.is_empty() {
            return Ok(());
        }
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            "正在重新生成...",
            |exec, tid| exec.regenerate_last_reply(tid),
        )
    }

    fn start_async_approval(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        resolution: ApprovalResolution,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.is_generating().get_untracked() {
            return Ok(());
        }
        let task_id = store.active_task_id().get_untracked();
        if task_id.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "No active task selected for approval",
            ))));
        }
        let kind = if resolution.approved {
            PermissionDecisionKind::Approved
        } else {
            PermissionDecisionKind::Rejected
        };
        let turn_id = resolution.turn_id.clone();
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id,
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            "正在继续执行...",
            move |exec, tid| exec.submit_task_approval(tid, &turn_id, vec![decision]),
        )
    }

    fn handle_stream_reasoning_delta(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        delta: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.generating_task_id().get_untracked() != task_id {
            return Ok(());
        }
        let mut buf = store.streaming_reasoning_text().get_untracked();
        buf.push_str(delta);
        store.streaming_reasoning_text().set(buf);
        if store.streaming_reply_text().get_untracked().is_empty() {
            store
                .streaming_status_label()
                .set(String::from("正在思考..."));
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn handle_stream_text_delta(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        delta: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.generating_task_id().get_untracked() != task_id {
            return Ok(());
        }
        let mut buf = store.streaming_reply_text().get_untracked();
        buf.push_str(delta);
        store.streaming_reply_text().set(buf);
        cx.flush_reactive()?;
        Ok(())
    }

    fn handle_stream_status_note(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        note: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.generating_task_id().get_untracked() != task_id {
            return Ok(());
        }
        store.streaming_status_label().set(note.to_owned());
        cx.flush_reactive()?;
        Ok(())
    }

    fn handle_turn_finished(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        status_note: Option<String>,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.is_generating().set(false);
        store.generating_task_id().set(String::new());
        store.streaming_reply_text().set(String::new());
        store.streaming_reasoning_text().set(String::new());
        store.streaming_status_label().set(String::new());

        let active_project = store.active_project_id().get_untracked();
        let active_task = store.active_task_id().get_untracked();
        let sync_task = if active_task.is_empty() {
            task_id
        } else {
            active_task.as_str()
        };
        let status_override = error.clone().or(status_note);
        self.sync_store_from_harness(
            store,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            Some(sync_task),
            status_override,
        )?;
        if let Some(err_msg) = error {
            Self::show_toast(store, "danger", err_msg);
        }
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    fn start_test_provider_connection(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        target_id: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let (profile, secret_override, label) = if let Some(id) = target_id {
            let profiles = self.harness.list_provider_profiles()?;
            let Some(found) = profiles.into_iter().find(|p| p.id == id) else {
                return Err(DesktopError::Harness(HarnessError::Agent(format!(
                    "provider `{id}` was not found"
                ))));
            };
            let label = found.label.clone();
            (found, None, label)
        } else {
            let id = store.draft_provider_id().get_untracked().trim().to_owned();
            let protocol_family = store
                .draft_protocol_family()
                .get_untracked()
                .trim()
                .to_owned();
            let endpoint = store.draft_endpoint().get_untracked().trim().to_owned();
            let model = store.draft_model().get_untracked().trim().to_owned();
            let mut credential_key = store
                .draft_credential_key()
                .get_untracked()
                .trim()
                .to_owned();
            let editing_id = store.editing_provider_id().get_untracked();
            if credential_key.is_empty()
                && !editing_id.trim().is_empty()
                && let Ok(existing) = self.harness.list_provider_profiles()
                && let Some(found) = existing.into_iter().find(|p| p.id == editing_id.trim())
            {
                credential_key = found.credential_key;
            }
            let api_key = store.draft_api_key().get_untracked();
            let secret_override = (!api_key.trim().is_empty()).then(|| api_key.trim().to_owned());
            let label = if id.is_empty() {
                String::from("当前配置")
            } else {
                id.clone()
            };
            let profile = LiliaProviderProfile {
                id: if id.is_empty() {
                    String::from("draft")
                } else {
                    id
                },
                label: label.clone(),
                protocol_family: if protocol_family.is_empty() {
                    String::from("openai.chat-completions")
                } else {
                    protocol_family
                },
                endpoint,
                model: if model.is_empty() {
                    String::from("default")
                } else {
                    model
                },
                credential_key,
                is_default: false,
            };
            (profile, secret_override, label)
        };

        store.provider_testing().set(true);
        store
            .provider_test_status()
            .set(format!("正在测试 `{label}` 连接..."));
        cx.flush_reactive()?;

        let dispatch_ctx = context.clone();
        std::thread::spawn(move || {
            let result = match test_provider_connection(&profile, secret_override.as_deref()) {
                Ok(res) => res,
                Err(err) => ProviderConnectionTestResult {
                    ok: false,
                    latency_ms: 0,
                    status_code: None,
                    message: err.to_string(),
                },
            };
            dispatch_ctx.dispatch(DesktopMessage::ProviderConnectionTested { label, result });
        });
        Ok(())
    }

    fn handle_provider_connection_tested(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        label: &str,
        result: ProviderConnectionTestResult,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.provider_testing().set(false);
        let summary = format!("{label}: {}", result.message);
        store.provider_test_status().set(summary.clone());
        store.status_text().set(summary.clone());
        Self::show_toast(
            store,
            if result.ok { "success" } else { "warning" },
            summary,
        );
        cx.flush_reactive()?;
        Ok(())
    }

    fn persist_window_state(&self) {
        let home = self.harness.paths().home();
        let _ = write_window_size_to_home(home, self.window_size.0, self.window_size.1);
    }
}

pub fn read_window_size_from_home(home: &Path) -> (f32, f32) {
    let default = (1440.0_f32, 900.0_f32);
    let path = home.join("main-window-state.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return default;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return default;
    };
    let width = match json.get("width").and_then(serde_json::Value::as_f64) {
        Some(w) if w.is_finite() && w > 100.0 => w as f32,
        _ => return default,
    };
    let height = match json.get("height").and_then(serde_json::Value::as_f64) {
        Some(h) if h.is_finite() && h > 100.0 => h as f32,
        _ => default.1,
    };
    (width, height)
}

pub fn write_window_size_to_home(home: &Path, width: f32, height: f32) -> std::io::Result<()> {
    if !width.is_finite() || !height.is_finite() || width <= 100.0 || height <= 100.0 {
        return Ok(());
    }
    std::fs::create_dir_all(home)?;
    let path = home.join("main-window-state.json");
    let tmp = home.join(".main-window-state.json.tmp");
    let payload = serde_json::json!({
        "width": (width.round() as u32),
        "height": (height.round() as u32),
    });
    std::fs::write(&tmp, serde_json::to_string_pretty(&payload)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn project_workspace_root(project: &Project) -> Option<PathBuf> {
    project
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            project
                .git_workspace
                .as_ref()
                .and_then(|git| git.worktree_path.as_deref().or(git.repository.as_deref()))
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
}

fn resolve_bounded_workspace_path(root: &Path, rel_path: &str) -> Option<PathBuf> {
    let candidate = Path::new(rel_path);
    if candidate.is_absolute() {
        return None;
    }
    let mut joined = root.to_path_buf();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => joined.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_target = std::fs::canonicalize(&joined).ok()?;
    if canonical_target.starts_with(&canonical_root) {
        Some(canonical_target)
    } else {
        None
    }
}

fn collect_workspace_files(root: &Path) -> Vec<WorkspaceFileEntryRow> {
    const MAX_DEPTH: usize = 4;
    const MAX_ENTRIES: usize = 300;
    const SKIP_DIRS: [&str; 6] = [".git", "target", "node_modules", "dist", "build", ".next"];

    fn walk_dir(dir: &Path, parent_rel: &str, depth: usize, out: &mut Vec<WorkspaceFileEntryRow>) {
        if depth > MAX_DEPTH || out.len() >= MAX_ENTRIES {
            return;
        }
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return;
        };
        let mut children: Vec<(bool, String, PathBuf)> = read_dir
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let file_type = entry.file_type().ok()?;
                if file_type.is_symlink() {
                    return None;
                }
                let is_dir = file_type.is_dir();
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_dir && SKIP_DIRS.contains(&name.as_str()) {
                    return None;
                }
                Some((is_dir, name, entry.path()))
            })
            .collect();

        children.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
                .then_with(|| a.1.cmp(&b.1))
        });

        for (is_dir, name, child_path) in children {
            if out.len() >= MAX_ENTRIES {
                break;
            }
            let rel_path = if parent_rel.is_empty() {
                name.clone()
            } else {
                format!("{parent_rel}/{name}")
            };
            out.push(WorkspaceFileEntryRow {
                path: rel_path.clone(),
                name,
                parent_path: parent_rel.to_owned(),
                is_dir,
                depth,
            });
            if is_dir && depth < MAX_DEPTH {
                walk_dir(&child_path, &rel_path, depth + 1, out);
            }
        }
    }

    let mut entries = Vec::new();
    walk_dir(root, "", 0, &mut entries);
    entries
}

fn store_mark_resized(store: Store<WorkbenchStore>, clamped: u32) -> bool {
    if !store.inspector_user_resized().get_untracked() {
        store.inspector_user_resized().set(true);
    }
    store.inspector_width_px().get_untracked() != clamped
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
            self.window_size = geometry.logical_size;
            self.viewport_width_px = geometry.logical_size.0;
            self.persist_window_state();
        }
        RuntimeProgramUpdate::default()
    }

    fn close_requested(
        &mut self,
        id: WindowId,
        _windows: &mut HashMap<WindowId, ApplicationWindow>,
        _context: &RuntimeProgramContext<Self::Message>,
    ) -> RuntimeProgramUpdate {
        self.persist_window_state();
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
        let result = match message {
            DesktopMessage::DispatchAction(action) => {
                self.dispatch_window_action(window_id, cx, &action)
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
            } => self.handle_turn_finished(window_id, cx, &task_id, status_note, error),
            DesktopMessage::StopGeneration => self.stop_generation(window_id, cx),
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
            DesktopMessage::TimelineRegenerate(_row_id) => {
                self.start_async_regenerate(window_id, cx, context)
            }
            DesktopMessage::TimelineStartEdit(row_id) => {
                self.timeline_start_edit(window_id, cx, &row_id)
            }
            DesktopMessage::CancelEditUserMessage => self.cancel_edit_user_message(window_id, cx),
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
            #[cfg(debug_assertions)]
            DesktopMessage::AgentDebug(_) => unreachable!(),
        };
        if let Err(err) = result {
            self.record_error_status(window_id, cx, &err);
        }
        RuntimeProgramUpdate::redraw(window_id)
    }
}
