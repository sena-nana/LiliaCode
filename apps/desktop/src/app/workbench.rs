use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use lilia_harness::{
    DomainSummary, HarnessError, LiliaMode, LiliaTrajectoryView, ProductTask, Project, ProjectId,
    TaskId,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::view::{Store, StoreList, StorePath};
use nana_ui::runtime::{ActionId, AppContext, KeyContext};
use nana_ui::theme::{ThemeAppearance, builtin_theme_arc};
use nana_ui_platform::{KeyInput, KeyState, WindowId};

use crate::actions::{
    ACTION_COMPACT_SESSION, ACTION_FORK_SESSION, ACTION_NEW_TASK, ACTION_OPEN_PROJECT,
    ACTION_REFRESH_DIFF, ACTION_REFRESH_FILES, ACTION_REFRESH_RUNTIME, ACTION_STOP_GENERATION,
    ACTION_TOGGLE_INSPECTOR, ACTION_TOGGLE_PLAN_MODE, ACTION_TOGGLE_SIDEBAR, ACTION_TOGGLE_THEME,
    mode_for_action_id, search_palette_actions, tab_for_action_id,
};
use crate::composer::{
    ParsedSlashCommand, apply_mention_selection, parse_slash_command, persist_clipboard_image,
    persist_file_attachment, skill_rows_from_descriptors,
};
use crate::store::{
    ApprovalRow, DomainItemRow, MessageRow, ProjectRow, SettingsSection, SubagentRow, TaskRow,
    TelemetrySnapshot, TerminalRecordRow, TrajectoryRow, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab, approval_rows_from_view, browser_host_request_rows_from_requests,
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
    compute_breadcrumb_items, default_detail_width_for_viewport,
};

use super::coding::{collect_workspace_files, project_workspace_root};
use super::settings_extensions::{
    automation_row_from_spec, automation_run_row_from_record, custom_profile_row_from_named,
    memory_row_from_record, migration_run_row_from_record,
};
use super::terminal_browser::pty_tab_rows_from_manager;
use super::{
    DesktopError, LiliaDesktopApp, ResolvedSelection, appearance_name, has_bound_workspace,
    interaction_rows_from_requests,
};

impl LiliaDesktopApp {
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
                self.sync_extensions_config(store)?;
            }
            WorkbenchTab::Settings => {
                self.sync_providers(store)?;
                self.sync_remote(store)?;
                self.sync_web_search(store);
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
        self.show_toast(store, "info", "已删除项目");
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
        self.show_toast(store, "info", "已删除会话");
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
        self.show_toast(store, "success", format!("已打开项目 {}", project.name));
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

    pub fn toggle_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let next = !store.command_palette_open().get_untracked();
        store.command_palette_open().set(next);
        store.command_palette_query().set(String::new());
        store.command_palette_selected().set(0);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn close_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.command_palette_open().get_untracked() {
            store.command_palette_open().set(false);
            store.command_palette_query().set(String::new());
            store.command_palette_selected().set(0);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn navigate_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        delta: i32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !store.command_palette_open().get_untracked() {
            return Ok(());
        }
        let query = store.command_palette_query().get_untracked();
        let count = search_palette_actions(&session.registry, &query).len();
        if count == 0 {
            store.command_palette_selected().set(0);
            cx.flush_reactive()?;
            return Ok(());
        }
        let current = store
            .command_palette_selected()
            .get_untracked()
            .min(count - 1);
        let next = if delta < 0 {
            if current == 0 { count - 1 } else { current - 1 }
        } else {
            (current + 1) % count
        };
        store.command_palette_selected().set(next);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn confirm_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let selected_action = {
            let Some(session) = self.windows.get(&window_id) else {
                return Ok(());
            };
            let store = session.store;
            if !store.command_palette_open().get_untracked() {
                return Ok(());
            }
            let query = store.command_palette_query().get_untracked();
            let items = search_palette_actions(&session.registry, &query);
            if items.is_empty() {
                None
            } else {
                let idx = store
                    .command_palette_selected()
                    .get_untracked()
                    .min(items.len() - 1);
                Some(ActionId::new(items[idx].id.clone()))
            }
        };
        if let Some(action_id) = selected_action {
            self.execute_command_palette_action(window_id, cx, context, &action_id)?;
        }
        Ok(())
    }

    pub fn execute_command_palette_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        action: &ActionId,
    ) -> Result<(), DesktopError> {
        self.close_command_palette(window_id, cx)?;
        if action.as_str() == ACTION_OPEN_PROJECT {
            if let Some(ctx) = context {
                ctx.dispatch(DesktopMessage::PickProjectFolder);
            }
            return Ok(());
        }
        self.dispatch_window_action(window_id, cx, action)
    }

    pub fn attach_composer_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        paths: Vec<PathBuf>,
    ) -> Result<usize, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(0);
        };
        let store = session.store;
        let home = self.harness.paths().home().to_path_buf();
        let mut attachments = store.composer_attachments().get_untracked();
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
            store.composer_attachments().set(attachments);
            let msg = if added == 1 {
                String::from("已添加 1 个附件")
            } else {
                format!("已添加 {added} 个附件")
            };
            store.status_text().set(msg.clone());
            self.show_toast(store, "success", msg);
        } else if let Some(err) = last_error {
            self.show_toast(store, "warning", err);
        }
        cx.flush_reactive()?;
        Ok(added)
    }

    pub fn paste_clipboard_attachments(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        if let Ok(Some(image)) = lilia_platform::clipboard::read_image() {
            let home = self.harness.paths().home().to_path_buf();
            match persist_clipboard_image(&home, &image) {
                Ok(row) => {
                    let mut attachments = store.composer_attachments().get_untracked();
                    attachments.push(row);
                    store.composer_attachments().set(attachments);
                    let msg = format!("已粘贴剪贴板图片 ({}×{})", image.width, image.height);
                    store.status_text().set(msg.clone());
                    self.show_toast(store, "success", msg);
                    cx.flush_reactive()?;
                    return Ok(true);
                }
                Err(err) => {
                    self.show_toast(store, "warning", err);
                    cx.flush_reactive()?;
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
        let mut attachments = store.composer_attachments().get_untracked();
        let before = attachments.len();
        attachments.retain(|item| item.id != attachment_id);
        if attachments.len() != before {
            store.composer_attachments().set(attachments);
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
        let draft = store.draft_prompt().get_untracked();
        let updated = apply_mention_selection(&draft, rel_path);
        store.draft_prompt().set(updated);
        store.composer_popup_dismissed().set(true);
        store.composer_popup_selected().set(0);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn export_trajectory_jsonl(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let task_id = store.active_task_id().get_untracked();
        if task_id.is_empty() {
            self.show_toast(store, "warning", "当前没有可导出的活动任务轨迹");
            cx.flush_reactive()?;
            return Ok(());
        }
        let parsed =
            lilia_harness::TaskId::new(&task_id).map_err(lilia_harness::HarnessError::from)?;
        let events = self.harness.task_events(&parsed)?;
        let mut jsonl = String::new();
        if events.is_empty() {
            for row in store.trajectory().get_untracked() {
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
        if jsonl.is_empty() {
            self.show_toast(store, "info", "当前任务暂无可导出的执行轨迹记录");
            cx.flush_reactive()?;
            return Ok(());
        }

        let dir = self
            .harness
            .paths()
            .product_artifacts_root()
            .join("trajectories");
        std::fs::create_dir_all(&dir).map_err(|err| {
            DesktopError::Harness(lilia_harness::HarnessError::Agent(format!(
                "创建轨迹导出目录失败: {err}"
            )))
        })?;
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
        let target = dir.join(format!("{safe_task}.jsonl"));
        let tmp = dir.join(format!(".{safe_task}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, jsonl.as_bytes()).map_err(|err| {
            DesktopError::Harness(lilia_harness::HarnessError::Agent(format!(
                "写入轨迹临时文件失败: {err}"
            )))
        })?;
        std::fs::rename(&tmp, &target).map_err(|err| {
            let _ = std::fs::remove_file(&tmp);
            DesktopError::Harness(lilia_harness::HarnessError::Agent(format!(
                "保存轨迹文件失败: {err}"
            )))
        })?;
        let display = target.to_string_lossy().into_owned();
        self.show_toast(store, "success", format!("已导出执行轨迹：{display}"));
        store.status_text().set(format!("轨迹已导出到 {display}"));
        cx.flush_reactive()?;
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
        let skills = store.discovered_skills().get_untracked();
        let Some(parsed) = parse_slash_command(raw_command, &skills) else {
            return Ok(false);
        };

        store.draft_prompt().set(String::new());
        store.composer_popup_dismissed().set(false);

        match parsed {
            ParsedSlashCommand::Clear => {
                let project_id = store.active_project_id().get_untracked();
                self.new_task_in_project(window_id, cx, &project_id)?;
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    self.show_toast(store, "info", "已新建空白会话");
                }
                cx.flush_reactive()?;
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
                } else {
                    self.show_toast(
                        store,
                        "warning",
                        "可用模式：standard、code、minimal、creator",
                    );
                    cx.flush_reactive()?;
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
                let prompt = if let Ok(Some(invocation)) =
                    self.harness.resolve_slash_skill(raw_command)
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
                    store.draft_prompt().set(prompt);
                    self.show_toast(store, "info", format!("已载入技能 `{name}`"));
                    cx.flush_reactive()?;
                }
                Ok(true)
            }
        }
    }

    fn handle_composer_popup_key(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        logical: &str,
        prevent_default: bool,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        let terminal_card_active = prevent_default
            && store.inspector_visible().get_untracked()
            && store
                .open_right_cards()
                .get_untracked()
                .contains(&WorkbenchTab::Terminal)
            && store.terminal_subtab().get_untracked() != "agent";
        if store.active_tab().get_untracked() != WorkbenchTab::Conversation
            || terminal_card_active
            || store.command_palette_open().get_untracked()
            || store.composer_popup_dismissed().get_untracked()
        {
            return Ok(false);
        }
        let draft = store.draft_prompt().get_untracked();
        let skills = store.discovered_skills().get_untracked();
        let slash_matches = crate::composer::matching_slash_commands(&draft, &skills, 8);
        let mention_candidates = if slash_matches.is_empty() {
            crate::composer::active_mention_query(&draft)
                .map(|m| {
                    let files = store.workspace_files().get_untracked();
                    crate::composer::match_workspace_mentions(&files, &m.query, 8)
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let count = if !slash_matches.is_empty() {
            slash_matches.len()
        } else {
            mention_candidates.len()
        };
        if count == 0 {
            return Ok(false);
        }
        let current = store
            .composer_popup_selected()
            .get_untracked()
            .min(count - 1);
        match logical {
            "ArrowDown" => {
                store.composer_popup_selected().set((current + 1) % count);
                cx.flush_reactive()?;
                Ok(true)
            }
            "ArrowUp" => {
                store.composer_popup_selected().set(if current == 0 {
                    count - 1
                } else {
                    current - 1
                });
                cx.flush_reactive()?;
                Ok(true)
            }
            "Tab" | "Enter" => {
                if let Some(cmd) = slash_matches.get(current) {
                    if logical == "Tab" {
                        store.draft_prompt().set(format!("{} ", cmd.command));
                        store.composer_popup_selected().set(0);
                        cx.flush_reactive()?;
                    } else {
                        self.execute_slash_command(window_id, cx, context, &cmd.command)?;
                    }
                    return Ok(true);
                }
                if let Some(cand) = mention_candidates.get(current) {
                    let updated = crate::composer::apply_mention_selection(&draft, &cand.path);
                    store.draft_prompt().set(updated);
                    store.composer_popup_dismissed().set(true);
                    store.composer_popup_selected().set(0);
                    cx.flush_reactive()?;
                    return Ok(true);
                }
                Ok(false)
            }
            _ => Ok(false),
        }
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
        if !key.modifiers.control
            && !key.modifiers.meta
            && !key.modifiers.alt
            && !key.modifiers.shift
            && matches!(logical, "ArrowUp" | "ArrowDown" | "Tab")
            && self.handle_composer_popup_key(window_id, cx, context, logical, prevent_default)?
        {
            return Ok(true);
        }
        if prevent_default {
            return Ok(false);
        }
        let primary = (key.modifiers.control || key.modifiers.meta) && !key.modifiers.alt;

        if primary {
            match logical.to_ascii_lowercase().as_str() {
                "k" => {
                    self.toggle_command_palette(window_id, cx)?;
                    return Ok(true);
                }
                "n" => {
                    self.close_command_palette(window_id, cx)?;
                    self.dispatch_window_action(window_id, cx, &ActionId::new(ACTION_NEW_TASK))?;
                    return Ok(true);
                }
                "b" => {
                    self.close_command_palette(window_id, cx)?;
                    self.toggle_sidebar(window_id, cx)?;
                    return Ok(true);
                }
                "\\" => {
                    self.close_command_palette(window_id, cx)?;
                    self.toggle_inspector(window_id, cx)?;
                    return Ok(true);
                }
                "s" => {
                    let dirty_file = self.windows.get(&window_id).is_some_and(|s| {
                        !s.store.selected_file_path().get_untracked().is_empty()
                            && s.store.selected_file_dirty().get_untracked()
                            && !s.store.selected_file_readonly().get_untracked()
                    });
                    if dirty_file {
                        self.save_workspace_file(window_id, cx, context)?;
                        return Ok(true);
                    }
                }
                "v" => {
                    let on_conversation = self.windows.get(&window_id).is_some_and(|s| {
                        !s.store.command_palette_open().get_untracked()
                            && s.store.active_tab().get_untracked() == WorkbenchTab::Conversation
                    });
                    if on_conversation && self.paste_clipboard_attachments(window_id, cx)? {
                        return Ok(true);
                    }
                }
                _ => {}
            }
        }

        let palette_open = self
            .windows
            .get(&window_id)
            .is_some_and(|s| s.store.command_palette_open().get_untracked());
        if palette_open {
            match logical {
                "Escape" => {
                    self.close_command_palette(window_id, cx)?;
                    return Ok(true);
                }
                "ArrowDown" => {
                    self.navigate_command_palette(window_id, cx, 1)?;
                    return Ok(true);
                }
                "ArrowUp" => {
                    self.navigate_command_palette(window_id, cx, -1)?;
                    return Ok(true);
                }
                "Enter" => {
                    self.confirm_command_palette(window_id, cx, context)?;
                    return Ok(true);
                }
                _ => return Ok(false),
            }
        }

        if logical == "Escape" {
            let Some(session) = self.windows.get(&window_id) else {
                return Ok(false);
            };
            let store = session.store;
            let draft = store.draft_prompt().get_untracked();
            let has_popup = !store.composer_popup_dismissed().get_untracked()
                && (crate::composer::active_slash_query(&draft).is_some()
                    || crate::composer::active_mention_query(&draft).is_some());
            if has_popup {
                store.composer_popup_dismissed().set(true);
                cx.flush_reactive()?;
                return Ok(true);
            }
            if !store.renaming_project_id().get_untracked().is_empty()
                || !store.renaming_task_id().get_untracked().is_empty()
            {
                self.cancel_rename(window_id, cx)?;
                return Ok(true);
            }
            if store.editing_user_turn_index().get_untracked().is_some() {
                self.cancel_edit_user_message(window_id, cx)?;
                return Ok(true);
            }
            if store.is_generating().get_untracked() {
                self.stop_generation(window_id, cx)?;
                return Ok(true);
            }
            if store.toast_visible().get_untracked() {
                self.dismiss_toast(window_id, cx)?;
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
        self.show_toast(store, "info", "已引用到输入框");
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
        self.show_toast(store, "info", "已复制到剪贴板");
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
                let current_project = store.active_project_id().get_untracked();
                let project = self.ensure_target_project(&current_project)?;
                let created = self.harness.create_task(Some(&project.id), trimmed)?;
                let _ = self.harness.ensure_task_session(&created.id)?;
                if store.active_tab().get_untracked() != WorkbenchTab::Conversation {
                    store.active_tab().set(WorkbenchTab::Conversation);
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
            }
        }
        if let Some(import_path) = request.import_legacy_path
            && let Some(session) = self.windows.get(&window_id)
        {
            let store = session.store;
            let path_str = import_path.to_string_lossy().into_owned();
            store.draft_legacy_db_path().set(path_str);
            self.select_settings_section(window_id, cx, SettingsSection::DataImport)?;
            if import_path.exists() {
                let _ = self.preview_legacy_import_action(window_id, cx);
            } else {
                let msg = format!("指定的旧数据路径不存在：{}", import_path.display());
                store.status_text().set(msg.clone());
                self.show_toast(store, "warning", msg);
                cx.flush_reactive()?;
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

    pub(super) fn build_initial_store(&self) -> Result<WorkbenchStore, DesktopError> {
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
            active_task_id.clone(),
            &messages,
            trajectory_view.as_ref(),
            self.harness.has_registered_provider(),
        );
        initial.theme_name = appearance_name(self.appearance).to_owned();

        if !active_task_id.is_empty()
            && let Ok(parsed_task) = TaskId::new(&active_task_id)
        {
            initial.plan_mode_enabled = self.harness.is_task_plan_mode(&parsed_task);
            if let Ok(interactions) = self.harness.task_pending_interactions(&parsed_task) {
                let (ask_rows, plan_rows) = interaction_rows_from_requests(&interactions);
                initial.pending_ask_users = ask_rows;
                initial.pending_plan_reviews = plan_rows;
            }
        }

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
        initial.tray_keep_awake = remote_status.keep_awake_enabled;

        initial.memories = self
            .harness
            .list_memories(None, None)
            .map(|rows| rows.iter().map(memory_row_from_record).collect())
            .unwrap_or_default();
        initial.automations = self
            .harness
            .list_automations()
            .map(|rows| rows.iter().map(automation_row_from_spec).collect())
            .unwrap_or_default();
        initial.automation_runs = self
            .harness
            .list_automation_runs(None)
            .map(|rows| rows.iter().map(automation_run_row_from_record).collect())
            .unwrap_or_default();
        initial.migration_runs = self
            .harness
            .list_migration_runs()
            .map(|rows| rows.iter().map(migration_run_row_from_record).collect())
            .unwrap_or_default();
        initial.pty_tabs = pty_tab_rows_from_manager(&self.harness.pty_sessions());

        let active_workspace = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        self.harness.set_active_workspace_root(active_workspace);
        initial.discovered_skills = self
            .harness
            .list_skills()
            .map(|skills| skill_rows_from_descriptors(&skills))
            .unwrap_or_default();
        initial.mcp_servers = self.load_mcp_server_rows();
        initial.hook_rules = self.load_hook_rule_rows();
        let web_cfg = self.load_web_search_settings_state();
        initial.web_search_provider = web_cfg.provider;
        initial.web_search_endpoint = web_cfg.endpoint_override;
        initial.web_search_max_results = web_cfg.max_results.to_string();
        initial.web_search_has_key = web_cfg.has_api_key;
        let active_profile_id = self.harness.active_profile_spec().profile_id.clone();
        initial.active_profile_name = active_profile_id
            .strip_prefix("lilia.profile.custom.")
            .unwrap_or_default()
            .to_owned();
        initial.custom_profiles = self
            .harness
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
                initial.workspace_files = collect_workspace_files(&root);
            }
            if let (Ok(snapshot), Ok(diff)) = (
                self.harness.workspace_git_status(&project.id),
                self.harness.workspace_git_diff_unstaged(&project.id),
            ) {
                initial.git_is_repo = snapshot.is_git_repo;
                initial.git_branch = snapshot.branch.clone().unwrap_or_default();
                initial.git_status_summary = git_status_summary_text(&snapshot);
                initial.git_diff_truncated = diff.truncated;
                initial.git_entries = git_status_entries_from_snapshot(&snapshot);
                initial.diff_files = diff_file_rows_from_result(&diff);
                if let Ok(staged) = self.harness.workspace_git_diff_staged(&project.id) {
                    initial.staged_diff_files = diff_file_rows_from_result(&staged);
                }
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

    pub(super) fn sync_store_from_harness(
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
            store.active_task_id().set(active_task_id.clone());
            if !store.activity_focus_id().get_untracked().is_empty() {
                store.activity_focus_id().set(String::new());
            }
        }
        let (plan_enabled, ask_rows, plan_rows) = if !active_task_id.is_empty()
            && let Ok(parsed_task) = TaskId::new(&active_task_id)
        {
            let plan_enabled = self.harness.is_task_plan_mode(&parsed_task);
            let (ask_rows, plan_rows) = self
                .harness
                .task_pending_interactions(&parsed_task)
                .map(|reqs| interaction_rows_from_requests(&reqs))
                .unwrap_or_default();
            (plan_enabled, ask_rows, plan_rows)
        } else {
            (false, Vec::new(), Vec::new())
        };
        if store.plan_mode_enabled().get_untracked() != plan_enabled {
            store.plan_mode_enabled().set(plan_enabled);
        }
        if store.pending_ask_users().get_untracked() != ask_rows {
            store.pending_ask_users().set(ask_rows);
        }
        if store.pending_plan_reviews().get_untracked() != plan_rows {
            store.pending_plan_reviews().set(plan_rows);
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
        let skills = self
            .harness
            .list_skills()
            .map(|list| skill_rows_from_descriptors(&list))
            .unwrap_or_default();
        if store.discovered_skills().get_untracked() != skills {
            store.discovered_skills().set(skills);
        }
        let mcp_servers = self.load_mcp_server_rows();
        if store.mcp_servers().get_untracked() != mcp_servers {
            store.mcp_servers().set(mcp_servers);
        }
        let hooks = self.load_hook_rule_rows();
        if store.hook_rules().get_untracked() != hooks {
            store.hook_rules().set(hooks);
        }
        self.sync_custom_profiles(store);

        self.sync_providers(store)?;
        self.sync_runtime_introspection(store)?;
        self.sync_browser_viewport(store, None);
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

    pub(super) fn sync_subagents_and_domain(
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

    pub(super) fn sync_overview_auto_expand(store: Store<WorkbenchStore>, reset_empty: bool) {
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

    pub(super) fn apply_domain_summary(store: Store<WorkbenchStore>, domain: &DomainSummary) {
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
        let pid = store.active_project_id().get_untracked();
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
        let current_project = store.active_project_id().get_untracked();
        let current_task = store.active_task_id().get_untracked();
        if current_task.is_empty() {
            return Ok(());
        }
        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let aborted = self.harness.abort_subagent(&parsed_task, subagent_id)?;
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
        if store.expanded_subagent_id().get_untracked() == subagent_id {
            store.expanded_subagent_id().set(String::new());
            store.active_subagent_transcript().set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        }
        let entries = self.harness.subagent_transcript(subagent_id)?;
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
        store.expanded_subagent_id().set(subagent_id.to_owned());
        store.active_subagent_transcript().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }
}

fn store_mark_resized(store: Store<WorkbenchStore>, clamped: u32) -> bool {
    if !store.inspector_user_resized().get_untracked() {
        store.inspector_user_resized().set(true);
    }
    store.inspector_width_px().get_untracked() != clamped
}
