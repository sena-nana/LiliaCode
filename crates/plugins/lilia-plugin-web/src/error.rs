use thiserror::Error;

/// Errors returned by `web_fetch`, `web_search`, SSRF validation, or web config persistence.
#[derive(Debug, Error)]
pub enum WebError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("URL host `{host}` blocked by SSRF policy: {reason}")]
    SsrfBlocked { host: String, reason: String },
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("HTTP request failed (status={status:?}): {message}")]
    Http {
        status: Option<u16>,
        message: String,
    },
    #[error("request timed out after {timeout_ms}ms")]
    Timeout { timeout_ms: u64 },
    #[error("search provider `{provider}` failed: {message}")]
    ProviderError { provider: String, message: String },
    #[error("web credential error: {0}")]
    Credential(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl WebError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "web.invalid_url",
            Self::SsrfBlocked { .. } => "web.ssrf_blocked",
            Self::InvalidInput(_) => "web.invalid_input",
            Self::Http { .. } => "web.http_error",
            Self::Timeout { .. } => "web.timeout",
            Self::ProviderError { .. } => "web.search_provider_error",
            Self::Credential(_) => "web.credential_error",
            Self::Io(_) => "web.io_error",
            Self::Json(_) => "web.json_error",
        }
    }
}
