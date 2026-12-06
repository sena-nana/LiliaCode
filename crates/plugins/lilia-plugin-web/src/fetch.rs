use std::io::Read;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION, USER_AGENT};
use serde::{Deserialize, Serialize};

use crate::error::WebError;
use crate::html::html_to_markdown;
use crate::ssrf::{
    SsrfPolicy, build_ssrf_http_client, validate_and_resolve_parsed_url, validate_and_resolve_url,
};

pub const DEFAULT_MAX_FETCH_BYTES: usize = 256 * 1024;
pub const DEFAULT_FETCH_TIMEOUT_MS: u64 = 20_000;
const MAX_REDIRECTS: usize = 5;
const DEFAULT_USER_AGENT: &str = "LiliaCode-WebFetch/0.1 (+https://liliacode.dev)";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebFetchRequest {
    pub url: String,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub extract_markdown: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebCitation {
    pub title: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snippet: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebFetchResult {
    pub url: String,
    pub final_url: String,
    pub status_code: u16,
    pub content_type: String,
    pub title: Option<String>,
    pub content: String,
    pub bytes_read: usize,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<WebCitation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebFetchLimits {
    pub max_bytes: usize,
    pub max_timeout_ms: u64,
    pub ssrf_policy: SsrfPolicy,
}

impl Default for WebFetchLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_FETCH_BYTES,
            max_timeout_ms: DEFAULT_FETCH_TIMEOUT_MS,
            ssrf_policy: SsrfPolicy::strict(),
        }
    }
}

/// Fetches a web resource via HTTP(S) GET with SSRF protection, redirect validation,
/// bounded streaming byte capture, timeout enforcement, and HTML-to-Markdown extraction.
pub fn fetch_url(
    request: &WebFetchRequest,
    limits: WebFetchLimits,
) -> Result<WebFetchResult, WebError> {
    if limits.max_bytes == 0 {
        return Err(WebError::InvalidInput(
            "max_bytes limit must be greater than zero".into(),
        ));
    }
    if limits.max_timeout_ms == 0 {
        return Err(WebError::InvalidInput(
            "max_timeout_ms limit must be greater than zero".into(),
        ));
    }
    if request.max_bytes == Some(0) {
        return Err(WebError::InvalidInput(
            "max_bytes must be greater than zero".into(),
        ));
    }
    if request.timeout_ms == Some(0) {
        return Err(WebError::InvalidInput(
            "timeout_ms must be greater than zero".into(),
        ));
    }

    let (initial_target, initial_addrs) =
        validate_and_resolve_url(&request.url, limits.ssrf_policy)?;
    let max_bytes = request
        .max_bytes
        .unwrap_or(limits.max_bytes)
        .min(limits.max_bytes);
    let timeout_ms = request
        .timeout_ms
        .unwrap_or(limits.max_timeout_ms)
        .min(limits.max_timeout_ms);
    let extract_markdown = request.extract_markdown.unwrap_or(true);

    let ssrf_policy = limits.ssrf_policy;
    let mut current_url = initial_target.clone();
    let mut current_addrs = initial_addrs;
    let mut redirects_followed = 0usize;

    let response = loop {
        let client = build_ssrf_http_client(
            Duration::from_millis(timeout_ms),
            &current_url,
            &current_addrs,
        )?;

        let resp = client
            .get(current_url.clone())
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .header(
                ACCEPT,
                "text/html,application/xhtml+xml,text/markdown,text/plain,application/json;q=0.9,*/*;q=0.5",
            )
            .send()
            .map_err(|err| map_reqwest_error(err, timeout_ms))?;

        if resp.status().is_redirection() {
            let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
                break resp;
            };
            if redirects_followed >= MAX_REDIRECTS {
                return Err(WebError::Http {
                    status: Some(resp.status().as_u16()),
                    message: "too many HTTP redirects".into(),
                });
            }
            let next_url = current_url
                .join(loc)
                .map_err(|err| WebError::InvalidUrl(err.to_string()))?;
            let next_addrs = validate_and_resolve_parsed_url(&next_url, ssrf_policy)?;
            current_url = next_url;
            current_addrs = next_addrs;
            redirects_followed += 1;
            continue;
        }
        break resp;
    };

    let status_code = response.status().as_u16();
    let final_url = response.url().clone();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();

    if !response.status().is_success() {
        return Err(WebError::Http {
            status: Some(status_code),
            message: format!("HTTP GET `{final_url}` returned status {status_code}"),
        });
    }

    let ct_lower = content_type.to_ascii_lowercase();
    let is_html = ct_lower.contains("text/html") || ct_lower.contains("application/xhtml+xml");
    let is_text_like = is_html
        || ct_lower.starts_with("text/")
        || ct_lower.contains("application/json")
        || ct_lower.contains("application/xml")
        || ct_lower.contains("+json")
        || ct_lower.contains("+xml");
    if !is_text_like {
        return Err(WebError::Http {
            status: Some(status_code),
            message: format!("unsupported binary content-type `{content_type}`"),
        });
    }

    let mut limited = response.take((max_bytes as u64).saturating_add(1));
    let mut raw_bytes = Vec::new();
    limited
        .read_to_end(&mut raw_bytes)
        .map_err(|err| WebError::Http {
            status: Some(status_code),
            message: format!("failed reading HTTP response body: {err}"),
        })?;

    let truncated = raw_bytes.len() > max_bytes;
    if truncated {
        raw_bytes.truncate(max_bytes);
        trim_incomplete_utf8_tail(&mut raw_bytes);
    }
    let bytes_read = raw_bytes.len();
    let raw_text = String::from_utf8_lossy(&raw_bytes).into_owned();

    let (title, content) = if is_html && extract_markdown {
        let extracted = html_to_markdown(&raw_text, Some(&final_url));
        (extracted.title, extracted.markdown)
    } else {
        (None, raw_text)
    };

    let final_url_str = final_url.to_string();
    let citation_title = title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| final_url_str.clone());
    let citation_snippet: String = content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect();
    let citations = vec![WebCitation {
        title: citation_title,
        url: final_url_str.clone(),
        snippet: citation_snippet,
    }];

    Ok(WebFetchResult {
        url: initial_target.to_string(),
        final_url: final_url_str,
        status_code,
        content_type,
        title,
        content,
        bytes_read,
        truncated,
        citations,
    })
}

fn map_reqwest_error(err: reqwest::Error, timeout_ms: u64) -> WebError {
    if err.is_timeout() {
        return WebError::Timeout { timeout_ms };
    }
    WebError::Http {
        status: err.status().map(|s| s.as_u16()),
        message: err.to_string(),
    }
}

fn trim_incomplete_utf8_tail(bytes: &mut Vec<u8>) {
    let limit = bytes.len().saturating_sub(3);
    while bytes.len() > limit {
        let check_from = bytes.len().saturating_sub(4);
        if std::str::from_utf8(&bytes[check_from..]).is_ok() {
            break;
        }
        if bytes.last().is_some_and(|b| *b >= 0x80) {
            bytes.pop();
        } else {
            break;
        }
    }
}
