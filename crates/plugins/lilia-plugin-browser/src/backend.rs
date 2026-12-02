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
        scope.task_id,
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
        scope.task_id,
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
        .find('/')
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

/// Result returned by a [`BrowserBackend`] after executing an operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserBackendOutcome {
    pub page: BrowserPage,
    #[serde(default)]
    pub host_requests: Vec<BrowserHostRequestKind>,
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

    fn close_scope(&self, _scope: &BrowserScope) -> Result<(), BrowserError> {
        Err(Self::unavailable_error())
    }
}
