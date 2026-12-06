use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use lilia_contracts::{
    BrowserHostDecision, BrowserHostRequest, BrowserHostRequestKind, BrowserOperation, BrowserPage,
    BrowserScope, BrowserTarget,
};
use serde_json::{Value, json};

use crate::backend::{
    BrowserBackend, BrowserBackendOutcome, BrowserError, BrowserMouseButton,
    BrowserPointerEventKind, BrowserSurfaceKeyInput, BrowserSurfacePointerInput,
    BrowserSurfaceWheelInput, map_surface_uv_to_viewport, redact_url,
};
use crate::cdp_ws::CdpConnection;

/// Default viewport width (CSS pixels) for headless Chromium/Edge sessions.
pub const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
/// Default viewport height (CSS pixels) for headless Chromium/Edge sessions.
pub const DEFAULT_VIEWPORT_HEIGHT: u32 = 800;
/// Default per-command CDP timeout.
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 15_000;
/// Maximum startup wait for `DevToolsActivePort`.
const STARTUP_TIMEOUT_MS: u64 = 12_000;
/// Maximum extracted text excerpt length stored per page.
const MAX_TEXT_EXCERPT_CHARS: usize = 4_000;

static PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Configuration for [`CdpBrowserBackend`].
#[derive(Clone, Debug)]
pub struct CdpBrowserConfig {
    pub executable_path: Option<PathBuf>,
    pub headless: bool,
    pub user_data_dir: Option<PathBuf>,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub command_timeout: Duration,
    pub allow_localhost: bool,
}

impl Default for CdpBrowserConfig {
    fn default() -> Self {
        Self {
            executable_path: discover_chromium_executable(),
            headless: true,
            user_data_dir: None,
            viewport_width: DEFAULT_VIEWPORT_WIDTH,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            command_timeout: Duration::from_millis(DEFAULT_COMMAND_TIMEOUT_MS),
            allow_localhost: false,
        }
    }
}

impl CdpBrowserConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_executable_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable_path = Some(path.into());
        self
    }

    pub fn with_headless(mut self, headless: bool) -> Self {
        self.headless = headless;
        self
    }

    pub fn with_user_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.user_data_dir = Some(dir.into());
        self
    }

    pub fn with_viewport(mut self, width: u32, height: u32) -> Self {
        self.viewport_width = width.clamp(320, 3840);
        self.viewport_height = height.clamp(240, 2160);
        self
    }

    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout.max(Duration::from_millis(500));
        self
    }

    /// Explicitly opts in to navigating to local dev servers (`localhost`, `127.0.0.1`, `[::1]`).
    /// Cloud metadata (`169.254.169.254`), private LAN IPs, and non-`127.0.0.1` loopback addresses
    /// remain blocked even when enabled.
    pub fn with_allow_localhost(mut self, allow: bool) -> Self {
        self.allow_localhost = allow;
        self
    }
}

/// Auto-discovers a local Microsoft Edge, Google Chrome, or Chromium executable.
pub fn discover_chromium_executable() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("LILIA_BROWSER_BIN") {
        let path = PathBuf::from(explicit.trim());
        if !explicit.trim().is_empty() && path.is_file() {
            return Some(path);
        }
    }

    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        for env_key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
            if let Ok(root) = std::env::var(env_key) {
                let base = PathBuf::from(root);
                candidates.push(base.join("Microsoft\\Edge\\Application\\msedge.exe"));
                candidates.push(base.join("Google\\Chrome\\Application\\chrome.exe"));
                candidates.push(base.join("Chromium\\Application\\chrome.exe"));
            }
        }
        for path in candidates {
            if path.is_file() {
                return Some(path);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for raw in [
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ] {
            let path = PathBuf::from(raw);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(path_env) = std::env::var("PATH") {
            for bin in [
                "microsoft-edge",
                "microsoft-edge-stable",
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
            ] {
                for dir in std::env::split_paths(&path_env) {
                    let candidate = dir.join(bin);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }

    None
}

struct RunningBrowser {
    child: Child,
    conn: CdpConnection,
    owned_profile_dir: Option<PathBuf>,
    #[cfg(windows)]
    job_handle: *mut core::ffi::c_void,
}

#[cfg(windows)]
unsafe impl Send for RunningBrowser {}

impl RunningBrowser {
    fn shutdown(&mut self) {
        let _ = self
            .conn
            .send_command(None, "Browser.close", json!({}), Duration::from_secs(2));
        let deadline = Instant::now() + Duration::from_millis(800);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        #[cfg(windows)]
        if !self.job_handle.is_null() {
            win_job::terminate_and_close(self.job_handle);
            self.job_handle = std::ptr::null_mut();
        }
        if let Some(dir) = self.owned_profile_dir.take() {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

impl Drop for RunningBrowser {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Default)]
struct PendingHostAction {
    download_url: Option<String>,
    upload_target_id: Option<String>,
    new_window_url: Option<String>,
}

struct CdpTab {
    target_id: String,
    session_id: String,
    text_excerpt: Option<String>,
    pending_host: PendingHostAction,
}

#[derive(Default)]
struct BackendState {
    browser: Option<RunningBrowser>,
    tabs: BTreeMap<BrowserScope, CdpTab>,
    last_urls: BTreeMap<BrowserScope, String>,
}

/// Real production [`BrowserBackend`] driving local Microsoft Edge / Google Chrome / Chromium
/// over the Chromium DevTools Protocol (CDP) on loopback.
///
/// The browser process is lazily started on first `open_scope` and cleanly shut down on `Drop`.
pub struct CdpBrowserBackend {
    config: CdpBrowserConfig,
    headless: AtomicBool,
    state: Mutex<BackendState>,
}

impl CdpBrowserBackend {
    pub fn new(config: CdpBrowserConfig) -> Self {
        let headless = AtomicBool::new(config.headless);
        Self {
            config,
            headless,
            state: Mutex::new(BackendState::default()),
        }
    }

    /// Creates a [`CdpBrowserBackend`] if a local Edge/Chrome/Chromium executable is found.
    pub fn auto_detect() -> Option<Self> {
        Self::auto_detect_with_user_data_dir(None)
    }

    /// Creates a [`CdpBrowserBackend`] with an optional persistent `user_data_dir` profile if a
    /// local Edge/Chrome/Chromium executable is found (always defaulting to `headless: true`).
    pub fn auto_detect_with_user_data_dir(user_data_dir: Option<PathBuf>) -> Option<Self> {
        let mut config = CdpBrowserConfig::default();
        config.executable_path.as_ref()?;
        config.user_data_dir = user_data_dir;
        Some(Self::new(config))
    }

    /// Returns a snapshot of this backend's effective configuration (including live headless state).
    pub fn config(&self) -> CdpBrowserConfig {
        let mut cfg = self.config.clone();
        cfg.headless = self.headless.load(Ordering::Acquire);
        cfg
    }

    /// Explicitly shuts down the managed headless browser process and all open CDP tabs.
    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.tabs.clear();
            guard.last_urls.clear();
            if let Some(mut browser) = guard.browser.take() {
                browser.shutdown();
            }
        }
    }

    fn reset_browser_after_failure_locked(guard: &mut BackendState) {
        if let Some(mut old) = guard.browser.take() {
            old.shutdown();
        }
        guard.tabs.clear();
    }

    fn ensure_tab_session_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
    ) -> Result<String, BrowserError> {
        self.ensure_browser_locked(guard)?;
        if let Some(tab) = guard.tabs.get(scope) {
            return Ok(tab.session_id.clone());
        }
        if let Some(last_url) = guard.last_urls.get(scope).cloned() {
            self.open_tab_locked(guard, scope, &last_url)?;
            if let Some(tab) = guard.tabs.get(scope) {
                return Ok(tab.session_id.clone());
            }
        }
        Err(BrowserError::ScopeNotFound {
            scope: scope.clone(),
        })
    }

    fn resolved_executable(&self) -> Result<PathBuf, BrowserError> {
        let Some(path) = self.config.executable_path.as_ref() else {
            return Err(BrowserError::Unavailable(
                "no Microsoft Edge, Google Chrome, or Chromium executable was found".to_owned(),
            ));
        };
        if !path.is_file() {
            return Err(BrowserError::Unavailable(format!(
                "configured browser executable does not exist: {}",
                path.display()
            )));
        }
        Ok(path.clone())
    }

    fn ensure_browser_locked<'a>(
        &self,
        guard: &'a mut BackendState,
    ) -> Result<&'a mut RunningBrowser, BrowserError> {
        let needs_restart = match guard.browser.as_mut() {
            Some(running) => matches!(running.child.try_wait(), Ok(Some(_))),
            None => true,
        };
        if needs_restart {
            if let Some(mut old) = guard.browser.take() {
                old.shutdown();
            }
            guard.tabs.clear();
            let exe = self.resolved_executable()?;
            let effective_config = self.config();
            let running = spawn_cdp_browser(&exe, &effective_config)?;
            guard.browser = Some(running);
        }
        Ok(guard.browser.as_mut().expect("browser initialized above"))
    }

    fn open_tab_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        initial_url: &str,
    ) -> Result<BrowserPage, BrowserError> {
        let viewport_w = self.config.viewport_width;
        let viewport_h = self.config.viewport_height;
        let timeout = self.config.command_timeout;

        let browser = self.ensure_browser_locked(guard)?;
        let created = browser.conn.send_command(
            None,
            "Target.createTarget",
            json!({ "url": "about:blank" }),
            timeout,
        )?;
        let target_id = created
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BrowserError::BackendFailure("Target.createTarget omitted `targetId`".into())
            })?
            .to_owned();

        let attached = browser.conn.send_command(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            timeout,
        )?;
        let session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BrowserError::BackendFailure("Target.attachToTarget omitted `sessionId`".into())
            })?
            .to_owned();

        let _ = browser
            .conn
            .send_command(Some(&session_id), "Page.enable", json!({}), timeout)?;
        let _ =
            browser
                .conn
                .send_command(Some(&session_id), "Runtime.enable", json!({}), timeout)?;
        let _ = browser
            .conn
            .send_command(Some(&session_id), "DOM.enable", json!({}), timeout)?;
        let _ = browser.conn.send_command(
            Some(&session_id),
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": viewport_w,
                "height": viewport_h,
                "deviceScaleFactor": 1,
                "mobile": false
            }),
            timeout,
        );

        if initial_url != "about:blank" {
            navigate_session(&mut browser.conn, &session_id, initial_url, timeout)?;
        }

        let (page, excerpt) = inspect_page(&mut browser.conn, &session_id, timeout)?;
        let recorded_url = if page.url.trim().is_empty() {
            initial_url.to_owned()
        } else {
            page.url.clone()
        };
        guard.last_urls.insert(scope.clone(), recorded_url);
        guard.tabs.insert(
            scope.clone(),
            CdpTab {
                target_id,
                session_id,
                text_excerpt: excerpt,
                pending_host: PendingHostAction::default(),
            },
        );
        Ok(page)
    }
}

impl BrowserBackend for CdpBrowserBackend {
    fn backend_name(&self) -> &'static str {
        "chromium-cdp"
    }

    fn is_available(&self) -> bool {
        self.config
            .executable_path
            .as_ref()
            .is_some_and(|p| p.is_file())
    }

    fn open_scope(&self, scope: &BrowserScope) -> Result<BrowserPage, BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        if let Some(existing_sid) = guard.tabs.get(scope).map(|t| t.session_id.clone()) {
            let timeout = self.config.command_timeout;
            let browser = self.ensure_browser_locked(&mut guard)?;
            let (page, excerpt) = inspect_page(&mut browser.conn, &existing_sid, timeout)?;
            if let Some(tab) = guard.tabs.get_mut(scope) {
                tab.text_excerpt = excerpt;
            }
            return Ok(page);
        }
        self.open_tab_locked(&mut guard, scope, "about:blank")
    }

    fn execute(
        &self,
        scope: &BrowserScope,
        op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let res = self.execute_locked(&mut guard, scope, op);
        if let Err(BrowserError::BackendFailure(_)) = &res {
            Self::reset_browser_after_failure_locked(&mut guard);
            if guard.last_urls.contains_key(scope) {
                let retry = self.execute_locked(&mut guard, scope, op);
                if let Err(BrowserError::BackendFailure(_)) = &retry {
                    Self::reset_browser_after_failure_locked(&mut guard);
                }
                return retry;
            }
        }
        res
    }

    fn press_key(
        &self,
        scope: &BrowserScope,
        key: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(BrowserError::InvalidInput(
                "browser key name must not be empty".to_owned(),
            ));
        }
        self.run_with_recovery(scope, |guard| self.press_key_locked(guard, scope, trimmed))
    }

    fn dispatch_surface_pointer(
        &self,
        scope: &BrowserScope,
        input: &BrowserSurfacePointerInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let _ = map_surface_uv_to_viewport(
            input.u,
            input.v,
            self.config.viewport_width,
            self.config.viewport_height,
        )?;
        self.run_with_recovery(scope, |guard| {
            self.dispatch_surface_pointer_locked(guard, scope, input)
        })
    }

    fn dispatch_surface_wheel(
        &self,
        scope: &BrowserScope,
        input: &BrowserSurfaceWheelInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let _ = map_surface_uv_to_viewport(
            input.u,
            input.v,
            self.config.viewport_width,
            self.config.viewport_height,
        )?;
        if !input.delta_x.is_finite() || !input.delta_y.is_finite() {
            return Err(BrowserError::InvalidInput(
                "browser surface wheel deltas must be finite".to_owned(),
            ));
        }
        self.run_with_recovery(scope, |guard| {
            self.dispatch_surface_wheel_locked(guard, scope, input)
        })
    }

    fn dispatch_surface_key(
        &self,
        scope: &BrowserScope,
        input: &BrowserSurfaceKeyInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        if input.key.trim().is_empty() {
            return Err(BrowserError::InvalidInput(
                "browser surface key must not be empty".to_owned(),
            ));
        }
        self.run_with_recovery(scope, |guard| {
            self.dispatch_surface_key_locked(guard, scope, input)
        })
    }

    fn dispatch_surface_text(
        &self,
        scope: &BrowserScope,
        text: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        if text.is_empty() {
            return Err(BrowserError::InvalidInput(
                "browser surface text must not be empty".to_owned(),
            ));
        }
        self.run_with_recovery(scope, |guard| {
            self.dispatch_surface_text_locked(guard, scope, text)
        })
    }

    fn page_text_excerpt(&self, scope: &BrowserScope) -> Option<String> {
        let guard = self.state.lock().ok()?;
        guard.tabs.get(scope)?.text_excerpt.clone()
    }

    fn apply_host_decision(
        &self,
        request: &BrowserHostRequest,
        decision: &BrowserHostDecision,
    ) -> Result<Option<BrowserPage>, BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let timeout = self.config.command_timeout;

        let (session_id, pending) =
            {
                let tab = guard.tabs.get_mut(&request.scope).ok_or_else(|| {
                    BrowserError::ScopeNotFound {
                        scope: request.scope.clone(),
                    }
                })?;
                let taken = std::mem::take(&mut tab.pending_host);
                (tab.session_id.clone(), taken)
            };

        match decision {
            BrowserHostDecision::Reject => Ok(None),
            BrowserHostDecision::Download { path } => {
                let url = pending.download_url.ok_or_else(|| {
                    BrowserError::BackendFailure(
                        "no pending download URL associated with host request".to_owned(),
                    )
                })?;
                validate_navigation_url_with_policy(&url, self.config.allow_localhost)?;
                let browser = self.ensure_browser_locked(&mut guard)?;
                let bytes = fetch_bytes_in_session(&mut browser.conn, &session_id, &url, timeout)?;
                let target_path = PathBuf::from(path);
                if let Some(parent) = target_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&target_path, &bytes)?;
                Ok(None)
            }
            BrowserHostDecision::Upload { paths } => {
                let target_id = pending.upload_target_id.ok_or_else(|| {
                    BrowserError::BackendFailure(
                        "no pending file input target associated with host request".to_owned(),
                    )
                })?;
                let browser = self.ensure_browser_locked(&mut guard)?;
                set_file_input_files(&mut browser.conn, &session_id, &target_id, paths, timeout)?;
                Ok(None)
            }
            BrowserHostDecision::NewWindow { target_scope } => {
                let url = pending
                    .new_window_url
                    .or_else(|| match &request.kind {
                        BrowserHostRequestKind::NewWindow { url } => Some(url.clone()),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        BrowserError::BackendFailure(
                            "no pending new-window URL associated with host request".to_owned(),
                        )
                    })?;
                validate_navigation_url_with_policy(&url, self.config.allow_localhost)?;
                let page = self.open_tab_locked(&mut guard, target_scope, &url)?;
                Ok(Some(page))
            }
        }
    }

    fn close_scope(&self, scope: &BrowserScope) -> Result<(), BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        guard.last_urls.remove(scope);
        let Some(tab) = guard.tabs.remove(scope) else {
            return Ok(());
        };
        if let Some(browser) = guard.browser.as_mut() {
            let _ = browser.conn.send_command(
                None,
                "Target.closeTarget",
                json!({ "targetId": tab.target_id }),
                Duration::from_secs(3),
            );
        }
        Ok(())
    }

    fn set_headless(&self, headless: bool) -> Result<bool, BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let prev = self.headless.load(Ordering::Acquire);
        if prev == headless {
            return Ok(prev);
        }
        self.headless.store(headless, Ordering::Release);

        if guard.browser.is_some() {
            let reopen: Vec<(BrowserScope, String)> = guard
                .tabs
                .keys()
                .map(|scope| {
                    let url = guard
                        .last_urls
                        .get(scope)
                        .cloned()
                        .unwrap_or_else(|| "about:blank".to_owned());
                    (scope.clone(), url)
                })
                .collect();
            if let Some(mut old) = guard.browser.take() {
                old.shutdown();
            }
            guard.tabs.clear();

            for (scope, url) in reopen {
                if let Err(err) = self.open_tab_locked(&mut guard, &scope, &url) {
                    self.headless.store(prev, Ordering::Release);
                    Self::reset_browser_after_failure_locked(&mut guard);
                    return Err(err);
                }
            }
        }
        Ok(headless)
    }

    fn is_headless(&self) -> bool {
        self.headless.load(Ordering::Acquire)
    }

    fn shutdown(&self) {
        CdpBrowserBackend::shutdown(self);
    }
}

impl CdpBrowserBackend {
    fn run_with_recovery<F>(
        &self,
        scope: &BrowserScope,
        mut op: F,
    ) -> Result<BrowserBackendOutcome, BrowserError>
    where
        F: FnMut(&mut BackendState) -> Result<BrowserBackendOutcome, BrowserError>,
    {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let res = op(&mut guard);
        if let Err(BrowserError::BackendFailure(_)) = &res {
            Self::reset_browser_after_failure_locked(&mut guard);
            if guard.last_urls.contains_key(scope) {
                let retry = op(&mut guard);
                if let Err(BrowserError::BackendFailure(_)) = &retry {
                    Self::reset_browser_after_failure_locked(&mut guard);
                }
                return retry;
            }
        }
        res
    }

    fn refresh_surface_outcome_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        session_id: &str,
        timeout: Duration,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let (mut page, excerpt, screenshot_bytes) = {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            let (page, excerpt) = inspect_page(conn, session_id, timeout)?;
            let screenshot_bytes = capture_surface_screenshot(conn, session_id, timeout)?;
            (page, excerpt, screenshot_bytes)
        };
        page.screenshot_bytes = Some(screenshot_bytes);
        if !page.url.trim().is_empty() {
            guard.last_urls.insert(scope.clone(), page.url.clone());
        }
        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.text_excerpt = excerpt;
        }
        Ok(BrowserBackendOutcome::new(page))
    }

    fn dispatch_surface_pointer_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        input: &BrowserSurfacePointerInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;
        let (x, y) = map_surface_uv_to_viewport(
            input.u,
            input.v,
            self.config.viewport_width,
            self.config.viewport_height,
        )?;
        let button_str = match input.button {
            BrowserMouseButton::Left => "left",
            BrowserMouseButton::Middle => "middle",
            BrowserMouseButton::Right => "right",
        };
        let click_count = input.click_count.max(1);
        {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            match input.kind {
                BrowserPointerEventKind::Move => {
                    conn.send_command(
                        Some(&session_id),
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseMoved",
                            "x": x,
                            "y": y,
                            "pointerType": "mouse"
                        }),
                        timeout,
                    )?;
                }
                BrowserPointerEventKind::Down => {
                    conn.send_command(
                        Some(&session_id),
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseMoved", "x": x, "y": y }),
                        timeout,
                    )?;
                    conn.send_command(
                        Some(&session_id),
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mousePressed",
                            "x": x,
                            "y": y,
                            "button": button_str,
                            "clickCount": click_count,
                        }),
                        timeout,
                    )?;
                }
                BrowserPointerEventKind::Up => {
                    let _ = conn.drain_events();
                    let prev_url = eval_json(conn, &session_id, "location.href", timeout)?
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    conn.send_command(
                        Some(&session_id),
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseReleased",
                            "x": x,
                            "y": y,
                            "button": button_str,
                            "clickCount": click_count,
                        }),
                        timeout,
                    )?;
                    let _ = conn.wait_for_event(
                        &session_id,
                        "Page.loadEventFired",
                        Duration::from_millis(250),
                    );
                    let cur_url = eval_json(conn, &session_id, "location.href", timeout)?
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    if cur_url != prev_url {
                        wait_for_page_ready(conn, &session_id, timeout)?;
                    }
                }
            }
        }
        self.refresh_surface_outcome_locked(guard, scope, &session_id, timeout)
    }

    fn dispatch_surface_wheel_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        input: &BrowserSurfaceWheelInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;
        let (x, y) = map_surface_uv_to_viewport(
            input.u,
            input.v,
            self.config.viewport_width,
            self.config.viewport_height,
        )?;
        {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            conn.send_command(
                Some(&session_id),
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseWheel",
                    "x": x,
                    "y": y,
                    "deltaX": f64::from(input.delta_x),
                    "deltaY": f64::from(input.delta_y),
                }),
                timeout,
            )?;
        }
        self.refresh_surface_outcome_locked(guard, scope, &session_id, timeout)
    }

    fn dispatch_surface_key_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        input: &BrowserSurfaceKeyInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;
        let key = input.key.trim();
        let modifiers = cdp_key_modifiers(input.alt, input.ctrl, input.meta, input.shift);
        {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            let _ = conn.drain_events();
            dispatch_key_press_with_modifiers(conn, &session_id, key, modifiers, timeout)?;
            if key == "Enter" {
                let _ = conn.wait_for_event(
                    &session_id,
                    "Page.loadEventFired",
                    Duration::from_millis(250),
                );
            }
        }
        self.refresh_surface_outcome_locked(guard, scope, &session_id, timeout)
    }

    fn dispatch_surface_text_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        text: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;
        {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            conn.send_command(
                Some(&session_id),
                "Input.insertText",
                json!({ "text": text }),
                timeout,
            )?;
        }
        self.refresh_surface_outcome_locked(guard, scope, &session_id, timeout)
    }

    fn press_key_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        key: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;
        let (page, excerpt) = {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            let _ = conn.drain_events();
            dispatch_key_press(conn, &session_id, key, timeout)?;
            let _ = conn.wait_for_event(
                &session_id,
                "Page.loadEventFired",
                Duration::from_millis(300),
            );
            inspect_page(conn, &session_id, timeout)?
        };
        if !page.url.trim().is_empty() {
            guard.last_urls.insert(scope.clone(), page.url.clone());
        }
        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.text_excerpt = excerpt;
        }
        Ok(BrowserBackendOutcome::new(page))
    }

    fn execute_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;

        let mut host_requests = Vec::new();
        let mut new_pending = PendingHostAction::default();
        let mut screenshot_bytes: Option<Vec<u8>> = None;

        {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;

            match op {
                BrowserOperation::Observe => {}
                BrowserOperation::Navigate { url } => {
                    validate_navigation_url_with_policy(url, self.config.allow_localhost)?;
                    navigate_session(conn, &session_id, url, timeout)?;
                }
                BrowserOperation::Back => {
                    navigate_history_delta(conn, &session_id, -1, timeout)?;
                }
                BrowserOperation::Forward => {
                    navigate_history_delta(conn, &session_id, 1, timeout)?;
                }
                BrowserOperation::Reload => {
                    let _ = conn.drain_events();
                    conn.send_command(
                        Some(&session_id),
                        "Page.reload",
                        json!({ "ignoreCache": false }),
                        timeout,
                    )?;
                    wait_for_page_ready(conn, &session_id, timeout)?;
                }
                BrowserOperation::Click { target } => {
                    let info = inspect_click_target(conn, &session_id, target, timeout)?;
                    if !info.found {
                        return Err(BrowserError::InvalidInput(format!(
                            "browser target `{target}` was not found on the current page"
                        )));
                    }
                    if let Some((suggested, dl_url)) = info.download {
                        host_requests.push(BrowserHostRequestKind::Download {
                            suggested_filename: suggested,
                        });
                        new_pending.download_url = Some(dl_url);
                    } else if let Some(multiple) = info.upload_multiple {
                        host_requests.push(BrowserHostRequestKind::Upload { multiple });
                        new_pending.upload_target_id = Some(target.clone());
                    } else if let Some(popup_url) = info.new_window_url {
                        host_requests.push(BrowserHostRequestKind::NewWindow {
                            url: popup_url.clone(),
                        });
                        new_pending.new_window_url = Some(popup_url);
                    } else {
                        let _ = conn.drain_events();
                        let prev_url = eval_json(conn, &session_id, "location.href", timeout)?
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        dispatch_mouse_click(conn, &session_id, info.cx, info.cy, timeout)?;
                        let _ = conn.wait_for_event(
                            &session_id,
                            "Page.loadEventFired",
                            Duration::from_millis(400),
                        );
                        let cur_url = eval_json(conn, &session_id, "location.href", timeout)?
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        if cur_url != prev_url {
                            wait_for_page_ready(conn, &session_id, timeout)?;
                        }
                    }
                }
                BrowserOperation::Type { target, text } => {
                    let focused = focus_target_for_typing(conn, &session_id, target, timeout)?;
                    if !focused {
                        return Err(BrowserError::InvalidInput(format!(
                            "browser input target `{target}` was not found on the current page"
                        )));
                    }
                    conn.send_command(
                        Some(&session_id),
                        "Input.insertText",
                        json!({ "text": text }),
                        timeout,
                    )?;
                    let _ = eval_json(
                        conn,
                        &session_id,
                        r#"(() => {
                            const el = document.activeElement;
                            if (el) {
                                el.dispatchEvent(new Event('input', { bubbles: true }));
                                el.dispatchEvent(new Event('change', { bubbles: true }));
                            }
                            return true;
                        })()"#,
                        timeout,
                    );
                }
                BrowserOperation::Scroll { x, y } => {
                    let expr =
                        format!("(window.scrollBy({x}, {y}), [window.scrollX, window.scrollY])");
                    let _ = eval_json(conn, &session_id, &expr, timeout)?;
                }
                BrowserOperation::Screenshot => {
                    screenshot_bytes =
                        Some(capture_surface_screenshot(conn, &session_id, timeout)?);
                }
            }
        }

        let (mut page, excerpt) = {
            let browser = self.ensure_browser_locked(guard)?;
            inspect_page(&mut browser.conn, &session_id, timeout)?
        };
        page.screenshot_bytes = screenshot_bytes;
        if !page.url.trim().is_empty() {
            guard.last_urls.insert(scope.clone(), page.url.clone());
        }

        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.text_excerpt = excerpt;
            if !host_requests.is_empty() {
                tab.pending_host = new_pending;
            }
        }

        Ok(BrowserBackendOutcome::with_host_requests(
            page,
            host_requests,
        ))
    }
}

fn spawn_cdp_browser(
    exe: &Path,
    config: &CdpBrowserConfig,
) -> Result<RunningBrowser, BrowserError> {
    let (profile_dir, owned_profile_dir) = match &config.user_data_dir {
        Some(dir) => {
            fs::create_dir_all(dir)?;
            (dir.clone(), None)
        }
        None => {
            let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("lilia-cdp-profile-{}-{seq}", std::process::id()));
            fs::create_dir_all(&dir)?;
            (dir.clone(), Some(dir))
        }
    };

    let port_file = profile_dir.join("DevToolsActivePort");
    let _ = fs::remove_file(&port_file);

    let mut cmd = Command::new(exe);
    if config.headless {
        cmd.arg("--headless=new");
    } else {
        cmd.arg(format!(
            "--window-size={},{}",
            config.viewport_width, config.viewport_height
        ));
    }
    cmd.arg("--remote-debugging-port=0")
        .arg("--remote-debugging-address=127.0.0.1")
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-gpu")
        .arg("--disable-extensions")
        .arg("--disable-background-networking")
        .arg("--disable-sync")
        .arg("--disable-component-update")
        .arg("--metrics-recording-only")
        .arg("--disable-dev-shm-usage");
    if config.headless {
        cmd.arg("--mute-audio");
    }
    cmd.arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    if config.headless {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|err| {
        if let Some(dir) = &owned_profile_dir {
            let _ = fs::remove_dir_all(dir);
        }
        BrowserError::BackendFailure(format!(
            "failed spawning browser `{}`: {err}",
            exe.display()
        ))
    })?;

    #[cfg(windows)]
    let job_handle = win_job::attach_process_to_kill_on_close_job(&child);

    let deadline = Instant::now() + Duration::from_millis(STARTUP_TIMEOUT_MS);
    let (port, ws_path) = loop {
        if let Ok(Some(status)) = child.try_wait() {
            if let Some(dir) = &owned_profile_dir {
                let _ = fs::remove_dir_all(dir);
            }
            return Err(BrowserError::BackendFailure(format!(
                "browser process exited early during startup with status {status}"
            )));
        }
        if let Ok(content) = fs::read_to_string(&port_file) {
            let mut lines = content.lines().map(str::trim).filter(|l| !l.is_empty());
            if let (Some(port_str), Some(path)) = (lines.next(), lines.next())
                && let Ok(port) = port_str.parse::<u16>()
            {
                break (port, path.to_owned());
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            #[cfg(windows)]
            if !job_handle.is_null() {
                win_job::terminate_and_close(job_handle);
            }
            if let Some(dir) = &owned_profile_dir {
                let _ = fs::remove_dir_all(dir);
            }
            return Err(BrowserError::BackendFailure(
                "timed out waiting for Chromium DevToolsActivePort".to_owned(),
            ));
        }
        std::thread::sleep(Duration::from_millis(40));
    };

    let conn = match CdpConnection::connect("127.0.0.1", port, &ws_path, config.command_timeout) {
        Ok(c) => c,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            #[cfg(windows)]
            if !job_handle.is_null() {
                win_job::terminate_and_close(job_handle);
            }
            if let Some(dir) = &owned_profile_dir {
                let _ = fs::remove_dir_all(dir);
            }
            return Err(err);
        }
    };

    Ok(RunningBrowser {
        child,
        conn,
        owned_profile_dir,
        #[cfg(windows)]
        job_handle,
    })
}

#[cfg(windows)]
mod win_job {
    use core::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr::null_mut;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn TerminateJobObject(h_job: *mut c_void, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub fn attach_process_to_kill_on_close_job(child: &Child) -> *mut c_void {
        let job = unsafe { CreateJobObjectW(null_mut(), null_mut()) };
        if job.is_null() {
            return null_mut();
        }
        let mut info: JobObjectExtendedLimitInformation = unsafe { zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            unsafe {
                CloseHandle(job);
            }
            return null_mut();
        }
        let proc_handle = child.as_raw_handle().cast::<c_void>();
        if unsafe { AssignProcessToJobObject(job, proc_handle) } == 0 {
            unsafe {
                CloseHandle(job);
            }
            return null_mut();
        }
        job
    }

    pub fn terminate_and_close(job: *mut c_void) {
        if !job.is_null() {
            unsafe {
                TerminateJobObject(job, 1);
                CloseHandle(job);
            }
        }
    }
}

/// Validates a browser navigation URL with strict default SSRF protection (blocking cloud
/// metadata, private LAN ranges, and loopback addresses).
pub fn validate_navigation_url(url: &str) -> Result<(), BrowserError> {
    validate_navigation_url_with_policy(url, false)
}

/// Validates a browser navigation URL with SSRF protection, optionally permitting explicit
/// localhost dev servers (`localhost`, `127.0.0.1`, `[::1]`) when `allow_localhost` is `true`.
pub fn validate_navigation_url_with_policy(
    url: &str,
    allow_localhost: bool,
) -> Result<(), BrowserError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(BrowserError::InvalidInput(
            "navigation url must not be empty".to_owned(),
        ));
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(());
    }
    let lower = trimmed.to_ascii_lowercase();
    let (default_port, after_scheme) = if let Some(rest) = lower.strip_prefix("http://") {
        (
            80u16,
            &trimmed[7..trimmed.len() - (lower.len() - 7 - rest.len())],
        )
    } else if let Some(rest) = lower.strip_prefix("https://") {
        (
            443u16,
            &trimmed[8..trimmed.len() - (lower.len() - 8 - rest.len())],
        )
    } else {
        return Err(BrowserError::InvalidInput(format!(
            "unsupported navigation URL scheme (only http://, https://, and about:blank are allowed): {}",
            redact_url(trimmed)
        )));
    };

    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty() {
        return Err(BrowserError::InvalidInput(
            "navigation url must include a host".to_owned(),
        ));
    }
    let host_port = if let Some((_, hp)) = authority.rsplit_once('@') {
        hp
    } else {
        authority
    };
    let (host, port) = split_host_port(host_port, default_port)?;
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower.is_empty() {
        return Err(BrowserError::InvalidInput(
            "navigation url host must not be empty".to_owned(),
        ));
    }

    if host_lower == "metadata.google.internal"
        || host_lower.ends_with(".internal")
        || host_lower.ends_with(".local")
    {
        return Err(BrowserError::InvalidInput(format!(
            "SSRF protection blocked internal navigation host `{}`",
            redact_url(trimmed)
        )));
    }

    let is_localhost_name = host_lower == "localhost" || host_lower.ends_with(".localhost");
    if is_localhost_name {
        if allow_localhost && host_lower == "localhost" {
            return Ok(());
        }
        return Err(BrowserError::InvalidInput(format!(
            "SSRF protection blocked loopback navigation host `{}`",
            redact_url(trimmed)
        )));
    }

    if let Some(ip) = parse_ip_or_obfuscated_ipv4(&host_lower) {
        check_browser_ip_allowed(&ip, allow_localhost, trimmed)?;
        return Ok(());
    }

    // Best-effort DNS resolution check: if hostname resolves to metadata/private/loopback IPv4 or
    // ::1/fe80:: IPv6, reject. (Skip fc00::/7 ULA on DNS results to avoid false positives from
    // local TUN/Fake-IP DNS proxies, while still blocking fc00::/7 IP literals above.)
    if let Ok(addrs) = (host_lower.as_str(), port).to_socket_addrs() {
        for addr in addrs {
            let ip = addr.ip();
            if let IpAddr::V6(v6) = ip
                && v6.to_ipv4_mapped().is_none()
                && (v6.segments()[0] & 0xfe00) == 0xfc00
            {
                continue;
            }
            check_browser_ip_allowed(&ip, allow_localhost, trimmed)?;
        }
    }

    Ok(())
}

fn split_host_port(host_port: &str, default_port: u16) -> Result<(&str, u16), BrowserError> {
    if host_port.starts_with('[') {
        let Some(close) = host_port.find(']') else {
            return Err(BrowserError::InvalidInput(
                "unclosed IPv6 host bracket in navigation URL".to_owned(),
            ));
        };
        let host = &host_port[1..close];
        let rest = &host_port[close + 1..];
        if rest.is_empty() {
            return Ok((host, default_port));
        }
        let Some(port_str) = rest.strip_prefix(':') else {
            return Err(BrowserError::InvalidInput(
                "invalid IPv6 authority in navigation URL".to_owned(),
            ));
        };
        let port = port_str
            .parse::<u16>()
            .map_err(|_| BrowserError::InvalidInput("invalid port in navigation URL".to_owned()))?;
        return Ok((host, port));
    }
    if let Some((h, p)) = host_port.rsplit_once(':')
        && !h.contains(':')
    {
        let port = p
            .parse::<u16>()
            .map_err(|_| BrowserError::InvalidInput("invalid port in navigation URL".to_owned()))?;
        return Ok((h, port));
    }
    Ok((host_port, default_port))
}

fn parse_ip_or_obfuscated_ipv4(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }
    // Single-integer IPv4 (decimal `2852039166` or hex `0xa9fea9fe` or octal `025177524776`).
    if let Some(val) = parse_ip_number(host)
        && let Ok(v32) = u32::try_from(val)
    {
        return Some(IpAddr::V4(Ipv4Addr::from(v32)));
    }
    // Dotted IPv4 with hex/octal octets (e.g. `0177.0.0.1` or `0x7f.0.0.1`).
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() == 4
        && let (Some(a), Some(b), Some(c), Some(d)) = (
            parse_ip_number(parts[0]).and_then(|v| u8::try_from(v).ok()),
            parse_ip_number(parts[1]).and_then(|v| u8::try_from(v).ok()),
            parse_ip_number(parts[2]).and_then(|v| u8::try_from(v).ok()),
            parse_ip_number(parts[3]).and_then(|v| u8::try_from(v).ok()),
        )
    {
        return Some(IpAddr::V4(Ipv4Addr::new(a, b, c, d)));
    }
    None
}

fn parse_ip_number(token: &str) -> Option<u64> {
    if token.is_empty() {
        return None;
    }
    if let Some(hex) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    {
        if hex.is_empty() {
            return None;
        }
        return u64::from_str_radix(hex, 16).ok();
    }
    if token.len() > 1
        && token.starts_with('0')
        && token.bytes().all(|b| (b'0'..=b'7').contains(&b))
    {
        return u64::from_str_radix(&token[1..], 8).ok();
    }
    if token.bytes().all(|b| b.is_ascii_digit()) {
        return token.parse::<u64>().ok();
    }
    None
}

fn check_browser_ip_allowed(
    ip: &IpAddr,
    allow_localhost: bool,
    raw_url: &str,
) -> Result<(), BrowserError> {
    match ip {
        IpAddr::V4(v4) => check_browser_ipv4_allowed(*v4, allow_localhost, raw_url),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return check_browser_ipv4_allowed(mapped, allow_localhost, raw_url);
            }
            let segs = v6.segments();
            if *v6 == Ipv6Addr::LOCALHOST {
                if allow_localhost {
                    return Ok(());
                }
                return Err(BrowserError::InvalidInput(format!(
                    "SSRF protection blocked loopback IPv6 `{}`",
                    redact_url(raw_url)
                )));
            }
            if v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xffc0) == 0xfe80
                || (segs[0] & 0xfe00) == 0xfc00
            {
                return Err(BrowserError::InvalidInput(format!(
                    "SSRF protection blocked private/link-local IPv6 `{}`",
                    redact_url(raw_url)
                )));
            }
            Ok(())
        }
    }
}

fn check_browser_ipv4_allowed(
    v4: Ipv4Addr,
    allow_localhost: bool,
    raw_url: &str,
) -> Result<(), BrowserError> {
    let octets = v4.octets();
    // Always block cloud metadata & link-local (169.254.0.0/16), unspecified (0.0.0.0/8),
    // private LANs (10/8, 172.16/12, 192.168/16), CGNAT (100.64/10), multicast/broadcast (>=224).
    if v4.is_link_local()
        || v4.is_private()
        || v4.is_unspecified()
        || octets[0] == 0
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
        || v4.is_multicast()
        || v4.is_broadcast()
    {
        return Err(BrowserError::InvalidInput(format!(
            "SSRF protection blocked private/metadata address `{}`",
            redact_url(raw_url)
        )));
    }
    if v4.is_loopback() {
        // When localhost opt-in is active, allow only canonical 127.0.0.1; block non-127.0.0.1
        // loopback probing (e.g. 127.0.0.2, 127.1.2.3) and block all loopback when disabled.
        if allow_localhost && v4 == Ipv4Addr::LOCALHOST {
            return Ok(());
        }
        return Err(BrowserError::InvalidInput(format!(
            "SSRF protection blocked loopback address `{}`",
            redact_url(raw_url)
        )));
    }
    Ok(())
}

fn navigate_session(
    conn: &mut CdpConnection,
    session_id: &str,
    url: &str,
    timeout: Duration,
) -> Result<(), BrowserError> {
    let _ = conn.drain_events();
    let res = conn.send_command(
        Some(session_id),
        "Page.navigate",
        json!({ "url": url }),
        timeout,
    )?;
    if let Some(err_text) = res.get("errorText").and_then(Value::as_str)
        && !err_text.is_empty()
    {
        return Err(BrowserError::BackendFailure(format!(
            "navigation to `{}` failed: {err_text}",
            redact_url(url)
        )));
    }
    wait_for_page_ready(conn, session_id, timeout)
}

fn navigate_history_delta(
    conn: &mut CdpConnection,
    session_id: &str,
    delta: isize,
    timeout: Duration,
) -> Result<(), BrowserError> {
    let history = conn.send_command(
        Some(session_id),
        "Page.getNavigationHistory",
        json!({}),
        timeout,
    )?;
    let current_index = history
        .get("currentIndex")
        .and_then(Value::as_i64)
        .unwrap_or(0) as isize;
    let entries = history
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let target_index = current_index + delta;
    if target_index < 0 || (target_index as usize) >= entries.len() {
        return Ok(());
    }
    let Some(entry_id) = entries[target_index as usize]
        .get("id")
        .and_then(Value::as_i64)
    else {
        return Ok(());
    };
    let _ = conn.drain_events();
    conn.send_command(
        Some(session_id),
        "Page.navigateToHistoryEntry",
        json!({ "entryId": entry_id }),
        timeout,
    )?;
    wait_for_page_ready(conn, session_id, timeout)
}

fn wait_for_page_ready(
    conn: &mut CdpConnection,
    session_id: &str,
    timeout: Duration,
) -> Result<(), BrowserError> {
    let load_wait = timeout.min(Duration::from_secs(5));
    let _ = conn.wait_for_event(session_id, "Page.loadEventFired", load_wait);
    let poll_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(state) = eval_json(conn, session_id, "document.readyState", timeout)
            && matches!(state.as_str(), Some("complete" | "interactive"))
        {
            return Ok(());
        }
        if Instant::now() >= poll_deadline {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn eval_json(
    conn: &mut CdpConnection,
    session_id: &str,
    expression: &str,
    timeout: Duration,
) -> Result<Value, BrowserError> {
    let res = conn.send_command(
        Some(session_id),
        "Runtime.evaluate",
        json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": false
        }),
        timeout,
    )?;
    if let Some(exc) = res.get("exceptionDetails") {
        let msg = exc
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("JavaScript evaluation exception");
        return Err(BrowserError::BackendFailure(format!(
            "DOM evaluation error: {msg}"
        )));
    }
    Ok(res
        .get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null))
}

fn inspect_page(
    conn: &mut CdpConnection,
    session_id: &str,
    timeout: Duration,
) -> Result<(BrowserPage, Option<String>), BrowserError> {
    const INSPECT_EXPR: &str = r#"(() => {
        const selector = 'a[href], button, input, textarea, select, [role="button"], [role="link"], [role="textbox"], [role="checkbox"], [role="radio"], [role="tab"], [contenteditable="true"], [onclick]';
        const nodes = Array.from(document.querySelectorAll(selector));
        const usedIds = new Set();
        const targets = [];
        let seq = 1;
        for (const el of nodes) {
            if (targets.length >= 120) break;
            const style = window.getComputedStyle(el);
            if (style && (style.display === 'none' || style.visibility === 'hidden')) continue;
            const rect = el.getBoundingClientRect();
            const isFileInput = el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'file';
            if (!isFileInput && rect.width <= 0 && rect.height <= 0) continue;

            let tid = el.getAttribute('data-lilia-target-id');
            if (!tid) {
                const rawId = (el.id || '').trim();
                if (rawId && !usedIds.has(rawId) && /^[A-Za-z0-9_.:-]+$/.test(rawId)) {
                    tid = rawId;
                } else {
                    while (usedIds.has('t-' + seq)) seq++;
                    tid = 't-' + seq++;
                }
                el.setAttribute('data-lilia-target-id', tid);
            }
            usedIds.add(tid);

            const tag = el.tagName.toLowerCase();
            let role = (el.getAttribute('role') || '').trim().toLowerCase();
            if (!role) {
                if (tag === 'a') role = 'link';
                else if (tag === 'button') role = 'button';
                else if (tag === 'textarea') role = 'textbox';
                else if (tag === 'select') role = 'combobox';
                else if (tag === 'input') {
                    const t = (el.type || 'text').toLowerCase();
                    if (t === 'submit' || t === 'button' || t === 'reset') role = 'button';
                    else if (t === 'checkbox') role = 'checkbox';
                    else if (t === 'radio') role = 'radio';
                    else if (t === 'file') role = 'file_input';
                    else role = 'textbox';
                } else {
                    role = tag;
                }
            }

            let labelText = '';
            if (el.id) {
                const lbl = document.querySelector('label[for="' + CSS.escape(el.id) + '"]');
                if (lbl) labelText = (lbl.innerText || lbl.textContent || '').trim();
            }
            let name = (
                el.getAttribute('aria-label') ||
                labelText ||
                el.getAttribute('placeholder') ||
                el.getAttribute('title') ||
                (tag === 'input' && (el.type === 'submit' || el.type === 'button') ? el.value : '') ||
                (el.innerText || el.textContent || '')
            ).replace(/\s+/g, ' ').trim();
            if (!name && el.getAttribute('name')) name = el.getAttribute('name');
            if (name.length > 120) name = name.slice(0, 120);

            targets.push({ id: tid, role, name });
        }

        const rawText = (document.body && (document.body.innerText || document.body.textContent) || '')
            .replace(/\s+/g, ' ')
            .trim();
        return {
            url: location.href || 'about:blank',
            title: document.title || '',
            targets,
            excerpt: rawText.slice(0, 4000)
        };
    })()"#;

    let val = eval_json(conn, session_id, INSPECT_EXPR, timeout)?;
    let url = val
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("about:blank")
        .to_owned();
    let title = val
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let targets = val
        .get("targets")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    Some(BrowserTarget {
                        id: item.get("id")?.as_str()?.to_owned(),
                        role: item.get("role")?.as_str()?.to_owned(),
                        name: item.get("name")?.as_str()?.to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let excerpt = val
        .get("excerpt")
        .and_then(Value::as_str)
        .map(|s| s.chars().take(MAX_TEXT_EXCERPT_CHARS).collect::<String>())
        .filter(|s| !s.is_empty());

    Ok((
        BrowserPage {
            url,
            title,
            targets,
            screenshot_artifact: None,
            screenshot_bytes: None,
        },
        excerpt,
    ))
}

struct ClickTargetInfo {
    found: bool,
    cx: f64,
    cy: f64,
    download: Option<(String, String)>,
    upload_multiple: Option<bool>,
    new_window_url: Option<String>,
}

const JS_RESOLVE_TARGET_FN: &str = r#"function __liliaResolveTarget(tid) {
    if (!tid) return null;
    try {
        const byData = document.querySelector('[data-lilia-target-id="' + CSS.escape(tid) + '"]');
        if (byData) return byData;
    } catch (_) {}
    const byId = document.getElementById(tid);
    if (byId) return byId;
    try {
        const bySel = document.querySelector(tid);
        if (bySel) return bySel;
    } catch (_) {}
    const needle = String(tid).trim().toLowerCase();
    if (!needle) return null;
    const candidates = document.querySelectorAll(
        'a, button, input, textarea, select, [role="button"], [role="link"], [role="textbox"], [tabindex]'
    );
    for (const cand of candidates) {
        const vals = [
            cand.innerText,
            cand.textContent,
            cand.getAttribute('aria-label'),
            cand.getAttribute('placeholder'),
            cand.getAttribute('title'),
            cand.value
        ];
        for (const v of vals) {
            if (typeof v === 'string' && v.trim().toLowerCase() === needle) {
                return cand;
            }
        }
    }
    return null;
}"#;

fn inspect_click_target(
    conn: &mut CdpConnection,
    session_id: &str,
    target: &str,
    timeout: Duration,
) -> Result<ClickTargetInfo, BrowserError> {
    let target_lit = serde_json::to_string(target)?;
    let expr = format!(
        r#"(() => {{
            {JS_RESOLVE_TARGET_FN}
            const tid = {target_lit};
            const el = __liliaResolveTarget(tid);
            if (!el) return {{ found: false }};
            el.scrollIntoView({{ block: 'center', inline: 'center' }});
            const rect = el.getBoundingClientRect();
            const tag = el.tagName.toLowerCase();
            if (tag === 'a' && el.hasAttribute('download') && el.href) {{
                const suggested = (el.getAttribute('download') || '').trim() || el.href.split('/').pop() || 'download';
                return {{ found: true, download: [suggested, el.href] }};
            }}
            if (tag === 'input' && (el.type || '').toLowerCase() === 'file') {{
                return {{ found: true, upload_multiple: Boolean(el.multiple) }};
            }}
            if (tag === 'a' && (el.getAttribute('target') || '').toLowerCase() === '_blank' && el.href) {{
                return {{ found: true, new_window_url: el.href }};
            }}
            return {{
                found: true,
                cx: rect.left + Math.max(rect.width / 2, 1),
                cy: rect.top + Math.max(rect.height / 2, 1)
            }};
        }})()"#
    );
    let val = eval_json(conn, session_id, &expr, timeout)?;
    let found = val.get("found").and_then(Value::as_bool).unwrap_or(false);
    let cx = val.get("cx").and_then(Value::as_f64).unwrap_or(0.0);
    let cy = val.get("cy").and_then(Value::as_f64).unwrap_or(0.0);
    let download = val.get("download").and_then(Value::as_array).and_then(|a| {
        Some((
            a.first()?.as_str()?.to_owned(),
            a.get(1)?.as_str()?.to_owned(),
        ))
    });
    let upload_multiple = val.get("upload_multiple").and_then(Value::as_bool);
    let new_window_url = val
        .get("new_window_url")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok(ClickTargetInfo {
        found,
        cx,
        cy,
        download,
        upload_multiple,
        new_window_url,
    })
}

fn dispatch_mouse_click(
    conn: &mut CdpConnection,
    session_id: &str,
    x: f64,
    y: f64,
    timeout: Duration,
) -> Result<(), BrowserError> {
    conn.send_command(
        Some(session_id),
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseMoved", "x": x, "y": y }),
        timeout,
    )?;
    conn.send_command(
        Some(session_id),
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        timeout,
    )?;
    conn.send_command(
        Some(session_id),
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        timeout,
    )?;
    Ok(())
}

fn focus_target_for_typing(
    conn: &mut CdpConnection,
    session_id: &str,
    target: &str,
    timeout: Duration,
) -> Result<bool, BrowserError> {
    let target_lit = serde_json::to_string(target)?;
    let expr = format!(
        r#"(() => {{
            {JS_RESOLVE_TARGET_FN}
            const tid = {target_lit};
            const el = __liliaResolveTarget(tid);
            if (!el) return false;
            el.scrollIntoView({{ block: 'center', inline: 'center' }});
            el.focus();
            if ('value' in el && typeof el.value === 'string') {{
                el.value = '';
            }}
            return true;
        }})()"#
    );
    let val = eval_json(conn, session_id, &expr, timeout)?;
    Ok(val.as_bool().unwrap_or(false))
}

fn capture_surface_screenshot(
    conn: &mut CdpConnection,
    session_id: &str,
    timeout: Duration,
) -> Result<Vec<u8>, BrowserError> {
    let shot = conn.send_command(
        Some(session_id),
        "Page.captureScreenshot",
        json!({ "format": "png", "fromSurface": true }),
        timeout,
    )?;
    let data_b64 = shot.get("data").and_then(Value::as_str).ok_or_else(|| {
        BrowserError::BackendFailure("Page.captureScreenshot response omitted `data`".into())
    })?;
    BASE64.decode(data_b64).map_err(|err| {
        BrowserError::BackendFailure(format!("failed decoding CDP screenshot base64: {err}"))
    })
}

fn cdp_key_modifiers(alt: bool, ctrl: bool, meta: bool, shift: bool) -> u8 {
    (if alt { 1 } else { 0 })
        | (if ctrl { 2 } else { 0 })
        | (if meta { 4 } else { 0 })
        | (if shift { 8 } else { 0 })
}

fn dispatch_key_press(
    conn: &mut CdpConnection,
    session_id: &str,
    key: &str,
    timeout: Duration,
) -> Result<(), BrowserError> {
    dispatch_key_press_with_modifiers(conn, session_id, key, 0, timeout)
}

fn dispatch_key_press_with_modifiers(
    conn: &mut CdpConnection,
    session_id: &str,
    key: &str,
    modifiers: u8,
    timeout: Duration,
) -> Result<(), BrowserError> {
    let (key_name, code, vk, text) = match key {
        "Enter" => ("Enter", "Enter", 13, Some("\r")),
        "Tab" => ("Tab", "Tab", 9, None),
        "Escape" | "Esc" => ("Escape", "Escape", 27, None),
        "Backspace" => ("Backspace", "Backspace", 8, None),
        "Delete" => ("Delete", "Delete", 46, None),
        "ArrowUp" => ("ArrowUp", "ArrowUp", 38, None),
        "ArrowDown" => ("ArrowDown", "ArrowDown", 40, None),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37, None),
        "ArrowRight" => ("ArrowRight", "ArrowRight", 39, None),
        "Home" => ("Home", "Home", 36, None),
        "End" => ("End", "End", 35, None),
        "PageUp" => ("PageUp", "PageUp", 33, None),
        "PageDown" => ("PageDown", "PageDown", 34, None),
        "Space" | " " => (" ", "Space", 32, Some(" ")),
        other => {
            let vk = other
                .chars()
                .next()
                .map(|c| c.to_ascii_uppercase() as i32)
                .unwrap_or(0);
            let txt = (other.chars().count() == 1).then_some(other);
            (other, other, vk, txt)
        }
    };

    let has_shortcut_modifier = (modifiers & (1 | 2 | 4)) != 0;
    let effective_text = if has_shortcut_modifier { None } else { text };

    let mut down = json!({
        "type": "rawKeyDown",
        "key": key_name,
        "code": code,
        "modifiers": modifiers,
        "windowsVirtualKeyCode": vk,
        "nativeVirtualKeyCode": vk,
    });
    if let Some(t) = effective_text {
        down["text"] = Value::String(t.to_owned());
        down["unmodifiedText"] = Value::String(t.to_owned());
    }
    conn.send_command(Some(session_id), "Input.dispatchKeyEvent", down, timeout)?;
    if let Some(t) = effective_text {
        conn.send_command(
            Some(session_id),
            "Input.dispatchKeyEvent",
            json!({
                "type": "char",
                "text": t,
                "unmodifiedText": t,
                "key": key_name,
                "code": code,
                "modifiers": modifiers,
                "windowsVirtualKeyCode": vk,
            }),
            timeout,
        )?;
    }
    conn.send_command(
        Some(session_id),
        "Input.dispatchKeyEvent",
        json!({
            "type": "keyUp",
            "key": key_name,
            "code": code,
            "modifiers": modifiers,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
        }),
        timeout,
    )?;
    Ok(())
}

fn fetch_bytes_in_session(
    conn: &mut CdpConnection,
    session_id: &str,
    url: &str,
    timeout: Duration,
) -> Result<Vec<u8>, BrowserError> {
    let url_lit = serde_json::to_string(url)?;
    let expr = format!(
        r#"(async () => {{
            const resp = await fetch({url_lit});
            if (!resp.ok) throw new Error('HTTP ' + resp.status);
            const buf = new Uint8Array(await resp.arrayBuffer());
            let bin = '';
            const chunk = 0x8000;
            for (let i = 0; i < buf.length; i += chunk) {{
                bin += String.fromCharCode.apply(null, buf.subarray(i, i + chunk));
            }}
            return btoa(bin);
        }})()"#
    );
    let res = conn.send_command(
        Some(session_id),
        "Runtime.evaluate",
        json!({
            "expression": expr,
            "returnByValue": true,
            "awaitPromise": true
        }),
        timeout,
    )?;
    if let Some(exc) = res.get("exceptionDetails") {
        let msg = exc
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("download fetch failed");
        return Err(BrowserError::BackendFailure(format!(
            "approved download failed: {msg}"
        )));
    }
    let b64 = res
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            BrowserError::BackendFailure("download fetch returned empty payload".into())
        })?;
    BASE64.decode(b64).map_err(|err| {
        BrowserError::BackendFailure(format!("failed decoding downloaded payload: {err}"))
    })
}

fn set_file_input_files(
    conn: &mut CdpConnection,
    session_id: &str,
    target_id: &str,
    paths: &[String],
    timeout: Duration,
) -> Result<(), BrowserError> {
    let doc = conn.send_command(
        Some(session_id),
        "DOM.getDocument",
        json!({ "depth": 0 }),
        timeout,
    )?;
    let root_node_id = doc
        .get("root")
        .and_then(|r| r.get("nodeId"))
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            BrowserError::BackendFailure("DOM.getDocument omitted root.nodeId".into())
        })?;

    let escaped = target_id.replace('\\', "\\\\").replace('"', "\\\"");
    let selector = format!("[data-lilia-target-id=\"{escaped}\"]");
    let q = conn.send_command(
        Some(session_id),
        "DOM.querySelector",
        json!({ "nodeId": root_node_id, "selector": selector }),
        timeout,
    )?;
    let node_id = q.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
    if node_id == 0 {
        return Err(BrowserError::BackendFailure(format!(
            "file input target `{target_id}` is no longer present in DOM"
        )));
    }
    conn.send_command(
        Some(session_id),
        "DOM.setFileInputFiles",
        json!({ "nodeId": node_id, "files": paths }),
        timeout,
    )?;
    let target_lit = serde_json::to_string(target_id)?;
    let _ = eval_json(
        conn,
        session_id,
        &format!(
            r#"(() => {{
                const el = document.querySelector('[data-lilia-target-id="' + CSS.escape({target_lit}) + '"]');
                if (el) el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return true;
            }})()"#
        ),
        timeout,
    );
    Ok(())
}
