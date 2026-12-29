use super::*;
use crate::store::active_workspace_id;

impl LiliaDesktopApp {
    pub fn pty_spawn_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<String, DesktopError> {
        self.pty_spawn_tab_with_shell(window_id, cx, None)
    }

    pub fn pty_spawn_tab_with_shell(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        shell: Option<&str>,
    ) -> Result<String, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(String::new());
        };
        let store = session.store;
        self.ensure_available_shells_loaded(store);
        let cwd = self
            .active_workspace_root(store)?
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| self.harness_read().paths().home().to_path_buf());
        let cols = store.tools().terminal().pty_cols().get_untracked().max(40);
        let rows = store.tools().terminal().pty_rows().get_untracked().max(12);
        let terminal_service = self.harness_read().terminal_service();
        let cleaned_shell = shell.map(str::trim).filter(|s| !s.is_empty());
        let info = terminal_service
            .spawn_session(&cwd, cleaned_shell, cols, rows)
            .map_err(|err| DesktopError::TerminalStart(terminal_start_failure(&err)))?;
        let sid = info.session_id.clone();

        store
            .tools()
            .terminal()
            .pty_tabs()
            .set(pty_tab_rows_from_sessions(
                &terminal_service.list_sessions(),
            ));
        store.tools().terminal().active_pty_id().set(sid.clone());
        if let Ok(snap) = terminal_service.screen_snapshot(&sid) {
            store.tools().terminal().pty_screen().set(snap);
        }
        self.sync_active_pty_scrollback_and_links(store, &sid);
        self.show_toast(store, "info", "已启动交互终端");
        cx.flush_reactive()?;
        Ok(sid)
    }

    pub fn pty_auto_spawn_if_needed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.ensure_available_shells_loaded(store);
        let project_key = {
            let pid = active_workspace_id(store);
            if pid.trim().is_empty() {
                String::from("__default__")
            } else {
                pid
            }
        };
        if store
            .tools()
            .terminal()
            .pty_auto_spawned_for_project()
            .get_untracked()
            == project_key
        {
            cx.flush_reactive()?;
            return Ok(());
        }
        store
            .tools()
            .terminal()
            .pty_auto_spawned_for_project()
            .set(project_key);
        let tabs = store.tools().terminal().pty_tabs().get_untracked();
        let Some(root) = self
            .active_workspace_root(store)?
            .filter(|dir| dir.is_dir())
        else {
            if tabs.is_empty() {
                self.pty_spawn_tab_with_shell(window_id, cx, None)?;
            }
            cx.flush_reactive()?;
            return Ok(());
        };
        let root = root.canonicalize().unwrap_or(root);
        let here = |tab: &PtyTabRow| {
            tab.alive
                && std::path::Path::new(&tab.cwd)
                    .canonicalize()
                    .is_ok_and(|cwd| cwd == root)
        };
        let active = store.tools().terminal().active_pty_id().get_untracked();
        let at_root: Vec<&PtyTabRow> = tabs.iter().filter(|tab| here(tab)).collect();
        if at_root.iter().any(|tab| tab.session_id == active) {
            cx.flush_reactive()?;
        } else if let Some(tab) = at_root.first() {
            self.pty_select_tab(window_id, cx, &tab.session_id)?;
        } else {
            self.pty_spawn_tab_with_shell(window_id, cx, None)?;
        }
        Ok(())
    }

    /// Keeps an open terminal in the directory the window shows.
    pub(in crate::app) fn terminal_follows_workspace(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let open = self.windows.get(&window_id).is_some_and(|session| {
            let store = session.store;
            store
                .tools()
                .terminal()
                .right_terminal_dock_open()
                .get_untracked()
                || store.shell().active_tab().get_untracked() == WorkbenchTab::Terminal
        });
        if open {
            self.pty_auto_spawn_if_needed(window_id, cx)?;
        }
        Ok(())
    }

    pub(super) fn ensure_available_shells_loaded(&self, store: Store<WorkbenchStore>) {
        if !store.tools().terminal().available_shells().is_empty() {
            return;
        }
        let shells: Vec<(String, String)> = lilia_harness::list_available_shells()
            .into_iter()
            .filter(|preset| preset.available)
            .map(|preset| (preset.program, preset.label))
            .collect();
        if !shells.is_empty() {
            store.tools().terminal().available_shells().set(shells);
        }
    }

    pub fn pty_paste_clipboard(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_id = store.tools().terminal().active_pty_id().get_untracked();
        if active_id.is_empty() {
            return Ok(());
        }
        let text = match nana_ui_platform::read_shared_clipboard(&crate::clipboard::host()) {
            Ok(Some(t)) => t,
            Ok(None) => return Ok(()),
            Err(err) => {
                self.show_toast(store, "error", format!("读取剪贴板失败：{err:?}"));
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                return Ok(());
            }
        };
        if text.is_empty() {
            return Ok(());
        }
        let bracketed = store
            .tools()
            .terminal()
            .pty_screen()
            .get_untracked()
            .bracketed_paste;
        let payload = if bracketed {
            let safe = text.replace("\x1b[200~", "").replace("\x1b[201~", "");
            format!("\x1b[200~{safe}\x1b[201~")
        } else {
            text
        };
        self.pty_send_input(window_id, cx, &active_id, payload.as_bytes())
    }

    pub fn pty_select_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        session_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let terminal_service = self.harness_read().terminal_service();
        store
            .tools()
            .terminal()
            .active_pty_id()
            .set(session_id.to_owned());
        if let Ok(snap) = terminal_service.screen_snapshot(session_id) {
            store.tools().terminal().pty_screen().set(snap);
        }
        store
            .tools()
            .terminal()
            .pty_tabs()
            .set(pty_tab_rows_from_sessions(
                &terminal_service.list_sessions(),
            ));
        self.sync_active_pty_scrollback_and_links(store, session_id);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn pty_close_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        session_id: &str,
    ) -> Result<(), DesktopError> {
        let terminal_service = self.harness_read().terminal_service();
        let _ = terminal_service.close_session(session_id);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let tabs = pty_tab_rows_from_sessions(&terminal_service.list_sessions());
        let next_active = if store.tools().terminal().active_pty_id().get_untracked() == session_id
        {
            tabs.first()
                .map(|t| t.session_id.clone())
                .unwrap_or_default()
        } else {
            store.tools().terminal().active_pty_id().get_untracked()
        };
        store.tools().terminal().pty_tabs().set(tabs);
        store
            .tools()
            .terminal()
            .active_pty_id()
            .set(next_active.clone());
        let next_screen = if next_active.is_empty() {
            lilia_contracts::TerminalGridSnapshot::blank(
                store.tools().terminal().pty_cols().get_untracked(),
                store.tools().terminal().pty_rows().get_untracked(),
            )
        } else {
            terminal_service
                .screen_snapshot(&next_active)
                .unwrap_or_else(|_| {
                    lilia_contracts::TerminalGridSnapshot::blank(
                        store.tools().terminal().pty_cols().get_untracked(),
                        store.tools().terminal().pty_rows().get_untracked(),
                    )
                })
        };
        store.tools().terminal().pty_screen().set(next_screen);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn pty_send_input(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        session_id: &str,
        bytes: &[u8],
    ) -> Result<(), DesktopError> {
        let terminal_service = self.harness_read().terminal_service();
        let _ = terminal_service.set_scrollback(session_id, 0);
        match terminal_service.write_input(session_id, bytes) {
            Ok(()) => {}
            Err(TerminalError::TooMuchInput) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let note = "终端中等待处理的内容太多，这次没有发送";
                    self.show_toast(session.store, "error", note);
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                return Ok(());
            }
            Err(err) => return Err(DesktopError::Harness(HarnessError::Agent(err.to_string()))),
        }
        self.pty_refresh_output(window_id, cx, session_id)?;
        Ok(())
    }

    pub fn pty_resize(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        session_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(), DesktopError> {
        let (cols, rows) = lilia_harness::clamp_terminal_dimensions(cols, rows);
        let terminal_service = self.harness_read().terminal_service();
        let _ = terminal_service.resize(session_id, cols, rows);
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            if store.tools().terminal().active_pty_id().get_untracked() == session_id {
                store.tools().terminal().pty_cols().set(cols);
                store.tools().terminal().pty_rows().set(rows);
                if let Ok(snap) = terminal_service.screen_snapshot(session_id) {
                    store.tools().terminal().pty_screen().set(snap);
                }
                cx.flush_reactive()?;
            }
        }
        Ok(())
    }

    pub fn pty_refresh_output(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        session_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let terminal_service = self.harness_read().terminal_service();
        store
            .tools()
            .terminal()
            .pty_tabs()
            .set(pty_tab_rows_from_sessions(
                &terminal_service.list_sessions(),
            ));
        if store.tools().terminal().active_pty_id().get_untracked() == session_id {
            // Changes can be taken only once.
            let windows = self.windows.values().filter(|session| {
                let shown = session.store.tools().terminal().active_pty_id();
                shown.get_untracked() == session_id
            });
            if windows.count() == 1
                && let Ok(delta) = terminal_service.take_screen_delta(session_id)
            {
                let mut current = store.tools().terminal().pty_screen().get_untracked();
                if apply_grid_delta_to_snapshot(&mut current, delta) {
                    store.tools().terminal().pty_screen().set(current);
                } else if let Ok(snap) = terminal_service.screen_snapshot(session_id) {
                    store.tools().terminal().pty_screen().set(snap);
                }
            } else if let Ok(snap) = terminal_service.screen_snapshot(session_id) {
                store.tools().terminal().pty_screen().set(snap);
            }
            self.sync_active_pty_scrollback_and_links(store, session_id);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn pty_handle_wakeup(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        event: lilia_harness::TerminalWakeupEvent,
    ) -> Result<(), DesktopError> {
        self.pty_refresh_output(window_id, cx, &event.session_id)
    }

    pub fn cancel_active_agent_terminal(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let cancelled = {
            let guard = self.harness_read();
            let target_session_id = (!active_conversation.is_empty())
                .then(|| ConversationId::new(&active_conversation).ok())
                .flatten()
                .and_then(|tid| {
                    guard
                        .conversation_trajectory(&tid)
                        .ok()
                        .map(|v| v.session_id)
                });
            if let Some(session_id) = target_session_id.filter(|s| !s.trim().is_empty()) {
                guard
                    .terminal_execution_tracker()
                    .cancel_session(&session_id)
            } else {
                0
            }
        };
        store.tools().terminal().agent_terminal_running().set(false);
        let msg = if cancelled > 0 {
            format!("已中止当前任务中的 {cancelled} 个运行终端命令")
        } else {
            String::from("当前任务无正在运行的代理终端命令")
        };
        self.show_toast(store, "info", msg);
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn handle_live_terminal_chunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        call_id: &str,
        is_stderr: bool,
        text: &str,
        elapsed_ms: u64,
    ) -> Result<(), DesktopError> {
        const MAX_LIVE_TERMINAL_BYTES: usize = 64 * 1024;
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !call_id.is_empty() && session.live_terminal_call_id != call_id {
            session.live_terminal_call_id = call_id.to_owned();
            store
                .tools()
                .terminal()
                .live_terminal_stdout()
                .set(String::new());
            store
                .tools()
                .terminal()
                .live_terminal_stderr()
                .set(String::new());
        }
        store.tools().terminal().agent_terminal_running().set(true);
        store
            .tools()
            .terminal()
            .live_terminal_elapsed_ms()
            .set(elapsed_ms);
        let append_capped = |mut buf: String, chunk: &str| -> String {
            buf.push_str(chunk);
            if buf.len() > MAX_LIVE_TERMINAL_BYTES {
                let mut start = buf.len() - MAX_LIVE_TERMINAL_BYTES;
                while start < buf.len() && !buf.is_char_boundary(start) {
                    start += 1;
                }
                buf.drain(..start);
            }
            buf
        };
        if is_stderr {
            let next = append_capped(
                store
                    .tools()
                    .terminal()
                    .live_terminal_stderr()
                    .get_untracked(),
                text,
            );
            store.tools().terminal().live_terminal_stderr().set(next);
        } else {
            let next = append_capped(
                store
                    .tools()
                    .terminal()
                    .live_terminal_stdout()
                    .get_untracked(),
                text,
            );
            store.tools().terminal().live_terminal_stdout().set(next);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    // === M9 Browser Controls & HostRequest Approval ===

    pub(super) fn toggle_right_terminal_dock(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.toggle_right_panel(window_id, cx, WorkbenchTab::Terminal)?;
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            if is_dock_pane_open_untracked(store, WorkbenchTab::Terminal)
                && store.tools().terminal().pty_tabs().is_empty()
            {
                let _ = self.pty_auto_spawn_if_needed(window_id, cx);
            }
        }
        Ok(())
    }

    pub(super) fn sync_active_pty_scrollback_and_links(
        &self,
        store: Store<WorkbenchStore>,
        session_id: &str,
    ) {
        let terminal_service = self.harness_read().terminal_service();
        let len = terminal_service.scrollback_len(session_id).unwrap_or(0);
        let offset = terminal_service.scrollback_offset(session_id).unwrap_or(0);
        if store
            .tools()
            .terminal()
            .pty_scrollback_len()
            .get_untracked()
            != len
        {
            store.tools().terminal().pty_scrollback_len().set(len);
        }
        if store
            .tools()
            .terminal()
            .pty_scrollback_offset()
            .get_untracked()
            != offset
        {
            store.tools().terminal().pty_scrollback_offset().set(offset);
        }
        let buf = terminal_service.read_buffer(session_id).unwrap_or_default();
        let tail_start = buf.len().saturating_sub(4096);
        let mut idx = tail_start;
        while idx < buf.len() && !buf.is_char_boundary(idx) {
            idx += 1;
        }
        let links = extract_terminal_links(&buf[idx..]);
        if store
            .tools()
            .terminal()
            .pty_detected_links()
            .get_untracked()
            != links
        {
            store.tools().terminal().pty_detected_links().set(links);
        }
        if store.tools().terminal().pty_search_open().get_untracked() {
            let query = store.tools().terminal().pty_search_query().get_untracked();
            let matches = compute_pty_search_matches(&buf, &query);
            if store
                .tools()
                .terminal()
                .pty_search_matches()
                .get_untracked()
                != matches
            {
                store.tools().terminal().pty_search_matches().set(matches);
            }
        }
    }

    pub(in crate::app) fn pty_scrollback_step(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        delta: isize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_id = store.tools().terminal().active_pty_id().get_untracked();
        if active_id.is_empty() {
            return Ok(());
        }
        let terminal_service = self.harness_read().terminal_service();
        let max_len = terminal_service.scrollback_len(&active_id).unwrap_or(0);
        let current = terminal_service.scrollback_offset(&active_id).unwrap_or(0);
        let target = (current as isize + delta).clamp(0, max_len as isize) as usize;
        if let Ok(actual) = terminal_service.set_scrollback(&active_id, target) {
            store
                .tools()
                .terminal()
                .pty_scrollback_offset()
                .set(actual as usize);
            store.tools().terminal().pty_scrollback_len().set(max_len);
            if let Ok(snap) = terminal_service.screen_snapshot(&active_id) {
                store.tools().terminal().pty_screen().set(snap);
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(super) fn pty_scrollback_jump_to_line(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        line_idx: usize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_id = store.tools().terminal().active_pty_id().get_untracked();
        if active_id.is_empty() {
            return Ok(());
        }
        let terminal_service = self.harness_read().terminal_service();
        let max_len = terminal_service.scrollback_len(&active_id).unwrap_or(0);
        let buf = terminal_service.read_buffer(&active_id).unwrap_or_default();
        let total_lines = buf.lines().count();
        let rows = store.tools().terminal().pty_rows().get_untracked() as usize;
        let target = total_lines
            .saturating_sub(line_idx.saturating_add(rows / 2))
            .min(max_len);
        if let Ok(actual) = terminal_service.set_scrollback(&active_id, target) {
            store
                .tools()
                .terminal()
                .pty_scrollback_offset()
                .set(actual as usize);
            store.tools().terminal().pty_scrollback_len().set(max_len);
            if let Ok(snap) = terminal_service.screen_snapshot(&active_id) {
                store.tools().terminal().pty_screen().set(snap);
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(super) fn pty_scrollback_bottom(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_id = store.tools().terminal().active_pty_id().get_untracked();
        if active_id.is_empty() {
            return Ok(());
        }
        let terminal_service = self.harness_read().terminal_service();
        let _ = terminal_service.set_scrollback(&active_id, 0);
        store.tools().terminal().pty_scrollback_offset().set(0);
        if let Ok(snap) = terminal_service.screen_snapshot(&active_id) {
            store.tools().terminal().pty_screen().set(snap);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn pty_clear_screen(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let active_id = self
            .windows
            .get(&window_id)
            .map(|s| s.store.tools().terminal().active_pty_id().get_untracked())
            .unwrap_or_default();
        if active_id.is_empty() {
            return Ok(());
        }
        self.pty_send_input(window_id, cx, &active_id, b"\x0c")
    }

    pub(super) fn pty_toggle_search(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let next = !store.tools().terminal().pty_search_open().get_untracked();
        store.tools().terminal().pty_search_open().set(next);
        if next {
            let query = store.tools().terminal().pty_search_query().get_untracked();
            if !query.is_empty() {
                return self.pty_search_query_changed(window_id, cx, &query);
            }
        } else {
            store
                .tools()
                .terminal()
                .pty_search_matches()
                .set(Vec::new());
            store.tools().terminal().pty_search_current().set(0);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn pty_search_query_changed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        query: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store
            .tools()
            .terminal()
            .pty_search_query()
            .set(query.to_owned());
        let active_id = store.tools().terminal().active_pty_id().get_untracked();
        if active_id.is_empty() || query.trim().is_empty() {
            store
                .tools()
                .terminal()
                .pty_search_matches()
                .set(Vec::new());
            store.tools().terminal().pty_search_current().set(0);
            cx.flush_reactive()?;
            return Ok(());
        }
        let buf = self
            .harness_read()
            .terminal_service()
            .read_buffer(&active_id)
            .unwrap_or_default();
        let matches = compute_pty_search_matches(&buf, query);
        let match_line = matches.last().copied();
        let current_idx = matches.len().saturating_sub(1);
        store.tools().terminal().pty_search_matches().set(matches);
        store
            .tools()
            .terminal()
            .pty_search_current()
            .set(current_idx);
        if let Some(line) = match_line {
            return self.pty_scrollback_jump_to_line(window_id, cx, line);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn pty_search_step(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        delta: isize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let matches = store
            .tools()
            .terminal()
            .pty_search_matches()
            .get_untracked();
        if matches.is_empty() {
            return Ok(());
        }
        let len = matches.len() as isize;
        let cur = store
            .tools()
            .terminal()
            .pty_search_current()
            .get_untracked() as isize;
        let next = ((cur + delta).rem_euclid(len)) as usize;
        store.tools().terminal().pty_search_current().set(next);
        let target_line = matches[next];
        self.pty_scrollback_jump_to_line(window_id, cx, target_line)
    }

    pub(super) fn pty_open_detected_link(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        target: &str,
    ) -> Result<(), DesktopError> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            let Some(session) = self.windows.get(&window_id) else {
                return Ok(());
            };
            let store = session.store;
            if store.tools().browser().browser_available().get_untracked() {
                store
                    .tools()
                    .browser()
                    .browser_address_input()
                    .set(trimmed.to_owned());
                self.select_tab(window_id, cx, WorkbenchTab::Browser)?;
                return self.browser_host_navigate(window_id, cx, context);
            }
            let _ = open_url_in_system_browser(trimmed);
            return Ok(());
        }

        let (raw_path, line, col) = split_path_with_line_col(trimmed);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let rel_path = if let Some(root) = self.active_workspace_root(store)? {
            let norm_root = root.to_string_lossy().replace('\\', "/");
            let norm_raw = raw_path.replace('\\', "/");
            norm_raw
                .strip_prefix(&norm_root)
                .map(|s| s.trim_start_matches('/').to_owned())
                .unwrap_or(norm_raw)
        } else {
            raw_path.replace('\\', "/")
        };
        self.select_tab(window_id, cx, WorkbenchTab::Files)?;
        self.handle_coding_message(
            window_id,
            cx,
            context,
            CodingMsg::OpenWorkspaceFileAt {
                path: rel_path,
                line: line.max(1),
                character: col.max(1),
            },
        )
    }
}

pub(super) fn compute_pty_search_matches(buffer: &str, query: &str) -> Vec<usize> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    buffer
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| line.to_ascii_lowercase().contains(&needle).then_some(idx))
        .collect()
}

pub(super) fn split_path_with_line_col(raw: &str) -> (String, u32, u32) {
    let parts: Vec<&str> = raw.rsplitn(3, ':').collect();
    match parts.as_slice() {
        [col_s, line_s, path]
            if col_s.chars().all(|c| c.is_ascii_digit())
                && line_s.chars().all(|c| c.is_ascii_digit())
                && !path.is_empty() =>
        {
            let line = line_s.parse::<u32>().unwrap_or(1).max(1);
            let col = col_s.parse::<u32>().unwrap_or(1).max(1);
            ((*path).to_owned(), line, col)
        }
        [line_s, path] if line_s.chars().all(|c| c.is_ascii_digit()) && !path.is_empty() => {
            let line = line_s.parse::<u32>().unwrap_or(1).max(1);
            ((*path).to_owned(), line, 1)
        }
        _ => (raw.to_owned(), 1, 1),
    }
}

pub(super) fn open_url_in_system_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开外部浏览器: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开外部浏览器: {e}"))
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开外部浏览器: {e}"))
    }
}

fn terminal_start_failure(error: &TerminalError) -> String {
    match error {
        TerminalError::Spawn { program, source } => match source.kind() {
            std::io::ErrorKind::NotFound => format!("没有找到终端程序 {program}"),
            std::io::ErrorKind::PermissionDenied => format!("没有权限运行终端程序 {program}"),
            _ => format!("无法启动终端程序 {program}，请稍后再试"),
        },
        TerminalError::InvalidInput(_) => String::from("无法打开当前文件夹，终端没有启动"),
        _ => String::from("终端没有启动，请稍后再试"),
    }
}

pub(in crate::app) fn pty_tab_rows_from_sessions(
    sessions: &[lilia_harness::PtySessionInfo],
) -> Vec<PtyTabRow> {
    sessions
        .iter()
        .enumerate()
        .map(|(idx, info)| {
            let short_shell = Path::new(&info.shell)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("shell");
            PtyTabRow {
                session_id: info.session_id.clone(),
                title: format!("{short_shell} #{}", idx + 1),
                cwd: info.cwd.to_string_lossy().into_owned(),
                shell: info.shell.clone(),
                alive: info.alive,
                exit_code: info.exit_code,
            }
        })
        .collect()
}
