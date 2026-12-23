use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use lilia_contracts::{
    BrowserHostDecision, BrowserHostRequest, BrowserHostRequestKind, BrowserOperation, BrowserPage,
    BrowserScope, BrowserTarget,
};
use serde_json::{Value, json};

use crate::backend::{
    BrowserBackend, BrowserBackendOutcome, BrowserConsoleLogEntry, BrowserError,
    BrowserMouseButton, BrowserNetworkLogEntry, BrowserPointerEventKind, BrowserScreencastFrame,
    BrowserSurfaceCompositionInput, BrowserSurfaceKeyInput, BrowserSurfacePointerInput,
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
/// Maximum console/network log entries retained per tab.
const MAX_LOG_RING_ENTRIES: usize = 200;
/// Maximum in-flight network requests tracked per tab.
const MAX_IN_FLIGHT_REQUESTS: usize = 256;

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

/// The line of the browser's error output that best explains why it did not start.
fn startup_failure_reason(stderr_file: &Path) -> Option<String> {
    const MAX_CHARS: usize = 400;
    let output = String::from_utf8_lossy(&fs::read(stderr_file).ok()?).into_owned();
    let lines = || output.lines().map(str::trim).filter(|line| !line.is_empty());
    lines()
        .find(|line| line.contains("FATAL"))
        .or_else(|| lines().next_back())
        .map(|line| line.chars().take(MAX_CHARS).collect())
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
    download_staging_dir: PathBuf,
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
        let _ = fs::remove_dir_all(&self.download_staging_dir);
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
    download_guid: Option<String>,
    upload_target_id: Option<String>,
    upload_backend_node_id: Option<i64>,
    new_window_url: Option<String>,
    new_window_target_id: Option<String>,
}

impl PendingHostAction {
    fn merge_from(&mut self, other: Self) {
        if let Some(url) = other.download_url {
            self.download_url = Some(url);
        }
        if let Some(guid) = other.download_guid {
            self.download_guid = Some(guid);
        }
        if let Some(target_id) = other.upload_target_id {
            self.upload_target_id = Some(target_id);
        }
        if let Some(backend_node_id) = other.upload_backend_node_id {
            self.upload_backend_node_id = Some(backend_node_id);
        }
        if let Some(url) = other.new_window_url {
            self.new_window_url = Some(url);
        }
        if let Some(target_id) = other.new_window_target_id {
            self.new_window_target_id = Some(target_id);
        }
    }
}

struct CdpTab {
    target_id: String,
    session_id: String,
    text_excerpt: Option<String>,
    last_page: Option<BrowserPage>,
    dirty: bool,
    last_capture_at: Option<Instant>,
    screencast_active: bool,
    latest_screencast_frame: Option<BrowserScreencastFrame>,
    screencast_seq: u64,
    pressed_buttons: u8,
    pending_host: PendingHostAction,
    console_logs: VecDeque<BrowserConsoleLogEntry>,
    network_logs: VecDeque<BrowserNetworkLogEntry>,
    in_flight_requests: BTreeMap<String, BrowserNetworkLogEntry>,
    queued_host_requests: Vec<BrowserHostRequestKind>,
    pending_document_urls: Vec<String>,
}

impl CdpTab {
    fn new(target_id: String, session_id: String) -> Self {
        Self {
            target_id,
            session_id,
            text_excerpt: None,
            last_page: None,
            dirty: false,
            last_capture_at: None,
            screencast_active: false,
            latest_screencast_frame: None,
            screencast_seq: 0,
            pressed_buttons: 0,
            pending_host: PendingHostAction::default(),
            console_logs: VecDeque::with_capacity(64),
            network_logs: VecDeque::with_capacity(64),
            in_flight_requests: BTreeMap::new(),
            queued_host_requests: Vec::new(),
            pending_document_urls: Vec::new(),
        }
    }

    fn push_console_log(&mut self, entry: BrowserConsoleLogEntry) {
        if self.console_logs.len() >= MAX_LOG_RING_ENTRIES {
            self.console_logs.pop_front();
        }
        self.console_logs.push_back(entry);
    }

    fn push_network_log(&mut self, entry: BrowserNetworkLogEntry) {
        if self.network_logs.len() >= MAX_LOG_RING_ENTRIES {
            self.network_logs.pop_front();
        }
        self.network_logs.push_back(entry);
    }
}

struct TabModeSnapshot {
    scope: BrowserScope,
    url: String,
    local_storage: Vec<(String, String)>,
    session_storage: Vec<(String, String)>,
    scroll_x: f64,
    scroll_y: f64,
}

#[derive(Default)]
struct BackendState {
    browser: Option<RunningBrowser>,
    tabs: BTreeMap<BrowserScope, CdpTab>,
    last_urls: BTreeMap<BrowserScope, String>,
    active_scope: Option<BrowserScope>,
    completed_downloads: BTreeMap<String, bool>,
}

/// Real production [`BrowserBackend`] driving local Microsoft Edge / Google Chrome / Chromium
/// over the Chromium DevTools Protocol (CDP) on loopback.
///
/// The browser process is lazily started on first `open_scope` and cleanly shut down on `Drop`.
pub struct CdpBrowserBackend {
    config: CdpBrowserConfig,
    headless: AtomicBool,
    allow_localhost: AtomicBool,
    viewport_width: AtomicU32,
    viewport_height: AtomicU32,
    device_scale_factor_bits: AtomicU32,
    state: Mutex<BackendState>,
}

impl CdpBrowserBackend {
    pub fn new(config: CdpBrowserConfig) -> Self {
        let headless = AtomicBool::new(config.headless);
        let allow_localhost = AtomicBool::new(config.allow_localhost);
        let viewport_width = AtomicU32::new(config.viewport_width.clamp(320, 3840));
        let viewport_height = AtomicU32::new(config.viewport_height.clamp(240, 2160));
        let device_scale_factor_bits = AtomicU32::new(1.0f32.to_bits());
        Self {
            config,
            headless,
            allow_localhost,
            viewport_width,
            viewport_height,
            device_scale_factor_bits,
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

    /// Returns a snapshot of this backend's effective configuration (including live headless,
    /// localhost policy, and viewport dimensions).
    pub fn config(&self) -> CdpBrowserConfig {
        let mut cfg = self.config.clone();
        cfg.headless = self.headless.load(Ordering::Acquire);
        cfg.allow_localhost = self.allow_localhost.load(Ordering::Acquire);
        cfg.viewport_width = self.viewport_width.load(Ordering::Acquire);
        cfg.viewport_height = self.viewport_height.load(Ordering::Acquire);
        cfg
    }

    /// Explicitly shuts down the managed headless browser process and all open CDP tabs.
    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.tabs.clear();
            guard.last_urls.clear();
            guard.active_scope = None;
            guard.completed_downloads.clear();
            if let Some(mut browser) = guard.browser.take() {
                browser.shutdown();
            }
        }
    }

    fn current_viewport(&self) -> (u32, u32) {
        (
            self.viewport_width.load(Ordering::Acquire),
            self.viewport_height.load(Ordering::Acquire),
        )
    }

    fn current_device_scale_factor(&self) -> f64 {
        let dpr = f64::from(f32::from_bits(
            self.device_scale_factor_bits.load(Ordering::Acquire),
        ));
        if dpr.is_finite() {
            dpr.clamp(1.0, 3.0)
        } else {
            1.0
        }
    }

    fn current_allow_localhost(&self) -> bool {
        self.allow_localhost.load(Ordering::Acquire)
    }

    fn reset_browser_after_failure_locked(guard: &mut BackendState) {
        if let Some(mut old) = guard.browser.take() {
            old.shutdown();
        }
        guard.tabs.clear();
        guard.active_scope = None;
        guard.completed_downloads.clear();
    }

    fn ensure_tab_session_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
    ) -> Result<String, BrowserError> {
        self.ensure_browser_locked(guard)?;
        if let Some(tab) = guard.tabs.get(scope) {
            guard.active_scope = Some(scope.clone());
            return Ok(tab.session_id.clone());
        }
        if let Some(last_url) = guard.last_urls.get(scope).cloned() {
            self.open_tab_locked(guard, scope, &last_url)?;
            if let Some(tab) = guard.tabs.get(scope) {
                guard.active_scope = Some(scope.clone());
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
            guard.active_scope = None;
            guard.completed_downloads.clear();
            let exe = self.resolved_executable()?;
            let effective_config = self.config();
            let mut running = spawn_cdp_browser(&exe, &effective_config)?;
            let timeout = self.config.command_timeout;
            let _ = running.conn.send_command(
                None,
                "Browser.setDownloadBehavior",
                json!({
                    "behavior": "allowAndName",
                    "downloadPath": running.download_staging_dir.to_string_lossy(),
                    "eventsEnabled": true
                }),
                timeout,
            );
            let _ = running.conn.send_command(
                None,
                "Target.setDiscoverTargets",
                json!({ "discover": true }),
                timeout,
            );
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
        self.open_tab_with_preload_locked(guard, scope, initial_url, None, None)
    }

    fn open_tab_with_preload_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        initial_url: &str,
        preload_script: Option<&str>,
        scroll_pos: Option<(f64, f64)>,
    ) -> Result<BrowserPage, BrowserError> {
        let allow_localhost = self.current_allow_localhost();
        if initial_url != "about:blank" {
            validate_navigation_url_with_policy(initial_url, allow_localhost)?;
        }
        let (viewport_w, viewport_h) = self.current_viewport();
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
        let _ = browser
            .conn
            .send_command(Some(&session_id), "Network.enable", json!({}), timeout);
        let _ = browser.conn.send_command(
            Some(&session_id),
            "Page.setInterceptFileChooserDialog",
            json!({ "enabled": true }),
            timeout,
        );
        let _ = browser.conn.send_command(
            Some(&session_id),
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": viewport_w,
                "height": viewport_h,
                "deviceScaleFactor": self.current_device_scale_factor(),
                "mobile": false
            }),
            timeout,
        );
        let preload_script_id = if let Some(script) = preload_script
            && !script.trim().is_empty()
        {
            browser
                .conn
                .send_command(
                    Some(&session_id),
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": script }),
                    timeout,
                )
                .ok()
                .and_then(|v| v.get("identifier").and_then(Value::as_str).map(str::to_owned))
        } else {
            None
        };

        if initial_url != "about:blank" {
            navigate_session(&mut browser.conn, &session_id, initial_url, timeout)?;
        }
        if let Some(script_id) = preload_script_id {
            let _ = browser.conn.send_command(
                Some(&session_id),
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({ "identifier": script_id }),
                timeout,
            );
        }
        if let Some((sx, sy)) = scroll_pos
            && (sx != 0.0 || sy != 0.0)
        {
            let scroll_js = build_scroll_restore_script(sx, sy);
            let _ = eval_json(&mut browser.conn, &session_id, &scroll_js, timeout);
        }

        let (page, excerpt) = inspect_page(&mut browser.conn, &session_id, timeout)?;
        let recorded_url = if page.url.trim().is_empty() {
            initial_url.to_owned()
        } else {
            page.url.clone()
        };
        guard.last_urls.insert(scope.clone(), recorded_url);
        let mut tab = CdpTab::new(target_id, session_id.clone());
        tab.text_excerpt = excerpt;
        tab.last_page = Some(page.clone());
        guard.tabs.insert(scope.clone(), tab);
        guard.active_scope = Some(scope.clone());
        Self::process_cdp_events_locked(guard);
        self.enforce_post_navigation_ssrf_locked(guard, scope, &session_id, &page)?;
        Ok(page)
    }

    fn cleanup_staged_download_locked(guard: &mut BackendState, guid: &str) {
        if let Some(browser) = guard.browser.as_mut() {
            let _ = fs::remove_file(browser.download_staging_dir.join(guid));
            let _ = browser.conn.send_command(
                None,
                "Browser.cancelDownload",
                json!({ "guid": guid }),
                Duration::from_secs(2),
            );
        }
        guard.completed_downloads.remove(guid);
    }

    fn enforce_post_navigation_ssrf_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        session_id: &str,
        page: &BrowserPage,
    ) -> Result<(), BrowserError> {
        let allow_localhost = self.current_allow_localhost();
        let doc_urls = guard
            .tabs
            .get_mut(scope)
            .map(|tab| std::mem::take(&mut tab.pending_document_urls))
            .unwrap_or_default();

        let mut violation: Option<BrowserError> = None;
        for doc_url in doc_urls {
            if !doc_url.trim().is_empty()
                && doc_url != "about:blank"
                && !doc_url.starts_with("chrome-error://")
                && let Err(err) = validate_navigation_url_with_policy(&doc_url, allow_localhost)
            {
                violation = Some(err);
                break;
            }
        }
        if violation.is_none()
            && !page.url.trim().is_empty()
            && page.url != "about:blank"
            && !page.url.starts_with("chrome-error://")
            && let Err(err) = validate_navigation_url_with_policy(&page.url, allow_localhost)
        {
            violation = Some(err);
        }

        if let Some(err) = violation {
            let timeout = self.config.command_timeout;
            if let Some(browser) = guard.browser.as_mut() {
                let _ = navigate_session(&mut browser.conn, session_id, "about:blank", timeout);
            }
            guard.last_urls.insert(scope.clone(), "about:blank".to_owned());
            if let Some(tab) = guard.tabs.get_mut(scope) {
                tab.last_page = None;
                tab.text_excerpt = None;
            }
            Self::process_cdp_events_locked(guard);
            if let Some(tab) = guard.tabs.get_mut(scope) {
                tab.pending_document_urls.clear();
            }
            return Err(err);
        }
        Ok(())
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
        let (vw, vh) = self.current_viewport();
        let _ = map_surface_uv_to_viewport(input.u, input.v, vw, vh)?;
        self.run_with_recovery(scope, |guard| {
            self.dispatch_surface_pointer_locked(guard, scope, input)
        })
    }

    fn dispatch_surface_wheel(
        &self,
        scope: &BrowserScope,
        input: &BrowserSurfaceWheelInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let (vw, vh) = self.current_viewport();
        let _ = map_surface_uv_to_viewport(input.u, input.v, vw, vh)?;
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

        let (
            session_id,
            download_guid,
            download_url,
            upload_target_id,
            upload_backend_node_id,
            new_window_url,
            new_window_target_id,
        ) = {
            let tab = guard.tabs.get_mut(&request.scope).ok_or_else(|| {
                BrowserError::ScopeNotFound {
                    scope: request.scope.clone(),
                }
            })?;
            match &request.kind {
                BrowserHostRequestKind::Download { .. } => (
                    tab.session_id.clone(),
                    tab.pending_host.download_guid.take(),
                    tab.pending_host.download_url.take(),
                    None,
                    None,
                    None,
                    None,
                ),
                BrowserHostRequestKind::Upload { .. } => (
                    tab.session_id.clone(),
                    None,
                    None,
                    tab.pending_host.upload_target_id.take(),
                    tab.pending_host.upload_backend_node_id.take(),
                    None,
                    None,
                ),
                BrowserHostRequestKind::NewWindow { .. } => (
                    tab.session_id.clone(),
                    None,
                    None,
                    None,
                    None,
                    tab.pending_host.new_window_url.take(),
                    tab.pending_host.new_window_target_id.take(),
                ),
            }
        };

        match decision {
            BrowserHostDecision::Reject => {
                if let Some(guid) = download_guid {
                    Self::cleanup_staged_download_locked(&mut guard, &guid);
                }
                if let Some(popup_tid) = new_window_target_id
                    && let Some(browser) = guard.browser.as_mut()
                {
                    let _ = browser.conn.send_command(
                        None,
                        "Target.closeTarget",
                        json!({ "targetId": popup_tid }),
                        Duration::from_secs(2),
                    );
                }
                Ok(None)
            }
            BrowserHostDecision::Download { path } => {
                let target_path = PathBuf::from(path);
                if let Some(parent) = target_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                if let Some(guid) = download_guid {
                    let staging_path = guard
                        .browser
                        .as_ref()
                        .map(|b| b.download_staging_dir.join(&guid));
                    if let Some(staged) = staging_path {
                        let deadline = Instant::now() + timeout.min(Duration::from_secs(5));
                        while !guard.completed_downloads.get(&guid).copied().unwrap_or(false)
                            && Instant::now() < deadline
                        {
                            if let Some(browser) = guard.browser.as_mut() {
                                let _ = browser.conn.wait_for_event(
                                    "",
                                    "Browser.downloadProgress",
                                    Duration::from_millis(50),
                                );
                            }
                            Self::process_cdp_events_locked(&mut guard);
                            if let Some(true) = guard.completed_downloads.get(&guid).copied()
                                && staged.is_file()
                            {
                                break;
                            }
                            // Stop waiting if canceled event already flipped entry after initial false? Wait: completed_downloads uses false for in-progress too, so check if file was removed or keep polling briefly unless finished.
                        }
                        if staged.is_file()
                            && guard.completed_downloads.get(&guid).copied().unwrap_or(false)
                        {
                            fs::copy(&staged, &target_path)?;
                            let _ = fs::remove_file(&staged);
                            guard.completed_downloads.remove(&guid);
                            return Ok(None);
                        }
                        Self::cleanup_staged_download_locked(&mut guard, &guid);
                        return Err(BrowserError::BackendFailure(format!(
                            "download `{guid}` did not complete before staging copy"
                        )));
                    }
                }
                let url = download_url.ok_or_else(|| {
                    BrowserError::BackendFailure(
                        "no pending download URL associated with host request".to_owned(),
                    )
                })?;
                validate_navigation_url_with_policy(&url, self.current_allow_localhost())?;
                let browser = self.ensure_browser_locked(&mut guard)?;
                let bytes = fetch_bytes_in_session(&mut browser.conn, &session_id, &url, timeout)?;
                fs::write(&target_path, &bytes)?;
                Ok(None)
            }
            BrowserHostDecision::Upload { paths } => {
                if upload_backend_node_id.is_none() && upload_target_id.is_none() {
                    return Err(BrowserError::BackendFailure(
                        "no pending file input target associated with host request".to_owned(),
                    ));
                }
                let browser = self.ensure_browser_locked(&mut guard)?;
                set_file_input_files_with_node(
                    &mut browser.conn,
                    &session_id,
                    upload_backend_node_id,
                    upload_target_id.as_deref(),
                    paths,
                    timeout,
                )?;
                Ok(None)
            }
            BrowserHostDecision::NewWindow { target_scope } => {
                Self::process_cdp_events_locked(&mut guard);
                let mut resolved_url = new_window_url
                    .filter(|u| !u.trim().is_empty() && u != "about:blank")
                    .or_else(|| match &request.kind {
                        BrowserHostRequestKind::NewWindow { url }
                            if !url.trim().is_empty() && url != "about:blank" =>
                        {
                            Some(url.clone())
                        }
                        _ => None,
                    });
                if let Some(popup_tid) = new_window_target_id {
                    if resolved_url.is_none()
                        && let Some(browser) = guard.browser.as_mut()
                        && let Ok(info) = browser.conn.send_command(
                            None,
                            "Target.getTargetInfo",
                            json!({ "targetId": popup_tid }),
                            Duration::from_secs(2),
                        )
                        && let Some(target_url) = info
                            .get("targetInfo")
                            .and_then(|ti| ti.get("url"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && *s != "about:blank")
                    {
                        resolved_url = Some(target_url.to_owned());
                    }
                    if let Some(browser) = guard.browser.as_mut() {
                        let _ = browser.conn.send_command(
                            None,
                            "Target.closeTarget",
                            json!({ "targetId": popup_tid }),
                            Duration::from_secs(2),
                        );
                    }
                }
                let url = resolved_url
                    .or_else(|| match &request.kind {
                        BrowserHostRequestKind::NewWindow { url } => Some(url.clone()),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        BrowserError::BackendFailure(
                            "no pending new-window URL associated with host request".to_owned(),
                        )
                    })?;
                validate_navigation_url_with_policy(&url, self.current_allow_localhost())?;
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
        if guard.active_scope.as_ref() == Some(scope) {
            guard.active_scope = None;
        }
        let Some(tab) = guard.tabs.remove(scope) else {
            return Ok(());
        };
        if let Some(guid) = tab.pending_host.download_guid.as_deref() {
            Self::cleanup_staged_download_locked(&mut guard, guid);
        }
        if guard.active_scope.is_none() {
            guard.active_scope = guard.tabs.keys().next().cloned();
        }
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

        let timeout = self.config.command_timeout;
        let mut cookies: Vec<Value> = Vec::new();
        let mut tab_snapshots: Vec<TabModeSnapshot> = Vec::new();
        if guard.browser.is_some() {
            let tab_entries: Vec<(BrowserScope, String, String)> = guard
                .tabs
                .iter()
                .map(|(scope, tab)| {
                    let fallback_url = guard
                        .last_urls
                        .get(scope)
                        .cloned()
                        .unwrap_or_else(|| "about:blank".to_owned());
                    (scope.clone(), tab.session_id.clone(), fallback_url)
                })
                .collect();
            if let Some(browser) = guard.browser.as_mut() {
                cookies = snapshot_browser_cookies(&mut browser.conn, timeout);
                for (scope, sid, fallback_url) in tab_entries {
                    tab_snapshots.push(snapshot_tab_mode_state(
                        &mut browser.conn,
                        scope,
                        &sid,
                        &fallback_url,
                        timeout,
                    ));
                }
            }
            if let Some(mut old) = guard.browser.take() {
                old.shutdown();
            }
            guard.tabs.clear();
            guard.active_scope = None;
            guard.completed_downloads.clear();
        }

        self.headless.store(headless, Ordering::Release);

        if !tab_snapshots.is_empty() {
            let browser = match self.ensure_browser_locked(&mut guard) {
                Ok(b) => b,
                Err(err) => {
                    self.headless.store(prev, Ordering::Release);
                    Self::reset_browser_after_failure_locked(&mut guard);
                    return Err(err);
                }
            };
            if !cookies.is_empty() {
                let _ = restore_browser_cookies(&mut browser.conn, &cookies, timeout);
            }
            for snap in tab_snapshots {
                let preload = extract_origin(&snap.url)
                    .map(|origin| {
                        build_storage_restore_script(
                            &origin,
                            &snap.local_storage,
                            &snap.session_storage,
                        )
                    })
                    .unwrap_or_default();
                let preload_opt = (!preload.is_empty()).then_some(preload.as_str());
                if let Err(err) = self.open_tab_with_preload_locked(
                    &mut guard,
                    &snap.scope,
                    &snap.url,
                    preload_opt,
                    Some((snap.scroll_x, snap.scroll_y)),
                ) {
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

    fn set_allow_localhost(&self, allow: bool) -> bool {
        self.allow_localhost.store(allow, Ordering::Release);
        allow
    }

    fn is_allow_localhost(&self) -> bool {
        self.current_allow_localhost()
    }

    fn dispatch_surface_composition(
        &self,
        scope: &BrowserScope,
        input: &BrowserSurfaceCompositionInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let input = input.clone();
        self.run_with_recovery(scope, |guard| {
            self.dispatch_surface_composition_locked(guard, scope, &input)
        })
    }

    fn evaluate_console(
        &self,
        scope: &BrowserScope,
        expression: &str,
    ) -> Result<BrowserConsoleLogEntry, BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(&mut guard, scope)?;
        let entry = {
            let browser = self.ensure_browser_locked(&mut guard)?;
            let wrapped = expression.trim();
            let result = browser.conn.send_command(
                Some(&session_id),
                "Runtime.evaluate",
                json!({
                    "expression": wrapped,
                    "includeCommandLineAPI": true,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
                timeout,
            )?;
            let (level, text) = if let Some(exc) = result.get("exceptionDetails") {
                ("error".to_owned(), format_exception_details(exc))
            } else {
                let formatted = result
                    .get("result")
                    .map(format_cdp_remote_object)
                    .unwrap_or_else(|| String::from("undefined"));
                ("info".to_owned(), formatted)
            };
            BrowserConsoleLogEntry {
                level,
                text,
                url: None,
                line: None,
                timestamp_ms: 0,
            }
        };
        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.push_console_log(entry.clone());
        }
        Ok(entry)
    }

    fn set_viewport(&self, width: u32, height: u32) -> Result<(u32, u32), BrowserError> {
        self.set_viewport_with_scale(width, height, self.current_device_scale_factor())
    }

    fn set_viewport_with_scale(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<(u32, u32), BrowserError> {
        if width == 0 || height == 0 {
            return Err(BrowserError::InvalidInput(
                "browser viewport width and height must be greater than zero".to_owned(),
            ));
        }
        let clamped_w = width.clamp(320, 3840);
        let clamped_h = height.clamp(240, 2160);
        let clamped_dpr = if device_scale_factor.is_finite() {
            device_scale_factor.clamp(1.0, 3.0)
        } else {
            1.0
        };
        self.viewport_width.store(clamped_w, Ordering::Release);
        self.viewport_height.store(clamped_h, Ordering::Release);
        self.device_scale_factor_bits
            .store((clamped_dpr as f32).to_bits(), Ordering::Release);

        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let timeout = self.config.command_timeout;
        let session_ids: Vec<(BrowserScope, String, bool)> = guard
            .tabs
            .iter()
            .map(|(scope, tab)| (scope.clone(), tab.session_id.clone(), tab.screencast_active))
            .collect();
        if !session_ids.is_empty()
            && let Some(browser) = guard.browser.as_mut()
        {
            for (_, sid, screencast_on) in &session_ids {
                let _ = browser.conn.send_command(
                    Some(sid),
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "width": clamped_w,
                        "height": clamped_h,
                        "deviceScaleFactor": clamped_dpr,
                        "mobile": false
                    }),
                    timeout,
                );
                if *screencast_on {
                    let _ = browser.conn.send_command(
                        Some(sid),
                        "Page.startScreencast",
                        json!({
                            "format": "jpeg",
                            "quality": 82,
                            "maxWidth": ((clamped_w as f64) * clamped_dpr).round() as u32,
                            "maxHeight": ((clamped_h as f64) * clamped_dpr).round() as u32,
                            "everyNthFrame": 1,
                        }),
                        timeout,
                    );
                }
            }
        }
        for (scope, _, _) in session_ids {
            if let Some(tab) = guard.tabs.get_mut(&scope) {
                tab.dirty = true;
            }
        }
        Ok((clamped_w, clamped_h))
    }

    fn start_screencast(&self, scope: &BrowserScope) -> Result<(), BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let already_active = guard.tabs.get(scope).is_some_and(|t| t.screencast_active);
        if already_active {
            return Ok(());
        }
        let session_id = self.ensure_tab_session_locked(&mut guard, scope)?;
        let (w, h) = self.current_viewport();
        let dpr = self.current_device_scale_factor();
        let timeout = self.config.command_timeout;
        {
            let browser = self.ensure_browser_locked(&mut guard)?;
            browser.conn.send_command(
                Some(&session_id),
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": 82,
                    "maxWidth": ((w as f64) * dpr).round() as u32,
                    "maxHeight": ((h as f64) * dpr).round() as u32,
                    "everyNthFrame": 1,
                }),
                timeout,
            )?;
        }
        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.screencast_active = true;
        }
        Ok(())
    }

    fn stop_screencast(&self, scope: &BrowserScope) -> Result<(), BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let Some((session_id, was_active)) = guard
            .tabs
            .get(scope)
            .map(|t| (t.session_id.clone(), t.screencast_active))
        else {
            return Ok(());
        };
        if !was_active {
            return Ok(());
        }
        let timeout = self.config.command_timeout;
        if let Some(browser) = guard.browser.as_mut() {
            let _ = browser.conn.send_command(
                Some(&session_id),
                "Page.stopScreencast",
                json!({}),
                timeout,
            );
        }
        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.screencast_active = false;
        }
        Ok(())
    }

    fn take_latest_screencast_frame(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<BrowserScreencastFrame>, BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        if let Some(browser) = guard.browser.as_mut() {
            let _ = browser.conn.poll_events(Duration::from_millis(4));
        }
        Self::process_cdp_events_locked(&mut guard);
        let Some(tab) = guard.tabs.get_mut(scope) else {
            return Ok(None);
        };
        Ok(tab.latest_screencast_frame.take())
    }

    fn viewport(&self) -> (u32, u32) {
        self.current_viewport()
    }

    fn capture_viewport_if_dirty(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<BrowserPage>, BrowserError> {
        Ok(self
            .capture_viewport_outcome_if_dirty(scope)?
            .map(|outcome| outcome.page))
    }

    fn capture_viewport_outcome_if_dirty(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<BrowserBackendOutcome>, BrowserError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BrowserError::BackendFailure("browser backend mutex poisoned".into()))?;
        let Some((session_id, dirty)) = guard
            .tabs
            .get(scope)
            .map(|tab| (tab.session_id.clone(), tab.dirty))
        else {
            return Err(BrowserError::ScopeNotFound {
                scope: scope.clone(),
            });
        };
        if !dirty {
            return Ok(None);
        }
        guard.active_scope = Some(scope.clone());
        let timeout = self.config.command_timeout;
        let outcome = self.refresh_surface_outcome_locked(&mut guard, scope, &session_id, timeout)?;
        Ok(Some(outcome))
    }

    fn console_logs(&self, scope: &BrowserScope, limit: usize) -> Vec<BrowserConsoleLogEntry> {
        let Ok(mut guard) = self.state.lock() else {
            return Vec::new();
        };
        Self::process_cdp_events_locked(&mut guard);
        let Some(tab) = guard.tabs.get(scope) else {
            return Vec::new();
        };
        let cap = limit.max(1);
        let skip = tab.console_logs.len().saturating_sub(cap);
        tab.console_logs.iter().skip(skip).cloned().collect()
    }

    fn network_logs(&self, scope: &BrowserScope, limit: usize) -> Vec<BrowserNetworkLogEntry> {
        let Ok(mut guard) = self.state.lock() else {
            return Vec::new();
        };
        Self::process_cdp_events_locked(&mut guard);
        let Some(tab) = guard.tabs.get(scope) else {
            return Vec::new();
        };
        let cap = limit.max(1);
        let skip = tab.network_logs.len().saturating_sub(cap);
        tab.network_logs.iter().skip(skip).cloned().collect()
    }

    fn clear_logs(&self, scope: &BrowserScope) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(tab) = guard.tabs.get_mut(scope)
        {
            tab.console_logs.clear();
            tab.network_logs.clear();
            tab.in_flight_requests.clear();
        }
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

    fn process_cdp_events_locked(guard: &mut BackendState) {
        let Some(browser) = guard.browser.as_mut() else {
            return;
        };
        let events = browser.conn.drain_events();
        let staging_dir = browser.download_staging_dir.clone();
        let acks = ingest_cdp_events(
            events,
            &mut guard.tabs,
            &mut guard.completed_downloads,
            guard.active_scope.as_ref(),
            Some(staging_dir.as_path()),
        );
        if !acks.is_empty()
            && let Some(browser) = guard.browser.as_mut()
        {
            for (cdp_session_id, frame_sid) in acks {
                let _ = browser.conn.send_command_no_wait(
                    Some(&cdp_session_id),
                    "Page.screencastFrameAck",
                    json!({ "sessionId": frame_sid }),
                );
            }
        }
    }

    fn refresh_surface_outcome_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        session_id: &str,
        timeout: Duration,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let screencast_on = guard.tabs.get(scope).is_some_and(|t| t.screencast_active);
        let (mut page, excerpt, screenshot_bytes) = {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            let _ = conn.poll_events(Duration::from_millis(2));
            let (page, excerpt) = inspect_page(conn, session_id, timeout)?;
            let screenshot_bytes = if screencast_on {
                None
            } else {
                Some(capture_surface_screenshot(conn, session_id, timeout)?)
            };
            (page, excerpt, screenshot_bytes)
        };
        Self::process_cdp_events_locked(guard);
        self.enforce_post_navigation_ssrf_locked(guard, scope, session_id, &page)?;
        page.screenshot_bytes = screenshot_bytes;
        if !page.url.trim().is_empty() {
            guard.last_urls.insert(scope.clone(), page.url.clone());
        }
        let mut host_requests = Vec::new();
        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.text_excerpt = excerpt;
            let mut cached = page.clone();
            cached.screenshot_bytes = None;
            tab.last_page = Some(cached);
            if !screencast_on {
                tab.dirty = false;
                tab.last_capture_at = Some(Instant::now());
            }
            host_requests.append(&mut tab.queued_host_requests);
        }
        Ok(BrowserBackendOutcome::with_host_requests(
            page,
            host_requests,
        ))
    }

    fn dispatch_surface_pointer_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        input: &BrowserSurfacePointerInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;
        let (vw, vh) = self.current_viewport();
        let (x, y) = map_surface_uv_to_viewport(input.u, input.v, vw, vh)?;
        let (button_str, button_mask) = match input.button {
            BrowserMouseButton::Left => ("left", 1u8),
            BrowserMouseButton::Middle => ("middle", 4u8),
            BrowserMouseButton::Right => ("right", 2u8),
        };
        let click_count = input.click_count.max(1);
        let screencast_on = guard.tabs.get(scope).is_some_and(|t| t.screencast_active);
        let buttons = if let Some(tab) = guard.tabs.get_mut(scope) {
            match input.kind {
                BrowserPointerEventKind::Down => tab.pressed_buttons |= button_mask,
                BrowserPointerEventKind::Up => tab.pressed_buttons &= !button_mask,
                BrowserPointerEventKind::Move => {}
            }
            tab.pressed_buttons
        } else {
            0
        };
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
                            "buttons": buttons,
                            "pointerType": "mouse"
                        }),
                        timeout,
                    )?;
                }
                BrowserPointerEventKind::Down => {
                    conn.send_command(
                        Some(&session_id),
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseMoved", "x": x, "y": y, "buttons": buttons }),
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
                            "buttons": buttons,
                            "clickCount": click_count,
                        }),
                        timeout,
                    )?;
                }
                BrowserPointerEventKind::Up => {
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
                            "buttons": buttons,
                            "clickCount": click_count,
                        }),
                        timeout,
                    )?;
                    let wait_ms = if screencast_on { 15 } else { 250 };
                    let _ = conn.wait_for_event(
                        &session_id,
                        "Page.loadEventFired",
                        Duration::from_millis(wait_ms),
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
        Self::process_cdp_events_locked(guard);
        if input.kind == BrowserPointerEventKind::Move {
            let mut host_requests = Vec::new();
            let fallback_url = guard
                .last_urls
                .get(scope)
                .cloned()
                .unwrap_or_else(|| "about:blank".to_owned());
            let page = if let Some(tab) = guard.tabs.get_mut(scope) {
                tab.dirty = true;
                host_requests.append(&mut tab.queued_host_requests);
                tab.last_page.clone().unwrap_or_else(|| BrowserPage {
                    url: fallback_url,
                    title: String::new(),
                    targets: Vec::new(),
                    screenshot_bytes: None,
                    screenshot_artifact: None,
                })
            } else {
                BrowserPage {
                    url: fallback_url,
                    title: String::new(),
                    targets: Vec::new(),
                    screenshot_bytes: None,
                    screenshot_artifact: None,
                }
            };
            return Ok(BrowserBackendOutcome::with_host_requests(
                page,
                host_requests,
            ));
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
        let (vw, vh) = self.current_viewport();
        let (x, y) = map_surface_uv_to_viewport(input.u, input.v, vw, vh)?;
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
        Self::process_cdp_events_locked(guard);
        let screencast_on = guard.tabs.get(scope).is_some_and(|t| t.screencast_active);
        {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            dispatch_key_press_with_modifiers(conn, &session_id, key, modifiers, timeout)?;
            if key == "Enter" {
                let wait_ms = if screencast_on { 15 } else { 250 };
                let _ = conn.wait_for_event(
                    &session_id,
                    "Page.loadEventFired",
                    Duration::from_millis(wait_ms),
                );
            }
        }
        self.refresh_surface_outcome_locked(guard, scope, &session_id, timeout)
    }

    fn dispatch_surface_composition_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        input: &BrowserSurfaceCompositionInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;
        {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            if input.is_end {
                let _ = conn.send_command(
                    Some(&session_id),
                    "Input.imeSetComposition",
                    json!({ "text": "", "selectionStart": 0, "selectionEnd": 0 }),
                    timeout,
                );
            } else {
                let len = input.preedit.chars().count();
                conn.send_command(
                    Some(&session_id),
                    "Input.imeSetComposition",
                    json!({
                        "text": input.preedit,
                        "selectionStart": len,
                        "selectionEnd": len,
                    }),
                    timeout,
                )?;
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
        Self::process_cdp_events_locked(guard);
        let (page, excerpt) = {
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;
            dispatch_key_press(conn, &session_id, key, timeout)?;
            let _ = conn.wait_for_event(
                &session_id,
                "Page.loadEventFired",
                Duration::from_millis(300),
            );
            inspect_page(conn, &session_id, timeout)?
        };
        Self::process_cdp_events_locked(guard);
        self.enforce_post_navigation_ssrf_locked(guard, scope, &session_id, &page)?;
        if !page.url.trim().is_empty() {
            guard.last_urls.insert(scope.clone(), page.url.clone());
        }
        let mut host_requests = Vec::new();
        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.text_excerpt = excerpt;
            tab.last_page = Some(page.clone());
            host_requests.append(&mut tab.queued_host_requests);
        }
        Ok(BrowserBackendOutcome::with_host_requests(
            page,
            host_requests,
        ))
    }

    fn execute_locked(
        &self,
        guard: &mut BackendState,
        scope: &BrowserScope,
        op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        let timeout = self.config.command_timeout;
        let session_id = self.ensure_tab_session_locked(guard, scope)?;
        Self::process_cdp_events_locked(guard);

        let mut host_requests = Vec::new();
        let mut new_pending = PendingHostAction::default();
        let mut screenshot_bytes: Option<Vec<u8>> = None;

        {
            let allow_localhost = self.current_allow_localhost();
            let browser = self.ensure_browser_locked(guard)?;
            let conn = &mut browser.conn;

            match op {
                BrowserOperation::Observe => {}
                BrowserOperation::Navigate { url } => {
                    validate_navigation_url_with_policy(url, allow_localhost)?;
                    navigate_session(conn, &session_id, url, timeout)?;
                }
                BrowserOperation::Back => {
                    navigate_history_delta(conn, &session_id, -1, timeout)?;
                }
                BrowserOperation::Forward => {
                    navigate_history_delta(conn, &session_id, 1, timeout)?;
                }
                BrowserOperation::Reload => {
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
                    // The page handles `scroll` in the next frame, before animation callbacks. A
                    // hidden page draws no frames, hence the time limit.
                    let expr = format!(
                        r#"new Promise(resolve => {{
                            window.scrollBy({{ left: {x}, top: {y}, behavior: 'instant' }});
                            requestAnimationFrame(() => resolve(true));
                            setTimeout(() => resolve(true), 1000);
                        }})"#
                    );
                    let _ = evaluate(conn, &session_id, &expr, true, timeout)?;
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
        Self::process_cdp_events_locked(guard);
        self.enforce_post_navigation_ssrf_locked(guard, scope, &session_id, &page)?;
        page.screenshot_bytes = screenshot_bytes;
        if !page.url.trim().is_empty() {
            guard.last_urls.insert(scope.clone(), page.url.clone());
        }

        if let Some(tab) = guard.tabs.get_mut(scope) {
            tab.text_excerpt = excerpt;
            let mut cached = page.clone();
            cached.screenshot_bytes = None;
            tab.last_page = Some(cached);
            if page.screenshot_bytes.is_some() {
                tab.dirty = false;
                tab.last_capture_at = Some(Instant::now());
            }
            if !host_requests.is_empty() {
                tab.pending_host.merge_from(new_pending);
            }
            host_requests.append(&mut tab.queued_host_requests);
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
    let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let (profile_dir, owned_profile_dir) = match &config.user_data_dir {
        Some(dir) => {
            fs::create_dir_all(dir)?;
            (dir.clone(), None)
        }
        None => {
            let dir = std::env::temp_dir()
                .join(format!("lilia-cdp-profile-{}-{seq}", std::process::id()));
            fs::create_dir_all(&dir)?;
            (dir.clone(), Some(dir))
        }
    };
    let download_staging_dir = std::env::temp_dir()
        .join(format!("lilia-cdp-downloads-{}-{seq}", std::process::id()));
    fs::create_dir_all(&download_staging_dir)?;

    let port_file = profile_dir.join("DevToolsActivePort");
    let _ = fs::remove_file(&port_file);
    let stderr_file = profile_dir.join("lilia-startup.log");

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
        .stderr(fs::File::create(&stderr_file).map_or_else(|_| Stdio::null(), Stdio::from));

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
            let reason = startup_failure_reason(&stderr_file)
                .map(|line| format!(": {line}"))
                .unwrap_or_default();
            if let Some(dir) = &owned_profile_dir {
                let _ = fs::remove_dir_all(dir);
            }
            return Err(BrowserError::BackendFailure(format!(
                "browser process exited early during startup with status {status}{reason}"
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
        download_staging_dir,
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
        .find(['/', '\\', '?', '#'])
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
    if host.contains('%') {
        return Err(BrowserError::InvalidInput(format!(
            "SSRF protection blocked zone-scoped navigation host `{}`",
            redact_url(trimmed)
        )));
    }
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
        if allow_localhost {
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

    // Fail closed if DNS resolution fails or yields any blocked IP literal (including ULA fc00::/7).
    let addrs = (host_lower.as_str(), port).to_socket_addrs().map_err(|err| {
        BrowserError::InvalidInput(format!(
            "SSRF protection blocked navigation host `{}` (DNS resolution failed: {err})",
            redact_url(trimmed)
        ))
    })?;
    let mut saw_addr = false;
    for addr in addrs {
        saw_addr = true;
        check_browser_ip_allowed(&addr.ip(), allow_localhost, trimmed)?;
    }
    if !saw_addr {
        return Err(BrowserError::InvalidInput(format!(
            "SSRF protection blocked navigation host `{}` (DNS returned no addresses)",
            redact_url(trimmed)
        )));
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
    // 2-part, 3-part, and 4-part IPv4 forms (inet_aton shorthand, e.g. `127.1`, `169.254.43518`, `0177.0.0.1`).
    let parts: Vec<&str> = host.split('.').collect();
    match parts.len() {
        2 => {
            let a = parse_ip_number(parts[0]).and_then(|v| u8::try_from(v).ok())?;
            let b = parse_ip_number(parts[1])?;
            if b <= 0x00ff_ffff {
                let v32 = (u32::from(a) << 24) | (b as u32);
                return Some(IpAddr::V4(Ipv4Addr::from(v32)));
            }
        }
        3 => {
            let a = parse_ip_number(parts[0]).and_then(|v| u8::try_from(v).ok())?;
            let b = parse_ip_number(parts[1]).and_then(|v| u8::try_from(v).ok())?;
            let c = parse_ip_number(parts[2]).and_then(|v| u16::try_from(v).ok())?;
            let v32 = (u32::from(a) << 24) | (u32::from(b) << 16) | u32::from(c);
            return Some(IpAddr::V4(Ipv4Addr::from(v32)));
        }
        4 => {
            if let (Some(a), Some(b), Some(c), Some(d)) = (
                parse_ip_number(parts[0]).and_then(|v| u8::try_from(v).ok()),
                parse_ip_number(parts[1]).and_then(|v| u8::try_from(v).ok()),
                parse_ip_number(parts[2]).and_then(|v| u8::try_from(v).ok()),
                parse_ip_number(parts[3]).and_then(|v| u8::try_from(v).ok()),
            ) {
                return Some(IpAddr::V4(Ipv4Addr::new(a, b, c, d)));
            }
        }
        _ => {}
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
            // Also unwrap deprecated IPv4-compatible IPv6 (`::a.b.c.d`, e.g. `::127.0.0.1` or `::169.254.169.254`).
            if segs[0..6] == [0, 0, 0, 0, 0, 0]
                && *v6 != Ipv6Addr::UNSPECIFIED
                && *v6 != Ipv6Addr::LOCALHOST
            {
                let compat = Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    segs[6] as u8,
                    (segs[7] >> 8) as u8,
                    segs[7] as u8,
                );
                return check_browser_ipv4_allowed(compat, allow_localhost, raw_url);
            }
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
    conn.clear_method_events("Page.loadEventFired");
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
    conn.clear_method_events("Page.loadEventFired");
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
    evaluate(conn, session_id, expression, false, timeout)
}

/// Awaiting lets the page replace the result through `Object.prototype.then`, so an awaited value
/// must not be trusted.
fn evaluate(
    conn: &mut CdpConnection,
    session_id: &str,
    expression: &str,
    await_promise: bool,
    timeout: Duration,
) -> Result<Value, BrowserError> {
    let res = conn.send_command(
        Some(session_id),
        "Runtime.evaluate",
        json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": await_promise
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
            el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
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
            el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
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
        "Insert" => ("Insert", "Insert", 45, None),
        "Space" | " " => (" ", "Space", 32, Some(" ")),
        "F1" => ("F1", "F1", 112, None),
        "F2" => ("F2", "F2", 113, None),
        "F3" => ("F3", "F3", 114, None),
        "F4" => ("F4", "F4", 115, None),
        "F5" => ("F5", "F5", 116, None),
        "F6" => ("F6", "F6", 117, None),
        "F7" => ("F7", "F7", 118, None),
        "F8" => ("F8", "F8", 119, None),
        "F9" => ("F9", "F9", 120, None),
        "F10" => ("F10", "F10", 121, None),
        "F11" => ("F11", "F11", 122, None),
        "F12" => ("F12", "F12", 123, None),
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
    let edit_cmd = if (modifiers & (2 | 4)) != 0 && (modifiers & (1 | 8)) == 0 {
        match key_name.to_ascii_lowercase().as_str() {
            "c" => Some("copy"),
            "v" => Some("paste"),
            "x" => Some("cut"),
            "a" => Some("selectAll"),
            _ => None,
        }
    } else {
        None
    };

    let mut down = json!({
        "type": "rawKeyDown",
        "key": key_name,
        "code": code,
        "modifiers": modifiers,
        "windowsVirtualKeyCode": vk,
        "nativeVirtualKeyCode": vk,
    });
    if let Some(cmd) = edit_cmd {
        down["commands"] = json!([cmd]);
    }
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

fn set_file_input_files_with_node(
    conn: &mut CdpConnection,
    session_id: &str,
    backend_node_id: Option<i64>,
    target_id: Option<&str>,
    paths: &[String],
    timeout: Duration,
) -> Result<(), BrowserError> {
    if let Some(bnid) = backend_node_id {
        conn.send_command(
            Some(session_id),
            "DOM.setFileInputFiles",
            json!({ "backendNodeId": bnid, "files": paths }),
            timeout,
        )?;
        return Ok(());
    }
    let Some(target_id) = target_id else {
        return Err(BrowserError::BackendFailure(
            "no file input node or target id provided".into(),
        ));
    };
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

fn format_exception_details(exc: &Value) -> String {
    let text = exc
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("Uncaught exception");
    let desc = exc
        .get("exception")
        .and_then(|e| e.get("description"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match desc {
        Some(d) => format!("{text}: {d}"),
        None => text.to_owned(),
    }
}

fn extract_header_map(headers_val: Option<&Value>) -> Option<BTreeMap<String, String>> {
    let obj = headers_val?.as_object()?;
    if obj.is_empty() {
        return None;
    }
    let mut map = BTreeMap::new();
    for (k, v) in obj {
        let lower = k.to_ascii_lowercase();
        if matches!(lower.as_str(), "authorization" | "cookie" | "set-cookie" | "x-api-key") {
            map.insert(k.clone(), String::from("<redacted>"));
        } else if let Some(s) = v.as_str() {
            map.insert(k.clone(), s.to_owned());
        } else {
            map.insert(k.clone(), v.to_string());
        }
    }
    (!map.is_empty()).then_some(map)
}

fn ingest_cdp_events(
    events: Vec<Value>,
    tabs: &mut BTreeMap<BrowserScope, CdpTab>,
    completed_downloads: &mut BTreeMap<String, bool>,
    active_scope: Option<&BrowserScope>,
    download_staging_dir: Option<&Path>,
) -> Vec<(String, u64)> {
    let mut screencast_acks = Vec::new();
    for ev in events {
        let Some(method) = ev.get("method").and_then(Value::as_str) else {
            continue;
        };
        let session_id = ev.get("sessionId").and_then(Value::as_str);
        let params = ev.get("params").unwrap_or(&Value::Null);

        match method {
            "Page.screencastFrame" => {
                let Some(tab) = find_tab_by_session_mut(tabs, session_id) else {
                    continue;
                };
                if let Some(frame_sid) = params.get("sessionId").and_then(Value::as_u64) {
                    screencast_acks.push((tab.session_id.clone(), frame_sid));
                }
                let Some(data_b64) = params.get("data").and_then(Value::as_str) else {
                    continue;
                };
                if let Ok(bytes) = BASE64.decode(data_b64)
                    && !bytes.is_empty()
                {
                    let meta = params.get("metadata").unwrap_or(&Value::Null);
                    let width = meta
                        .get("deviceWidth")
                        .and_then(Value::as_f64)
                        .map(|v| v.max(1.0) as u32)
                        .unwrap_or(0);
                    let height = meta
                        .get("deviceHeight")
                        .and_then(Value::as_f64)
                        .map(|v| v.max(1.0) as u32)
                        .unwrap_or(0);
                    tab.screencast_seq = tab.screencast_seq.saturating_add(1);
                    tab.latest_screencast_frame = Some(BrowserScreencastFrame {
                        seq: tab.screencast_seq,
                        mime_type: String::from("image/jpeg"),
                        bytes,
                        width,
                        height,
                    });
                }
            }
            "Page.fileChooserOpened" => {
                let Some(tab) = find_tab_by_session_mut(tabs, session_id) else {
                    continue;
                };
                let multiple = params.get("mode").and_then(Value::as_str) == Some("selectMultiple");
                let backend_node_id = params.get("backendNodeId").and_then(Value::as_i64);
                tab.pending_host.upload_backend_node_id = backend_node_id;
                tab.queued_host_requests
                    .push(BrowserHostRequestKind::Upload { multiple });
            }
            "Runtime.exceptionThrown" => {
                let Some(tab) = find_tab_by_session_mut(tabs, session_id) else {
                    continue;
                };
                let exc = params.get("exceptionDetails").unwrap_or(&Value::Null);
                let text = format_exception_details(exc);
                let url = exc
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(redact_url);
                let line = exc.get("lineNumber").and_then(Value::as_u64);
                let timestamp_ms = params
                    .get("timestamp")
                    .and_then(Value::as_f64)
                    .map(|t| t.max(0.0) as u64)
                    .unwrap_or(0);
                tab.push_console_log(BrowserConsoleLogEntry {
                    level: String::from("error"),
                    text,
                    url,
                    line,
                    timestamp_ms,
                });
            }
            "Runtime.consoleAPICalled" => {
                let Some(tab) = find_tab_by_session_mut(tabs, session_id) else {
                    continue;
                };
                let level = params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("log")
                    .to_owned();
                let text = params
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|args| {
                        args.iter()
                            .map(format_cdp_remote_object)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let top_frame = params
                    .get("stackTrace")
                    .and_then(|s| s.get("callFrames"))
                    .and_then(Value::as_array)
                    .and_then(|frames| frames.first());
                let url = top_frame
                    .and_then(|f| f.get("url"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(redact_url);
                let line = top_frame
                    .and_then(|f| f.get("lineNumber"))
                    .and_then(Value::as_u64);
                let timestamp_ms = params
                    .get("timestamp")
                    .and_then(Value::as_f64)
                    .map(|t| t.max(0.0) as u64)
                    .unwrap_or(0);
                tab.push_console_log(BrowserConsoleLogEntry {
                    level,
                    text,
                    url,
                    line,
                    timestamp_ms,
                });
            }
            "Network.requestWillBeSent" => {
                let Some(tab) = find_tab_by_session_mut(tabs, session_id) else {
                    continue;
                };
                let Some(request_id) = params.get("requestId").and_then(Value::as_str) else {
                    continue;
                };
                let req = params.get("request").unwrap_or(&Value::Null);
                let method_str = req
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("GET")
                    .to_owned();
                let raw_url = req
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let is_doc_or_redirect = params.get("type").and_then(Value::as_str) == Some("Document")
                    || params.get("redirectResponse").is_some();
                if is_doc_or_redirect
                    && !raw_url.is_empty()
                    && tab.pending_document_urls.len() < 64
                {
                    tab.pending_document_urls.push(raw_url.to_owned());
                }
                let url = redact_url(raw_url);
                if tab.in_flight_requests.len() >= MAX_IN_FLIGHT_REQUESTS
                    && let Some(oldest_key) = tab.in_flight_requests.keys().next().cloned()
                {
                    tab.in_flight_requests.remove(&oldest_key);
                }
                tab.in_flight_requests.insert(
                    request_id.to_owned(),
                    BrowserNetworkLogEntry {
                        request_id: request_id.to_owned(),
                        method: method_str,
                        url,
                        status: None,
                        mime_type: None,
                        failed: false,
                        error_text: None,
                        request_headers: extract_header_map(req.get("headers")),
                        response_headers: None,
                    },
                );
            }
            "Network.responseReceived" => {
                let Some(tab) = find_tab_by_session_mut(tabs, session_id) else {
                    continue;
                };
                let Some(request_id) = params.get("requestId").and_then(Value::as_str) else {
                    continue;
                };
                let resp = params.get("response").unwrap_or(&Value::Null);
                let status = resp
                    .get("status")
                    .and_then(Value::as_u64)
                    .and_then(|s| u16::try_from(s).ok());
                let mime_type = resp
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let resp_headers = extract_header_map(resp.get("headers"));
                let mut entry = tab.in_flight_requests.remove(request_id).unwrap_or_else(|| {
                    BrowserNetworkLogEntry {
                        request_id: request_id.to_owned(),
                        method: "GET".to_owned(),
                        url: resp
                            .get("url")
                            .and_then(Value::as_str)
                            .map(redact_url)
                            .unwrap_or_default(),
                        status: None,
                        mime_type: None,
                        failed: false,
                        error_text: None,
                        request_headers: None,
                        response_headers: None,
                    }
                });
                entry.status = status;
                entry.mime_type = mime_type;
                entry.response_headers = resp_headers;
                tab.push_network_log(entry);
            }
            "Network.loadingFailed" => {
                let Some(tab) = find_tab_by_session_mut(tabs, session_id) else {
                    continue;
                };
                let Some(request_id) = params.get("requestId").and_then(Value::as_str) else {
                    continue;
                };
                let error_text = params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let mut entry = tab.in_flight_requests.remove(request_id).unwrap_or_else(|| {
                    BrowserNetworkLogEntry {
                        request_id: request_id.to_owned(),
                        method: "GET".to_owned(),
                        url: String::new(),
                        status: None,
                        mime_type: None,
                        failed: true,
                        error_text: None,
                        request_headers: None,
                        response_headers: None,
                    }
                });
                entry.failed = true;
                entry.error_text = error_text;
                tab.push_network_log(entry);
            }
            "Browser.downloadWillBegin" | "Page.downloadWillBegin" => {
                let Some(guid) = params.get("guid").and_then(Value::as_str) else {
                    continue;
                };
                let url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let suggested = params
                    .get("suggestedFilename")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("download")
                    .to_owned();
                completed_downloads.insert(guid.to_owned(), false);
                let has_session_match = session_id
                    .is_some_and(|sid| tabs.values().any(|tab| tab.session_id == sid));
                let target_tab = if has_session_match {
                    find_tab_by_session_mut(tabs, session_id)
                } else if let Some(active) = active_scope.filter(|s| tabs.contains_key(*s)) {
                    tabs.get_mut(active)
                } else {
                    tabs.values_mut().next()
                };
                if let Some(tab) = target_tab {
                    if let Some(old_guid) = tab.pending_host.download_guid.replace(guid.to_owned())
                        && old_guid != guid
                    {
                        if let Some(dir) = download_staging_dir {
                            let _ = fs::remove_file(dir.join(&old_guid));
                        }
                        completed_downloads.remove(&old_guid);
                    }
                    if !url.is_empty() {
                        tab.pending_host.download_url = Some(url);
                    }
                    tab.queued_host_requests
                        .push(BrowserHostRequestKind::Download {
                            suggested_filename: suggested,
                        });
                }
            }
            "Browser.downloadProgress" | "Page.downloadProgress" => {
                if let Some(guid) = params.get("guid").and_then(Value::as_str)
                    && let Some(state) = params.get("state").and_then(Value::as_str)
                    && (state == "completed" || state == "canceled")
                {
                    completed_downloads.insert(guid.to_owned(), state == "completed");
                }
            }
            "Target.targetCreated" => {
                let Some(info) = params.get("targetInfo") else {
                    continue;
                };
                if info.get("type").and_then(Value::as_str) != Some("page") {
                    continue;
                }
                let Some(new_tid) = info.get("targetId").and_then(Value::as_str) else {
                    continue;
                };
                if tabs.values().any(|t| t.target_id == new_tid) {
                    continue;
                }
                let Some(opener_id) = info.get("openerId").and_then(Value::as_str) else {
                    continue;
                };
                let Some(opener_tab) = tabs.values_mut().find(|t| t.target_id == opener_id) else {
                    continue;
                };
                let popup_url = info
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("about:blank")
                    .to_owned();
                opener_tab.pending_host.new_window_target_id = Some(new_tid.to_owned());
                opener_tab.pending_host.new_window_url = Some(popup_url.clone());
                opener_tab
                    .queued_host_requests
                    .push(BrowserHostRequestKind::NewWindow { url: popup_url });
            }
            "Target.targetInfoChanged" => {
                let Some(info) = params.get("targetInfo") else {
                    continue;
                };
                let Some(tid) = info.get("targetId").and_then(Value::as_str) else {
                    continue;
                };
                let Some(updated_url) = info
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "about:blank")
                else {
                    continue;
                };
                if let Some(opener_tab) = tabs
                    .values_mut()
                    .find(|t| t.pending_host.new_window_target_id.as_deref() == Some(tid))
                {
                    opener_tab.pending_host.new_window_url = Some(updated_url.to_owned());
                    for req in opener_tab.queued_host_requests.iter_mut().rev() {
                        if let BrowserHostRequestKind::NewWindow { url } = req {
                            if url.is_empty() || url == "about:blank" {
                                *url = updated_url.to_owned();
                            }
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    screencast_acks
}

fn find_tab_by_session_mut<'a>(
    tabs: &'a mut BTreeMap<BrowserScope, CdpTab>,
    session_id: Option<&str>,
) -> Option<&'a mut CdpTab> {
    let sid = session_id?;
    tabs.values_mut().find(|tab| tab.session_id == sid)
}

fn format_cdp_remote_object(obj: &Value) -> String {
    if let Some(val) = obj.get("value") {
        if let Some(s) = val.as_str() {
            return s.to_owned();
        }
        return val.to_string();
    }
    if let Some(desc) = obj.get("description").and_then(Value::as_str) {
        return desc.to_owned();
    }
    if let Some(unser) = obj.get("unserializableValue").and_then(Value::as_str) {
        return unser.to_owned();
    }
    obj.get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned()
}

fn snapshot_browser_cookies(conn: &mut CdpConnection, timeout: Duration) -> Vec<Value> {
    if let Ok(res) = conn.send_command(None, "Storage.getCookies", json!({}), timeout)
        && let Some(arr) = res.get("cookies").and_then(Value::as_array)
    {
        return arr.clone();
    }
    Vec::new()
}

fn restore_browser_cookies(
    conn: &mut CdpConnection,
    cookies: &[Value],
    timeout: Duration,
) -> Result<(), BrowserError> {
    if cookies.is_empty() {
        return Ok(());
    }
    let _ = conn.send_command(
        None,
        "Storage.setCookies",
        json!({ "cookies": cookies }),
        timeout,
    )?;
    Ok(())
}

fn snapshot_tab_mode_state(
    conn: &mut CdpConnection,
    scope: BrowserScope,
    session_id: &str,
    fallback_url: &str,
    timeout: Duration,
) -> TabModeSnapshot {
    const SNAPSHOT_JS: &str = r#"(() => {
        const ls = [];
        const ss = [];
        try {
            for (let i = 0; i < window.localStorage.length; i++) {
                const k = window.localStorage.key(i);
                if (k !== null) ls.push([k, window.localStorage.getItem(k) || '']);
            }
        } catch (_) {}
        try {
            for (let i = 0; i < window.sessionStorage.length; i++) {
                const k = window.sessionStorage.key(i);
                if (k !== null) ss.push([k, window.sessionStorage.getItem(k) || '']);
            }
        } catch (_) {}
        return {
            url: location.href || 'about:blank',
            localStorage: ls,
            sessionStorage: ss,
            scrollX: Number(window.scrollX || 0),
            scrollY: Number(window.scrollY || 0)
        };
    })()"#;

    let Ok(val) = eval_json(conn, session_id, SNAPSHOT_JS, timeout) else {
        return TabModeSnapshot {
            scope,
            url: fallback_url.to_owned(),
            local_storage: Vec::new(),
            session_storage: Vec::new(),
            scroll_x: 0.0,
            scroll_y: 0.0,
        };
    };
    let url = val
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_url)
        .to_owned();
    let parse_pairs = |key: &str| -> Vec<(String, String)> {
        val.get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let pair = item.as_array()?;
                        Some((
                            pair.first()?.as_str()?.to_owned(),
                            pair.get(1)?.as_str()?.to_owned(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let scroll_x = val.get("scrollX").and_then(Value::as_f64).unwrap_or(0.0);
    let scroll_y = val.get("scrollY").and_then(Value::as_f64).unwrap_or(0.0);
    TabModeSnapshot {
        scope,
        url,
        local_storage: parse_pairs("localStorage"),
        session_storage: parse_pairs("sessionStorage"),
        scroll_x,
        scroll_y,
    }
}

pub(crate) fn extract_origin(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (scheme, default_port, rest) = if let Some(after) = lower.strip_prefix("https://") {
        let len = trimmed.len() - after.len();
        ("https", Some(443u16), &trimmed[len..])
    } else {
        let after = lower.strip_prefix("http://")?;
        let len = trimmed.len() - after.len();
        ("http", Some(80u16), &trimmed[len..])
    };
    let authority_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return None;
    }
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.starts_with('[') {
        let close = host_port.find(']')?;
        let host = host_port[..=close].to_ascii_lowercase();
        let after_bracket = &host_port[close + 1..];
        if let Some(port_str) = after_bracket.strip_prefix(':') {
            let port = port_str.parse::<u16>().ok()?;
            if Some(port) == default_port {
                return Some(format!("{scheme}://{host}"));
            }
            return Some(format!("{scheme}://{host}:{port}"));
        }
        return Some(format!("{scheme}://{host}"));
    }
    if let Some((host, port_str)) = host_port.rsplit_once(':')
        && !host.is_empty()
        && !host.contains(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        let host_l = host.to_ascii_lowercase();
        if Some(port) == default_port {
            return Some(format!("{scheme}://{host_l}"));
        }
        return Some(format!("{scheme}://{host_l}:{port}"));
    }
    Some(format!("{scheme}://{}", host_port.to_ascii_lowercase()))
}

pub(crate) fn build_storage_restore_script(
    expected_origin: &str,
    local_storage: &[(String, String)],
    session_storage: &[(String, String)],
) -> String {
    if expected_origin.trim().is_empty() || (local_storage.is_empty() && session_storage.is_empty())
    {
        return String::new();
    }
    let origin_json = serde_json::to_string(expected_origin).unwrap_or_else(|_| "\"\"".to_owned());
    let ls_json = serde_json::to_string(local_storage).unwrap_or_else(|_| "[]".to_owned());
    let ss_json = serde_json::to_string(session_storage).unwrap_or_else(|_| "[]".to_owned());
    format!(
        r#"(() => {{
            if (window.location.origin !== {origin_json}) return;
            try {{
                for (const [k, v] of {ls_json}) {{
                    window.localStorage.setItem(k, v);
                }}
            }} catch (_) {{}}
            try {{
                for (const [k, v] of {ss_json}) {{
                    window.sessionStorage.setItem(k, v);
                }}
            }} catch (_) {{}}
        }})();"#
    )
}

pub(crate) fn build_scroll_restore_script(scroll_x: f64, scroll_y: f64) -> String {
    let x = if scroll_x.is_finite() { scroll_x } else { 0.0 };
    let y = if scroll_y.is_finite() { scroll_y } else { 0.0 };
    format!("window.scrollTo({x}, {y});")
}

#[cfg(test)]
pub(crate) struct TestCdpIngestResult {
    pub(crate) console_logs: Vec<BrowserConsoleLogEntry>,
    pub(crate) network_logs: Vec<BrowserNetworkLogEntry>,
    pub(crate) host_requests: Vec<BrowserHostRequestKind>,
    pub(crate) download_guid: Option<String>,
    pub(crate) new_window_target_id: Option<String>,
}

#[cfg(test)]
pub(crate) fn test_ingest_cdp_events_into_tab(
    scope: BrowserScope,
    target_id: &str,
    session_id: &str,
    events: Vec<Value>,
) -> TestCdpIngestResult {
    let mut tabs = BTreeMap::new();
    tabs.insert(
        scope.clone(),
        CdpTab::new(target_id.to_owned(), session_id.to_owned()),
    );
    let mut completed = BTreeMap::new();
    ingest_cdp_events(events, &mut tabs, &mut completed, Some(&scope), None);
    let tab = tabs.remove(&scope).unwrap();
    TestCdpIngestResult {
        console_logs: tab.console_logs.into_iter().collect(),
        network_logs: tab.network_logs.into_iter().collect(),
        host_requests: tab.queued_host_requests,
        download_guid: tab.pending_host.download_guid,
        new_window_target_id: tab.pending_host.new_window_target_id,
    }
}
