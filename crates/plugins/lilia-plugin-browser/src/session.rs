use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use lilia_contracts::{
    BrowserControl, BrowserHostDecision, BrowserHostRequest, BrowserHostRequestKind,
    BrowserOperation, BrowserPage, BrowserRequest, BrowserScope, BrowserState,
    BrowserTabRestoration,
};

use crate::artifacts::BrowserArtifactStore;
use crate::backend::{
    BrowserBackend, BrowserBackendOutcome, BrowserConsoleLogEntry, BrowserError,
    BrowserNetworkLogEntry, BrowserScreencastFrame, BrowserSurfaceCompositionInput,
    BrowserSurfaceKeyInput, BrowserSurfacePointerInput, BrowserSurfaceWheelInput,
    UnavailableBrowserBackend, redact_url,
};
use crate::cdp_backend::CdpBrowserBackend;

/// Receipt returned to the trusted host UI after deciding a pending [`BrowserHostRequest`].
#[derive(Clone, PartialEq, Eq)]
pub struct BrowserHostDecisionReceipt {
    pub request: BrowserHostRequest,
    pub decision: BrowserHostDecision,
}

impl fmt::Debug for BrowserHostDecisionReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserHostDecisionReceipt")
            .field("request_id", &self.request.id)
            .field("scope", &self.request.scope)
            .field("lifecycle", &self.request.lifecycle)
            .field("page_version", &self.request.page_version)
            .field("kind", &RedactedHostRequestKind(&self.request.kind))
            .field("decision", &self.decision)
            .finish()
    }
}

struct RedactedHostRequestKind<'a>(&'a BrowserHostRequestKind);

impl fmt::Debug for RedactedHostRequestKind<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            BrowserHostRequestKind::Download { suggested_filename } => f
                .debug_struct("Download")
                .field("suggested_filename", suggested_filename)
                .finish(),
            BrowserHostRequestKind::Upload { multiple } => f
                .debug_struct("Upload")
                .field("multiple", multiple)
                .finish(),
            BrowserHostRequestKind::NewWindow { url } => f
                .debug_struct("NewWindow")
                .field("url", &redact_url(url))
                .finish(),
        }
    }
}

#[derive(Default)]
struct SessionRegistry {
    states: BTreeMap<BrowserScope, BrowserState>,
    last_lifecycle: BTreeMap<BrowserScope, u64>,
    next_host_request_id: u64,
    pending_host_requests: BTreeMap<u64, BrowserHostRequest>,
}

/// Authority managing browser scopes, Agent vs Human control, stale-version enforcement,
/// host-decision queues, and screenshot artifact materialization.
pub struct BrowserSessionManager {
    backend: Arc<dyn BrowserBackend>,
    artifacts: BrowserArtifactStore,
    inner: Mutex<SessionRegistry>,
}

impl fmt::Debug for BrowserSessionManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.inner.lock().ok();
        let open_scopes = guard.as_ref().map_or(0, |reg| reg.states.len());
        let pending_requests = guard
            .as_ref()
            .map_or(0, |reg| reg.pending_host_requests.len());
        f.debug_struct("BrowserSessionManager")
            .field("backend_name", &self.backend.backend_name())
            .field("is_available", &self.backend.is_available())
            .field("artifacts_root", &self.artifacts.artifacts_root())
            .field("open_scope_count", &open_scopes)
            .field("pending_host_request_count", &pending_requests)
            .finish()
    }
}

impl BrowserSessionManager {
    /// Creates a session manager backed by `backend` and `artifacts`.
    pub fn new(backend: Arc<dyn BrowserBackend>, artifacts: BrowserArtifactStore) -> Self {
        Self {
            backend,
            artifacts,
            inner: Mutex::new(SessionRegistry::default()),
        }
    }

    /// Creates a session manager with `artifacts_root` for screenshot materialization.
    pub fn with_artifacts_root(
        backend: Arc<dyn BrowserBackend>,
        artifacts_root: impl Into<PathBuf>,
    ) -> Self {
        Self::new(backend, BrowserArtifactStore::new(artifacts_root))
    }

    /// Creates the production default session manager with [`UnavailableBrowserBackend`].
    pub fn unavailable(artifacts: BrowserArtifactStore) -> Self {
        Self::new(Arc::new(UnavailableBrowserBackend), artifacts)
    }

    /// Creates the production default session manager rooted at `artifacts_root`.
    pub fn unavailable_in_dir(artifacts_root: impl Into<PathBuf>) -> Self {
        Self::unavailable(BrowserArtifactStore::new(artifacts_root))
    }

    /// Creates a session manager using auto-detected local Chromium/Edge CDP when available,
    /// falling back to [`UnavailableBrowserBackend`] if no browser binary is installed.
    pub fn native_or_unavailable(artifacts_root: impl Into<PathBuf>) -> Self {
        Self::native_or_unavailable_with_profile(artifacts_root, None)
    }

    /// Creates a session manager using auto-detected local Chromium/Edge CDP with an optional
    /// persistent `user_data_dir` profile directory, falling back to [`UnavailableBrowserBackend`].
    pub fn native_or_unavailable_with_profile(
        artifacts_root: impl Into<PathBuf>,
        user_data_dir: Option<PathBuf>,
    ) -> Self {
        match CdpBrowserBackend::auto_detect_with_user_data_dir(user_data_dir) {
            Some(backend) => Self::with_artifacts_root(Arc::new(backend), artifacts_root),
            None => Self::unavailable_in_dir(artifacts_root),
        }
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.backend_name()
    }

    pub fn is_available(&self) -> bool {
        self.backend.is_available()
    }

    pub fn artifacts(&self) -> &BrowserArtifactStore {
        &self.artifacts
    }

    /// Resolves an opaque `resource://browser/screenshots/<sha256>.png` reference to its local
    /// PNG file path for trusted host UI presentation.
    pub fn resolve_screenshot_path(&self, opaque_ref: &str) -> Result<PathBuf, BrowserError> {
        self.artifacts.resolve_screenshot_path(opaque_ref)
    }

    /// Explicitly shuts down the managed browser backend process (if any).
    pub fn shutdown(&self) {
        self.backend.shutdown();
    }

    /// Switches between visible browser window takeover (`visible == true`) and headless mode
    /// (`visible == false`). Returns `Ok(true)` when a visible window is active, or `Ok(false)`
    /// when running headless.
    pub fn set_visible_window(&self, visible: bool) -> Result<bool, BrowserError> {
        let _reg = self.inner.lock().expect("browser session mutex poisoned");
        let resulting_headless = self.backend.set_headless(!visible)?;
        Ok(!resulting_headless)
    }

    /// Returns `true` when the browser backend is configured for visible window takeover.
    pub fn is_visible_window(&self) -> bool {
        !self.backend.is_headless()
    }

    /// Enables or disables local dev server navigation (`localhost`, `127.0.0.1`, `[::1]`)
    /// at runtime while keeping cloud metadata and private LAN addresses blocked.
    pub fn set_allow_localhost(&self, allow: bool) -> bool {
        self.backend.set_allow_localhost(allow)
    }

    /// Returns `true` when explicit localhost dev server navigation is permitted.
    pub fn is_allow_localhost(&self) -> bool {
        self.backend.is_allow_localhost()
    }

    /// Resizes the browser viewport to `(width, height)` across active tabs.
    pub fn set_viewport(&self, width: u32, height: u32) -> Result<(u32, u32), BrowserError> {
        let _reg = self.inner.lock().expect("browser session mutex poisoned");
        self.backend.set_viewport(width, height)
    }

    /// Resizes the browser viewport with an explicit HiDPI scale factor.
    pub fn set_viewport_with_scale(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<(u32, u32), BrowserError> {
        let _reg = self.inner.lock().expect("browser session mutex poisoned");
        self.backend
            .set_viewport_with_scale(width, height, device_scale_factor)
    }

    /// Starts live in-memory screencast streaming for `scope`.
    pub fn start_screencast(&self, scope: &BrowserScope) -> Result<(), BrowserError> {
        validate_scope(scope)?;
        let _reg = self.inner.lock().expect("browser session mutex poisoned");
        self.backend.start_screencast(scope)
    }

    /// Stops live screencast streaming for `scope`.
    pub fn stop_screencast(&self, scope: &BrowserScope) -> Result<(), BrowserError> {
        validate_scope(scope)?;
        let _reg = self.inner.lock().expect("browser session mutex poisoned");
        self.backend.stop_screencast(scope)
    }

    /// Polls and returns the latest in-memory screencast frame for `scope`, if any.
    pub fn take_latest_screencast_frame(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<BrowserScreencastFrame>, BrowserError> {
        validate_scope(scope)?;
        let _reg = self.inner.lock().expect("browser session mutex poisoned");
        self.backend.take_latest_screencast_frame(scope)
    }

    /// Evaluates a JavaScript expression in `scope`'s console and logs the result.
    pub fn evaluate_console(
        &self,
        scope: &BrowserScope,
        expression: &str,
    ) -> Result<BrowserConsoleLogEntry, BrowserError> {
        validate_scope(scope)?;
        if expression.trim().is_empty() {
            return Err(BrowserError::InvalidInput(
                "console expression must not be empty".to_owned(),
            ));
        }
        let _reg = self.inner.lock().expect("browser session mutex poisoned");
        self.backend.evaluate_console(scope, expression)
    }

    /// Returns the currently configured `(width, height)` viewport dimensions.
    pub fn viewport(&self) -> (u32, u32) {
        self.backend.viewport()
    }

    /// Captures a fresh screenshot for `scope` if the surface is marked dirty (e.g. after batched
    /// `PointerMove` events or viewport resize), updating `BrowserState` when captured.
    pub fn capture_viewport_if_dirty(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<BrowserState>, BrowserError> {
        validate_scope(scope)?;
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        if !reg.states.contains_key(scope) {
            return Err(BrowserError::ScopeNotFound {
                scope: scope.clone(),
            });
        }
        let Some(mut outcome) = self.backend.capture_viewport_outcome_if_dirty(scope)? else {
            return Ok(None);
        };
        self.artifacts.materialize_page(&mut outcome.page)?;
        let updated = {
            let state = reg.states.get_mut(scope).expect("scope ensured above");
            state.page_version = state.page_version.saturating_add(1);
            if state.control == BrowserControl::Human {
                outcome.page.targets.clear();
            }
            state.page = outcome.page;
            state.clone()
        };
        enqueue_host_requests(&mut reg, &updated, outcome.host_requests);
        Ok(Some(updated))
    }

    /// Returns up to `limit` most recent console log entries for `scope`.
    pub fn console_logs(&self, scope: &BrowserScope, limit: usize) -> Vec<BrowserConsoleLogEntry> {
        self.backend.console_logs(scope, limit)
    }

    /// Returns up to `limit` most recent network request/response/failure logs for `scope`.
    pub fn network_logs(&self, scope: &BrowserScope, limit: usize) -> Vec<BrowserNetworkLogEntry> {
        self.backend.network_logs(scope, limit)
    }

    /// Clears buffered console and network log entries for `scope`.
    pub fn clear_logs(&self, scope: &BrowserScope) {
        self.backend.clear_logs(scope);
    }

    /// Returns the latest plain-text body excerpt captured for `scope`, if available.
    pub fn page_text_excerpt(&self, scope: &BrowserScope) -> Option<String> {
        self.backend.page_text_excerpt(scope)
    }

    pub fn state(&self, scope: &BrowserScope) -> Option<BrowserState> {
        let reg = self.inner.lock().expect("browser session mutex poisoned");
        reg.states.get(scope).cloned()
    }

    pub fn list_states(&self) -> Vec<BrowserState> {
        let reg = self.inner.lock().expect("browser session mutex poisoned");
        reg.states.values().cloned().collect()
    }

    pub fn open_scope_count(&self) -> usize {
        let reg = self.inner.lock().expect("browser session mutex poisoned");
        reg.states.len()
    }

    /// Lists currently valid pending host requests awaiting trusted host UI decision.
    pub fn pending_host_requests(&self) -> Vec<BrowserHostRequest> {
        let reg = self.inner.lock().expect("browser session mutex poisoned");
        reg.pending_host_requests
            .values()
            .filter(|req| is_host_request_current(&reg.states, req))
            .cloned()
            .collect()
    }

    /// Lists currently valid pending host requests for `scope`.
    pub fn pending_host_requests_for_scope(&self, scope: &BrowserScope) -> Vec<BrowserHostRequest> {
        let reg = self.inner.lock().expect("browser session mutex poisoned");
        reg.pending_host_requests
            .values()
            .filter(|req| &req.scope == scope && is_host_request_current(&reg.states, req))
            .cloned()
            .collect()
    }

    /// Opens `scope` in `BrowserControl::Agent` if not already open.
    pub fn open_scope(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        validate_scope(scope)?;
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        if let Some(existing) = reg.states.get(scope) {
            return Ok(existing.clone());
        }
        let mut page = self.backend.open_scope(scope)?;
        self.artifacts.materialize_page(&mut page)?;

        let lifecycle = reg
            .last_lifecycle
            .get(scope)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        reg.last_lifecycle.insert(scope.clone(), lifecycle);

        let state = BrowserState {
            scope: scope.clone(),
            lifecycle,
            page_version: 1,
            control: BrowserControl::Agent,
            page,
        };
        reg.states.insert(scope.clone(), state.clone());
        Ok(state)
    }

    /// Closes `scope`, invalidating pending host requests and recording its retired lifecycle.
    pub fn close_scope(&self, scope: &BrowserScope) -> Result<(), BrowserError> {
        validate_scope(scope)?;
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        if !reg.states.contains_key(scope) {
            if !self.backend.is_available() {
                return self.backend.close_scope(scope);
            }
            return Err(BrowserError::ScopeNotFound {
                scope: scope.clone(),
            });
        }
        self.backend.close_scope(scope)?;
        if let Some(removed) = reg.states.remove(scope) {
            reg.last_lifecycle.insert(scope.clone(), removed.lifecycle);
        }
        clear_scope_host_requests(&mut reg.pending_host_requests, scope);
        Ok(())
    }

    /// Executes a versioned Agent [`BrowserRequest`], enforcing [`BrowserControl::Agent`] and
    /// rejecting stale `lifecycle` or `page_version`.
    pub fn execute_agent_request(
        &self,
        request: &BrowserRequest,
    ) -> Result<BrowserState, BrowserError> {
        validate_scope(&request.scope)?;
        validate_operation(&request.operation)?;

        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        if !reg.states.contains_key(&request.scope) {
            if !self.backend.is_available() {
                return self
                    .backend
                    .execute(&request.scope, &request.operation)
                    .map(|_| unreachable!("unavailable backend always fails"));
            }
            return Err(BrowserError::ScopeNotFound {
                scope: request.scope.clone(),
            });
        }

        execute_agent_request_locked(&mut reg, self.backend.as_ref(), &self.artifacts, request)
    }

    /// Opens `scope` if not yet open, or observes the current [`BrowserState`] under Agent control.
    pub fn observe(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        validate_scope(scope)?;
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        if let Some(existing) = reg.states.get(scope).cloned() {
            let request = BrowserRequest {
                scope: scope.clone(),
                lifecycle: existing.lifecycle,
                page_version: existing.page_version,
                operation: BrowserOperation::Observe,
            };
            return execute_agent_request_locked(
                &mut reg,
                self.backend.as_ref(),
                &self.artifacts,
                &request,
            );
        }

        let mut page = self.backend.open_scope(scope)?;
        self.artifacts.materialize_page(&mut page)?;
        let lifecycle = reg
            .last_lifecycle
            .get(scope)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        reg.last_lifecycle.insert(scope.clone(), lifecycle);

        let state = BrowserState {
            scope: scope.clone(),
            lifecycle,
            page_version: 1,
            control: BrowserControl::Agent,
            page,
        };
        reg.states.insert(scope.clone(), state.clone());
        Ok(state)
    }

    /// Convenience wrapper observing `scope` with explicit `lifecycle` and `page_version` check.
    pub fn observe_versioned(
        &self,
        scope: &BrowserScope,
        lifecycle: u64,
        page_version: u64,
    ) -> Result<BrowserState, BrowserError> {
        self.execute_agent_request(&BrowserRequest {
            scope: scope.clone(),
            lifecycle,
            page_version,
            operation: BrowserOperation::Observe,
        })
    }

    /// Convenience wrapper navigating an open Agent-controlled `scope` to `url`.
    pub fn navigate(
        &self,
        scope: &BrowserScope,
        url: impl Into<String>,
    ) -> Result<BrowserState, BrowserError> {
        self.act(scope, BrowserOperation::Navigate { url: url.into() })
    }

    /// Convenience wrapper navigating `scope` with explicit `lifecycle` and `page_version` check.
    pub fn navigate_versioned(
        &self,
        scope: &BrowserScope,
        lifecycle: u64,
        page_version: u64,
        url: impl Into<String>,
    ) -> Result<BrowserState, BrowserError> {
        self.execute_agent_request(&BrowserRequest {
            scope: scope.clone(),
            lifecycle,
            page_version,
            operation: BrowserOperation::Navigate { url: url.into() },
        })
    }

    /// Convenience wrapper executing `operation` on an open Agent-controlled `scope`.
    pub fn act(
        &self,
        scope: &BrowserScope,
        operation: BrowserOperation,
    ) -> Result<BrowserState, BrowserError> {
        validate_scope(scope)?;
        validate_operation(&operation)?;

        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        let Some(existing) = reg.states.get(scope).cloned() else {
            if !self.backend.is_available() {
                return self
                    .backend
                    .execute(scope, &operation)
                    .map(|_| unreachable!("unavailable backend always fails"));
            }
            return Err(BrowserError::ScopeNotFound {
                scope: scope.clone(),
            });
        };
        let request = BrowserRequest {
            scope: scope.clone(),
            lifecycle: existing.lifecycle,
            page_version: existing.page_version,
            operation,
        };
        execute_agent_request_locked(&mut reg, self.backend.as_ref(), &self.artifacts, &request)
    }

    /// Convenience wrapper executing `operation` with explicit `lifecycle` and `page_version` check.
    pub fn act_versioned(
        &self,
        scope: &BrowserScope,
        lifecycle: u64,
        page_version: u64,
        operation: BrowserOperation,
    ) -> Result<BrowserState, BrowserError> {
        self.execute_agent_request(&BrowserRequest {
            scope: scope.clone(),
            lifecycle,
            page_version,
            operation,
        })
    }

    pub fn back(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        self.act(scope, BrowserOperation::Back)
    }

    pub fn forward(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        self.act(scope, BrowserOperation::Forward)
    }

    pub fn reload(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        self.act(scope, BrowserOperation::Reload)
    }

    pub fn screenshot(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        self.act(scope, BrowserOperation::Screenshot)
    }

    /// Dispatches a keyboard key press on an open Agent-controlled `scope`.
    pub fn press_key(
        &self,
        scope: &BrowserScope,
        key: impl AsRef<str>,
    ) -> Result<BrowserState, BrowserError> {
        validate_scope(scope)?;
        let key = key.as_ref().trim();
        if key.is_empty() {
            return Err(BrowserError::InvalidInput(
                "browser key must not be empty".to_owned(),
            ));
        }
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        let Some(existing) = reg.states.get(scope).cloned() else {
            if !self.backend.is_available() {
                return self
                    .backend
                    .press_key(scope, key)
                    .map(|_| unreachable!("unavailable backend always fails"));
            }
            return Err(BrowserError::ScopeNotFound {
                scope: scope.clone(),
            });
        };
        execute_key_locked(
            &mut reg,
            self.backend.as_ref(),
            &self.artifacts,
            scope,
            existing.lifecycle,
            existing.page_version,
            key,
        )
    }

    /// Dispatches a keyboard key press with explicit `lifecycle` and `page_version` check.
    pub fn press_key_versioned(
        &self,
        scope: &BrowserScope,
        lifecycle: u64,
        page_version: u64,
        key: impl AsRef<str>,
    ) -> Result<BrowserState, BrowserError> {
        validate_scope(scope)?;
        let key = key.as_ref().trim();
        if key.is_empty() {
            return Err(BrowserError::InvalidInput(
                "browser key must not be empty".to_owned(),
            ));
        }
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        if !reg.states.contains_key(scope) {
            if !self.backend.is_available() {
                return self
                    .backend
                    .press_key(scope, key)
                    .map(|_| unreachable!("unavailable backend always fails"));
            }
            return Err(BrowserError::ScopeNotFound {
                scope: scope.clone(),
            });
        }
        execute_key_locked(
            &mut reg,
            self.backend.as_ref(),
            &self.artifacts,
            scope,
            lifecycle,
            page_version,
            key,
        )
    }

    /// Trusted host UI operation (works in both Human and Agent control modes) for the desktop
    /// address bar and navigation toolbar.
    pub fn host_execute(
        &self,
        scope: &BrowserScope,
        operation: BrowserOperation,
    ) -> Result<BrowserState, BrowserError> {
        validate_scope(scope)?;
        validate_operation(&operation)?;
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        if !reg.states.contains_key(scope) {
            let mut page = self.backend.open_scope(scope)?;
            self.artifacts.materialize_page(&mut page)?;
            let lifecycle = reg
                .last_lifecycle
                .get(scope)
                .copied()
                .unwrap_or(0)
                .saturating_add(1);
            reg.last_lifecycle.insert(scope.clone(), lifecycle);
            reg.states.insert(
                scope.clone(),
                BrowserState {
                    scope: scope.clone(),
                    lifecycle,
                    page_version: 1,
                    control: BrowserControl::Agent,
                    page,
                },
            );
        }

        let prev_page = reg
            .states
            .get(scope)
            .expect("scope ensured above")
            .page
            .clone();
        let mut outcome = self.backend.execute(scope, &operation)?;
        self.artifacts.materialize_page(&mut outcome.page)?;

        let state_changed = !matches!(operation, BrowserOperation::Observe)
            || page_structure_changed(&prev_page, &outcome.page);
        let updated = {
            let state = reg.states.get_mut(scope).expect("scope ensured above");
            if state_changed {
                state.page_version = state.page_version.saturating_add(1);
            }
            if state.control == BrowserControl::Human {
                outcome.page.targets.clear();
            }
            state.page = outcome.page;
            state.clone()
        };
        enqueue_host_requests(&mut reg, &updated, outcome.host_requests);
        Ok(updated)
    }

    pub fn host_navigate(
        &self,
        scope: &BrowserScope,
        url: impl Into<String>,
    ) -> Result<BrowserState, BrowserError> {
        self.host_execute(scope, BrowserOperation::Navigate { url: url.into() })
    }

    pub fn host_back(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        self.host_execute(scope, BrowserOperation::Back)
    }

    pub fn host_forward(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        self.host_execute(scope, BrowserOperation::Forward)
    }

    pub fn host_reload(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        self.host_execute(scope, BrowserOperation::Reload)
    }

    pub fn host_screenshot(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        self.host_execute(scope, BrowserOperation::Screenshot)
    }

    /// Trusted host interactive surface pointer event (works in both Human and Agent control modes).
    pub fn host_surface_pointer(
        &self,
        scope: &BrowserScope,
        mut input: BrowserSurfacePointerInput,
    ) -> Result<BrowserState, BrowserError> {
        if !input.u.is_finite() || !input.v.is_finite() {
            return Err(BrowserError::InvalidInput(
                "browser surface UV coordinates must be finite".to_owned(),
            ));
        }
        input.u = input.u.clamp(0.0, 1.0);
        input.v = input.v.clamp(0.0, 1.0);
        self.execute_host_surface(scope, |backend| {
            backend.dispatch_surface_pointer(scope, &input)
        })
    }

    /// Trusted host interactive surface wheel event (works in both Human and Agent control modes).
    pub fn host_surface_wheel(
        &self,
        scope: &BrowserScope,
        mut input: BrowserSurfaceWheelInput,
    ) -> Result<BrowserState, BrowserError> {
        if !input.u.is_finite() || !input.v.is_finite() {
            return Err(BrowserError::InvalidInput(
                "browser surface UV coordinates must be finite".to_owned(),
            ));
        }
        if !input.delta_x.is_finite() || !input.delta_y.is_finite() {
            return Err(BrowserError::InvalidInput(
                "browser surface wheel deltas must be finite".to_owned(),
            ));
        }
        input.u = input.u.clamp(0.0, 1.0);
        input.v = input.v.clamp(0.0, 1.0);
        self.execute_host_surface(scope, |backend| {
            backend.dispatch_surface_wheel(scope, &input)
        })
    }

    /// Trusted host interactive surface keyboard key event (works in both Human and Agent control modes).
    pub fn host_surface_key(
        &self,
        scope: &BrowserScope,
        mut input: BrowserSurfaceKeyInput,
    ) -> Result<BrowserState, BrowserError> {
        let trimmed = input.key.trim().to_owned();
        if trimmed.is_empty() {
            return Err(BrowserError::InvalidInput(
                "browser surface key must not be empty".to_owned(),
            ));
        }
        input.key = trimmed;
        self.execute_host_surface(scope, |backend| backend.dispatch_surface_key(scope, &input))
    }

    /// Trusted host interactive surface UTF-8 text insertion (works in both Human and Agent control modes).
    pub fn host_surface_text(
        &self,
        scope: &BrowserScope,
        text: &str,
    ) -> Result<BrowserState, BrowserError> {
        if text.is_empty() {
            return Err(BrowserError::InvalidInput(
                "browser surface text must not be empty".to_owned(),
            ));
        }
        self.execute_host_surface(scope, |backend| backend.dispatch_surface_text(scope, text))
    }

    /// Trusted host interactive surface IME composition update/end event.
    pub fn host_surface_composition(
        &self,
        scope: &BrowserScope,
        input: BrowserSurfaceCompositionInput,
    ) -> Result<BrowserState, BrowserError> {
        self.execute_host_surface(scope, |backend| {
            backend.dispatch_surface_composition(scope, &input)
        })
    }

    fn execute_host_surface<F>(
        &self,
        scope: &BrowserScope,
        dispatch: F,
    ) -> Result<BrowserState, BrowserError>
    where
        F: FnOnce(&dyn BrowserBackend) -> Result<BrowserBackendOutcome, BrowserError>,
    {
        validate_scope(scope)?;
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        if !reg.states.contains_key(scope) {
            let mut page = self.backend.open_scope(scope)?;
            self.artifacts.materialize_page(&mut page)?;
            let lifecycle = reg
                .last_lifecycle
                .get(scope)
                .copied()
                .unwrap_or(0)
                .saturating_add(1);
            reg.last_lifecycle.insert(scope.clone(), lifecycle);
            reg.states.insert(
                scope.clone(),
                BrowserState {
                    scope: scope.clone(),
                    lifecycle,
                    page_version: 1,
                    control: BrowserControl::Agent,
                    page,
                },
            );
        }

        let mut outcome = dispatch(self.backend.as_ref())?;
        self.artifacts.materialize_page(&mut outcome.page)?;

        let updated = {
            let state = reg.states.get_mut(scope).expect("scope ensured above");
            state.page_version = state.page_version.saturating_add(1);
            if outcome.page.screenshot_artifact.is_none() {
                outcome.page.screenshot_artifact = state.page.screenshot_artifact.clone();
            }
            if state.control == BrowserControl::Human {
                outcome.page.targets.clear();
            }
            state.page = outcome.page;
            state.clone()
        };
        enqueue_host_requests(&mut reg, &updated, outcome.host_requests);
        Ok(updated)
    }

    /// Switches `scope` to [`BrowserControl::Human`], bumps `lifecycle`, and clears pending
    /// host requests and cached targets for that scope.
    pub fn human_takeover(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        validate_scope(scope)?;
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        let Some(state) = reg.states.get_mut(scope) else {
            return Err(BrowserError::ScopeNotFound {
                scope: scope.clone(),
            });
        };
        state.control = BrowserControl::Human;
        state.lifecycle = state.lifecycle.saturating_add(1);
        state.page_version = state.page_version.saturating_add(1);
        state.page.targets.clear();
        let next_lifecycle = state.lifecycle;
        let snapshot = state.clone();
        reg.last_lifecycle.insert(scope.clone(), next_lifecycle);
        clear_scope_host_requests(&mut reg.pending_host_requests, scope);
        Ok(snapshot)
    }

    /// Explicit human action restoring [`BrowserControl::Agent`] on `scope` and bumping `page_version`.
    pub fn human_resume_agent(&self, scope: &BrowserScope) -> Result<BrowserState, BrowserError> {
        validate_scope(scope)?;
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        let Some(state) = reg.states.get_mut(scope) else {
            return Err(BrowserError::ScopeNotFound {
                scope: scope.clone(),
            });
        };
        state.control = BrowserControl::Agent;
        state.page_version = state.page_version.saturating_add(1);
        Ok(state.clone())
    }

    /// Restores a tab into [`BrowserControl::Human`] with cleared targets and a new lifecycle.
    /// Never restores Agent control or stale targets.
    pub fn restore_tab(
        &self,
        restoration: &BrowserTabRestoration,
    ) -> Result<BrowserState, BrowserError> {
        validate_scope(&restoration.scope)?;
        if restoration.url.trim().is_empty() {
            return Err(BrowserError::InvalidInput(
                "restoration url must not be empty".to_owned(),
            ));
        }

        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        let _ = self.backend.open_scope(&restoration.scope)?;
        let mut outcome = self.backend.execute(
            &restoration.scope,
            &BrowserOperation::Navigate {
                url: restoration.url.clone(),
            },
        )?;
        self.artifacts.materialize_page(&mut outcome.page)?;
        // Never restore targets or agent control on tab restoration.
        outcome.page.targets.clear();

        let prev_lifecycle = reg
            .states
            .get(&restoration.scope)
            .map(|state| state.lifecycle)
            .unwrap_or(0)
            .max(
                reg.last_lifecycle
                    .get(&restoration.scope)
                    .copied()
                    .unwrap_or(0),
            );
        let lifecycle = prev_lifecycle.saturating_add(1);
        reg.last_lifecycle
            .insert(restoration.scope.clone(), lifecycle);
        clear_scope_host_requests(&mut reg.pending_host_requests, &restoration.scope);

        let state = BrowserState {
            scope: restoration.scope.clone(),
            lifecycle,
            page_version: 1,
            control: BrowserControl::Human,
            page: outcome.page,
        };
        reg.states.insert(restoration.scope.clone(), state.clone());
        Ok(state)
    }

    /// Host-only authority method deciding a pending [`BrowserHostRequest`].
    /// Removes the pending request and rejects stale `lifecycle` or `page_version`.
    pub fn decide_host_request(
        &self,
        id: u64,
        decision: BrowserHostDecision,
    ) -> Result<BrowserHostDecisionReceipt, BrowserError> {
        let mut reg = self.inner.lock().expect("browser session mutex poisoned");
        let Some(request) = reg.pending_host_requests.remove(&id) else {
            return Err(BrowserError::HostRequestNotFound { request_id: id });
        };

        let Some(state) = reg.states.get(&request.scope) else {
            return Err(BrowserError::StaleHostRequest { request_id: id });
        };
        if request.lifecycle != state.lifecycle || request.page_version != state.page_version {
            return Err(BrowserError::StaleHostRequest { request_id: id });
        }

        validate_host_decision(&request.kind, &decision)?;
        if let Some(mut new_page) = self.backend.apply_host_decision(&request, &decision)?
            && let BrowserHostDecision::NewWindow { target_scope } = &decision
        {
            self.artifacts.materialize_page(&mut new_page)?;
            let lifecycle = reg
                .last_lifecycle
                .get(target_scope)
                .copied()
                .unwrap_or(0)
                .saturating_add(1);
            reg.last_lifecycle.insert(target_scope.clone(), lifecycle);
            reg.states.insert(
                target_scope.clone(),
                BrowserState {
                    scope: target_scope.clone(),
                    lifecycle,
                    page_version: 1,
                    control: BrowserControl::Agent,
                    page: new_page,
                },
            );
        }
        Ok(BrowserHostDecisionReceipt { request, decision })
    }
}

fn execute_key_locked(
    reg: &mut SessionRegistry,
    backend: &dyn BrowserBackend,
    artifacts: &BrowserArtifactStore,
    scope: &BrowserScope,
    lifecycle: u64,
    page_version: u64,
    key: &str,
) -> Result<BrowserState, BrowserError> {
    let (current_lifecycle, current_page_version, current_control) = {
        let state = reg
            .states
            .get(scope)
            .ok_or_else(|| BrowserError::ScopeNotFound {
                scope: scope.clone(),
            })?;
        (state.lifecycle, state.page_version, state.control)
    };
    if current_control != BrowserControl::Agent {
        return Err(BrowserError::HumanControlActive {
            scope: scope.clone(),
        });
    }
    if lifecycle != current_lifecycle || page_version != current_page_version {
        return Err(BrowserError::StaleRequest {
            expected_lifecycle: current_lifecycle,
            expected_page_version: current_page_version,
            actual_lifecycle: lifecycle,
            actual_page_version: page_version,
        });
    }

    let mut outcome = backend.press_key(scope, key)?;
    artifacts.materialize_page(&mut outcome.page)?;
    let updated_state = {
        let state = reg
            .states
            .get_mut(scope)
            .expect("scope exists while session mutex is held");
        state.page_version = current_page_version.saturating_add(1);
        state.page = outcome.page;
        state.clone()
    };
    enqueue_host_requests(reg, &updated_state, outcome.host_requests);
    Ok(updated_state)
}

fn enqueue_host_requests(
    reg: &mut SessionRegistry,
    updated_state: &BrowserState,
    host_requests: Vec<BrowserHostRequestKind>,
) {
    for kind in host_requests {
        reg.next_host_request_id = reg.next_host_request_id.saturating_add(1);
        let id = reg.next_host_request_id;
        reg.pending_host_requests.insert(
            id,
            BrowserHostRequest {
                id,
                scope: updated_state.scope.clone(),
                lifecycle: updated_state.lifecycle,
                page_version: updated_state.page_version,
                kind,
            },
        );
    }
}

fn execute_agent_request_locked(
    reg: &mut SessionRegistry,
    backend: &dyn BrowserBackend,
    artifacts: &BrowserArtifactStore,
    request: &BrowserRequest,
) -> Result<BrowserState, BrowserError> {
    let (current_lifecycle, current_page_version, current_control, prev_page) = {
        let state = reg
            .states
            .get(&request.scope)
            .ok_or_else(|| BrowserError::ScopeNotFound {
                scope: request.scope.clone(),
            })?;
        (
            state.lifecycle,
            state.page_version,
            state.control,
            state.page.clone(),
        )
    };

    if current_control != BrowserControl::Agent {
        return Err(BrowserError::HumanControlActive {
            scope: request.scope.clone(),
        });
    }
    if request.lifecycle != current_lifecycle || request.page_version != current_page_version {
        return Err(BrowserError::StaleRequest {
            expected_lifecycle: current_lifecycle,
            expected_page_version: current_page_version,
            actual_lifecycle: request.lifecycle,
            actual_page_version: request.page_version,
        });
    }

    let mut outcome = backend.execute(&request.scope, &request.operation)?;
    artifacts.materialize_page(&mut outcome.page)?;

    let is_navigation = matches!(
        request.operation,
        BrowserOperation::Navigate { .. }
            | BrowserOperation::Back
            | BrowserOperation::Forward
            | BrowserOperation::Reload
    ) || outcome.page.url != prev_page.url;
    let state_changed = is_navigation
        || matches!(
            request.operation,
            BrowserOperation::Click { .. }
                | BrowserOperation::Type { .. }
                | BrowserOperation::Scroll { .. }
        )
        || page_structure_changed(&prev_page, &outcome.page);

    let next_page_version = if state_changed {
        current_page_version.saturating_add(1)
    } else {
        current_page_version
    };

    let updated_state = {
        let state = reg
            .states
            .get_mut(&request.scope)
            .expect("scope exists while session mutex is held");
        state.page_version = next_page_version;
        state.page = outcome.page;
        state.clone()
    };

    enqueue_host_requests(reg, &updated_state, outcome.host_requests);

    Ok(updated_state)
}

fn page_structure_changed(prev: &BrowserPage, next: &BrowserPage) -> bool {
    prev.url != next.url || prev.title != next.title || prev.targets != next.targets
}

fn is_host_request_current(
    states: &BTreeMap<BrowserScope, BrowserState>,
    request: &BrowserHostRequest,
) -> bool {
    states.get(&request.scope).is_some_and(|state| {
        state.lifecycle == request.lifecycle && state.page_version == request.page_version
    })
}

fn clear_scope_host_requests(
    pending: &mut BTreeMap<u64, BrowserHostRequest>,
    scope: &BrowserScope,
) {
    pending.retain(|_, req| &req.scope != scope);
}

fn validate_scope(scope: &BrowserScope) -> Result<(), BrowserError> {
    if scope.tab_id.trim().is_empty() {
        return Err(BrowserError::InvalidInput(
            "browser scope `tabId` must not be empty".to_owned(),
        ));
    }
    Ok(())
}

fn validate_operation(operation: &BrowserOperation) -> Result<(), BrowserError> {
    match operation {
        BrowserOperation::Navigate { url } => {
            if url.trim().is_empty() {
                return Err(BrowserError::InvalidInput(
                    "navigate `url` must not be empty".to_owned(),
                ));
            }
        }
        BrowserOperation::Click { target } => {
            if target.trim().is_empty() {
                return Err(BrowserError::InvalidInput(
                    "click `target` must not be empty".to_owned(),
                ));
            }
        }
        BrowserOperation::Type { target, .. } => {
            if target.trim().is_empty() {
                return Err(BrowserError::InvalidInput(
                    "type `target` must not be empty".to_owned(),
                ));
            }
        }
        BrowserOperation::Observe
        | BrowserOperation::Back
        | BrowserOperation::Forward
        | BrowserOperation::Reload
        | BrowserOperation::Scroll { .. }
        | BrowserOperation::Screenshot => {}
    }
    Ok(())
}

fn validate_host_decision(
    kind: &BrowserHostRequestKind,
    decision: &BrowserHostDecision,
) -> Result<(), BrowserError> {
    match (kind, decision) {
        (_, BrowserHostDecision::Reject) => Ok(()),
        (BrowserHostRequestKind::Download { .. }, BrowserHostDecision::Download { path }) => {
            if path.trim().is_empty() {
                return Err(BrowserError::InvalidInput(
                    "download decision path must not be empty".to_owned(),
                ));
            }
            Ok(())
        }
        (BrowserHostRequestKind::Upload { multiple }, BrowserHostDecision::Upload { paths }) => {
            if paths.is_empty() {
                return Err(BrowserError::InvalidInput(
                    "upload decision must include at least one path".to_owned(),
                ));
            }
            if !multiple && paths.len() > 1 {
                return Err(BrowserError::InvalidInput(
                    "upload request allows at most one file path".to_owned(),
                ));
            }
            if paths.iter().any(|path| path.trim().is_empty()) {
                return Err(BrowserError::InvalidInput(
                    "upload decision paths must not be empty".to_owned(),
                ));
            }
            Ok(())
        }
        (
            BrowserHostRequestKind::NewWindow { .. },
            BrowserHostDecision::NewWindow { target_scope },
        ) => validate_scope(target_scope),
        _ => Err(BrowserError::InvalidInput(
            "host decision kind does not match host request kind".to_owned(),
        )),
    }
}
