mod composer_and_palette;
mod dock_and_theme;
mod projects_conversations;
mod sidebar_search;
mod timeline_and_media;

use sidebar_search::LabelEdit;
pub(in crate::app) use sidebar_search::SidebarSearch;

pub(in crate::app) use dock_and_theme::{
    hide_all_dock_panes_in_store, is_same_or_descendant, parse_right_panel,
    set_top_horizontal_split_ratio,
};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use lilia_contracts::ProjectArchiveState;
use lilia_harness::{
    ConversationId, ConversationRunState, HarnessError, InteractionRequest, LiliaHarnessRuntime,
    LiliaMode, LiliaProviderProfile, LiliaTrajectoryView, ProductConversation, Project, ProjectId,
    ReasoningEffort, WorkspaceSandbox,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::command::CONTEXT_SURFACE_INPUT;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui::runtime::{
    ActionId, AppContext, Breadcrumb, CONTEXT_MODAL, CONTEXT_TEXT_INPUT, CapturedStroke, Dock,
    DockAxis, DockNode, Entity, KeyContext, KeymapMatch, OverlayHost, StableNodeId, TextInputState,
    apply_appearance_event,
};
use nana_ui::settings::AppearanceEvent;
use nana_ui::theme::{ThemeAppearance, ThemeId, install_theme_definition};
use nana_ui_platform::host::WindowCommand;
use nana_ui_platform::{KeyInput, KeyState, WindowId};

use crate::actions::{
    ACTION_COMPACT_SESSION, ACTION_CYCLE_EXECUTION, ACTION_FIND_IN_CONVERSATION,
    ACTION_FORK_SESSION, ACTION_NEW_CONVERSATION, ACTION_OPEN_PROJECT, ACTION_REFRESH_DIFF,
    ACTION_REFRESH_FILES, ACTION_REFRESH_RUNTIME, ACTION_RESET_LAYOUT, ACTION_STOP_GENERATION,
    ACTION_TOGGLE_INSPECTOR, ACTION_TOGGLE_PLAN_MODE, ACTION_TOGGLE_SIDEBAR,
    ACTION_TOGGLE_TERMINAL, ACTION_TOGGLE_THEME, mode_for_action_id, tab_for_action_id,
};
use crate::composer::{
    AddedFiles, ParsedSlashCommand, add_files, add_from_clipboard, append_mention,
    apply_mention_selection, parse_slash_command, skill_rows_from_descriptors,
    unrecognized_slash_command,
};
use crate::messages::{
    ArchivedConversationUndoItem, CodingMsg, ConversationCheckpointInfo, ConversationMsg,
    ConversationSelectionPayload, DesktopMessage, PendingConfirmAction, SettingsMsg, ShellMsg,
    TerminalBrowserMsg, WorkplaceMsg, WorktreeEnd,
};
use crate::store::{
    ApprovalRow, BrowserStoreStoreFields, ComposerStoreStoreFields, ConversationModes,
    ConversationOverlaysStoreStoreFields, ConversationRow, ConversationStoreStoreFields, FileDrag,
    FilesStoreStoreFields, GitStoreStoreFields, InteractionsStoreStoreFields,
    LiveStreamStoreStoreFields, ModalSurface, NewConversationChoice, OutputsStoreStoreFields,
    ProjectRow, SelectionLoad, SessionStoreStoreFields, SettingsSection, SettingsStoreStoreFields,
    ShellStoreStoreFields, SubagentRow, SubagentsStoreStoreFields, TelemetrySnapshot,
    TerminalRecordRow, TerminalStoreStoreFields, TimelineStoreStoreFields, ToolsStoreStoreFields,
    TrajectoryRow, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab, activate_dock_tab,
    active_modal_untracked, approval_rows_from_view, browser_host_request_rows_from_requests,
    browser_tab_rows_from_states, context_provider_rows_from_introspection, default_dock_hidden,
    default_dock_root, detected_env_rows_from_harness, diff_file_rows_from_result, dock_id_for_tab,
    git_status_entries_from_snapshot, git_status_summary_text, has_blocking_interaction_untracked,
    is_dock_pane_front_untracked, is_dock_pane_open_untracked, lilia_permission_mode_key,
    normalize_right_panel, parse_lilia_permission_mode, provider_rows_from_profiles,
    remote_device_rows_from_status, runtime_scope_rows_from_introspection,
    runtime_tool_rows_from_introspection, subagent_rows, tab_for_dock_id,
    terminal_rows_from_conversation, trajectory_rows_from_view, user_plugin_rows_from_summaries,
};
use crate::timeline::{StepKind, TimelineRole, attach_checkpoints_to_timeline};
use crate::view::{
    INSPECTOR_MAX_WIDTH_PX, INSPECTOR_MIN_WIDTH_PX, SIDEBAR_MAX_WIDTH_PX, SIDEBAR_MIN_WIDTH_PX,
    compute_breadcrumb_items,
};

use super::coding::{collect_workspace_files, project_workspace_root, workspace_root};
use super::file_dialog::FileDialogPurpose;
use super::settings::{custom_profile_rows, migration_run_row_from_record};
use super::terminal_browser::pty_tab_rows_from_sessions;
use super::{
    DesktopError, LiliaDesktopApp, PendingToastAction, ResolvedSelection, ThemePreference,
    appearance_name, interaction_rows_from_requests, write_appearance_settings_to_home,
    write_theme_preference_to_home,
};
use crate::plugin_results::PanelKey;
use crate::store::PluginsStoreStoreFields;
use crate::store::WorkplaceStore;
use crate::store::active_workspace_id;
use lilia_contracts::ConversationWorkspace;
use lilia_harness::{WindowWorkspace, WorkspaceRef};

/// Trying again only helps if the database is not damaged.
fn load_failure(error: &DesktopError) -> String {
    match error {
        DesktopError::Harness(error @ HarnessError::DatabaseDamaged) => error.user_message(),
        _ => "会话加载失败，请重试".into(),
    }
}

/// What a window shows with `conversation_id`: its worktree, or the directory of the project.
fn shown_workspace(
    guard: &LiliaHarnessRuntime,
    window: u64,
    project: Option<PathBuf>,
    conversation_id: &str,
) -> WindowWorkspace {
    let worktree = ConversationId::new(conversation_id)
        .ok()
        .and_then(|conversation| guard.conversation_workspace(&conversation).ok())
        .and_then(|workspace| match workspace {
            ConversationWorkspace::Worktree(worktree) => Some(worktree.directory.into()),
            _ => None,
        });
    WindowWorkspace {
        window,
        directory: worktree.or_else(|| project.clone()),
        project,
    }
}

/// Starting servers takes a while, for which the harness is not kept locked.
pub(in crate::app) fn reconcile_servers(
    harness: &std::sync::RwLock<LiliaHarnessRuntime>,
    workspace: &WindowWorkspace,
    dispatch_ctx: &RuntimeProgramContext<DesktopMessage>,
) {
    let engine = harness
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .shared_engine();
    engine.reconcile_servers(workspace);
    let rows = crate::app::settings::collect_mcp_server_rows(
        &harness.read().unwrap_or_else(|e| e.into_inner()),
        workspace,
    );
    dispatch_ctx.dispatch(
        crate::messages::SettingsMsg::McpRowsLoaded {
            rows,
            toast: None,
            clear_draft: false,
        }
        .into(),
    );
}

/// What the settings of `project` say of its new conversations.
fn project_choice(project: &Project) -> NewConversationChoice {
    let set = |key: &str| {
        let value = project.settings.values.get(key)?;
        (!value.trim().is_empty()).then_some(value.as_str())
    };
    NewConversationChoice {
        permission: set("default_permission_mode").map(parse_lilia_permission_mode),
        reasoning_effort: set("default_reasoning_effort").map(parse_reasoning_effort),
        plan: set("default_plan_mode")
            .is_some_and(|value| value == "true")
            .then_some(true),
    }
}

pub(in crate::app) fn apply_project_defaults(
    guard: &LiliaHarnessRuntime,
    project: &Project,
    conversation_id: &ConversationId,
) -> Result<(), HarnessError> {
    let NewConversationChoice {
        permission,
        reasoning_effort,
        plan,
    } = project_choice(project);
    if let Some(mode) = permission {
        guard.set_conversation_lilia_permission_mode(conversation_id, mode)?;
    }
    if let Some(effort) = reasoning_effort {
        guard.set_conversation_reasoning_effort(conversation_id, effort)?;
    }
    if let Some(plan) = plan {
        guard.set_conversation_plan_mode(conversation_id, plan)?;
    }
    Ok(())
}

/// None is left behind if it cannot be prepared.
pub(super) fn create_prepared_conversation(
    guard: &LiliaHarnessRuntime,
    project: &ProjectId,
    title: &str,
    prepare: impl FnOnce(&ConversationId) -> Result<(), HarnessError>,
) -> Result<ConversationId, HarnessError> {
    let id = guard.create_conversation(Some(project), title)?.id;
    let prepared = guard.ensure_conversation_session(&id);
    if let Err(error) = prepared.and_then(|_| prepare(&id)) {
        let _ = guard.delete_conversation(&id);
        return Err(error);
    }
    Ok(id)
}

/// How a new conversation of `project` works: as chosen on its page, else as the project says,
/// else as everywhere.
fn new_conversation_modes(
    guard: &LiliaHarnessRuntime,
    project: Option<&Project>,
    choice: NewConversationChoice,
) -> ConversationModes {
    let default = project.map(project_choice).unwrap_or_default();
    ConversationModes {
        permission: choice
            .permission
            .or(default.permission)
            .unwrap_or_else(|| guard.global_lilia_permission_mode()),
        reasoning_effort: choice
            .reasoning_effort
            .or(default.reasoning_effort)
            .unwrap_or_else(|| guard.default_reasoning_effort()),
        plan: choice.plan.or(default.plan).unwrap_or_default(),
    }
}

fn conversation_modes(
    guard: &LiliaHarnessRuntime,
    conversation_id: &ConversationId,
) -> ConversationModes {
    ConversationModes {
        permission: guard.conversation_lilia_permission_mode(conversation_id),
        reasoning_effort: guard.conversation_reasoning_effort(conversation_id),
        plan: guard.is_conversation_plan_mode(conversation_id),
    }
}

fn shown_modes(store: Store<WorkbenchStore>) -> ConversationModes {
    let composer = store.conversation().composer();
    ConversationModes {
        permission: parse_lilia_permission_mode(&composer.permission_mode().get_untracked()),
        reasoning_effort: parse_reasoning_effort(
            &composer.conversation_reasoning_effort().get_untracked(),
        ),
        plan: composer.plan_mode_enabled().get_untracked(),
    }
}

fn show_modes(store: Store<WorkbenchStore>, modes: ConversationModes) {
    let composer = store.conversation().composer();
    let permission = lilia_permission_mode_key(modes.permission);
    let effort = reasoning_effort_key(modes.reasoning_effort);
    composer
        .permission_mode()
        .set_if_changed(permission.to_owned());
    composer
        .conversation_reasoning_effort()
        .set_if_changed(effort.to_owned());
    composer.plan_mode_enabled().set_if_changed(modes.plan);
}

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
            ShellMsg::ToggleSidebarSearch => self.toggle_sidebar_search(window_id, cx)?,
            ShellMsg::SelectProject(project_id) => {
                self.select_project(window_id, cx, &project_id)?;
            }
            ShellMsg::SelectConversation(conversation_id) => {
                self.select_conversation(window_id, cx, &conversation_id)?
            }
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
            ShellMsg::NewConversationInProject(project_id) => {
                self.new_conversation_in_project(window_id, cx, &project_id)?;
            }
            ShellMsg::TogglePinConversation(conversation_id) => {
                self.toggle_pin_conversation(window_id, cx, &conversation_id)?;
            }
            ShellMsg::ToggleArchiveConversation(conversation_id) => {
                self.toggle_archive_conversation(window_id, cx, &conversation_id)?;
            }
            ShellMsg::UndoArchiveConversations { toast_id, items } => {
                self.undo_archive_conversations(window_id, cx, toast_id, items)?;
            }
            ShellMsg::ToggleCommandPalette => {
                self.toggle_command_palette(window_id, cx)?;
            }
            ShellMsg::ToggleConversationSortMode => {
                self.toggle_conversation_sort_mode(window_id, cx)?;
            }
            ShellMsg::SetCloseToTray(enabled) => {
                self.set_close_to_tray(window_id, cx, enabled)?;
            }
            ShellMsg::ToggleCloseToTray => {
                let next = !self.persistence.layout_prefs().close_to_tray;
                self.set_close_to_tray(window_id, cx, next)?;
            }
            ShellMsg::SidebarSearchTyped => self.search_as_typed(window_id, cx)?,
            ShellMsg::ToggleSidebarTag(tag) => self.toggle_sidebar_tag(window_id, cx, tag)?,
            ShellMsg::ToggleConversationLabel {
                conversation_id,
                label,
            } => {
                self.change_label(window_id, cx, &conversation_id, &label, LabelEdit::Toggle)?;
            }
            ShellMsg::AddConversationLabel {
                conversation_id,
                label,
            } => {
                self.change_label(window_id, cx, &conversation_id, &label, LabelEdit::Add)?;
            }
            ShellMsg::OpenMessage(message) => self.open_message(window_id, cx, message)?,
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
            ShellMsg::StartRenameConversation(conversation_id) => {
                self.start_rename_conversation(window_id, cx, &conversation_id)?;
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
            ShellMsg::CloseToQuit => window_commands = self.close_to_quit(window_id, cx),
            ShellMsg::ProjectFolderOpened {
                result,
                pending_new_conversation_title,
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
                        if let Some(title) = pending_new_conversation_title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            self.create_launch_conversation_in_project(
                                window_id,
                                cx,
                                &project_id,
                                title,
                            )?;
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
                            self.composer
                                .pending_cli_prompts
                                .push_back(prompt.to_owned());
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
            ShellMsg::ConversationSelectionLoaded(payload) => {
                self.handle_conversation_selection_loaded(window_id, cx, context, *payload)?;
            }
            ShellMsg::ConversationSelectionFailed {
                request_seq,
                message,
            } => {
                self.handle_conversation_selection_failed(window_id, cx, request_seq, &message)?;
            }
            ShellMsg::ViewportResized { width, height } => {
                let _ = self.close_sidebar_context_menu(window_id, cx);
                self.set_viewport_size(width, height);
                self.sync_browser_viewport_to_panel_size(window_id, cx, context);
                self.sync_window_toast(window_id, cx)?;
            }
            ShellMsg::WindowFocusChanged(focused) => {
                if focused && let Some(store) = self.live_store(window_id, cx) {
                    let active_tab = store.shell().active_tab().get_untracked();
                    let files_visible = !active_tab.is_full_page()
                        && is_dock_pane_open_untracked(store, WorkbenchTab::Files);
                    if files_visible {
                        self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
                    }
                    self.sync_undos_without_folder(window_id, cx)?;
                    self.refresh_outputs(window_id, cx, context)?;
                }
            }
            ShellMsg::SetThemePreference(pref) => {
                let parsed = ThemePreference::from_str_lossy(&pref);
                self.set_theme_preference(window_id, cx, parsed)?;
            }
            ShellMsg::SystemAppearanceChanged(sys) => {
                self.ui.system_appearance = Some(sys);
                self.ui.appearance = self.ui.theme_preference.resolve(Some(sys));
                self.show_appearance(window_id, cx)?;
            }
            ShellMsg::SetMessageTextSize(size) => {
                self.set_message_text_size(window_id, cx, size)?;
            }
            ShellMsg::AppearanceChosen => self.show_appearance(window_id, cx)?,
            ShellMsg::TogglePinProject(project_id) => {
                self.toggle_pin_project(window_id, cx, &project_id)?;
            }
            ShellMsg::ToggleArchiveProject(project_id) => {
                self.toggle_archive_project(window_id, cx, &project_id)?;
            }
            ShellMsg::MoveConversationToProject {
                conversation_id,
                project_id,
            } => {
                self.move_conversation_to_project(window_id, cx, &conversation_id, &project_id)?;
            }
            ShellMsg::SidebarMessageSearchCompleted { seq, hits } => {
                self.show_message_hits(window_id, cx, seq, hits)?;
            }
            ShellMsg::NotificationActivated { tag } => {
                self.ui.hidden_windows.remove(&window_id);
                if let Some(conversation_id) =
                    tag.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    let exists = self.windows.get(&window_id).is_some_and(|s| {
                        s.store
                            .shell()
                            .conversations()
                            .get_untracked()
                            .iter()
                            .any(|t| t.id == conversation_id)
                    });
                    if exists {
                        let _ = self.select_conversation(window_id, cx, conversation_id);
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
            ShellMsg::DismissInterruptedConversationsBanner => {
                self.composer.interrupted_banner_dismissed = true;
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .shell()
                        .interrupted_conversations()
                        .set(Vec::new());
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::ResumeInterruptedConversation(conversation_id) => {
                self.resume_interrupted_conversation(window_id, cx, context, &conversation_id)?;
            }
            ShellMsg::RefreshProjectCommands => {
                if let Some(session) = self.windows.get(&window_id) {
                    self.refresh_project_commands(session.store);
                    self.offer_due_plugins(window_id);
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::AnswerProjectCommands(allowed) => {
                self.answer_project_commands(window_id, cx, allowed)?;
            }
            ShellMsg::RunStatesChanged => {
                // An approved plan ends the plan mode.
                if let Some(session) = self.windows.get(&window_id) {
                    let shown = session.store.shell().active_conversation_id();
                    self.show_modes_of(&shown.get_untracked());
                }
                self.sync_run_states(window_id, cx)?;
                // The agent may have changed plugins.
                self.refresh_plugin_interfaces(cx)?;
                self.follow_automation_runs(window_id, cx, context)?;
                self.refresh_outputs(window_id, cx, context)?;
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
            ShellMsg::OpenSidebarContextMenu {
                kind,
                target_id,
                anchor,
            } => {
                self.open_sidebar_context_menu(window_id, cx, kind, &target_id, anchor)?;
            }
            ShellMsg::SetSidebarContextMenuSubview(subview) => {
                self.set_sidebar_context_menu_subview(window_id, cx, &subview)?;
            }
            ShellMsg::CloseSidebarContextMenu => {
                self.close_sidebar_context_menu(window_id, cx)?;
            }
            ShellMsg::MarkSidebarContextMenuClosed => {
                self.mark_sidebar_context_menu_closed(window_id, cx)?;
            }
            ShellMsg::OpenWorkspaceSettings(project_id) => {
                self.open_workspace_settings(window_id, cx, &project_id)?;
            }
            ShellMsg::CloseWorkspaceSettings => {
                self.close_workspace_settings(window_id, cx)?;
            }
            ShellMsg::SetWorkspaceSettingsName(name) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.shell().workspace_settings_name().set(name);
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::SetWorkspaceSettingsPermissionMode(mode) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .shell()
                        .workspace_settings_permission_mode()
                        .set(mode);
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::SetWorkspaceSettingsReasoningEffort(effort) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .shell()
                        .workspace_settings_reasoning_effort()
                        .set(effort);
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::SetWorkspaceSettingsPlanMode(enabled) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .shell()
                        .workspace_settings_plan_mode()
                        .set(enabled);
                    cx.flush_reactive()?;
                }
            }
            ShellMsg::SaveWorkspaceSettings => {
                self.save_workspace_settings(window_id, cx)?;
            }
            ShellMsg::OpenProjectDirectory(project_id) => {
                self.open_project_directory(window_id, cx, &project_id)?;
            }
            ShellMsg::CopyProjectPath(project_id) => {
                self.copy_project_path(window_id, cx, &project_id)?;
            }
            ShellMsg::ForkConversation(conversation_id) => {
                self.fork_conversation_by_id(window_id, cx, &conversation_id, None)?;
            }
            ShellMsg::CopyConversationId(conversation_id) => {
                self.copy_conversation_id(window_id, cx, &conversation_id)?;
            }
            ShellMsg::ContinueConversationInProject {
                conversation_id,
                project_id,
            } => {
                self.continue_conversation_in_project(
                    window_id,
                    cx,
                    &conversation_id,
                    &project_id,
                )?;
            }
            ShellMsg::OpenConversationInNewWindow(conversation_id) => {
                window_commands =
                    self.open_conversation_in_new_window(window_id, cx, &conversation_id)?;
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

    pub(super) fn build_key_context_for_window(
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
            let other_modal =
                crate::store::active_modal_below_palette_untracked(session.store).is_some();
            if include_palette_modal {
                let palette_open = session.store.shell().command_palette_open().get_untracked()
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
                .terminal()
                .right_terminal_dock_height_px()
                .get_untracked()
                != clamped
        {
            store
                .tools()
                .terminal()
                .right_terminal_dock_height_px()
                .set(clamped);
        }
    }

    pub(super) fn sync_dock_layout_prefs_from_store(
        &mut self,
        store: Store<WorkbenchStore>,
        _cx: &AppContext,
    ) {
        let inspector_visible = store.shell().inspector_visible().get_untracked();
        let active_right_panel = store
            .shell()
            .active_right_panel()
            .get_untracked()
            .as_str()
            .to_owned();
        let plugin_panel = store.plugins().panel().get_untracked();
        let plugin_panel = plugin_panel.map(|key| key.text());
        self.persistence.update_layout_prefs(
            |prefs| {
                prefs.inspector_visible = inspector_visible;
                prefs.active_right_panel = active_right_panel;
                prefs.plugin_panel = plugin_panel;
            },
            false,
            false,
        );
    }

    pub(in crate::app) fn focus_composer(&self, window_id: WindowId, cx: &mut AppContext) {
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
                // A launch that opens something else must not change the session shown now.
                if request.project_path.is_some() || request.new_conversation_title.is_some() {
                    self.harness_write().switch_mode(mode)?;
                    self.persistence.update_layout_prefs(
                        |prefs| prefs.active_mode = mode.as_str().to_owned(),
                        false,
                        false,
                    );
                    if let Some(store) = self.windows.get(&window_id).map(|window| window.store) {
                        store
                            .conversation()
                            .composer()
                            .active_mode()
                            .set(mode.as_str().to_owned());
                        self.sync_custom_profiles(store);
                    }
                } else {
                    let action_id = ActionId::new(crate::actions::action_id_for_mode(mode));
                    self.dispatch_window_action(window_id, cx, &action_id)?;
                }
            }
        }
        let request_prompt = request.prompt.take();
        if let Some(project_path) = request.project_path.take() {
            let path_str = project_path.to_string_lossy().into_owned();
            // Chain `--new-task` and `--prompt` after project open finishes so the conversation binds to the opened project.
            let pending_title = request.new_conversation_title.take();
            self.open_project_folder_with_new_conversation(
                window_id,
                cx,
                &path_str,
                pending_title,
                request_prompt,
            )?;
        } else {
            if let Some(title) = request.new_conversation_title.take() {
                let trimmed = title.trim();
                if !trimmed.is_empty()
                    && let Some(session) = self.windows.get(&window_id)
                {
                    let current_project = session.store.shell().active_project_id().get_untracked();
                    self.create_launch_conversation_in_project(
                        window_id,
                        cx,
                        &current_project,
                        trimmed,
                    )?;
                }
            }
            if let Some(prompt) = request_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.composer
                    .pending_cli_prompts
                    .push_back(prompt.to_owned());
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
            self.composer.pending_cli_prompts.push_back(prompt);
        }
        if !self.composer.pending_cli_prompts.is_empty() {
            if self.dispatch_context_for(window_id, None).is_some() {
                if let Some(first) = self.composer.pending_cli_prompts.front().cloned() {
                    self.apply_pending_cli_prompt(window_id, cx, None, &first)?;
                }
            } else {
                while let Some(next_cli) = self.composer.pending_cli_prompts.front().cloned() {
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

    /// A session of `project` nobody has written in, if there is one: starting a new
    /// conversation goes back to it instead of leaving another empty entry behind.
    fn reusable_blank_conversation(&self, project_id: &ProjectId) -> Option<ConversationId> {
        let guard = self.harness_read();
        let conversations = guard.list_conversations().ok()?;
        conversations
            .into_iter()
            .filter(|conversation| {
                conversation.project_id == *project_id
                    && guard.run_states().is_unused(&conversation.id)
                    && !conversation.archived
                    && !conversation.pinned
                    && conversation.workflow_run_id.is_none()
                    && lilia_harness::is_default_conversation_title(&conversation.title)
                    && self
                        .persistence
                        .conversation_draft(conversation.id.as_str())
                        .is_none()
                    && !self
                        .persistence
                        .queued_prompts()
                        .contains_key(conversation.id.as_str())
                    && !self.has_unsent_composer_input(conversation.id.as_str())
            })
            .find(|conversation| {
                guard
                    .conversation_messages(&conversation.id)
                    .is_ok_and(|messages| messages.is_empty())
            })
            .map(|conversation| conversation.id)
    }

    fn has_unsent_composer_input(&self, conversation_id: &str) -> bool {
        self.windows.values().any(|session| {
            let composer = session.store.conversation().composer();
            session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked()
                == conversation_id
                && (!composer.draft_prompt().get_untracked().trim().is_empty()
                    || !composer.composer_attachments().get_untracked().is_empty())
        })
    }

    /// The project's blank session, or a new one bound to it, that works as `shown` or else as the
    /// project says.
    pub(in crate::app) fn create_bound_conversation(
        &self,
        preferred_project_id: &str,
        shown: Option<ConversationModes>,
    ) -> Result<(String, String), DesktopError> {
        let project = match self.resolve_existing_project(preferred_project_id)? {
            Some(project) if project.archive == ProjectArchiveState::Active => project,
            _ => self.harness_read().ensure_default_workspace_project()?,
        };
        let blank = self.reusable_blank_conversation(&project.id);
        let bound = {
            let guard = self.harness_read();
            let modes = shown.unwrap_or_else(|| {
                new_conversation_modes(&guard, Some(&project), Default::default())
            });
            let prepare = |id: &ConversationId| {
                if modes.plan || shown.is_some() {
                    guard.set_conversation_plan_mode(id, modes.plan)?;
                }
                guard.set_conversation_reasoning_effort(id, modes.reasoning_effort)?;
                guard.set_conversation_lilia_permission_mode(id, modes.permission)
            };
            if let Some(blank) = &blank {
                let session = guard.ensure_conversation_session(blank);
                session.and_then(|_| prepare(blank)).map(|()| blank.clone())
            } else {
                let title = lilia_harness::DEFAULT_CONVERSATION_TITLE;
                create_prepared_conversation(&guard, &project.id, title, prepare)
            }
        };
        if let Some(blank) = blank {
            self.show_modes_of(blank.as_str());
        }
        let conversation_id = bound?;
        Ok((
            project.id.as_str().to_owned(),
            conversation_id.as_str().to_owned(),
        ))
    }

    /// Makes the page of a new conversation in `window_id` a real one.
    pub(in crate::app) fn begin_conversation(
        &mut self,
        window_id: WindowId,
        project_id: &str,
    ) -> Result<(String, String), DesktopError> {
        // The defaults may have changed since the page was shown.
        let session = self.windows.get(&window_id);
        let shown = session.map(|session| shown_modes(session.store));
        let (project, conversation) = self.create_bound_conversation(project_id, shown)?;
        if let Some(session) = self.windows.get_mut(&window_id) {
            let page = session.new_page(project_id);
            session.new_pages[page].conversation = conversation.clone();
            let refused = session.store.conversation().composer().refused_files();
            refused.update(|refused| {
                if let Some(files) = refused.remove("") {
                    refused.insert(conversation.clone(), files);
                }
            });
        }
        Ok((project, conversation))
    }

    /// When the user sends something: the conversation shown in `store` may do no more than is
    /// shown now, whatever is chosen elsewhere until its turn starts.
    pub(in crate::app) fn hold_to_shown_modes(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let conversation = store.shell().active_conversation_id().get_untracked();
        let Ok(id) = ConversationId::new(&conversation) else {
            return Ok(());
        };
        let shown = shown_modes(store);
        // During a turn, the approval of its plan may have ended the plan mode a moment ago.
        let is_at_work = Self::is_conversation_generating(store, &conversation);
        {
            let harness = self.harness_read();
            harness.pin_conversation_permission_mode(&id)?;
            let modes = conversation_modes(&harness, &id);
            let permission = shown.permission.at_most(modes.permission);
            if permission != modes.permission {
                harness.set_conversation_lilia_permission_mode(&id, permission)?;
            }
            if shown.plan && !modes.plan && !is_at_work {
                harness.set_conversation_plan_mode(&id, true)?;
            }
        }
        self.show_modes_of(&conversation);
        Ok(())
    }

    /// In every window that has the conversation open.
    pub(in crate::app) fn show_modes_of(&self, conversation: &str) {
        let Ok(id) = ConversationId::new(conversation) else {
            return;
        };
        let modes = conversation_modes(&self.harness_read(), &id);
        for session in self.windows.values() {
            let active = session.store.shell().active_conversation_id();
            if active.get_untracked() == conversation {
                show_modes(session.store, modes);
            }
        }
    }

    pub(super) fn resolve_existing_project(
        &self,
        preferred_project_id: &str,
    ) -> Result<Option<Project>, DesktopError> {
        let trimmed = preferred_project_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let Ok(project_id) = ProjectId::new(trimmed) else {
            return Ok(None);
        };
        match self.harness_read().product_store().get_project(&project_id) {
            Ok(project) => Ok(Some(project)),
            Err(lilia_contracts::ProductError::NotFound { .. }) => Ok(None),
            Err(err) => Err(DesktopError::Harness(HarnessError::Agent(err.to_string()))),
        }
    }

    pub(in crate::app) fn build_initial_store_for_selection(
        &self,
        window_id: WindowId,
        defer_heavy_io: bool,
        initial_selection: Option<(&str, &str)>,
    ) -> Result<WorkbenchStore, DesktopError> {
        let guard = self.harness_read();
        let projects = guard.list_projects()?;
        let conversations = guard.list_conversations()?;
        let layout_prefs = self.persistence.layout_prefs();
        let (preferred_project, preferred_conversation) = match initial_selection {
            Some((proj, conversation)) => (
                (!proj.is_empty()).then_some(proj),
                (!conversation.is_empty()).then_some(conversation),
            ),
            None => (
                (!layout_prefs.active_project_id.is_empty())
                    .then_some(layout_prefs.active_project_id.as_str()),
                (!layout_prefs.active_conversation_id.is_empty()
                    && conversations.iter().any(|t| {
                        t.id.as_str() == layout_prefs.active_conversation_id
                            && is_conversation_actively_selectable(t, &projects)
                    }))
                .then_some(layout_prefs.active_conversation_id.as_str()),
            ),
        };
        let select = |conversations, conversation| {
            resolve_selection_with_harness(
                &guard,
                &projects,
                conversations,
                preferred_project,
                conversation,
            )
        };
        let (selection, load_failure) = match select(&conversations, preferred_conversation) {
            Ok(selection) => (selection, None),
            // The window opens all the same, and the user can try again.
            Err(error) => (select(&[], None)?, Some(load_failure(&error))),
        };
        let ResolvedSelection {
            project_id: active_project_id,
            conversation_id: active_conversation_id,
            messages,
            trajectory_view,
            last_copied_turn,
            subagents,
        } = selection;
        let provider_ready = guard.has_registered_provider();
        let mut initial = WorkbenchStore::from_persisted(
            guard.active_mode(),
            &projects,
            &conversations,
            guard.run_states(),
            active_project_id.clone(),
            active_conversation_id.clone(),
            &messages,
            trajectory_view.as_ref(),
            provider_ready,
        );
        initial.conversation.timeline.last_copied_turn = last_copied_turn;
        if let Some(message) = load_failure {
            initial.shell.toast_visible = true;
            initial.shell.toast_tone = String::from("error");
            initial.shell.toast_message = message;
        }
        initial.shell.providers_initialized = !defer_heavy_io;
        initial.shell.theme_name = appearance_name(self.ui.appearance).to_owned();
        initial.shell.theme_preference = self.ui.theme_preference.as_str().to_owned();
        initial.shell.appearance_settings = self.ui.appearance_settings;
        initial.shell.message_text_size = layout_prefs.message_text_size;
        initial.shell.sidebar_visible = layout_prefs.sidebar_visible;
        initial.shell.inspector_visible = layout_prefs.inspector_visible;
        initial.shell.diff_split_layout = layout_prefs.diff_split_layout;
        if let Some(panel) = parse_right_panel(&layout_prefs.active_right_panel) {
            initial.shell.active_right_panel = panel;
        }
        initial.plugins.panel = layout_prefs
            .plugin_panel
            .as_deref()
            .and_then(PanelKey::parse);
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
            let avail = (self.ui.viewport_width_px - sidebar_w).max(600.0);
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
                initial.tools.terminal.right_terminal_dock_open = true;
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
            initial.tools.terminal.right_terminal_dock_height_px =
                (height_px as f32).clamp(140.0, 520.0).round() as u32;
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
        initial.shell.pinned_conversation_ids = conversations
            .iter()
            .filter(|t| t.pinned && !t.archived)
            .map(|t| t.id.as_str().to_owned())
            .collect();
        initial.shell.unreadable_conversation_ids = unreadable_conversation_ids(&guard);
        initial.shell.archived_conversation_ids = conversations
            .iter()
            .filter(|t| t.archived)
            .map(|t| t.id.as_str().to_owned())
            .collect();
        if !self.composer.interrupted_banner_dismissed
            && let Ok(interrupted) = guard.list_interrupted_conversations()
        {
            initial.shell.interrupted_conversations = interrupted
                .into_iter()
                // Its run says so and can try the step again.
                .filter(|t| t.workflow_run_id.is_none())
                .map(|t| crate::store::InterruptedConversationRow {
                    conversation_id: t.id.as_str().to_owned(),
                    title: t.title,
                })
                .collect();
        }
        initial.shell.global_pending_interactions =
            collect_global_pending_interactions(&guard, &projects, &conversations);
        initial.shell.conversation_sort_mode = if layout_prefs.conversation_sort_mode == "title" {
            String::from("title")
        } else {
            String::from("recent")
        };
        initial.shell.close_to_tray = layout_prefs.close_to_tray;
        let draft_key = if active_conversation_id.is_empty() {
            super::NEW_CONVERSATION_DRAFT_KEY
        } else {
            active_conversation_id.as_str()
        };
        if let Some((draft, atts)) = self.persistence.conversation_draft(draft_key) {
            initial.conversation.composer.draft_prompt = draft.clone();
            initial.conversation.composer.composer_attachments = atts.clone();
        }
        if !active_conversation_id.is_empty()
            && let Some(queue) = self
                .persistence
                .queued_prompts()
                .get(&active_conversation_id)
        {
            initial.conversation.composer.queued_prompts = queue.clone();
        }

        if !active_conversation_id.is_empty()
            && let Ok(parsed_conversation) = ConversationId::new(&active_conversation_id)
        {
            initial.conversation.composer.plan_mode_enabled =
                guard.is_conversation_plan_mode(&parsed_conversation);
            initial.conversation.composer.permission_mode = lilia_permission_mode_key(
                guard.conversation_lilia_permission_mode(&parsed_conversation),
            )
            .to_owned();
            initial.conversation.session.mode_override = guard
                .conversation_mode_override(&parsed_conversation)
                .map(|mode| mode.as_str().to_owned());
            initial.conversation.session.cost_limit_cents = guard
                .conversation_cost_limit_usd(&parsed_conversation)
                .map(|usd| (usd * 100.0).round() as u64);
            initial.conversation.session.todos = guard.conversation_todos(&parsed_conversation);
            initial.conversation.turn_results =
                crate::store::load_turn_results(&guard, &parsed_conversation);
            initial.conversation.undos.undos =
                guard.undos(&parsed_conversation).unwrap_or_default();
            initial.conversation.composer.conversation_provider_override =
                guard.conversation_provider_override(&parsed_conversation);
            initial.conversation.composer.conversation_model_override =
                guard.conversation_model_override(&parsed_conversation);
            initial.conversation.composer.conversation_reasoning_effort =
                reasoning_effort_key(guard.conversation_reasoning_effort(&parsed_conversation))
                    .to_owned();
            initial
                .conversation
                .composer
                .conversation_temperature_override = guard
                .conversation_temperature_override(&parsed_conversation)
                .map(|t| format!("{t:.2}"));
            initial
                .conversation
                .composer
                .conversation_max_output_tokens_override =
                guard.conversation_max_output_tokens_override(&parsed_conversation);
            initial
                .conversation
                .composer
                .conversation_thinking_budget_override =
                guard.conversation_thinking_budget_override(&parsed_conversation);
            if let Ok(interactions) = guard.conversation_pending_interactions(&parsed_conversation)
            {
                let (ask_rows, plan_rows) = interaction_rows_from_requests(&interactions);
                initial.conversation.interactions.pending_ask_users = ask_rows;
                initial.conversation.interactions.pending_plan_reviews = plan_rows;
            }
            let checkpoints = load_conversation_checkpoints(&guard, &parsed_conversation);
            if !checkpoints.is_empty() {
                let pairs: Vec<(String, usize)> = checkpoints
                    .iter()
                    .map(|cp| (cp.turn_id.clone(), cp.files.len()))
                    .collect();
                attach_checkpoints_to_timeline(
                    &mut initial.conversation.timeline.timeline_entries,
                    &pairs,
                );
                initial.conversation.timeline.checkpoints = checkpoints;
            }
        } else {
            let project = projects
                .iter()
                .find(|project| project.id.as_str() == active_project_id);
            let modes = new_conversation_modes(&guard, project, NewConversationChoice::default());
            let composer = &mut initial.conversation.composer;
            composer.permission_mode = lilia_permission_mode_key(modes.permission).to_owned();
            composer.conversation_reasoning_effort =
                reasoning_effort_key(modes.reasoning_effort).to_owned();
            composer.plan_mode_enabled = modes.plan;
        }
        let (used_tokens, context_window, context_percent, cost_label) =
            telemetry_conversation_metrics(trajectory_view.as_ref());
        let auto_compact_threshold = trajectory_view
            .as_ref()
            .and_then(|v| v.auto_compact_threshold)
            .unwrap_or(0);
        initial.conversation.timeline.telemetry_context_used_tokens = used_tokens;
        initial.conversation.timeline.telemetry_context_window = context_window;
        initial
            .conversation
            .timeline
            .telemetry_auto_compact_threshold = auto_compact_threshold;
        initial.conversation.timeline.telemetry_context_percent = context_percent;
        initial.conversation.timeline.telemetry_cost_label = cost_label;

        initial.tools.subagents.subagents = subagents;

        if !defer_heavy_io {
            let providers = guard.list_provider_profiles()?;
            initial.conversation.composer.provider_models = provider_models_map(&providers);
            initial.settings.providers = provider_rows_from_profiles(&providers);
            initial.settings.detected_env_providers =
                detected_env_rows_from_harness(&guard.detect_env_providers());
            if let Ok(stats) = guard.global_usage_stats() {
                initial.settings.global_usage =
                    crate::store::GlobalUsageOverview::from_harness(&stats);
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
        let active_tid = (!active_conversation_id.is_empty())
            .then(|| ConversationId::new(&active_conversation_id).ok())
            .flatten();
        let prompt_inspection = guard.inspect_prompt_assembly(active_tid.as_ref());
        initial.settings.prompt_model_id = prompt_inspection.model_id.clone();
        initial.settings.prompt_model_family = prompt_inspection.model_family_label.clone();
        initial.settings.prompt_prefix_hash = prompt_inspection.prefix_hash.clone();
        initial.settings.prompt_prefix_tokens = prompt_inspection.estimated_prefix_tokens;
        initial.settings.prompt_tool_tokens = prompt_inspection.estimated_tool_tokens;
        initial.settings.prompt_plan_mode_active = prompt_inspection.plan_mode_active;
        initial.settings.prompt_layers =
            Self::prompt_layer_rows_from_inspection(&prompt_inspection);

        let browser_available = guard.browser_available();
        initial.tools.browser.browser_available = browser_available;
        initial.tools.browser.browser_tabs = browser_tab_rows_from_states(&guard.browser_states());
        initial.tools.browser.browser_host_requests =
            browser_host_request_rows_from_requests(&guard.browser_pending_host_requests());

        let remote_status = guard.remote_status()?;
        initial.shell.remote_host_enabled = remote_status.host_enabled;
        initial.shell.remote_keep_awake = remote_status.keep_awake_enabled;
        initial.shell.remote_state_label = remote_status.state.clone();
        initial.shell.remote_pc_name = remote_status.pc_name.clone();
        initial.settings.draft_remote_pc_name = remote_status.pc_name.clone();
        initial.settings.remote_configured_port = guard.remote_configured_port();
        initial.settings.draft_remote_port = guard.remote_configured_port().to_string();
        initial.shell.remote_pairing_uri = remote_status
            .active_pairing
            .as_ref()
            .map(|pairing| pairing.pairing_uri.clone())
            .unwrap_or_default();
        initial.shell.remote_devices = remote_device_rows_from_status(&remote_status);

        if !defer_heavy_io {
            initial.settings.migration_runs = guard
                .list_migration_runs()
                .map(|rows| rows.iter().map(migration_run_row_from_record).collect())
                .unwrap_or_default();
        }
        initial.tools.terminal.pty_tabs =
            pty_tab_rows_from_sessions(&guard.terminal_service().list_sessions());

        let workspace = ConversationId::new(&initial.shell.active_conversation_id)
            .ok()
            .and_then(|conversation| guard.conversation_workspace(&conversation).ok())
            .unwrap_or_default();
        initial.conversation.workplace = WorkplaceStore::new(
            &workspace,
            match ConversationId::new(&initial.shell.active_conversation_id) {
                Ok(conversation) => guard.conversation_started(&conversation).unwrap_or(true),
                Err(_) => false,
            },
        );
        initial.shell.worktree_conversation_ids = guard
            .conversation_worktrees()?
            .into_iter()
            .map(|(conversation, _)| conversation.as_str().to_owned())
            .collect();
        let workspace_id = match (
            workspace,
            ConversationId::new(&initial.shell.active_conversation_id),
        ) {
            (ConversationWorkspace::Worktree(_), Ok(conversation)) => {
                initial.shell.worktree_conversation_id = conversation.as_str().to_owned();
                WorkspaceRef::Conversation(conversation).key()
            }
            _ => active_project_id.clone(),
        };
        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        let workspace = shown_workspace(
            &guard,
            window_id.0,
            active_workspace,
            &initial.shell.active_conversation_id,
        );
        guard.switch_window_workspace(workspace.clone());
        initial.conversation.composer.discovered_skills = guard
            .list_skills()
            .map(|skills| skill_rows_from_descriptors(&skills))
            .unwrap_or_default();
        if !defer_heavy_io {
            guard.engine().reconcile_servers(&workspace);
            drop(guard);
            initial.settings.mcp_servers = self.load_mcp_server_rows(&workspace);
            initial.settings.hook_rules = self.load_hook_rule_rows_and_extras(&workspace).0;
            let guard = self.harness_read();
            let active_profile_id = guard.active_profile_spec().profile_id.clone();
            initial.conversation.composer.active_profile_name = active_profile_id
                .strip_prefix("lilia.profile.custom.")
                .unwrap_or_default()
                .to_owned();
            initial.conversation.composer.custom_profiles = guard
                .list_custom_profiles()
                .map(|rows| custom_profile_rows(&rows, &active_profile_id))
                .unwrap_or_default();

            if let Ok(workspace) = WorkspaceRef::parse(&workspace_id)
                && let Some(root) = workspace_root(&guard, &workspace_id)?
            {
                if root.is_dir() {
                    initial.tools.files.workspace_tree = Arc::new(
                        super::coding::build_root_tree_snapshot_sync(&workspace_id, &root),
                    );
                    initial.tools.files.workspace_files = collect_workspace_files(&root);
                }
                if let (Ok(snapshot), Ok(diff)) = (
                    guard.workspace_git_status(&workspace),
                    guard.workspace_git_diff_unstaged(&workspace),
                ) {
                    initial.tools.git.git_is_repo = snapshot.is_git_repo;
                    initial.tools.git.git_has_commits = snapshot.has_commits;
                    initial.tools.git.git_branch = snapshot.branch.clone().unwrap_or_default();
                    initial.tools.git.git_status_summary = git_status_summary_text(&snapshot);
                    initial.tools.git.git_diff_truncated = diff.truncated;
                    initial.tools.git.git_entries = git_status_entries_from_snapshot(&snapshot);
                    initial.tools.git.diff_files = diff_file_rows_from_result(&diff);
                    if let Ok(staged) = guard.workspace_git_diff_staged(&workspace) {
                        initial.tools.git.staged_diff_files = diff_file_rows_from_result(&staged);
                    }
                }
            }
        } else {
            let active_profile_id = guard.active_profile_spec().profile_id.clone();
            initial.conversation.composer.active_profile_name = active_profile_id
                .strip_prefix("lilia.profile.custom.")
                .unwrap_or_default()
                .to_owned();
            drop(guard);
            initial.settings.hook_rules = self.load_hook_rule_rows_and_extras(&workspace).0;
        }

        if !initial.tools.browser.browser_host_requests.is_empty() {
            initial.shell.inspector_visible = true;
            initial.shell.active_right_panel = WorkbenchTab::Browser;
            initial.shell.active_tab = WorkbenchTab::Browser;
        }

        Ok(initial)
    }

    pub(in crate::app) fn sync_store_from_harness(
        &mut self,
        window_id: WindowId,
        preferred_project_id: Option<&str>,
        preferred_conversation_id: Option<&str>,
        _status_override: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let guard = self.harness_read();
        let projects = guard.list_projects()?;
        let conversations = guard.list_conversations()?;
        let ResolvedSelection {
            project_id: active_project_id,
            conversation_id: active_conversation_id,
            messages,
            trajectory_view,
            last_copied_turn,
            subagents,
        } = resolve_selection_with_harness(
            &guard,
            &projects,
            &conversations,
            preferred_project_id,
            preferred_conversation_id,
        )?;

        let mode = guard.active_mode();
        let mode_str = mode.as_str().to_owned();
        if store
            .conversation()
            .composer()
            .active_mode()
            .get_untracked()
            != mode_str
        {
            store
                .conversation()
                .composer()
                .active_mode()
                .set(mode_str.clone());
        }
        let (
            conversation_provider_override,
            conversation_model_override,
            interactions,
            checkpoints,
        ) = if !active_conversation_id.is_empty()
            && let Ok(parsed_conversation) = ConversationId::new(&active_conversation_id)
        {
            (
                guard.conversation_provider_override(&parsed_conversation),
                guard.conversation_model_override(&parsed_conversation),
                guard
                    .conversation_pending_interactions(&parsed_conversation)
                    .unwrap_or_default(),
                load_conversation_checkpoints(&guard, &parsed_conversation),
            )
        } else {
            (None, None, Vec::new(), Vec::new())
        };
        let provider_models = guard
            .list_provider_profiles()
            .map(|profiles| provider_models_map(&profiles))
            .unwrap_or_default();
        if store
            .conversation()
            .composer()
            .provider_models()
            .get_untracked()
            != provider_models
        {
            store
                .conversation()
                .composer()
                .provider_models()
                .set(provider_models);
        }
        let provider_ready = guard.has_registered_provider();
        if store.settings().provider_ready().get_untracked() != provider_ready {
            store.settings().provider_ready().set(provider_ready);
        }

        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        let window = store.shell().window().get_untracked();
        let workspace = shown_workspace(&guard, window, active_workspace, &active_conversation_id);
        let workspace_changed = guard.switch_window_workspace(workspace.clone());
        let skills = guard
            .list_skills()
            .map(|list| skill_rows_from_descriptors(&list))
            .unwrap_or_default();
        if store
            .conversation()
            .composer()
            .discovered_skills()
            .get_untracked()
            != skills
        {
            store
                .conversation()
                .composer()
                .discovered_skills()
                .set(skills);
        }
        drop(guard);
        if workspace_changed {
            self.start_servers(store, workspace.clone());
        }
        self.persistence
            .update_layout_prefs(|prefs| prefs.active_mode = mode_str, false, false);

        self.begin_conversation_selection(store);

        let workspace_switched = self.apply_conversation_selection_to_store(
            store,
            &projects,
            &conversations,
            &active_project_id,
            &active_conversation_id,
            conversation_provider_override.as_deref(),
            conversation_model_override.as_deref(),
            &interactions,
            &messages,
            trajectory_view.as_ref(),
            &subagents,
            &checkpoints,
            last_copied_turn,
        );

        let mcp_servers = self.load_mcp_server_rows(&workspace);
        if store.settings().mcp_servers().get_untracked() != mcp_servers {
            store.settings().mcp_servers().set(mcp_servers);
        }
        let hooks = self.load_hook_rule_rows_and_extras(&workspace).0;
        if store.settings().hook_rules().get_untracked() != hooks {
            store.settings().hook_rules().set(hooks);
        }
        self.sync_custom_profiles(store);

        self.sync_providers(store)?;
        self.sync_runtime_introspection(store)?;
        self.sync_browser_viewport(window_id, None);
        self.sync_remote(store)?;
        self.sync_git_passive(store)?;
        let workspace_id = active_workspace_id(store);
        Self::sync_open_files_project_tabs(store, &workspace_id);
        if workspace_switched {
            let next_tree = self
                .active_workspace_root(store)?
                .filter(|dir| dir.is_dir())
                .map(|dir| super::coding::build_root_tree_snapshot_sync(&workspace_id, &dir))
                .unwrap_or_else(|| crate::store::WorkspaceTreeSnapshot {
                    project_id: workspace_id.clone(),
                    ..Default::default()
                });
            store
                .tools()
                .files()
                .workspace_tree()
                .set(Arc::new(next_tree));
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_conversation_selection_to_store(
        &mut self,
        store: Store<WorkbenchStore>,
        projects: &[Project],
        conversations: &[ProductConversation],
        active_project_id: &str,
        active_conversation_id: &str,
        conversation_provider_override: Option<&str>,
        conversation_model_override: Option<&str>,
        interactions: &[InteractionRequest],
        messages: &[lilia_harness::AgentMessage],
        trajectory_view: Option<&LiliaTrajectoryView>,
        subagents: &[SubagentRow],
        checkpoints: &[ConversationCheckpointInfo],
        last_copied_turn: Option<String>,
    ) -> bool {
        let shell = store.shell();
        shell
            .selection_shown()
            .set(shell.selection_request().get_untracked());
        shell.loading_selection().set(None);
        let workspace = ConversationId::new(active_conversation_id)
            .ok()
            .and_then(|conversation| {
                self.harness_read()
                    .conversation_workspace(&conversation)
                    .ok()
            })
            .unwrap_or_default();
        self.sync_workplace(
            store,
            &workspace,
            !messages.is_empty(),
            store.shell().active_conversation_id().get_untracked() != active_conversation_id,
        );
        let worktree_conversation_id = match workspace {
            ConversationWorkspace::Worktree(_) => active_conversation_id,
            _ => "",
        };
        let project_switched =
            store.shell().active_project_id().get_untracked() != active_project_id;
        let workspace_switched = project_switched
            || store.shell().worktree_conversation_id().get_untracked() != worktree_conversation_id;
        if workspace_switched {
            self.show_workspace(store, active_project_id, worktree_conversation_id);
            if !store
                .tools()
                .files()
                .selected_file_path()
                .get_untracked()
                .is_empty()
            {
                store
                    .tools()
                    .files()
                    .selected_file_path()
                    .set(String::new());
            }
            if !store
                .tools()
                .files()
                .selected_file_content()
                .get_untracked()
                .is_empty()
            {
                store
                    .tools()
                    .files()
                    .selected_file_content()
                    .set(String::new());
            }
            if store
                .tools()
                .files()
                .selected_file_truncated()
                .get_untracked()
            {
                store.tools().files().selected_file_truncated().set(false);
            }
            if store.tools().files().selected_file_dirty().get_untracked() {
                store.tools().files().selected_file_dirty().set(false);
            }
            if store
                .tools()
                .files()
                .selected_file_readonly()
                .get_untracked()
            {
                store.tools().files().selected_file_readonly().set(false);
            }
            if !store
                .tools()
                .files()
                .selected_file_language()
                .get_untracked()
                .is_empty()
            {
                store
                    .tools()
                    .files()
                    .selected_file_language()
                    .set(String::new());
            }
            if !store
                .tools()
                .files()
                .lsp_diagnostics()
                .get_untracked()
                .is_empty()
            {
                store.tools().files().lsp_diagnostics().set(Vec::new());
            }
        }
        let previous_conversation_id = store.shell().active_conversation_id().get_untracked();
        let conversation_switched = previous_conversation_id != active_conversation_id;
        if conversation_switched {
            let prev_draft_key = if previous_conversation_id.is_empty() {
                super::NEW_CONVERSATION_DRAFT_KEY.to_owned()
            } else {
                previous_conversation_id.clone()
            };
            if !previous_conversation_id.is_empty()
                && store
                    .conversation()
                    .composer()
                    .editing_user_turn_index()
                    .get_untracked()
                    .is_some()
            {
                if let Some((orig_draft, orig_attachments)) = self
                    .composer
                    .pre_edit_drafts
                    .remove(&previous_conversation_id)
                {
                    self.persistence.set_conversation_draft(
                        &prev_draft_key,
                        orig_draft,
                        orig_attachments,
                    );
                }
            } else {
                let prev_draft = store
                    .conversation()
                    .composer()
                    .draft_prompt()
                    .get_untracked();
                let prev_attachments = store
                    .conversation()
                    .composer()
                    .composer_attachments()
                    .get_untracked();
                if previous_conversation_id.is_empty()
                    && prev_draft.is_empty()
                    && prev_attachments.is_empty()
                {
                    let window = store.shell().window().get_untracked();
                    self.remove_new_conversation_draft(WindowId(window));
                } else {
                    self.persistence.set_conversation_draft(
                        &prev_draft_key,
                        prev_draft,
                        prev_attachments,
                    );
                }
            }
            let next_draft_key = if active_conversation_id.is_empty() {
                super::NEW_CONVERSATION_DRAFT_KEY
            } else {
                active_conversation_id
            };
            let (next_draft, next_attachments) = self
                .persistence
                .conversation_draft(next_draft_key)
                .cloned()
                .unwrap_or_default();
            if store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked()
                != next_draft
            {
                store
                    .conversation()
                    .composer()
                    .draft_prompt()
                    .set(next_draft);
            }
            if store
                .conversation()
                .composer()
                .composer_attachments()
                .get_untracked()
                != next_attachments
            {
                store
                    .conversation()
                    .composer()
                    .composer_attachments()
                    .set(next_attachments);
                store
                    .conversation()
                    .composer()
                    .composer_attachment_slots()
                    .set(BTreeMap::new());
            }

            store
                .shell()
                .active_conversation_id()
                .set(active_conversation_id.to_owned());
            store
                .conversation()
                .overlays()
                .answer_replacement()
                .set(None);
            self.sync_active_queued_prompts_to_store(store, active_conversation_id);
            if !store.shell().activity_focus_id().get_untracked().is_empty() {
                store.shell().activity_focus_id().set(String::new());
            }
            self.reload_visible_changes(store);
        }
        if !active_conversation_id.is_empty() {
            let mut unread = store
                .conversation()
                .live()
                .unread_conversation_ids()
                .get_untracked();
            if unread.iter().any(|id| id == active_conversation_id) {
                unread.retain(|id| id != active_conversation_id);
                store
                    .conversation()
                    .live()
                    .unread_conversation_ids()
                    .set(unread);
            }
        }
        if project_switched || conversation_switched {
            let choice = store.conversation().composer().new_conversation_choice();
            choice.set_if_changed(Default::default());
            if store
                .conversation()
                .composer()
                .editing_user_turn_index()
                .get_untracked()
                .is_some()
            {
                store
                    .conversation()
                    .composer()
                    .editing_user_turn_index()
                    .set(None);
            }
            if !store
                .conversation()
                .interactions()
                .ask_user_selected()
                .get_untracked()
                .is_empty()
            {
                store
                    .conversation()
                    .interactions()
                    .ask_user_selected()
                    .set(Vec::new());
            }
            if !store
                .conversation()
                .interactions()
                .ask_user_free_texts()
                .get_untracked()
                .is_empty()
            {
                store
                    .conversation()
                    .interactions()
                    .ask_user_free_texts()
                    .set(BTreeMap::new());
            }
            if !store
                .conversation()
                .interactions()
                .plan_revision_feedbacks()
                .get_untracked()
                .is_empty()
            {
                store
                    .conversation()
                    .interactions()
                    .plan_revision_feedbacks()
                    .set(BTreeMap::new());
            }
        }
        let (ask_rows, plan_rows) = interaction_rows_from_requests(interactions);
        // A load may have begun before they changed.
        let modes = {
            let guard = self.harness_read();
            if let Ok(conversation) = ConversationId::new(active_conversation_id) {
                conversation_modes(&guard, &conversation)
            } else {
                let project = ProjectId::new(active_project_id).ok();
                let project = project.and_then(|id| guard.product_store().get_project(&id).ok());
                let choice = store.conversation().composer().new_conversation_choice();
                new_conversation_modes(&guard, project.as_ref(), choice.get_untracked())
            }
        };
        show_modes(store, modes);
        self.sync_session_state(store, active_conversation_id);
        let next_provider_override = conversation_provider_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if store
            .conversation()
            .composer()
            .conversation_provider_override()
            .get_untracked()
            != next_provider_override
        {
            store
                .conversation()
                .composer()
                .conversation_provider_override()
                .set(next_provider_override);
        }
        let next_model_override = conversation_model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if store
            .conversation()
            .composer()
            .conversation_model_override()
            .get_untracked()
            != next_model_override
        {
            store
                .conversation()
                .composer()
                .conversation_model_override()
                .set(next_model_override);
        }
        if store
            .conversation()
            .interactions()
            .pending_ask_users()
            .get_untracked()
            != ask_rows
        {
            store
                .conversation()
                .interactions()
                .pending_ask_users()
                .set(ask_rows);
        }
        if store
            .conversation()
            .interactions()
            .pending_plan_reviews()
            .get_untracked()
            != plan_rows
        {
            store
                .conversation()
                .interactions()
                .pending_plan_reviews()
                .set(plan_rows);
        }

        let pending_count = trajectory_view
            .map(LiliaTrajectoryView::pending_approval_count)
            .unwrap_or(0);
        if store
            .conversation()
            .interactions()
            .pending_approval_count()
            .get_untracked()
            != pending_count
        {
            store
                .conversation()
                .interactions()
                .pending_approval_count()
                .set(pending_count);
        }
        let total_events = trajectory_view.map(|view| view.total_events).unwrap_or(0);
        if store
            .conversation()
            .timeline()
            .timeline_event_count()
            .get_untracked()
            != total_events
        {
            store
                .conversation()
                .timeline()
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
        apply_conversation_telemetry_to_store(store, trajectory_view);

        let project_rows: Vec<ProjectRow> = projects.iter().map(ProjectRow::from_project).collect();
        if store.shell().projects().get_untracked() != project_rows {
            store.shell().projects().set(project_rows);
        }

        let conversation_rows: Vec<ConversationRow> = {
            let guard = self.harness_read();
            conversations
                .iter()
                .map(|conversation| {
                    ConversationRow::from_conversation(conversation, guard.run_states())
                })
                .collect()
        };
        if store.shell().conversations().get_untracked() != conversation_rows {
            store.shell().conversations().set(conversation_rows);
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
        let next_pinned_conversations: Vec<String> = conversations
            .iter()
            .filter(|t| t.pinned && !t.archived)
            .map(|t| t.id.as_str().to_owned())
            .collect();
        if store.shell().pinned_conversation_ids().get_untracked() != next_pinned_conversations {
            store
                .shell()
                .pinned_conversation_ids()
                .set(next_pinned_conversations.clone());
        }
        let next_unreadable = unreadable_conversation_ids(&self.harness_read());
        let unreadable = store.shell().unreadable_conversation_ids();
        if unreadable.get_untracked() != next_unreadable {
            unreadable.set(next_unreadable);
        }
        let next_archived_conversations: Vec<String> = conversations
            .iter()
            .filter(|t| t.archived)
            .map(|t| t.id.as_str().to_owned())
            .collect();
        if store.shell().archived_conversation_ids().get_untracked() != next_archived_conversations
        {
            store
                .shell()
                .archived_conversation_ids()
                .set(next_archived_conversations.clone());
        }
        self.persistence.update_layout_prefs(
            |prefs| {
                prefs.active_project_id = active_project_id.to_owned();
                prefs.active_conversation_id = active_conversation_id.to_owned();
            },
            false,
            false,
        );
        if conversation_switched {
            self.persist_drafts_sync();
        }
        self.composer.prompt_history_cursor = None;
        for msg in messages {
            if msg.role == lilia_harness::AgentRole::User {
                let text = &msg.content;
                let trimmed = text.trim();
                if !trimmed.is_empty() && !self.composer.prompt_history.iter().any(|h| h == trimmed)
                {
                    self.composer.prompt_history.push(trimmed.to_owned());
                    if self.composer.prompt_history.len() > super::MAX_PROMPT_HISTORY_ITEMS {
                        self.composer.prompt_history.remove(0);
                    }
                }
            }
        }

        store
            .conversation()
            .timeline()
            .checkpoints()
            .set(checkpoints.to_vec());
        let mut timeline_entries = self.timeline_rows(store, messages, trajectory_view);
        let checkpoint_pairs: Vec<(String, usize)> = checkpoints
            .iter()
            .map(|cp| (cp.turn_id.clone(), cp.files.len()))
            .collect();
        attach_checkpoints_to_timeline(&mut timeline_entries, &checkpoint_pairs);
        if store
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked()
            != timeline_entries
        {
            super::turn::refresh_search_matches(store, &timeline_entries);
            store
                .conversation()
                .timeline()
                .timeline_entries()
                .set(timeline_entries);
        }
        let shown_copied_turn = store.conversation().timeline().last_copied_turn();
        if shown_copied_turn.get_untracked() != last_copied_turn {
            shown_copied_turn.set(last_copied_turn);
        }
        self.show_awaited_message(store);
        self.follow_outputs(store);
        self.search_again_soon();

        let approval_rows: Vec<ApprovalRow> = trajectory_view
            .map(approval_rows_from_view)
            .unwrap_or_default();
        if store
            .conversation()
            .interactions()
            .approvals()
            .get_untracked()
            != approval_rows
        {
            store
                .conversation()
                .interactions()
                .approvals()
                .set(approval_rows);
        }

        let trajectory_rows: Vec<TrajectoryRow> = trajectory_view
            .map(trajectory_rows_from_view)
            .unwrap_or_default();
        if store.tools().subagents().trajectory().get_untracked() != trajectory_rows {
            store.tools().subagents().trajectory().set(trajectory_rows);
        }

        let terminal_rows: Vec<TerminalRecordRow> =
            terminal_rows_from_conversation(messages, trajectory_view);
        if store.tools().terminal().terminal_records().get_untracked() != terminal_rows {
            store
                .tools()
                .terminal()
                .terminal_records()
                .set(terminal_rows);
        }

        self.show_subagents(store, subagents.to_vec());

        self.refresh_project_commands(store);
        workspace_switched
    }

    pub(in crate::app) fn sync_active_conversation_projection(
        &mut self,
        window_id: WindowId,
        store: Store<WorkbenchStore>,
        preferred_project_id: Option<&str>,
        preferred_conversation_id: Option<&str>,
    ) -> Result<bool, DesktopError> {
        let guard = self.harness_read();
        let projects = guard.list_projects()?;
        let conversations = guard.list_conversations()?;
        let ResolvedSelection {
            project_id: active_project_id,
            conversation_id: active_conversation_id,
            messages,
            trajectory_view,
            last_copied_turn,
            subagents,
        } = resolve_selection_with_harness(
            &guard,
            &projects,
            &conversations,
            preferred_project_id,
            preferred_conversation_id,
        )?;
        let (
            conversation_provider_override,
            conversation_model_override,
            interactions,
            checkpoints,
        ) = if !active_conversation_id.is_empty()
            && let Ok(parsed_conversation) = ConversationId::new(&active_conversation_id)
        {
            (
                guard.conversation_provider_override(&parsed_conversation),
                guard.conversation_model_override(&parsed_conversation),
                guard
                    .conversation_pending_interactions(&parsed_conversation)
                    .unwrap_or_default(),
                load_conversation_checkpoints(&guard, &parsed_conversation),
            )
        } else {
            (None, None, Vec::new(), Vec::new())
        };
        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        let workspace = shown_workspace(
            &guard,
            window_id.0,
            active_workspace,
            &active_conversation_id,
        );
        let workspace_changed = guard.switch_window_workspace(workspace.clone());
        drop(guard);
        if workspace_changed {
            self.start_servers(store, workspace);
        }
        self.begin_conversation_selection(store);
        let workspace_switched = self.apply_conversation_selection_to_store(
            store,
            &projects,
            &conversations,
            &active_project_id,
            &active_conversation_id,
            conversation_provider_override.as_deref(),
            conversation_model_override.as_deref(),
            &interactions,
            &messages,
            trajectory_view.as_ref(),
            &subagents,
            &checkpoints,
            last_copied_turn,
        );
        Ok(workspace_switched)
    }

    pub(in crate::app) fn activate_created_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let workspace_switched = self.sync_active_conversation_projection(
            window_id,
            store,
            (!project_id.is_empty()).then_some(project_id),
            Some(conversation_id),
        )?;
        self.sync_browser_viewport(window_id, None);
        if workspace_switched {
            Self::sync_open_files_project_tabs(store, &active_workspace_id(store));
            self.sync_skills_from_report(store);
            self.sync_workspace_tree_for_project(window_id, None, true)?;
            let _ = self.refresh_diff_with_ctx(window_id, cx, None);
            self.terminal_follows_workspace(window_id, cx)?;
        }
        Ok(())
    }

    /// Makes what `store` shows the workspace of its window, whose servers start in the background.
    pub(in crate::app) fn use_window_workspace(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<WindowWorkspace, DesktopError> {
        let workspace = self.window_workspace(store)?;
        let changed = self
            .harness_read()
            .switch_window_workspace(workspace.clone());
        if changed {
            self.start_servers(store, workspace.clone());
        }
        Ok(workspace)
    }

    pub(in crate::app) fn start_servers(
        &self,
        store: Store<WorkbenchStore>,
        workspace: WindowWorkspace,
    ) {
        let window = WindowId(workspace.window);
        let Some(dispatch_ctx) = self.dispatch_context_for(window, None) else {
            self.harness_read().engine().reconcile_servers(&workspace);
            store
                .settings()
                .mcp_servers()
                .set(self.load_mcp_server_rows(&workspace));
            return;
        };
        let harness = self.harness_arc();
        std::thread::spawn(move || reconcile_servers(&harness, &workspace, &dispatch_ctx));
    }

    /// Numbers a selection of the window of `store`; results of its earlier ones are dropped.
    pub(crate) fn begin_conversation_selection(&self, store: Store<WorkbenchStore>) -> u64 {
        let request_seq = self.next_selection_req_seq.fetch_add(1, Ordering::AcqRel);
        store.shell().selection_request().set(request_seq);
        store.shell().loading_selection().set(None);
        request_seq
    }

    /// Loads what the window shows once more, or what the user chose while that still loads.
    pub(in crate::app) fn spawn_reload_selection(
        &self,
        dispatch_ctx: RuntimeProgramContext<DesktopMessage>,
        store: Store<WorkbenchStore>,
        shown: SelectionLoad,
    ) {
        let loading = store.shell().loading_selection();
        let chosen = loading.get_untracked();
        self.spawn_load_conversation_selection(dispatch_ctx, chosen.clone().unwrap_or(shown));
        loading.set(chosen);
    }

    pub(in crate::app) fn spawn_load_conversation_selection(
        &self,
        dispatch_ctx: RuntimeProgramContext<DesktopMessage>,
        load: SelectionLoad,
    ) {
        let Some(session) = self.windows.get(&dispatch_ctx.window_id()) else {
            return;
        };
        let request_seq = self.begin_conversation_selection(session.store);
        let loading = session.store.shell().loading_selection();
        loading.set(Some(load.clone()));
        let SelectionLoad {
            project_id: preferred_project_id,
            conversation_id: preferred_conversation_id,
            current_conversation_id: current_conversation,
        } = load;
        let harness = self.harness_arc();
        let load = move || -> Result<ConversationSelectionPayload, DesktopError> {
            let guard = harness.read().unwrap_or_else(|e| e.into_inner());
            let projects = guard.list_projects()?;
            let conversations = guard.list_conversations()?;
            let resolved_conversation = match (
                &preferred_project_id,
                &preferred_conversation_id,
                &current_conversation,
            ) {
                (Some(project_id), None, Some(cur)) => select_default_active_conversation_id(
                    &projects,
                    &conversations,
                    Some(project_id.as_str()),
                    Some(cur.as_str()),
                ),
                _ => preferred_conversation_id,
            };
            let resolved_project = preferred_project_id.or_else(|| {
                resolved_conversation.as_deref().and_then(|tid| {
                    conversations
                        .iter()
                        .find(|conversation| conversation.id.as_str() == tid)
                        .map(|conversation| conversation.project_id.as_str().to_owned())
                })
            });
            let ResolvedSelection {
                project_id,
                conversation_id,
                messages,
                trajectory_view,
                last_copied_turn,
                subagents,
            } = resolve_selection_with_harness(
                &guard,
                &projects,
                &conversations,
                resolved_project.as_deref(),
                resolved_conversation.as_deref(),
            )?;
            let (
                conversation_provider_override,
                conversation_model_override,
                interactions,
                checkpoints,
            ) = if !conversation_id.is_empty()
                && let Ok(parsed_conversation) = ConversationId::new(&conversation_id)
            {
                (
                    guard.conversation_provider_override(&parsed_conversation),
                    guard.conversation_model_override(&parsed_conversation),
                    guard
                        .conversation_pending_interactions(&parsed_conversation)
                        .unwrap_or_default(),
                    load_conversation_checkpoints(&guard, &parsed_conversation),
                )
            } else {
                (None, None, Vec::new(), Vec::new())
            };
            drop(guard);
            Ok(ConversationSelectionPayload {
                request_seq,
                projects,
                conversations,
                project_id,
                conversation_id,
                conversation_provider_override,
                conversation_model_override,
                messages,
                trajectory: trajectory_view,
                last_copied_turn,
                subagents,
                interactions,
                checkpoints,
            })
        };
        std::thread::spawn(move || {
            let answer = match load() {
                Ok(payload) => ShellMsg::ConversationSelectionLoaded(Box::new(payload)),
                Err(error) => ShellMsg::ConversationSelectionFailed {
                    request_seq,
                    message: load_failure(&error),
                },
            };
            dispatch_ctx.dispatch(answer.into());
        });
    }

    /// The window goes on showing what it did. A later reload must not open what failed now.
    fn handle_conversation_selection_failed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        request_seq: u64,
        message: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let shell = store.shell();
        if shell.selection_request().get_untracked() != request_seq {
            return Ok(());
        }
        shell.selection_shown().set(request_seq);
        let chosen = shell.loading_selection().get_untracked().is_some();
        shell.loading_selection().set(None);
        let awaited = store.conversation().timeline().awaited_message();
        awaited.set(None);
        if chosen {
            self.show_toast(store, "error", message);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn handle_conversation_selection_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        payload: ConversationSelectionPayload,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if payload.request_seq < store.shell().selection_request().get_untracked() {
            return Ok(());
        }
        let workspace_switched = self.apply_conversation_selection_to_store(
            store,
            &payload.projects,
            &payload.conversations,
            &payload.project_id,
            &payload.conversation_id,
            payload.conversation_provider_override.as_deref(),
            payload.conversation_model_override.as_deref(),
            &payload.interactions,
            &payload.messages,
            payload.trajectory.as_ref(),
            &payload.subagents,
            &payload.checkpoints,
            payload.last_copied_turn,
        );
        self.use_window_workspace(store)?;
        // Complete end-of-turn streaming handoff atomically in the same flush as the reloaded timeline.
        let gen_ids = store
            .conversation()
            .live()
            .generating_conversation_ids()
            .get_untracked();
        let mut streams = store.conversation().live().live_streams().get_untracked();
        let prev_len = streams.len();
        streams.retain(|id, state| !state.handing_off || gen_ids.iter().any(|g| g == id));
        if streams.len() != prev_len {
            store.conversation().live().live_streams().set(streams);
        }
        let timeline_texts: Vec<String> = store
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .filter_map(|e| e.markdown.contains("![").then_some(e.markdown))
            .collect();
        if !timeline_texts.is_empty() {
            self.schedule_inline_markdown_images(window_id, context, &timeline_texts);
        }
        let attachments = store
            .conversation()
            .composer()
            .composer_attachments()
            .get_untracked();
        if !attachments.is_empty() {
            self.schedule_attachment_thumbnails(window_id, context, &attachments);
        }
        self.sync_browser_viewport(window_id, None);
        if workspace_switched {
            self.sync_workspace_tree_for_project(window_id, context, true)?;
        } else if store.shell().active_tab().get_untracked() == WorkbenchTab::Files {
            self.sync_workspace_tree_for_project(window_id, context, false)?;
        }
        if workspace_switched {
            self.refresh_diff_with_ctx(window_id, cx, context)?;
            self.terminal_follows_workspace(window_id, cx)?;
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn sync_subagents_and_domain(
        &self,
        store: Store<WorkbenchStore>,
        active_conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let subagents = if active_conversation_id.is_empty() {
            Vec::new()
        } else {
            let conversation_id =
                ConversationId::new(active_conversation_id).map_err(HarnessError::from)?;
            subagent_rows(&self.harness_read(), &conversation_id)?
        };
        self.show_subagents(store, subagents);
        Ok(())
    }

    pub(in crate::app) fn sync_breadcrumb(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let items = compute_breadcrumb_items(session.store);
        Breadcrumb::set_items(cx, session.breadcrumb, items)?;
        Ok(())
    }

    // === M9 Git Diff Review & Commit ===

    /// The directory the window shows.
    pub(in crate::app) fn active_workspace_ref(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<WorkspaceRef, DesktopError> {
        let id = active_workspace_id(store);
        if id.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先选择一个已绑定工作区的项目",
            ))));
        }
        Ok(WorkspaceRef::parse(&id)?)
    }

    // === M10 Subagent Abort, Memories, Legacy Import, System Tray ===

    fn sync_run_states(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            let shown = store.shell().active_conversation_id().get_untracked();
            let mut shown_run_ended = false;
            let current = session.store.shell().conversations().get_untracked();
            let mut rows = current.clone();
            {
                let guard = self.harness_read();
                for row in &mut rows {
                    let Ok(conversation_id) = ConversationId::new(&row.id) else {
                        continue;
                    };
                    let state = guard.run_states().state(&conversation_id);
                    if row.run_state != state {
                        shown_run_ended |= row.id == shown
                            && row.run_state == ConversationRunState::Running
                            && !Self::is_conversation_generating(store, &shown);
                        row.run_state = state;
                        row.updated_at_ms = crate::store::current_unix_ms();
                    }
                }
            }
            let changed = rows != current;
            if changed {
                session.store.shell().conversations().set(rows);
            }
            // The agent may have changed what the project runs.
            self.refresh_project_commands(session.store);
            self.offer_due_plugins(window_id);
            cx.flush_reactive()?;
            if changed {
                self.search_again_soon();
                self.sync_tray_running_count();
            }
            // Another window, the phone or an automation ran it, and only that one was told.
            if shown_run_ended && let Some(context) = self.dispatch_context_for(window_id, None) {
                let project = store.shell().active_project_id().get_untracked();
                let shown = SelectionLoad {
                    project_id: (!project.is_empty()).then_some(project),
                    conversation_id: Some(shown),
                    current_conversation_id: None,
                };
                self.spawn_reload_selection(context, store, shown);
            }
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.send_waiting_prompt(window_id, cx, None)
    }

    pub(in crate::app) fn refresh_global_pending_interactions(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) {
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let projects = guard.list_projects().unwrap_or_default();
                let conversations = guard.list_conversations().unwrap_or_default();
                let rows = collect_global_pending_interactions(&guard, &projects, &conversations);
                drop(guard);
                dispatch_ctx.dispatch(ShellMsg::GlobalPendingRefreshed(rows).into());
            });
            return;
        }
        let rows = {
            let guard = self.harness_read();
            let projects = guard.list_projects().unwrap_or_default();
            let conversations = guard.list_conversations().unwrap_or_default();
            collect_global_pending_interactions(&guard, &projects, &conversations)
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

pub(super) fn is_conversation_actively_selectable(
    conversation: &ProductConversation,
    projects: &[Project],
) -> bool {
    !conversation.archived
        && !projects.iter().any(|project| {
            project.id == conversation.project_id
                && project.archive == ProjectArchiveState::Archived
        })
}

pub(super) fn select_default_active_conversation_id(
    projects: &[Project],
    conversations: &[ProductConversation],
    preferred_project_id: Option<&str>,
    keep_conversation_id: Option<&str>,
) -> Option<String> {
    if let Some(keep) = keep_conversation_id
        && let Some(project_id) = preferred_project_id
        && conversations.iter().any(|conversation| {
            conversation.id.as_str() == keep
                && conversation.project_id.as_str() == project_id
                && is_conversation_actively_selectable(conversation, projects)
        })
    {
        return Some(keep.to_owned());
    }
    conversations
        .iter()
        .filter(|conversation| {
            preferred_project_id.is_none_or(|id| conversation.project_id.as_str() == id)
                && conversation.workflow_run_id.is_none()
                && is_conversation_actively_selectable(conversation, projects)
        })
        .max_by_key(|conversation| conversation.updated_at)
        .map(|conversation| conversation.id.as_str().to_owned())
}

fn unreadable_conversation_ids(harness: &lilia_harness::LiliaHarnessRuntime) -> Vec<String> {
    let ids = harness.unreadable_conversations().into_iter();
    ids.map(|id| id.as_str().to_owned()).collect()
}

pub(super) fn resolve_selection_with_harness(
    harness: &lilia_harness::LiliaHarnessRuntime,
    projects: &[Project],
    conversations: &[ProductConversation],
    preferred_project_id: Option<&str>,
    preferred_conversation_id: Option<&str>,
) -> Result<ResolvedSelection, DesktopError> {
    let selected_conversation = preferred_conversation_id
        .and_then(|id| {
            conversations
                .iter()
                .find(|conversation| conversation.id.as_str() == id)
        })
        .or_else(|| {
            select_default_active_conversation_id(
                projects,
                conversations,
                preferred_project_id,
                None,
            )
            .and_then(|id| {
                conversations
                    .iter()
                    .find(|conversation| conversation.id.as_str() == id)
            })
        });

    let active_conversation_id = selected_conversation
        .map(|conversation| conversation.id.as_str().to_owned())
        .unwrap_or_default();

    let active_project_id = preferred_project_id
        .and_then(|id| projects.iter().find(|project| project.id.as_str() == id))
        .map(|project| project.id.as_str().to_owned())
        .or_else(|| {
            selected_conversation.map(|conversation| conversation.project_id.as_str().to_owned())
        })
        .or_else(|| {
            projects
                .iter()
                .find(|project| project.id.as_str() != lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID)
                .or_else(|| projects.first())
                .map(|project| project.id.as_str().to_owned())
        })
        .unwrap_or_default();

    let read_history = || -> Result<_, DesktopError> {
        let conversation_id =
            ConversationId::new(&active_conversation_id).map_err(HarnessError::from)?;
        let messages = harness.conversation_messages(&conversation_id)?;
        let trajectory = harness.conversation_trajectory(&conversation_id)?;
        let subagents = subagent_rows(harness, &conversation_id)?;
        // Without it nothing tells where a fork begins to be its own.
        let last_copied_turn = harness.last_copied_turn(&conversation_id).unwrap_or(None);
        Ok((messages, Some(trajectory), last_copied_turn, subagents))
    };
    let nothing = (Vec::new(), None, None, Vec::new());
    let (messages, trajectory_view, last_copied_turn, subagents) =
        if active_conversation_id.is_empty() {
            nothing
        } else {
            match read_history() {
                // It can still be selected, to be deleted.
                Err(DesktopError::Harness(HarnessError::HistoryUnreadable)) => nothing,
                read => read?,
            }
        };

    Ok(ResolvedSelection {
        project_id: active_project_id,
        conversation_id: active_conversation_id,
        messages,
        trajectory_view,
        last_copied_turn,
        subagents,
    })
}

pub(super) fn build_trajectory_jsonl(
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

pub(in crate::app) fn load_conversation_checkpoints(
    guard: &lilia_harness::LiliaHarnessRuntime,
    conversation_id: &ConversationId,
) -> Vec<ConversationCheckpointInfo> {
    guard
        .list_conversation_checkpoints(conversation_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|cp| !cp.files.is_empty())
        .map(|cp| ConversationCheckpointInfo {
            turn_id: cp.turn_id,
            files: cp.files,
        })
        .collect()
}

pub(in crate::app) fn write_atomic_trajectory_file(
    target: &Path,
    jsonl: &str,
) -> Result<(), String> {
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

pub(in crate::app) fn parse_reasoning_effort(key: &str) -> ReasoningEffort {
    match key.trim().to_ascii_lowercase().as_str() {
        "low" => ReasoningEffort::Low,
        "medium" => ReasoningEffort::Medium,
        "high" => ReasoningEffort::High,
        _ => ReasoningEffort::Auto,
    }
}

pub(in crate::app) fn reasoning_effort_key(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Auto => "auto",
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
    }
}

pub(in crate::app) fn provider_models_map(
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

pub(in crate::app) fn apply_conversation_telemetry_to_store(
    store: Store<WorkbenchStore>,
    view: Option<&LiliaTrajectoryView>,
) {
    let (used_tokens, context_window, context_percent, cost_label) =
        telemetry_conversation_metrics(view);
    let auto_compact_threshold = view.and_then(|v| v.auto_compact_threshold).unwrap_or(0);
    let timeline = store.conversation().timeline();
    if timeline.telemetry_context_used_tokens().get_untracked() != used_tokens {
        timeline.telemetry_context_used_tokens().set(used_tokens);
    }
    if timeline.telemetry_context_window().get_untracked() != context_window {
        timeline.telemetry_context_window().set(context_window);
    }
    if timeline.telemetry_auto_compact_threshold().get_untracked() != auto_compact_threshold {
        timeline
            .telemetry_auto_compact_threshold()
            .set(auto_compact_threshold);
    }
    if timeline.telemetry_context_percent().get_untracked() != context_percent {
        timeline.telemetry_context_percent().set(context_percent);
    }
    if timeline.telemetry_cost_label().get_untracked() != cost_label {
        timeline.telemetry_cost_label().set(cost_label);
    }
}

pub(crate) fn telemetry_conversation_metrics(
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
        _ => String::from("没有价格"),
    };
    (used_tokens, context_window, percent, cost_label)
}

pub(crate) fn collect_global_pending_interactions(
    harness: &lilia_harness::LiliaHarnessRuntime,
    projects: &[Project],
    conversations: &[ProductConversation],
) -> Vec<crate::store::GlobalPendingInteractionRow> {
    let mut rows = Vec::new();
    for conversation in conversations {
        if !is_conversation_actively_selectable(conversation, projects)
            || harness.run_states().state(&conversation.id)
                != lilia_harness::ConversationRunState::WaitingUser
        {
            continue;
        }
        let approvals = harness
            .conversation_pending_approvals(&conversation.id)
            .map(|v| v.len())
            .unwrap_or(0);
        let interactions = harness
            .conversation_pending_interactions(&conversation.id)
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
                conversation_id: conversation.id.as_str().to_owned(),
                conversation_title: conversation.title.clone(),
                kind_label,
                count: total,
            });
        }
    }
    rows
}
