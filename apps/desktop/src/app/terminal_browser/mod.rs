mod browser;
mod terminal;

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::UNIX_EPOCH;

use lilia_harness::{
    BrowserHostDecision, BrowserHostRequestKind, BrowserMouseButton, BrowserOperation,
    BrowserPointerEventKind, BrowserScope, BrowserState, BrowserSurfaceCompositionInput,
    BrowserSurfaceKeyInput, BrowserSurfacePointerInput, BrowserSurfaceWheelInput, ConversationId,
    HarnessError, ProjectId, is_opaque_browser_resource_ref,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::view::{Store, StoreList, StorePath};
use nana_ui::runtime::{AppContext, Entity, OverlayHost};
use nana_ui::{HostTextureRegistry, HostTextureRgba8Format};
use nana_ui_platform::WindowId;

use crate::messages::{CodingMsg, DesktopMessage, TerminalBrowserMsg};
use crate::store::{
    BrowserConsoleRow, BrowserHostRequestRow, BrowserNetworkRow, BrowserStoreStoreFields,
    BrowserTabRow, PtyTabRow, ShellStoreStoreFields, TerminalStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
    apply_grid_delta_to_snapshot, browser_host_request_rows_from_requests,
    browser_tab_rows_from_states, extract_terminal_links, is_dock_pane_open_untracked,
};

use super::file_dialog::FileDialogPurpose;
use super::{DesktopError, LiliaDesktopApp};

pub(in crate::app) use browser::CachedBrowserTexture;
use browser::DecodedScreencastFrame;
pub(crate) use browser::PendingBrowserSurfaceInput;
#[cfg(test)]
pub(crate) use browser::{
    browser_texture_slot_for_tab, decode_browser_png_bytes, push_coalesced_browser_surface_input,
};
pub(in crate::app) use terminal::pty_tab_rows_from_sessions;

impl LiliaDesktopApp {
    pub(in crate::app) fn handle_terminal_browser_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: TerminalBrowserMsg,
    ) -> Result<(), DesktopError> {
        match message {
            TerminalBrowserMsg::SetTerminalSubtab(tab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .terminal()
                        .terminal_subtab()
                        .set(tab.to_owned());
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
                    session
                        .store
                        .tools()
                        .terminal()
                        .available_shells()
                        .set(shells);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            TerminalBrowserMsg::PtyAutoSpawnIfNeeded => {
                self.pty_auto_spawn_if_needed(window_id, cx, context)
            }
            TerminalBrowserMsg::PtyPasteClipboard => self.pty_paste_clipboard(window_id, cx),
            TerminalBrowserMsg::PtyCopySelection(text) => {
                if !text.is_empty()
                    && let Some(session) = self.windows.get(&window_id)
                {
                    let store = session.store;
                    if crate::clipboard::write_text(&text).is_ok() {
                        self.show_toast(store, "success", "已复制终端选中内容");
                    } else {
                        self.show_toast(store, "warning", "复制终端内容失败");
                    }
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(())
            }
            TerminalBrowserMsg::PtySelectTab(sid) => self.pty_select_tab(window_id, cx, &sid),
            TerminalBrowserMsg::PtyCloseTab(sid) => self.pty_close_tab(window_id, cx, &sid),
            TerminalBrowserMsg::PtySendInput { session_id, bytes } => {
                self.pty_send_input(window_id, cx, &session_id, &bytes)
            }
            TerminalBrowserMsg::PtySendInterrupt => {
                let active_id = self
                    .windows
                    .get(&window_id)
                    .map(|s| s.store.tools().terminal().active_pty_id().get_untracked())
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
            TerminalBrowserMsg::BrowserSurfaceComposition { preedit, is_end } => {
                self.handle_browser_surface_composition(window_id, cx, context, preedit, is_end)
            }
            TerminalBrowserMsg::BrowserSurfaceInputFinished { scope, result } => {
                self.handle_browser_surface_input_finished(window_id, cx, context, &scope, result)
            }
            TerminalBrowserMsg::SetBrowserClickTarget(target) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .browser()
                        .browser_click_target()
                        .set(target);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            TerminalBrowserMsg::SetBrowserTypeTarget(target) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .browser()
                        .browser_type_target()
                        .set(target);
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
                self.media
                    .browser_pending_decodes
                    .remove(&(tab_key, artifact_path, page_version));
                Ok(())
            }
            TerminalBrowserMsg::BrowserScreencastFrameDecoded {
                tab_key,
                seq,
                slot,
                width,
                height,
                rgba,
            } => self.handle_browser_screencast_frame_decoded(
                window_id,
                cx,
                DecodedScreencastFrame {
                    tab_key,
                    _seq: seq,
                    slot,
                    width,
                    height,
                    rgba,
                },
            ),
            TerminalBrowserMsg::BrowserEvaluateConsole(expr) => {
                self.browser_evaluate_console(window_id, cx, context, expr)
            }
            TerminalBrowserMsg::BrowserConsoleEvaluated { scope, entry } => {
                self.handle_browser_console_evaluated(window_id, cx, &scope, entry)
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
                        .browser()
                        .browser_image_preview_open()
                        .get_untracked()
                {
                    session
                        .store
                        .tools()
                        .browser()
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
            TerminalBrowserMsg::ToggleRightTerminalDock => {
                self.toggle_right_terminal_dock(window_id, cx, context)
            }
            TerminalBrowserMsg::PtyScrollbackStep(delta) => {
                self.pty_scrollback_step(window_id, cx, delta)
            }
            TerminalBrowserMsg::PtyScrollbackBottom => self.pty_scrollback_bottom(window_id, cx),
            TerminalBrowserMsg::PtyClearScreen => self.pty_clear_screen(window_id, cx),
            TerminalBrowserMsg::PtyToggleSearch => self.pty_toggle_search(window_id, cx),
            TerminalBrowserMsg::PtySearchQueryChanged(query) => {
                self.pty_search_query_changed(window_id, cx, &query)
            }
            TerminalBrowserMsg::PtySearchStep(delta) => self.pty_search_step(window_id, cx, delta),
            TerminalBrowserMsg::PtyOpenDetectedLink(target) => {
                self.pty_open_detected_link(window_id, cx, context, &target)
            }
            TerminalBrowserMsg::BrowserToggleAllowLocalhost => {
                self.browser_toggle_allow_localhost(window_id, cx)
            }
            TerminalBrowserMsg::BrowserSyncViewportSize { width, height } => {
                self.browser_sync_viewport_size(window_id, cx, context, width, height)
            }
            TerminalBrowserMsg::BrowserViewportSynced {
                width: _,
                height: _,
                state,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if let Some(st) = state {
                        self.sync_browser_viewport(store, Some(&st.scope));
                    } else {
                        self.sync_browser_viewport(store, None);
                    }
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            TerminalBrowserMsg::BrowserSetInspectorSubtab(subtab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .browser()
                        .browser_inspector_subtab()
                        .set(subtab.to_owned());
                    let store = session.store;
                    self.sync_browser_logs_for_active_tab(store);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            TerminalBrowserMsg::BrowserClearLogs(scope) => {
                self.harness_read().browser_clear_logs(&scope);
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    store
                        .tools()
                        .browser()
                        .browser_console_logs()
                        .set(Vec::new());
                    store
                        .tools()
                        .browser()
                        .browser_network_logs()
                        .set(Vec::new());
                    self.show_toast(store, "info", "已清空当前标签页日志");
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(())
            }
        }
    }
}
