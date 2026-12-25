use super::*;

impl LiliaDesktopApp {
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
        if store
            .tools()
            .browser()
            .browser_visible_window_busy()
            .get_untracked()
        {
            return Ok(());
        }
        store
            .tools()
            .browser()
            .browser_visible_window_busy()
            .set(true);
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

    pub(super) fn handle_browser_visible_window_changed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        result: Result<bool, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store
            .tools()
            .browser()
            .browser_visible_window_busy()
            .set(false);
        match result {
            Ok(is_visible) => {
                store
                    .tools()
                    .browser()
                    .browser_visible_window()
                    .set(is_visible);
                self.sync_browser_viewport(window_id, None);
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
        if !self.windows.contains_key(&window_id) {
            return Ok(());
        }
        self.harness_read().browser_human_takeover(scope)?;
        self.sync_browser_viewport(window_id, Some(scope));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn browser_resume_agent(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        if !self.windows.contains_key(&window_id) {
            return Ok(());
        }
        self.harness_read().browser_human_resume(scope)?;
        self.sync_browser_viewport(window_id, Some(scope));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn browser_close_tab(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        scope: &BrowserScope,
    ) -> Result<(), DesktopError> {
        if !self.windows.contains_key(&window_id) {
            return Ok(());
        }
        self.harness_read().browser_close_scope(scope)?;
        self.sync_browser_viewport(window_id, None);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn browser_reject_host_request(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        request_id: u64,
    ) -> Result<(), DesktopError> {
        if !self.windows.contains_key(&window_id) {
            return Ok(());
        }
        self.harness_read()
            .browser_decide_host_request(request_id, BrowserHostDecision::Reject)?;
        self.sync_browser_viewport(window_id, None);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn sync_browser(&self, store: Store<WorkbenchStore>) {
        let available = self.harness_read().browser_available();
        if store.tools().browser().browser_available().get_untracked() != available {
            store.tools().browser().browser_available().set(available);
        }
        let allow_localhost = self.harness_read().browser_is_allow_localhost();
        if store
            .tools()
            .browser()
            .browser_allow_localhost()
            .get_untracked()
            != allow_localhost
        {
            store
                .tools()
                .browser()
                .browser_allow_localhost()
                .set(allow_localhost);
        }
        let binary_hint = if available {
            String::new()
        } else if let Some(path) = lilia_harness::discover_chromium_executable() {
            format!(
                "已检测到浏览器路径：{}（请点击重试或检查启动配置）",
                path.display()
            )
        } else {
            String::from("未检测到 Chrome 或 Edge 浏览器，请先安装 Microsoft Edge / Google Chrome")
        };
        if store
            .tools()
            .browser()
            .browser_binary_hint()
            .get_untracked()
            != binary_hint
        {
            store
                .tools()
                .browser()
                .browser_binary_hint()
                .set(binary_hint);
        }
        let visible_window = self.harness_read().browser_is_visible_window();
        if store
            .tools()
            .browser()
            .browser_visible_window()
            .get_untracked()
            != visible_window
        {
            store
                .tools()
                .browser()
                .browser_visible_window()
                .set(visible_window);
        }
        let mut tabs: Vec<BrowserTabRow> =
            browser_tab_rows_from_states(&self.harness_read().browser_states());
        for tab in &mut tabs {
            tab.screenshot_artifact = self.resolve_browser_screenshot_ref(&tab.screenshot_artifact);
        }
        if store.tools().browser().browser_tabs().get_untracked() != tabs {
            store.tools().browser().browser_tabs().set(tabs);
        }
        let requests: Vec<BrowserHostRequestRow> = browser_host_request_rows_from_requests(
            &self.harness_read().browser_pending_host_requests(),
        );
        let has_host_requests = !requests.is_empty();
        if store
            .tools()
            .browser()
            .browser_host_requests()
            .get_untracked()
            != requests
        {
            store
                .tools()
                .browser()
                .browser_host_requests()
                .set(requests);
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

    pub(super) fn next_browser_scope(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<BrowserScope, DesktopError> {
        let pid_raw = store.shell().active_project_id().get_untracked();
        let tid_raw = store.shell().active_conversation_id().get_untracked();
        let project_id = if !pid_raw.is_empty() {
            ProjectId::new(pid_raw).map_err(HarnessError::from)?
        } else {
            ProjectId::new("browser-workspace").map_err(HarnessError::from)?
        };
        let conversation_id = if !tid_raw.is_empty() {
            ConversationId::new(tid_raw).map_err(HarnessError::from)?
        } else {
            ConversationId::new("browser-session").map_err(HarnessError::from)?
        };
        let seq = self.next_browser_tab_seq.fetch_add(1, Ordering::Relaxed);
        Ok(BrowserScope {
            project_id,
            conversation_id,
            tab_id: format!("tab-{seq}"),
        })
    }

    pub(super) fn resolve_browser_screenshot_ref(&self, raw: &str) -> String {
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

    pub(in crate::app) fn upload_cached_browser_textures_to(
        &mut self,
        window_id: WindowId,
        textures: &HostTextureRegistry,
    ) {
        let Some(gpu) = self.media.gpu_context.as_ref() else {
            return;
        };
        for entry in &mut self.media.browser_texture_cache {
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

    pub(in crate::app) fn forget_browser_texture_window(&mut self, window_id: WindowId) {
        for entry in &mut self.media.browser_texture_cache {
            entry.uploaded_windows.remove(&window_id);
        }
    }

    pub(in crate::app) fn upload_rgba8_to_all_windows(
        &self,
        slot: &str,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> HashSet<WindowId> {
        let mut uploaded = HashSet::new();
        let Some(gpu) = self.media.gpu_context.as_ref() else {
            return uploaded;
        };
        for (&window_id, textures) in &self.media.host_textures {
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

    pub(super) fn record_browser_texture_lru(&mut self, entry: CachedBrowserTexture) {
        let slot = entry.slot.clone();
        self.media
            .browser_texture_cache
            .retain(|existing| existing.tab_key != entry.tab_key);
        self.media.browser_texture_cache.push(entry);
        while self.media.browser_texture_cache.len() > MAX_BROWSER_TEXTURE_CACHE {
            let evicted = self.media.browser_texture_cache.remove(0);
            if evicted.slot != slot {
                for textures in self.media.host_textures.values() {
                    textures.remove(evicted.slot.as_str());
                }
            }
        }
    }

    pub(in crate::app) fn sync_browser_viewport(
        &mut self,
        window_id: WindowId,
        preferred_scope: Option<&BrowserScope>,
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        self.sync_browser(store);
        let tabs = store.tools().browser().browser_tabs().get_untracked();
        let target_key = preferred_scope
            .map(|s| {
                format!(
                    "{}:{}:{}",
                    s.project_id.as_str(),
                    s.conversation_id.as_str(),
                    s.tab_id
                )
            })
            .filter(|k| tabs.iter().any(|t| t.key == *k))
            .or_else(|| {
                let current = store
                    .tools()
                    .browser()
                    .active_browser_tab_key()
                    .get_untracked();
                (!current.is_empty() && tabs.iter().any(|t| t.key == current)).then_some(current)
            })
            .or_else(|| tabs.first().map(|t| t.key.clone()))
            .unwrap_or_default();
        store
            .tools()
            .browser()
            .active_browser_tab_key()
            .set(target_key.clone());
        if let Some(tab) = tabs.iter().find(|t| t.key == target_key) {
            if !tab.safe_url.is_empty() {
                store
                    .tools()
                    .browser()
                    .browser_address_input()
                    .set(tab.safe_url.clone());
            }
            let artifact = tab.screenshot_artifact.trim().to_owned();
            if artifact.is_empty() {
                store
                    .tools()
                    .browser()
                    .browser_viewport_slot()
                    .set(String::new());
                store.tools().browser().browser_viewport_size().set(None);
            } else if let Some(pos) = self.media.browser_texture_cache.iter().position(|entry| {
                entry.tab_key == tab.key
                    && entry.artifact_path == artifact
                    && entry.page_version == tab.page_version
            }) {
                let mut entry = self.media.browser_texture_cache.remove(pos);
                let slot = entry.slot.clone();
                let dims = [entry.width, entry.height];
                if let Some(gpu) = self.media.gpu_context.as_ref() {
                    for (&win_id, textures) in &self.media.host_textures {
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
                self.media.browser_texture_cache.push(entry);
                store.tools().browser().browser_viewport_slot().set(slot);
                store
                    .tools()
                    .browser()
                    .browser_viewport_size()
                    .set(Some(dims));
            } else if let Some(ctx) = self.dispatch_context_for(window_id, None) {
                let decode_key = (tab.key.clone(), artifact.clone(), tab.page_version);
                if self.media.browser_pending_decodes.insert(decode_key) {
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
                store.tools().browser().browser_viewport_slot().set(slot);
                store
                    .tools()
                    .browser()
                    .browser_viewport_size()
                    .set(Some([width, height]));
            } else {
                store
                    .tools()
                    .browser()
                    .browser_viewport_slot()
                    .set(String::new());
                store.tools().browser().browser_viewport_size().set(None);
            }
            if let (Ok(pid), Ok(tid)) = (
                ProjectId::new(&tab.project_id),
                ConversationId::new(&tab.conversation_id),
            ) {
                let scope = BrowserScope {
                    project_id: pid,
                    conversation_id: tid,
                    tab_id: tab.tab_id.clone(),
                };
                let excerpt = self
                    .harness_read()
                    .browser_page_text_excerpt(&scope)
                    .unwrap_or_default();
                store.tools().browser().browser_page_excerpt().set(excerpt);
                self.sync_browser_logs_for_scope(store, &scope);
            }
        } else {
            store
                .tools()
                .browser()
                .browser_page_excerpt()
                .set(String::new());
            store
                .tools()
                .browser()
                .browser_viewport_slot()
                .set(String::new());
            store.tools().browser().browser_viewport_size().set(None);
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
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn handle_browser_snapshot_decoded(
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
        self.media.browser_pending_decodes.remove(&(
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
        self.browser_picture_changed(
            window_id,
            cx,
            BrowserPicture {
                tab_key,
                slot,
                size: [width, height],
            },
        )
    }

    /// Shows it in this window and in the others that show the tab.
    fn browser_picture_changed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        picture: BrowserPicture,
    ) -> Result<(), DesktopError> {
        self.tell_other_windows(window_id, || {
            TerminalBrowserMsg::BrowserPictureChanged(picture.clone()).into()
        });
        self.show_browser_picture(window_id, cx, picture)
    }

    pub(in crate::app) fn show_browser_picture(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        picture: BrowserPicture,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let browser = store.tools().browser();
        if browser.active_browser_tab_key().get_untracked() == picture.tab_key {
            browser.browser_viewport_slot().set(picture.slot);
            browser.browser_viewport_size().set(Some(picture.size));
            self.sync_browser_logs_for_active_tab(store);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn handle_browser_screencast_frame_decoded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        frame: DecodedScreencastFrame,
    ) -> Result<(), DesktopError> {
        let DecodedScreencastFrame {
            tab_key,
            _seq: _,
            slot,
            width,
            height,
            rgba,
        } = frame;
        let _ = self.upload_rgba8_to_all_windows(&slot, width, height, &rgba);
        self.browser_picture_changed(
            window_id,
            cx,
            BrowserPicture {
                tab_key,
                slot,
                size: [width, height],
            },
        )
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
            .browser()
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
            .browser()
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
        store
            .tools()
            .browser()
            .active_browser_tab_key()
            .set(key.to_owned());
        self.sync_browser_viewport(window_id, None);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn active_or_next_browser_scope(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<BrowserScope, DesktopError> {
        let tabs = store.tools().browser().browser_tabs().get_untracked();
        let active_key = store
            .tools()
            .browser()
            .active_browser_tab_key()
            .get_untracked();
        if let Some(tab) = tabs
            .iter()
            .find(|t| t.key == active_key)
            .or_else(|| tabs.first())
            && let (Ok(project_id), Ok(conversation_id)) = (
                ProjectId::new(&tab.project_id),
                ConversationId::new(&tab.conversation_id),
            )
        {
            return Ok(BrowserScope {
                project_id,
                conversation_id,
                tab_id: tab.tab_id.clone(),
            });
        }
        self.next_browser_scope(store)
    }

    pub(super) fn apply_browser_host_outcome(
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
                self.sync_browser_viewport(window_id, Some(scope));
                if let Some(msg) = toast_on_success {
                    self.show_toast(store, "success", msg);
                }
            }
            Err(err) => {
                self.sync_browser_viewport(window_id, Some(scope));
                self.show_toast(store, "error", err);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn dispatch_browser_host_op(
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
        let raw_url = store
            .tools()
            .browser()
            .browser_address_input()
            .get_untracked();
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
        let target = store
            .tools()
            .browser()
            .browser_click_target()
            .get_untracked();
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
        let target = store
            .tools()
            .browser()
            .browser_type_target()
            .get_untracked();
        let text = store.tools().browser().browser_type_text().get_untracked();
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

    pub(super) fn active_existing_browser_scope(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Option<BrowserScope> {
        let tabs = store.tools().browser().browser_tabs().get_untracked();
        let active_key = store
            .tools()
            .browser()
            .active_browser_tab_key()
            .get_untracked();
        let tab = tabs
            .iter()
            .find(|t| t.key == active_key)
            .or_else(|| tabs.first())?;
        let project_id = ProjectId::new(&tab.project_id).ok()?;
        let conversation_id = ConversationId::new(&tab.conversation_id).ok()?;
        Some(BrowserScope {
            project_id,
            conversation_id,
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

    pub(super) fn handle_browser_surface_composition(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        preedit: String,
        is_end: bool,
    ) -> Result<(), DesktopError> {
        self.dispatch_browser_surface_input(
            window_id,
            cx,
            context,
            PendingBrowserSurfaceInput::Composition(BrowserSurfaceCompositionInput {
                preedit,
                is_end,
            }),
        )
    }

    pub(super) fn browser_evaluate_console(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        expression: String,
    ) -> Result<(), DesktopError> {
        let trimmed = expression.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !store.tools().browser().browser_available().get_untracked() {
            return Ok(());
        }
        let Some(scope) = self.active_existing_browser_scope(store) else {
            return Ok(());
        };
        store
            .tools()
            .browser()
            .browser_console_input()
            .set(String::new());
        cx.flush_reactive()?;

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let turn_executor = self.harness_read().turn_executor();
            std::thread::spawn(move || {
                let entry = turn_executor
                    .browser_evaluate_console(&scope, &trimmed)
                    .map_err(|err| err.to_string());
                dispatch_ctx
                    .dispatch(TerminalBrowserMsg::BrowserConsoleEvaluated { scope, entry }.into());
            });
            return Ok(());
        }

        let entry = self
            .harness_read()
            .browser_evaluate_console(&scope, &trimmed)
            .map_err(|err| err.to_string());
        self.handle_browser_console_evaluated(window_id, cx, &scope, entry)
    }

    pub(super) fn handle_browser_console_evaluated(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        scope: &BrowserScope,
        entry: Result<lilia_harness::BrowserConsoleLogEntry, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        match entry {
            Ok(_) => {
                self.sync_browser_logs_for_scope(store, scope);
            }
            Err(err) => {
                self.sync_browser_logs_for_scope(store, scope);
                self.show_toast(store, "error", err);
                self.sync_window_toast(window_id, cx)?;
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn dispatch_browser_surface_input(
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
        if !store.tools().browser().browser_available().get_untracked() {
            return Ok(());
        }
        let Some(scope) = self.active_existing_browser_scope(store) else {
            return Ok(());
        };

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            push_coalesced_browser_surface_input(
                &mut self.media.browser_surface_pending,
                scope,
                input,
            );
            if !self.media.browser_surface_in_flight {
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
                PendingBrowserSurfaceInput::Composition(payload) => {
                    guard.browser_host_composition(&scope, payload)
                }
            }
        }
        .map_err(|err| err.to_string());
        self.handle_browser_surface_input_finished(window_id, cx, None, &scope, res)
    }

    pub(super) fn pump_next_browser_surface_input(
        &mut self,
        dispatch_ctx: RuntimeProgramContext<DesktopMessage>,
    ) {
        let Some((scope, input)) = self.media.browser_surface_pending.pop_front() else {
            self.media.browser_surface_in_flight = false;
            return;
        };
        self.media.browser_surface_in_flight = true;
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
                PendingBrowserSurfaceInput::Composition(payload) => {
                    turn_executor.browser_host_composition(&scope, payload)
                }
            }
            .map_err(|err| err.to_string());
            dispatch_ctx
                .dispatch(TerminalBrowserMsg::BrowserSurfaceInputFinished { scope, result }.into());
        });
    }

    pub(in crate::app) fn handle_browser_surface_input_finished(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        scope: &BrowserScope,
        result: Result<BrowserState, String>,
    ) -> Result<(), DesktopError> {
        self.media.browser_surface_in_flight = false;
        let Some(session) = self.windows.get(&window_id) else {
            self.media.browser_surface_pending.clear();
            return Ok(());
        };
        let store = session.store;
        match result {
            Ok(_) => {
                self.sync_browser_viewport(window_id, Some(scope));
            }
            Err(err) => {
                self.media.browser_surface_pending.clear();
                self.sync_browser_viewport(window_id, Some(scope));
                self.show_toast(store, "error", err);
                self.sync_window_toast(window_id, cx)?;
            }
        }
        cx.flush_reactive()?;
        if !self.media.browser_surface_pending.is_empty()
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
                    conversation_id: req.scope.conversation_id.clone(),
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
        self.sync_browser_viewport(window_id, None);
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
        self.sync_browser_viewport(window_id, None);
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

    // === Wave 2 Dual-Pane Terminal Dock, Scrollback/Search/Links & Browser Inspector ===

    pub(super) fn browser_toggle_allow_localhost(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let next = !self.harness_read().browser_is_allow_localhost();
        let actual = self.harness_read().browser_set_allow_localhost(next);
        let async_write = self.dispatch_context_for(window_id, None).is_some();
        self.persistence.update_layout_prefs(
            |prefs| prefs.browser_allow_localhost = actual,
            true,
            async_write,
        );
        store
            .tools()
            .browser()
            .browser_allow_localhost()
            .set(actual);
        let msg = if actual {
            "已允许内置浏览器访问 localhost / 127.0.0.1"
        } else {
            "已禁用内置浏览器访问本地回环地址"
        };
        self.show_toast(store, "info", msg);
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub(super) fn browser_sync_viewport_size(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        width: u32,
        height: u32,
    ) -> Result<(), DesktopError> {
        let clamped_w = width.clamp(320, 2560);
        let clamped_h = height.clamp(240, 1600);
        if self.harness_read().browser_viewport() == (clamped_w, clamped_h) {
            return Ok(());
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_scope = self.active_existing_browser_scope(store);
        let scale_factor = self.ui.window_scale_factor.clamp(1.0, 3.0);
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let turn_executor = self.harness_read().turn_executor();
            std::thread::spawn(move || {
                let (w, h) = turn_executor
                    .browser_set_viewport_with_scale(clamped_w, clamped_h, scale_factor)
                    .unwrap_or((clamped_w, clamped_h));
                let state = active_scope.and_then(|scope| {
                    turn_executor
                        .browser_capture_viewport_if_dirty(&scope)
                        .ok()
                        .flatten()
                });
                dispatch_ctx.dispatch(
                    TerminalBrowserMsg::BrowserViewportSynced {
                        width: w,
                        height: h,
                        state,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let _ =
            self.harness_read()
                .browser_set_viewport_with_scale(clamped_w, clamped_h, scale_factor);
        if let Some(scope) = active_scope {
            let _ = self
                .harness_read()
                .browser_capture_viewport_if_dirty(&scope);
            self.sync_browser_viewport(window_id, Some(&scope));
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn is_browser_panel_visible(&self, window_id: WindowId) -> bool {
        let Some(session) = self.windows.get(&window_id) else {
            return false;
        };
        let active_tab = session.store.shell().active_tab().get_untracked();
        !active_tab.is_full_page()
            && is_dock_pane_open_untracked(session.store, WorkbenchTab::Browser)
    }

    pub(in crate::app) fn trigger_browser_dirty_capture(&self, window_id: WindowId) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let Some(dispatch_ctx) = session.program_context.clone() else {
            return;
        };
        let Some(scope) = self.active_existing_browser_scope(session.store) else {
            return;
        };
        let tab_key = format!(
            "{}:{}:{}",
            scope.project_id.as_str(),
            scope.conversation_id.as_str(),
            scope.tab_id
        );
        let captures = Arc::clone(&self.timers.browser_captures);
        let is_new = captures
            .lock()
            .is_ok_and(|mut tabs| tabs.insert(tab_key.clone()));
        if !is_new {
            return;
        }
        let turn_executor = self.harness_read().turn_executor();
        let slot = browser_texture_slot_for_tab(&tab_key);
        let finish = move |tab_key: &str| {
            if let Ok(mut tabs) = captures.lock() {
                tabs.remove(tab_key);
            }
        };
        std::thread::spawn(move || {
            let _ = turn_executor.browser_start_screencast(&scope);
            if let Ok(Some(frame)) = turn_executor.browser_take_latest_screencast_frame(&scope)
                && let Ok((width, height, rgba)) = decode_browser_image_bytes(&frame.bytes)
            {
                finish(&tab_key);
                dispatch_ctx.dispatch(
                    TerminalBrowserMsg::BrowserScreencastFrameDecoded {
                        tab_key,
                        seq: frame.seq,
                        slot,
                        width,
                        height,
                        rgba,
                    }
                    .into(),
                );
                return;
            }
            let captured = turn_executor.browser_capture_viewport_if_dirty(&scope);
            finish(&tab_key);
            if let Ok(Some(state)) = captured {
                dispatch_ctx.dispatch(
                    TerminalBrowserMsg::BrowserViewportSynced {
                        width: 0,
                        height: 0,
                        state: Some(state),
                    }
                    .into(),
                );
            }
        });
    }

    pub(in crate::app) fn sync_browser_viewport_to_panel_size(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) {
        if !self.is_browser_panel_visible(window_id) {
            return;
        }
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let bounds = session
            .targets
            .mounted_node_id(cx.world(), crate::target_ids::BROWSER_VIEWPORT_SURFACE)
            .and_then(|node| cx.world().layout_box(node))
            .map(|b| (b.width, b.height))
            .filter(|(w, h)| *w >= 100.0 && *h >= 100.0)
            .unwrap_or_else(|| {
                let insp_w = session.store.shell().inspector_width_px().get_untracked() as f32;
                let w = if session.store.shell().active_tab().get_untracked()
                    == WorkbenchTab::Browser
                {
                    self.ui.window_size.0.max(320.0)
                } else {
                    insp_w.max(320.0)
                };
                let h = (self.ui.window_size.1 - 180.0).max(240.0);
                (w, h)
            });
        let w = (bounds.0.round() as u32).clamp(320, 2560);
        let h = (bounds.1.round() as u32).clamp(240, 1600);
        let (cur_w, cur_h) = self.harness_read().browser_viewport();
        if cur_w.abs_diff(w) >= 24 || cur_h.abs_diff(h) >= 24 {
            let _ = self.browser_sync_viewport_size(window_id, cx, context, w, h);
        }
    }

    pub(super) fn sync_browser_logs_for_active_tab(&self, store: Store<WorkbenchStore>) {
        let active_key = store
            .tools()
            .browser()
            .active_browser_tab_key()
            .get_untracked();
        let tabs = store.tools().browser().browser_tabs().get_untracked();
        if let Some(tab) = tabs.iter().find(|t| t.key == active_key)
            && let (Ok(pid), Ok(tid)) = (
                ProjectId::new(&tab.project_id),
                ConversationId::new(&tab.conversation_id),
            )
        {
            let scope = BrowserScope {
                project_id: pid,
                conversation_id: tid,
                tab_id: tab.tab_id.clone(),
            };
            self.sync_browser_logs_for_scope(store, &scope);
        }
    }

    pub(super) fn sync_browser_logs_for_scope(
        &self,
        store: Store<WorkbenchStore>,
        scope: &BrowserScope,
    ) {
        let guard = self.harness_read();
        let console_rows: Vec<BrowserConsoleRow> = guard
            .browser_console_logs(scope, 100)
            .into_iter()
            .map(|entry| BrowserConsoleRow {
                level: entry.level,
                text: entry.text,
                url: entry.url.unwrap_or_default(),
                line: entry.line.map(|v| v as u32),
                timestamp_ms: entry.timestamp_ms,
            })
            .collect();
        let network_rows: Vec<BrowserNetworkRow> = guard
            .browser_network_logs(scope, 100)
            .into_iter()
            .map(|entry| BrowserNetworkRow {
                request_id: entry.request_id,
                method: entry.method,
                url: redact_url_or_raw(&entry.url),
                status: entry.status,
                mime_type: entry.mime_type.unwrap_or_default(),
                failed: entry.failed,
                error_text: entry.error_text.unwrap_or_default(),
                request_headers: entry
                    .request_headers
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
                response_headers: entry
                    .response_headers
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
            })
            .collect();
        if store
            .tools()
            .browser()
            .browser_console_logs()
            .get_untracked()
            != console_rows
        {
            store
                .tools()
                .browser()
                .browser_console_logs()
                .set(console_rows);
        }
        if store
            .tools()
            .browser()
            .browser_network_logs()
            .get_untracked()
            != network_rows
        {
            store
                .tools()
                .browser()
                .browser_network_logs()
                .set(network_rows);
        }
    }
}

pub(super) const MAX_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
pub(super) const MAX_BROWSER_TEXTURE_CACHE: usize = 8;
pub(super) const MAX_PENDING_BROWSER_SURFACE_INPUTS: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PendingBrowserSurfaceInput {
    Pointer(BrowserSurfacePointerInput),
    Wheel(BrowserSurfaceWheelInput),
    Key(BrowserSurfaceKeyInput),
    Text(String),
    Composition(BrowserSurfaceCompositionInput),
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
            (
                PendingBrowserSurfaceInput::Composition(prev),
                PendingBrowserSurfaceInput::Composition(next),
            ) if !next.is_end => {
                *prev = next.clone();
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
pub(in crate::app) struct CachedBrowserTexture {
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

pub(crate) fn decode_browser_image_bytes(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_SNAPSHOT_BYTES {
        return Err(String::from("invalid or oversized browser image frame"));
    }
    let img = image::load_from_memory(bytes)
        .map_err(|err| format!("failed to decode browser image frame: {err}"))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return Err(String::from("browser image frame has zero dimensions"));
    }
    Ok((width, height, rgba.into_raw()))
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

pub(in crate::app) struct DecodedScreencastFrame {
    pub(in crate::app) tab_key: String,
    pub(in crate::app) _seq: u64,
    pub(in crate::app) slot: String,
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
    pub(in crate::app) rgba: Vec<u8>,
}

pub(super) fn redact_url_or_raw(url: &str) -> String {
    lilia_harness::redact_url(url)
}
