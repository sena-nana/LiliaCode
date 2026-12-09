use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use lilia_contracts::ProjectArchiveState;
use lilia_harness::{
    HarnessError, InteractionRequest, LiliaMode, LiliaProviderProfile, LiliaTrajectoryView,
    ProductTask, Project, ProjectId, ReasoningEffort, TaskId, WorkspaceSandbox,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::command::CONTEXT_SURFACE_INPUT;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{
    ActionId, AppContext, CONTEXT_MODAL, CONTEXT_TEXT_INPUT, CapturedStroke, Dock, DockAxis,
    DockNode, Entity, KeyContext, KeymapMatch, OverlayHost, StableNodeId, TextInputState,
    apply_appearance_event,
};
use nana_ui::settings::AppearanceEvent;
use nana_ui::theme::{ThemeAppearance, ThemeId, install_theme_definition};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{KeyInput, KeyState, WindowId};

use crate::actions::{
    ACTION_COMPACT_SESSION, ACTION_FIND_IN_CONVERSATION, ACTION_FORK_SESSION, ACTION_NEW_TASK,
    ACTION_OPEN_PROJECT, ACTION_REFRESH_DIFF, ACTION_REFRESH_FILES, ACTION_REFRESH_RUNTIME,
    ACTION_STOP_GENERATION, ACTION_TOGGLE_INSPECTOR, ACTION_TOGGLE_PLAN_MODE,
    ACTION_TOGGLE_SIDEBAR, ACTION_TOGGLE_TERMINAL, ACTION_TOGGLE_THEME, mode_for_action_id,
    tab_for_action_id,
};
use crate::clipboard::ClipboardAttachments;
use crate::composer::{
    ParsedSlashCommand, apply_mention_selection, parse_slash_command, pasted_image_toast,
    persist_clipboard_image, persist_file_attachment, skill_rows_from_descriptors,
    unrecognized_slash_command,
};
use crate::messages::{
    CodingMsg, ConversationMsg, DesktopMessage, ShellMsg, TaskCheckpointInfo, TaskSelectionPayload,
    TerminalBrowserMsg,
};
use crate::store::{
    ApprovalRow, ConversationStoreStoreFields, ProjectRow, SettingsSection,
    SettingsStoreStoreFields, ShellStoreStoreFields, SubagentRow, TaskRow, TelemetrySnapshot,
    TerminalRecordRow, ToolsStoreStoreFields, TrajectoryRow, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, activate_dock_tab,
    approval_rows_from_view, browser_host_request_rows_from_requests, browser_tab_rows_from_states,
    context_provider_rows_from_introspection, default_dock_hidden, default_dock_root,
    detected_env_rows_from_harness, diff_file_rows_from_result, dock_id_for_tab,
    git_status_entries_from_snapshot, git_status_summary_text, has_blocking_interaction_untracked,
    is_dock_pane_open_untracked, lilia_permission_mode_key, normalize_right_panel,
    provider_rows_from_profiles, remote_device_rows_from_status,
    runtime_scope_rows_from_introspection, runtime_tool_rows_from_introspection,
    subagent_rows_from_nodes, tab_for_dock_id, terminal_rows_from_task, trajectory_rows_from_view,
    user_plugin_rows_from_summaries,
};
use crate::timeline::{
    StepKind, TimelineRole, attach_checkpoints_to_timeline, timeline_entries_from_harness,
};
use crate::view::{
    INSPECTOR_MAX_WIDTH_PX, INSPECTOR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX, SIDEBAR_MIN_WIDTH_PX,
    compute_breadcrumb_items,
};

use super::coding::{collect_workspace_files, project_workspace_root};
use super::file_dialog::FileDialogPurpose;
use super::settings::{
    automation_row_from_spec, automation_run_row_from_record, custom_profile_row_from_named,
    memory_row_from_record, migration_run_row_from_record,
};
use super::terminal_browser::pty_tab_rows_from_sessions;
use super::{
    DesktopError, LiliaDesktopApp, ResolvedSelection, ThemePreference, appearance_name,
    has_bound_workspace, interaction_rows_from_requests, write_appearance_settings_to_home,
    write_theme_preference_to_home,
};

impl LiliaDesktopApp {
    pub(crate) fn handle_shell_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: ShellMsg,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        let mut window_commands = Vec::new();
        match message {
            ShellMsg::RequestConfirm(action) => self.request_confirm(window_id, cx, action)?,
            ShellMsg::ConfirmPendingAction => {
                window_commands = self.confirm_pending_action(window_id, cx)?;
            }
            ShellMsg::CancelPendingAction => self.cancel_pending_action(window_id, cx)?,
            ShellMsg::CloseCommandPalette => {
                self.close_command_palette(window_id, cx)?;
            }
            ShellMsg::MarkCommandPaletteClosed => {
                if let Some(session) = self.windows.get(&window_id)
                    && session.store.shell().command_palette_open().get_untracked()
                {
                    session.store.shell().command_palette_open().set(false);
                }
                cx.flush_reactive()?;
            }
            ShellMsg::CommandPaletteSearch(query) => {
                self.search_command_palette(window_id, cx, &query)?;
            }
            ShellMsg::CommandPaletteSelect(action) => {
                self.select_command_palette_action(window_id, cx, context, &action)?;
            }
            ShellMsg::DispatchAction(action) => {
                self.dispatch_window_action(window_id, cx, &action)?;
            }
            ShellMsg::SelectTab(tab) => self.select_tab(window_id, cx, tab)?,
            ShellMsg::OpenActivityDetail { tab, focus_id } => {
                self.open_activity_detail(window_id, cx, tab, focus_id)?;
            }
            ShellMsg::ToggleRightPanel(panel) => {
                self.toggle_right_panel(window_id, cx, panel)?;
            }
            ShellMsg::CloseRightPanel => self.close_right_panel(window_id, cx)?,
            ShellMsg::DockHidden(id) => {
                self.handle_dock_hidden(window_id, cx, &id)?;
            }
            ShellMsg::DockActivated(id) => {
                self.handle_dock_activated(window_id, cx, &id)?;
            }
            ShellMsg::DockLayoutChanged => {
                self.handle_dock_layout_changed(window_id, cx, context)?;
            }
            ShellMsg::ResetDockLayout => {
                self.reset_dock_layout(window_id, cx)?;
            }
            ShellMsg::ToggleSidebarSearch => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    let next = !store.shell().sidebar_search_open().get_untracked();
                    store.shell().sidebar_search_open().set(next);
                    if !next {
                        self.cancel_pending_sidebar_search();
                        if !store.shell().sidebar_search().get_untracked().is_empty() {
                            store.shell().sidebar_search().set(String::new());
                        }
                        if !store
                            .shell()
                            .sidebar_message_matches()
                            .get_untracked()
                            .is_empty()
                        {
                            store.shell().sidebar_message_matches().set(BTreeMap::new());
                        }
                    }
                    cx.flush_reactive()?;
                    if next
                        && let Some(session) = self.windows.get(&window_id)
                        && let Some(node) = session
                            .targets
                            .mounted_node_id(cx.world(), crate::target_ids::SIDEBAR_SEARCH)
                    {
                        let _ = cx.focus_node(session.document, node);
                    }
                }
            }
            ShellMsg::SelectProject(project_id) => {
                self.select_project(window_id, cx, &project_id)?;
            }
            ShellMsg::SelectTask(task_id) => self.select_task(window_id, cx, &task_id)?,
            ShellMsg::PickProjectFolder => {
                if context.is_some() {
                    self.request_file_dialog(window_id, FileDialogPurpose::ProjectFolder);
                }
            }
            ShellMsg::OpenProjectFolder(path) => {
                self.open_project_folder(window_id, cx, &path)?;
            }
            ShellMsg::FileDialogFailed => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    self.show_toast(store, "warning", "无法打开系统文件选择窗口");
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::NewTaskInProject(project_id) => {
                self.new_task_in_project(window_id, cx, &project_id)?;
            }
            ShellMsg::ToggleProjectCollapse(project_id) => {
                self.toggle_project_collapse(window_id, cx, &project_id)?;
            }
            ShellMsg::TogglePinTask(task_id) => {
                self.toggle_pin_task(window_id, cx, &task_id)?;
            }
            ShellMsg::ToggleArchiveTask(task_id) => {
                self.toggle_archive_task(window_id, cx, &task_id)?;
            }
            ShellMsg::ToggleTaskSortMode => {
                self.toggle_task_sort_mode(window_id, cx)?;
            }
            ShellMsg::ToggleArchivedSection => {
                if let Some(session) = self.windows.get(&window_id) {
                    let next = !session
                        .store
                        .shell()
                        .archived_section_expanded()
                        .get_untracked();
                    session.store.shell().archived_section_expanded().set(next);
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::SetCloseToTray(enabled) => {
                self.set_close_to_tray(window_id, cx, enabled)?;
            }
            ShellMsg::ToggleCloseToTray => {
                let next = !self.persistence.layout_prefs().close_to_tray;
                self.set_close_to_tray(window_id, cx, next)?;
            }
            ShellMsg::SetSidebarSearch(query) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    store.shell().sidebar_search().set(query.clone());
                    let trimmed = query.trim().to_owned();
                    if trimmed.is_empty() {
                        self.cancel_pending_sidebar_search();
                        store.shell().sidebar_message_matches().set(BTreeMap::new());
                    } else if self.dispatch_context_for(window_id, context).is_some() {
                        let _ = self.schedule_sidebar_search(window_id, trimmed);
                    } else {
                        let hits = search_messages_across_tasks(&self.harness_read(), &trimmed);
                        store.shell().sidebar_message_matches().set(hits);
                    }
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::ToggleDiffLayout => {
                self.toggle_diff_layout(window_id, cx)?;
            }
            ShellMsg::DismissToast => self.dismiss_toast(window_id, cx)?,
            ShellMsg::DismissToastNode(toast_id) => {
                self.dismiss_toast_node(window_id, cx, toast_id)?;
            }
            ShellMsg::SetTheme(appearance) => self.set_theme(window_id, cx, appearance)?,
            ShellMsg::ApplyAppearanceEvent(event) => {
                self.apply_appearance_event_action(window_id, cx, event)?;
            }
            ShellMsg::ToggleSidebar => self.toggle_sidebar(window_id, cx)?,
            ShellMsg::ToggleInspector => self.toggle_inspector(window_id, cx)?,
            ShellMsg::SetInspectorWidth(width_px) => {
                self.resize_inspector(window_id, cx, width_px as f32)?;
            }
            ShellMsg::ApplyLaunchRequest(request) => {
                self.apply_launch_request(window_id, cx, request)?;
                window_commands = vec![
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
            }
            ShellMsg::StartRenameProject(project_id) => {
                self.start_rename_project(window_id, cx, &project_id)?;
            }
            ShellMsg::StartRenameTask(task_id) => {
                self.start_rename_task(window_id, cx, &task_id)?;
            }
            ShellMsg::CommitRename => self.commit_rename(window_id, cx)?,
            ShellMsg::CommitRenameWithDraft(draft) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.shell().rename_draft().set(draft);
                }
                self.commit_rename(window_id, cx)?;
            }
            ShellMsg::CancelRename => self.cancel_rename(window_id, cx)?,
            ShellMsg::RemoteToggleHost => self.remote_toggle_host(window_id, cx)?,
            ShellMsg::RemoteToggleKeepAwake => self.remote_toggle_keep_awake(window_id, cx)?,
            ShellMsg::RemoteStartPairing => self.remote_start_pairing(window_id, cx)?,
            ShellMsg::RemoteCancelPairing => self.remote_cancel_pairing(window_id, cx)?,
            ShellMsg::TrayActivated => {
                window_commands = self.handle_tray_activations(window_id, cx)?;
            }
            ShellMsg::ProjectFolderOpened {
                result,
                pending_new_task_title,
                pending_prompt,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(window_commands);
                };
                let store = session.store;
                match result {
                    Ok(project_id) => {
                        if store.shell().active_tab().get_untracked().is_full_page() {
                            store.shell().active_tab().set(WorkbenchTab::Conversation);
                        }
                        if let Some(title) = pending_new_task_title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            self.create_launch_task_in_project(window_id, cx, &project_id, title)?;
                        } else {
                            self.select_project(window_id, cx, &project_id)?;
                            if let Some(session) = self.windows.get(&window_id) {
                                self.show_toast(session.store, "success", "已打开项目");
                                cx.flush_reactive()?;
                                self.sync_window_toast(window_id, cx)?;
                            }
                        }
                        if let Some(prompt) = pending_prompt
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            self.pending_cli_prompts.push_back(prompt.to_owned());
                            self.apply_pending_cli_prompt(window_id, cx, context, prompt)?;
                        }
                    }
                    Err(err) => {
                        self.show_toast(store, "error", err);
                        cx.flush_reactive()?;
                        self.sync_window_toast(window_id, cx)?;
                    }
                }
            }
            ShellMsg::TaskSelectionLoaded(payload) => {
                self.handle_task_selection_loaded(window_id, cx, context, *payload)?;
            }
            ShellMsg::ViewportResized { width, height } => {
                self.set_viewport_size(width, height);
                self.sync_browser_viewport_to_panel_size(window_id, cx, context);
                self.sync_window_toast(window_id, cx)?;
            }
            ShellMsg::RefreshRelativeTimestamps => {
                if let Some(store) = self.live_store(window_id, cx) {
                    store
                        .shell()
                        .now_unix_ms()
                        .set(crate::store::current_unix_ms());
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::WindowFocusChanged(focused) => {
                if focused && let Some(store) = self.live_store(window_id, cx) {
                    let active_tab = store.shell().active_tab().get_untracked();
                    let files_visible = !active_tab.is_full_page()
                        && is_dock_pane_open_untracked(store, WorkbenchTab::Files);
                    if files_visible {
                        self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
                    }
                }
            }
            ShellMsg::SetThemePreference(pref) => {
                let parsed = ThemePreference::from_str_lossy(&pref);
                self.set_theme_preference(window_id, cx, parsed)?;
            }
            ShellMsg::SystemAppearanceChanged(sys) => {
                self.system_appearance = Some(sys);
                if self.theme_preference == ThemePreference::System {
                    let resolved = self.theme_preference.resolve(Some(sys));
                    if self.appearance != resolved {
                        self.appearance = resolved;
                        install_theme_definition(cx, &self.theme_definition())?;
                        let theme_str = appearance_name(resolved);
                        if let Some(session) = self.windows.get(&window_id)
                            && session.store.shell().theme_name().get_untracked() != theme_str
                        {
                            session.store.shell().theme_name().set(theme_str.to_owned());
                        }
                        cx.flush_reactive()?;
                    }
                }
            }
            ShellMsg::TogglePinProject(project_id) => {
                self.toggle_pin_project(window_id, cx, &project_id)?;
            }
            ShellMsg::ToggleArchiveProject(project_id) => {
                self.toggle_archive_project(window_id, cx, &project_id)?;
            }
            ShellMsg::ToggleArchivedProjectsSection => {
                if let Some(session) = self.windows.get(&window_id) {
                    let next = !session
                        .store
                        .shell()
                        .archived_projects_expanded()
                        .get_untracked();
                    session.store.shell().archived_projects_expanded().set(next);
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::MoveTaskToProject {
                task_id,
                project_id,
            } => {
                self.move_task_to_project(window_id, cx, &task_id, project_id.as_deref())?;
            }
            ShellMsg::SidebarMessageSearchCompleted { seq, query, hits } => {
                let latest_seq = self.sidebar_search_seq.load(Ordering::Acquire);
                if seq == latest_seq
                    && let Some(session) = self.windows.get(&window_id)
                {
                    let current_query = session.store.shell().sidebar_search().get_untracked();
                    if current_query.trim() == query.trim() {
                        session.store.shell().sidebar_message_matches().set(hits);
                        cx.flush_reactive()?;
                    }
                }
            }
            ShellMsg::NotificationActivated { tag } => {
                self.window_hidden = false;
                if let Some(task_id) = tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let exists = self.windows.get(&window_id).is_some_and(|s| {
                        s.store
                            .shell()
                            .tasks()
                            .get_untracked()
                            .iter()
                            .any(|t| t.id == task_id)
                    });
                    if exists {
                        let _ = self.select_task(window_id, cx, task_id);
                    }
                }
                window_commands = vec![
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
            }
            ShellMsg::ApplyPendingCliPrompt(prompt) => {
                self.apply_pending_cli_prompt(window_id, cx, context, &prompt)?;
            }
            ShellMsg::DismissInterruptedTasksBanner => {
                self.interrupted_banner_dismissed = true;
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.shell().interrupted_tasks().set(Vec::new());
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::ResumeInterruptedTask(task_id) => {
                self.resume_interrupted_task(window_id, cx, context, &task_id)?;
            }
            ShellMsg::GlobalPendingRefreshed(rows) => {
                if let Some(session) = self.windows.get(&window_id)
                    && session
                        .store
                        .shell()
                        .global_pending_interactions()
                        .get_untracked()
                        != rows
                {
                    session
                        .store
                        .shell()
                        .global_pending_interactions()
                        .set(rows);
                    cx.flush_reactive()?;
                }
            }
        }
        Ok(window_commands)
    }

    pub(crate) fn key_context_for_window(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> KeyContext {
        self.build_key_context_for_window(window_id, cx, true)
    }

    pub(crate) fn key_context_for_palette(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> KeyContext {
        self.build_key_context_for_window(window_id, cx, false)
    }

    fn build_key_context_for_window(
        &self,
        window_id: WindowId,
        cx: &AppContext,
        include_palette_modal: bool,
    ) -> KeyContext {
        let mut ctx = if let Some(session) = self.windows.get(&window_id) {
            cx.document_key_context(session.document, KeyContext::new(["workbench"]))
        } else {
            KeyContext::new(["workbench"])
        };
        if let Some(session) = self.windows.get(&window_id) {
            let shell = session.store.shell();
            let conv = session.store.conversation();
            let tools = session.store.tools();
            let other_modal = shell.confirm_open().get_untracked()
                || tools.browser_image_preview_open().get_untracked()
                || conv.markdown_lightbox_open().get_untracked()
                || conv.artifact_preview_open().get_untracked()
                || conv.checkpoint_restore_open().get_untracked()
                || tools.subagent_worktree_diff_open().get_untracked();
            if include_palette_modal {
                let palette_open = shell.command_palette_open().get_untracked()
                    || self
                        .is_command_palette_active(window_id, cx)
                        .unwrap_or(false);
                if other_modal || palette_open {
                    ctx.insert(CONTEXT_MODAL);
                }
            } else if !other_modal {
                // `document_key_context` tags active runtime overlays (including the palette
                // itself) with `CONTEXT_MODAL`; omit it while searching palette commands so
                // workbench actions remain searchable unless another modal is open.
                ctx.remove(CONTEXT_MODAL);
            }
        }
        ctx
    }

    #[cfg(test)]
    pub(crate) fn workspace_layout_prefs(&self) -> crate::store::WorkspaceLayoutPrefs {
        self.persistence.layout_prefs().clone()
    }

    pub(crate) fn persist_workspace_layout_prefs(&mut self, window_id: WindowId) {
        let async_write = self.dispatch_context_for(window_id, None).is_some();
        self.persistence.schedule_layout_prefs_write(async_write);
    }

    #[cfg(test)]
    pub(crate) fn flush_workspace_layout_prefs_sync(&mut self) {
        self.persistence.flush_layout_prefs_sync();
    }

    pub(crate) fn set_sidebar_width_px(
        &mut self,
        window_id: WindowId,
        cx: &AppContext,
        width_px: u32,
        persist_now: bool,
    ) {
        let clamped = (width_px as f32)
            .clamp(SIDEBAR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX)
            .round() as u32;
        let async_write = self.dispatch_context_for(window_id, None).is_some();
        self.persistence.update_layout_prefs(
            |prefs| prefs.sidebar_width_px = Some(clamped),
            persist_now,
            async_write,
        );
        if let Some(store) = self.live_store(window_id, cx) {
            if store.shell().sidebar_width_px().get_untracked() != clamped {
                store.shell().sidebar_width_px().set(clamped);
            }
            if !store.shell().sidebar_user_resized().get_untracked() {
                store.shell().sidebar_user_resized().set(true);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_right_terminal_dock_height_px(
        &mut self,
        window_id: WindowId,
        cx: &AppContext,
        height_px: u32,
    ) {
        let clamped = (height_px as f32).clamp(140.0, 520.0).round() as u32;
        self.persistence.update_layout_prefs(
            |prefs| prefs.right_terminal_dock_height_px = Some(clamped),
            false,
            false,
        );
        if let Some(store) = self.live_store(window_id, cx)
            && store
                .tools()
                .right_terminal_dock_height_px()
                .get_untracked()
                != clamped
        {
            store
                .tools()
                .right_terminal_dock_height_px()
                .set(clamped);
        }
    }

    fn sync_dock_layout_prefs_from_store(&mut self, store: Store<WorkbenchStore>, _cx: &AppContext) {
        let inspector_visible = store.shell().inspector_visible().get_untracked();
        let active_right_panel = store
            .shell()
            .active_right_panel()
            .get_untracked()
            .as_str()
            .to_owned();
        self.persistence.update_layout_prefs(
            |prefs| {
                prefs.inspector_visible = inspector_visible;
                prefs.active_right_panel = active_right_panel;
            },
            false,
            false,
        );
    }

    pub(super) fn focus_composer(&self, window_id: WindowId, cx: &mut AppContext) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        if let Some(node) = session
            .targets
            .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
        {
            let _ = cx.focus_node(session.document, node);
        }
    }

    pub fn dispatch_window_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        action: &ActionId,
    ) -> Result<(), DesktopError> {
        let key_ctx = self.key_context_for_window(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if !session.registry.is_available(action, &key_ctx) {
            return Ok(());
        }
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();

        if action.as_str() == ACTION_OPEN_PROJECT {
            if let Some(ctx) = session.program_context.as_ref() {
                ctx.dispatch(ShellMsg::PickProjectFolder.into());
                return Ok(());
            }
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "当前窗口未连接到桌面文件选择器上下文",
            ))));
        }

        if let Some(mode) = mode_for_action_id(action) {
            self.harness_write().switch_mode(mode)?;
            self.sync_store_from_harness(
                store,
                (!current_project.is_empty()).then_some(current_project.as_str()),
                (!current_task.is_empty()).then_some(current_task.as_str()),
                Some(format!(
                    "已切换至{}模式",
                    crate::store::mode_label_zh(mode.as_str())
                )),
            )?;
            self.persist_workspace_layout_prefs(window_id);
            cx.flush_reactive()?;
            return Ok(());
        }

        if let Some(tab) = tab_for_action_id(action) {
            return self.select_tab(window_id, cx, tab);
        }

        if action.as_str() == ACTION_REFRESH_DIFF {
            return self.refresh_diff(window_id, cx);
        }

        if action.as_str() == ACTION_REFRESH_FILES {
            return self.refresh_workspace_files(window_id, cx);
        }

        if action.as_str() == ACTION_REFRESH_RUNTIME {
            return self.refresh_runtime(window_id, cx);
        }

        if action.as_str() == ACTION_TOGGLE_SIDEBAR {
            return self.toggle_sidebar(window_id, cx);
        }

        if action.as_str() == ACTION_TOGGLE_INSPECTOR {
            return self.toggle_inspector(window_id, cx);
        }

        if action.as_str() == ACTION_TOGGLE_TERMINAL {
            return self.toggle_right_panel(window_id, cx, WorkbenchTab::Terminal);
        }

        if action.as_str() == ACTION_TOGGLE_THEME {
            let next = match self.appearance {
                ThemeAppearance::Light => ThemeAppearance::Dark,
                ThemeAppearance::Dark | ThemeAppearance::Custom => ThemeAppearance::Light,
            };
            return self.set_theme(window_id, cx, next);
        }

        if action.as_str() == ACTION_STOP_GENERATION {
            return self.stop_generation(window_id, cx);
        }

        if action.as_str() == ACTION_FIND_IN_CONVERSATION {
            if let Some(session) = self.windows.get(&window_id) {
                let active_tab = session.store.shell().active_tab().get_untracked();
                let files_visible = !active_tab.is_full_page()
                    && is_dock_pane_open_untracked(session.store, WorkbenchTab::Files);
                let editor_focused = files_visible
                    && session
                        .targets
                        .mounted_node_id(cx.world(), crate::target_ids::FILES_EDITOR)
                        .zip(cx.world().focused(session.document))
                        .is_some_and(|(ed, foc)| is_same_or_descendant(cx.world(), foc, ed));
                if editor_focused {
                    let next = session
                        .store
                        .tools()
                        .files_find_open_seq()
                        .get_untracked()
                        .wrapping_add(1);
                    session.store.tools().files_find_open_seq().set(next);
                    cx.flush_reactive()?;
                    return Ok(());
                }
            }
            return self.open_conversation_search(window_id, cx);
        }

        if action.as_str() == ACTION_TOGGLE_PLAN_MODE {
            return self.toggle_plan_mode(window_id, cx);
        }

        if action.as_str() == ACTION_FORK_SESSION {
            return self.fork_task_at_turn(window_id, cx, None);
        }

        if action.as_str() == ACTION_COMPACT_SESSION {
            return self.compact_active_session(window_id, cx);
        }

        if action.as_str() == ACTION_NEW_TASK {
            let (project_id, task_id, title, created_default) =
                self.create_bound_task(&current_project)?;
            self.sync_store_from_harness(
                store,
                Some(&project_id),
                Some(&task_id),
                Some(format!("已新建会话 {title}")),
            )?;
            if created_default {
                self.show_toast(
                    store,
                    "info",
                    "未打开本地项目，已默认关联当前目录，可随时在左下角切换项目",
                );
            }
            self.persist_workspace_layout_prefs(window_id);
            self.sync_breadcrumb(window_id, cx)?;
            cx.flush_reactive()?;
            self.focus_composer(window_id, cx);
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
        if !store.shell().activity_focus_id().get_untracked().is_empty() {
            store.shell().activity_focus_id().set(String::new());
        }
        if tab.is_inspector_detail() {
            open_dock_pane_in_store(store, tab);
            self.sync_tab_passive_data(store, tab)?;
            if tab == WorkbenchTab::Terminal {
                let _ = self.handle_terminal_browser_message(
                    window_id,
                    cx,
                    None,
                    TerminalBrowserMsg::PtyAutoSpawnIfNeeded,
                );
            }
        } else if tab == WorkbenchTab::Conversation {
            hide_all_dock_panes_in_store(store);
            if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
                store.shell().active_tab().set(WorkbenchTab::Conversation);
            }
        } else {
            if store.shell().active_tab().get_untracked() != tab {
                store.shell().active_tab().set(tab);
            }
            self.sync_tab_passive_data(store, tab)?;
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_runtime_dock(window_id, cx)?;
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
        if store.shell().activity_focus_id().get_untracked() != focus {
            store.shell().activity_focus_id().set(focus);
        }
        if tab.is_inspector_detail() {
            open_dock_pane_in_store(store, tab);
        } else if store.shell().active_tab().get_untracked() != tab {
            store.shell().active_tab().set(tab);
        }
        self.sync_tab_passive_data(store, tab)?;
        if tab == WorkbenchTab::Terminal {
            let _ = self.handle_terminal_browser_message(
                window_id,
                cx,
                None,
                TerminalBrowserMsg::PtyAutoSpawnIfNeeded,
            );
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_runtime_dock(window_id, cx)?;
        Ok(())
    }

    pub fn toggle_right_panel(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        panel: WorkbenchTab,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let panel = normalize_right_panel(panel);
        let active_tab = store.shell().active_tab().get_untracked();
        let active_right =
            normalize_right_panel(store.shell().active_right_panel().get_untracked());
        let currently_open = !active_tab.is_full_page()
            && is_dock_pane_open_untracked(store, panel)
            && (panel == WorkbenchTab::Terminal || active_right == panel);
        if currently_open {
            hide_dock_pane_in_store(store, panel);
        } else {
            open_dock_pane_in_store(store, panel);
            self.sync_tab_passive_data(store, panel)?;
            if panel == WorkbenchTab::Terminal {
                let _ = self.handle_terminal_browser_message(
                    window_id,
                    cx,
                    None,
                    TerminalBrowserMsg::PtyAutoSpawnIfNeeded,
                );
            }
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_runtime_dock(window_id, cx)?;
        Ok(())
    }

    pub fn close_right_panel(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_panel =
            normalize_right_panel(store.shell().active_right_panel().get_untracked());
        hide_dock_pane_in_store(store, active_panel);
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_runtime_dock(window_id, cx)?;
        Ok(())
    }

    pub(crate) fn sync_dock_targets(&self, window_id: WindowId, cx: &AppContext) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let full_page = session
            .store
            .shell()
            .active_tab()
            .get_untracked()
            .is_full_page();
        let roots = session.mounted.roots().to_vec();
        let Some(dock) = (!full_page).then(|| find_dock_entity(cx, &roots)).flatten() else {
            if let Some(prev) = session.targets.node_id(crate::target_ids::INSPECTOR) {
                session
                    .targets
                    .unregister(crate::target_ids::INSPECTOR, prev);
            }
            if let Some(prev) = session.targets.node_id(crate::target_ids::INSPECTOR_CLOSE) {
                session
                    .targets
                    .unregister(crate::target_ids::INSPECTOR_CLOSE, prev);
            }
            return;
        };

        let active_panel = session.store.shell().active_right_panel().get_untracked();
        let preferred_id = dock_id_for_tab(active_panel);
        let close_buttons = cx.dock_close_buttons(dock);
        let chosen = preferred_id
            .and_then(|pref| {
                close_buttons
                    .iter()
                    .find(|(id, _)| id.as_ref() == pref)
                    .cloned()
            })
            .or_else(|| close_buttons.first().cloned());

        if let Some((chosen_id, close_btn)) = chosen {
            session
                .targets
                .register(crate::target_ids::INSPECTOR_CLOSE, close_btn);
            let content_node = cx
                .read(dock, |d| {
                    d.visible_root()
                        .and_then(|vis| find_visible_pane_content(&vis, chosen_id.as_ref()))
                })
                .ok()
                .flatten();
            if let Some(node) = content_node {
                session.targets.register(crate::target_ids::INSPECTOR, node);
            } else if let Some(prev) = session.targets.node_id(crate::target_ids::INSPECTOR) {
                session
                    .targets
                    .unregister(crate::target_ids::INSPECTOR, prev);
            }
        } else {
            if let Some(prev) = session.targets.node_id(crate::target_ids::INSPECTOR) {
                session
                    .targets
                    .unregister(crate::target_ids::INSPECTOR, prev);
            }
            if let Some(prev) = session.targets.node_id(crate::target_ids::INSPECTOR_CLOSE) {
                session
                    .targets
                    .unregister(crate::target_ids::INSPECTOR_CLOSE, prev);
            }
        }
    }

    pub(crate) fn sync_runtime_dock(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let viewport = self.window_size;
        let toast_stack = session.toast_stack;
        let full_page = session
            .store
            .shell()
            .active_tab()
            .get_untracked()
            .is_full_page();
        let roots = session.mounted.roots().to_vec();
        let desired_root = session.store.shell().dock_root().get_untracked();
        let desired_hidden: Vec<std::sync::Arc<str>> = session
            .store
            .shell()
            .dock_hidden()
            .get_untracked()
            .into_iter()
            .map(Into::into)
            .collect();
        cx.update_component(toast_stack, |stack, _| {
            crate::view::place_toast_stack(stack, viewport);
        })?;
        if !full_page && let Some(dock) = find_dock_entity(cx, &roots) {
            let needs_update = cx
                .read(dock, |d| {
                    strip_dock_contents(&d.root) != desired_root || d.hidden != desired_hidden
                })
                .unwrap_or(false);
            if needs_update {
                cx.update_component(dock, |d, _| {
                    d.root = desired_root;
                    d.hidden = desired_hidden;
                })?;
                cx.assemble_dock_panels(dock)?;
            }
        }
        self.sync_dock_targets(window_id, cx);
        Ok(())
    }

    fn pull_live_dock_state(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> Option<(DockNode, Vec<String>)> {
        let session = self.windows.get(&window_id)?;
        let roots = session.mounted.roots().to_vec();
        let dock = find_dock_entity(cx, &roots)?;
        cx.read(dock, |d| {
            let hidden = d.hidden.iter().map(|s| s.to_string()).collect();
            (strip_dock_contents(&d.root), hidden)
        })
        .ok()
    }

    fn handle_dock_hidden(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
    ) -> Result<(), DesktopError> {
        let live = self.pull_live_dock_state(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some((root, mut hidden)) = live {
            if !id.is_empty() && !hidden.iter().any(|item| item == id) {
                hidden.push(id.to_owned());
            }
            store.shell().dock_root().set(root.clone());
            store.shell().dock_hidden().set(hidden.clone());
            sync_inspector_summary_from_dock(store, &root, &hidden);
        } else if let Some(tab) = tab_for_dock_id(id) {
            hide_dock_pane_in_store(store, tab);
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_dock_targets(window_id, cx);
        Ok(())
    }

    fn handle_dock_activated(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
    ) -> Result<(), DesktopError> {
        let live = self.pull_live_dock_state(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some((root, hidden)) = live {
            store.shell().dock_root().set(root);
            store.shell().dock_hidden().set(hidden);
        }
        if let Some(tab) = tab_for_dock_id(id)
            && tab.is_inspector_detail()
        {
            store.shell().active_right_panel().set(tab);
            if !store.shell().active_tab().get_untracked().is_full_page() {
                store.shell().active_tab().set(tab);
            }
            store.shell().inspector_visible().set(true);
            self.sync_tab_passive_data(store, tab)?;
            if tab == WorkbenchTab::Terminal {
                let _ = self.handle_terminal_browser_message(
                    window_id,
                    cx,
                    None,
                    TerminalBrowserMsg::PtyAutoSpawnIfNeeded,
                );
            }
        }
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_dock_targets(window_id, cx);
        Ok(())
    }

    fn handle_dock_layout_changed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let live = self.pull_live_dock_state(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some((root, hidden)) = live {
            store.shell().dock_root().set(root.clone());
            store.shell().dock_hidden().set(hidden.clone());
            sync_inspector_summary_from_dock(store, &root, &hidden);
        }
        let browser_open = !store.shell().active_tab().get_untracked().is_full_page()
            && is_dock_pane_open_untracked(store, WorkbenchTab::Browser);
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        self.sync_dock_targets(window_id, cx);
        if browser_open {
            self.sync_browser_viewport_to_panel_size(window_id, cx, context);
        }
        Ok(())
    }

    fn reset_dock_layout(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        store.shell().dock_root().set(default_dock_root());
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        self.sync_runtime_dock(window_id, cx)?;
        Ok(())
    }

    fn sync_tab_passive_data(
        &self,
        store: Store<WorkbenchStore>,
        tab: WorkbenchTab,
    ) -> Result<(), DesktopError> {
        match tab {
            WorkbenchTab::Diff => {
                let project_id = store.shell().active_project_id().get_untracked();
                self.sync_git_passive(store, &project_id)?;
            }
            WorkbenchTab::Files => {
                self.refresh_workspace_files_in_store(store)?;
            }
            WorkbenchTab::Subagents => {
                let task_id = store.shell().active_task_id().get_untracked();
                self.sync_subagents_and_domain(store, &task_id)?;
            }
            WorkbenchTab::Browser => {
                self.sync_browser(store);
            }
            WorkbenchTab::Settings => {
                self.sync_providers(store)?;
                self.sync_remote(store)?;
                self.sync_web_search(store);
                self.sync_custom_profiles(store);
                self.sync_m10_settings_data(store);
                self.sync_runtime_introspection(store)?;
                self.sync_extensions_config(store)?;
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
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let next = !self.persistence.layout_prefs().sidebar_visible;
        self.persistence
            .update_layout_prefs(|prefs| prefs.sidebar_visible = next, false, false);
        if store.shell().sidebar_visible().get_untracked() != next {
            store.shell().sidebar_visible().set(next);
        }
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        self.sync_runtime_dock(window_id, cx)?;
        Ok(())
    }

    pub fn set_theme(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        appearance: ThemeAppearance,
    ) -> Result<(), DesktopError> {
        let pref = match appearance {
            ThemeAppearance::Light => ThemePreference::Light,
            ThemeAppearance::Dark | ThemeAppearance::Custom => ThemePreference::Dark,
        };
        self.set_theme_preference(window_id, cx, pref)
    }

    pub fn set_theme_preference(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        pref: ThemePreference,
    ) -> Result<(), DesktopError> {
        self.theme_preference = pref;
        let resolved = pref.resolve(self.system_appearance);
        self.appearance = resolved;
        let theme_str = appearance_name(resolved);
        let pref_str = pref.as_str();
        let home = self.harness_read().paths().home().to_path_buf();
        if self.dispatch_context_for(window_id, None).is_some() {
            std::thread::spawn(move || {
                let _ = write_theme_preference_to_home(&home, pref);
            });
        } else {
            let _ = write_theme_preference_to_home(&home, pref);
        }
        install_theme_definition(cx, &self.theme_definition())?;
        if let Some(session) = self.windows.get(&window_id) {
            if session.store.shell().theme_name().get_untracked() != theme_str {
                session.store.shell().theme_name().set(theme_str.to_owned());
            }
            if session.store.shell().theme_preference().get_untracked() != pref_str {
                session
                    .store
                    .shell()
                    .theme_preference()
                    .set(pref_str.to_owned());
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn apply_appearance_event_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        event: AppearanceEvent,
    ) -> Result<(), DesktopError> {
        let mut theme_id = match self.appearance {
            ThemeAppearance::Light => ThemeId::new("nana.light"),
            ThemeAppearance::Dark | ThemeAppearance::Custom => ThemeId::new("nana.dark"),
        };
        let is_theme_event = matches!(event, AppearanceEvent::Theme(_));
        if !apply_appearance_event(&mut theme_id, &mut self.appearance_settings, event) {
            return Ok(());
        }
        if is_theme_event {
            let next_pref = if theme_id.as_str() == "nana.light" {
                ThemePreference::Light
            } else {
                ThemePreference::Dark
            };
            self.theme_preference = next_pref;
            self.appearance = next_pref.resolve(self.system_appearance);
        }
        let pref = self.theme_preference;
        let pref_str = pref.as_str();
        let theme_str = appearance_name(self.appearance);
        let home = self.harness_read().paths().home().to_path_buf();
        let settings_snapshot = self.appearance_settings;
        if self.dispatch_context_for(window_id, None).is_some() {
            std::thread::spawn(move || {
                let _ = write_theme_preference_to_home(&home, pref);
                let _ = write_appearance_settings_to_home(&home, &settings_snapshot);
            });
        } else {
            let _ = write_theme_preference_to_home(&home, pref);
            let _ = write_appearance_settings_to_home(&home, &settings_snapshot);
        }
        install_theme_definition(cx, &self.theme_definition())?;
        if let Some(session) = self.windows.get(&window_id) {
            if session.store.shell().theme_name().get_untracked() != theme_str {
                session.store.shell().theme_name().set(theme_str.to_owned());
            }
            if session.store.shell().theme_preference().get_untracked() != pref_str {
                session
                    .store
                    .shell()
                    .theme_preference()
                    .set(pref_str.to_owned());
            }
            if session.store.shell().appearance_settings().get_untracked()
                != self.appearance_settings
            {
                session
                    .store
                    .shell()
                    .appearance_settings()
                    .set(self.appearance_settings);
            }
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
        let store = session.store;
        let open_now = store.shell().inspector_visible().get_untracked();
        if open_now {
            hide_all_dock_panes_in_store(store);
        } else {
            let panel = normalize_right_panel(store.shell().active_right_panel().get_untracked());
            open_dock_pane_in_store(store, panel);
            self.sync_tab_passive_data(store, panel)?;
            if panel == WorkbenchTab::Terminal {
                let _ = self.handle_terminal_browser_message(
                    window_id,
                    cx,
                    None,
                    TerminalBrowserMsg::PtyAutoSpawnIfNeeded,
                );
            }
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_dock_layout_prefs_from_store(store, cx);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_runtime_dock(window_id, cx)?;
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
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let clamped = px
            .clamp(INSPECTOR_MIN_WIDTH_PX, INSPECTOR_MAX_WIDTH_PX)
            .round() as u32;
        self.persistence.update_layout_prefs(
            |prefs| prefs.inspector_width_px = Some(clamped),
            false,
            false,
        );
        if store_mark_resized(store, clamped) {
            store.shell().inspector_width_px().set(clamped);
        }
        let sidebar_w = if store.shell().sidebar_visible().get_untracked() {
            (store.shell().sidebar_width_px().get_untracked() as f32)
                .clamp(SIDEBAR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX)
        } else {
            0.0
        };
        let avail = (self.viewport_width_px - sidebar_w).max(600.0);
        let ratio = ((avail - clamped as f32) / avail).clamp(0.2, 0.8);
        let mut root = store.shell().dock_root().get_untracked();
        if set_top_horizontal_split_ratio(&mut root, ratio) {
            store.shell().dock_root().set(root);
        }
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        self.sync_runtime_dock(window_id, cx)?;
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
            .shell()
            .projects()
            .get_untracked()
            .into_iter()
            .find(|p| p.id == project_id)
            .map(|p| p.name)
            .unwrap_or_default();
        store.shell().renaming_task_id().set(String::new());
        store
            .shell()
            .renaming_project_id()
            .set(project_id.to_owned());
        store.shell().rename_draft().set(current_name);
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
            .shell()
            .tasks()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == task_id)
            .map(|t| t.title)
            .unwrap_or_default();
        store.shell().renaming_project_id().set(String::new());
        store.shell().renaming_task_id().set(task_id.to_owned());
        store.shell().rename_draft().set(current_title);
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
        store.shell().renaming_project_id().set(String::new());
        store.shell().renaming_task_id().set(String::new());
        store.shell().rename_draft().set(String::new());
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
        let project_id = store.shell().renaming_project_id().get_untracked();
        let task_id = store.shell().renaming_task_id().get_untracked();
        let draft = store.shell().rename_draft().get_untracked();
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            return self.cancel_rename(window_id, cx);
        }

        if !project_id.is_empty() {
            let pid = ProjectId::new(&project_id).map_err(HarnessError::from)?;
            let _ = self.harness_read().rename_project(&pid, trimmed)?;
        } else if !task_id.is_empty() {
            let tid = TaskId::new(&task_id).map_err(HarnessError::from)?;
            let _ = self.harness_read().rename_task(&tid, trimmed)?;
        }
        store.shell().renaming_project_id().set(String::new());
        store.shell().renaming_task_id().set(String::new());
        store.shell().rename_draft().set(String::new());

        let active_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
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
        self.harness_read().delete_project(&pid)?;

        let active_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
        let preferred_project = (active_project != project_id && !active_project.is_empty())
            .then_some(active_project.as_str());
        self.sync_store_from_harness(
            store,
            preferred_project,
            (!active_task.is_empty()).then_some(active_task.as_str()),
            Some(format!("已删除项目 `{project_id}`")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "info", "已删除项目");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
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
        let _ = self.harness_read().interrupt_task(&tid);
        self.harness_read().delete_task(&tid)?;
        self.persistence.remove_task_draft(task_id);
        self.pre_edit_drafts.remove(task_id);
        self.persistence.queued_prompts_mut().remove(task_id);
        let mut pinned = store.shell().pinned_task_ids().get_untracked();
        if pinned.iter().any(|id| id == task_id) {
            pinned.retain(|id| id != task_id);
            store.shell().pinned_task_ids().set(pinned.clone());
        }
        let mut archived = store.shell().archived_task_ids().get_untracked();
        if archived.iter().any(|id| id == task_id) {
            archived.retain(|id| id != task_id);
            store.shell().archived_task_ids().set(archived.clone());
        }
        self.persistence.update_layout_prefs(
            |prefs| {
                prefs.pinned_task_ids = pinned;
                prefs.archived_task_ids = archived;
            },
            false,
            false,
        );
        self.persist_workspace_layout_prefs(window_id);

        let mut gen_ids = store.conversation().generating_task_ids().get_untracked();
        if gen_ids.iter().any(|id| id == task_id) {
            gen_ids.retain(|id| id != task_id);
            store.conversation().generating_task_ids().set(gen_ids);
        }
        let mut streams = store.conversation().live_streams().get_untracked();
        if streams.remove(task_id).is_some() {
            store.conversation().live_streams().set(streams);
        }
        let mut unread = store.conversation().unread_task_ids().get_untracked();
        if unread.iter().any(|id| id == task_id) {
            unread.retain(|id| id != task_id);
            store.conversation().unread_task_ids().set(unread);
        }
        let active_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
        let preferred_task =
            (active_task != task_id && !active_task.is_empty()).then_some(active_task.as_str());
        self.sync_store_from_harness(
            store,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            preferred_task,
            Some(format!("已删除会话 `{task_id}`")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "info", "已删除会话");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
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
        let current_task = store.shell().active_task_id().get_untracked();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.spawn_load_task_selection(
                dispatch_ctx,
                Some(project_id.to_owned()),
                None,
                Some(current_task),
            );
            return Ok(());
        }
        let tasks = self.harness_read().list_tasks()?;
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
            Some(String::from("已切换项目")),
        )?;
        self.refresh_global_pending_interactions(window_id, None);
        self.persist_workspace_layout_prefs(window_id);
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
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.spawn_load_task_selection(dispatch_ctx, None, Some(task_id.to_owned()), None);
            return Ok(());
        }
        let tasks = self.harness_read().list_tasks()?;
        let project_id = tasks
            .iter()
            .find(|task| task.id.as_str() == task_id)
            .and_then(|task| task.project_id.as_ref())
            .map(|id| id.as_str().to_owned());
        self.sync_store_from_harness(
            store,
            project_id.as_deref(),
            Some(task_id),
            Some(String::from("已切换会话")),
        )?;
        self.refresh_global_pending_interactions(window_id, None);
        self.persist_workspace_layout_prefs(window_id);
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
        self.open_project_folder_with_new_task(window_id, cx, path, None, None)
    }

    fn open_project_folder_with_new_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        pending_new_task_title: Option<String>,
        pending_prompt: Option<String>,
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

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let trimmed_owned = trimmed.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = open_project_folder_blocking(&guard, &trimmed_owned);
                drop(guard);
                dispatch_ctx.dispatch(
                    ShellMsg::ProjectFolderOpened {
                        result: res,
                        pending_new_task_title,
                        pending_prompt,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        let guard = self.harness_read();
        let project_id = open_project_folder_blocking(&guard, trimmed)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
        let tasks = guard.list_tasks()?;
        drop(guard);

        if let Some(title) = pending_new_task_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.create_launch_task_in_project(window_id, cx, &project_id, title)?;
            if let Some(prompt) = pending_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.pending_cli_prompts.push_back(prompt.to_owned());
            }
            return Ok(());
        }

        if let Some(prompt) = pending_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.pending_cli_prompts.push_back(prompt.to_owned());
        }

        let next_task = tasks
            .iter()
            .find(|task| {
                task.project_id
                    .as_ref()
                    .is_some_and(|pid| pid.as_str() == project_id)
            })
            .map(|task| task.id.as_str().to_owned());

        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        self.sync_store_from_harness(
            store,
            Some(&project_id),
            next_task.as_deref(),
            Some(String::from("已打开项目")),
        )?;
        self.refresh_workspace_files_in_store(store)?;
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "success", "已打开项目");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    fn create_launch_task_in_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        title: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let target_project = self.resolve_existing_project(project_id)?;
        let created = self
            .harness_read()
            .create_task(target_project.as_ref().map(|p| &p.id), title)?;
        let _ = self.harness_read().ensure_task_session(&created.id)?;
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let resolved_project_id = target_project
            .as_ref()
            .map(|p| p.id.as_str().to_owned())
            .unwrap_or_default();
        self.sync_store_from_harness(
            store,
            (!resolved_project_id.is_empty()).then_some(resolved_project_id.as_str()),
            Some(created.id.as_str()),
            Some(format!("已创建任务：{title}")),
        )?;
        self.show_toast(store, "success", format!("已创建任务：{title}"));
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        self.focus_composer(window_id, cx);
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
        let (resolved_project_id, task_id, title, _created_default) =
            self.create_bound_task(project_id)?;
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        if !store.shell().activity_focus_id().get_untracked().is_empty() {
            store.shell().activity_focus_id().set(String::new());
        }
        self.sync_store_from_harness(
            store,
            (!resolved_project_id.is_empty()).then_some(resolved_project_id.as_str()),
            Some(&task_id),
            Some(format!("已新建会话 {title}")),
        )?;
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.focus_composer(window_id, cx);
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
        let mut collapsed = store.shell().collapsed_project_ids().get_untracked();
        if collapsed.iter().any(|id| id == project_id) {
            collapsed.retain(|id| id != project_id);
        } else {
            collapsed.push(project_id.to_owned());
        }
        self.persistence.update_layout_prefs(
            |prefs| prefs.collapsed_project_ids = collapsed.clone(),
            false,
            false,
        );
        store.shell().collapsed_project_ids().set(collapsed);
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_pin_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_task = TaskId::new(task_id).map_err(HarnessError::from)?;
        let mut pinned = store.shell().pinned_task_ids().get_untracked();
        let now_pinned = !pinned.iter().any(|id| id == task_id);
        self.harness_read()
            .product_store()
            .set_task_pinned(&parsed_task, now_pinned)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        if now_pinned {
            pinned.push(task_id.to_owned());
        } else {
            pinned.retain(|id| id != task_id);
        }
        self.persistence.update_layout_prefs(
            |prefs| prefs.pinned_task_ids = pinned.clone(),
            false,
            false,
        );
        store.shell().pinned_task_ids().set(pinned);
        self.persist_workspace_layout_prefs(window_id);
        self.show_toast(
            store,
            "info",
            if now_pinned {
                "已置顶会话"
            } else {
                "已取消置顶"
            },
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_archive_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_task = TaskId::new(task_id).map_err(HarnessError::from)?;
        let mut archived = store.shell().archived_task_ids().get_untracked();
        let now_archived = !archived.iter().any(|id| id == task_id);
        self.harness_read()
            .product_store()
            .set_task_archived(&parsed_task, now_archived)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        if now_archived {
            let _ = self
                .harness_read()
                .product_store()
                .set_task_pinned(&parsed_task, false);
            archived.push(task_id.to_owned());
            let mut pinned = store.shell().pinned_task_ids().get_untracked();
            if pinned.iter().any(|id| id == task_id) {
                pinned.retain(|id| id != task_id);
                store.shell().pinned_task_ids().set(pinned.clone());
            }
            self.persistence.update_layout_prefs(
                |prefs| prefs.pinned_task_ids = pinned,
                false,
                false,
            );
        } else {
            archived.retain(|id| id != task_id);
        }
        self.persistence.update_layout_prefs(
            |prefs| prefs.archived_task_ids = archived.clone(),
            false,
            false,
        );
        store.shell().archived_task_ids().set(archived);
        self.persist_workspace_layout_prefs(window_id);
        self.show_toast(
            store,
            "info",
            if now_archived {
                "已归档会话"
            } else {
                "已取消归档"
            },
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_pin_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_pid = ProjectId::new(project_id).map_err(HarnessError::from)?;
        let mut project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let now_pinned = !project.pinned;
        project.pinned = now_pinned;
        project.revision = project.revision.next();
        self.harness_read()
            .product_store()
            .upsert_project(&project)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let mut pinned = store.shell().pinned_project_ids().get_untracked();
        if now_pinned {
            if !pinned.iter().any(|id| id == project_id) {
                pinned.push(project_id.to_owned());
            }
        } else {
            pinned.retain(|id| id != project_id);
        }
        store.shell().pinned_project_ids().set(pinned);
        self.show_toast(
            store,
            "info",
            if now_pinned {
                "已置顶项目"
            } else {
                "已取消置顶项目"
            },
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_archive_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_pid = ProjectId::new(project_id).map_err(HarnessError::from)?;
        let mut project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let now_archived = project.archive != ProjectArchiveState::Archived;
        project.archive = if now_archived {
            ProjectArchiveState::Archived
        } else {
            ProjectArchiveState::Active
        };
        if now_archived {
            project.pinned = false;
        }
        project.revision = project.revision.next();
        self.harness_read()
            .product_store()
            .upsert_project(&project)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let mut archived = store.shell().archived_project_ids().get_untracked();
        if now_archived {
            if !archived.iter().any(|id| id == project_id) {
                archived.push(project_id.to_owned());
            }
            let mut pinned = store.shell().pinned_project_ids().get_untracked();
            pinned.retain(|id| id != project_id);
            store.shell().pinned_project_ids().set(pinned);
        } else {
            archived.retain(|id| id != project_id);
        }
        store.shell().archived_project_ids().set(archived);
        self.show_toast(
            store,
            "info",
            if now_archived {
                "已归档项目"
            } else {
                "已取消归档项目"
            },
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn move_task_to_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        target_project_id: Option<&str>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_task = TaskId::new(task_id).map_err(HarnessError::from)?;
        let parsed_pid = target_project_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ProjectId::new)
            .transpose()
            .map_err(HarnessError::from)?;
        self.harness_read()
            .product_store()
            .move_task_project(&parsed_task, parsed_pid.as_ref())
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let active_task = store.shell().active_task_id().get_untracked();
        let next_pref_proj = if active_task == task_id {
            parsed_pid.as_ref().map(|p| p.as_str().to_owned())
        } else {
            let cur = store.shell().active_project_id().get_untracked();
            (!cur.is_empty()).then_some(cur)
        };
        self.sync_store_from_harness(
            store,
            next_pref_proj.as_deref(),
            (!active_task.is_empty()).then_some(active_task.as_str()),
            None,
        )?;
        self.show_toast(
            store,
            "success",
            if parsed_pid.is_some() {
                "已将会话移动到目标项目"
            } else {
                "已将会话移至临时对话"
            },
        );
        self.sync_breadcrumb(window_id, cx)?;
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn apply_pending_cli_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        prompt: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_task = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &active_task) {
            return Ok(());
        }
        if let Some(idx) = self.pending_cli_prompts.iter().position(|p| p == prompt) {
            self.pending_cli_prompts.remove(idx);
        }
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let provider_ready = self.harness_read().has_registered_provider();
        if provider_ready {
            store.settings().provider_ready().set(true);
            if let Some(ctx) = self.dispatch_context_for(window_id, context) {
                self.start_async_submit_prompt(
                    window_id,
                    cx,
                    &ctx,
                    Some(trimmed.to_owned()),
                    false,
                )?;
            } else {
                self.set_active_draft_prompt(window_id, cx, trimmed.to_owned());
                self.submit_prompt(window_id, cx)?;
            }
        } else {
            self.set_active_draft_prompt(window_id, cx, trimmed.to_owned());
            self.show_toast(store, "info", "已填入启动提示词，请配置模型服务后发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
        }
        Ok(())
    }

    fn resume_interrupted_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        self.select_task(window_id, cx, task_id)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let mut remaining = store.shell().interrupted_tasks().get_untracked();
        remaining.retain(|t| t.task_id != task_id);
        store.shell().interrupted_tasks().set(remaining);
        if let Some(ctx) = self.dispatch_context_for(window_id, context) {
            let has_provider = self.harness_read().has_registered_provider();
            if has_provider
                && let Ok(parsed_task) = TaskId::new(task_id)
                && self
                    .harness_read()
                    .task_messages(&parsed_task)
                    .is_ok_and(|msgs| {
                        msgs.iter()
                            .any(|m| m.role == lilia_harness::AgentRole::User)
                    })
            {
                let active_id = task_id.to_owned();
                self.spawn_turn_worker_with_prepare(
                    window_id,
                    cx,
                    &ctx,
                    active_id,
                    "正在恢复上次中断的回复...",
                    |exec, tid| {
                        let prepared = exec.prepare_regenerate_session(tid, None)?;
                        Ok((prepared.session_id.clone(), prepared))
                    },
                    |exec, _tid, prepared| exec.run_prepared_turn(&prepared),
                )?;
                let _ = self.harness_read().clear_interrupted_task(&parsed_task);
                return Ok(());
            }
        }
        self.show_toast(store, "info", "已定位到中断的会话，可继续或重新生成");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_task_sort_mode(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let current = self.persistence.layout_prefs().task_sort_mode.as_str();
        let next = if current == "title" {
            String::from("recent")
        } else {
            String::from("title")
        };
        self.persistence.update_layout_prefs(
            |prefs| prefs.task_sort_mode = next.clone(),
            false,
            false,
        );
        store.shell().task_sort_mode().set(next);
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn set_close_to_tray(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        enabled: bool,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        self.persistence.update_layout_prefs(
            |prefs| prefs.close_to_tray = enabled,
            false,
            false,
        );
        if store.shell().close_to_tray().get_untracked() != enabled {
            store.shell().close_to_tray().set(enabled);
        }
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn attach_composer_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        paths: Vec<PathBuf>,
    ) -> Result<usize, DesktopError> {
        self.attach_composer_files_with_ctx(window_id, cx, None, paths)
    }

    pub(super) fn attach_composer_files_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        paths: Vec<PathBuf>,
    ) -> Result<usize, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(0);
        };
        let store = session.store;
        let home = self.harness_read().paths().home().to_path_buf();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let count_hint = paths.len();
            std::thread::spawn(move || {
                let mut rows = Vec::new();
                let mut last_error: Option<String> = None;
                for path in paths {
                    match persist_file_attachment(&home, &path) {
                        Ok(row) => rows.push(row),
                        Err(err) => last_error = Some(err),
                    }
                }
                let toast = if !rows.is_empty() {
                    let added = rows.len();
                    Some((
                        "success",
                        if added == 1 {
                            String::from("已添加 1 个附件")
                        } else {
                            format!("已添加 {added} 个附件")
                        },
                    ))
                } else {
                    last_error.map(|err| ("warning", err))
                };
                dispatch_ctx.dispatch(ConversationMsg::AttachmentsPrepared { rows, toast }.into());
            });
            return Ok(count_hint);
        }
        let mut attachments = store.conversation().composer_attachments().get_untracked();
        let mut added = 0usize;
        let mut last_error: Option<String> = None;

        for path in paths {
            match persist_file_attachment(&home, &path) {
                Ok(row) => {
                    attachments.push(row);
                    added += 1;
                }
                Err(err) => {
                    last_error = Some(err);
                }
            }
        }

        if added > 0 {
            self.set_active_draft_attachments(window_id, cx, attachments);
            let msg = if added == 1 {
                String::from("已添加 1 个附件")
            } else {
                format!("已添加 {added} 个附件")
            };
            self.show_toast(store, "success", msg);
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
        } else if let Some(err) = last_error {
            self.show_toast(store, "warning", err);
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
        } else {
            cx.flush_reactive()?;
        }
        Ok(added)
    }

    /// Non-destructively inspects the clipboard for image/file attachments during `Ctrl+V`.
    /// If the clipboard only holds plain text (or is empty), returns `Ok(false)` silently
    /// without showing any toast so standard text paste proceeds unimpeded.
    fn try_paste_clipboard_attachments_for_shortcut(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        let clipboard = crate::clipboard::host();
        let Some(found) = crate::clipboard::read_attachments(&clipboard) else {
            return Ok(false);
        };
        let home = self.harness_read().paths().home().to_path_buf();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let (rows, toast) = persist_clipboard_attachments_blocking(&home, found);
                dispatch_ctx.dispatch(ConversationMsg::AttachmentsPrepared { rows, toast }.into());
            });
            return Ok(true);
        }
        match found {
            ClipboardAttachments::Png(png) => match persist_clipboard_image(&home, &png) {
                Ok(row) => {
                    let msg = pasted_image_toast(&row);
                    let mut attachments =
                        store.conversation().composer_attachments().get_untracked();
                    attachments.push(row);
                    self.set_active_draft_attachments(window_id, cx, attachments);
                    self.show_toast(store, "success", msg);
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                    Ok(true)
                }
                Err(err) => {
                    self.show_toast(store, "warning", err);
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                    Ok(false)
                }
            },
            ClipboardAttachments::Files(paths) => {
                let added = self.attach_composer_files(window_id, cx, paths)?;
                Ok(added > 0)
            }
        }
    }

    pub fn paste_clipboard_attachments(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        self.paste_clipboard_attachments_with_ctx(window_id, cx, None)
    }

    pub(super) fn paste_clipboard_attachments_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        let home = self.harness_read().paths().home().to_path_buf();
        let clipboard = crate::clipboard::host();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let (rows, toast) = match crate::clipboard::read_attachments(&clipboard) {
                    Some(ClipboardAttachments::Png(png)) => {
                        match persist_clipboard_image(&home, &png) {
                            Ok(row) => {
                                let toast = pasted_image_toast(&row);
                                (vec![row], Some(("success", toast)))
                            }
                            Err(err) => (Vec::new(), Some(("warning", err))),
                        }
                    }
                    Some(ClipboardAttachments::Files(paths)) => {
                        let mut rows = Vec::new();
                        let mut last_error: Option<String> = None;
                        for path in paths {
                            match persist_file_attachment(&home, &path) {
                                Ok(row) => rows.push(row),
                                Err(err) => last_error = Some(err),
                            }
                        }
                        let toast = if !rows.is_empty() {
                            let added = rows.len();
                            Some((
                                "success",
                                if added == 1 {
                                    String::from("已添加 1 个附件")
                                } else {
                                    format!("已添加 {added} 个附件")
                                },
                            ))
                        } else {
                            last_error.map(|err| ("warning", err))
                        };
                        (rows, toast)
                    }
                    None => (
                        Vec::new(),
                        Some(("info", String::from("剪贴板中没有可粘贴的图片或文件"))),
                    ),
                };
                dispatch_ctx.dispatch(ConversationMsg::AttachmentsPrepared { rows, toast }.into());
            });
            return Ok(true);
        }
        match crate::clipboard::read_attachments(&clipboard) {
            Some(ClipboardAttachments::Png(png)) => match persist_clipboard_image(&home, &png) {
                Ok(row) => {
                    let msg = pasted_image_toast(&row);
                    let mut attachments =
                        store.conversation().composer_attachments().get_untracked();
                    attachments.push(row);
                    self.set_active_draft_attachments(window_id, cx, attachments);
                    self.show_toast(store, "success", msg);
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                    Ok(true)
                }
                Err(err) => {
                    self.show_toast(store, "warning", err);
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                    Ok(false)
                }
            },
            Some(ClipboardAttachments::Files(paths)) => {
                let added = self.attach_composer_files(window_id, cx, paths)?;
                Ok(added > 0)
            }
            None => {
                self.show_toast(store, "info", "剪贴板中没有可粘贴的图片或文件");
                let _ = cx.flush_reactive();
                Ok(false)
            }
        }
    }

    pub fn remove_composer_attachment(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        attachment_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mut attachments = store.conversation().composer_attachments().get_untracked();
        let mut removed_paths = Vec::new();
        attachments.retain(|item| {
            if item.id == attachment_id {
                removed_paths.push(item.stored_path.clone());
                false
            } else {
                true
            }
        });
        if !removed_paths.is_empty() {
            let attachments_root =
                crate::composer::attachments_dir(self.harness_read().paths().home());
            std::thread::spawn(move || {
                if let Ok(sandbox) = lilia_harness::WorkspaceSandbox::new(&attachments_root) {
                    for stored in removed_paths {
                        if let Some(file_name) =
                            Path::new(&stored).file_name().and_then(|n| n.to_str())
                            && let Ok(resolved) = sandbox.resolve_existing(file_name)
                        {
                            let _ = std::fs::remove_file(&resolved);
                        }
                    }
                }
            });
            let mut slots = store
                .conversation()
                .composer_attachment_slots()
                .get_untracked();
            slots.remove(attachment_id);
            store.conversation().composer_attachment_slots().set(slots);
            self.set_active_draft_attachments(window_id, cx, attachments);
            self.persist_drafts_sync();
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn select_mention_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let draft = store.conversation().draft_prompt().get_untracked();
        let updated = apply_mention_selection(&draft, rel_path);
        self.set_active_draft_prompt(window_id, cx, updated);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn export_trajectory_jsonl(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.export_trajectory_jsonl_with_ctx(window_id, cx, None)
    }

    pub(super) fn export_trajectory_jsonl_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            self.show_toast(store, "warning", "当前没有可导出的活动任务轨迹");
            cx.flush_reactive()?;
            return Ok(());
        }
        let parsed =
            lilia_harness::TaskId::new(&task_id).map_err(lilia_harness::HarnessError::from)?;
        let safe_task: String = task_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            let fallback_rows = store.tools().trajectory().get_untracked();
            std::thread::spawn(move || {
                let events = {
                    let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                    guard.task_events(&parsed)
                };
                let message = match events {
                    Err(err) => CodingMsg::TrajectoryExportCompleted {
                        result: Err(err.to_string()),
                    },
                    Ok(events) => {
                        let jsonl = build_trajectory_jsonl(&events, &fallback_rows);
                        if jsonl.is_empty() {
                            CodingMsg::TrajectoryExportCompleted {
                                result: Err(String::from("当前任务暂无可导出的执行轨迹记录")),
                            }
                        } else {
                            CodingMsg::TrajectoryExportPrepared {
                                jsonl,
                                file_name: format!("{safe_task}.jsonl"),
                            }
                        }
                    }
                };
                dispatch_ctx.dispatch(message.into());
            });
            return Ok(());
        }

        let events = self.harness_read().task_events(&parsed)?;
        let fallback_rows = store.tools().trajectory().get_untracked();
        let jsonl = build_trajectory_jsonl(&events, &fallback_rows);
        if jsonl.is_empty() {
            self.show_toast(store, "info", "当前任务暂无可导出的执行轨迹记录");
            cx.flush_reactive()?;
            return Ok(());
        }

        let dir = self
            .harness_read()
            .paths()
            .product_artifacts_root()
            .join("trajectories");
        let target = dir.join(format!("{safe_task}.jsonl"));
        write_atomic_trajectory_file(&target, &jsonl)
            .map_err(|msg| DesktopError::Harness(lilia_harness::HarnessError::Agent(msg)))?;
        let display = target.to_string_lossy().into_owned();
        self.show_toast(store, "success", format!("已导出执行轨迹：{display}"));
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn execute_slash_command(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        raw_command: &str,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        let skills = store.conversation().discovered_skills().get_untracked();
        let Some(parsed) = parse_slash_command(raw_command, &skills) else {
            if let Some(unknown) = unrecognized_slash_command(raw_command, &skills) {
                self.show_toast(
                    store,
                    "warning",
                    format!("未知命令 /{unknown}，输入 /help 查看可用命令"),
                );
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(true);
            }
            return Ok(false);
        };

        if matches!(parsed, ParsedSlashCommand::Skill { .. })
            && has_blocking_interaction_untracked(store)
        {
            self.show_toast(store, "warning", "请先处理当前待确认的审批或交互请求");
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(true);
        }

        self.set_active_draft_prompt(window_id, cx, String::new());

        match parsed {
            ParsedSlashCommand::Clear => {
                let project_id = store.shell().active_project_id().get_untracked();
                self.new_task_in_project(window_id, cx, &project_id)?;
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    self.show_toast(store, "info", "已新建空白会话");
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(true)
            }
            ParsedSlashCommand::Mode(target) => {
                let mode = match target.as_str() {
                    "standard" => Some(LiliaMode::Standard),
                    "code" => Some(LiliaMode::Code),
                    "minimal" => Some(LiliaMode::Minimal),
                    "creator" => Some(LiliaMode::Creator),
                    _ => None,
                };
                if let Some(mode) = mode {
                    let action_id = ActionId::new(crate::actions::action_id_for_mode(mode));
                    self.dispatch_window_action(window_id, cx, &action_id)?;
                    if let Some(session) = self.windows.get(&window_id) {
                        let store = session.store;
                        self.show_toast(
                            store,
                            "success",
                            format!("已切换到{}模式", crate::store::mode_label_zh(mode.as_str())),
                        );
                    }
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                } else {
                    self.show_toast(
                        store,
                        "warning",
                        "可用模式：standard、code、minimal、creator",
                    );
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::Plan => {
                self.toggle_plan_mode(window_id, cx)?;
                Ok(true)
            }
            ParsedSlashCommand::Compact => {
                self.compact_active_session_with_ctx(window_id, cx, context)?;
                Ok(true)
            }
            ParsedSlashCommand::Fork => {
                self.fork_task_at_turn(window_id, cx, None)?;
                Ok(true)
            }
            ParsedSlashCommand::Diff => {
                self.open_activity_detail(window_id, cx, WorkbenchTab::Diff, None)?;
                Ok(true)
            }
            ParsedSlashCommand::Help => {
                self.show_toast(
                    store,
                    "info",
                    "可用命令：/plan · /compact · /fork · /clear · /mode · /model · /effort · /permissions · /diff",
                );
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(true)
            }
            ParsedSlashCommand::Effort(target) => {
                let normalized = target.trim().to_ascii_lowercase();
                if matches!(normalized.as_str(), "auto" | "low" | "medium" | "high") {
                    self.set_task_reasoning_effort(window_id, cx, &normalized)?;
                } else {
                    self.show_toast(store, "warning", "可用推理深度：auto、low、medium、high");
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::Permissions(target) => {
                let normalized = target.trim().to_ascii_lowercase();
                if normalized.is_empty() {
                    self.select_settings_section(
                        window_id,
                        cx,
                        crate::store::SettingsSection::Permissions,
                    )?;
                } else if normalized == "plan" {
                    if !store.conversation().plan_mode_enabled().get_untracked() {
                        self.toggle_plan_mode(window_id, cx)?;
                    }
                } else if matches!(
                    normalized.as_str(),
                    "ask" | "full" | "auto" | "auto_edit" | "read_only" | "readonly" | "bypass"
                ) {
                    self.set_task_permission_mode(window_id, cx, &normalized)?;
                } else {
                    self.show_toast(
                        store,
                        "warning",
                        "可用执行模式：ask、full、plan、read_only、bypass",
                    );
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::Model(query) => {
                let needle = query.trim().to_ascii_lowercase();
                if needle.is_empty() {
                    self.select_settings_section(
                        window_id,
                        cx,
                        crate::store::SettingsSection::Providers,
                    )?;
                    return Ok(true);
                }
                if needle == "default" || needle == "reset" || needle == "clear" {
                    return self
                        .set_task_model_override(window_id, cx, None, None)
                        .map(|_| true);
                }
                let matched_from_providers = store
                    .settings()
                    .providers()
                    .get_untracked()
                    .into_iter()
                    .find(|p| {
                        p.model.to_ascii_lowercase().contains(&needle)
                            || p.id.to_ascii_lowercase().contains(&needle)
                            || p.label.to_ascii_lowercase().contains(&needle)
                    })
                    .map(|p| (Some(p.id), Some(p.model)));
                let matched_from_catalog = if matched_from_providers.is_none() {
                    store
                        .conversation()
                        .provider_models()
                        .get_untracked()
                        .into_iter()
                        .find_map(|(pid, models)| {
                            models
                                .into_iter()
                                .find(|m| m.to_ascii_lowercase().contains(&needle))
                                .map(|m| (Some(pid), Some(m)))
                        })
                } else {
                    None
                };
                if let Some((pid, model)) = matched_from_providers.or(matched_from_catalog) {
                    self.set_task_model_override(window_id, cx, pid, model)?;
                } else {
                    self.show_toast(store, "warning", format!("未找到匹配模型：{query}"));
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::Skill { name, args } => {
                if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
                    let harness = self.harness_arc();
                    let raw_owned = raw_command.to_owned();
                    std::thread::spawn(move || {
                        let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                        let prompt = if let Ok(Some(invocation)) =
                            guard.resolve_slash_skill(&raw_owned)
                        {
                            Some(invocation.expanded_prompt)
                        } else if let Some(skill) = skills.into_iter().find(|s| s.name == name) {
                            let instructions =
                                std::fs::read_to_string(&skill.path).unwrap_or_default();
                            Some(if args.is_empty() {
                                format!(
                                    "请遵循技能 `{name}` 的指令执行当前任务。\n\n{instructions}"
                                )
                            } else {
                                format!(
                                    "请遵循技能 `{name}` 的指令执行以下需求：{args}\n\n{instructions}"
                                )
                            })
                        } else {
                            None
                        };
                        drop(guard);
                        if let Some(prompt) = prompt {
                            dispatch_ctx.dispatch(
                                ConversationMsg::SkillPromptLoaded {
                                    skill_name: name,
                                    prompt,
                                }
                                .into(),
                            );
                        }
                    });
                    return Ok(true);
                }
                let prompt = if let Ok(Some(invocation)) =
                    self.harness_read().resolve_slash_skill(raw_command)
                {
                    invocation.expanded_prompt
                } else if let Some(skill) = skills.into_iter().find(|s| s.name == name) {
                    let instructions = std::fs::read_to_string(&skill.path).unwrap_or_default();
                    if args.is_empty() {
                        format!("请遵循技能 `{name}` 的指令执行当前任务。\n\n{instructions}")
                    } else {
                        format!("请遵循技能 `{name}` 的指令执行以下需求：{args}\n\n{instructions}")
                    }
                } else {
                    return Ok(false);
                };
                if let Some(ctx) = context {
                    self.start_async_submit_prompt(window_id, cx, ctx, Some(prompt), false)?;
                } else {
                    self.set_active_draft_prompt(window_id, cx, prompt);
                    self.show_toast(store, "info", format!("已载入技能 `{name}`"));
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::McpPrompt { server, name, args } => {
                let args_val =
                    (!args.trim().is_empty()).then(|| serde_json::json!({ "input": args.trim() }));
                if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
                    let harness = self.harness_arc();
                    let label = format!("mcp:{server}:{name}");
                    std::thread::spawn(move || {
                        let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                        let loaded = guard.get_mcp_prompt(&server, &name, args_val);
                        drop(guard);
                        if let Ok(val) = loaded {
                            let prompt = crate::composer::format_mcp_prompt_value(&val, &label);
                            dispatch_ctx.dispatch(
                                ConversationMsg::SkillPromptLoaded {
                                    skill_name: label,
                                    prompt,
                                }
                                .into(),
                            );
                        }
                    });
                    return Ok(true);
                }
                let val = self
                    .harness_read()
                    .get_mcp_prompt(&server, &name, args_val)?;
                let prompt =
                    crate::composer::format_mcp_prompt_value(&val, &format!("mcp:{server}:{name}"));
                if let Some(ctx) = context {
                    self.start_async_submit_prompt(window_id, cx, ctx, Some(prompt), false)?;
                } else {
                    self.set_active_draft_prompt(window_id, cx, prompt);
                    self.show_toast(store, "info", format!("已载入 MCP 提示 `{server}:{name}`"));
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
        }
    }

    pub fn is_command_palette_active(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? else {
            return Ok(false);
        };
        let palette_id = session.command_palette.stable_id();
        Ok(session.store.shell().command_palette_open().get_untracked()
            && cx
                .world()
                .overlay_host(overlay_id)
                .is_some_and(|state| state.active == Some(palette_id)))
    }

    pub(crate) fn build_command_palette_items(
        &self,
        window_id: WindowId,
        cx: &AppContext,
        query: &str,
    ) -> Vec<nana_ui::runtime::CommandPaletteItem> {
        let key_ctx = self.key_context_for_palette(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Vec::new();
        };
        let mut items = session
            .registry
            .palette_items(query, &key_ctx, Some(&session.keymap));
        let store = session.store;
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|token| token.to_lowercase())
            .collect();
        let matches_query = |haystack: &str| {
            if tokens.is_empty() {
                return true;
            }
            let lower = haystack.to_lowercase();
            tokens.iter().all(|tok| lower.contains(tok.as_str()))
        };

        let active_project_id = store.shell().active_project_id().get_untracked();
        let active_task_id = store.shell().active_task_id().get_untracked();
        let projects = store.shell().projects().get_untracked();
        let tasks = store.shell().tasks().get_untracked();
        let providers = store.settings().providers().get_untracked();
        let profiles = store.conversation().custom_profiles().get_untracked();
        let archived_ids = store.shell().archived_task_ids().get_untracked();

        let project_limit = if tokens.is_empty() { 4 } else { 12 };
        let mut added_projects = 0usize;
        for project in &projects {
            let haystack = format!("项目 project {} {}", project.name, project.workspace_path);
            if !matches_query(&haystack) {
                continue;
            }
            let label = if project.id == active_project_id {
                format!("{}（当前）", project.name)
            } else {
                project.name.clone()
            };
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.project:{}", project.id)),
                    label,
                )
                .category("项目"),
            );
            added_projects += 1;
            if added_projects >= project_limit {
                break;
            }
        }

        let task_limit = if tokens.is_empty() { 5 } else { 15 };
        let mut added_tasks = 0usize;
        for task in &tasks {
            let is_archived = archived_ids.iter().any(|id| id == &task.id);
            if tokens.is_empty() && is_archived {
                continue;
            }
            let project_name = projects
                .iter()
                .find(|p| p.id == task.project_id)
                .map(|p| p.name.as_str())
                .unwrap_or("");
            let haystack = format!("任务 会话 task {} {}", task.title, project_name);
            if !matches_query(&haystack) {
                continue;
            }
            let mut label = if project_name.is_empty() {
                task.title.clone()
            } else {
                format!("{} · {}", task.title, project_name)
            };
            if task.id == active_task_id {
                label.push_str("（当前）");
            } else if is_archived {
                label.push_str("（已归档）");
            }
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.task:{}", task.id)),
                    label,
                )
                .category("任务"),
            );
            added_tasks += 1;
            if added_tasks >= task_limit {
                break;
            }
        }

        let provider_limit = if tokens.is_empty() { 4 } else { 12 };
        let mut added_providers = 0usize;
        for provider in &providers {
            let haystack = format!(
                "模型 provider model {} {} {}",
                provider.label, provider.model, provider.id
            );
            if !matches_query(&haystack) {
                continue;
            }
            let mut label = format!("{} · {}", provider.label, provider.model);
            if provider.is_default {
                label.push_str("（默认）");
            }
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.provider:{}", provider.id)),
                    label,
                )
                .category("模型"),
            );
            added_providers += 1;
            if added_providers >= provider_limit {
                break;
            }
        }

        let profile_limit = if tokens.is_empty() { 4 } else { 10 };
        let mut added_profiles = 0usize;
        for profile in &profiles {
            let base_label = crate::store::mode_label_zh(&profile.base_mode);
            let haystack = format!(
                "配置 profile {} {} {} {}",
                profile.name, profile.base_mode, base_label, profile.model_id
            );
            if !matches_query(&haystack) {
                continue;
            }
            let mut label = format!("{}（{}）", profile.name, base_label);
            if profile.is_active {
                label.push_str("（当前）");
            }
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.profile:{}", profile.name)),
                    label,
                )
                .category("配置"),
            );
            added_profiles += 1;
            if added_profiles >= profile_limit {
                break;
            }
        }

        let workspace_files = session.store.tools().workspace_files().get_untracked();
        let file_limit = if tokens.is_empty() { 6 } else { 16 };
        let mut added_files = 0usize;
        for entry in workspace_files {
            if entry.is_dir {
                continue;
            }
            let haystack = format!("文件 file {}", entry.path);
            if !matches_query(&haystack) {
                continue;
            }
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.file:{}", entry.path)),
                    entry.path,
                )
                .category("文件"),
            );
            added_files += 1;
            if added_files >= file_limit {
                break;
            }
        }

        items
    }

    pub fn open_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let items = self.build_command_palette_items(window_id, cx, "");
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        if session.store.shell().confirm_open().get_untracked()
            || self.pending_confirm_action.is_some()
        {
            return Ok(false);
        }
        let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? else {
            return Ok(false);
        };
        cx.update_component(session.command_palette, |palette, _| {
            palette.items = items;
            palette.filtered_items = true;
            palette.state = TextInputState::new("");
            palette.selected = 0;
        })?;
        let opened = cx.activate_overlay(
            Entity::<OverlayHost>::from_stable_id(overlay_id),
            session.command_palette,
        )?;
        session.store.shell().command_palette_open().set(true);
        cx.flush_reactive()?;
        Ok(opened)
    }

    pub fn close_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let palette_id = session.command_palette.stable_id();
        let dismissed = if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(palette_id) {
                cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id))?
            } else {
                false
            }
        } else {
            false
        };
        if session.store.shell().command_palette_open().get_untracked() {
            session.store.shell().command_palette_open().set(false);
        }
        cx.flush_reactive()?;
        Ok(dismissed)
    }

    pub fn toggle_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        if self.is_command_palette_active(window_id, cx)? {
            self.close_command_palette(window_id, cx)
        } else {
            self.open_command_palette(window_id, cx)
        }
    }

    pub fn search_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        query: &str,
    ) -> Result<(), DesktopError> {
        let items = self.build_command_palette_items(window_id, cx, query);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        cx.update_component(session.command_palette, |palette, _| {
            palette.items = items;
            palette.selected = 0;
        })?;
        Ok(())
    }

    pub fn select_command_palette_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        action: &ActionId,
    ) -> Result<(), DesktopError> {
        self.close_command_palette(window_id, cx)?;
        let Some(normalized) = action.normalized() else {
            return Ok(());
        };
        let raw = normalized.as_str();
        if let Some(project_id) = raw.strip_prefix("jump.project:") {
            if let Some(session) = self.windows.get(&window_id)
                && session
                    .store
                    .shell()
                    .active_tab()
                    .get_untracked()
                    .is_full_page()
            {
                session
                    .store
                    .shell()
                    .active_tab()
                    .set(WorkbenchTab::Conversation);
            }
            return self.select_project(window_id, cx, project_id);
        }
        if let Some(task_id) = raw.strip_prefix("jump.task:") {
            if let Some(session) = self.windows.get(&window_id)
                && session
                    .store
                    .shell()
                    .active_tab()
                    .get_untracked()
                    .is_full_page()
            {
                session
                    .store
                    .shell()
                    .active_tab()
                    .set(WorkbenchTab::Conversation);
            }
            return self.select_task(window_id, cx, task_id);
        }
        if let Some(provider_id) = raw.strip_prefix("jump.provider:") {
            return self.set_default_provider(window_id, cx, provider_id);
        }
        if let Some(profile_name) = raw.strip_prefix("jump.profile:") {
            return self.activate_custom_profile_action(window_id, cx, profile_name);
        }
        if let Some(file_path) = raw.strip_prefix("jump.file:") {
            let file_path = file_path.to_owned();
            if let Some(session) = self.windows.get(&window_id)
                && session
                    .store
                    .shell()
                    .active_tab()
                    .get_untracked()
                    .is_full_page()
            {
                session
                    .store
                    .shell()
                    .active_tab()
                    .set(WorkbenchTab::Conversation);
            }
            self.open_activity_detail(window_id, cx, WorkbenchTab::Files, None)?;
            return self.select_workspace_file_with_ctx(window_id, cx, context, &file_path);
        }

        let key_ctx = self.key_context_for_window(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if !session.registry.is_available(&normalized, &key_ctx) {
            return Ok(());
        }
        if normalized.as_str() == ACTION_OPEN_PROJECT
            && let Some(ctx) = context
        {
            ctx.dispatch(ShellMsg::PickProjectFolder.into());
            return Ok(());
        }
        self.dispatch_window_action(window_id, cx, &normalized)
    }

    pub fn handle_key_shortcut(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        key: &KeyInput,
        prevent_default: bool,
    ) -> Result<bool, DesktopError> {
        if key.state != KeyState::Pressed || key.repeat {
            return Ok(false);
        }
        let logical = key.logical.0.as_ref();

        let primary = (key.modifiers.control || key.modifiers.meta) && !key.modifiers.alt;
        let lower = logical.to_ascii_lowercase();
        let modal_open = self.windows.get(&window_id).is_some_and(|s| {
            s.store.shell().confirm_open().get_untracked()
                || s.store.shell().command_palette_open().get_untracked()
                || s.store.tools().browser_image_preview_open().get_untracked()
                || s.store
                    .conversation()
                    .markdown_lightbox_open()
                    .get_untracked()
                || s.store
                    .conversation()
                    .artifact_preview_open()
                    .get_untracked()
                || s.store
                    .conversation()
                    .checkpoint_restore_open()
                    .get_untracked()
                || s.store
                    .tools()
                    .subagent_worktree_diff_open()
                    .get_untracked()
        }) || self.is_command_palette_active(window_id, cx)?;

        if primary && !key.modifiers.shift && lower == "v" && !modal_open {
            let can_paste_composer = self.windows.get(&window_id).is_some_and(|s| {
                let shell = s.store.shell();
                if shell.active_tab().get_untracked().is_full_page()
                    || !shell.renaming_project_id().get_untracked().is_empty()
                    || !shell.renaming_task_id().get_untracked().is_empty()
                {
                    return false;
                }
                let doc_ctx = cx.document_key_context(s.document, KeyContext::new(["workbench"]));
                if doc_ctx.contains(CONTEXT_SURFACE_INPUT) {
                    return false;
                }
                if doc_ctx.contains(CONTEXT_TEXT_INPUT) {
                    let composer_node = s
                        .targets
                        .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT);
                    let focused = cx.world().focused(s.document);
                    match (composer_node, focused) {
                        (Some(comp), Some(foc)) => is_same_or_descendant(cx.world(), foc, comp),
                        _ => false,
                    }
                } else {
                    true
                }
            });
            if can_paste_composer
                && self.try_paste_clipboard_attachments_for_shortcut(window_id, cx, context)?
            {
                return Ok(true);
            }
            if prevent_default {
                return Ok(false);
            }
        }

        if prevent_default {
            return Ok(false);
        }

        if primary
            && ((!key.modifiers.shift && matches!(lower.as_str(), "k" | "p"))
                || (key.modifiers.shift && lower == "p"))
        {
            return self.toggle_command_palette(window_id, cx);
        }

        if logical == "Escape" {
            if self.is_command_palette_active(window_id, cx)? {
                return self.close_command_palette(window_id, cx);
            }
            if self.windows.get(&window_id).is_some_and(|s| {
                s.store
                    .conversation()
                    .markdown_lightbox_open()
                    .get_untracked()
            }) {
                self.close_markdown_lightbox(window_id, cx)?;
                return Ok(true);
            }
            if self
                .windows
                .get(&window_id)
                .is_some_and(|s| s.store.tools().browser_image_preview_open().get_untracked())
            {
                return self.close_browser_image_preview(window_id, cx);
            }
            if self.windows.get(&window_id).is_some_and(|s| {
                s.store
                    .conversation()
                    .artifact_preview_open()
                    .get_untracked()
            }) {
                self.close_artifact_preview(window_id, cx)?;
                return Ok(true);
            }
            if self.windows.get(&window_id).is_some_and(|s| {
                s.store
                    .conversation()
                    .checkpoint_restore_open()
                    .get_untracked()
            }) {
                self.close_checkpoint_restore_dialog(window_id, cx)?;
                return Ok(true);
            }
            if self.windows.get(&window_id).is_some_and(|s| {
                s.store
                    .tools()
                    .subagent_worktree_diff_open()
                    .get_untracked()
            }) {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .subagent_worktree_diff_open()
                        .set(false);
                    cx.flush_reactive()?;
                }
                return Ok(true);
            }
            let Some(session) = self.windows.get(&window_id) else {
                return Ok(false);
            };
            let store = session.store;
            if store.shell().confirm_open().get_untracked() {
                return Ok(false);
            }
            if !store
                .shell()
                .renaming_project_id()
                .get_untracked()
                .is_empty()
                || !store.shell().renaming_task_id().get_untracked().is_empty()
            {
                self.cancel_rename(window_id, cx)?;
                return Ok(true);
            }
            if store.conversation().search_open().get_untracked() {
                self.close_conversation_search(window_id, cx)?;
                return Ok(true);
            }
            if store
                .conversation()
                .editing_user_turn_index()
                .get_untracked()
                .is_some()
            {
                self.cancel_edit_user_message(window_id, cx)?;
                return Ok(true);
            }
            let active_task = store.shell().active_task_id().get_untracked();
            if has_blocking_interaction_untracked(store) && !modal_open {
                if let Some(approval) = store.conversation().approvals().get_untracked().first() {
                    let reason = store
                        .conversation()
                        .approval_rejection_reasons()
                        .get_untracked()
                        .get(&approval.action_id)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    let resolution = crate::app::ApprovalResolution {
                        session_id: approval.session_id.clone(),
                        turn_id: approval.turn_id.clone(),
                        action_id: approval.action_id.clone(),
                        version: approval.version,
                        approved: false,
                    };
                    if let Some(ctx) = context {
                        self.start_async_approval_with_reason(
                            window_id, cx, ctx, resolution, reason,
                        )?;
                    } else {
                        self.resolve_approval_with_reason(window_id, cx, resolution, reason)?;
                    }
                    return Ok(true);
                }
                if let Some(ask) = store
                    .conversation()
                    .pending_ask_users()
                    .get_untracked()
                    .first()
                    && let Some(ctx) = context
                {
                    self.start_async_cancel_interaction(window_id, cx, ctx, &ask.interaction_id)?;
                    return Ok(true);
                }
                if let Some(plan) = store
                    .conversation()
                    .pending_plan_reviews()
                    .get_untracked()
                    .first()
                    && let Some(ctx) = context
                {
                    self.start_async_cancel_interaction(window_id, cx, ctx, &plan.interaction_id)?;
                    return Ok(true);
                }
            }
            let active_task_generating = Self::is_task_generating(store, &active_task);
            if !active_task_generating {
                if store.shell().active_tab().get_untracked() == WorkbenchTab::Settings {
                    self.select_tab(window_id, cx, WorkbenchTab::Conversation)?;
                    return Ok(true);
                }
                if store.shell().toast_visible().get_untracked() {
                    self.dismiss_toast(window_id, cx)?;
                    return Ok(true);
                }
                return Ok(false);
            }
        }

        let surface_input_focused = self.windows.get(&window_id).is_some_and(|s| {
            cx.document_key_context(s.document, KeyContext::new(["workbench"]))
                .contains(CONTEXT_SURFACE_INPUT)
        });
        let text_input_focused = self.windows.get(&window_id).is_some_and(|s| {
            cx.document_key_context(s.document, KeyContext::new(["workbench"]))
                .contains(CONTEXT_TEXT_INPUT)
        });

        if !modal_open
            && let Some(store) = self.windows.get(&window_id).map(|s| s.store)
            && has_blocking_interaction_untracked(store)
        {
            if primary && !key.modifiers.shift && !key.modifiers.alt && logical == "Enter" {
                if let Some(approval) = store.conversation().approvals().get_untracked().first() {
                    let resolution = crate::app::ApprovalResolution {
                        session_id: approval.session_id.clone(),
                        turn_id: approval.turn_id.clone(),
                        action_id: approval.action_id.clone(),
                        version: approval.version,
                        approved: true,
                    };
                    if let Some(ctx) = context {
                        self.start_async_approval_with_reason(
                            window_id, cx, ctx, resolution, None,
                        )?;
                    } else {
                        self.resolve_approval_with_reason(window_id, cx, resolution, None)?;
                    }
                    return Ok(true);
                }
                if let Some(plan) = store
                    .conversation()
                    .pending_plan_reviews()
                    .get_untracked()
                    .first()
                    && let Some(ctx) = context
                {
                    self.start_async_approve_plan(window_id, cx, ctx, &plan.interaction_id)?;
                    return Ok(true);
                }
                if let Some(ask) = store
                    .conversation()
                    .pending_ask_users()
                    .get_untracked()
                    .first()
                {
                    let selected = store.conversation().ask_user_selected().get_untracked();
                    let free_texts = store.conversation().ask_user_free_texts().get_untracked();
                    let ready = !ask.questions.is_empty()
                        && ask.questions.iter().all(|q| {
                            let opt_prefix = format!("{}::{}::", ask.interaction_id, q.id);
                            let has_opt = selected.iter().any(|s| s.starts_with(&opt_prefix));
                            let free_key = format!("{}::{}", ask.interaction_id, q.id);
                            let has_free = q.allow_free_text
                                && free_texts
                                    .get(&free_key)
                                    .is_some_and(|v| !v.trim().is_empty());
                            has_opt || has_free
                        });
                    if ready && let Some(ctx) = context {
                        self.start_async_submit_ask_user(window_id, cx, ctx, &ask.interaction_id)?;
                        return Ok(true);
                    }
                }
            }
            if !primary
                && !key.modifiers.alt
                && !key.modifiers.shift
                && !surface_input_focused
                && !text_input_focused
                && logical.len() == 1
                && let Some(ch) = logical.chars().next()
                && ('1'..='9').contains(&ch)
                && let Some(ask) = store
                    .conversation()
                    .pending_ask_users()
                    .get_untracked()
                    .first()
                && let Some(q) = ask.questions.iter().find(|q| !q.options.is_empty())
            {
                let idx = (ch as u8 - b'1') as usize;
                if let Some(opt) = q.options.get(idx) {
                    self.toggle_ask_user_option(
                        window_id,
                        cx,
                        &ask.interaction_id,
                        &q.id,
                        &opt.value,
                        q.multi_select,
                    )?;
                    return Ok(true);
                }
            }
        }

        if !modal_open
            && !surface_input_focused
            && !primary
            && !key.modifiers.alt
            && key.modifiers.shift
            && logical == "Tab"
        {
            self.cycle_composer_mode_or_plan(window_id, cx)?;
            return Ok(true);
        }

        if !modal_open && primary && !key.modifiers.alt && !key.modifiers.shift {
            let panel = match lower.as_str() {
                "1" => Some(WorkbenchTab::Diff),
                "2" => Some(WorkbenchTab::Files),
                "3" => Some(WorkbenchTab::Terminal),
                "4" => Some(WorkbenchTab::Subagents),
                "5" => Some(WorkbenchTab::Browser),
                _ => None,
            };
            if let Some(tab) = panel {
                self.toggle_right_panel(window_id, cx, tab)?;
                return Ok(true);
            }
        }

        if !modal_open && primary && !key.modifiers.alt {
            let next_zoom = match logical {
                "=" | "+" => Some(((self.content_zoom + 0.1) * 10.0).round() / 10.0),
                "-" if !key.modifiers.shift => {
                    Some(((self.content_zoom - 0.1) * 10.0).round() / 10.0)
                }
                "0" if !key.modifiers.shift => Some(1.0),
                _ => None,
            };
            if let Some(zoom) = next_zoom.map(|z| z.clamp(0.5, 2.0)) {
                self.content_zoom = zoom;
                self.pending_window_commands
                    .push(WindowCommand::SetContentZoom {
                        id: window_id,
                        zoom,
                    });
                return Ok(true);
            }
        }

        if !modal_open
            && !primary
            && !key.modifiers.alt
            && logical == "Enter"
            && key.modifiers.shift
        {
            let search_focused = self.windows.get(&window_id).is_some_and(|s| {
                s.store.conversation().search_open().get_untracked()
                    && s.targets
                        .mounted_node_id(cx.world(), crate::target_ids::CONVERSATION_SEARCH_INPUT)
                        .zip(cx.world().focused(s.document))
                        .is_some_and(|(search_node, foc)| {
                            is_same_or_descendant(cx.world(), foc, search_node)
                        })
            });
            if search_focused {
                self.step_conversation_search_match(window_id, cx, -1)?;
                return Ok(true);
            }
        }

        if !modal_open
            && !primary
            && !key.modifiers.alt
            && !key.modifiers.shift
            && matches!(logical, "ArrowUp" | "ArrowDown")
        {
            let composer_focused = self.windows.get(&window_id).is_some_and(|s| {
                s.targets
                    .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
                    .zip(cx.world().focused(s.document))
                    .is_some_and(|(comp, foc)| is_same_or_descendant(cx.world(), foc, comp))
            });
            if composer_focused
                && self.try_navigate_prompt_history(window_id, cx, logical == "ArrowUp")?
            {
                return Ok(true);
            }
        }

        let key_ctx = self.key_context_for_window(window_id, cx);
        if let Some(stroke) = CapturedStroke::from_canonical(key) {
            let matched = {
                let Some(session) = self.windows.get_mut(&window_id) else {
                    return Ok(false);
                };
                session.keymap.resolve(
                    &mut session.keymap_state,
                    stroke,
                    &key_ctx,
                    &session.registry,
                )
            };
            match matched {
                KeymapMatch::Dispatch(action) => {
                    self.dispatch_window_action(window_id, cx, &action)?;
                    return Ok(true);
                }
                KeymapMatch::Pending => return Ok(true),
                KeymapMatch::NoMatch => {}
            }
        }

        if primary && !modal_open && lower == "s" {
            let dirty_file = self.windows.get(&window_id).is_some_and(|s| {
                let active_tab = s.store.shell().active_tab().get_untracked();
                let files_visible = active_tab == WorkbenchTab::Files
                    || (!active_tab.is_full_page()
                        && s.store.shell().inspector_visible().get_untracked()
                        && normalize_right_panel(
                            s.store.shell().active_right_panel().get_untracked(),
                        ) == WorkbenchTab::Files);
                files_visible
                    && !s
                        .store
                        .tools()
                        .selected_file_path()
                        .get_untracked()
                        .is_empty()
                    && s.store.tools().selected_file_dirty().get_untracked()
                    && !s.store.tools().selected_file_readonly().get_untracked()
            });
            if dirty_file {
                self.save_workspace_file(window_id, cx, context)?;
                return Ok(true);
            }
        }

        Ok(false)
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
        let active_task_id = store.shell().active_task_id().get_untracked();
        let mut reprojected = false;
        if !active_task_id.is_empty()
            && let Ok(task_id) = TaskId::new(&active_task_id)
            && let (Ok(messages), Ok(trajectory)) = {
                let guard = self.harness_read();
                (
                    guard.task_messages(&task_id),
                    guard.task_trajectory(&task_id),
                )
            }
        {
            let mut next = timeline_entries_from_harness(
                &messages,
                Some(&trajectory),
                &self.expanded_timeline_ids,
            );
            let checkpoint_pairs: Vec<(String, usize)> = self
                .active_task_checkpoints
                .iter()
                .map(|cp| (cp.turn_id.clone(), cp.files.len()))
                .collect();
            attach_checkpoints_to_timeline(&mut next, &checkpoint_pairs);
            if !next.is_empty()
                || store
                    .conversation()
                    .timeline_entries()
                    .get_untracked()
                    .is_empty()
            {
                if store.conversation().timeline_entries().get_untracked() != next {
                    store.conversation().timeline_entries().set(next);
                }
                reprojected = true;
            }
        }
        if !reprojected {
            let mut entries = store.conversation().timeline_entries().get_untracked();
            for entry in &mut entries {
                if entry.id == row_id && entry.can_expand {
                    entry.expanded = self.expanded_timeline_ids.contains(row_id);
                }
            }
            store.conversation().timeline_entries().set(entries);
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
            .conversation()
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
        let existing = store.conversation().draft_prompt().get_untracked();
        let next = if existing.trim().is_empty() {
            format!("{quoted}\n\n")
        } else if existing.ends_with('\n') {
            format!("{existing}\n{quoted}\n\n")
        } else {
            format!("{existing}\n\n{quoted}\n\n")
        };
        self.set_active_draft_prompt(window_id, cx, next);
        self.show_toast(store, "info", "已引用到输入框");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        self.focus_composer(window_id, cx);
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
            .conversation()
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };
        let text = entry.copy_text();
        if !text.trim().is_empty() {
            let _ = crate::clipboard::write_text(&text);
        }
        self.show_toast(store, "info", "已复制到剪贴板");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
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
            .conversation()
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
            TimelineRole::Step(StepKind::Edit | StepKind::FileChange | StepKind::Read) => store
                .tools()
                .diff_files()
                .get_untracked()
                .into_iter()
                .map(|file| file.path)
                .chain(
                    store
                        .tools()
                        .git_entries()
                        .get_untracked()
                        .into_iter()
                        .map(|entry| entry.path),
                )
                .chain(
                    store
                        .tools()
                        .workspace_files()
                        .get_untracked()
                        .into_iter()
                        .filter(|entry| !entry.is_dir)
                        .map(|entry| entry.path),
                )
                .find(|path| !path.is_empty() && haystack.contains(path.as_str())),
            TimelineRole::Step(StepKind::Search) => {
                let query_or_file = store
                    .tools()
                    .workspace_files()
                    .get_untracked()
                    .into_iter()
                    .filter(|entry| !entry.is_dir)
                    .map(|entry| entry.path)
                    .find(|path| !path.is_empty() && haystack.contains(path.as_str()));
                if query_or_file.is_none() {
                    let candidate_query = entry.detail.trim();
                    if !candidate_query.is_empty() {
                        store
                            .tools()
                            .workspace_search_query()
                            .set(candidate_query.to_owned());
                    }
                }
                query_or_file
            }
            TimelineRole::Step(StepKind::Run) => {
                let records = store.tools().terminal_records().get_untracked();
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
                let subagents = store.tools().subagents().get_untracked();
                subagents
                    .iter()
                    .find(|node| {
                        !node.subagent_id.is_empty() && haystack.contains(node.subagent_id.as_str())
                    })
                    .or_else(|| subagents.last())
                    .map(|node| node.subagent_id.clone())
            }
            TimelineRole::Step(StepKind::Web) => {
                let tabs = store.tools().browser_tabs().get_untracked();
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

        if entry.role() == TimelineRole::Step(StepKind::Read)
            && let Some(ref rel_path) = focus_id
        {
            self.open_activity_detail(window_id, cx, WorkbenchTab::Files, Some(rel_path.clone()))?;
            return self.select_workspace_file_with_ctx(window_id, cx, None, rel_path);
        }
        if entry.role() == TimelineRole::Step(StepKind::Search) && focus_id.is_none() {
            store
                .tools()
                .files_sidebar_mode()
                .set(String::from("search"));
        }

        self.open_activity_detail(window_id, cx, target_tab, focus_id)
    }

    pub fn apply_launch_request(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        mut request: lilia_platform::launcher::LaunchRequest,
    ) -> Result<(), DesktopError> {
        if request.is_empty() {
            return Ok(());
        }
        if let Some(mode_name) = request.mode.take() {
            let mode = match mode_name.trim().to_ascii_lowercase().as_str() {
                "standard" => Some(LiliaMode::Standard),
                "code" => Some(LiliaMode::Code),
                "minimal" => Some(LiliaMode::Minimal),
                "creator" => Some(LiliaMode::Creator),
                _ => None,
            };
            if let Some(mode) = mode {
                let action_id = ActionId::new(crate::actions::action_id_for_mode(mode));
                self.dispatch_window_action(window_id, cx, &action_id)?;
            }
        }
        let request_prompt = request.prompt.take();
        if let Some(project_path) = request.project_path.take() {
            let path_str = project_path.to_string_lossy().into_owned();
            // Chain `--new-task` and `--prompt` after project open finishes so the task binds to the opened project.
            let pending_title = request.new_task_title.take();
            self.open_project_folder_with_new_task(
                window_id,
                cx,
                &path_str,
                pending_title,
                request_prompt,
            )?;
        } else {
            if let Some(title) = request.new_task_title.take() {
                let trimmed = title.trim();
                if !trimmed.is_empty()
                    && let Some(session) = self.windows.get(&window_id)
                {
                    let current_project = session.store.shell().active_project_id().get_untracked();
                    self.create_launch_task_in_project(window_id, cx, &current_project, trimmed)?;
                }
            }
            if let Some(prompt) = request_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.pending_cli_prompts.push_back(prompt.to_owned());
            }
        }
        if let Some(import_path) = request.import_legacy_path.take()
            && let Some(session) = self.windows.get(&window_id)
        {
            let store = session.store;
            let path_str = import_path.to_string_lossy().into_owned();
            store.settings().draft_legacy_db_path().set(path_str);
            store
                .settings()
                .advanced_subtab()
                .set(String::from("data_import"));
            self.select_settings_section(window_id, cx, SettingsSection::Advanced)?;
            if import_path.exists() {
                let _ = self.preview_legacy_import_action(window_id, cx);
            } else {
                let msg = format!("指定的旧数据路径不存在：{}", import_path.display());
                self.show_toast(store, "warning", msg);
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
            }
        }
        let queued_prompts = crate::app::take_cli_prompts(self.harness_read().paths().home());
        for prompt in queued_prompts {
            self.pending_cli_prompts.push_back(prompt);
        }
        if !self.pending_cli_prompts.is_empty() {
            if self.dispatch_context_for(window_id, None).is_some() {
                if let Some(first) = self.pending_cli_prompts.front().cloned() {
                    self.apply_pending_cli_prompt(window_id, cx, None, &first)?;
                }
            } else {
                while let Some(next_cli) = self.pending_cli_prompts.front().cloned() {
                    let has_provider = self.harness_read().has_registered_provider();
                    self.apply_pending_cli_prompt(window_id, cx, None, &next_cli)?;
                    if !has_provider {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn create_bound_task(
        &self,
        preferred_project_id: &str,
    ) -> Result<(String, String, String, bool), DesktopError> {
        let project = self.resolve_existing_project(preferred_project_id)?;
        let seq = self.next_task_seq.fetch_add(1, Ordering::Relaxed);
        let title = format!("Task #{seq}");
        let created_task = self
            .harness_read()
            .create_task(project.as_ref().map(|p| &p.id), &title)?;
        let _ = self.harness_read().ensure_task_session(&created_task.id)?;
        Ok((
            project
                .as_ref()
                .map(|p| p.id.as_str().to_owned())
                .unwrap_or_default(),
            created_task.id.as_str().to_owned(),
            title,
            false,
        ))
    }

    fn resolve_existing_project(
        &self,
        preferred_project_id: &str,
    ) -> Result<Option<Project>, DesktopError> {
        let trimmed = preferred_project_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let projects = self.harness_read().list_projects()?;
        Ok(projects
            .into_iter()
            .find(|project| project.id.as_str() == trimmed))
    }

    pub(super) fn build_initial_store_inner(
        &self,
        defer_heavy_io: bool,
    ) -> Result<WorkbenchStore, DesktopError> {
        let guard = self.harness_read();
        let projects = guard.list_projects()?;
        let tasks = guard.list_tasks()?;
        let layout_prefs = self.persistence.layout_prefs();
        let preferred_project = (!layout_prefs.active_project_id.is_empty())
            .then_some(layout_prefs.active_project_id.as_str());
        let preferred_task = (!layout_prefs.active_task_id.is_empty())
            .then_some(layout_prefs.active_task_id.as_str());
        let ResolvedSelection {
            project_id: active_project_id,
            task_id: active_task_id,
            messages,
            trajectory_view,
            subagents,
        } = resolve_selection_with_harness(
            &guard,
            &projects,
            &tasks,
            preferred_project,
            preferred_task,
        )?;
        let provider_ready = guard.has_registered_provider();
        let mut initial = WorkbenchStore::from_persisted(
            guard.active_mode(),
            &projects,
            &tasks,
            active_project_id.clone(),
            active_task_id.clone(),
            &messages,
            trajectory_view.as_ref(),
            provider_ready,
        );
        initial.shell.providers_initialized = !defer_heavy_io;
        initial.shell.theme_name = appearance_name(self.appearance).to_owned();
        initial.shell.theme_preference = self.theme_preference.as_str().to_owned();
        initial.shell.appearance_settings = self.appearance_settings;
        initial.shell.sidebar_visible = layout_prefs.sidebar_visible;
        initial.shell.inspector_visible = layout_prefs.inspector_visible;
        initial.shell.diff_split_layout = layout_prefs.diff_split_layout;
        if let Some(panel) = parse_right_panel(&layout_prefs.active_right_panel) {
            initial.shell.active_right_panel = panel;
        }
        if let Some(width_px) = layout_prefs.inspector_width_px {
            let clamped = (width_px as f32)
                .clamp(INSPECTOR_MIN_WIDTH_PX, INSPECTOR_MAX_WIDTH_PX)
                .round() as u32;
            initial.shell.inspector_width_px = clamped;
            initial.shell.inspector_user_resized = true;
            let sidebar_w = if initial.shell.sidebar_visible {
                (initial.shell.sidebar_width_px as f32)
                    .clamp(SIDEBAR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX)
            } else {
                0.0
            };
            let avail = (self.viewport_width_px - sidebar_w).max(600.0);
            let ratio = ((avail - clamped as f32) / avail).clamp(0.2, 0.8);
            set_top_horizontal_split_ratio(&mut initial.shell.dock_root, ratio);
        }
        if initial.shell.inspector_visible {
            let panel = normalize_right_panel(initial.shell.active_right_panel);
            if let Some(dock_id) = dock_id_for_tab(panel) {
                initial.shell.dock_hidden.retain(|id| id != dock_id);
                activate_dock_tab(&mut initial.shell.dock_root, dock_id);
            }
            if panel == WorkbenchTab::Terminal {
                initial.tools.right_terminal_dock_open = true;
            }
        }
        if let Some(width_px) = layout_prefs.sidebar_width_px {
            let clamped = (width_px as f32)
                .clamp(
                    crate::view::SIDEBAR_MIN_WIDTH_PX,
                    crate::view::SIDEBAR_MAX_WIDTH_PX,
                )
                .round() as u32;
            initial.shell.sidebar_width_px = clamped;
            initial.shell.sidebar_user_resized = true;
        }
        if let Some(height_px) = layout_prefs.right_terminal_dock_height_px {
            initial.tools.right_terminal_dock_height_px =
                (height_px as f32).clamp(140.0, 520.0).round() as u32;
        }
        if !layout_prefs.collapsed_project_ids.is_empty() {
            initial.shell.collapsed_project_ids = layout_prefs
                .collapsed_project_ids
                .iter()
                .filter(|id| projects.iter().any(|p| p.id.as_str() == id.as_str()))
                .cloned()
                .collect();
        }
        initial.shell.pinned_project_ids = projects
            .iter()
            .filter(|p| p.pinned && p.archive != ProjectArchiveState::Archived)
            .map(|p| p.id.as_str().to_owned())
            .collect();
        initial.shell.archived_project_ids = projects
            .iter()
            .filter(|p| p.archive == ProjectArchiveState::Archived)
            .map(|p| p.id.as_str().to_owned())
            .collect();
        initial.shell.pinned_task_ids = tasks
            .iter()
            .filter(|t| t.pinned && !t.archived)
            .map(|t| t.id.as_str().to_owned())
            .collect();
        initial.shell.archived_task_ids = tasks
            .iter()
            .filter(|t| t.archived)
            .map(|t| t.id.as_str().to_owned())
            .collect();
        if !self.interrupted_banner_dismissed
            && let Ok(interrupted) = guard.list_interrupted_tasks()
        {
            initial.shell.interrupted_tasks = interrupted
                .into_iter()
                .map(|t| crate::store::InterruptedTaskRow {
                    task_id: t.id.as_str().to_owned(),
                    title: t.title,
                })
                .collect();
        }
        initial.shell.global_pending_interactions =
            collect_global_pending_interactions(&guard, &tasks);
        initial.shell.task_sort_mode = if layout_prefs.task_sort_mode == "title" {
            String::from("title")
        } else {
            String::from("recent")
        };
        initial.shell.close_to_tray = layout_prefs.close_to_tray;
        let draft_key = if active_task_id.is_empty() {
            super::NEW_TASK_DRAFT_KEY
        } else {
            active_task_id.as_str()
        };
        if let Some((draft, atts)) = self.persistence.task_draft(draft_key) {
            initial.conversation.draft_prompt = draft.clone();
            initial.conversation.composer_attachments = atts.clone();
        }
        if !active_task_id.is_empty()
            && let Some(queue) = self.persistence.queued_prompts().get(&active_task_id)
        {
            initial.conversation.queued_prompts = queue.clone();
        }

        if !active_task_id.is_empty()
            && let Ok(parsed_task) = TaskId::new(&active_task_id)
        {
            initial.conversation.plan_mode_enabled = guard.is_task_plan_mode(&parsed_task);
            initial.conversation.permission_mode =
                lilia_permission_mode_key(guard.task_lilia_permission_mode(&parsed_task))
                    .to_owned();
            initial.conversation.task_provider_override =
                guard.task_provider_override(&parsed_task);
            initial.conversation.task_model_override = guard.task_model_override(&parsed_task);
            initial.conversation.task_reasoning_effort =
                reasoning_effort_key(guard.task_reasoning_effort(&parsed_task)).to_owned();
            initial.conversation.task_temperature_override = guard
                .task_temperature_override(&parsed_task)
                .map(|t| format!("{t:.2}"));
            initial.conversation.task_max_output_tokens_override =
                guard.task_max_output_tokens_override(&parsed_task);
            initial.conversation.task_thinking_budget_override =
                guard.task_thinking_budget_override(&parsed_task);
            if let Ok(interactions) = guard.task_pending_interactions(&parsed_task) {
                let (ask_rows, plan_rows) = interaction_rows_from_requests(&interactions);
                initial.conversation.pending_ask_users = ask_rows;
                initial.conversation.pending_plan_reviews = plan_rows;
            }
            let checkpoints = load_task_checkpoints(&guard, &parsed_task);
            if !checkpoints.is_empty() {
                let pairs: Vec<(String, usize)> = checkpoints
                    .iter()
                    .map(|cp| (cp.turn_id.clone(), cp.files.len()))
                    .collect();
                attach_checkpoints_to_timeline(&mut initial.conversation.timeline_entries, &pairs);
            }
        }
        let (used_tokens, context_window, context_percent, cost_label) =
            telemetry_conversation_metrics(trajectory_view.as_ref());
        initial.conversation.telemetry_context_used_tokens = used_tokens;
        initial.conversation.telemetry_context_window = context_window;
        initial.conversation.telemetry_context_percent = context_percent;
        initial.conversation.telemetry_cost_label = cost_label;

        initial.tools.subagents = subagent_rows_from_nodes(&subagents);

        if !defer_heavy_io {
            let providers = guard.list_provider_profiles()?;
            initial.conversation.provider_models = provider_models_map(&providers);
            initial.settings.providers = provider_rows_from_profiles(&providers);
            initial.settings.detected_env_providers =
                detected_env_rows_from_harness(&guard.detect_env_providers());
            if let Ok(stats) = guard.global_usage_stats() {
                initial.conversation.global_usage = crate::store::GlobalUsageOverview::from_harness(&stats);
            }
        }

        let introspection = guard.inspect_runtime()?;
        initial.settings.runtime_active_mode = introspection.active_mode.clone();
        initial.settings.runtime_scopes = runtime_scope_rows_from_introspection(&introspection);
        initial.settings.runtime_tools = runtime_tool_rows_from_introspection(&introspection);
        initial.settings.runtime_context_providers =
            context_provider_rows_from_introspection(&introspection);
        initial.settings.user_plugins =
            user_plugin_rows_from_summaries(&introspection.user_plugins);

        let browser_available = guard.browser_available();
        initial.tools.browser_available = browser_available;
        initial.tools.browser_tabs = browser_tab_rows_from_states(&guard.browser_states());
        initial.tools.browser_host_requests =
            browser_host_request_rows_from_requests(&guard.browser_pending_host_requests());

        let remote_status = guard.remote_status()?;
        initial.shell.remote_host_enabled = remote_status.host_enabled;
        initial.shell.remote_keep_awake = remote_status.keep_awake_enabled;
        initial.shell.remote_state_label = remote_status.state.clone();
        initial.shell.remote_pc_name = remote_status.pc_name.clone();
        initial.shell.remote_pairing_uri = remote_status
            .active_pairing
            .as_ref()
            .map(|pairing| pairing.pairing_uri.clone())
            .unwrap_or_default();
        initial.shell.remote_devices = remote_device_rows_from_status(&remote_status);

        if !defer_heavy_io {
            initial.settings.memories = guard
                .list_memories(None, None)
                .map(|rows| rows.iter().map(memory_row_from_record).collect())
                .unwrap_or_default();
            initial.settings.automations = guard
                .list_automations()
                .map(|rows| rows.iter().map(automation_row_from_spec).collect())
                .unwrap_or_default();
            initial.settings.automation_runs = guard
                .list_automation_runs(None)
                .map(|rows| rows.iter().map(automation_run_row_from_record).collect())
                .unwrap_or_default();
            initial.settings.migration_runs = guard
                .list_migration_runs()
                .map(|rows| rows.iter().map(migration_run_row_from_record).collect())
                .unwrap_or_default();
        }
        initial.tools.pty_tabs =
            pty_tab_rows_from_sessions(&guard.terminal_service().list_sessions());

        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        guard.set_active_workspace_root(active_workspace);
        initial.conversation.discovered_skills = guard
            .list_skills()
            .map(|skills| skill_rows_from_descriptors(&skills))
            .unwrap_or_default();
        if !defer_heavy_io {
            drop(guard);
            initial.settings.mcp_servers = self.load_mcp_server_rows();
            initial.settings.hook_rules = self.load_hook_rule_rows();
            let web_cfg = self.load_web_search_settings_state();
            initial.settings.web_search_provider = web_cfg.provider;
            initial.settings.web_search_endpoint = web_cfg.endpoint_override;
            initial.settings.web_search_max_results = web_cfg.max_results.to_string();
            initial.settings.web_search_has_key = web_cfg.has_api_key;
            let guard = self.harness_read();
            let active_profile_id = guard.active_profile_spec().profile_id.clone();
            initial.conversation.active_profile_name = active_profile_id
                .strip_prefix("lilia.profile.custom.")
                .unwrap_or_default()
                .to_owned();
            initial.conversation.custom_profiles = guard
                .list_custom_profiles()
                .map(|rows| {
                    rows.iter()
                        .map(|p| custom_profile_row_from_named(p, &active_profile_id))
                        .collect()
                })
                .unwrap_or_default();

            if let Some(project) = projects
                .iter()
                .find(|project| project.id.as_str() == active_project_id)
                && has_bound_workspace(project)
            {
                if let Some(root) = project_workspace_root(project).filter(|dir| dir.is_dir()) {
                    initial.tools.workspace_files = collect_workspace_files(&root);
                }
                if let (Ok(snapshot), Ok(diff)) = (
                    guard.workspace_git_status(&project.id),
                    guard.workspace_git_diff_unstaged(&project.id),
                ) {
                    initial.tools.git_is_repo = snapshot.is_git_repo;
                    initial.tools.git_branch = snapshot.branch.clone().unwrap_or_default();
                    initial.tools.git_status_summary = git_status_summary_text(&snapshot);
                    initial.tools.git_diff_truncated = diff.truncated;
                    initial.tools.git_entries = git_status_entries_from_snapshot(&snapshot);
                    initial.tools.diff_files = diff_file_rows_from_result(&diff);
                    if let Ok(staged) = guard.workspace_git_diff_staged(&project.id) {
                        initial.tools.staged_diff_files = diff_file_rows_from_result(&staged);
                    }
                }
            }
        } else {
            let active_profile_id = guard.active_profile_spec().profile_id.clone();
            initial.conversation.active_profile_name = active_profile_id
                .strip_prefix("lilia.profile.custom.")
                .unwrap_or_default()
                .to_owned();
            drop(guard);
            initial.settings.hook_rules = self.load_hook_rule_rows();
        }

        if !initial.tools.browser_host_requests.is_empty() {
            initial.shell.inspector_visible = true;
            initial.shell.active_right_panel = WorkbenchTab::Browser;
            initial.shell.active_tab = WorkbenchTab::Browser;
        }

        Ok(initial)
    }

    pub(super) fn sync_store_from_harness(
        &mut self,
        store: Store<WorkbenchStore>,
        preferred_project_id: Option<&str>,
        preferred_task_id: Option<&str>,
        _status_override: Option<String>,
    ) -> Result<(), DesktopError> {
        let guard = self.harness_read();
        let projects = guard.list_projects()?;
        let tasks = guard.list_tasks()?;
        let ResolvedSelection {
            project_id: active_project_id,
            task_id: active_task_id,
            messages,
            trajectory_view,
            subagents,
        } = resolve_selection_with_harness(
            &guard,
            &projects,
            &tasks,
            preferred_project_id,
            preferred_task_id,
        )?;

        let mode = guard.active_mode();
        let mode_str = mode.as_str().to_owned();
        if store.conversation().active_mode().get_untracked() != mode_str {
            store.conversation().active_mode().set(mode_str.clone());
        }
        let (
            plan_enabled,
            permission_mode,
            task_provider_override,
            task_model_override,
            task_reasoning_effort,
            interactions,
            checkpoints,
        ) = if !active_task_id.is_empty()
            && let Ok(parsed_task) = TaskId::new(&active_task_id)
        {
            (
                guard.is_task_plan_mode(&parsed_task),
                lilia_permission_mode_key(guard.task_lilia_permission_mode(&parsed_task))
                    .to_owned(),
                guard.task_provider_override(&parsed_task),
                guard.task_model_override(&parsed_task),
                reasoning_effort_key(guard.task_reasoning_effort(&parsed_task)).to_owned(),
                guard
                    .task_pending_interactions(&parsed_task)
                    .unwrap_or_default(),
                load_task_checkpoints(&guard, &parsed_task),
            )
        } else {
            (
                false,
                String::from("ask"),
                None,
                None,
                String::from("auto"),
                Vec::new(),
                Vec::new(),
            )
        };
        let provider_models = guard
            .list_provider_profiles()
            .map(|profiles| provider_models_map(&profiles))
            .unwrap_or_default();
        if store.conversation().provider_models().get_untracked() != provider_models {
            store.conversation().provider_models().set(provider_models);
        }
        let provider_ready = guard.has_registered_provider();
        if store.settings().provider_ready().get_untracked() != provider_ready {
            store.settings().provider_ready().set(provider_ready);
        }

        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        guard.set_active_workspace_root(active_workspace);
        let skills = guard
            .list_skills()
            .map(|list| skill_rows_from_descriptors(&list))
            .unwrap_or_default();
        if store.conversation().discovered_skills().get_untracked() != skills {
            store.conversation().discovered_skills().set(skills);
        }
        drop(guard);
        self.persistence.update_layout_prefs(
            |prefs| prefs.active_mode = mode_str,
            false,
            false,
        );

        let sync_seq = self.next_selection_req_seq.fetch_add(1, Ordering::AcqRel);
        self.latest_selection_req_seq
            .store(sync_seq, Ordering::Release);

        let project_switched = self.apply_task_selection_to_store(
            store,
            &projects,
            &tasks,
            &active_project_id,
            &active_task_id,
            plan_enabled,
            &permission_mode,
            task_provider_override.as_deref(),
            task_model_override.as_deref(),
            &task_reasoning_effort,
            &interactions,
            &messages,
            trajectory_view.as_ref(),
            &subagents,
            &checkpoints,
        );

        let mcp_servers = self.load_mcp_server_rows();
        if store.settings().mcp_servers().get_untracked() != mcp_servers {
            store.settings().mcp_servers().set(mcp_servers);
        }
        let hooks = self.load_hook_rule_rows();
        if store.settings().hook_rules().get_untracked() != hooks {
            store.settings().hook_rules().set(hooks);
        }
        self.sync_custom_profiles(store);

        self.sync_providers(store)?;
        self.sync_runtime_introspection(store)?;
        self.sync_browser_viewport(store, None);
        self.sync_remote(store)?;
        self.sync_git_with_projects(store, &projects, &active_project_id);
        if project_switched || store.shell().active_tab().get_untracked() == WorkbenchTab::Files {
            self.sync_workspace_files_with_projects(store, &projects, &active_project_id);
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_task_selection_to_store(
        &mut self,
        store: Store<WorkbenchStore>,
        projects: &[Project],
        tasks: &[ProductTask],
        active_project_id: &str,
        active_task_id: &str,
        plan_enabled: bool,
        permission_mode: &str,
        task_provider_override: Option<&str>,
        task_model_override: Option<&str>,
        task_reasoning_effort: &str,
        interactions: &[InteractionRequest],
        messages: &[lilia_harness::AgentMessage],
        trajectory_view: Option<&LiliaTrajectoryView>,
        subagents: &[lilia_harness::SubagentNode],
        checkpoints: &[TaskCheckpointInfo],
    ) -> bool {
        let project_switched =
            store.shell().active_project_id().get_untracked() != active_project_id;
        if project_switched {
            store
                .shell()
                .active_project_id()
                .set(active_project_id.to_owned());
            if !store
                .tools()
                .selected_file_path()
                .get_untracked()
                .is_empty()
            {
                store.tools().selected_file_path().set(String::new());
            }
            if !store
                .tools()
                .selected_file_content()
                .get_untracked()
                .is_empty()
            {
                store.tools().selected_file_content().set(String::new());
            }
            if store.tools().selected_file_truncated().get_untracked() {
                store.tools().selected_file_truncated().set(false);
            }
            if store.tools().selected_file_dirty().get_untracked() {
                store.tools().selected_file_dirty().set(false);
            }
            if store.tools().selected_file_readonly().get_untracked() {
                store.tools().selected_file_readonly().set(false);
            }
            if !store
                .tools()
                .selected_file_language()
                .get_untracked()
                .is_empty()
            {
                store.tools().selected_file_language().set(String::new());
            }
            if !store.tools().lsp_diagnostics().get_untracked().is_empty() {
                store.tools().lsp_diagnostics().set(Vec::new());
            }
        }
        let previous_task_id = store.shell().active_task_id().get_untracked();
        let task_switched = previous_task_id != active_task_id;
        if task_switched {
            let prev_draft_key = if previous_task_id.is_empty() {
                super::NEW_TASK_DRAFT_KEY.to_owned()
            } else {
                previous_task_id.clone()
            };
            if !previous_task_id.is_empty()
                && store
                    .conversation()
                    .editing_user_turn_index()
                    .get_untracked()
                    .is_some()
            {
                if let Some((orig_draft, orig_attachments)) =
                    self.pre_edit_drafts.remove(&previous_task_id)
                {
                    self.persistence.set_task_draft(
                        &prev_draft_key,
                        orig_draft,
                        orig_attachments,
                    );
                }
            } else {
                let prev_draft = store.conversation().draft_prompt().get_untracked();
                let prev_attachments = store.conversation().composer_attachments().get_untracked();
                self.persistence
                    .set_task_draft(&prev_draft_key, prev_draft, prev_attachments);
            }
            let next_draft_key = if active_task_id.is_empty() {
                super::NEW_TASK_DRAFT_KEY
            } else {
                active_task_id
            };
            let (next_draft, next_attachments) = self
                .persistence
                .task_draft(next_draft_key)
                .cloned()
                .unwrap_or_default();
            if store.conversation().draft_prompt().get_untracked() != next_draft {
                store.conversation().draft_prompt().set(next_draft);
            }
            if store.conversation().composer_attachments().get_untracked() != next_attachments {
                store
                    .conversation()
                    .composer_attachments()
                    .set(next_attachments);
                store
                    .conversation()
                    .composer_attachment_slots()
                    .set(BTreeMap::new());
            }

            store
                .shell()
                .active_task_id()
                .set(active_task_id.to_owned());
            self.sync_active_queued_prompts_to_store(store, active_task_id);
            if !store.shell().activity_focus_id().get_untracked().is_empty() {
                store.shell().activity_focus_id().set(String::new());
            }
        }
        if !active_task_id.is_empty() {
            let mut unread = store.conversation().unread_task_ids().get_untracked();
            if unread.iter().any(|id| id == active_task_id) {
                unread.retain(|id| id != active_task_id);
                store.conversation().unread_task_ids().set(unread);
            }
        }
        if project_switched || task_switched {
            if store
                .conversation()
                .editing_user_turn_index()
                .get_untracked()
                .is_some()
            {
                store.conversation().editing_user_turn_index().set(None);
            }
            if !store
                .conversation()
                .ask_user_selected()
                .get_untracked()
                .is_empty()
            {
                store.conversation().ask_user_selected().set(Vec::new());
            }
            if !store
                .conversation()
                .ask_user_free_texts()
                .get_untracked()
                .is_empty()
            {
                store
                    .conversation()
                    .ask_user_free_texts()
                    .set(BTreeMap::new());
            }
            if !store
                .conversation()
                .plan_revision_feedbacks()
                .get_untracked()
                .is_empty()
            {
                store
                    .conversation()
                    .plan_revision_feedbacks()
                    .set(BTreeMap::new());
            }
        }
        let (ask_rows, plan_rows) = interaction_rows_from_requests(interactions);
        if store.conversation().plan_mode_enabled().get_untracked() != plan_enabled {
            store.conversation().plan_mode_enabled().set(plan_enabled);
        }
        if store.conversation().permission_mode().get_untracked() != permission_mode {
            store
                .conversation()
                .permission_mode()
                .set(permission_mode.to_owned());
        }
        let next_provider_override = task_provider_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if store
            .conversation()
            .task_provider_override()
            .get_untracked()
            != next_provider_override
        {
            store
                .conversation()
                .task_provider_override()
                .set(next_provider_override);
        }
        let next_model_override = task_model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if store.conversation().task_model_override().get_untracked() != next_model_override {
            store
                .conversation()
                .task_model_override()
                .set(next_model_override);
        }
        if store.conversation().task_reasoning_effort().get_untracked() != task_reasoning_effort {
            store
                .conversation()
                .task_reasoning_effort()
                .set(task_reasoning_effort.to_owned());
        }
        if store.conversation().pending_ask_users().get_untracked() != ask_rows {
            store.conversation().pending_ask_users().set(ask_rows);
        }
        if store.conversation().pending_plan_reviews().get_untracked() != plan_rows {
            store.conversation().pending_plan_reviews().set(plan_rows);
        }

        let pending_count = trajectory_view
            .map(LiliaTrajectoryView::pending_approval_count)
            .unwrap_or(0);
        if store
            .conversation()
            .pending_approval_count()
            .get_untracked()
            != pending_count
        {
            store
                .conversation()
                .pending_approval_count()
                .set(pending_count);
        }
        let total_events = trajectory_view.map(|view| view.total_events).unwrap_or(0);
        if store.conversation().timeline_event_count().get_untracked() != total_events {
            store
                .conversation()
                .timeline_event_count()
                .set(total_events);
        }

        let telemetry = TelemetrySnapshot::from_view(trajectory_view);
        if store.settings().total_tokens().get_untracked() != telemetry.total_tokens {
            store.settings().total_tokens().set(telemetry.total_tokens);
        }
        if store.settings().cache_read_tokens().get_untracked() != telemetry.cache_read_tokens {
            store
                .settings()
                .cache_read_tokens()
                .set(telemetry.cache_read_tokens);
        }
        if store.settings().cache_creation_tokens().get_untracked()
            != telemetry.cache_creation_tokens
        {
            store
                .settings()
                .cache_creation_tokens()
                .set(telemetry.cache_creation_tokens);
        }
        if store.settings().cache_hit_label().get_untracked() != telemetry.cache_hit_label {
            store
                .settings()
                .cache_hit_label()
                .set(telemetry.cache_hit_label);
        }
        let (used_tokens, context_window, context_percent, cost_label) =
            telemetry_conversation_metrics(trajectory_view);
        if store
            .conversation()
            .telemetry_context_used_tokens()
            .get_untracked()
            != used_tokens
        {
            store
                .conversation()
                .telemetry_context_used_tokens()
                .set(used_tokens);
        }
        if store
            .conversation()
            .telemetry_context_window()
            .get_untracked()
            != context_window
        {
            store
                .conversation()
                .telemetry_context_window()
                .set(context_window);
        }
        if store
            .conversation()
            .telemetry_context_percent()
            .get_untracked()
            != context_percent
        {
            store
                .conversation()
                .telemetry_context_percent()
                .set(context_percent);
        }
        if store.conversation().telemetry_cost_label().get_untracked() != cost_label {
            store.conversation().telemetry_cost_label().set(cost_label);
        }

        let project_rows: Vec<ProjectRow> = projects.iter().map(ProjectRow::from_project).collect();
        if store.shell().projects().get_untracked() != project_rows {
            store.shell().projects().set(project_rows);
        }

        let task_rows: Vec<TaskRow> = tasks.iter().map(TaskRow::from_task).collect();
        if store.shell().tasks().get_untracked() != task_rows {
            store.shell().tasks().set(task_rows);
        }
        let next_pinned_projects: Vec<String> = projects
            .iter()
            .filter(|p| p.pinned && p.archive != ProjectArchiveState::Archived)
            .map(|p| p.id.as_str().to_owned())
            .collect();
        if store.shell().pinned_project_ids().get_untracked() != next_pinned_projects {
            store.shell().pinned_project_ids().set(next_pinned_projects);
        }
        let next_archived_projects: Vec<String> = projects
            .iter()
            .filter(|p| p.archive == ProjectArchiveState::Archived)
            .map(|p| p.id.as_str().to_owned())
            .collect();
        if store.shell().archived_project_ids().get_untracked() != next_archived_projects {
            store
                .shell()
                .archived_project_ids()
                .set(next_archived_projects);
        }
        let next_pinned_tasks: Vec<String> = tasks
            .iter()
            .filter(|t| t.pinned && !t.archived)
            .map(|t| t.id.as_str().to_owned())
            .collect();
        if store.shell().pinned_task_ids().get_untracked() != next_pinned_tasks {
            store
                .shell()
                .pinned_task_ids()
                .set(next_pinned_tasks.clone());
        }
        let next_archived_tasks: Vec<String> = tasks
            .iter()
            .filter(|t| t.archived)
            .map(|t| t.id.as_str().to_owned())
            .collect();
        if store.shell().archived_task_ids().get_untracked() != next_archived_tasks {
            store
                .shell()
                .archived_task_ids()
                .set(next_archived_tasks.clone());
        }
        self.persistence.update_layout_prefs(
            |prefs| {
                prefs.active_project_id = active_project_id.to_owned();
                prefs.active_task_id = active_task_id.to_owned();
                prefs.pinned_task_ids = next_pinned_tasks;
                prefs.archived_task_ids = next_archived_tasks;
            },
            false,
            false,
        );
        if task_switched {
            self.persist_drafts_sync();
        }
        self.prompt_history_cursor = None;
        for msg in messages {
            if msg.role == lilia_harness::AgentRole::User {
                let text = &msg.content;
                let trimmed = text.trim();
                if !trimmed.is_empty() && !self.prompt_history.iter().any(|h| h == trimmed) {
                    self.prompt_history.push(trimmed.to_owned());
                    if self.prompt_history.len() > super::MAX_PROMPT_HISTORY_ITEMS {
                        self.prompt_history.remove(0);
                    }
                }
            }
        }

        self.active_task_checkpoints = checkpoints.to_vec();
        let mut timeline_entries =
            timeline_entries_from_harness(messages, trajectory_view, &self.expanded_timeline_ids);
        let checkpoint_pairs: Vec<(String, usize)> = checkpoints
            .iter()
            .map(|cp| (cp.turn_id.clone(), cp.files.len()))
            .collect();
        attach_checkpoints_to_timeline(&mut timeline_entries, &checkpoint_pairs);
        if store.conversation().timeline_entries().get_untracked() != timeline_entries {
            if store.conversation().search_open().get_untracked() {
                let query = store.conversation().search_query().get_untracked();
                let matches = super::turn::search_matches_for_entries(&timeline_entries, &query);
                store.conversation().search_match_ids().set(matches);
                store.conversation().search_active_index().set(0);
            }
            store
                .conversation()
                .timeline_entries()
                .set(timeline_entries);
        }

        let approval_rows: Vec<ApprovalRow> = trajectory_view
            .map(approval_rows_from_view)
            .unwrap_or_default();
        if store.conversation().approvals().get_untracked() != approval_rows {
            store.conversation().approvals().set(approval_rows);
        }

        let trajectory_rows: Vec<TrajectoryRow> = trajectory_view
            .map(trajectory_rows_from_view)
            .unwrap_or_default();
        if store.tools().trajectory().get_untracked() != trajectory_rows {
            store.tools().trajectory().set(trajectory_rows);
        }

        let terminal_rows: Vec<TerminalRecordRow> =
            terminal_rows_from_task(messages, trajectory_view);
        if store.tools().terminal_records().get_untracked() != terminal_rows {
            store.tools().terminal_records().set(terminal_rows);
        }

        let subagent_rows: Vec<SubagentRow> = subagent_rows_from_nodes(subagents);
        if store.tools().subagents().get_untracked() != subagent_rows {
            store.tools().subagents().set(subagent_rows);
        }
        self.sync_subagents_live_state(store, subagents);

        project_switched
    }

    pub(super) fn sync_active_task_projection(
        &mut self,
        store: Store<WorkbenchStore>,
        preferred_project_id: Option<&str>,
        preferred_task_id: Option<&str>,
    ) -> Result<(), DesktopError> {
        let guard = self.harness_read();
        let projects = guard.list_projects()?;
        let tasks = guard.list_tasks()?;
        let ResolvedSelection {
            project_id: active_project_id,
            task_id: active_task_id,
            messages,
            trajectory_view,
            subagents,
        } = resolve_selection_with_harness(
            &guard,
            &projects,
            &tasks,
            preferred_project_id,
            preferred_task_id,
        )?;
        let (
            plan_enabled,
            permission_mode,
            task_provider_override,
            task_model_override,
            task_reasoning_effort,
            interactions,
            checkpoints,
        ) = if !active_task_id.is_empty()
            && let Ok(parsed_task) = TaskId::new(&active_task_id)
        {
            (
                guard.is_task_plan_mode(&parsed_task),
                lilia_permission_mode_key(guard.task_lilia_permission_mode(&parsed_task))
                    .to_owned(),
                guard.task_provider_override(&parsed_task),
                guard.task_model_override(&parsed_task),
                reasoning_effort_key(guard.task_reasoning_effort(&parsed_task)).to_owned(),
                guard
                    .task_pending_interactions(&parsed_task)
                    .unwrap_or_default(),
                load_task_checkpoints(&guard, &parsed_task),
            )
        } else {
            (
                false,
                String::from("ask"),
                None,
                None,
                String::from("auto"),
                Vec::new(),
                Vec::new(),
            )
        };
        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        guard.set_active_workspace_root(active_workspace);
        drop(guard);
        let sync_seq = self.next_selection_req_seq.fetch_add(1, Ordering::AcqRel);
        self.latest_selection_req_seq
            .store(sync_seq, Ordering::Release);
        self.apply_task_selection_to_store(
            store,
            &projects,
            &tasks,
            &active_project_id,
            &active_task_id,
            plan_enabled,
            &permission_mode,
            task_provider_override.as_deref(),
            task_model_override.as_deref(),
            &task_reasoning_effort,
            &interactions,
            &messages,
            trajectory_view.as_ref(),
            &subagents,
            &checkpoints,
        );
        Ok(())
    }

    pub(super) fn spawn_load_task_selection(
        &self,
        dispatch_ctx: RuntimeProgramContext<DesktopMessage>,
        preferred_project_id: Option<String>,
        preferred_task_id: Option<String>,
        current_task: Option<String>,
    ) {
        let request_seq = self.next_selection_req_seq.fetch_add(1, Ordering::AcqRel);
        self.latest_selection_req_seq
            .store(request_seq, Ordering::Release);
        let harness = self.harness_arc();
        std::thread::spawn(move || {
            let guard = harness.read().unwrap_or_else(|e| e.into_inner());
            let Ok(projects) = guard.list_projects() else {
                return;
            };
            let Ok(tasks) = guard.list_tasks() else {
                return;
            };
            let resolved_task = match (&preferred_project_id, &preferred_task_id, &current_task) {
                (Some(project_id), None, Some(cur)) => {
                    let keep = tasks.iter().any(|task| {
                        task.id.as_str() == cur
                            && task
                                .project_id
                                .as_ref()
                                .is_some_and(|pid| pid.as_str() == project_id)
                    });
                    if keep {
                        Some(cur.clone())
                    } else {
                        tasks
                            .iter()
                            .find(|task| {
                                task.project_id
                                    .as_ref()
                                    .is_some_and(|pid| pid.as_str() == project_id)
                            })
                            .map(|task| task.id.as_str().to_owned())
                    }
                }
                _ => preferred_task_id,
            };
            let resolved_project = preferred_project_id.or_else(|| {
                resolved_task.as_deref().and_then(|tid| {
                    tasks
                        .iter()
                        .find(|task| task.id.as_str() == tid)
                        .and_then(|task| task.project_id.as_ref())
                        .map(|id| id.as_str().to_owned())
                })
            });
            let Ok(ResolvedSelection {
                project_id,
                task_id,
                messages,
                trajectory_view,
                subagents,
            }) = resolve_selection_with_harness(
                &guard,
                &projects,
                &tasks,
                resolved_project.as_deref(),
                resolved_task.as_deref(),
            )
            else {
                return;
            };
            let (
                plan_mode,
                permission_mode,
                task_provider_override,
                task_model_override,
                task_reasoning_effort,
                interactions,
                checkpoints,
            ) = if !task_id.is_empty()
                && let Ok(parsed_task) = TaskId::new(&task_id)
            {
                (
                    guard.is_task_plan_mode(&parsed_task),
                    lilia_permission_mode_key(guard.task_lilia_permission_mode(&parsed_task))
                        .to_owned(),
                    guard.task_provider_override(&parsed_task),
                    guard.task_model_override(&parsed_task),
                    reasoning_effort_key(guard.task_reasoning_effort(&parsed_task)).to_owned(),
                    guard
                        .task_pending_interactions(&parsed_task)
                        .unwrap_or_default(),
                    load_task_checkpoints(&guard, &parsed_task),
                )
            } else {
                (
                    false,
                    String::from("ask"),
                    None,
                    None,
                    String::from("auto"),
                    Vec::new(),
                    Vec::new(),
                )
            };
            let active_workspace = projects
                .iter()
                .find(|project| project.id.as_str() == project_id)
                .and_then(project_workspace_root);
            guard.set_active_workspace_root(active_workspace);
            drop(guard);
            dispatch_ctx.dispatch(
                ShellMsg::TaskSelectionLoaded(Box::new(TaskSelectionPayload {
                    request_seq,
                    projects,
                    tasks,
                    project_id,
                    task_id,
                    plan_mode,
                    permission_mode,
                    task_provider_override,
                    task_model_override,
                    task_reasoning_effort,
                    messages,
                    trajectory: trajectory_view,
                    subagents,
                    interactions,
                    checkpoints,
                }))
                .into(),
            );
        });
    }

    fn handle_task_selection_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        payload: TaskSelectionPayload,
    ) -> Result<(), DesktopError> {
        if payload.request_seq < self.latest_selection_req_seq.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let project_switched = self.apply_task_selection_to_store(
            store,
            &payload.projects,
            &payload.tasks,
            &payload.project_id,
            &payload.task_id,
            payload.plan_mode,
            &payload.permission_mode,
            payload.task_provider_override.as_deref(),
            payload.task_model_override.as_deref(),
            &payload.task_reasoning_effort,
            &payload.interactions,
            &payload.messages,
            payload.trajectory.as_ref(),
            &payload.subagents,
            &payload.checkpoints,
        );
        // Complete end-of-turn streaming handoff atomically in the same flush as the reloaded timeline.
        let gen_ids = store.conversation().generating_task_ids().get_untracked();
        let mut streams = store.conversation().live_streams().get_untracked();
        let prev_len = streams.len();
        streams.retain(|id, state| !state.handing_off || gen_ids.iter().any(|g| g == id));
        if streams.len() != prev_len {
            store.conversation().live_streams().set(streams);
        }
        let timeline_texts: Vec<String> = store
            .conversation()
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .filter_map(|e| e.markdown.contains("![").then_some(e.markdown))
            .collect();
        if !timeline_texts.is_empty() {
            self.schedule_inline_markdown_images(window_id, context, &timeline_texts);
        }
        let attachments = store.conversation().composer_attachments().get_untracked();
        if !attachments.is_empty() {
            self.schedule_attachment_thumbnails(window_id, context, &attachments);
        }
        self.sync_browser_viewport(store, None);
        if project_switched || store.shell().active_tab().get_untracked() == WorkbenchTab::Files {
            self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
        }
        if project_switched {
            self.refresh_diff_with_ctx(window_id, cx, context)?;
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_subagents_and_domain(
        &self,
        store: Store<WorkbenchStore>,
        active_task_id: &str,
    ) -> Result<(), DesktopError> {
        let subagents = if active_task_id.is_empty() {
            Vec::new()
        } else {
            let task_id = TaskId::new(active_task_id).map_err(HarnessError::from)?;
            self.harness_read().task_subagents(&task_id)?
        };
        let subagent_rows = subagent_rows_from_nodes(&subagents);
        if store.tools().subagents().get_untracked() != subagent_rows {
            store.tools().subagents().set(subagent_rows);
        }
        self.sync_subagents_live_state(store, &subagents);
        Ok(())
    }

    pub(super) fn sync_breadcrumb(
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

    // === M9 Git Diff Review & Commit ===

    pub(super) fn active_project_id_parsed(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<ProjectId, DesktopError> {
        let pid = store.shell().active_project_id().get_untracked();
        if pid.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先选择一个已绑定工作区的项目",
            ))));
        }
        ProjectId::new(pid).map_err(|err| DesktopError::Harness(HarnessError::from(err)))
    }

    // === M10 Subagent Abort, Memories, Automations, Legacy Import, System Tray ===

    pub fn abort_subagent(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        subagent_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        if current_task.is_empty() {
            return Ok(());
        }
        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let aborted = self
            .harness_read()
            .abort_subagent(&parsed_task, subagent_id)?;
        let msg = if aborted {
            format!("已中止子代理：{subagent_id}")
        } else {
            format!("子代理 `{subagent_id}` 当前未在运行")
        };
        self.sync_store_from_harness(
            store,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_task),
            Some(msg.clone()),
        )?;
        self.show_toast(store, "info", msg);
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn toggle_subagent_transcript(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        subagent_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.tools().expanded_subagent_id().get_untracked() == subagent_id {
            store.tools().expanded_subagent_id().set(String::new());
            store.tools().active_subagent_transcript().set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        }
        let entries = self.harness_read().subagent_transcript(subagent_id)?;
        let rows: Vec<crate::store::SubagentTranscriptRow> = entries
            .into_iter()
            .enumerate()
            .map(|(idx, entry)| crate::store::SubagentTranscriptRow {
                id: format!("{subagent_id}:{idx}"),
                role: entry.role,
                content: entry.content,
            })
            .collect();
        store
            .tools()
            .expanded_subagent_id()
            .set(subagent_id.to_owned());
        store.tools().active_subagent_transcript().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn activate_markdown_link(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        raw_url: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
        {
            if let Err(err) = lilia_platform::launcher::open_external(trimmed) {
                self.show_toast(store, "warning", format!("无法打开外部链接：{err}"));
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
            }
            return Ok(());
        }

        // Try resolving as a local workspace file path (strip optional `file://` and parse `#L..` / `:line[:col]`).
        if let Ok(Some(workspace_root)) = self.active_workspace_root(store)
            && let Some((rel_path, line_opt, col_opt)) =
                resolve_workspace_link_path(&workspace_root, trimmed)
        {
            self.open_activity_detail(window_id, cx, WorkbenchTab::Files, None)?;
            if let Some(line) = line_opt {
                return self.open_workspace_file_at_with_ctx(
                    window_id,
                    cx,
                    context,
                    &rel_path,
                    line,
                    col_opt.unwrap_or(1),
                );
            }
            self.select_workspace_file_with_ctx(window_id, cx, context, &rel_path)?;
            return Ok(());
        }

        self.show_toast(store, "info", format!("无法打开链接：{trimmed}"));
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub(super) fn open_markdown_image_lightbox(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        source: &str,
        alt: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = source.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let _ = lilia_platform::launcher::open_external(trimmed);
            return Ok(());
        }

        let resolved_path = self.resolve_local_image_path(store, trimmed);
        let Some(path) = resolved_path else {
            self.show_toast(store, "warning", format!("找不到本地图片：{trimmed}"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        };
        let title = if !alt.trim().is_empty() {
            alt.trim().to_owned()
        } else {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("图片预览")
                .to_owned()
        };

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                if let Ok(bytes) = std::fs::read(&path)
                    && let Ok((width, height, rgba)) = super::turn::decode_image_rgba8_bytes(&bytes)
                {
                    dispatch_ctx.dispatch(
                        ConversationMsg::MarkdownImageLightboxReady {
                            title,
                            width,
                            height,
                            rgba,
                        }
                        .into(),
                    );
                }
            });
            return Ok(());
        }

        let Ok(bytes) = std::fs::read(&path) else {
            self.show_toast(
                store,
                "warning",
                format!("读取图片失败：{}", path.display()),
            );
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        };
        let Ok((width, height, rgba)) = super::turn::decode_image_rgba8_bytes(&bytes) else {
            self.show_toast(
                store,
                "info",
                "无法解码该图片格式（支持 PNG / JPEG / WebP / GIF）",
            );
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        };
        self.finish_open_markdown_image_lightbox(window_id, cx, title, width, height, &rgba)
    }

    pub(super) fn finish_open_markdown_image_lightbox(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        title: String,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), DesktopError> {
        let seq = self
            .next_markdown_texture_seq
            .fetch_add(1, Ordering::Relaxed);
        let slot = format!("markdown-image-{seq}");
        let _ = self.upload_rgba8_to_all_windows(&slot, width, height, rgba);

        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store
            .conversation()
            .markdown_lightbox_mermaid()
            .set(String::new());
        store.conversation().markdown_lightbox_slot().set(slot);
        store
            .conversation()
            .markdown_lightbox_size()
            .set(Some((width, height)));
        store.conversation().markdown_lightbox_title().set(title);
        store.conversation().markdown_lightbox_open().set(true);
        let shell = session.shell;
        let viewer = session.markdown_image_viewer;
        cx.flush_reactive()?;
        if let Some(overlay_id) = cx.read(shell, |s| s.overlay)? {
            let _ = cx.activate_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id), viewer);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn open_markdown_diagram_lightbox(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        source: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if source.trim().is_empty() {
            return Ok(());
        }
        store
            .conversation()
            .markdown_lightbox_slot()
            .set(String::new());
        store.conversation().markdown_lightbox_size().set(None);
        store
            .conversation()
            .markdown_lightbox_title()
            .set(String::from("图表预览"));
        store
            .conversation()
            .markdown_lightbox_mermaid()
            .set(source.to_owned());
        store.conversation().markdown_lightbox_open().set(true);
        let shell = session.shell;
        let diagram_dialog = session.markdown_diagram_dialog;
        cx.flush_reactive()?;
        if let Some(overlay_id) = cx.read(shell, |s| s.overlay)? {
            let _ = cx.activate_overlay(
                Entity::<OverlayHost>::from_stable_id(overlay_id),
                diagram_dialog,
            );
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn close_markdown_lightbox(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let viewer_id = session.markdown_image_viewer.stable_id();
        let diagram_id = session.markdown_diagram_dialog.stable_id();
        if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(viewer_id) || active == Some(diagram_id) {
                let _ = cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id));
            }
        }
        self.mark_markdown_lightbox_closed(window_id, cx)
    }

    pub(super) fn mark_markdown_lightbox_closed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        if conv.markdown_lightbox_open().get_untracked() {
            conv.markdown_lightbox_open().set(false);
        }
        if !conv.markdown_lightbox_mermaid().get_untracked().is_empty() {
            conv.markdown_lightbox_mermaid().set(String::new());
        }
        if !conv.markdown_lightbox_slot().get_untracked().is_empty() {
            conv.markdown_lightbox_slot().set(String::new());
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn resolve_local_image_path(
        &self,
        store: Store<WorkbenchStore>,
        raw_source: &str,
    ) -> Option<PathBuf> {
        let cleaned = strip_file_uri_prefix(raw_source);
        if let Ok(Some(workspace_root)) = self.active_workspace_root(store)
            && let Ok(sandbox) = WorkspaceSandbox::new(&workspace_root)
            && let Ok(resolved) = sandbox.resolve_existing(&cleaned)
            && resolved.is_file()
        {
            return Some(resolved);
        }
        let attachments_root = crate::composer::attachments_dir(self.harness_read().paths().home());
        if let Ok(sandbox) = WorkspaceSandbox::new(&attachments_root) {
            if let Ok(resolved) = sandbox.resolve_existing(&cleaned)
                && resolved.is_file()
            {
                return Some(resolved);
            }
            if let Some(name) = Path::new(&cleaned).file_name().and_then(|n| n.to_str())
                && let Ok(resolved) = sandbox.resolve_existing(name)
                && resolved.is_file()
            {
                return Some(resolved);
            }
        }
        None
    }
}

fn persist_clipboard_attachments_blocking(
    home: &Path,
    found: ClipboardAttachments,
) -> (
    Vec<crate::store::ComposerAttachmentRow>,
    Option<(&'static str, String)>,
) {
    match found {
        ClipboardAttachments::Png(png) => match persist_clipboard_image(home, &png) {
            Ok(row) => {
                let toast = pasted_image_toast(&row);
                (vec![row], Some(("success", toast)))
            }
            Err(err) => (Vec::new(), Some(("warning", err))),
        },
        ClipboardAttachments::Files(paths) => {
            let mut rows = Vec::new();
            let mut last_error: Option<String> = None;
            for path in paths {
                match persist_file_attachment(home, &path) {
                    Ok(row) => rows.push(row),
                    Err(err) => last_error = Some(err),
                }
            }
            let toast = if !rows.is_empty() {
                let added = rows.len();
                Some((
                    "success",
                    if added == 1 {
                        String::from("已添加 1 个附件")
                    } else {
                        format!("已添加 {added} 个附件")
                    },
                ))
            } else {
                last_error.map(|err| ("warning", err))
            };
            (rows, toast)
        }
    }
}

pub(super) fn is_same_or_descendant(
    world: &nana_ui::runtime::UiWorld,
    mut node: nana_ui::runtime::StableNodeId,
    ancestor: nana_ui::runtime::StableNodeId,
) -> bool {
    loop {
        if node == ancestor {
            return true;
        }
        let Some(parent) = world.parent_id(node) else {
            return false;
        };
        node = parent;
    }
}

fn parse_right_panel(value: &str) -> Option<WorkbenchTab> {
    match value.trim() {
        "diff" => Some(WorkbenchTab::Diff),
        "files" => Some(WorkbenchTab::Files),
        "terminal" => Some(WorkbenchTab::Terminal),
        "subagents" => Some(WorkbenchTab::Subagents),
        "browser" => Some(WorkbenchTab::Browser),
        _ => None,
    }
}

fn strip_file_uri_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file:///") {
        // On Windows, `file:///C:/foo` -> `C:/foo`. On Unix, `/path` needs leading `/`.
        #[cfg(windows)]
        {
            rest.to_owned()
        }
        #[cfg(not(windows))]
        {
            format!("/{rest}")
        }
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        rest.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn resolve_workspace_link_path(
    workspace_root: &Path,
    raw: &str,
) -> Option<(String, Option<u32>, Option<u32>)> {
    let without_uri = strip_file_uri_prefix(raw);
    let (without_fragment, fragment) = match without_uri.split_once('#') {
        Some((head, frag)) => (head.trim(), Some(frag.trim())),
        None => (without_uri.trim(), None),
    };
    if without_fragment.is_empty() {
        return None;
    }
    let (candidate, mut line_col) = split_trailing_line_col(without_fragment);
    if line_col.0.is_none()
        && let Some(frag) = fragment
    {
        line_col = parse_line_col_fragment(frag);
    }
    let sandbox = WorkspaceSandbox::new(workspace_root).ok()?;
    let resolved = if Path::new(candidate).is_absolute() {
        let canon = std::fs::canonicalize(candidate).ok()?;
        let rel = canon.strip_prefix(sandbox.root()).ok()?;
        sandbox.resolve_existing(rel.to_str()?).ok()?
    } else {
        sandbox.resolve_existing(candidate).ok()?
    };
    if !resolved.is_file() {
        return None;
    }
    let rel = resolved.strip_prefix(sandbox.root()).ok()?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    (!rel_str.is_empty()).then_some((rel_str, line_col.0, line_col.1))
}

fn split_trailing_line_col(path: &str) -> (&str, (Option<u32>, Option<u32>)) {
    let mut cur = path;
    let mut numbers: Vec<u32> = Vec::new();
    for _ in 0..2 {
        if let Some((head, tail)) = cur.rsplit_once(':')
            && !tail.is_empty()
            && tail.chars().all(|c| c.is_ascii_digit())
            && !head.is_empty()
            && head.len() > 1
            && let Ok(num) = tail.parse::<u32>()
            && num > 0
        {
            numbers.push(num);
            cur = head;
        } else {
            break;
        }
    }
    match numbers.as_slice() {
        [col, line] => (cur, (Some(*line), Some(*col))),
        [line] => (cur, (Some(*line), None)),
        _ => (cur, (None, None)),
    }
}

fn parse_line_col_fragment(fragment: &str) -> (Option<u32>, Option<u32>) {
    let trimmed = fragment.trim().trim_start_matches(['l', 'L']);
    if trimmed.is_empty() {
        return (None, None);
    }
    // Support `L123`, `L123C4`, `L123-L140` (jump to start line).
    let head = trimmed.split('-').next().unwrap_or(trimmed);
    if let Some((line_part, col_part)) = head.split_once(['c', 'C', ':']) {
        let line = line_part.parse::<u32>().ok().filter(|&n| n > 0);
        let col = col_part.parse::<u32>().ok().filter(|&n| n > 0);
        (line, col)
    } else {
        let line = head.parse::<u32>().ok().filter(|&n| n > 0);
        (line, None)
    }
}

fn store_mark_resized(store: Store<WorkbenchStore>, clamped: u32) -> bool {
    if !store.shell().inspector_user_resized().get_untracked() {
        store.shell().inspector_user_resized().set(true);
    }
    store.shell().inspector_width_px().get_untracked() != clamped
}

fn find_dock_entity(cx: &AppContext, roots: &[StableNodeId]) -> Option<Entity<Dock>> {
    let mut queue = std::collections::VecDeque::from(roots.to_vec());
    while let Some(node) = queue.pop_front() {
        if cx.is_dock(node) {
            return Some(Entity::from_stable_id(node));
        }
        if let Some(snapshot) = cx.world().node(node) {
            for child in snapshot.children {
                queue.push_back(child);
            }
        }
    }
    None
}

fn strip_dock_contents(node: &DockNode) -> DockNode {
    match node {
        DockNode::Item { id, .. } => DockNode::Item {
            id: std::sync::Arc::clone(id),
            content: None,
        },
        DockNode::Tabs { tabs, active, .. } => DockNode::Tabs {
            tabs: tabs.clone(),
            active: std::sync::Arc::clone(active),
            contents: tabs
                .iter()
                .map(|id| (std::sync::Arc::clone(id), None))
                .collect(),
        },
        DockNode::Split {
            axis,
            ratio,
            first,
            second,
        } => DockNode::Split {
            axis: *axis,
            ratio: *ratio,
            first: Box::new(strip_dock_contents(first)),
            second: Box::new(strip_dock_contents(second)),
        },
    }
}

fn first_visible_tool_tab(root: &DockNode, hidden: &[String]) -> Option<WorkbenchTab> {
    for id in root.flatten() {
        if id.as_ref() != "conversation"
            && !hidden.iter().any(|h| h == id.as_ref())
            && let Some(tab) = tab_for_dock_id(id.as_ref())
            && tab.is_inspector_detail()
        {
            return Some(tab);
        }
    }
    None
}

fn find_visible_pane_content(node: &DockNode, target_id: &str) -> Option<StableNodeId> {
    match node {
        DockNode::Item { id, content } => (id.as_ref() == target_id).then_some(*content).flatten(),
        DockNode::Tabs {
            tabs,
            active,
            contents,
        } => {
            let effective = if tabs.iter().any(|id| id == active) {
                active.as_ref()
            } else {
                tabs.first().map(|id| id.as_ref()).unwrap_or("")
            };
            (effective == target_id)
                .then(|| {
                    contents
                        .iter()
                        .find(|(id, _)| id.as_ref() == target_id)
                        .and_then(|(_, content)| *content)
                })
                .flatten()
        }
        DockNode::Split { first, second, .. } => find_visible_pane_content(first, target_id)
            .or_else(|| find_visible_pane_content(second, target_id)),
    }
}

fn set_top_horizontal_split_ratio(node: &mut DockNode, new_ratio: f32) -> bool {
    let clamped = new_ratio.clamp(0.2, 0.8);
    if let DockNode::Split {
        axis: DockAxis::Horizontal,
        ratio,
        ..
    } = node
    {
        if (*ratio - clamped).abs() > f32::EPSILON {
            *ratio = clamped;
            return true;
        }
        return false;
    }
    false
}

fn sync_inspector_summary_from_dock(
    store: Store<WorkbenchStore>,
    root: &DockNode,
    hidden: &[String],
) {
    let shell = store.shell();
    let tools = store.tools();
    let term_open = !hidden.iter().any(|id| id == "terminal");
    if tools.right_terminal_dock_open().get_untracked() != term_open {
        tools.right_terminal_dock_open().set(term_open);
    }
    let fallback = first_visible_tool_tab(root, hidden);
    let any_open = fallback.is_some();
    if shell.inspector_visible().get_untracked() != any_open {
        shell.inspector_visible().set(any_open);
    }
    let current_right = shell.active_right_panel().get_untracked();
    let current_right_open =
        dock_id_for_tab(current_right).is_some_and(|id| !hidden.iter().any(|h| h == id));
    if !current_right_open {
        if let Some(next) = fallback {
            shell.active_right_panel().set(next);
            if !shell.active_tab().get_untracked().is_full_page() {
                shell.active_tab().set(next);
            }
        } else if !shell.active_tab().get_untracked().is_full_page() {
            shell.active_tab().set(WorkbenchTab::Conversation);
        }
    } else if any_open && !shell.active_tab().get_untracked().is_full_page() {
        let cur_tab = shell.active_tab().get_untracked();
        if !cur_tab.is_inspector_detail() {
            shell.active_tab().set(current_right);
        }
    }
}

fn open_dock_pane_in_store(store: Store<WorkbenchStore>, tab: WorkbenchTab) {
    let Some(dock_id) = dock_id_for_tab(tab) else {
        return;
    };
    let shell = store.shell();
    let mut hidden = shell.dock_hidden().get_untracked();
    if hidden.iter().any(|id| id == dock_id) {
        hidden.retain(|id| id != dock_id);
        shell.dock_hidden().set(hidden);
    }
    let mut root = shell.dock_root().get_untracked();
    if activate_dock_tab(&mut root, dock_id) {
        shell.dock_root().set(root);
    }
    if shell.active_right_panel().get_untracked() != tab {
        shell.active_right_panel().set(tab);
    }
    if shell.active_tab().get_untracked() != tab {
        shell.active_tab().set(tab);
    }
    if !shell.inspector_visible().get_untracked() {
        shell.inspector_visible().set(true);
    }
    if tab == WorkbenchTab::Terminal && !store.tools().right_terminal_dock_open().get_untracked() {
        store.tools().right_terminal_dock_open().set(true);
    }
}

fn hide_dock_pane_in_store(store: Store<WorkbenchStore>, tab: WorkbenchTab) {
    let Some(dock_id) = dock_id_for_tab(tab) else {
        return;
    };
    let shell = store.shell();
    let mut hidden = shell.dock_hidden().get_untracked();
    if !hidden.iter().any(|id| id == dock_id) {
        hidden.push(dock_id.to_owned());
        shell.dock_hidden().set(hidden.clone());
    }
    if tab == WorkbenchTab::Terminal && store.tools().right_terminal_dock_open().get_untracked() {
        store.tools().right_terminal_dock_open().set(false);
    }
    let root = shell.dock_root().get_untracked();
    let fallback = first_visible_tool_tab(&root, &hidden);
    let any_open = fallback.is_some();
    if shell.inspector_visible().get_untracked() != any_open {
        shell.inspector_visible().set(any_open);
    }
    if let Some(next) = fallback {
        if shell.active_right_panel().get_untracked() != next {
            shell.active_right_panel().set(next);
        }
        if !shell.active_tab().get_untracked().is_full_page()
            && shell.active_tab().get_untracked() != next
        {
            shell.active_tab().set(next);
        }
    } else if !shell.active_tab().get_untracked().is_full_page()
        && shell.active_tab().get_untracked() != WorkbenchTab::Conversation
    {
        shell.active_tab().set(WorkbenchTab::Conversation);
    }
}

fn hide_all_dock_panes_in_store(store: Store<WorkbenchStore>) {
    let shell = store.shell();
    let hidden = default_dock_hidden();
    if shell.dock_hidden().get_untracked() != hidden {
        shell.dock_hidden().set(hidden);
    }
    if store.tools().right_terminal_dock_open().get_untracked() {
        store.tools().right_terminal_dock_open().set(false);
    }
    if shell.inspector_visible().get_untracked() {
        shell.inspector_visible().set(false);
    }
    if !shell.active_tab().get_untracked().is_full_page()
        && shell.active_tab().get_untracked() != WorkbenchTab::Conversation
    {
        shell.active_tab().set(WorkbenchTab::Conversation);
    }
}

fn resolve_selection_with_harness(
    harness: &lilia_harness::LiliaHarnessRuntime,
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
            if selected_task.is_some() {
                None
            } else {
                projects
                    .first()
                    .map(|project| project.id.as_str().to_owned())
            }
        })
        .unwrap_or_default();

    let (messages, trajectory_view, subagents) = if !active_task_id.is_empty() {
        let task_id = TaskId::new(&active_task_id).map_err(HarnessError::from)?;
        let messages = harness.task_messages(&task_id)?;
        let trajectory = harness.task_trajectory(&task_id)?;
        let subagents = harness.task_subagents(&task_id)?;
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

fn open_project_folder_blocking(
    harness: &lilia_harness::LiliaHarnessRuntime,
    trimmed: &str,
) -> Result<String, String> {
    let dir_path = Path::new(trimmed);
    if !dir_path.is_dir() {
        return Err(format!("项目目录不存在或不可访问: {trimmed}"));
    }
    let canonical_target = WorkspaceSandbox::new(dir_path)
        .map(|s| s.root().to_path_buf())
        .ok();
    let projects = harness.list_projects().map_err(|err| err.to_string())?;
    let existing = projects.into_iter().find(|project| {
        let Some(existing_path) = project.workspace_path.as_deref() else {
            return false;
        };
        if existing_path == trimmed {
            return true;
        }
        let existing_canon = WorkspaceSandbox::new(Path::new(existing_path))
            .map(|s| s.root().to_path_buf())
            .ok();
        match (&canonical_target, existing_canon) {
            (Some(a), Some(b)) => a == &b,
            _ => false,
        }
    });

    if let Some(found) = existing {
        return Ok(found.id.as_str().to_owned());
    }
    let folder_name = dir_path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("Workspace");
    let created = harness
        .create_project(folder_name, Some(trimmed))
        .map_err(|err| err.to_string())?;
    Ok(created.id.as_str().to_owned())
}

fn build_trajectory_jsonl(
    events: &[lilia_harness::AgentEventEnvelope],
    fallback_rows: &[TrajectoryRow],
) -> String {
    let mut jsonl = String::new();
    if events.is_empty() {
        for row in fallback_rows {
            if let Ok(line) = serde_json::to_string(&serde_json::json!({
                "sequence": row.sequence,
                "sourceKind": row.source_kind,
                "summary": row.summary,
            })) {
                jsonl.push_str(&line);
                jsonl.push('\n');
            }
        }
    } else {
        for env in events {
            if let Ok(line) = serde_json::to_string(&env) {
                jsonl.push_str(&line);
                jsonl.push('\n');
            }
        }
    }
    jsonl
}

pub(super) fn load_task_checkpoints(
    guard: &lilia_harness::LiliaHarnessRuntime,
    task_id: &TaskId,
) -> Vec<TaskCheckpointInfo> {
    guard
        .list_task_checkpoints(task_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|cp| !cp.files.is_empty())
        .map(|cp| TaskCheckpointInfo {
            turn_id: cp.turn_id,
            files: cp.files,
        })
        .collect()
}

pub(super) fn write_atomic_trajectory_file(target: &Path, jsonl: &str) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建轨迹导出目录失败: {err}"))?;
    }
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("trajectory.jsonl");
    let tmp = target.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, jsonl.as_bytes()).map_err(|err| format!("写入轨迹临时文件失败: {err}"))?;
    std::fs::rename(&tmp, target).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存轨迹文件失败: {err}")
    })?;
    Ok(())
}

pub(super) fn reasoning_effort_key(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Auto => "auto",
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
    }
}

pub(super) fn provider_models_map(
    providers: &[LiliaProviderProfile],
) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    for profile in providers {
        let mut models = Vec::new();
        let active_model = profile.model.trim();
        if !active_model.is_empty() {
            models.push(active_model.to_owned());
        }
        for model in &profile.models {
            let trimmed = model.trim();
            if !trimmed.is_empty() && !models.iter().any(|existing| existing == trimmed) {
                models.push(trimmed.to_owned());
            }
        }
        map.insert(profile.id.clone(), models);
    }
    map
}

pub(super) fn telemetry_conversation_metrics(
    view: Option<&LiliaTrajectoryView>,
) -> (u64, u64, Option<u16>, String) {
    let Some(view) = view else {
        return (0, 0, None, String::from("$0.00"));
    };
    let context_window = view.context_window.unwrap_or(0);
    let (used_tokens, percent) = match (context_window > 0, view.context_utilization) {
        (true, Some(util)) if util.is_finite() => {
            let clamped_util = util.clamp(0.0, 2.0);
            let used = (clamped_util * context_window as f64).round().max(0.0) as u64;
            let pct = (clamped_util * 100.0).round().clamp(0.0, 999.0) as u16;
            (used, Some(pct))
        }
        (true, _) => {
            let used = view.total_tokens();
            let pct = ((used as f64 / context_window as f64) * 100.0)
                .round()
                .clamp(0.0, 999.0) as u16;
            (used, Some(pct))
        }
        (false, _) => (view.total_tokens(), None),
    };
    let cost_label = match view.total_cost_usd() {
        Some(cost) if cost.is_finite() && cost > 0.0 && cost < 0.01 => format!("${cost:.3}"),
        Some(cost) if cost.is_finite() => format!("${cost:.2}"),
        _ => String::from("$0.00"),
    };
    (used_tokens, context_window, percent, cost_label)
}

impl LiliaDesktopApp {
    pub(super) fn cycle_composer_mode_or_plan(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_tab().get_untracked().is_full_page() {
            return Ok(());
        }
        let plan_on = store.conversation().plan_mode_enabled().get_untracked();
        let perm = store.conversation().permission_mode().get_untracked();
        if !plan_on && perm == "ask" {
            self.set_task_permission_mode(window_id, cx, "full")?;
        } else if !plan_on {
            self.toggle_plan_mode(window_id, cx)?;
        } else {
            let current_task = store.shell().active_task_id().get_untracked();
            if let Ok(parsed_task) = TaskId::new(&current_task) {
                self.harness_read()
                    .set_task_plan_mode(&parsed_task, false)?;
            }
            store.conversation().plan_mode_enabled().set(false);
            self.set_task_permission_mode(window_id, cx, "ask")?;
        }
        Ok(())
    }

    pub(crate) fn try_navigate_prompt_history(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        up: bool,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        let current_draft = store.conversation().draft_prompt().get_untracked();
        if current_draft.contains('\n') {
            let caret = session
                .targets
                .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
                .and_then(|nid| {
                    cx.read(
                        Entity::<nana_ui::runtime::TextArea>::from_stable_id(nid),
                        |ta| ta.state.selection.focus.min(ta.state.value.len()),
                    )
                    .ok()
                });
            if let Some(pos) = caret {
                let pos = pos.min(current_draft.len());
                if up && current_draft[..pos].contains('\n') {
                    return Ok(false);
                }
                if !up && current_draft[pos..].contains('\n') {
                    return Ok(false);
                }
            }
        }
        if let Some(idx) = self.prompt_history_cursor
            && self
                .prompt_history
                .get(idx)
                .is_some_and(|entry| *entry != current_draft)
        {
            self.prompt_history_cursor = None;
        }
        if up {
            if self.prompt_history.is_empty() {
                return Ok(false);
            }
            let next_idx = match self.prompt_history_cursor {
                None => {
                    if !current_draft.trim().is_empty() {
                        return Ok(false);
                    }
                    self.prompt_history_stash = current_draft;
                    self.prompt_history.len() - 1
                }
                Some(idx) => idx.saturating_sub(1),
            };
            self.prompt_history_cursor = Some(next_idx);
            let next_text = self.prompt_history[next_idx].clone();
            self.set_active_draft_prompt(window_id, cx, next_text);
            cx.flush_reactive()?;
            Ok(true)
        } else {
            let Some(idx) = self.prompt_history_cursor else {
                return Ok(false);
            };
            if idx + 1 < self.prompt_history.len() {
                let next_idx = idx + 1;
                self.prompt_history_cursor = Some(next_idx);
                let next_text = self.prompt_history[next_idx].clone();
                self.set_active_draft_prompt(window_id, cx, next_text);
            } else {
                self.prompt_history_cursor = None;
                let restored = std::mem::take(&mut self.prompt_history_stash);
                self.set_active_draft_prompt(window_id, cx, restored);
            }
            cx.flush_reactive()?;
            Ok(true)
        }
    }

    pub(super) fn refresh_global_pending_interactions(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) {
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let tasks = guard.list_tasks().unwrap_or_default();
                let rows = collect_global_pending_interactions(&guard, &tasks);
                drop(guard);
                dispatch_ctx.dispatch(ShellMsg::GlobalPendingRefreshed(rows).into());
            });
            return;
        }
        let rows = {
            let guard = self.harness_read();
            let tasks = guard.list_tasks().unwrap_or_default();
            collect_global_pending_interactions(&guard, &tasks)
        };
        if let Some(session) = self.windows.get(&window_id)
            && session
                .store
                .shell()
                .global_pending_interactions()
                .get_untracked()
                != rows
        {
            session
                .store
                .shell()
                .global_pending_interactions()
                .set(rows);
        }
    }
}

pub(crate) fn search_messages_across_tasks(
    harness: &lilia_harness::LiliaHarnessRuntime,
    query: &str,
) -> BTreeMap<String, String> {
    let needle = query.trim().to_lowercase();
    let mut hits = BTreeMap::new();
    if needle.is_empty() {
        return hits;
    }
    let Ok(tasks) = harness.list_tasks() else {
        return hits;
    };
    for task in tasks {
        let Ok(messages) = harness.task_messages(&task.id) else {
            continue;
        };
        for msg in messages {
            let text = &msg.content;
            if let Some(match_char_idx) = find_case_insensitive_char_index(text, &needle) {
                let snippet = extract_match_snippet(text, match_char_idx, 56);
                hits.insert(task.id.as_str().to_owned(), snippet);
                break;
            }
        }
    }
    hits
}

fn find_case_insensitive_char_index(text: &str, lower_needle: &str) -> Option<usize> {
    if lower_needle.is_empty() {
        return Some(0);
    }
    let mut lowered = String::with_capacity(text.len());
    let mut lower_byte_to_orig_char: Vec<usize> = Vec::with_capacity(text.len());
    for (orig_char_idx, ch) in text.chars().enumerate() {
        for lc in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            let enc = lc.encode_utf8(&mut buf);
            for _ in 0..enc.len() {
                lower_byte_to_orig_char.push(orig_char_idx);
            }
            lowered.push(lc);
        }
    }
    let lower_byte_idx = lowered.find(lower_needle)?;
    lower_byte_to_orig_char.get(lower_byte_idx).copied()
}

fn extract_match_snippet(text: &str, match_char_idx: usize, max_chars: usize) -> String {
    let start_char = match_char_idx.saturating_sub(14);
    let snippet: String = text
        .chars()
        .skip(start_char)
        .take(max_chars)
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
        .collect();
    let trimmed = snippet.trim();
    if start_char > 0 {
        format!("…{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn collect_global_pending_interactions(
    harness: &lilia_harness::LiliaHarnessRuntime,
    tasks: &[ProductTask],
) -> Vec<crate::store::GlobalPendingInteractionRow> {
    let mut rows = Vec::new();
    for task in tasks {
        if matches!(
            task.status,
            lilia_harness::ProductTaskStatus::Done | lilia_harness::ProductTaskStatus::Cancelled
        ) {
            continue;
        }
        let approvals = harness
            .task_pending_approvals(&task.id)
            .map(|v| v.len())
            .unwrap_or(0);
        let interactions = harness
            .task_pending_interactions(&task.id)
            .map(|v| v.len())
            .unwrap_or(0);
        let total = approvals + interactions;
        if total > 0 {
            let kind_label = match (approvals > 0, interactions > 0) {
                (true, true) => format!("待审批 {approvals} · 待交互 {interactions}"),
                (true, false) => format!("待审批 {approvals}"),
                (false, true) => format!("待交互 {interactions}"),
                (false, false) => unreachable!(),
            };
            rows.push(crate::store::GlobalPendingInteractionRow {
                task_id: task.id.as_str().to_owned(),
                task_title: task.title.clone(),
                kind_label,
                count: total,
            });
        }
    }
    rows
}
