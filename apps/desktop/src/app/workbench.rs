use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use lilia_harness::{
    HarnessError, InteractionRequest, LiliaMode, LiliaTrajectoryView, ProductTask, Project,
    ProjectId, TaskId, WorkspaceSandbox,
};
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{
    ActionId, AppContext, CONTEXT_MODAL, CapturedStroke, Entity, KeyContext, KeymapMatch,
    OverlayHost, TextInputState, apply_appearance_event,
};
use nana_ui::settings::AppearanceEvent;
use nana_ui::theme::{ThemeAppearance, ThemeId, install_theme_tokens};
use nana_ui::RuntimeProgramContext;
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{KeyInput, KeyState, WindowId};

use crate::actions::{
    ACTION_COMPACT_SESSION, ACTION_FORK_SESSION, ACTION_NEW_TASK, ACTION_OPEN_PROJECT,
    ACTION_REFRESH_DIFF, ACTION_REFRESH_FILES, ACTION_REFRESH_RUNTIME, ACTION_STOP_GENERATION,
    ACTION_TOGGLE_INSPECTOR, ACTION_TOGGLE_PLAN_MODE, ACTION_TOGGLE_SIDEBAR, ACTION_TOGGLE_THEME,
    mode_for_action_id, tab_for_action_id,
};
use crate::composer::{
    ParsedSlashCommand, apply_mention_selection, parse_slash_command, persist_clipboard_image,
    persist_file_attachment, skill_rows_from_descriptors,
};
use crate::messages::{CodingMsg, ConversationMsg, DesktopMessage, ShellMsg, TaskSelectionPayload};
use crate::store::{
    ApprovalRow, ConversationStoreStoreFields, ProjectRow, SettingsSection,
    SettingsStoreStoreFields, ShellStoreStoreFields, SubagentRow, TaskRow, TelemetrySnapshot,
    TerminalRecordRow, ToolsStoreStoreFields, TrajectoryRow, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, WorkspaceLayoutPrefs, approval_rows_from_view,
    browser_host_request_rows_from_requests, browser_tab_rows_from_states,
    context_provider_rows_from_introspection, detected_env_rows_from_harness,
    diff_file_rows_from_result, git_status_entries_from_snapshot, git_status_summary_text,
    normalize_right_panel, provider_rows_from_profiles, remote_device_rows_from_status,
    runtime_scope_rows_from_introspection, runtime_tool_rows_from_introspection,
    subagent_rows_from_nodes, terminal_rows_from_task, trajectory_rows_from_view,
    user_plugin_rows_from_summaries,
};
use crate::timeline::{StepKind, TimelineRole, timeline_entries_from_harness};
use crate::view::{
    INSPECTOR_MAX_WIDTH_PX, INSPECTOR_MIN_WIDTH_PX, compute_breadcrumb_items,
    default_detail_width_for_viewport,
};

use super::coding::{collect_workspace_files, project_workspace_root};
use super::settings::{
    automation_row_from_spec, automation_run_row_from_record, custom_profile_row_from_named,
    memory_row_from_record, migration_run_row_from_record,
};
use super::terminal_browser::pty_tab_rows_from_sessions;
use super::{
    DesktopError, LiliaDesktopApp, ResolvedSelection, appearance_name, has_bound_workspace,
    interaction_rows_from_requests, write_appearance_settings_to_home,
    write_workspace_layout_prefs_to_home,
};

impl LiliaDesktopApp {
    pub(super) fn handle_shell_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: ShellMsg,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        let mut window_commands = Vec::new();
        match message {
            ShellMsg::RequestConfirm(action) => self.request_confirm(window_id, cx, action)?,
            ShellMsg::ConfirmPendingAction => self.confirm_pending_action(window_id, cx)?,
            ShellMsg::CancelPendingAction => self.cancel_pending_action(window_id, cx)?,
            ShellMsg::CloseCommandPalette => {
                self.close_command_palette(window_id, cx)?;
            }
            ShellMsg::MarkCommandPaletteClosed => {
                if let Some(session) = self.windows.get(&window_id)
                    && session
                        .store
                        .shell()
                        .command_palette_open()
                        .get_untracked()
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
            ShellMsg::SelectProject(project_id) => {
                self.select_project(window_id, cx, &project_id)?;
            }
            ShellMsg::SelectTask(task_id) => self.select_task(window_id, cx, &task_id)?,
            ShellMsg::PickProjectFolder => {
                if let Some(dispatch_ctx) = context.cloned() {
                    std::thread::spawn(move || {
                        let picked = lilia_platform::dialog::pick(lilia_platform::FileDialogRequest {
                            title: Some(String::from("选择本地项目目录")),
                            select_directories: true,
                            ..Default::default()
                        });
                        if let Some(path) = picked.into_iter().next() {
                            dispatch_ctx.dispatch(
                                ShellMsg::OpenProjectFolder(path.to_string_lossy().into_owned())
                                    .into(),
                            );
                        }
                    });
                }
            }
            ShellMsg::OpenProjectFolder(path) => {
                self.open_project_folder(window_id, cx, &path)?;
            }
            ShellMsg::NewTaskInProject(project_id) => {
                self.new_task_in_project(window_id, cx, &project_id)?;
            }
            ShellMsg::ToggleProjectCollapse(project_id) => {
                self.toggle_project_collapse(window_id, cx, &project_id)?;
            }
            ShellMsg::SetSidebarSearch(query) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.shell().sidebar_search().set(query);
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::ToggleDiffLayout => {
                self.toggle_diff_layout(window_id, cx)?;
                self.persist_workspace_layout_prefs(window_id);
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
            ShellMsg::TrayEventReceived(tray_event) => {
                window_commands = self.handle_tray_event(window_id, cx, tray_event)?;
            }
            ShellMsg::ProjectFolderOpened { result } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(window_commands);
                };
                let store = session.store;
                match result {
                    Ok(project_id) => {
                        if store.shell().active_tab().get_untracked().is_full_page() {
                            store.shell().active_tab().set(WorkbenchTab::Conversation);
                        }
                        self.select_project(window_id, cx, &project_id)?;
                        if let Some(session) = self.windows.get(&window_id) {
                            self.show_toast(session.store, "success", "已打开项目");
                            cx.flush_reactive()?;
                            self.sync_window_toast(window_id, cx)?;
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
            let confirm_open = session.store.shell().confirm_open().get_untracked();
            if include_palette_modal {
                let palette_open = session.store.shell().command_palette_open().get_untracked()
                    || self
                        .is_command_palette_active(window_id, cx)
                        .unwrap_or(false);
                if confirm_open || palette_open {
                    ctx.insert(CONTEXT_MODAL);
                }
            } else if !confirm_open {
                // `document_key_context` tags active runtime overlays (including the palette
                // itself) with `CONTEXT_MODAL`; omit it while searching palette commands so
                // workbench actions remain searchable unless a confirm modal is open.
                ctx.remove(CONTEXT_MODAL);
            }
        }
        ctx
    }

    pub(crate) fn persist_workspace_layout_prefs(&mut self, window_id: WindowId) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        let next = WorkspaceLayoutPrefs {
            sidebar_visible: store.shell().sidebar_visible().get_untracked(),
            inspector_visible: store.shell().inspector_visible().get_untracked(),
            diff_split_layout: store.shell().diff_split_layout().get_untracked(),
        };
        if next != self.layout_prefs {
            self.layout_prefs = next;
            let home = self.harness_read().paths().home().to_path_buf();
            if self.dispatch_context_for(window_id, None).is_some() {
                std::thread::spawn(move || {
                    let _ = write_workspace_layout_prefs_to_home(&home, &next);
                });
            } else {
                let _ = write_workspace_layout_prefs_to_home(&home, &next);
            }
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
            let (project_id, task_id, title) = self.create_bound_task(&current_project)?;
            self.sync_store_from_harness(
                store,
                Some(&project_id),
                Some(&task_id),
                Some(format!("已新建会话 {title}")),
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
        if store.shell().active_tab().get_untracked() != tab {
            store.shell().active_tab().set(tab);
        }
        if !store.shell().activity_focus_id().get_untracked().is_empty() {
            store.shell().activity_focus_id().set(String::new());
        }
        if tab.is_inspector_detail() {
            if store.shell().active_right_panel().get_untracked() != tab {
                store.shell().active_right_panel().set(tab);
            }
            if !store.shell().inspector_visible().get_untracked() {
                store.shell().inspector_visible().set(true);
            }
            self.apply_inspector_width_for_tab(store, tab);
        } else if tab == WorkbenchTab::Conversation && store.shell().inspector_visible().get_untracked() {
            store.shell().inspector_visible().set(false);
        }
        self.sync_tab_passive_data(store, tab)?;
        self.persist_workspace_layout_prefs(window_id);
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
        if store.shell().active_tab().get_untracked() != tab {
            store.shell().active_tab().set(tab);
        }
        if store.shell().activity_focus_id().get_untracked() != focus {
            store.shell().activity_focus_id().set(focus);
        }
        if tab.is_inspector_detail() {
            if store.shell().active_right_panel().get_untracked() != tab {
                store.shell().active_right_panel().set(tab);
            }
            if !store.shell().inspector_visible().get_untracked() {
                store.shell().inspector_visible().set(true);
            }
            self.apply_inspector_width_for_tab(store, tab);
        }
        self.sync_tab_passive_data(store, tab)?;
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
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
        let currently_open = store.shell().inspector_visible().get_untracked()
            && normalize_right_panel(store.shell().active_right_panel().get_untracked()) == panel
            && !store.shell().active_tab().get_untracked().is_full_page();
        if currently_open {
            return self.close_right_panel(window_id, cx);
        }
        if store.shell().active_right_panel().get_untracked() != panel {
            store.shell().active_right_panel().set(panel);
        }
        if store.shell().active_tab().get_untracked() != panel {
            store.shell().active_tab().set(panel);
        }
        if !store.shell().inspector_visible().get_untracked() {
            store.shell().inspector_visible().set(true);
        }
        self.sync_tab_passive_data(store, panel)?;
        self.apply_inspector_width_for_tab(store, panel);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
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
        if store.shell().inspector_visible().get_untracked() {
            store.shell().inspector_visible().set(false);
        }
        if !store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    fn apply_inspector_width_for_tab(&self, store: Store<WorkbenchStore>, tab: WorkbenchTab) {
        if store.shell().inspector_user_resized().get_untracked() || !tab.is_inspector_detail() {
            return;
        }
        let target_width = default_detail_width_for_viewport(self.viewport_width_px);
        if store.shell().inspector_width_px().get_untracked() != target_width {
            store.shell().inspector_width_px().set(target_width);
        }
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
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let next = !session.store.shell().sidebar_visible().get_untracked();
        session.store.shell().sidebar_visible().set(next);
        self.persist_workspace_layout_prefs(window_id);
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
        let home = self.harness_read().paths().home().to_path_buf();
        if self.dispatch_context_for(window_id, None).is_some() {
            std::thread::spawn(move || {
                let _ = std::fs::write(home.join("appearance.theme"), theme_str);
            });
        } else {
            let _ = std::fs::write(home.join("appearance.theme"), theme_str);
        }
        install_theme_tokens(cx, appearance, self.theme_tokens())?;
        if let Some(session) = self.windows.get(&window_id)
            && session.store.shell().theme_name().get_untracked() != theme_str
        {
            session.store.shell().theme_name().set(theme_str.to_owned());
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
        if !apply_appearance_event(&mut theme_id, &mut self.appearance_settings, event) {
            return Ok(());
        }
        self.appearance = if theme_id.as_str() == "nana.light" {
            ThemeAppearance::Light
        } else {
            ThemeAppearance::Dark
        };
        let theme_str = appearance_name(self.appearance);
        let home = self.harness_read().paths().home().to_path_buf();
        let settings_snapshot = self.appearance_settings;
        if self.dispatch_context_for(window_id, None).is_some() {
            std::thread::spawn(move || {
                let _ = std::fs::write(home.join("appearance.theme"), theme_str);
                let _ = write_appearance_settings_to_home(&home, &settings_snapshot);
            });
        } else {
            let _ = std::fs::write(home.join("appearance.theme"), theme_str);
            let _ = write_appearance_settings_to_home(&home, &settings_snapshot);
        }
        install_theme_tokens(cx, self.appearance, self.theme_tokens())?;
        if let Some(session) = self.windows.get(&window_id) {
            if session.store.shell().theme_name().get_untracked() != theme_str {
                session.store.shell().theme_name().set(theme_str.to_owned());
            }
            if session.store.shell().appearance_settings().get_untracked() != self.appearance_settings {
                session
                    .store
                    .shell().appearance_settings()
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
        let next = !store.shell().inspector_visible().get_untracked();
        store.shell().inspector_visible().set(next);
        if next {
            let panel = normalize_right_panel(store.shell().active_right_panel().get_untracked());
            if store.shell().active_right_panel().get_untracked() != panel {
                store.shell().active_right_panel().set(panel);
            }
            if !store.shell().active_tab().get_untracked().is_full_page() {
                store.shell().active_tab().set(panel);
            }
            self.sync_tab_passive_data(store, panel)?;
            self.apply_inspector_width_for_tab(store, panel);
        } else if !store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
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
            session.store.shell().inspector_width_px().set(clamped);
        }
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
            .shell().projects()
            .get_untracked()
            .into_iter()
            .find(|p| p.id == project_id)
            .map(|p| p.name)
            .unwrap_or_default();
        store.shell().renaming_task_id().set(String::new());
        store.shell().renaming_project_id().set(project_id.to_owned());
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
            .shell().tasks()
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
        self.harness_read().delete_task(&tid)?;

        if store.conversation().generating_task_id().get_untracked() == task_id {
            store.conversation().is_generating().set(false);
            store.conversation().generating_task_id().set(String::new());
            store.conversation().streaming_reply_text().set(String::new());
            store.conversation().streaming_reasoning_text().set(String::new());
            store.conversation().streaming_status_label().set(String::new());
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

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let trimmed_owned = trimmed.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = open_project_folder_blocking(&guard, &trimmed_owned);
                drop(guard);
                dispatch_ctx.dispatch(ShellMsg::ProjectFolderOpened { result: res }.into());
            });
            return Ok(());
        }

        let guard = self.harness_read();
        let project_id = open_project_folder_blocking(&guard, trimmed)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
        let tasks = guard.list_tasks()?;
        drop(guard);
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
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "success", "已打开项目");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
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
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        if !store.shell().activity_focus_id().get_untracked().is_empty() {
            store.shell().activity_focus_id().set(String::new());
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
        let mut collapsed = store.shell().collapsed_project_ids().get_untracked();
        if collapsed.iter().any(|id| id == project_id) {
            collapsed.retain(|id| id != project_id);
        } else {
            collapsed.push(project_id.to_owned());
        }
        store.shell().collapsed_project_ids().set(collapsed);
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
                dispatch_ctx.dispatch(
                    ConversationMsg::AttachmentsPrepared { rows, toast }.into(),
                );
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
            store.conversation().composer_attachments().set(attachments);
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                if let Ok(Some(image)) = lilia_platform::clipboard::read_image() {
                    let msg = match persist_clipboard_image(&home, &image) {
                        Ok(row) => ConversationMsg::AttachmentsPrepared {
                            rows: vec![row],
                            toast: Some((
                                "success",
                                format!("已粘贴剪贴板图片 ({}×{})", image.width, image.height),
                            )),
                        },
                        Err(err) => ConversationMsg::AttachmentsPrepared {
                            rows: Vec::new(),
                            toast: Some(("warning", err)),
                        },
                    };
                    dispatch_ctx.dispatch(msg.into());
                    return;
                }
                if let Ok(paths) = lilia_platform::clipboard::read_file_paths()
                    && !paths.is_empty()
                {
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
                    dispatch_ctx.dispatch(
                        ConversationMsg::AttachmentsPrepared { rows, toast }.into(),
                    );
                    return;
                }
                dispatch_ctx.dispatch(
                    ConversationMsg::AttachmentsPrepared {
                        rows: Vec::new(),
                        toast: Some(("info", String::from("剪贴板中没有可粘贴的图片或文件"))),
                    }
                    .into(),
                );
            });
            return Ok(true);
        }
        if let Ok(Some(image)) = lilia_platform::clipboard::read_image() {
            match persist_clipboard_image(&home, &image) {
                Ok(row) => {
                    let mut attachments = store.conversation().composer_attachments().get_untracked();
                    attachments.push(row);
                    store.conversation().composer_attachments().set(attachments);
                    let msg = format!("已粘贴剪贴板图片 ({}×{})", image.width, image.height);
                    self.show_toast(store, "success", msg);
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                    return Ok(true);
                }
                Err(err) => {
                    self.show_toast(store, "warning", err);
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                    return Ok(false);
                }
            }
        }
        if let Ok(paths) = lilia_platform::clipboard::read_file_paths()
            && !paths.is_empty()
        {
            let added = self.attach_composer_files(window_id, cx, paths)?;
            return Ok(added > 0);
        }
        self.show_toast(store, "info", "剪贴板中没有可粘贴的图片或文件");
        let _ = cx.flush_reactive();
        Ok(false)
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
                        if let Some(file_name) = Path::new(&stored).file_name().and_then(|n| n.to_str())
                            && let Ok(resolved) = sandbox.resolve_existing(file_name)
                        {
                            let _ = std::fs::remove_file(&resolved);
                        }
                    }
                }
            });
            store.conversation().composer_attachments().set(attachments);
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
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let draft = store.conversation().draft_prompt().get_untracked();
        let updated = apply_mention_selection(&draft, rel_path);
        store.conversation().draft_prompt().set(updated);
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
                let result = match events {
                    Err(err) => Err(err.to_string()),
                    Ok(events) => {
                        let jsonl = build_trajectory_jsonl(&events, &fallback_rows);
                        if jsonl.is_empty() {
                            Err(String::from("当前任务暂无可导出的执行轨迹记录"))
                        } else {
                            let default_name = format!("{safe_task}.jsonl");
                            let picked = lilia_platform::dialog::save(
                                lilia_platform::FileDialogRequest {
                                    title: Some(String::from("导出执行轨迹")),
                                    ..Default::default()
                                },
                                &default_name,
                            );
                            match picked.into_iter().next() {
                                None => Ok(None),
                                Some(target) => write_atomic_trajectory_file(&target, &jsonl)
                                    .map(|()| Some(target.to_string_lossy().into_owned())),
                            }
                        }
                    }
                };
                dispatch_ctx.dispatch(CodingMsg::TrajectoryExportCompleted { result }.into());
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
            return Ok(false);
        };

        store.conversation().draft_prompt().set(String::new());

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
                self.compact_active_session(window_id, cx)?;
                Ok(true)
            }
            ParsedSlashCommand::Fork => {
                self.fork_task_at_turn(window_id, cx, None)?;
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
                    store.conversation().draft_prompt().set(prompt);
                    self.show_toast(store, "info", format!("已载入技能 `{name}`"));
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

    pub fn open_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let key_ctx = self.key_context_for_palette(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        if session.store.shell().confirm_open().get_untracked() || self.pending_confirm_action.is_some() {
            return Ok(false);
        }
        let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? else {
            return Ok(false);
        };
        let items = session
            .registry
            .palette_items("", &key_ctx, Some(&session.keymap));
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
        let key_ctx = self.key_context_for_palette(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let items = session
            .registry
            .palette_items(query, &key_ctx, Some(&session.keymap));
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
        }) || self.is_command_palette_active(window_id, cx)?;

        if primary && !key.modifiers.shift && lower == "v" && !modal_open {
            let on_conversation = self
                .windows
                .get(&window_id)
                .is_some_and(|s| !s.store.shell().active_tab().get_untracked().is_full_page());
            if on_conversation && self.paste_clipboard_attachments(window_id, cx)? {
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
            && ((!key.modifiers.shift && lower == "k") || (key.modifiers.shift && lower == "p"))
        {
            return self.toggle_command_palette(window_id, cx);
        }

        if logical == "Escape" {
            if self.is_command_palette_active(window_id, cx)? {
                return self.close_command_palette(window_id, cx);
            }
            if self.windows.get(&window_id).is_some_and(|s| {
                s.store
                    .tools()
                    .browser_image_preview_open()
                    .get_untracked()
            }) {
                return self.close_browser_image_preview(window_id, cx);
            }
            let Some(session) = self.windows.get(&window_id) else {
                return Ok(false);
            };
            let store = session.store;
            if store.shell().confirm_open().get_untracked() {
                return Ok(false);
            }
            if !store.shell().renaming_project_id().get_untracked().is_empty()
                || !store.shell().renaming_task_id().get_untracked().is_empty()
            {
                self.cancel_rename(window_id, cx)?;
                return Ok(true);
            }
            if store.conversation().editing_user_turn_index().get_untracked().is_some() {
                self.cancel_edit_user_message(window_id, cx)?;
                return Ok(true);
            }
            if !store.conversation().is_generating().get_untracked() {
                if store.shell().toast_visible().get_untracked() {
                    self.dismiss_toast(window_id, cx)?;
                    return Ok(true);
                }
                return Ok(false);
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
                !s.store.tools().selected_file_path().get_untracked().is_empty()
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
                (guard.task_messages(&task_id), guard.task_trajectory(&task_id))
            }
        {
            let next = timeline_entries_from_harness(
                &messages,
                Some(&trajectory),
                &self.expanded_timeline_ids,
            );
            if !next.is_empty() || store.conversation().timeline_entries().get_untracked().is_empty() {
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
            .conversation().timeline_entries()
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
        store.conversation().draft_prompt().set(next);
        self.show_toast(store, "info", "已引用到输入框");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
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
            .conversation().timeline_entries()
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
            .conversation().timeline_entries()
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
                .tools().diff_files()
                .get_untracked()
                .into_iter()
                .map(|file| file.path)
                .chain(
                    store
                        .tools().git_entries()
                        .get_untracked()
                        .into_iter()
                        .map(|entry| entry.path),
                )
                .find(|path| !path.is_empty() && haystack.contains(path.as_str())),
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

        self.open_activity_detail(window_id, cx, target_tab, focus_id)
    }

    pub fn apply_launch_request(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        request: lilia_platform::launcher::LaunchRequest,
    ) -> Result<(), DesktopError> {
        if request.is_empty() {
            return Ok(());
        }
        if let Some(project_path) = request.project_path {
            let path_str = project_path.to_string_lossy().into_owned();
            self.open_project_folder(window_id, cx, &path_str)?;
        }
        if let Some(mode_name) = request.mode {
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
        if let Some(title) = request.new_task_title {
            let trimmed = title.trim();
            if !trimmed.is_empty()
                && let Some(session) = self.windows.get(&window_id)
            {
                let store = session.store;
                let current_project = store.shell().active_project_id().get_untracked();
                let project = self.ensure_target_project(&current_project)?;
                let created = self.harness_read().create_task(Some(&project.id), trimmed)?;
                let _ = self.harness_read().ensure_task_session(&created.id)?;
                if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
                    store.shell().active_tab().set(WorkbenchTab::Conversation);
                }
                self.sync_store_from_harness(
                    store,
                    Some(project.id.as_str()),
                    Some(created.id.as_str()),
                    Some(format!("已创建任务：{trimmed}")),
                )?;
                self.show_toast(store, "success", format!("已创建任务：{trimmed}"));
                self.sync_breadcrumb(window_id, cx)?;
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
            }
        }
        if let Some(import_path) = request.import_legacy_path
            && let Some(session) = self.windows.get(&window_id)
        {
            let store = session.store;
            let path_str = import_path.to_string_lossy().into_owned();
            store.settings().draft_legacy_db_path().set(path_str);
            self.select_settings_section(window_id, cx, SettingsSection::DataImport)?;
            if import_path.exists() {
                let _ = self.preview_legacy_import_action(window_id, cx);
            } else {
                let msg = format!("指定的旧数据路径不存在：{}", import_path.display());
                self.show_toast(store, "warning", msg);
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
            }
        }
        Ok(())
    }

    pub(super) fn create_bound_task(
        &self,
        preferred_project_id: &str,
    ) -> Result<(String, String, String), DesktopError> {
        let project = self.ensure_target_project(preferred_project_id)?;
        let seq = self.next_task_seq.fetch_add(1, Ordering::Relaxed);
        let title = format!("Task #{seq}");
        let created_task = self.harness_read().create_task(Some(&project.id), &title)?;
        let _ = self.harness_read().ensure_task_session(&created_task.id)?;
        Ok((
            project.id.as_str().to_owned(),
            created_task.id.as_str().to_owned(),
            title,
        ))
    }

    fn ensure_target_project(&self, preferred_project_id: &str) -> Result<Project, DesktopError> {
        let projects = self.harness_read().list_projects()?;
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
            .unwrap_or_else(|| self.harness_read().paths().home().display().to_string());
        Ok(self
            .harness_read()
            .create_project("Default Workspace", Some(&default_root))?)
    }

    pub(super) fn build_initial_store_inner(
        &self,
        defer_heavy_io: bool,
    ) -> Result<WorkbenchStore, DesktopError> {
        let guard = self.harness_read();
        let projects = guard.list_projects()?;
        let tasks = guard.list_tasks()?;
        let ResolvedSelection {
            project_id: active_project_id,
            task_id: active_task_id,
            messages,
            trajectory_view,
            subagents,
        } = resolve_selection_with_harness(&guard, &projects, &tasks, None, None)?;
        let provider_ready = if defer_heavy_io {
            false
        } else {
            guard.has_registered_provider()
        };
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
        initial.shell.theme_name = appearance_name(self.appearance).to_owned();
        initial.shell.appearance_settings = self.appearance_settings;
        initial.shell.sidebar_visible = self.layout_prefs.sidebar_visible;
        initial.shell.inspector_visible = self.layout_prefs.inspector_visible;
        initial.shell.diff_split_layout = self.layout_prefs.diff_split_layout;

        if !active_task_id.is_empty()
            && let Ok(parsed_task) = TaskId::new(&active_task_id)
        {
            initial.conversation.plan_mode_enabled = guard.is_task_plan_mode(&parsed_task);
            if let Ok(interactions) = guard.task_pending_interactions(&parsed_task) {
                let (ask_rows, plan_rows) = interaction_rows_from_requests(&interactions);
                initial.conversation.pending_ask_users = ask_rows;
                initial.conversation.pending_plan_reviews = plan_rows;
            }
        }

        initial.tools.subagents = subagent_rows_from_nodes(&subagents);

        if !defer_heavy_io {
            let providers = guard.list_provider_profiles()?;
            initial.settings.providers = provider_rows_from_profiles(&providers);
            initial.settings.detected_env_providers =
                detected_env_rows_from_harness(&guard.detect_env_providers());
        }

        let introspection = guard.inspect_runtime()?;
        initial.settings.runtime_active_mode = introspection.active_mode.clone();
        initial.settings.runtime_scopes = runtime_scope_rows_from_introspection(&introspection);
        initial.settings.runtime_tools = runtime_tool_rows_from_introspection(&introspection);
        initial.settings.runtime_context_providers =
            context_provider_rows_from_introspection(&introspection);
        initial.settings.user_plugins = user_plugin_rows_from_summaries(&introspection.user_plugins);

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
            store.conversation().active_mode().set(mode_str);
        }
        let (plan_enabled, interactions) = if !active_task_id.is_empty()
            && let Ok(parsed_task) = TaskId::new(&active_task_id)
        {
            (
                guard.is_task_plan_mode(&parsed_task),
                guard
                    .task_pending_interactions(&parsed_task)
                    .unwrap_or_default(),
            )
        } else {
            (false, Vec::new())
        };
        let provider_ready = guard.has_registered_provider();
        if store.settings().provider_ready().get_untracked() != provider_ready {
            store.settings().provider_ready().set(provider_ready);
        }

        let project_switched = self.apply_task_selection_to_store(
            store,
            &projects,
            &tasks,
            &active_project_id,
            &active_task_id,
            plan_enabled,
            &interactions,
            &messages,
            trajectory_view.as_ref(),
            &subagents,
        );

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
        &self,
        store: Store<WorkbenchStore>,
        projects: &[Project],
        tasks: &[ProductTask],
        active_project_id: &str,
        active_task_id: &str,
        plan_enabled: bool,
        interactions: &[InteractionRequest],
        messages: &[lilia_harness::AgentMessage],
        trajectory_view: Option<&LiliaTrajectoryView>,
        subagents: &[lilia_harness::SubagentNode],
    ) -> bool {
        let project_switched = store.shell().active_project_id().get_untracked() != active_project_id;
        if project_switched {
            store.shell().active_project_id().set(active_project_id.to_owned());
            if !store.tools().selected_file_path().get_untracked().is_empty() {
                store.tools().selected_file_path().set(String::new());
            }
            if !store.tools().selected_file_content().get_untracked().is_empty() {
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
            if !store.tools().selected_file_language().get_untracked().is_empty() {
                store.tools().selected_file_language().set(String::new());
            }
            if !store.tools().lsp_diagnostics().get_untracked().is_empty() {
                store.tools().lsp_diagnostics().set(Vec::new());
            }
        }
        let task_switched = store.shell().active_task_id().get_untracked() != active_task_id;
        if task_switched {
            store.shell().active_task_id().set(active_task_id.to_owned());
            if !store.shell().activity_focus_id().get_untracked().is_empty() {
                store.shell().activity_focus_id().set(String::new());
            }
        }
        if project_switched || task_switched {
            if store.conversation().editing_user_turn_index().get_untracked().is_some() {
                store.conversation().editing_user_turn_index().set(None);
            }
            if !store.conversation().ask_user_selected().get_untracked().is_empty() {
                store.conversation().ask_user_selected().set(Vec::new());
            }
            if !store.conversation().ask_user_free_texts().get_untracked().is_empty() {
                store.conversation().ask_user_free_texts().set(BTreeMap::new());
            }
            if !store.conversation().plan_revision_feedbacks().get_untracked().is_empty() {
                store.conversation().plan_revision_feedbacks().set(BTreeMap::new());
            }
        }
        let (ask_rows, plan_rows) = interaction_rows_from_requests(interactions);
        if store.conversation().plan_mode_enabled().get_untracked() != plan_enabled {
            store.conversation().plan_mode_enabled().set(plan_enabled);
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
        if store.conversation().pending_approval_count().get_untracked() != pending_count {
            store.conversation().pending_approval_count().set(pending_count);
        }
        let total_events = trajectory_view.map(|view| view.total_events).unwrap_or(0);
        if store.conversation().timeline_event_count().get_untracked() != total_events {
            store.conversation().timeline_event_count().set(total_events);
        }

        let telemetry = TelemetrySnapshot::from_view(trajectory_view);
        if store.settings().total_tokens().get_untracked() != telemetry.total_tokens {
            store.settings().total_tokens().set(telemetry.total_tokens);
        }
        if store.settings().cache_read_tokens().get_untracked() != telemetry.cache_read_tokens {
            store.settings().cache_read_tokens().set(telemetry.cache_read_tokens);
        }
        if store.settings().cache_creation_tokens().get_untracked() != telemetry.cache_creation_tokens {
            store
                .settings()
                .cache_creation_tokens()
                .set(telemetry.cache_creation_tokens);
        }
        if store.settings().cache_hit_label().get_untracked() != telemetry.cache_hit_label {
            store.settings().cache_hit_label().set(telemetry.cache_hit_label);
        }

        let project_rows: Vec<ProjectRow> = projects.iter().map(ProjectRow::from_project).collect();
        if store.shell().projects().get_untracked() != project_rows {
            store.shell().projects().set(project_rows);
        }

        let task_rows: Vec<TaskRow> = tasks.iter().map(TaskRow::from_task).collect();
        if store.shell().tasks().get_untracked() != task_rows {
            store.shell().tasks().set(task_rows);
        }

        let timeline_entries = timeline_entries_from_harness(
            messages,
            trajectory_view,
            &self.expanded_timeline_ids,
        );
        if store.conversation().timeline_entries().get_untracked() != timeline_entries {
            store.conversation().timeline_entries().set(timeline_entries);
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

        project_switched
    }

    pub(super) fn sync_active_task_projection(
        &self,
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
        let (plan_enabled, interactions) = if !active_task_id.is_empty()
            && let Ok(parsed_task) = TaskId::new(&active_task_id)
        {
            (
                guard.is_task_plan_mode(&parsed_task),
                guard
                    .task_pending_interactions(&parsed_task)
                    .unwrap_or_default(),
            )
        } else {
            (false, Vec::new())
        };
        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        guard.set_active_workspace_root(active_workspace);
        drop(guard);
        self.apply_task_selection_to_store(
            store,
            &projects,
            &tasks,
            &active_project_id,
            &active_task_id,
            plan_enabled,
            &interactions,
            &messages,
            trajectory_view.as_ref(),
            &subagents,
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
            ) else {
                return;
            };
            let (plan_mode, interactions) = if !task_id.is_empty()
                && let Ok(parsed_task) = TaskId::new(&task_id)
            {
                (
                    guard.is_task_plan_mode(&parsed_task),
                    guard
                        .task_pending_interactions(&parsed_task)
                        .unwrap_or_default(),
                )
            } else {
                (false, Vec::new())
            };
            let active_workspace = projects
                .iter()
                .find(|project| project.id.as_str() == project_id)
                .and_then(project_workspace_root);
            guard.set_active_workspace_root(active_workspace);
            drop(guard);
            dispatch_ctx.dispatch(
                ShellMsg::TaskSelectionLoaded(Box::new(TaskSelectionPayload {
                    projects,
                    tasks,
                    project_id,
                    task_id,
                    plan_mode,
                    messages,
                    trajectory: trajectory_view,
                    subagents,
                    interactions,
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
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_switched = self.apply_task_selection_to_store(
            store,
            &payload.projects,
            &payload.tasks,
            &payload.project_id,
            &payload.task_id,
            payload.plan_mode,
            &payload.interactions,
            &payload.messages,
            payload.trajectory.as_ref(),
            &payload.subagents,
        );
        self.sync_browser_viewport(store, None);
        if project_switched || store.shell().active_tab().get_untracked() == WorkbenchTab::Files {
            self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
        }
        if project_switched {
            self.refresh_diff_with_ctx(window_id, cx, context)?;
        }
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
        let aborted = self.harness_read().abort_subagent(&parsed_task, subagent_id)?;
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
            .map(|(idx, entry)| {
                let role = match entry.role.as_str() {
                    "user" => String::from("委派"),
                    "assistant" => String::from("回复"),
                    "tool" => String::from("工具"),
                    other => other.to_owned(),
                };
                crate::store::SubagentTranscriptRow {
                    id: format!("{subagent_id}:{idx}"),
                    role,
                    content: entry.content,
                }
            })
            .collect();
        store.tools().expanded_subagent_id().set(subagent_id.to_owned());
        store.tools().active_subagent_transcript().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }
}

fn store_mark_resized(store: Store<WorkbenchStore>, clamped: u32) -> bool {
    if !store.shell().inspector_user_resized().get_untracked() {
        store.shell().inspector_user_resized().set(true);
    }
    store.shell().inspector_width_px().get_untracked() != clamped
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
            projects
                .first()
                .map(|project| project.id.as_str().to_owned())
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

fn write_atomic_trajectory_file(target: &Path, jsonl: &str) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("创建轨迹导出目录失败: {err}"))?;
    }
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("trajectory.jsonl");
    let tmp = target.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, jsonl.as_bytes())
        .map_err(|err| format!("写入轨迹临时文件失败: {err}"))?;
    std::fs::rename(&tmp, target).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存轨迹文件失败: {err}")
    })?;
    Ok(())
}
