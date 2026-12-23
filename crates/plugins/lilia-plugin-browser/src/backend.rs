use std::collections::BTreeMap;

use lilia_contracts::{
    BrowserHostDecision, BrowserHostRequest, BrowserHostRequestKind, BrowserOperation, BrowserPage,
    BrowserScope,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Structured errors produced by the LiliaCode Browser Capability Seam.
#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("browser capability unavailable: {0}")]
    Unavailable(String),
    #[error("invalid browser input: {0}")]
    InvalidInput(String),
    #[error(
        "human control is active for browser scope `{}:{}:{}`; explicit human resume required",
        scope.project_id,
        scope.conversation_id,
        scope.tab_id
    )]
    HumanControlActive { scope: BrowserScope },
    #[error(
        "stale browser request (expected lifecycle={expected_lifecycle}, page_version={expected_page_version}; got lifecycle={actual_lifecycle}, page_version={actual_page_version})"
    )]
    StaleRequest {
        expected_lifecycle: u64,
        expected_page_version: u64,
        actual_lifecycle: u64,
        actual_page_version: u64,
    },
    #[error("stale browser host request `{request_id}`")]
    StaleHostRequest { request_id: u64 },
    #[error("browser host request `{request_id}` not found")]
    HostRequestNotFound { request_id: u64 },
    #[error(
        "browser scope `{}:{}:{}` is not open",
        scope.project_id,
        scope.conversation_id,
        scope.tab_id
    )]
    ScopeNotFound { scope: BrowserScope },
    #[error("invalid opaque browser resource ref `{0}`")]
    InvalidResourceRef(String),
    #[error("browser backend failure: {0}")]
    BackendFailure(String),
    #[error("browser artifact I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("browser serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

impl BrowserError {
    /// Returns a stable machine-readable error code aligned with Mutsuki AgentError codes.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "agent.provider_unavailable",
            Self::InvalidInput(_) => "agent.invalid_input",
            Self::HumanControlActive { .. } => "browser.human_control_active",
            Self::StaleRequest { .. } => "browser.stale_request",
            Self::StaleHostRequest { .. } => "browser.stale_host_request",
            Self::HostRequestNotFound { .. } => "browser.host_request_not_found",
            Self::ScopeNotFound { .. } => "browser.scope_not_found",
            Self::InvalidResourceRef(_) => "browser.invalid_resource_ref",
            Self::BackendFailure(_) => "browser.backend_failure",
            Self::Io(_) => "browser.io",
            Self::Serialization(_) => "browser.serialization",
        }
    }
}

/// Redacts query strings, fragments, and authority credentials from URLs before logging or summary formatting.
pub fn redact_url(value: &str) -> String {
    let without_navigation = value
        .char_indices()
        .find(|(_, character)| matches!(character, '?' | '#'))
        .map_or(value, |(index, _)| &value[..index]);
    let Some(authority_start) = without_navigation.find("://").map(|index| index + 3) else {
        return without_navigation.to_owned();
    };
    let authority_end = without_navigation[authority_start..]
        .find(['/', '\\'])
        .map_or(without_navigation.len(), |index| authority_start + index);
    let authority = &without_navigation[authority_start..authority_end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    format!(
        "{}{}{}",
        &without_navigation[..authority_start],
        host,
        &without_navigation[authority_end..]
    )
}

/// Pointer action kind forwarded from a host interactive surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserPointerEventKind {
    Down,
    Up,
    Move,
}

/// Mouse button forwarded from a host interactive surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserMouseButton {
    Left,
    Middle,
    Right,
}

/// Normalized pointer input targeting a rendered browser surface (`u, v` in `[0.0, 1.0]`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrowserSurfacePointerInput {
    pub u: f32,
    pub v: f32,
    pub button: BrowserMouseButton,
    pub kind: BrowserPointerEventKind,
    pub click_count: u8,
}

/// Normalized wheel/scroll input targeting a rendered browser surface (`u, v` in `[0.0, 1.0]`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrowserSurfaceWheelInput {
    pub u: f32,
    pub v: f32,
    pub delta_x: f32,
    pub delta_y: f32,
}

/// Keyboard key input forwarded from a host interactive surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSurfaceKeyInput {
    pub key: String,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

/// IME composition update/end event forwarded from a host interactive surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSurfaceCompositionInput {
    pub preedit: String,
    pub is_end: bool,
}

/// In-memory encoded viewport screencast frame streamed over CDP `Page.startScreencast`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserScreencastFrame {
    pub seq: u64,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Maps normalized surface UV coordinates to viewport pixel coordinates, rejecting non-finite
/// values and clamping `u`/`v` safely into `[0.0, 1.0]`.
pub fn map_surface_uv_to_viewport(
    u: f32,
    v: f32,
    viewport_width: u32,
    viewport_height: u32,
) -> Result<(f64, f64), BrowserError> {
    if !u.is_finite() || !v.is_finite() {
        return Err(BrowserError::InvalidInput(
            "browser surface UV coordinates must be finite".to_owned(),
        ));
    }
    let clamped_u = f64::from(u.clamp(0.0, 1.0));
    let clamped_v = f64::from(v.clamp(0.0, 1.0));
    Ok((
        f64::from(viewport_width) * clamped_u,
        f64::from(viewport_height) * clamped_v,
    ))
}

/// Result returned by a [`BrowserBackend`] after executing an operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserBackendOutcome {
    pub page: BrowserPage,
    #[serde(default)]
    pub host_requests: Vec<BrowserHostRequestKind>,
}

/// Redacted browser console log entry captured from CDP `Runtime.consoleAPICalled`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserConsoleLogEntry {
    pub level: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default)]
    pub timestamp_ms: u64,
}

/// Redacted browser network request/response/failure summary captured from CDP `Network.*`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserNetworkLogEntry {
    pub request_id: String,
    pub method: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_headers: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<BTreeMap<String, String>>,
}

impl BrowserBackendOutcome {
    /// Wraps an updated [`BrowserPage`] with no pending host requests.
    pub fn new(page: BrowserPage) -> Self {
        Self {
            page,
            host_requests: Vec::new(),
        }
    }

    /// Wraps an updated [`BrowserPage`] alongside newly emitted host requests.
    pub fn with_host_requests(
        page: BrowserPage,
        host_requests: Vec<BrowserHostRequestKind>,
    ) -> Self {
        Self {
            page,
            host_requests,
        }
    }
}

/// Native WebSurface capability seam implemented by the host or test doubles.
pub trait BrowserBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;

    fn is_available(&self) -> bool;

    fn open_scope(&self, scope: &BrowserScope) -> Result<BrowserPage, BrowserError>;

    fn execute(
        &self,
        scope: &BrowserScope,
        op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError>;

    /// Dispatches a keyboard key press (e.g. `Enter`, `Tab`, `Escape`, `ArrowDown`) to the active
    /// element in `scope`. Backends that do not support keyboard synthesis return an error.
    fn press_key(
        &self,
        _scope: &BrowserScope,
        _key: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(BrowserError::InvalidInput(
            "keyboard press is not supported by this browser backend".to_owned(),
        ))
    }

    /// Dispatches a pointer event (down/up/move) mapped from normalized surface coordinates `(u, v)`.
    fn dispatch_surface_pointer(
        &self,
        _scope: &BrowserScope,
        _input: &BrowserSurfacePointerInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(BrowserError::InvalidInput(
            "surface pointer input is not supported by this browser backend".to_owned(),
        ))
    }

    /// Dispatches a mouse wheel event mapped from normalized surface coordinates `(u, v)`.
    fn dispatch_surface_wheel(
        &self,
        _scope: &BrowserScope,
        _input: &BrowserSurfaceWheelInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(BrowserError::InvalidInput(
            "surface wheel input is not supported by this browser backend".to_owned(),
        ))
    }

    /// Dispatches a keyboard key event with modifiers to the active element in `scope`.
    fn dispatch_surface_key(
        &self,
        _scope: &BrowserScope,
        _input: &BrowserSurfaceKeyInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(BrowserError::InvalidInput(
            "surface key input is not supported by this browser backend".to_owned(),
        ))
    }

    /// Inserts UTF-8 text into the currently focused element in `scope`.
    fn dispatch_surface_text(
        &self,
        _scope: &BrowserScope,
        _text: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(BrowserError::InvalidInput(
            "surface text input is not supported by this browser backend".to_owned(),
        ))
    }

    /// Updates or commits an active IME composition string on the focused element in `scope`.
    fn dispatch_surface_composition(
        &self,
        _scope: &BrowserScope,
        _input: &BrowserSurfaceCompositionInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(BrowserError::InvalidInput(
            "surface IME composition is not supported by this browser backend".to_owned(),
        ))
    }

    /// Evaluates a developer console expression on the page in `scope` and records the result.
    fn evaluate_console(
        &self,
        _scope: &BrowserScope,
        _expression: &str,
    ) -> Result<BrowserConsoleLogEntry, BrowserError> {
        Err(BrowserError::InvalidInput(
            "browser console evaluation is not supported by this browser backend".to_owned(),
        ))
    }

    /// Returns the latest plain-text body excerpt observed in `scope`, if captured by the backend.
    fn page_text_excerpt(&self, _scope: &BrowserScope) -> Option<String> {
        None
    }

    /// Applies a trusted host UI decision (Approve Download/Upload/NewWindow or Reject) inside
    /// the browser engine. Returns `Ok(Some(BrowserPage))` if a `NewWindow` decision opened and
    /// navigated a new tab for `target_scope`.
    fn apply_host_decision(
        &self,
        _request: &BrowserHostRequest,
        _decision: &BrowserHostDecision,
    ) -> Result<Option<BrowserPage>, BrowserError> {
        Ok(None)
    }

    fn close_scope(&self, scope: &BrowserScope) -> Result<(), BrowserError>;

    /// Switches between headless (`true`) and visible window (`false`) browser modes.
    /// Returns the resulting headless state (`true` = headless, `false` = visible window).
    fn set_headless(&self, _headless: bool) -> Result<bool, BrowserError> {
        Ok(true)
    }

    /// Returns `true` when the browser backend is configured to run headless.
    fn is_headless(&self) -> bool {
        true
    }

    /// Enables or disables local dev server navigation (`localhost`, `127.0.0.1`, `[::1]`) at runtime
    /// while keeping cloud metadata and private LAN ranges strictly blocked.
    fn set_allow_localhost(&self, _allow: bool) -> bool {
        false
    }

    /// Returns `true` when explicit localhost dev server navigation is permitted.
    fn is_allow_localhost(&self) -> bool {
        false
    }

    /// Resizes the active browser viewport (clamped to valid bounds) and applies CDP
    /// `Emulation.setDeviceMetricsOverride` across open tabs.
    fn set_viewport(&self, width: u32, height: u32) -> Result<(u32, u32), BrowserError> {
        Ok((width.clamp(320, 3840), height.clamp(240, 2160)))
    }

    /// Resizes the active browser viewport with an explicit HiDPI `device_scale_factor`.
    fn set_viewport_with_scale(
        &self,
        width: u32,
        height: u32,
        _device_scale_factor: f64,
    ) -> Result<(u32, u32), BrowserError> {
        self.set_viewport(width, height)
    }

    /// Starts in-memory CDP screencast streaming for `scope`.
    fn start_screencast(&self, _scope: &BrowserScope) -> Result<(), BrowserError> {
        Ok(())
    }

    /// Stops CDP screencast streaming for `scope`.
    fn stop_screencast(&self, _scope: &BrowserScope) -> Result<(), BrowserError> {
        Ok(())
    }

    /// Drains pending events and returns the latest in-memory screencast frame for `scope`, if any.
    fn take_latest_screencast_frame(
        &self,
        _scope: &BrowserScope,
    ) -> Result<Option<BrowserScreencastFrame>, BrowserError> {
        Ok(None)
    }

    /// Returns the currently configured `(width, height)` viewport dimensions.
    fn viewport(&self) -> (u32, u32) {
        (1280, 800)
    }

    /// Captures a fresh screenshot + page snapshot for `scope` if the surface is marked dirty
    /// (for example after batched `PointerMove` events), returning `Ok(None)` when clean.
    fn capture_viewport_if_dirty(
        &self,
        _scope: &BrowserScope,
    ) -> Result<Option<BrowserPage>, BrowserError> {
        Ok(None)
    }

    /// Dirty viewport refresh returning both the updated page snapshot and any queued host requests.
    fn capture_viewport_outcome_if_dirty(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<BrowserBackendOutcome>, BrowserError> {
        Ok(self
            .capture_viewport_if_dirty(scope)?
            .map(|page| BrowserBackendOutcome {
                page,
                host_requests: Vec::new(),
            }))
    }

    /// Returns up to `limit` most recent console log entries for `scope`.
    fn console_logs(&self, _scope: &BrowserScope, _limit: usize) -> Vec<BrowserConsoleLogEntry> {
        Vec::new()
    }

    /// Returns up to `limit` most recent network request/response/failure entries for `scope`.
    fn network_logs(&self, _scope: &BrowserScope, _limit: usize) -> Vec<BrowserNetworkLogEntry> {
        Vec::new()
    }

    /// Clears buffered console and network log entries for `scope`.
    fn clear_logs(&self, _scope: &BrowserScope) {}

    /// Shuts down any underlying browser process managed by this backend.
    fn shutdown(&self) {}
}

/// Production default backend when no native WebSurface is attached; fails loud on all operations.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableBrowserBackend;

impl UnavailableBrowserBackend {
    fn unavailable_error() -> BrowserError {
        BrowserError::Unavailable("no native WebSurface browser backend is attached".to_owned())
    }
}

impl BrowserBackend for UnavailableBrowserBackend {
    fn backend_name(&self) -> &'static str {
        "unavailable"
    }

    fn is_available(&self) -> bool {
        false
    }

    fn open_scope(&self, _scope: &BrowserScope) -> Result<BrowserPage, BrowserError> {
        Err(Self::unavailable_error())
    }

    fn execute(
        &self,
        _scope: &BrowserScope,
        _op: &BrowserOperation,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(Self::unavailable_error())
    }

    fn press_key(
        &self,
        _scope: &BrowserScope,
        _key: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(Self::unavailable_error())
    }

    fn dispatch_surface_pointer(
        &self,
        _scope: &BrowserScope,
        _input: &BrowserSurfacePointerInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(Self::unavailable_error())
    }

    fn dispatch_surface_wheel(
        &self,
        _scope: &BrowserScope,
        _input: &BrowserSurfaceWheelInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(Self::unavailable_error())
    }

    fn dispatch_surface_key(
        &self,
        _scope: &BrowserScope,
        _input: &BrowserSurfaceKeyInput,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(Self::unavailable_error())
    }

    fn dispatch_surface_text(
        &self,
        _scope: &BrowserScope,
        _text: &str,
    ) -> Result<BrowserBackendOutcome, BrowserError> {
        Err(Self::unavailable_error())
    }

    fn close_scope(&self, _scope: &BrowserScope) -> Result<(), BrowserError> {
        Err(Self::unavailable_error())
    }
}
