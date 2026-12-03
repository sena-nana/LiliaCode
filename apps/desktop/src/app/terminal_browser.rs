use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine as _;

use lilia_harness::{
    BrowserHostDecision, BrowserHostRequestKind, BrowserOperation, BrowserScope, BrowserState,
    HarnessError, ProjectId, TaskId, is_opaque_browser_resource_ref,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::store::{
    BrowserHostRequestRow, BrowserTabRow, PtyTabRow, WorkbenchStore, WorkbenchStoreStoreFields,
    browser_host_request_rows_from_requests, browser_tab_rows_from_states,
    format_browser_backend_label,
};
use crate::view::DesktopMessage;

use super::{DesktopError, LiliaDesktopApp};

const MAX_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

struct CachedSnapshot {
    path: String,
    modified_nanos: u128,
    len: u64,
    data_uri: Arc<str>,
    paint_key: u64,
}

static SNAPSHOT_CACHE: OnceLock<Mutex<Option<CachedSnapshot>>> = OnceLock::new();

pub(crate) fn load_snapshot_data_uri(path: &str) -> Option<(Arc<str>, u64)> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let fs_path = Path::new(trimmed);
    let meta = std::fs::metadata(fs_path).ok()?;
    if !meta.is_file() || meta.len() < PNG_SIGNATURE.len() as u64 || meta.len() > MAX_SNAPSHOT_BYTES
    {
        return None;
    }
    let modified_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let len = meta.len();

    let cache = SNAPSHOT_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.as_ref()
        && entry.path == trimmed
        && entry.modified_nanos == modified_nanos
        && entry.len == len
    {
        return Some((Arc::clone(&entry.data_uri), entry.paint_key));
    }

    let bytes = std::fs::read(fs_path).ok()?;
    if !bytes.starts_with(PNG_SIGNATURE) {
        return None;
    }
    let mut uri = String::from("data:image/png;base64,");
    base64::engine::general_purpose::STANDARD.encode_string(&bytes, &mut uri);
    let data_uri: Arc<str> = Arc::from(uri);
    let mut hasher = DefaultHasher::new();
    trimmed.hash(&mut hasher);
    modified_nanos.hash(&mut hasher);
    len.hash(&mut hasher);
    let paint_key = hasher.finish();

    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedSnapshot {
            path: trimmed.to_owned(),
            modified_nanos,
            len,
            data_uri: Arc::clone(&data_uri),
            paint_key,
        });
    }
    Some((data_uri, paint_key))
}

impl LiliaDesktopApp {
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
        self.sync_browser_viewport(store, Some(scope));
        store
            .status_text()
            .set(format!("已接管浏览器标签页 `{}`", scope.tab_id));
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
        self.sync_browser_viewport(store, Some(scope));
        store
            .status_text()
            .set(format!("已恢复代理控制标签页 `{}`", scope.tab_id));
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
        self.sync_browser_viewport(store, None);
        store
            .status_text()
            .set(format!("已关闭浏览器标签页 `{}`", scope.tab_id));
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
        self.sync_browser_viewport(store, None);
        store
            .status_text()
            .set(format!("已拒绝网页请求 #{request_id}"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_browser(&self, store: Store<WorkbenchStore>) {
        let available = self.harness.browser_available();
        let backend_label =
            format_browser_backend_label(available, self.harness.browser_backend_name());
        if store.browser_available().get_untracked() != available {
            store.browser_available().set(available);
        }
        if store.browser_backend_label().get_untracked() != backend_label {
            store.browser_backend_label().set(backend_label);
        }
        let mut tabs: Vec<BrowserTabRow> =
            browser_tab_rows_from_states(&self.harness.browser_states());
        for tab in &mut tabs {
            tab.screenshot_artifact = self.resolve_browser_screenshot_ref(&tab.screenshot_artifact);
        }
        if store.browser_tabs().get_untracked() != tabs {
            store.browser_tabs().set(tabs);
        }
        let requests: Vec<BrowserHostRequestRow> =
            browser_host_request_rows_from_requests(&self.harness.browser_pending_host_requests());
        let has_host_requests = !requests.is_empty();
        if store.browser_host_requests().get_untracked() != requests {
            store.browser_host_requests().set(requests);
        }
        if has_host_requests && !store.active_tab().get_untracked().is_full_page() {
            if store.active_right_panel().get_untracked() != crate::store::WorkbenchTab::Browser {
                store
                    .active_right_panel()
                    .set(crate::store::WorkbenchTab::Browser);
            }
            if store.active_tab().get_untracked() != crate::store::WorkbenchTab::Browser {
                store.active_tab().set(crate::store::WorkbenchTab::Browser);
            }
            if !store.inspector_visible().get_untracked() {
                store.inspector_visible().set(true);
            }
        }
    }

    // === M9 Dual-Track Terminal (Interactive ConPTY + Agent Cancel) ===

    pub fn pty_spawn_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<String, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(String::new());
        };
        let store = session.store;
        let cwd = self
            .active_workspace_root(store)?
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| self.harness.paths().home().to_path_buf());
        let cols = store.pty_cols().get_untracked().max(40);
        let rows = store.pty_rows().get_untracked().max(12);
        let pty = self.harness.pty_sessions();
        let info = pty
            .spawn_session(&cwd, None, cols, rows)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        let sid = info.session_id.clone();

        if let Some(ctx) = context
            && let Ok(sub) = pty.subscribe_output(&sid)
        {
            let stop = Arc::new(AtomicBool::new(false));
            self.pty_reader_stops.insert(sid.clone(), Arc::clone(&stop));
            let dispatch_ctx = ctx.clone();
            let thread_sid = sid.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match sub.recv_timeout(Duration::from_millis(200)) {
                        Ok(_chunk) => {
                            dispatch_ctx
                                .dispatch(DesktopMessage::PtyOutputUpdated(thread_sid.clone()));
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            });
        }

        store.pty_tabs().set(pty_tab_rows_from_manager(&pty));
        store.active_pty_id().set(sid.clone());
        let buf = pty.read_buffer(&sid).unwrap_or_default();
        store.pty_output_text().set(buf);
        self.show_toast(store, "info", format!("已启动交互终端（{}）", info.shell));
        cx.flush_reactive()?;
        Ok(sid)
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
        let pty = self.harness.pty_sessions();
        store.active_pty_id().set(session_id.to_owned());
        let buf = pty.read_buffer(session_id).unwrap_or_default();
        store.pty_output_text().set(buf);
        store.pty_tabs().set(pty_tab_rows_from_manager(&pty));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn pty_close_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        session_id: &str,
    ) -> Result<(), DesktopError> {
        if let Some(stop) = self.pty_reader_stops.remove(session_id) {
            stop.store(true, Ordering::Release);
        }
        let pty = self.harness.pty_sessions();
        let _ = pty.close_session(session_id);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let tabs = pty_tab_rows_from_manager(&pty);
        let next_active = if store.active_pty_id().get_untracked() == session_id {
            tabs.first()
                .map(|t| t.session_id.clone())
                .unwrap_or_default()
        } else {
            store.active_pty_id().get_untracked()
        };
        store.pty_tabs().set(tabs);
        store.active_pty_id().set(next_active.clone());
        let buf = if next_active.is_empty() {
            String::new()
        } else {
            pty.read_buffer(&next_active).unwrap_or_default()
        };
        store.pty_output_text().set(buf);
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
        let pty = self.harness.pty_sessions();
        pty.write_input(session_id, bytes)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        self.pty_refresh_output(window_id, cx, session_id)?;
        Ok(())
    }

    pub fn pty_send_command_line(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_id = store.active_pty_id().get_untracked();
        if active_id.is_empty() {
            return Ok(());
        }
        let cmd = store.draft_pty_command().get_untracked();
        store.draft_pty_command().set(String::new());
        let mut line = cmd.into_bytes();
        line.extend_from_slice(b"\r\n");
        self.pty_send_input(window_id, cx, &active_id, &line)
    }

    pub fn pty_resize(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        session_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(), DesktopError> {
        let cols = cols.clamp(20, 240);
        let rows = rows.clamp(6, 120);
        let pty = self.harness.pty_sessions();
        let _ = pty.resize(session_id, cols, rows);
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            if store.active_pty_id().get_untracked() == session_id {
                store.pty_cols().set(cols);
                store.pty_rows().set(rows);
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
        let pty = self.harness.pty_sessions();
        store.pty_tabs().set(pty_tab_rows_from_manager(&pty));
        if store.active_pty_id().get_untracked() == session_id {
            let buf = pty.read_buffer(session_id).unwrap_or_default();
            if store.pty_output_text().get_untracked() != buf {
                store.pty_output_text().set(buf);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_active_agent_terminal(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let cancelled = self.harness.terminal_execution_tracker().cancel_all();
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.agent_terminal_running().set(false);
        let msg = if cancelled > 0 {
            format!("已中止 {cancelled} 个运行中的终端命令")
        } else {
            String::from("已发送命令停止请求")
        };
        store.status_text().set(msg.clone());
        self.show_toast(store, "info", msg);
        cx.flush_reactive()?;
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
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !call_id.is_empty() && store.live_terminal_call_id().get_untracked() != call_id {
            store.live_terminal_call_id().set(call_id.to_owned());
            store.live_terminal_stdout().set(String::new());
            store.live_terminal_stderr().set(String::new());
        }
        store.agent_terminal_running().set(true);
        store.live_terminal_elapsed_ms().set(elapsed_ms);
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
            let next = append_capped(store.live_terminal_stderr().get_untracked(), text);
            store.live_terminal_stderr().set(next);
        } else {
            let next = append_capped(store.live_terminal_stdout().get_untracked(), text);
            store.live_terminal_stdout().set(next);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    // === M9 Browser Controls & HostRequest Approval ===

    fn next_browser_scope(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<BrowserScope, DesktopError> {
        let pid_raw = store.active_project_id().get_untracked();
        let tid_raw = store.active_task_id().get_untracked();
        let project_id = if !pid_raw.is_empty() {
            ProjectId::new(pid_raw).map_err(HarnessError::from)?
        } else {
            ProjectId::new("browser-workspace").map_err(HarnessError::from)?
        };
        let task_id = if !tid_raw.is_empty() {
            TaskId::new(tid_raw).map_err(HarnessError::from)?
        } else {
            TaskId::new("browser-session").map_err(HarnessError::from)?
        };
        let seq = self.next_browser_tab_seq.fetch_add(1, Ordering::Relaxed);
        Ok(BrowserScope {
            project_id,
            task_id,
            tab_id: format!("tab-{seq}"),
        })
    }

    fn resolve_browser_screenshot_ref(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if is_opaque_browser_resource_ref(trimmed)
            && let Ok(path) = self.harness.browser_resolve_screenshot_path(trimmed)
        {
            return path.to_string_lossy().into_owned();
        }
        trimmed.to_owned()
    }

    pub(super) fn sync_browser_viewport(
        &self,
        store: Store<WorkbenchStore>,
        preferred_scope: Option<&BrowserScope>,
    ) {
        self.sync_browser(store);
        let tabs = store.browser_tabs().get_untracked();
        let target_key = preferred_scope
            .map(|s| {
                format!(
                    "{}:{}:{}",
                    s.project_id.as_str(),
                    s.task_id.as_str(),
                    s.tab_id
                )
            })
            .filter(|k| tabs.iter().any(|t| t.key == *k))
            .or_else(|| {
                let current = store.active_browser_tab_key().get_untracked();
                (!current.is_empty() && tabs.iter().any(|t| t.key == current)).then_some(current)
            })
            .or_else(|| tabs.first().map(|t| t.key.clone()))
            .unwrap_or_default();
        store.active_browser_tab_key().set(target_key.clone());
        if let Some(tab) = tabs.iter().find(|t| t.key == target_key) {
            if !tab.safe_url.is_empty() {
                store.browser_address_input().set(tab.safe_url.clone());
            }
            store
                .browser_viewport_screenshot()
                .set(tab.screenshot_artifact.clone());
            if let Some((data_uri, paint_key)) = load_snapshot_data_uri(&tab.screenshot_artifact) {
                store.browser_viewport_data_uri().set(data_uri.to_string());
                store.browser_viewport_paint_key().set(paint_key);
            } else {
                store.browser_viewport_data_uri().set(String::new());
                store.browser_viewport_paint_key().set(0);
            }
            if let (Ok(pid), Ok(tid)) = (ProjectId::new(&tab.project_id), TaskId::new(&tab.task_id))
            {
                let scope = BrowserScope {
                    project_id: pid,
                    task_id: tid,
                    tab_id: tab.tab_id.clone(),
                };
                let excerpt = self
                    .harness
                    .browser_page_text_excerpt(&scope)
                    .unwrap_or_default();
                store.browser_page_excerpt().set(excerpt);
            }
        } else {
            store.browser_page_excerpt().set(String::new());
            store.browser_viewport_screenshot().set(String::new());
            store.browser_viewport_data_uri().set(String::new());
            store.browser_viewport_paint_key().set(0);
        }
    }

    pub fn browser_new_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let scope = self.next_browser_scope(store)?;
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope,
            BrowserOperation::Navigate {
                url: String::from("about:blank"),
            },
            None,
        )
    }

    pub fn browser_select_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        key: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.active_browser_tab_key().set(key.to_owned());
        self.sync_browser_viewport(store, None);
        cx.flush_reactive()?;
        Ok(())
    }

    fn active_or_next_browser_scope(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<BrowserScope, DesktopError> {
        let tabs = store.browser_tabs().get_untracked();
        let active_key = store.active_browser_tab_key().get_untracked();
        if let Some(tab) = tabs
            .iter()
            .find(|t| t.key == active_key)
            .or_else(|| tabs.first())
            && let (Ok(project_id), Ok(task_id)) =
                (ProjectId::new(&tab.project_id), TaskId::new(&tab.task_id))
        {
            return Ok(BrowserScope {
                project_id,
                task_id,
                tab_id: tab.tab_id.clone(),
            });
        }
        self.next_browser_scope(store)
    }

    fn apply_browser_host_outcome(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        scope: &BrowserScope,
        result: Result<BrowserState, String>,
        toast_on_success: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        match result {
            Ok(_) => {
                self.sync_browser_viewport(store, Some(scope));
                if let Some(msg) = toast_on_success {
                    self.show_toast(store, "success", msg);
                }
            }
            Err(err) => {
                self.sync_browser_viewport(store, Some(scope));
                self.show_toast(store, "error", err);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn dispatch_browser_host_op(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        scope: BrowserScope,
        operation: BrowserOperation,
        toast_on_success: Option<String>,
    ) -> Result<(), DesktopError> {
        let auto_screenshot = !matches!(operation, BrowserOperation::Screenshot);
        if let Some(ctx) = context {
            let sessions = self.harness.browser_sessions();
            let dispatch_ctx = ctx.clone();
            std::thread::spawn(move || {
                let mut res = sessions.host_execute(&scope, operation);
                if auto_screenshot && let Ok(state) = res {
                    res = Ok(sessions.host_screenshot(&scope).unwrap_or(state));
                }
                dispatch_ctx.dispatch(DesktopMessage::BrowserHostResult {
                    scope,
                    result: res.map_err(|err| err.to_string()),
                    toast_on_success,
                });
            });
            return Ok(());
        }
        let mut res = self.harness.browser_host_execute(&scope, operation);
        if auto_screenshot && let Ok(state) = res {
            res = Ok(self
                .harness
                .browser_host_screenshot(&scope)
                .unwrap_or(state));
        }
        let state = res?;
        self.apply_browser_host_outcome(window_id, cx, &scope, Ok(state), toast_on_success)
    }

    pub fn handle_browser_host_result(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        scope: &BrowserScope,
        result: Result<BrowserState, String>,
        toast_on_success: Option<String>,
    ) -> Result<(), DesktopError> {
        self.apply_browser_host_outcome(window_id, cx, scope, result, toast_on_success)
    }

    pub fn browser_host_navigate(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let raw_url = store.browser_address_input().get_untracked();
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let normalized_url = if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed == "about:blank"
        {
            trimmed.to_owned()
        } else {
            format!("https://{trimmed}")
        };
        let scope = self.active_or_next_browser_scope(store)?;
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope,
            BrowserOperation::Navigate {
                url: normalized_url.clone(),
            },
            Some(format!("已打开页面：{normalized_url}")),
        )
    }

    pub fn browser_host_back(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope.clone(),
            BrowserOperation::Back,
            None,
        )
    }

    pub fn browser_host_forward(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope.clone(),
            BrowserOperation::Forward,
            None,
        )
    }

    pub fn browser_host_reload(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope.clone(),
            BrowserOperation::Reload,
            None,
        )
    }

    pub fn browser_host_screenshot(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope.clone(),
            BrowserOperation::Screenshot,
            Some(String::from("已保存当前页面截图")),
        )
    }

    pub fn browser_host_click(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let target = store.browser_click_target().get_untracked();
        let trimmed = target.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let scope = self.active_or_next_browser_scope(store)?;
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope,
            BrowserOperation::Click { target: trimmed },
            Some(String::from("已触发页面点击")),
        )
    }

    pub fn browser_host_type(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let target = store.browser_type_target().get_untracked();
        let text = store.browser_type_text().get_untracked();
        if target.trim().is_empty() {
            return Ok(());
        }
        let scope = self.active_or_next_browser_scope(store)?;
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope,
            BrowserOperation::Type {
                target: target.trim().to_owned(),
                text,
            },
            Some(String::from("已输入网页内容")),
        )
    }

    pub fn browser_host_scroll(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        x: i32,
        y: i32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let scope = self.active_or_next_browser_scope(store)?;
        self.dispatch_browser_host_op(
            window_id,
            cx,
            context,
            scope,
            BrowserOperation::Scroll { x, y },
            None,
        )
    }

    pub fn browser_approve_host_request(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        request_id: u64,
    ) -> Result<(), DesktopError> {
        self.browser_approve_host_request_with_paths(window_id, cx, context, request_id, None)
    }

    pub fn browser_approve_host_request_with_paths(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        request_id: u64,
        upload_paths_override: Option<Vec<String>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Some(req) = self
            .harness
            .browser_pending_host_requests()
            .into_iter()
            .find(|r| r.id == request_id)
        else {
            return Ok(());
        };
        let decision = match req.kind {
            BrowserHostRequestKind::Download { suggested_filename } => {
                let downloads_dir = self
                    .harness
                    .paths()
                    .product_artifacts_root()
                    .join("downloads");
                let _ = std::fs::create_dir_all(&downloads_dir);
                let safe_name = Path::new(&suggested_filename)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or("download.bin");
                let dest = downloads_dir.join(safe_name);
                BrowserHostDecision::Download {
                    path: dest.to_string_lossy().into_owned(),
                }
            }
            BrowserHostRequestKind::Upload { multiple } => {
                if let Some(paths) = upload_paths_override {
                    if paths.is_empty() {
                        self.show_toast(store, "info", "未选择上传文件，请求保持待处理");
                        cx.flush_reactive()?;
                        return Ok(());
                    }
                    BrowserHostDecision::Upload { paths }
                } else if let Some(ctx) = context {
                    let dispatch_ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let picked =
                            lilia_platform::dialog::pick(lilia_platform::FileDialogRequest {
                                title: Some(String::from("选择要上传的文件")),
                                multiple,
                                ..Default::default()
                            });
                        let paths: Vec<String> = picked
                            .into_iter()
                            .map(|p| p.to_string_lossy().into_owned())
                            .collect();
                        if !paths.is_empty() {
                            dispatch_ctx.dispatch(DesktopMessage::BrowserUploadFilesPicked {
                                request_id,
                                paths,
                            });
                        }
                    });
                    return Ok(());
                } else {
                    self.show_toast(store, "info", "未选择上传文件，请求保持待处理");
                    cx.flush_reactive()?;
                    return Ok(());
                }
            }
            BrowserHostRequestKind::NewWindow { .. } => {
                let seq = self.next_browser_tab_seq.fetch_add(1, Ordering::Relaxed);
                let target_scope = BrowserScope {
                    project_id: req.scope.project_id.clone(),
                    task_id: req.scope.task_id.clone(),
                    tab_id: format!("popup-{seq}"),
                };
                BrowserHostDecision::NewWindow { target_scope }
            }
        };
        if let Some(ctx) = context {
            let sessions = self.harness.browser_sessions();
            let dispatch_ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = sessions
                    .decide_host_request(request_id, decision)
                    .map(|_| ())
                    .map_err(|err| err.to_string());
                dispatch_ctx
                    .dispatch(DesktopMessage::BrowserHostDecisionApplied { request_id, result });
            });
            return Ok(());
        }
        self.harness
            .browser_decide_host_request(request_id, decision)?;
        self.sync_browser_viewport(store, None);
        let msg = format!("已批准网页请求 #{request_id}");
        store.status_text().set(msg.clone());
        self.show_toast(store, "success", msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn handle_browser_host_decision_applied(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        request_id: u64,
        result: Result<(), String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.sync_browser_viewport(store, None);
        match result {
            Ok(()) => {
                let msg = format!("已批准网页请求 #{request_id}");
                store.status_text().set(msg.clone());
                self.show_toast(store, "success", msg);
            }
            Err(err) => {
                self.show_toast(store, "error", err);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }
}

pub(super) fn pty_tab_rows_from_manager(
    manager: &lilia_harness::PtySessionManager,
) -> Vec<PtyTabRow> {
    manager
        .list_sessions()
        .into_iter()
        .enumerate()
        .map(|(idx, info)| {
            let short_shell = Path::new(&info.shell)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("shell");
            PtyTabRow {
                session_id: info.session_id,
                title: format!("{short_shell} #{}", idx + 1),
                cwd: info.cwd.to_string_lossy().into_owned(),
                shell: info.shell,
                alive: info.alive,
            }
        })
        .collect()
}
