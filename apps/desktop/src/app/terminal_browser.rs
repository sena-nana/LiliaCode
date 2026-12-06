use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::UNIX_EPOCH;

use lilia_harness::{
    BrowserHostDecision, BrowserHostRequestKind, BrowserMouseButton, BrowserOperation,
    BrowserPointerEventKind, BrowserScope, BrowserState, BrowserSurfaceKeyInput,
    BrowserSurfacePointerInput, BrowserSurfaceWheelInput, HarnessError, ProjectId, TaskId,
    is_opaque_browser_resource_ref,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::view::{Store, StoreList, StorePath};
use nana_ui::runtime::{AppContext, Entity, OverlayHost};
use nana_ui::{HostTextureRegistry, HostTextureRgba8Format};
use nana_ui_platform::WindowId;

use crate::messages::{DesktopMessage, TerminalBrowserMsg};
use crate::store::{
    BrowserHostRequestRow, BrowserTabRow, PtyTabRow, ShellStoreStoreFields, ToolsStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, apply_grid_delta_to_snapshot,
    browser_host_request_rows_from_requests, browser_tab_rows_from_states,
};

use super::file_dialog::FileDialogPurpose;
use super::{DesktopError, LiliaDesktopApp};

const MAX_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const MAX_BROWSER_TEXTURE_CACHE: usize = 8;
const MAX_PENDING_BROWSER_SURFACE_INPUTS: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PendingBrowserSurfaceInput {
    Pointer(BrowserSurfacePointerInput),
    Wheel(BrowserSurfaceWheelInput),
    Key(BrowserSurfaceKeyInput),
    Text(String),
}

pub(crate) fn push_coalesced_browser_surface_input(
    queue: &mut VecDeque<(BrowserScope, PendingBrowserSurfaceInput)>,
    scope: BrowserScope,
    input: PendingBrowserSurfaceInput,
) {
    if let Some((last_scope, last_input)) = queue.back_mut()
        && *last_scope == scope
    {
        match (last_input, &input) {
            (PendingBrowserSurfaceInput::Wheel(prev), PendingBrowserSurfaceInput::Wheel(next)) => {
                prev.u = next.u;
                prev.v = next.v;
                prev.delta_x += next.delta_x;
                prev.delta_y += next.delta_y;
                return;
            }
            (
                PendingBrowserSurfaceInput::Pointer(prev),
                PendingBrowserSurfaceInput::Pointer(next),
            ) if prev.kind == BrowserPointerEventKind::Move
                && next.kind == BrowserPointerEventKind::Move =>
            {
                prev.u = next.u;
                prev.v = next.v;
                return;
            }
            (PendingBrowserSurfaceInput::Text(prev), PendingBrowserSurfaceInput::Text(next)) => {
                prev.push_str(next);
                return;
            }
            _ => {}
        }
    }
    if queue.len() >= MAX_PENDING_BROWSER_SURFACE_INPUTS {
        queue.pop_front();
    }
    queue.push_back((scope, input));
}

#[derive(Clone, Debug)]
pub(super) struct CachedBrowserTexture {
    pub tab_key: String,
    pub artifact_path: String,
    pub page_version: u64,
    pub slot: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub uploaded_windows: HashSet<WindowId>,
}

pub(crate) fn browser_texture_slot_for_tab(tab_key: &str) -> String {
    let mut sanitized = String::with_capacity(tab_key.len());
    for ch in tab_key.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    if sanitized.is_empty() {
        sanitized.push_str("default");
    }
    format!("lilia.browser.tab.{sanitized}")
}

pub(crate) fn decode_browser_png_bytes(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.len() < PNG_SIGNATURE.len() || !bytes.starts_with(PNG_SIGNATURE) {
        return Err(String::from("invalid PNG signature"));
    }
    if bytes.len() as u64 > MAX_SNAPSHOT_BYTES {
        return Err(String::from("PNG exceeds max snapshot size"));
    }
    let decoded = nana_ui::window_icon_from_png(bytes)?;
    Ok((decoded.width, decoded.height, decoded.rgba))
}

pub(crate) fn read_and_decode_browser_png(path: &Path) -> Option<(u128, u64, u32, u32, Vec<u8>)> {
    let meta = std::fs::metadata(path).ok()?;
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
    let bytes = std::fs::read(path).ok()?;
    let (width, height, rgba) = decode_browser_png_bytes(&bytes).ok()?;
    Some((modified_nanos, len, width, height, rgba))
}

impl LiliaDesktopApp {
    pub(super) fn handle_terminal_browser_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: TerminalBrowserMsg,
    ) -> Result<(), DesktopError> {
        match message {
            TerminalBrowserMsg::SetTerminalSubtab(tab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().terminal_subtab().set(tab.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            TerminalBrowserMsg::PtySpawnTab => {
                self.pty_spawn_tab(window_id, cx, context).map(|_| ())
            }
            TerminalBrowserMsg::PtySpawnTabWithShell(shell) => self
                .pty_spawn_tab_with_shell(window_id, cx, context, shell.as_deref())
                .map(|_| ()),
            TerminalBrowserMsg::PtyAvailableShellsLoaded(shells) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().available_shells().set(shells);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            TerminalBrowserMsg::PtyAutoSpawnIfNeeded => {
                self.pty_auto_spawn_if_needed(window_id, cx, context)
            }
            TerminalBrowserMsg::PtyPasteClipboard => self.pty_paste_clipboard(window_id, cx),
            TerminalBrowserMsg::PtySelectTab(sid) => self.pty_select_tab(window_id, cx, &sid),
            TerminalBrowserMsg::PtyCloseTab(sid) => self.pty_close_tab(window_id, cx, &sid),
            TerminalBrowserMsg::PtySendInput { session_id, bytes } => {
                self.pty_send_input(window_id, cx, &session_id, &bytes)
            }
            TerminalBrowserMsg::PtySendInterrupt => {
                let active_id = self
                    .windows
                    .get(&window_id)
                    .map(|s| s.store.tools().active_pty_id().get_untracked())
                    .unwrap_or_default();
                if !active_id.is_empty() {
                    self.pty_send_input(window_id, cx, &active_id, b"\x03")
                } else {
                    Ok(())
                }
            }
            TerminalBrowserMsg::PtyResize {
                session_id,
                cols,
                rows,
            } => self.pty_resize(window_id, cx, &session_id, cols, rows),
            TerminalBrowserMsg::PtyWakeup(event) => self.pty_handle_wakeup(window_id, cx, event),
            TerminalBrowserMsg::LiveTerminalChunkReceived {
                call_id,
                is_stderr,
                text,
                elapsed_ms,
            } => self
                .handle_live_terminal_chunk(window_id, cx, &call_id, is_stderr, &text, elapsed_ms),
            TerminalBrowserMsg::CancelActiveAgentTerminal => {
                self.cancel_active_agent_terminal(window_id, cx)
            }
            TerminalBrowserMsg::BrowserTakeOver(scope) => {
                self.browser_take_over(window_id, cx, &scope)
            }
            TerminalBrowserMsg::BrowserResumeAgent(scope) => {
                self.browser_resume_agent(window_id, cx, &scope)
            }
            TerminalBrowserMsg::BrowserCloseTab(scope) => {
                self.browser_close_tab(window_id, cx, &scope)
            }
            TerminalBrowserMsg::BrowserRejectHostRequest(request_id) => {
                self.browser_reject_host_request(window_id, cx, request_id)
            }
            TerminalBrowserMsg::BrowserNewTab => self.browser_new_tab(window_id, cx, context),
            TerminalBrowserMsg::BrowserSelectTab(key) => {
                self.browser_select_tab(window_id, cx, &key)
            }
            TerminalBrowserMsg::BrowserHostNavigate => {
                self.browser_host_navigate(window_id, cx, context)
            }
            TerminalBrowserMsg::BrowserHostBack(scope) => {
                self.browser_host_back(window_id, cx, context, &scope)
            }
            TerminalBrowserMsg::BrowserHostForward(scope) => {
                self.browser_host_forward(window_id, cx, context, &scope)
            }
            TerminalBrowserMsg::BrowserHostReload(scope) => {
                self.browser_host_reload(window_id, cx, context, &scope)
            }
            TerminalBrowserMsg::BrowserHostScreenshot(scope) => {
                self.browser_host_screenshot(window_id, cx, context, &scope)
            }
            TerminalBrowserMsg::BrowserHostClick => self.browser_host_click(window_id, cx, context),
            TerminalBrowserMsg::BrowserHostType => self.browser_host_type(window_id, cx, context),
            TerminalBrowserMsg::BrowserHostScroll(x, y) => {
                self.browser_host_scroll(window_id, cx, context, x, y)
            }
            TerminalBrowserMsg::BrowserSurfacePointer {
                u,
                v,
                button,
                kind,
                click_count,
            } => self.handle_browser_surface_pointer(
                window_id,
                cx,
                context,
                u,
                v,
                button,
                kind,
                click_count,
            ),
            TerminalBrowserMsg::BrowserSurfaceWheel {
                u,
                v,
                delta_x,
                delta_y,
            } => self.handle_browser_surface_wheel(window_id, cx, context, u, v, delta_x, delta_y),
            TerminalBrowserMsg::BrowserSurfaceKey {
                key,
                shift,
                ctrl,
                alt,
                meta,
            } => {
                self.handle_browser_surface_key(window_id, cx, context, key, shift, ctrl, alt, meta)
            }
            TerminalBrowserMsg::BrowserSurfaceText(text) => {
                self.handle_browser_surface_text(window_id, cx, context, text)
            }
            TerminalBrowserMsg::BrowserSurfaceInputFinished { scope, result } => {
                self.handle_browser_surface_input_finished(window_id, cx, context, &scope, result)
            }
            TerminalBrowserMsg::SetBrowserClickTarget(target) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().browser_click_target().set(target);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            TerminalBrowserMsg::SetBrowserTypeTarget(target) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().browser_type_target().set(target);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            TerminalBrowserMsg::BrowserHostResult {
                scope,
                result,
                toast_on_success,
            } => self.handle_browser_host_result(window_id, cx, &scope, result, toast_on_success),
            TerminalBrowserMsg::BrowserApproveHostRequest(req_id) => {
                self.browser_approve_host_request(window_id, cx, context, req_id)
            }
            TerminalBrowserMsg::BrowserUploadFilesPicked { request_id, paths } => self
                .browser_approve_host_request_with_paths(
                    window_id,
                    cx,
                    context,
                    request_id,
                    Some(paths),
                ),
            TerminalBrowserMsg::BrowserHostDecisionApplied { request_id, result } => {
                self.handle_browser_host_decision_applied(window_id, cx, request_id, result)
            }
            TerminalBrowserMsg::BrowserSnapshotDecoded {
                tab_key,
                artifact_path,
                page_version,
                modified_nanos,
                len,
                slot,
                width,
                height,
                rgba,
            } => self.handle_browser_snapshot_decoded(
                window_id,
                cx,
                tab_key,
                artifact_path,
                page_version,
                modified_nanos,
                len,
                slot,
                width,
                height,
                rgba,
            ),
            TerminalBrowserMsg::BrowserSnapshotDecodeFailed {
                tab_key,
                artifact_path,
                page_version,
            } => {
                self.browser_pending_decodes
                    .remove(&(tab_key, artifact_path, page_version));
                Ok(())
            }
            TerminalBrowserMsg::OpenBrowserImagePreview => {
                self.open_browser_image_preview(window_id, cx).map(|_| ())
            }
            TerminalBrowserMsg::CloseBrowserImagePreview => {
                self.close_browser_image_preview(window_id, cx).map(|_| ())
            }
            TerminalBrowserMsg::MarkBrowserImagePreviewClosed => {
                if let Some(session) = self.windows.get(&window_id)
                    && session
                        .store
                        .tools()
                        .browser_image_preview_open()
                        .get_untracked()
                {
                    session
                        .store
                        .tools()
                        .browser_image_preview_open()
                        .set(false);
                }
                cx.flush_reactive()?;
                Ok(())
            }
            TerminalBrowserMsg::BrowserSetVisibleWindow(visible) => {
                self.browser_set_visible_window(window_id, cx, context, visible)
            }
            TerminalBrowserMsg::BrowserVisibleWindowChanged { result } => {
                self.handle_browser_visible_window_changed(window_id, cx, result)
            }
        }
    }

    pub fn browser_set_visible_window(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        visible: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.tools().browser_visible_window_busy().get_untracked() {
            return Ok(());
        }
        store.tools().browser_visible_window_busy().set(true);
        cx.flush_reactive()?;

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let result = {
                    let guard = harness.read().expect("harness lock poisoned");
                    guard
                        .browser_set_visible_window(visible)
                        .map_err(|err| err.to_string())
                };
                dispatch_ctx
                    .dispatch(TerminalBrowserMsg::BrowserVisibleWindowChanged { result }.into());
            });
            return Ok(());
        }

        let result = self
            .harness_read()
            .browser_set_visible_window(visible)
            .map_err(|err| err.to_string());
        self.handle_browser_visible_window_changed(window_id, cx, result)
    }

    fn handle_browser_visible_window_changed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        result: Result<bool, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.tools().browser_visible_window_busy().set(false);
        match result {
            Ok(is_visible) => {
                store.tools().browser_visible_window().set(is_visible);
                self.sync_browser_viewport(store, None);
                self.show_toast(
                    store,
                    "info",
                    if is_visible {
                        "已切换为可见浏览器窗口，可在窗口中完成登录或验证"
                    } else {
                        "已切回后台无头浏览器模式"
                    },
                );
            }
            Err(err) => {
                self.show_toast(store, "error", format!("切换浏览器窗口模式失败：{err}"));
            }
        }
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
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
        self.harness_read().browser_human_takeover(scope)?;
        self.sync_browser_viewport(store, Some(scope));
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
        self.harness_read().browser_human_resume(scope)?;
        self.sync_browser_viewport(store, Some(scope));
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
        self.harness_read().browser_close_scope(scope)?;
        self.sync_browser_viewport(store, None);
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
        self.harness_read()
            .browser_decide_host_request(request_id, BrowserHostDecision::Reject)?;
        self.sync_browser_viewport(store, None);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_browser(&self, store: Store<WorkbenchStore>) {
        let available = self.harness_read().browser_available();
        if store.tools().browser_available().get_untracked() != available {
            store.tools().browser_available().set(available);
        }
        let visible_window = self.harness_read().browser_is_visible_window();
        if store.tools().browser_visible_window().get_untracked() != visible_window {
            store.tools().browser_visible_window().set(visible_window);
        }
        let mut tabs: Vec<BrowserTabRow> =
            browser_tab_rows_from_states(&self.harness_read().browser_states());
        for tab in &mut tabs {
            tab.screenshot_artifact = self.resolve_browser_screenshot_ref(&tab.screenshot_artifact);
        }
        if store.tools().browser_tabs().get_untracked() != tabs {
            store.tools().browser_tabs().set(tabs);
        }
        let requests: Vec<BrowserHostRequestRow> = browser_host_request_rows_from_requests(
            &self.harness_read().browser_pending_host_requests(),
        );
        let has_host_requests = !requests.is_empty();
        if store.tools().browser_host_requests().get_untracked() != requests {
            store.tools().browser_host_requests().set(requests);
        }
        if has_host_requests && !store.shell().active_tab().get_untracked().is_full_page() {
            if store.shell().active_right_panel().get_untracked()
                != crate::store::WorkbenchTab::Browser
            {
                store
                    .shell()
                    .active_right_panel()
                    .set(crate::store::WorkbenchTab::Browser);
            }
            if store.shell().active_tab().get_untracked() != crate::store::WorkbenchTab::Browser {
                store
                    .shell()
                    .active_tab()
                    .set(crate::store::WorkbenchTab::Browser);
            }
            if !store.shell().inspector_visible().get_untracked() {
                store.shell().inspector_visible().set(true);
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
        self.pty_spawn_tab_with_shell(window_id, cx, context, None)
    }

    pub fn pty_spawn_tab_with_shell(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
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
        let cols = store.tools().pty_cols().get_untracked().max(40);
        let rows = store.tools().pty_rows().get_untracked().max(12);
        let terminal_service = self.harness_read().terminal_service();
        if let Some(ctx) = context {
            let dispatch_ctx = ctx.clone();
            terminal_service.set_wakeup_sink(Some(Arc::new(move |ev| {
                dispatch_ctx.dispatch(TerminalBrowserMsg::PtyWakeup(ev).into());
            })));
        }
        let cleaned_shell = shell.map(str::trim).filter(|s| !s.is_empty());
        let info = terminal_service
            .spawn_session(&cwd, cleaned_shell, cols, rows)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        let sid = info.session_id.clone();

        store.tools().pty_tabs().set(pty_tab_rows_from_sessions(
            &terminal_service.list_sessions(),
        ));
        store.tools().active_pty_id().set(sid.clone());
        if let Ok(snap) = terminal_service.screen_snapshot(&sid) {
            store.tools().pty_screen().set(snap);
        }
        self.show_toast(store, "info", "已启动交互终端");
        cx.flush_reactive()?;
        Ok(sid)
    }

    pub fn pty_auto_spawn_if_needed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.ensure_available_shells_loaded(store);
        let project_key = {
            let pid = store.shell().active_project_id().get_untracked();
            if pid.trim().is_empty() {
                String::from("__default__")
            } else {
                pid
            }
        };
        if store.tools().pty_auto_spawned_for_project().get_untracked() == project_key {
            cx.flush_reactive()?;
            return Ok(());
        }
        store
            .tools()
            .pty_auto_spawned_for_project()
            .set(project_key);
        if store.tools().pty_tabs().is_empty() {
            let _ = self.pty_spawn_tab_with_shell(window_id, cx, context, None)?;
        } else {
            cx.flush_reactive()?;
        }
        Ok(())
    }

    fn ensure_available_shells_loaded(&self, store: Store<WorkbenchStore>) {
        if !store.tools().available_shells().is_empty() {
            return;
        }
        let shells: Vec<(String, String)> = lilia_harness::list_available_shells()
            .into_iter()
            .filter(|preset| preset.available)
            .map(|preset| (preset.program, preset.label))
            .collect();
        if !shells.is_empty() {
            store.tools().available_shells().set(shells);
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
        let active_id = store.tools().active_pty_id().get_untracked();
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
        let bracketed = store.tools().pty_screen().get_untracked().bracketed_paste;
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
        store.tools().active_pty_id().set(session_id.to_owned());
        if let Ok(snap) = terminal_service.screen_snapshot(session_id) {
            store.tools().pty_screen().set(snap);
        }
        store.tools().pty_tabs().set(pty_tab_rows_from_sessions(
            &terminal_service.list_sessions(),
        ));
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
        let next_active = if store.tools().active_pty_id().get_untracked() == session_id {
            tabs.first()
                .map(|t| t.session_id.clone())
                .unwrap_or_default()
        } else {
            store.tools().active_pty_id().get_untracked()
        };
        store.tools().pty_tabs().set(tabs);
        store.tools().active_pty_id().set(next_active.clone());
        let next_screen = if next_active.is_empty() {
            lilia_contracts::TerminalGridSnapshot::blank(
                store.tools().pty_cols().get_untracked(),
                store.tools().pty_rows().get_untracked(),
            )
        } else {
            terminal_service
                .screen_snapshot(&next_active)
                .unwrap_or_else(|_| {
                    lilia_contracts::TerminalGridSnapshot::blank(
                        store.tools().pty_cols().get_untracked(),
                        store.tools().pty_rows().get_untracked(),
                    )
                })
        };
        store.tools().pty_screen().set(next_screen);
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
        terminal_service
            .write_input(session_id, bytes)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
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
            if store.tools().active_pty_id().get_untracked() == session_id {
                store.tools().pty_cols().set(cols);
                store.tools().pty_rows().set(rows);
                if let Ok(snap) = terminal_service.screen_snapshot(session_id) {
                    store.tools().pty_screen().set(snap);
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
        store.tools().pty_tabs().set(pty_tab_rows_from_sessions(
            &terminal_service.list_sessions(),
        ));
        if store.tools().active_pty_id().get_untracked() == session_id {
            if let Ok(delta) = terminal_service.take_screen_delta(session_id) {
                let mut current = store.tools().pty_screen().get_untracked();
                if apply_grid_delta_to_snapshot(&mut current, delta) {
                    store.tools().pty_screen().set(current);
                } else if let Ok(snap) = terminal_service.screen_snapshot(session_id) {
                    store.tools().pty_screen().set(snap);
                }
            } else if let Ok(snap) = terminal_service.screen_snapshot(session_id) {
                store.tools().pty_screen().set(snap);
            }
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
        let cancelled = self
            .harness_read()
            .terminal_execution_tracker()
            .cancel_all();
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.tools().agent_terminal_running().set(false);
        let msg = if cancelled > 0 {
            format!("已中止 {cancelled} 个运行中的终端命令")
        } else {
            String::from("已发送命令停止请求")
        };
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
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !call_id.is_empty() && session.live_terminal_call_id != call_id {
            session.live_terminal_call_id = call_id.to_owned();
            store.tools().live_terminal_stdout().set(String::new());
            store.tools().live_terminal_stderr().set(String::new());
        }
        store.tools().agent_terminal_running().set(true);
        store.tools().live_terminal_elapsed_ms().set(elapsed_ms);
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
            let next = append_capped(store.tools().live_terminal_stderr().get_untracked(), text);
            store.tools().live_terminal_stderr().set(next);
        } else {
            let next = append_capped(store.tools().live_terminal_stdout().get_untracked(), text);
            store.tools().live_terminal_stdout().set(next);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    // === M9 Browser Controls & HostRequest Approval ===

    fn next_browser_scope(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<BrowserScope, DesktopError> {
        let pid_raw = store.shell().active_project_id().get_untracked();
        let tid_raw = store.shell().active_task_id().get_untracked();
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
            && let Ok(path) = self.harness_read().browser_resolve_screenshot_path(trimmed)
        {
            return path.to_string_lossy().into_owned();
        }
        trimmed.to_owned()
    }

    pub(super) fn upload_cached_browser_textures_to(
        &mut self,
        window_id: WindowId,
        textures: &HostTextureRegistry,
    ) {
        let Some(gpu) = self.gpu_context.as_ref() else {
            return;
        };
        for entry in &mut self.browser_texture_cache {
            if textures
                .upload_rgba8(
                    gpu,
                    entry.slot.as_str(),
                    entry.width,
                    entry.height,
                    HostTextureRgba8Format::SrgbStraight,
                    &entry.rgba,
                )
                .is_ok()
            {
                entry.uploaded_windows.insert(window_id);
            }
        }
    }

    pub(super) fn forget_browser_texture_window(&mut self, window_id: WindowId) {
        for entry in &mut self.browser_texture_cache {
            entry.uploaded_windows.remove(&window_id);
        }
    }

    pub(super) fn upload_rgba8_to_all_windows(
        &self,
        slot: &str,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> HashSet<WindowId> {
        let mut uploaded = HashSet::new();
        let Some(gpu) = self.gpu_context.as_ref() else {
            return uploaded;
        };
        for (&window_id, textures) in &self.host_textures {
            if textures
                .upload_rgba8(
                    gpu,
                    slot,
                    width,
                    height,
                    HostTextureRgba8Format::SrgbStraight,
                    rgba,
                )
                .is_ok()
            {
                uploaded.insert(window_id);
            }
        }
        uploaded
    }

    fn record_browser_texture_lru(&mut self, entry: CachedBrowserTexture) {
        let slot = entry.slot.clone();
        self.browser_texture_cache
            .retain(|existing| existing.tab_key != entry.tab_key);
        self.browser_texture_cache.push(entry);
        while self.browser_texture_cache.len() > MAX_BROWSER_TEXTURE_CACHE {
            let evicted = self.browser_texture_cache.remove(0);
            if evicted.slot != slot {
                for textures in self.host_textures.values() {
                    textures.remove(evicted.slot.as_str());
                }
            }
        }
    }

    pub(super) fn sync_browser_viewport(
        &mut self,
        store: Store<WorkbenchStore>,
        preferred_scope: Option<&BrowserScope>,
    ) {
        self.sync_browser(store);
        let tabs = store.tools().browser_tabs().get_untracked();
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
                let current = store.tools().active_browser_tab_key().get_untracked();
                (!current.is_empty() && tabs.iter().any(|t| t.key == current)).then_some(current)
            })
            .or_else(|| tabs.first().map(|t| t.key.clone()))
            .unwrap_or_default();
        store
            .tools()
            .active_browser_tab_key()
            .set(target_key.clone());
        if let Some(tab) = tabs.iter().find(|t| t.key == target_key) {
            if !tab.safe_url.is_empty() {
                store
                    .tools()
                    .browser_address_input()
                    .set(tab.safe_url.clone());
            }
            let artifact = tab.screenshot_artifact.trim().to_owned();
            if artifact.is_empty() {
                store.tools().browser_viewport_slot().set(String::new());
                store.tools().browser_viewport_size().set(None);
            } else if let Some(pos) = self.browser_texture_cache.iter().position(|entry| {
                entry.tab_key == tab.key
                    && entry.artifact_path == artifact
                    && entry.page_version == tab.page_version
            }) {
                let mut entry = self.browser_texture_cache.remove(pos);
                let slot = entry.slot.clone();
                let dims = [entry.width, entry.height];
                if let Some(gpu) = self.gpu_context.as_ref() {
                    for (&win_id, textures) in &self.host_textures {
                        if !entry.uploaded_windows.contains(&win_id)
                            && textures
                                .upload_rgba8(
                                    gpu,
                                    &slot,
                                    dims[0],
                                    dims[1],
                                    HostTextureRgba8Format::SrgbStraight,
                                    &entry.rgba,
                                )
                                .is_ok()
                        {
                            entry.uploaded_windows.insert(win_id);
                        }
                    }
                }
                self.browser_texture_cache.push(entry);
                store.tools().browser_viewport_slot().set(slot);
                store.tools().browser_viewport_size().set(Some(dims));
            } else if let Some(ctx) = self
                .windows
                .values()
                .find_map(|session| session.program_context.clone())
            {
                let decode_key = (tab.key.clone(), artifact.clone(), tab.page_version);
                if self.browser_pending_decodes.insert(decode_key) {
                    let tab_key = tab.key.clone();
                    let page_version = tab.page_version;
                    let slot = browser_texture_slot_for_tab(&tab_key);
                    std::thread::spawn(move || {
                        if let Some((modified_nanos, len, width, height, rgba)) =
                            read_and_decode_browser_png(Path::new(&artifact))
                        {
                            ctx.dispatch(
                                TerminalBrowserMsg::BrowserSnapshotDecoded {
                                    tab_key,
                                    artifact_path: artifact,
                                    page_version,
                                    modified_nanos,
                                    len,
                                    slot,
                                    width,
                                    height,
                                    rgba,
                                }
                                .into(),
                            );
                        } else {
                            ctx.dispatch(
                                TerminalBrowserMsg::BrowserSnapshotDecodeFailed {
                                    tab_key,
                                    artifact_path: artifact,
                                    page_version,
                                }
                                .into(),
                            );
                        }
                    });
                }
            } else if let Some((_modified_nanos, _len, width, height, rgba)) =
                read_and_decode_browser_png(Path::new(&artifact))
            {
                let slot = browser_texture_slot_for_tab(&tab.key);
                let uploaded_windows =
                    self.upload_rgba8_to_all_windows(&slot, width, height, &rgba);
                self.record_browser_texture_lru(CachedBrowserTexture {
                    tab_key: tab.key.clone(),
                    artifact_path: artifact,
                    page_version: tab.page_version,
                    slot: slot.clone(),
                    width,
                    height,
                    rgba: Arc::from(rgba),
                    uploaded_windows,
                });
                store.tools().browser_viewport_slot().set(slot);
                store
                    .tools()
                    .browser_viewport_size()
                    .set(Some([width, height]));
            } else {
                store.tools().browser_viewport_slot().set(String::new());
                store.tools().browser_viewport_size().set(None);
            }
            if let (Ok(pid), Ok(tid)) = (ProjectId::new(&tab.project_id), TaskId::new(&tab.task_id))
            {
                let scope = BrowserScope {
                    project_id: pid,
                    task_id: tid,
                    tab_id: tab.tab_id.clone(),
                };
                let excerpt = self
                    .harness_read()
                    .browser_page_text_excerpt(&scope)
                    .unwrap_or_default();
                store.tools().browser_page_excerpt().set(excerpt);
            }
        } else {
            store.tools().browser_page_excerpt().set(String::new());
            store.tools().browser_viewport_slot().set(String::new());
            store.tools().browser_viewport_size().set(None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_browser_snapshot_decoded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        tab_key: String,
        artifact_path: String,
        page_version: u64,
        _modified_nanos: u128,
        _len: u64,
        slot: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> Result<(), DesktopError> {
        self.browser_pending_decodes.remove(&(
            tab_key.clone(),
            artifact_path.clone(),
            page_version,
        ));
        let uploaded_windows = self.upload_rgba8_to_all_windows(&slot, width, height, &rgba);
        self.record_browser_texture_lru(CachedBrowserTexture {
            tab_key: tab_key.clone(),
            artifact_path,
            page_version,
            slot: slot.clone(),
            width,
            height,
            rgba: Arc::from(rgba),
            uploaded_windows,
        });
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            if store.tools().active_browser_tab_key().get_untracked() == tab_key {
                store.tools().browser_viewport_slot().set(slot);
                store
                    .tools()
                    .browser_viewport_size()
                    .set(Some([width, height]));
                cx.flush_reactive()?;
            }
        }
        Ok(())
    }

    pub fn open_browser_image_preview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        if session
            .store
            .tools()
            .browser_viewport_slot()
            .get_untracked()
            .is_empty()
        {
            return Ok(false);
        }
        let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? else {
            return Ok(false);
        };
        let opened = cx.activate_overlay(
            Entity::<OverlayHost>::from_stable_id(overlay_id),
            session.image_viewer,
        )?;
        session
            .store
            .tools()
            .browser_image_preview_open()
            .set(opened);
        cx.flush_reactive()?;
        Ok(opened)
    }

    pub fn close_browser_image_preview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let viewer_id = session.image_viewer.stable_id();
        let dismissed = if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(viewer_id) {
                cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id))?
            } else {
                false
            }
        } else {
            false
        };
        if session
            .store
            .tools()
            .browser_image_preview_open()
            .get_untracked()
        {
            session
                .store
                .tools()
                .browser_image_preview_open()
                .set(false);
        }
        cx.flush_reactive()?;
        Ok(dismissed)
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
        store.tools().active_browser_tab_key().set(key.to_owned());
        self.sync_browser_viewport(store, None);
        cx.flush_reactive()?;
        Ok(())
    }

    fn active_or_next_browser_scope(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<BrowserScope, DesktopError> {
        let tabs = store.tools().browser_tabs().get_untracked();
        let active_key = store.tools().active_browser_tab_key().get_untracked();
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
            let sessions = self.harness_read().browser_sessions();
            let dispatch_ctx = ctx.clone();
            std::thread::spawn(move || {
                let mut res = sessions.host_execute(&scope, operation);
                if auto_screenshot && let Ok(state) = res {
                    res = Ok(sessions.host_screenshot(&scope).unwrap_or(state));
                }
                dispatch_ctx.dispatch(
                    TerminalBrowserMsg::BrowserHostResult {
                        scope,
                        result: res.map_err(|err| err.to_string()),
                        toast_on_success,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let mut res = self.harness_read().browser_host_execute(&scope, operation);
        if auto_screenshot && let Ok(state) = res {
            res = Ok(self
                .harness_read()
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
        let raw_url = store.tools().browser_address_input().get_untracked();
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
        let target = store.tools().browser_click_target().get_untracked();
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
        let target = store.tools().browser_type_target().get_untracked();
        let text = store.tools().browser_type_text().get_untracked();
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

    fn active_existing_browser_scope(&self, store: Store<WorkbenchStore>) -> Option<BrowserScope> {
        let tabs = store.tools().browser_tabs().get_untracked();
        let active_key = store.tools().active_browser_tab_key().get_untracked();
        let tab = tabs
            .iter()
            .find(|t| t.key == active_key)
            .or_else(|| tabs.first())?;
        let project_id = ProjectId::new(&tab.project_id).ok()?;
        let task_id = TaskId::new(&tab.task_id).ok()?;
        Some(BrowserScope {
            project_id,
            task_id,
            tab_id: tab.tab_id.clone(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_browser_surface_pointer(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        u: f32,
        v: f32,
        button: BrowserMouseButton,
        kind: BrowserPointerEventKind,
        click_count: u8,
    ) -> Result<(), DesktopError> {
        if !u.is_finite() || !v.is_finite() {
            return Ok(());
        }
        let input = PendingBrowserSurfaceInput::Pointer(BrowserSurfacePointerInput {
            u: u.clamp(0.0, 1.0),
            v: v.clamp(0.0, 1.0),
            button,
            kind,
            click_count: click_count.max(1),
        });
        self.dispatch_browser_surface_input(window_id, cx, context, input)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_browser_surface_wheel(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        u: f32,
        v: f32,
        delta_x: f32,
        delta_y: f32,
    ) -> Result<(), DesktopError> {
        if !u.is_finite() || !v.is_finite() || !delta_x.is_finite() || !delta_y.is_finite() {
            return Ok(());
        }
        let input = PendingBrowserSurfaceInput::Wheel(BrowserSurfaceWheelInput {
            u: u.clamp(0.0, 1.0),
            v: v.clamp(0.0, 1.0),
            delta_x,
            delta_y,
        });
        self.dispatch_browser_surface_input(window_id, cx, context, input)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_browser_surface_key(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        key: String,
        shift: bool,
        ctrl: bool,
        alt: bool,
        meta: bool,
    ) -> Result<(), DesktopError> {
        if key.trim().is_empty() {
            return Ok(());
        }
        let input = PendingBrowserSurfaceInput::Key(BrowserSurfaceKeyInput {
            key,
            shift,
            ctrl,
            alt,
            meta,
        });
        self.dispatch_browser_surface_input(window_id, cx, context, input)
    }

    pub fn handle_browser_surface_text(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        text: String,
    ) -> Result<(), DesktopError> {
        if text.is_empty() {
            return Ok(());
        }
        self.dispatch_browser_surface_input(
            window_id,
            cx,
            context,
            PendingBrowserSurfaceInput::Text(text),
        )
    }

    fn dispatch_browser_surface_input(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        input: PendingBrowserSurfaceInput,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !store.tools().browser_available().get_untracked() {
            return Ok(());
        }
        let Some(scope) = self.active_existing_browser_scope(store) else {
            return Ok(());
        };

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            push_coalesced_browser_surface_input(&mut self.browser_surface_pending, scope, input);
            if !self.browser_surface_in_flight {
                self.pump_next_browser_surface_input(dispatch_ctx);
            }
            return Ok(());
        }

        let res = {
            let guard = self.harness_read();
            match input {
                PendingBrowserSurfaceInput::Pointer(payload) => {
                    guard.browser_host_pointer(&scope, payload)
                }
                PendingBrowserSurfaceInput::Wheel(payload) => {
                    guard.browser_host_wheel(&scope, payload)
                }
                PendingBrowserSurfaceInput::Key(payload) => guard.browser_host_key(&scope, payload),
                PendingBrowserSurfaceInput::Text(text) => guard.browser_host_text(&scope, &text),
            }
        }
        .map_err(|err| err.to_string());
        self.handle_browser_surface_input_finished(window_id, cx, None, &scope, res)
    }

    fn pump_next_browser_surface_input(
        &mut self,
        dispatch_ctx: RuntimeProgramContext<DesktopMessage>,
    ) {
        let Some((scope, input)) = self.browser_surface_pending.pop_front() else {
            self.browser_surface_in_flight = false;
            return;
        };
        self.browser_surface_in_flight = true;
        let turn_executor = self.harness_read().turn_executor();
        std::thread::spawn(move || {
            let result = match input {
                PendingBrowserSurfaceInput::Pointer(payload) => {
                    turn_executor.browser_host_pointer(&scope, payload)
                }
                PendingBrowserSurfaceInput::Wheel(payload) => {
                    turn_executor.browser_host_wheel(&scope, payload)
                }
                PendingBrowserSurfaceInput::Key(payload) => {
                    turn_executor.browser_host_key(&scope, payload)
                }
                PendingBrowserSurfaceInput::Text(text) => {
                    turn_executor.browser_host_text(&scope, &text)
                }
            }
            .map_err(|err| err.to_string());
            dispatch_ctx
                .dispatch(TerminalBrowserMsg::BrowserSurfaceInputFinished { scope, result }.into());
        });
    }

    pub(super) fn handle_browser_surface_input_finished(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        scope: &BrowserScope,
        result: Result<BrowserState, String>,
    ) -> Result<(), DesktopError> {
        self.browser_surface_in_flight = false;
        let Some(session) = self.windows.get(&window_id) else {
            self.browser_surface_pending.clear();
            return Ok(());
        };
        let store = session.store;
        match result {
            Ok(_) => {
                self.sync_browser_viewport(store, Some(scope));
            }
            Err(err) => {
                self.browser_surface_pending.clear();
                self.sync_browser_viewport(store, Some(scope));
                self.show_toast(store, "error", err);
                self.sync_window_toast(window_id, cx)?;
            }
        }
        cx.flush_reactive()?;
        if !self.browser_surface_pending.is_empty()
            && let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context)
        {
            self.pump_next_browser_surface_input(dispatch_ctx);
        }
        Ok(())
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
            .harness_read()
            .browser_pending_host_requests()
            .into_iter()
            .find(|r| r.id == request_id)
        else {
            return Ok(());
        };
        let decision = match req.kind {
            BrowserHostRequestKind::Download { suggested_filename } => {
                let downloads_dir = self
                    .harness_read()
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
                } else if context.is_some() {
                    self.request_file_dialog(
                        window_id,
                        FileDialogPurpose::BrowserUpload {
                            request_id,
                            multiple,
                        },
                    );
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
            let sessions = self.harness_read().browser_sessions();
            let dispatch_ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = sessions
                    .decide_host_request(request_id, decision)
                    .map(|_| ())
                    .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(
                    TerminalBrowserMsg::BrowserHostDecisionApplied { request_id, result }.into(),
                );
            });
            return Ok(());
        }
        self.harness_read()
            .browser_decide_host_request(request_id, decision)?;
        self.sync_browser_viewport(store, None);
        let msg = format!("已批准网页请求 #{request_id}");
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

pub(super) fn pty_tab_rows_from_sessions(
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
            }
        })
        .collect()
}
