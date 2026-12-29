use super::*;
use crate::store::MessageTextSize;

impl LiliaDesktopApp {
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
        let current_conversation = store.shell().active_conversation_id().get_untracked();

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
            self.switch_session_mode(&current_conversation, mode)?;
            self.sync_store_from_harness(
                window_id,
                (!current_project.is_empty()).then_some(current_project.as_str()),
                (!current_conversation.is_empty()).then_some(current_conversation.as_str()),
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
            let shows_light = self.windows.get(&window_id).is_some_and(|session| {
                session.store.shell().theme_name().get_untracked()
                    == appearance_name(ThemeAppearance::Light)
            });
            let next = if shows_light {
                ThemeAppearance::Dark
            } else {
                ThemeAppearance::Light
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
                        .files()
                        .files_find_open_seq()
                        .get_untracked()
                        .wrapping_add(1);
                    session
                        .store
                        .tools()
                        .files()
                        .files_find_open_seq()
                        .set(next);
                    cx.flush_reactive()?;
                    return Ok(());
                }
            }
            return self.open_conversation_search(window_id, cx);
        }

        if action.as_str() == ACTION_TOGGLE_PLAN_MODE {
            return self.toggle_plan_mode(window_id, cx);
        }

        if action.as_str() == ACTION_CYCLE_EXECUTION {
            return self.cycle_composer_mode_or_plan(window_id, cx);
        }

        if action.as_str() == ACTION_RESET_LAYOUT {
            return self.reset_dock_layout(window_id, cx);
        }

        if action.as_str() == ACTION_FORK_SESSION {
            return self.fork_conversation_at_turn(window_id, cx, None);
        }

        if action.as_str() == ACTION_COMPACT_SESSION {
            return self.compact_active_session(window_id, cx);
        }

        if action.as_str() == ACTION_NEW_CONVERSATION {
            return self.new_conversation_in_project(window_id, cx, &current_project);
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
            self.sync_tab_passive_data(window_id, cx, store, tab)?;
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
            self.sync_tab_passive_data(window_id, cx, store, tab)?;
        }
        self.settle_dock(window_id, cx, store)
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
        self.sync_tab_passive_data(window_id, cx, store, tab)?;
        if tab == WorkbenchTab::Terminal {
            let _ = self.handle_terminal_browser_message(
                window_id,
                cx,
                None,
                TerminalBrowserMsg::PtyAutoSpawnIfNeeded,
            );
        }
        self.settle_dock(window_id, cx, store)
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
        let on_screen = !active_tab.is_full_page() && is_dock_pane_front_untracked(store, panel);
        if on_screen {
            hide_dock_pane_in_store(store, panel);
        } else {
            open_dock_pane_in_store(store, panel);
            self.sync_tab_passive_data(window_id, cx, store, panel)?;
            if panel == WorkbenchTab::Terminal {
                let _ = self.handle_terminal_browser_message(
                    window_id,
                    cx,
                    None,
                    TerminalBrowserMsg::PtyAutoSpawnIfNeeded,
                );
            }
        }
        self.settle_dock(window_id, cx, store)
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
        self.settle_dock(window_id, cx, store)
    }

    /// Shows and keeps what was changed about the panels in the store.
    pub(in crate::app) fn settle_dock(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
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
        let close_buttons = Dock::close_buttons(cx, dock);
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
        let viewport = self.ui.window_size;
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
        let plugin_panel_title = self.plugin_panel_title(session.store);
        cx.update_component(toast_stack, |stack, _| {
            crate::view::place_toast_stack(stack, viewport);
        })?;
        if !full_page && let Some(dock) = find_dock_entity(cx, &roots) {
            let needs_update = cx
                .read(dock, |d| {
                    strip_dock_contents(&d.root) != desired_root
                        || d.hidden != desired_hidden
                        || plugin_panel_title.is_some()
                            && dock_title(d, "plugin_panel") != plugin_panel_title.as_ref()
                })
                .unwrap_or(false);
            if needs_update {
                cx.update_component(dock, |d, _| {
                    d.root = desired_root;
                    d.hidden = desired_hidden;
                    if let Some(title) = plugin_panel_title {
                        d.titles.retain(|(id, _)| id.as_ref() != "plugin_panel");
                        d.titles.push((Arc::from("plugin_panel"), title));
                    }
                })?;
                Dock::assemble_panels(cx, dock)?;
            }
        }
        self.sync_dock_targets(window_id, cx);
        Ok(())
    }

    pub(super) fn pull_live_dock_state(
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

    pub(super) fn handle_dock_hidden(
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

    pub(super) fn handle_dock_activated(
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
            self.sync_tab_passive_data(window_id, cx, store, tab)?;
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

    pub(super) fn handle_dock_layout_changed(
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

    pub(super) fn reset_dock_layout(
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

    pub(super) fn sync_tab_passive_data(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        tab: WorkbenchTab,
    ) -> Result<(), DesktopError> {
        match tab {
            WorkbenchTab::Diff => {
                self.sync_git_passive(store)?;
                self.reload_visible_stashes(store);
                self.reload_visible_changes(store);
            }
            WorkbenchTab::Files => {
                self.sync_workspace_tree_for_project(window_id, None, false)?;
            }
            WorkbenchTab::Subagents => {
                let conversation_id = store.shell().active_conversation_id().get_untracked();
                self.sync_subagents_and_domain(store, &conversation_id)?;
            }
            WorkbenchTab::Browser => {
                self.sync_browser(store);
            }
            WorkbenchTab::Settings => {
                self.sync_providers(store)?;
                self.sync_remote(store)?;
                self.read_web_search(window_id, cx)?;
                self.sync_custom_profiles(store);
                self.sync_m10_settings_data(store);
                self.sync_runtime_introspection(store)?;
                self.sync_extensions_config(store)?;
                self.read_agent_catalog(store);
            }
            WorkbenchTab::Conversation
            | WorkbenchTab::Terminal
            | WorkbenchTab::PluginPanel
            | WorkbenchTab::Tasks => {}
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
        self.ui.theme_preference = pref;
        self.ui.appearance = pref.resolve(self.ui.system_appearance);
        let home = self.harness_read().paths().home().to_path_buf();
        if self.dispatch_context_for(window_id, None).is_some() {
            std::thread::spawn(move || {
                let _ = write_theme_preference_to_home(&home, pref);
            });
        } else {
            let _ = write_theme_preference_to_home(&home, pref);
        }
        self.show_appearance(window_id, cx)?;
        self.tasks.dispatch(window_id, ShellMsg::AppearanceChosen);
        Ok(())
    }

    pub(in crate::app) fn set_message_text_size(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        size: MessageTextSize,
    ) -> Result<(), DesktopError> {
        let async_write = self.dispatch_context_for(window_id, None).is_some();
        self.persistence.update_layout_prefs(
            |prefs| prefs.message_text_size = size,
            true,
            async_write,
        );
        self.show_appearance(window_id, cx)?;
        self.tasks.dispatch(window_id, ShellMsg::AppearanceChosen);
        Ok(())
    }

    pub fn apply_appearance_event_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        event: AppearanceEvent,
    ) -> Result<(), DesktopError> {
        let mut theme_id = match self.ui.appearance {
            ThemeAppearance::Light => ThemeId::new("nana.light"),
            ThemeAppearance::Dark | ThemeAppearance::Custom => ThemeId::new("nana.dark"),
        };
        let is_reset = matches!(event, AppearanceEvent::Reset);
        let is_theme_event = matches!(event, AppearanceEvent::Theme(_));
        if is_reset {
            self.ui.appearance_settings.reset();
            let async_write = self.dispatch_context_for(window_id, None).is_some();
            self.persistence.update_layout_prefs(
                |prefs| prefs.message_text_size = MessageTextSize::default(),
                true,
                async_write,
            );
        } else if !apply_appearance_event(&mut theme_id, &mut self.ui.appearance_settings, event) {
            return Ok(());
        }
        if is_reset || is_theme_event {
            let next_pref = if is_reset {
                ThemePreference::default()
            } else if theme_id.as_str() == "nana.light" {
                ThemePreference::Light
            } else {
                ThemePreference::Dark
            };
            self.ui.theme_preference = next_pref;
            self.ui.appearance = next_pref.resolve(self.ui.system_appearance);
        }
        let pref = self.ui.theme_preference;
        let home = self.harness_read().paths().home().to_path_buf();
        let settings_snapshot = self.ui.appearance_settings;
        if self.dispatch_context_for(window_id, None).is_some() {
            std::thread::spawn(move || {
                let _ = write_theme_preference_to_home(&home, pref);
                let _ = write_appearance_settings_to_home(&home, &settings_snapshot);
            });
        } else {
            let _ = write_theme_preference_to_home(&home, pref);
            let _ = write_appearance_settings_to_home(&home, &settings_snapshot);
        }
        self.show_appearance(window_id, cx)?;
        self.tasks.dispatch(window_id, ShellMsg::AppearanceChosen);
        Ok(())
    }

    /// Brings a window to the light or dark and the appearance settings of the app.
    pub(in crate::app) fn show_appearance(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let shell = session.store.shell();
        let theme = appearance_name(self.ui.appearance);
        let preference = self.ui.theme_preference.as_str();
        let settings = self.ui.appearance_settings;
        let same_theme = shell.theme_name().get_untracked() == theme;
        let same_settings = shell.appearance_settings().get_untracked() == settings;
        if !same_theme || !same_settings {
            install_theme_definition(cx, &self.theme_definition())?;
        }
        if !same_theme {
            shell.theme_name().set(theme.to_owned());
        }
        if !same_settings {
            shell.appearance_settings().set(settings);
        }
        let text_size = self.persistence.layout_prefs().message_text_size;
        shell.message_text_size().set_if_changed(text_size);
        if shell.theme_preference().get_untracked() != preference {
            shell.theme_preference().set(preference.to_owned());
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
        let shows_outputs = !store.shell().active_tab().get_untracked().is_full_page()
            && store.outputs().beside_conversation().get_untracked();
        if shows_outputs || store.shell().inspector_visible().get_untracked() {
            hide_all_dock_panes_in_store(store);
        } else {
            let panel = normalize_right_panel(store.shell().active_right_panel().get_untracked());
            open_dock_pane_in_store(store, panel);
            self.sync_tab_passive_data(window_id, cx, store, panel)?;
            if panel == WorkbenchTab::Terminal {
                let _ = self.handle_terminal_browser_message(
                    window_id,
                    cx,
                    None,
                    TerminalBrowserMsg::PtyAutoSpawnIfNeeded,
                );
            }
        }
        self.settle_dock(window_id, cx, store)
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
        let avail = (self.ui.viewport_width_px - sidebar_w).max(600.0);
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

    pub fn set_close_to_tray(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        enabled: bool,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        self.persistence
            .update_layout_prefs(|prefs| prefs.close_to_tray = enabled, false, false);
        if store.shell().close_to_tray().get_untracked() != enabled {
            store.shell().close_to_tray().set(enabled);
        }
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        Ok(())
    }
}

pub(in crate::app) fn is_same_or_descendant(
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

pub(in crate::app) fn parse_right_panel(value: &str) -> Option<WorkbenchTab> {
    match value.trim() {
        "diff" => Some(WorkbenchTab::Diff),
        "files" => Some(WorkbenchTab::Files),
        "terminal" => Some(WorkbenchTab::Terminal),
        "subagents" => Some(WorkbenchTab::Subagents),
        "browser" => Some(WorkbenchTab::Browser),
        "plugin_panel" => Some(WorkbenchTab::PluginPanel),
        _ => None,
    }
}

pub(super) fn store_mark_resized(store: Store<WorkbenchStore>, clamped: u32) -> bool {
    if !store.shell().inspector_user_resized().get_untracked() {
        store.shell().inspector_user_resized().set(true);
    }
    store.shell().inspector_width_px().get_untracked() != clamped
}

pub(super) fn find_dock_entity(cx: &AppContext, roots: &[StableNodeId]) -> Option<Entity<Dock>> {
    let mut queue = std::collections::VecDeque::from(roots.to_vec());
    while let Some(node) = queue.pop_front() {
        if Dock::is_dock(cx, node) {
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

fn dock_title<'a>(dock: &'a Dock, id: &str) -> Option<&'a Arc<str>> {
    let mut titles = dock.titles.iter();
    titles
        .find(|(titled, _)| titled.as_ref() == id)
        .map(|(_, title)| title)
}

pub(super) fn strip_dock_contents(node: &DockNode) -> DockNode {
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

pub(super) fn first_visible_tool_tab(root: &DockNode, hidden: &[String]) -> Option<WorkbenchTab> {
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

pub(super) fn find_visible_pane_content(node: &DockNode, target_id: &str) -> Option<StableNodeId> {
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

pub(in crate::app) fn set_top_horizontal_split_ratio(node: &mut DockNode, new_ratio: f32) -> bool {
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

pub(super) fn sync_inspector_summary_from_dock(
    store: Store<WorkbenchStore>,
    root: &DockNode,
    hidden: &[String],
) {
    let shell = store.shell();
    let tools = store.tools();
    let term_open = !hidden.iter().any(|id| id == "terminal");
    if tools.terminal().right_terminal_dock_open().get_untracked() != term_open {
        tools.terminal().right_terminal_dock_open().set(term_open);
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

pub(super) fn open_dock_pane_in_store(store: Store<WorkbenchStore>, tab: WorkbenchTab) {
    let Some(dock_id) = dock_id_for_tab(tab) else {
        return;
    };
    store.outputs().beside_conversation().set(false);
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
    if tab == WorkbenchTab::Terminal
        && !store
            .tools()
            .terminal()
            .right_terminal_dock_open()
            .get_untracked()
    {
        store
            .tools()
            .terminal()
            .right_terminal_dock_open()
            .set(true);
    }
}

pub(super) fn hide_dock_pane_in_store(store: Store<WorkbenchStore>, tab: WorkbenchTab) {
    let Some(dock_id) = dock_id_for_tab(tab) else {
        return;
    };
    let shell = store.shell();
    let mut hidden = shell.dock_hidden().get_untracked();
    if !hidden.iter().any(|id| id == dock_id) {
        hidden.push(dock_id.to_owned());
        shell.dock_hidden().set(hidden.clone());
    }
    if tab == WorkbenchTab::Terminal
        && store
            .tools()
            .terminal()
            .right_terminal_dock_open()
            .get_untracked()
    {
        store
            .tools()
            .terminal()
            .right_terminal_dock_open()
            .set(false);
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

pub(in crate::app) fn hide_all_dock_panes_in_store(store: Store<WorkbenchStore>) {
    store.outputs().beside_conversation().set(false);
    let shell = store.shell();
    let hidden = default_dock_hidden();
    if shell.dock_hidden().get_untracked() != hidden {
        shell.dock_hidden().set(hidden);
    }
    if store
        .tools()
        .terminal()
        .right_terminal_dock_open()
        .get_untracked()
    {
        store
            .tools()
            .terminal()
            .right_terminal_dock_open()
            .set(false);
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
