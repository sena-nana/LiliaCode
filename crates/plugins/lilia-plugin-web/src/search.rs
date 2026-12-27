use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use lilia_platform::credential::{
    DEFAULT_CREDENTIAL_SERVICE, delete_secret, has_secret, read_secret, store_secret,
};
use lilia_storage::LiliaDataPaths;
use reqwest::Method;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::error::WebError;
use crate::fetch::WebCitation;
use crate::html::{decode_html_entities, html_fragment_to_plain_text};
use crate::ssrf::{SsrfPolicy, send_with_ssrf_redirects, validate_and_resolve_url};

pub const CREDENTIAL_SERVICE: &str = DEFAULT_CREDENTIAL_SERVICE;
pub const WEB_CONFIG_FILE_NAME: &str = "web.json";
pub const DEFAULT_SEARCH_MAX_RESULTS: usize = 5;
pub const MAX_SEARCH_RESULTS: usize = 20;
pub const DEFAULT_SEARCH_TIMEOUT_MS: u64 = 15_000;

const TAVILY_DEFAULT_ENDPOINT: &str = "https://api.tavily.com/search";
const BRAVE_DEFAULT_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const EXA_DEFAULT_ENDPOINT: &str = "https://api.exa.ai/search";
const DUCKDUCKGO_HTML_ENDPOINT: &str = "https://html.duckduckgo.com/html/";
const DUCKDUCKGO_LITE_ENDPOINT: &str = "https://lite.duckduckgo.com/lite/";
const WIKIPEDIA_API_ENDPOINT: &str = "https://en.wikipedia.org/w/api.php";
const SEARCH_USER_AGENT: &str =
    "Mozilla/5.0 (compatible; LiliaCode-WebSearch/0.1; +https://liliacode.dev)";

/// Supported `web_search` provider backends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchProviderKind {
    #[default]
    Auto,
    Tavily,
    Brave,
    Exa,
    Searxng,
    DuckDuckGo,
    Wikipedia,
}

impl WebSearchProviderKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Tavily => "tavily",
            Self::Brave => "brave",
            Self::Exa => "exa",
            Self::Searxng => "searxng",
            Self::DuckDuckGo => "duckduckgo",
            Self::Wikipedia => "wikipedia",
        }
    }

    pub fn from_str_id(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "tavily" => Some(Self::Tavily),
            "brave" => Some(Self::Brave),
            "exa" => Some(Self::Exa),
            "searxng" => Some(Self::Searxng),
            "duckduckgo" | "ddg" => Some(Self::DuckDuckGo),
            "wikipedia" | "wiki" => Some(Self::Wikipedia),
            _ => None,
        }
    }

    pub fn default_credential_key(self) -> Option<&'static str> {
        match self {
            Self::Tavily => Some("web.search.tavily"),
            Self::Brave => Some("web.search.brave"),
            Self::Exa => Some("web.search.exa"),
            Self::Searxng => Some("web.search.searxng"),
            Self::Auto | Self::DuckDuckGo | Self::Wikipedia => None,
        }
    }
}

/// Resolves search API keys without persisting plaintext keys on disk.
pub trait WebCredentialResolver: Send + Sync {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, WebError>;
}

/// OS keyring credential resolver (`lilia-platform::credential`).
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyringWebCredentialResolver;

impl WebCredentialResolver for KeyringWebCredentialResolver {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, WebError> {
        read_search_api_key(credential_key)
    }
}

/// In-memory credential resolver for tests or explicit injection.
#[derive(Clone, Debug, Default)]
pub struct InMemoryWebCredentialResolver {
    secrets: BTreeMap<String, String>,
}

impl InMemoryWebCredentialResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_secret(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.secrets.insert(key.into(), value.into());
        self
    }
}

impl WebCredentialResolver for InMemoryWebCredentialResolver {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, WebError> {
        Ok(self.secrets.get(credential_key).cloned())
    }
}

pub fn store_search_api_key(credential_key: &str, secret: &str) -> Result<(), WebError> {
    validate_credential_key(credential_key)?;
    if secret.trim().is_empty() {
        return Err(WebError::Credential(
            "search API key must not be empty".into(),
        ));
    }
    store_secret(credential_key, secret).map_err(|err| WebError::Credential(err.to_string()))
}

pub fn read_search_api_key(credential_key: &str) -> Result<Option<String>, WebError> {
    validate_credential_key(credential_key)?;
    read_secret(credential_key).map_err(|err| WebError::Credential(err.to_string()))
}

pub fn delete_search_api_key(credential_key: &str) -> Result<(), WebError> {
    validate_credential_key(credential_key)?;
    delete_secret(credential_key).map_err(|err| WebError::Credential(err.to_string()))
}

pub fn has_search_api_key(credential_key: &str) -> bool {
    validate_credential_key(credential_key).is_ok() && has_secret(credential_key)
}

/// Non-secret web search configuration persisted at `$LILIA_HOME/config/web.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchConfig {
    #[serde(default)]
    pub provider: WebSearchProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_override: Option<String>,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    #[serde(default = "default_search_timeout_ms")]
    pub timeout_ms: u64,
    #[cfg(test)]
    #[serde(skip)]
    pub test_tavily_endpoint: Option<String>,
    #[cfg(test)]
    #[serde(skip)]
    pub test_brave_endpoint: Option<String>,
    #[cfg(test)]
    #[serde(skip)]
    pub test_fallback_ddg_endpoint: Option<String>,
    #[cfg(test)]
    #[serde(skip)]
    pub test_fallback_ddg_lite_endpoint: Option<String>,
    #[cfg(test)]
    #[serde(skip)]
    pub test_fallback_wiki_endpoint: Option<String>,
}

impl Default for WebSearchConfig {
    fn default() -> Self {
        Self {
            provider: WebSearchProviderKind::Auto,
            credential_key: None,
            endpoint_override: None,
            max_results: DEFAULT_SEARCH_MAX_RESULTS,
            timeout_ms: DEFAULT_SEARCH_TIMEOUT_MS,
            #[cfg(test)]
            test_tavily_endpoint: None,
            #[cfg(test)]
            test_brave_endpoint: None,
            #[cfg(test)]
            test_fallback_ddg_endpoint: None,
            #[cfg(test)]
            test_fallback_ddg_lite_endpoint: None,
            #[cfg(test)]
            test_fallback_wiki_endpoint: None,
        }
    }
}

impl WebSearchConfig {
    pub fn normalized(mut self) -> Result<Self, WebError> {
        if self.max_results == 0 || self.max_results > MAX_SEARCH_RESULTS {
            return Err(WebError::InvalidInput(format!(
                "max_results must be between 1 and {MAX_SEARCH_RESULTS}"
            )));
        }
        if self.timeout_ms == 0 {
            return Err(WebError::InvalidInput(
                "timeout_ms must be greater than zero".into(),
            ));
        }
        if let Some(key) = self.credential_key.as_mut() {
            *key = key.trim().to_owned();
            if key.is_empty() {
                self.credential_key = None;
            } else {
                validate_credential_key(key)?;
            }
        }
        if let Some(endpoint) = self.endpoint_override.as_mut() {
            *endpoint = endpoint.trim().to_owned();
            if endpoint.is_empty() {
                self.endpoint_override = None;
            } else {
                let parsed = Url::parse(endpoint).map_err(|err| {
                    WebError::InvalidUrl(format!("invalid search endpoint `{endpoint}`: {err}"))
                })?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(WebError::InvalidUrl(
                        "search endpoint must use http or https".into(),
                    ));
                }
            }
        }
        Ok(self)
    }
}

pub fn web_config_file_path(paths: &LiliaDataPaths) -> PathBuf {
    paths.home().join("config").join(WEB_CONFIG_FILE_NAME)
}

pub fn load_web_search_config(paths: &LiliaDataPaths) -> Result<WebSearchConfig, WebError> {
    let path = web_config_file_path(paths);
    if !path.exists() {
        return Ok(WebSearchConfig::default());
    }
    let raw = std::fs::read_to_string(&path)?;
    if raw.trim().is_empty() {
        return Ok(WebSearchConfig::default());
    }
    let cfg: WebSearchConfig = serde_json::from_str(&raw)?;
    cfg.normalized()
}

pub fn save_web_search_config(
    paths: &LiliaDataPaths,
    config: WebSearchConfig,
) -> Result<WebSearchConfig, WebError> {
    let normalized = config.normalized()?;
    let path = web_config_file_path(paths);
    let dir = path.parent().unwrap_or(paths.home());
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(file, "{}", serde_json::to_string_pretty(&normalized)?)?;
    file.persist(&path).map_err(|failed| failed.error)?;
    Ok(normalized)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchRequest {
    pub query: String,
    #[serde(default)]
    pub max_results: Option<usize>,
    #[serde(default)]
    pub provider: Option<WebSearchProviderKind>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WebSearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WebSearchResponse {
    pub query: String,
    pub provider: String,
    pub results: Vec<WebSearchHit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<WebCitation>,
}

fn build_search_response(query: &str, provider: &str, results: Vec<WebSearchHit>) -> WebSearchResponse {
    let citations = results
        .iter()
        .map(|hit| WebCitation {
            title: hit.title.clone(),
            url: hit.url.clone(),
            snippet: hit.snippet.clone(),
        })
        .collect();
    WebSearchResponse {
        query: query.to_owned(),
        provider: provider.to_owned(),
        results,
        citations,
    }
}

/// Executes a web search against the configured backend or keyless fallback.
pub fn search_web(
    request: &WebSearchRequest,
    config: &WebSearchConfig,
    credentials: &dyn WebCredentialResolver,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let query = request.query.trim();
    if query.is_empty() {
        return Err(WebError::InvalidInput(
            "web_search `query` must not be empty".into(),
        ));
    }
    let max_results = request
        .max_results
        .unwrap_or(config.max_results)
        .clamp(1, MAX_SEARCH_RESULTS);
    let timeout = Duration::from_millis(config.timeout_ms.max(1_000));
    let requested_provider = request.provider.unwrap_or(config.provider);

    match requested_provider {
        WebSearchProviderKind::Auto => search_auto(
            query,
            max_results,
            timeout,
            config,
            credentials,
            ssrf_policy,
        ),
        WebSearchProviderKind::Tavily => {
            let api_key = require_provider_key(WebSearchProviderKind::Tavily, config, credentials)?;
            let endpoint = config
                .endpoint_override
                .as_deref()
                .unwrap_or(TAVILY_DEFAULT_ENDPOINT);
            search_tavily(query, max_results, timeout, endpoint, &api_key, ssrf_policy)
        }
        WebSearchProviderKind::Brave => {
            let api_key = require_provider_key(WebSearchProviderKind::Brave, config, credentials)?;
            let endpoint = config
                .endpoint_override
                .as_deref()
                .unwrap_or(BRAVE_DEFAULT_ENDPOINT);
            search_brave(query, max_results, timeout, endpoint, &api_key, ssrf_policy)
        }
        WebSearchProviderKind::Exa => {
            let api_key = require_provider_key(WebSearchProviderKind::Exa, config, credentials)?;
            let endpoint = config
                .endpoint_override
                .as_deref()
                .unwrap_or(EXA_DEFAULT_ENDPOINT);
            search_exa(query, max_results, timeout, endpoint, &api_key, ssrf_policy)
        }
        WebSearchProviderKind::Searxng => {
            let endpoint =
                config
                    .endpoint_override
                    .as_deref()
                    .ok_or_else(|| WebError::ProviderError {
                        provider: "searxng".into(),
                        message: "SearXNG requires `endpoint_override` to be configured".into(),
                    })?;
            let api_key =
                optional_provider_key(WebSearchProviderKind::Searxng, config, credentials)?;
            search_searxng(
                query,
                max_results,
                timeout,
                endpoint,
                api_key.as_deref(),
                ssrf_policy,
            )
        }
        WebSearchProviderKind::DuckDuckGo => {
            if let Some(endpoint) = config.endpoint_override.as_deref() {
                search_duckduckgo(query, max_results, timeout, endpoint, ssrf_policy)
            } else {
                search_duckduckgo_multi(query, max_results, timeout, config, ssrf_policy)
            }
        }
        WebSearchProviderKind::Wikipedia => {
            let endpoint = config
                .endpoint_override
                .as_deref()
                .unwrap_or(WIKIPEDIA_API_ENDPOINT);
            search_wikipedia(query, max_results, timeout, endpoint, ssrf_policy)
        }
    }
}

fn search_auto(
    query: &str,
    max_results: usize,
    timeout: Duration,
    config: &WebSearchConfig,
    credentials: &dyn WebCredentialResolver,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let mut empty_fallback: Option<WebSearchResponse> = None;

    // Try paid providers in priority order if their OS keyring key is present.
    // Never pass `config.endpoint_override` (which in Auto mode may point to a SearXNG
    // instance) to unrelated paid providers, preventing API key leakage.
    for candidate in [
        WebSearchProviderKind::Tavily,
        WebSearchProviderKind::Brave,
        WebSearchProviderKind::Exa,
    ] {
        if let Ok(Some(key)) = optional_provider_key(candidate, config, credentials) {
            let endpoint = match candidate {
                WebSearchProviderKind::Tavily => {
                    #[cfg(test)]
                    {
                        config
                            .test_tavily_endpoint
                            .as_deref()
                            .unwrap_or(TAVILY_DEFAULT_ENDPOINT)
                    }
                    #[cfg(not(test))]
                    {
                        TAVILY_DEFAULT_ENDPOINT
                    }
                }
                WebSearchProviderKind::Brave => {
                    #[cfg(test)]
                    {
                        config
                            .test_brave_endpoint
                            .as_deref()
                            .unwrap_or(BRAVE_DEFAULT_ENDPOINT)
                    }
                    #[cfg(not(test))]
                    {
                        BRAVE_DEFAULT_ENDPOINT
                    }
                }
                WebSearchProviderKind::Exa => EXA_DEFAULT_ENDPOINT,
                _ => unreachable!(),
            };
            let attempt = match candidate {
                WebSearchProviderKind::Tavily => {
                    search_tavily(query, max_results, timeout, endpoint, &key, ssrf_policy)
                }
                WebSearchProviderKind::Brave => {
                    search_brave(query, max_results, timeout, endpoint, &key, ssrf_policy)
                }
                WebSearchProviderKind::Exa => {
                    search_exa(query, max_results, timeout, endpoint, &key, ssrf_policy)
                }
                _ => unreachable!(),
            };
            match attempt {
                Ok(resp) if !resp.results.is_empty() => return Ok(resp),
                Ok(resp) => {
                    if empty_fallback.is_none() {
                        empty_fallback = Some(resp);
                    }
                }
                Err(_) => continue,
            }
        }
    }

    if let Some(searxng_url) = config.endpoint_override.as_deref() {
        let key = optional_provider_key(WebSearchProviderKind::Searxng, config, credentials)
            .ok()
            .flatten();
        match search_searxng(
            query,
            max_results,
            timeout,
            searxng_url,
            key.as_deref(),
            ssrf_policy,
        ) {
            Ok(resp) if !resp.results.is_empty() => return Ok(resp),
            Ok(resp) => {
                if empty_fallback.is_none() {
                    empty_fallback = Some(resp);
                }
            }
            Err(_) => {}
        }
    }

    // Keyless fallback chain: DuckDuckGo HTML -> DuckDuckGo Lite -> Wikipedia search API.
    let wiki_endpoint = {
        #[cfg(test)]
        {
            config
                .test_fallback_wiki_endpoint
                .as_deref()
                .unwrap_or(WIKIPEDIA_API_ENDPOINT)
        }
        #[cfg(not(test))]
        {
            WIKIPEDIA_API_ENDPOINT
        }
    };

    match search_duckduckgo_multi(query, max_results, timeout, config, ssrf_policy) {
        Ok(resp) if !resp.results.is_empty() => Ok(resp),
        Ok(resp) => {
            if empty_fallback.is_none() {
                empty_fallback = Some(resp);
            }
            match search_wikipedia(query, max_results, timeout, wiki_endpoint, ssrf_policy) {
                Ok(wiki) => Ok(wiki),
                Err(_) => Ok(empty_fallback.unwrap()),
            }
        }
        Err(_) => match search_wikipedia(query, max_results, timeout, wiki_endpoint, ssrf_policy) {
            Ok(wiki) => Ok(wiki),
            Err(err) => empty_fallback.map(Ok).unwrap_or(Err(err)),
        },
    }
}

fn search_duckduckgo_multi(
    query: &str,
    max_results: usize,
    timeout: Duration,
    config: &WebSearchConfig,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let ddg_html_endpoint = {
        #[cfg(test)]
        {
            config
                .test_fallback_ddg_endpoint
                .as_deref()
                .unwrap_or(DUCKDUCKGO_HTML_ENDPOINT)
        }
        #[cfg(not(test))]
        {
            let _ = config;
            DUCKDUCKGO_HTML_ENDPOINT
        }
    };
    let ddg_lite_endpoint = {
        #[cfg(test)]
        {
            config
                .test_fallback_ddg_lite_endpoint
                .as_deref()
                .unwrap_or(DUCKDUCKGO_LITE_ENDPOINT)
        }
        #[cfg(not(test))]
        {
            DUCKDUCKGO_LITE_ENDPOINT
        }
    };

    let last_err = match search_duckduckgo(query, max_results, timeout, ddg_html_endpoint, ssrf_policy) {
        Ok(resp) if !resp.results.is_empty() => return Ok(resp),
        Ok(empty) => {
            if let Ok(lite_resp) =
                search_duckduckgo(query, max_results, timeout, ddg_lite_endpoint, ssrf_policy)
                && !lite_resp.results.is_empty()
            {
                return Ok(lite_resp);
            }
            return Ok(empty);
        }
        Err(err) => err,
    };

    match search_duckduckgo(query, max_results, timeout, ddg_lite_endpoint, ssrf_policy) {
        Ok(resp) => Ok(resp),
        Err(_) => Err(last_err),
    }
}

fn search_tavily(
    query: &str,
    max_results: usize,
    timeout: Duration,
    endpoint: &str,
    api_key: &str,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let (url, addrs) = validate_and_resolve_url(endpoint, ssrf_policy)?;
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(SEARCH_USER_AGENT));
    let body = json!({
        "api_key": api_key,
        "query": query,
        "max_results": max_results,
        "search_depth": "basic",
    });
    let resp = send_with_ssrf_redirects(
        "tavily",
        Method::POST,
        url,
        addrs,
        &headers,
        Some(&body),
        timeout,
        ssrf_policy,
        5,
    )?;
    let status = resp.status();
    let payload: Value = resp.json().map_err(|err| WebError::ProviderError {
        provider: "tavily".into(),
        message: format!(
            "invalid JSON from Tavily (status={}): {err}",
            status.as_u16()
        ),
    })?;
    if !status.is_success() {
        return Err(WebError::ProviderError {
            provider: "tavily".into(),
            message: format!("HTTP {}: {}", status.as_u16(), payload),
        });
    }
    let results = payload
        .get("results")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(max_results)
                .filter_map(|item| {
                    let url = item.get("url")?.as_str()?.trim().to_owned();
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(&url)
                        .trim()
                        .to_owned();
                    let snippet = item
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    Some(WebSearchHit {
                        title,
                        url,
                        snippet,
                        published_date: item
                            .get("published_date")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        score: item.get("score").and_then(Value::as_f64),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(build_search_response(query, "tavily", results))
}

fn search_brave(
    query: &str,
    max_results: usize,
    timeout: Duration,
    endpoint: &str,
    api_key: &str,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let (mut url, addrs) = validate_and_resolve_url(endpoint, ssrf_policy)?;
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("count", &max_results.to_string());
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(SEARCH_USER_AGENT));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if let Ok(token) = HeaderValue::from_str(api_key) {
        headers.insert(HeaderName::from_static("x-subscription-token"), token);
    }
    let resp = send_with_ssrf_redirects(
        "brave",
        Method::GET,
        url,
        addrs,
        &headers,
        None,
        timeout,
        ssrf_policy,
        5,
    )?;
    let status = resp.status();
    let payload: Value = resp.json().map_err(|err| WebError::ProviderError {
        provider: "brave".into(),
        message: format!(
            "invalid JSON from Brave (status={}): {err}",
            status.as_u16()
        ),
    })?;
    if !status.is_success() {
        return Err(WebError::ProviderError {
            provider: "brave".into(),
            message: format!("HTTP {}: {}", status.as_u16(), payload),
        });
    }
    let results = payload
        .pointer("/web/results")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(max_results)
                .filter_map(|item| {
                    let url = item.get("url")?.as_str()?.trim().to_owned();
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(&url)
                        .trim()
                        .to_owned();
                    let snippet = item
                        .get("description")
                        .and_then(Value::as_str)
                        .map(html_fragment_to_plain_text)
                        .unwrap_or_default();
                    Some(WebSearchHit {
                        title,
                        url,
                        snippet,
                        published_date: item.get("age").and_then(Value::as_str).map(str::to_owned),
                        score: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(build_search_response(query, "brave", results))
}

fn search_exa(
    query: &str,
    max_results: usize,
    timeout: Duration,
    endpoint: &str,
    api_key: &str,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let (url, addrs) = validate_and_resolve_url(endpoint, ssrf_policy)?;
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(SEARCH_USER_AGENT));
    if let Ok(token) = HeaderValue::from_str(api_key) {
        headers.insert(HeaderName::from_static("x-api-key"), token);
    }
    let body = json!({
        "query": query,
        "numResults": max_results,
        "contents": { "text": { "maxCharacters": 400 } }
    });
    let resp = send_with_ssrf_redirects(
        "exa",
        Method::POST,
        url,
        addrs,
        &headers,
        Some(&body),
        timeout,
        ssrf_policy,
        5,
    )?;
    let status = resp.status();
    let payload: Value = resp.json().map_err(|err| WebError::ProviderError {
        provider: "exa".into(),
        message: format!("invalid JSON from Exa (status={}): {err}", status.as_u16()),
    })?;
    if !status.is_success() {
        return Err(WebError::ProviderError {
            provider: "exa".into(),
            message: format!("HTTP {}: {}", status.as_u16(), payload),
        });
    }
    let results = payload
        .get("results")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(max_results)
                .filter_map(|item| {
                    let url = item.get("url")?.as_str()?.trim().to_owned();
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(&url)
                        .trim()
                        .to_owned();
                    let snippet = item
                        .get("text")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_owned())
                        .or_else(|| {
                            item.get("highlights").and_then(Value::as_array).map(|h| {
                                h.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(" … ")
                            })
                        })
                        .unwrap_or_default();
                    Some(WebSearchHit {
                        title,
                        url,
                        snippet,
                        published_date: item
                            .get("publishedDate")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        score: item.get("score").and_then(Value::as_f64),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(build_search_response(query, "exa", results))
}

fn search_searxng(
    query: &str,
    max_results: usize,
    timeout: Duration,
    endpoint: &str,
    api_key: Option<&str>,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let (mut url, addrs) = validate_and_resolve_url(endpoint, ssrf_policy)?;
    if !url.path().ends_with("/search") {
        let base_path = url.path().trim_end_matches('/');
        url.set_path(&format!("{base_path}/search"));
    }
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("format", "json");

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(SEARCH_USER_AGENT));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if let Some(token) = api_key
        && let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(AUTHORIZATION, val);
    }
    let resp = send_with_ssrf_redirects(
        "searxng",
        Method::GET,
        url,
        addrs,
        &headers,
        None,
        timeout,
        ssrf_policy,
        5,
    )?;
    let status = resp.status();
    let payload: Value = resp.json().map_err(|err| WebError::ProviderError {
        provider: "searxng".into(),
        message: format!(
            "invalid JSON from SearXNG (status={}): {err}",
            status.as_u16()
        ),
    })?;
    if !status.is_success() {
        return Err(WebError::ProviderError {
            provider: "searxng".into(),
            message: format!("HTTP {}: {}", status.as_u16(), payload),
        });
    }
    let results = payload
        .get("results")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(max_results)
                .filter_map(|item| {
                    let url = item.get("url")?.as_str()?.trim().to_owned();
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(&url)
                        .trim()
                        .to_owned();
                    let snippet = item
                        .get("content")
                        .and_then(Value::as_str)
                        .map(html_fragment_to_plain_text)
                        .unwrap_or_default();
                    Some(WebSearchHit {
                        title,
                        url,
                        snippet,
                        published_date: item
                            .get("publishedDate")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        score: item.get("score").and_then(Value::as_f64),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(build_search_response(query, "searxng", results))
}

fn search_duckduckgo(
    query: &str,
    max_results: usize,
    timeout: Duration,
    endpoint: &str,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let (mut url, addrs) = validate_and_resolve_url(endpoint, ssrf_policy)?;
    url.query_pairs_mut().append_pair("q", query);
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(SEARCH_USER_AGENT));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("text/html,application/xhtml+xml"),
    );
    let resp = send_with_ssrf_redirects(
        "duckduckgo",
        Method::GET,
        url,
        addrs,
        &headers,
        None,
        timeout,
        ssrf_policy,
        5,
    )?;
    let status = resp.status();
    let html = resp.text().map_err(|err| WebError::ProviderError {
        provider: "duckduckgo".into(),
        message: format!("failed reading DuckDuckGo response: {err}"),
    })?;
    if !status.is_success() {
        return Err(WebError::ProviderError {
            provider: "duckduckgo".into(),
            message: format!("HTTP {}", status.as_u16()),
        });
    }
    if status.as_u16() == 202 || html.contains("anomaly-modal") || html.contains("challenge-form") {
        return Err(WebError::ProviderError {
            provider: "duckduckgo".into(),
            message: "DuckDuckGo returned a bot-check interstitial page".into(),
        });
    }
    let results = parse_duckduckgo_html(&html, max_results);
    Ok(build_search_response(query, "duckduckgo", results))
}

/// Parses DuckDuckGo HTML search result blocks (`result__a` / `result__snippet`, with
/// fallback support for DuckDuckGo Lite `result-link` / `result-snippet`).
pub fn parse_duckduckgo_html(html: &str, max_results: usize) -> Vec<WebSearchHit> {
    let primary = parse_ddg_marker_blocks(html, max_results, "result__a", "result__snippet");
    if !primary.is_empty() {
        return primary;
    }
    parse_ddg_marker_blocks(html, max_results, "result-link", "result-snippet")
}

fn parse_ddg_marker_blocks(
    html: &str,
    max_results: usize,
    anchor_marker: &str,
    snippet_marker: &str,
) -> Vec<WebSearchHit> {
    let mut results = Vec::new();
    let mut cursor = 0usize;

    while results.len() < max_results && cursor < html.len() {
        let Some(rel_anchor) = html[cursor..].find(anchor_marker) else {
            break;
        };
        let marker_pos = cursor + rel_anchor;
        let min_next_cursor = marker_pos + anchor_marker.len();

        // Verify the marker sits directly inside an `<a ...>` opening tag after `cursor`.
        let Some(rel_lt) = html[cursor..marker_pos].rfind('<') else {
            cursor = min_next_cursor;
            continue;
        };
        let tag_start = cursor + rel_lt;
        if html[tag_start..marker_pos].contains('>') {
            cursor = min_next_cursor;
            continue;
        }
        let after_lt = &html[tag_start..];
        let is_anchor_open = (after_lt.starts_with("<a") || after_lt.starts_with("<A"))
            && after_lt[2..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_whitespace() || ch == '>');
        if !is_anchor_open {
            cursor = min_next_cursor;
            continue;
        }
        let Some(open_end_rel) = html[marker_pos..].find('>') else {
            break;
        };
        let open_end = marker_pos + open_end_rel;
        let open_tag = &html[tag_start..=open_end];
        let Some(close_rel) = html[open_end + 1..].find("</a>") else {
            cursor = (open_end + 1).max(min_next_cursor);
            continue;
        };
        let close_pos = open_end + 1 + close_rel;
        let title_raw = &html[open_end + 1..close_pos];
        cursor = (close_pos + 4).max(min_next_cursor);

        let Some(raw_href) = extract_html_attr(open_tag, "href") else {
            continue;
        };
        let resolved_url = unwrap_ddg_redirect_url(&decode_html_entities(&raw_href));
        if resolved_url.is_empty() {
            continue;
        }
        let title = html_fragment_to_plain_text(title_raw);
        if title.is_empty() {
            continue;
        }

        // Look ahead (bounded to next result anchor) for snippet
        let next_boundary = html[cursor..]
            .find(anchor_marker)
            .map(|r| cursor + r)
            .unwrap_or(html.len());
        let region = &html[cursor..next_boundary];
        let snippet = extract_ddg_snippet(region, snippet_marker).unwrap_or_default();

        results.push(WebSearchHit {
            title,
            url: resolved_url,
            snippet,
            published_date: None,
            score: None,
        });
    }

    results
}

fn extract_ddg_snippet(region: &str, snippet_marker: &str) -> Option<String> {
    let pos = region.find(snippet_marker)?;
    let after_marker = &region[pos..];
    let gt = after_marker.find('>')?;
    let body = &after_marker[gt + 1..];
    let end = [
        "</a>", "</td>", "</div>", "</p>", "</span>", "</A>", "</TD>", "</DIV>", "</P>", "</SPAN>",
    ]
    .iter()
    .filter_map(|tag| body.find(tag))
    .min()
    .unwrap_or(body.len());
    let text = html_fragment_to_plain_text(&body[..end]);
    if text.is_empty() { None } else { Some(text) }
}

fn unwrap_ddg_redirect_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("https://duckduckgo.com{trimmed}")
    } else {
        trimmed.to_owned()
    };
    if let Ok(parsed) = Url::parse(&normalized) {
        for (key, value) in parsed.query_pairs() {
            if key == "uddg" && !value.trim().is_empty() {
                return value.into_owned();
            }
        }
        if matches!(parsed.scheme(), "http" | "https") {
            return parsed.to_string();
        }
    }
    String::new()
}

fn extract_html_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{name}=");
    let pos = lower.find(&needle)? + needle.len();
    let rest = tag[pos..].trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(stripped[..end].to_owned())
    } else if let Some(stripped) = rest.strip_prefix('\'') {
        let end = stripped.find('\'')?;
        Some(stripped[..end].to_owned())
    } else {
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '>')
            .unwrap_or(rest.len());
        Some(rest[..end].to_owned())
    }
}

fn search_wikipedia(
    query: &str,
    max_results: usize,
    timeout: Duration,
    endpoint: &str,
    ssrf_policy: SsrfPolicy,
) -> Result<WebSearchResponse, WebError> {
    let (mut url, addrs) = validate_and_resolve_url(endpoint, ssrf_policy)?;
    url.query_pairs_mut()
        .append_pair("action", "query")
        .append_pair("list", "search")
        .append_pair("srsearch", query)
        .append_pair("srlimit", &max_results.to_string())
        .append_pair("utf8", "1")
        .append_pair("format", "json");
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(SEARCH_USER_AGENT));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    let resp = send_with_ssrf_redirects(
        "wikipedia",
        Method::GET,
        url,
        addrs,
        &headers,
        None,
        timeout,
        ssrf_policy,
        5,
    )?;
    let status = resp.status();
    let payload: Value = resp.json().map_err(|err| WebError::ProviderError {
        provider: "wikipedia".into(),
        message: format!(
            "invalid JSON from Wikipedia (status={}): {err}",
            status.as_u16()
        ),
    })?;
    if !status.is_success() {
        return Err(WebError::ProviderError {
            provider: "wikipedia".into(),
            message: format!("HTTP {}: {}", status.as_u16(), payload),
        });
    }
    let results = payload
        .pointer("/query/search")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(max_results)
                .filter_map(|item| {
                    let title = item.get("title")?.as_str()?.trim().to_owned();
                    let page_url = build_wikipedia_article_url(&title);
                    let snippet = item
                        .get("snippet")
                        .and_then(Value::as_str)
                        .map(html_fragment_to_plain_text)
                        .unwrap_or_default();
                    Some(WebSearchHit {
                        title,
                        url: page_url,
                        snippet,
                        published_date: item
                            .get("timestamp")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        score: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(build_search_response(query, "wikipedia", results))
}

fn require_provider_key(
    provider: WebSearchProviderKind,
    config: &WebSearchConfig,
    credentials: &dyn WebCredentialResolver,
) -> Result<String, WebError> {
    optional_provider_key(provider, config, credentials)?.ok_or_else(|| {
        WebError::Credential(format!(
            "search provider `{}` requires an API key in OS keyring",
            provider.as_str()
        ))
    })
}

fn optional_provider_key(
    provider: WebSearchProviderKind,
    config: &WebSearchConfig,
    credentials: &dyn WebCredentialResolver,
) -> Result<Option<String>, WebError> {
    let key_name = if config.provider == provider {
        config
            .credential_key
            .as_deref()
            .or_else(|| provider.default_credential_key())
    } else {
        provider.default_credential_key()
    };
    let Some(key_name) = key_name else {
        return Ok(None);
    };
    credentials.read_secret(key_name)
}

fn validate_credential_key(key: &str) -> Result<(), WebError> {
    if key.trim().is_empty() {
        return Err(WebError::Credential(
            "credential key must not be empty".into(),
        ));
    }
    let lower = key.to_ascii_lowercase();
    if lower.starts_with("sk-")
        || lower.starts_with("tvly-")
        || lower.starts_with("bsa")
        || lower.starts_with("bearer ")
        || key.chars().any(char::is_whitespace)
    {
        return Err(WebError::Credential(
            "credential_key must be a keychain reference name, never a raw API secret".into(),
        ));
    }
    Ok(())
}

const fn default_max_results() -> usize {
    DEFAULT_SEARCH_MAX_RESULTS
}

const fn default_search_timeout_ms() -> u64 {
    DEFAULT_SEARCH_TIMEOUT_MS
}

fn build_wikipedia_article_url(title: &str) -> String {
    let slug = title.replace(' ', "_");
    let mut encoded = String::with_capacity(slug.len());
    for byte in slug.as_bytes() {
        match *byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'('
            | b')'
            | b':' => encoded.push(*byte as char),
            other => {
                encoded.push_str(&format!("%{other:02X}"));
            }
        }
    }
    format!("https://en.wikipedia.org/wiki/{encoded}")
}

#[cfg(test)]
mod tests {
    use super::build_wikipedia_article_url;

    #[test]
    fn wikipedia_url_percent_encodes_special_chars_while_preserving_standard_slugs() {
        assert_eq!(
            build_wikipedia_article_url("Rust (programming language)"),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(
            build_wikipedia_article_url("C++"),
            "https://en.wikipedia.org/wiki/C%2B%2B"
        );
        assert_eq!(
            build_wikipedia_article_url("What? 100% #1 / AT&T"),
            "https://en.wikipedia.org/wiki/What%3F_100%25_%231_%2F_AT%26T"
        );
    }
}
