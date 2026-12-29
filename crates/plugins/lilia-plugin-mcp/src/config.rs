use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lilia_platform::credential::{
    DEFAULT_CREDENTIAL_SERVICE, delete_secret, has_secret, read_secret, store_secret,
};
use lilia_storage::{
    LiliaDataPaths, ProjectCommand, ProjectCommandDetail, ProjectCommandKind, Runs, visible,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use crate::address::{self, Refused, SignInAddresses};
use crate::error::McpError;

/// OS keyring service identity matching LiliaCode's canonical credential namespace.
pub const CREDENTIAL_SERVICE: &str = DEFAULT_CREDENTIAL_SERVICE;
pub const MCP_CONFIG_FILE_NAME: &str = "mcp.json";
pub const WORKSPACE_MCP_CONFIG_FILE_NAME: &str = ".mcp.json";
pub const DEFAULT_MCP_TIMEOUT_MS: u64 = 30_000;

/// Resolution boundary for MCP configuration files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpConfigScope {
    Global,
    Project,
}

/// Resolves secret authentication tokens referenced by `auth_credential_key`.
pub trait McpCredentialResolver: Send + Sync {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, McpError>;

    fn store_secret(&self, _credential_key: &str, _secret: &str) -> Result<(), McpError> {
        Err(McpError::Credential(
            "MCP credential resolver does not support storing secrets".into(),
        ))
    }
}

impl<T: McpCredentialResolver + ?Sized> McpCredentialResolver for &T {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, McpError> {
        (**self).read_secret(credential_key)
    }

    fn store_secret(&self, credential_key: &str, secret: &str) -> Result<(), McpError> {
        (**self).store_secret(credential_key, secret)
    }
}

impl<T: McpCredentialResolver + ?Sized> McpCredentialResolver for Arc<T> {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, McpError> {
        (**self).read_secret(credential_key)
    }

    fn store_secret(&self, credential_key: &str, secret: &str) -> Result<(), McpError> {
        (**self).store_secret(credential_key, secret)
    }
}

/// Where the credentials of one server are kept. What the configuration of a project calls them
/// cannot be trusted, so its servers only reach what was stored for them in this project, and only
/// while it goes where it went then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpCredentialSpace {
    server: String,
    prefix: Option<String>,
}

impl McpCredentialSpace {
    /// The actual key of what the configuration calls `label`.
    pub fn key(&self, label: &str) -> String {
        let label = label.trim();
        match &self.prefix {
            Some(prefix) if !label.is_empty() => format!("{prefix}{label}"),
            _ => label.to_owned(),
        }
    }

    pub fn resolver<C: McpCredentialResolver>(self, credentials: C) -> impl McpCredentialResolver {
        SpaceCredentials {
            space: self,
            credentials,
        }
    }
}

struct SpaceCredentials<C> {
    space: McpCredentialSpace,
    credentials: C,
}

impl<C: McpCredentialResolver> McpCredentialResolver for SpaceCredentials<C> {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, McpError> {
        let secret = self
            .credentials
            .read_secret(&self.space.key(credential_key))?;
        if secret.is_none() && self.space.prefix.is_some() {
            return Err(McpError::SignInMissing(self.space.server.clone()));
        }
        Ok(secret)
    }

    fn store_secret(&self, credential_key: &str, secret: &str) -> Result<(), McpError> {
        self.credentials
            .store_secret(&self.space.key(credential_key), secret)
    }
}

/// Production credential resolver backed by the OS keyring (`lilia-platform::credential`).
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyringCredentialResolver;

impl McpCredentialResolver for KeyringCredentialResolver {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, McpError> {
        read_server_auth_token(credential_key)
    }

    fn store_secret(&self, credential_key: &str, secret: &str) -> Result<(), McpError> {
        store_server_auth_token(credential_key, secret)
    }
}

/// In-memory credential resolver for tests or explicit host injection.
#[derive(Clone, Debug, Default)]
pub struct InMemoryCredentialResolver {
    secrets: Arc<Mutex<BTreeMap<String, String>>>,
}

impl InMemoryCredentialResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_secret(self, key: impl Into<String>, value: impl Into<String>) -> Self {
        if let Ok(mut guard) = self.secrets.lock() {
            guard.insert(key.into(), value.into());
        }
        self
    }

    pub fn get_secret(&self, key: &str) -> Option<String> {
        self.secrets
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).cloned())
    }
}

impl McpCredentialResolver for InMemoryCredentialResolver {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, McpError> {
        Ok(self
            .secrets
            .lock()
            .ok()
            .and_then(|guard| guard.get(credential_key).cloned()))
    }

    fn store_secret(&self, credential_key: &str, secret: &str) -> Result<(), McpError> {
        validate_credential_key(credential_key)?;
        if secret.trim().is_empty() {
            return Err(McpError::Credential(
                "MCP auth secret must not be empty".into(),
            ));
        }
        let mut guard = self
            .secrets
            .lock()
            .map_err(|_| McpError::Credential("in-memory credential mutex poisoned".into()))?;
        guard.insert(credential_key.to_owned(), secret.to_owned());
        Ok(())
    }
}

pub fn store_server_auth_token(credential_key: &str, secret: &str) -> Result<(), McpError> {
    validate_credential_key(credential_key)?;
    if secret.trim().is_empty() {
        return Err(McpError::Credential(
            "MCP auth secret must not be empty".into(),
        ));
    }
    store_secret(credential_key, secret).map_err(|err| McpError::Credential(err.to_string()))
}

pub fn read_server_auth_token(credential_key: &str) -> Result<Option<String>, McpError> {
    validate_credential_key(credential_key)?;
    read_secret(credential_key).map_err(|err| McpError::Credential(err.to_string()))
}

pub fn delete_server_auth_token(credential_key: &str) -> Result<(), McpError> {
    validate_credential_key(credential_key)?;
    delete_secret(credential_key).map_err(|err| McpError::Credential(err.to_string()))
}

pub fn has_server_auth_token(credential_key: &str) -> bool {
    validate_credential_key(credential_key).is_ok() && has_secret(credential_key)
}

/// OAuth 2.0 / PKCE metadata discovered via `.well-known/oauth-protected-resource` or
/// `.well-known/oauth-authorization-server`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpOAuthDiscovery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes_supported: Vec<String>,
}

/// Computes a collision-resistant OAuth credential key scoped to both `server_name` and an
/// optional endpoint/issuer hint (falling back to `mcp.oauth.<server>` if no hint is given).
pub fn scoped_oauth_credential_key(server_name: &str, scope_hint: Option<&str>) -> String {
    let clean_server = sanitize_server_name(server_name);
    let hint = scope_hint.map(str::trim).filter(|s| !s.is_empty());
    match hint {
        Some(h) => {
            let digest = sha256_bytes(h.as_bytes());
            format!(
                "mcp.oauth.{clean_server}.{:02x}{:02x}{:02x}{:02x}",
                digest[0], digest[1], digest[2], digest[3]
            )
        }
        None => format!("mcp.oauth.{clean_server}"),
    }
}

/// Discovers OAuth 2.1 metadata for an HTTP MCP server from `.well-known/oauth-protected-resource`
/// and `.well-known/oauth-authorization-server`.
pub fn discover_oauth_metadata(endpoint: &str) -> Result<McpOAuthDiscovery, McpError> {
    let base = Url::parse(endpoint.trim()).map_err(|err| {
        McpError::InvalidConfig(format!("invalid MCP endpoint URL for OAuth discovery: {err}"))
    })?;
    let origin = base.origin().ascii_serialization();
    let allowed = SignInAddresses::named_by(&base);
    allowed.check(&base)?;
    let client = allowed
        .client()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| {
            McpError::Transport(format!("failed building OAuth discovery client: {err}"))
        })?;

    let mut auth_server_origin = origin.clone();
    let protected_url = format!("{origin}/.well-known/oauth-protected-resource");
    if let Ok(resp) = client.get(&protected_url).send()
        && resp.status().is_success()
        && let Ok(val) = resp.json::<serde_json::Value>()
        && let Some(first_server) = val
            .get("authorization_servers")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        auth_server_origin = first_server.trim_end_matches('/').to_owned();
    }

    let as_url = format!("{auth_server_origin}/.well-known/oauth-authorization-server");
    allowed.check(&Url::parse(&as_url).map_err(|err| {
        McpError::Protocol(format!("invalid OAuth server address `{as_url}`: {err}"))
    })?)?;
    let resp = client.get(&as_url).send().map_err(|err| {
        moved(&err, SIGN_IN_SERVICE).unwrap_or_else(|| {
            McpError::Transport(format!("OAuth metadata discovery failed for `{as_url}`: {err}"))
        })
    })?;
    if !resp.status().is_success() {
        return Err(McpError::Transport(format!(
            "OAuth metadata endpoint `{as_url}` returned HTTP {}",
            resp.status().as_u16()
        )));
    }
    let payload: serde_json::Value = resp.json().map_err(|err| {
        McpError::Protocol(format!("invalid OAuth metadata JSON from `{as_url}`: {err}"))
    })?;
    let endpoint = |name: &str| {
        payload
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|address| {
                let url = Url::parse(address).map_err(|err| {
                    McpError::Protocol(format!("invalid `{name}` in OAuth metadata: {err}"))
                })?;
                allowed.check(&url)?;
                Ok::<_, McpError>(address.to_owned())
            })
            .transpose()
    };
    Ok(McpOAuthDiscovery {
        authorization_endpoint: endpoint("authorization_endpoint")?,
        token_endpoint: endpoint("token_endpoint")?,
        scopes_supported: payload
            .get("scopes_supported")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// OAuth 2.0 / PKCE metadata attached to an HTTP/SSE MCP server configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpOAuthConfig {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default = "default_true")]
    pub use_pkce: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// Keyring key storing serialized [`McpOAuthTokenSet`] JSON (never stored in `mcp.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_credential_key: Option<String>,
    /// Optional separate keyring key for a refresh token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_credential_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix_ms: Option<u64>,
}

/// OAuth token payload stored in the OS keyring (referenced by `token_credential_key`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpOAuthTokenSet {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Where it is renewed, if the configuration does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
}

pub fn store_oauth_tokens(
    credential_key: &str,
    tokens: &McpOAuthTokenSet,
) -> Result<(), McpError> {
    validate_credential_key(credential_key)?;
    if tokens.access_token.trim().is_empty() {
        return Err(McpError::Credential(
            "MCP OAuth access_token must not be empty".into(),
        ));
    }
    let encoded = serde_json::to_string(tokens)?;
    store_secret(credential_key, &encoded).map_err(|err| McpError::Credential(err.to_string()))
}

pub fn read_oauth_tokens(credential_key: &str) -> Result<Option<McpOAuthTokenSet>, McpError> {
    validate_credential_key(credential_key)?;
    let Some(raw) =
        read_secret(credential_key).map_err(|err| McpError::Credential(err.to_string()))?
    else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let parsed: McpOAuthTokenSet = serde_json::from_str(trimmed).map_err(|err| {
            McpError::Credential(format!(
                "invalid MCP OAuth token JSON in keyring `{credential_key}`: {err}"
            ))
        })?;
        Ok(Some(parsed))
    } else {
        Ok(Some(McpOAuthTokenSet {
            access_token: trimmed.to_owned(),
            refresh_token: None,
            token_type: Some("Bearer".to_owned()),
            expires_at_unix_ms: None,
            scope: None,
            token_url: None,
        }))
    }
}

pub fn delete_oauth_tokens(credential_key: &str) -> Result<(), McpError> {
    delete_server_auth_token(credential_key)
}

/// Computes RFC 7636 S256 PKCE `code_challenge` (`BASE64URL-ENCODE(SHA256(ASCII(verifier)))`).
pub fn generate_pkce_challenge(verifier: &str) -> String {
    let digest = sha256_bytes(verifier.as_bytes());
    base64url_encode_no_pad(&digest)
}

/// Builds an OAuth 2.0 authorization URL with optional PKCE parameters.
pub fn build_oauth_authorize_url(
    oauth: &McpOAuthConfig,
    state: &str,
    code_challenge: Option<&str>,
) -> Result<String, McpError> {
    let auth_url = oauth
        .auth_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpError::InvalidConfig("OAuth `auth_url` must be configured".into()))?;
    let mut url = Url::parse(auth_url).map_err(|err| {
        McpError::InvalidConfig(format!("invalid OAuth auth_url `{auth_url}`: {err}"))
    })?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("response_type", "code");
        pairs.append_pair("client_id", oauth.client_id.trim());
        if let Some(redirect) = oauth.redirect_uri.as_deref().filter(|s| !s.trim().is_empty()) {
            pairs.append_pair("redirect_uri", redirect.trim());
        }
        if !oauth.scopes.is_empty() {
            pairs.append_pair("scope", &oauth.scopes.join(" "));
        }
        if !state.trim().is_empty() {
            pairs.append_pair("state", state.trim());
        }
        if oauth.use_pkce
            && let Some(challenge) = code_challenge.filter(|c| !c.trim().is_empty())
        {
            pairs.append_pair("code_challenge", challenge.trim());
            pairs.append_pair("code_challenge_method", "S256");
        }
    }
    Ok(url.into())
}

/// Refreshes an OAuth token set via `grant_type=refresh_token` when expired (or within 30s).
pub fn refresh_oauth_token_if_needed(
    oauth: &McpOAuthConfig,
    current: McpOAuthTokenSet,
    now_unix_ms: u64,
    refresh_override: Option<&str>,
) -> Result<(McpOAuthTokenSet, bool), McpError> {
    const EXPIRY_SKEW_MS: u64 = 30_000;
    let expires_at = current.expires_at_unix_ms.or(oauth.expires_at_unix_ms);
    let is_expired = expires_at.is_some_and(|exp| now_unix_ms.saturating_add(EXPIRY_SKEW_MS) >= exp);
    if !is_expired {
        return Ok((current, false));
    }
    let refresh_token = current
        .refresh_token
        .as_deref()
        .or(refresh_override)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(McpError::SignInExpired)?
        .to_owned();
    let token_url = oauth
        .token_url
        .as_deref()
        .or(current.token_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            McpError::InvalidConfig("MCP OAuth `token_url` is required to refresh expired token".into())
        })?;
    let mut refreshed = exchange_refresh_token(
        token_url,
        oauth.client_id.trim(),
        &refresh_token,
        &oauth.scopes,
        now_unix_ms,
    )
    .map_err(|err| match err {
        // Signing in again would not help.
        McpError::Transport(_)
        | McpError::Moved { .. }
        | McpError::AddressRefused(_)
        | McpError::SignInUnavailable => err,
        _ => McpError::SignInExpired,
    })?;
    refreshed.token_url = current.token_url;
    Ok((refreshed, true))
}

/// Persists an OAuth token set through the active [`McpCredentialResolver`], updating
/// both `token_credential_key` and optional `refresh_credential_key`.
pub fn persist_oauth_tokens(
    oauth: &McpOAuthConfig,
    token_key: &str,
    tokens: &McpOAuthTokenSet,
    credentials: &dyn McpCredentialResolver,
) -> Result<(), McpError> {
    validate_credential_key(token_key)?;
    if tokens.access_token.trim().is_empty() {
        return Err(McpError::Credential(
            "MCP OAuth access_token must not be empty".into(),
        ));
    }
    let encoded = serde_json::to_string(tokens)?;
    credentials.store_secret(token_key, &encoded)?;
    if let Some(refresh_key) = oauth
        .refresh_credential_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(refresh_token) = tokens
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        validate_credential_key(refresh_key)?;
        credentials.store_secret(refresh_key, refresh_token)?;
    }
    Ok(())
}

/// Resolves an active OAuth token set from the credential resolver, refreshing and persisting if expired.
pub fn resolve_oauth_token_set(
    oauth: &McpOAuthConfig,
    credentials: &dyn McpCredentialResolver,
    now_unix_ms: u64,
) -> Result<Option<McpOAuthTokenSet>, McpError> {
    let Some(token_key) = oauth
        .token_credential_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let Some(raw) = credentials.read_secret(token_key)? else {
        return Ok(None);
    };
    let parsed: McpOAuthTokenSet = if raw.trim().starts_with('{') {
        serde_json::from_str(raw.trim()).map_err(|err| {
            McpError::Credential(format!("invalid MCP OAuth token payload: {err}"))
        })?
    } else {
        McpOAuthTokenSet {
            access_token: raw.trim().to_owned(),
            refresh_token: None,
            token_type: Some("Bearer".to_owned()),
            expires_at_unix_ms: oauth.expires_at_unix_ms,
            scope: None,
            token_url: None,
        }
    };
    let refresh_override = oauth
        .refresh_credential_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|k| credentials.read_secret(k).ok().flatten());
    let (resolved, did_refresh) =
        refresh_oauth_token_if_needed(oauth, parsed, now_unix_ms, refresh_override.as_deref())?;
    if did_refresh {
        persist_oauth_tokens(oauth, token_key, &resolved, credentials)?;
    }
    Ok(Some(resolved))
}

/// Resolves an active OAuth access token from the credential resolver, refreshing and persisting if expired.
pub fn resolve_oauth_access_token(
    oauth: &McpOAuthConfig,
    credentials: &dyn McpCredentialResolver,
    now_unix_ms: u64,
) -> Result<Option<String>, McpError> {
    Ok(resolve_oauth_token_set(oauth, credentials, now_unix_ms)?.map(|set| set.access_token))
}

/// Exchanges an OAuth 2.1 authorization code (with optional PKCE `code_verifier`) at `token_url`.
pub fn exchange_oauth_authorization_code(
    oauth: &McpOAuthConfig,
    code: &str,
    code_verifier: Option<&str>,
    redirect_uri_override: Option<&str>,
    now_unix_ms: u64,
) -> Result<McpOAuthTokenSet, McpError> {
    let token_url = oauth
        .token_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            McpError::InvalidConfig(
                "MCP OAuth `token_url` is required to exchange authorization code".into(),
            )
        })?;
    let client_id = oauth.client_id.trim();
    if client_id.is_empty() {
        return Err(McpError::InvalidConfig(
            "MCP OAuth `client_id` must not be empty".into(),
        ));
    }
    let clean_code = code.trim();
    if clean_code.is_empty() {
        return Err(McpError::Credential(
            "MCP OAuth authorization `code` must not be empty".into(),
        ));
    }
    let verifier = code_verifier.map(str::trim).filter(|s| !s.is_empty());
    if oauth.use_pkce && verifier.is_none() {
        return Err(McpError::InvalidConfig(
            "MCP OAuth PKCE `code_verifier` is required".into(),
        ));
    }

    address::check(token_url)?;
    let client = same_origin(address::client())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|err| McpError::Transport(format!("failed building OAuth HTTP client: {err}")))?;
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("grant_type", "authorization_code");
    serializer.append_pair("client_id", client_id);
    serializer.append_pair("code", clean_code);
    if let Some(redirect_uri) = redirect_uri_override
        .or(oauth.redirect_uri.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        serializer.append_pair("redirect_uri", redirect_uri);
    }
    if oauth.use_pkce
        && let Some(v) = verifier
    {
        serializer.append_pair("code_verifier", v);
    }
    let body = serializer.finish();
    let resp = client
        .post(token_url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
        .send()
        .map_err(|err| {
            moved(&err, SIGN_IN_SERVICE).unwrap_or_else(|| {
                McpError::Transport(format!("OAuth authorization_code request failed: {err}"))
            })
        })?;
    let status = resp.status();
    let payload: serde_json::Value = resp.json().map_err(|err| {
        McpError::Protocol(format!(
            "invalid JSON from OAuth token endpoint (status={}): {err}",
            status.as_u16()
        ))
    })?;
    parse_oauth_token_response(status, &payload, None, now_unix_ms, "authorization_code")
}

/// Runs a real loopback `127.0.0.1:0` OAuth 2.1 PKCE login flow, exchanging the callback code
/// and persisting tokens under `mcp.oauth.<server>` (or `oauth.token_credential_key`).
pub fn run_oauth_pkce_login<F>(
    server_name: &str,
    oauth: &McpOAuthConfig,
    credentials: &dyn McpCredentialResolver,
    timeout: Duration,
    open_authorize_url: F,
) -> Result<McpOAuthTokenSet, McpError>
where
    F: FnOnce(&str) -> Result<(), McpError>,
{
    let clean_server = server_name.trim();
    validate_server_name(clean_server)?;

    let parsed_redirect = oauth
        .redirect_uri
        .as_deref()
        .and_then(|u| Url::parse(u.trim()).ok());
    let bind_host = parsed_redirect
        .as_ref()
        .and_then(|u| u.host_str())
        .filter(|h| *h == "127.0.0.1" || *h == "localhost")
        .unwrap_or("127.0.0.1")
        .to_owned();
    let explicit_port = parsed_redirect
        .as_ref()
        .and_then(|u| u.port())
        .filter(|p| *p != 0);
    let bind_addr = explicit_port
        .map(|p| format!("127.0.0.1:{p}"))
        .unwrap_or_else(|| "127.0.0.1:0".to_owned());
    let listener = TcpListener::bind(&bind_addr).map_err(|err| {
        McpError::Transport(format!(
            "failed binding OAuth loopback callback `{bind_addr}`: {err}"
        ))
    })?;
    let addr = listener.local_addr().map_err(|err| {
        McpError::Transport(format!("failed reading OAuth loopback address: {err}"))
    })?;
    listener.set_nonblocking(true).map_err(|err| {
        McpError::Transport(format!(
            "failed configuring OAuth loopback listener: {err}"
        ))
    })?;

    let callback_path = parsed_redirect
        .as_ref()
        .map(|u| u.path().to_owned())
        .filter(|p| !p.is_empty() && p != "/")
        .unwrap_or_else(|| "/callback".to_owned());
    let redirect_uri = format!("http://{bind_host}:{}{}", addr.port(), callback_path);

    let state = random_base64url_token(16)?;
    let verifier = if oauth.use_pkce {
        Some(random_base64url_token(32)?)
    } else {
        None
    };
    let challenge = verifier.as_deref().map(generate_pkce_challenge);

    let mut effective_oauth = oauth.clone();
    effective_oauth.redirect_uri = Some(redirect_uri.clone());
    let authorize_url = build_oauth_authorize_url(&effective_oauth, &state, challenge.as_deref())?;
    open_authorize_url(&authorize_url)?;

    let deadline = Instant::now() + timeout;
    let code = loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let Some(target) = read_http_request_target(&mut stream) else {
                    continue;
                };
                if target.starts_with("/favicon.ico") {
                    let _ = write_http_html_response(&mut stream, "404 Not Found", "Not found");
                    continue;
                }
                let parsed_url = Url::parse(&format!("http://127.0.0.1{target}")).map_err(|err| {
                    McpError::Protocol(format!("invalid OAuth callback request URI: {err}"))
                })?;
                if parsed_url.path() != callback_path {
                    let _ = write_http_html_response(&mut stream, "404 Not Found", "Not found");
                    continue;
                }
                let params: BTreeMap<String, String> = parsed_url
                    .query_pairs()
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                if let Some(err_code) = params.get("error") {
                    let desc = params
                        .get("error_description")
                        .map(String::as_str)
                        .unwrap_or("");
                    let _ = write_http_html_response(
                        &mut stream,
                        "400 Bad Request",
                        "OAuth authorization failed. You may close this window.",
                    );
                    return Err(McpError::Credential(format!(
                        "OAuth authorization error `{err_code}`: {desc}"
                    )));
                }
                let returned_state = params.get("state").map(String::as_str).unwrap_or("");
                if returned_state != state {
                    let _ = write_http_html_response(
                        &mut stream,
                        "400 Bad Request",
                        "Invalid OAuth state parameter.",
                    );
                    return Err(McpError::Credential("OAuth callback state mismatch".into()));
                }
                let Some(auth_code) = params
                    .get("code")
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                else {
                    let _ = write_http_html_response(
                        &mut stream,
                        "400 Bad Request",
                        "Missing OAuth authorization code.",
                    );
                    return Err(McpError::Credential(
                        "OAuth callback missing authorization `code`".into(),
                    ));
                };
                let _ = write_http_html_response(
                    &mut stream,
                    "200 OK",
                    "Authentication complete. You may close this window.",
                );
                break auth_code;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(McpError::Timeout {
                        operation: "oauth/pkce_callback".into(),
                        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    });
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                return Err(McpError::Transport(format!(
                    "OAuth loopback callback accept failed: {err}"
                )));
            }
        }
    };

    let now_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let tokens = exchange_oauth_authorization_code(
        &effective_oauth,
        &code,
        verifier.as_deref(),
        Some(&redirect_uri),
        now_unix_ms,
    )?;

    let token_key = oauth
        .token_credential_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            scoped_oauth_credential_key(
                clean_server,
                effective_oauth
                    .auth_url
                    .as_deref()
                    .or(effective_oauth.token_url.as_deref()),
            )
        });
    persist_oauth_tokens(oauth, &token_key, &tokens, credentials)?;
    Ok(tokens)
}

/// Signs in to `config` as [`run_oauth_pkce_login`] does, asking the server for addresses that the
/// configuration does not give. A global server remembers these. The configuration of a project may
/// be shared, so there everything is stored with the token.
pub fn sign_in(
    config: &mut McpServerConfig,
    credentials: &dyn McpCredentialResolver,
    timeout: Duration,
    open_authorize_url: impl FnOnce(&str) -> Result<(), McpError>,
) -> Result<(), McpError> {
    let Some(mut oauth) = config.oauth.clone() else {
        return Err(McpError::InvalidConfig(format!(
            "MCP 服务 `{}` 未配置 OAuth",
            config.name
        )));
    };
    let token_url_given = oauth.token_url.is_some();
    if (oauth.auth_url.is_none() || oauth.token_url.is_none())
        && let McpTransportConfig::Http { url, .. } = &config.transport
    {
        match discover_oauth_metadata(url) {
            Ok(found) => {
                oauth.auth_url = oauth.auth_url.or(found.authorization_endpoint);
                oauth.token_url = oauth.token_url.or(found.token_endpoint);
                if oauth.scopes.is_empty() {
                    oauth.scopes = found.scopes_supported;
                }
            }
            Err(err @ (McpError::AddressRefused(_) | McpError::NotEncrypted(_))) => {
                return Err(err);
            }
            Err(_) => {}
        }
    }
    if oauth_label(&oauth).is_none() {
        let hint = oauth.auth_url.as_deref().or(oauth.token_url.as_deref());
        oauth.token_credential_key = Some(scoped_oauth_credential_key(&config.name, hint));
    }
    let mut tokens = run_oauth_pkce_login(
        &config.name,
        &oauth,
        credentials,
        timeout,
        open_authorize_url,
    )?;
    if config.scope == McpConfigScope::Global {
        oauth.expires_at_unix_ms = tokens.expires_at_unix_ms;
        config.oauth = Some(oauth);
    } else if !token_url_given && let Some(label) = oauth_label(&oauth) {
        tokens.token_url = oauth.token_url.clone();
        persist_oauth_tokens(&oauth, label, &tokens, credentials)?;
    }
    Ok(())
}

fn oauth_label(oauth: &McpOAuthConfig) -> Option<&str> {
    let label = oauth.token_credential_key.as_deref()?.trim();
    (!label.is_empty()).then_some(label)
}

const SIGN_IN_SERVICE: &str = "登录服务";

/// A redirect that was not followed.
#[derive(Debug, thiserror::Error)]
#[error("redirected to another address")]
struct Redirected(Url);

/// Says where the service went, or which address is refused, if that is why the request failed.
pub(crate) fn moved(err: &reqwest::Error, what: &'static str) -> Option<McpError> {
    let mut source = std::error::Error::source(err);
    while let Some(err) = source {
        if let Some(refused) = err.downcast_ref::<Refused>() {
            return Some(refused.clone().into());
        }
        if let Some(Redirected(url)) = err.downcast_ref() {
            // It may repeat a secret of the address that was asked.
            let mut url = url.clone();
            url.set_query(None);
            url.set_fragment(None);
            let _ = url.set_username("");
            let _ = url.set_password(None);
            let address = visible(url.as_str());
            return Some(McpError::Moved { what, address });
        }
        source = err.source();
    }
    None
}

/// Whether `to` is served by whoever serves `from`, possibly now encrypted.
pub(crate) fn same_service(from: &Url, to: &Url) -> bool {
    let encrypted = from.scheme() == "http"
        && to.scheme() == "https"
        && from.host_str() == to.host_str()
        && from.port_or_known_default() == Some(80)
        && to.port_or_known_default() == Some(443);
    encrypted || from.origin() == to.origin()
}

/// Redirects may not carry off what a request contains.
pub(crate) fn same_origin(
    client: reqwest::blocking::ClientBuilder,
) -> reqwest::blocking::ClientBuilder {
    client.redirect(reqwest::redirect::Policy::custom(|attempt| {
            let from = attempt.previous().last();
            if !from.is_some_and(|from| same_service(from, attempt.url())) {
                let to = attempt.url().clone();
                attempt.error(Redirected(to))
            } else if attempt.previous().len() > 10 {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        }))
}

fn exchange_refresh_token(
    token_url: &str,
    client_id: &str,
    refresh_token: &str,
    scopes: &[String],
    now_unix_ms: u64,
) -> Result<McpOAuthTokenSet, McpError> {
    address::check(token_url)?;
    let client = same_origin(address::client())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|err| McpError::Transport(format!("failed building OAuth HTTP client: {err}")))?;
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("grant_type", "refresh_token");
    serializer.append_pair("client_id", client_id);
    serializer.append_pair("refresh_token", refresh_token);
    if !scopes.is_empty() {
        serializer.append_pair("scope", &scopes.join(" "));
    }
    let body = serializer.finish();
    let resp = client
        .post(token_url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
        .send()
        .map_err(|err| {
            moved(&err, SIGN_IN_SERVICE).unwrap_or_else(|| {
                McpError::Transport(format!("OAuth token refresh request failed: {err}"))
            })
        })?;
    let status = resp.status();
    if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(McpError::SignInUnavailable);
    }
    let payload: serde_json::Value = resp.json().map_err(|err| {
        McpError::Protocol(format!(
            "invalid JSON from OAuth token endpoint (status={}): {err}",
            status.as_u16()
        ))
    })?;
    parse_oauth_token_response(status, &payload, Some(refresh_token), now_unix_ms, "refresh")
}

fn parse_oauth_token_response(
    status: reqwest::StatusCode,
    payload: &serde_json::Value,
    fallback_refresh_token: Option<&str>,
    now_unix_ms: u64,
    context: &str,
) -> Result<McpOAuthTokenSet, McpError> {
    if !status.is_success() {
        return Err(McpError::Credential(format!(
            "OAuth token {context} failed with HTTP {}: {payload}",
            status.as_u16()
        )));
    }
    let access_token = payload
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            McpError::Protocol(format!("OAuth {context} response missing `access_token`"))
        })?
        .to_owned();
    let new_refresh = payload
        .get("refresh_token")
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_refresh_token.map(str::to_owned));
    let expires_at_unix_ms = payload
        .get("expires_in")
        .and_then(serde_json::Value::as_u64)
        .map(|secs| now_unix_ms.saturating_add(secs.saturating_mul(1_000)));
    Ok(McpOAuthTokenSet {
        access_token,
        refresh_token: new_refresh,
        token_type: payload
            .get("token_type")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        expires_at_unix_ms,
        scope: payload
            .get("scope")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        token_url: None,
    })
}

fn random_base64url_token(byte_len: usize) -> Result<String, McpError> {
    let mut out = vec![0u8; byte_len];
    if !out.is_empty() {
        getrandom::getrandom(&mut out).map_err(|err| {
            McpError::Credential(format!(
                "system CSPRNG unavailable for OAuth PKCE token: {err}"
            ))
        })?;
    }
    Ok(base64url_encode_no_pad(&out))
}

fn read_http_request_target(stream: &mut std::net::TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).ok()? == 0 {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let _method = parts.next()?;
    let target = parts.next()?.to_owned();
    // Drain headers cleanly before replying.
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.trim().is_empty() => break,
            Ok(_) => {}
        }
    }
    Some(target)
}

fn write_http_html_response(
    stream: &mut std::net::TcpStream,
    status: &str,
    message: &str,
) -> std::io::Result<()> {
    let body = format!("<!doctype html><html><body><p>{message}</p></body></html>");
    let raw = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(raw.as_bytes())?;
    stream.flush()
}

/// Transport definition for an MCP server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_credential_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_header: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_scheme: Option<String>,
    },
}

/// Fully normalized MCP server configuration entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: McpTransportConfig,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_true")]
    pub requires_approval: bool,
    #[serde(default = "default_global_scope")]
    pub scope: McpConfigScope,
    #[serde(default, skip_serializing_if = "is_false")]
    pub legacy_sse: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOAuthConfig>,
}

impl McpServerConfig {
    /// Whether it depends on the directory it is used in. Global servers do only if they say so.
    pub(crate) fn runs_in_workspace(&self) -> bool {
        match &self.transport {
            McpTransportConfig::Stdio { cwd, .. } => {
                self.scope == McpConfigScope::Project
                    || cwd.as_ref().is_some_and(|cwd| cwd.is_relative())
            }
            McpTransportConfig::Http { .. } => false,
        }
    }

    /// Everything that decides who receives the credentials.
    pub fn destination(&self) -> serde_json::Value {
        match &self.transport {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => json!([command, args, env, cwd]),
            McpTransportConfig::Http { url, .. } => {
                let token_url = self
                    .oauth
                    .as_ref()
                    .and_then(|oauth| oauth.token_url.as_deref())
                    .map(str::trim)
                    .filter(|url| !url.is_empty());
                json!([url, token_url])
            }
        }
    }

    /// The configurable texts in which `${…}` is replaced.
    fn templates(&self) -> Vec<&str> {
        let texts: Vec<&String> = match &self.transport {
            McpTransportConfig::Stdio {
                command, args, env, ..
            } => [command]
                .into_iter()
                .chain(args)
                .chain(env.values())
                .collect(),
            McpTransportConfig::Http { url, headers, .. } => {
                [url].into_iter().chain(headers.values()).collect()
            }
        };
        texts
            .into_iter()
            .flat_map(|text| text.split("${").skip(1))
            .filter_map(|rest| rest.split_once('}').map(|(inside, _)| inside))
            .collect()
    }

    /// The environment variables of the user whose values it receives.
    fn used_variables(&self) -> Vec<String> {
        let names: BTreeSet<&str> = self
            .templates()
            .into_iter()
            .map(|inside| {
                inside
                    .split_once(":-")
                    .map_or(inside, |(name, _)| name)
                    .trim()
            })
            .filter(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            })
            .collect();
        names.into_iter().map(str::to_owned).collect()
    }

    /// What the configuration calls the stored credentials it uses.
    pub fn credential_labels(&self) -> impl Iterator<Item = &str> {
        let key = match &self.transport {
            McpTransportConfig::Stdio { .. } => None,
            McpTransportConfig::Http {
                auth_credential_key,
                ..
            } => auth_credential_key.as_deref(),
        };
        let oauth = self.oauth.as_ref();
        key.into_iter()
            .chain(oauth.and_then(|oauth| oauth.token_credential_key.as_deref()))
            .chain(oauth.and_then(|oauth| oauth.refresh_credential_key.as_deref()))
            .chain(
                self.templates()
                    .into_iter()
                    .filter_map(|inside| inside.strip_prefix("keyring:")),
            )
            .map(str::trim)
            .filter(|label| !label.is_empty())
    }

    /// Calls the stored credentials something else.
    pub fn rename_credentials(&mut self, rename: impl Fn(&str) -> String) {
        let labels: BTreeSet<String> = self.credential_labels().map(str::to_owned).collect();
        let named = |key: &mut Option<String>| {
            if let Some(key) = key.as_mut().filter(|key| !key.trim().is_empty()) {
                *key = rename(key.trim());
            }
        };
        let in_text = |text: &mut String| {
            for label in &labels {
                let reference = format!("${{keyring:{label}}}");
                *text = text.replace(&reference, &format!("${{keyring:{}}}", rename(label)));
            }
        };
        match &mut self.transport {
            McpTransportConfig::Stdio {
                command, args, env, ..
            } => {
                in_text(command);
                args.iter_mut().for_each(in_text);
                env.values_mut().for_each(in_text);
            }
            McpTransportConfig::Http {
                url,
                headers,
                auth_credential_key,
                ..
            } => {
                in_text(url);
                headers.values_mut().for_each(in_text);
                named(auth_credential_key);
            }
        }
        if let Some(oauth) = &mut self.oauth {
            named(&mut oauth.token_credential_key);
            named(&mut oauth.refresh_credential_key);
        }
    }

    /// What the user is asked about before a server of a project starts. Environment references
    /// count as written, so another value does not ask again.
    pub fn project_command(&self) -> Option<ProjectCommand> {
        if self.scope == McpConfigScope::Global {
            return None;
        }
        let runs = match &self.transport {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => Runs::Program {
                directory: cwd.as_deref(),
                env,
                program: command,
                args,
            },
            McpTransportConfig::Http {
                url,
                headers,
                auth_credential_key,
                auth_header,
                auth_scheme,
            } => {
                let own_token = auth_credential_key.is_some();
                let sent = auth_header
                    .as_deref()
                    .filter(|_| own_token)
                    .unwrap_or("Authorization");
                let scheme = auth_scheme
                    .as_deref()
                    .filter(|_| own_token)
                    .unwrap_or("Bearer");
                Runs::Address {
                    url,
                    headers: headers
                        .iter()
                        .map(|(name, value)| (name.as_str(), value.as_str()))
                        .collect(),
                    sign_in: (own_token || self.oauth.is_some()).then_some((sent, scheme.trim())),
                }
            }
        };
        let definition = json!({
            "name": self.name,
            "transport": self.transport,
            "requires_approval": self.requires_approval,
            "legacy_sse": self.legacy_sse,
            "oauth": self.oauth,
        });
        let mut command = ProjectCommand::new(
            ProjectCommandKind::McpServer,
            &self.name,
            &runs,
            &definition,
        );
        command.unasked = !self.requires_approval;
        if self.credential_labels().next().is_some() {
            command.details.push(match &self.transport {
                McpTransportConfig::Stdio { .. } => ProjectCommandDetail::SignInHandedOver,
                McpTransportConfig::Http { url, .. } => {
                    ProjectCommandDetail::SignInSentTo(url.clone())
                }
            });
        }
        let used = self.used_variables();
        if !used.is_empty() {
            command.details.push(ProjectCommandDetail::Uses(used));
        }
        if let Some(oauth) = &self.oauth {
            let address = |url: &Option<String>| url.clone().filter(|url| !url.trim().is_empty());
            command
                .details
                .extend(address(&oauth.auth_url).map(ProjectCommandDetail::SignInAt));
            command
                .details
                .extend(address(&oauth.token_url).map(ProjectCommandDetail::SignInRenewedAt));
        }
        Some(command)
    }

    pub fn stdio(name: impl Into<String>, command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            transport: McpTransportConfig::Stdio {
                command: command.into(),
                args,
                env: BTreeMap::new(),
                cwd: None,
            },
            enabled: true,
            timeout_ms: DEFAULT_MCP_TIMEOUT_MS,
            requires_approval: true,
            scope: McpConfigScope::Global,
            legacy_sse: false,
            source_path: None,
            oauth: None,
        }
    }

    pub fn http(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            transport: McpTransportConfig::Http {
                url: url.into(),
                headers: BTreeMap::new(),
                auth_credential_key: None,
                auth_header: None,
                auth_scheme: None,
            },
            enabled: true,
            timeout_ms: DEFAULT_MCP_TIMEOUT_MS,
            requires_approval: true,
            scope: McpConfigScope::Global,
            legacy_sse: false,
            source_path: None,
            oauth: None,
        }
    }

    pub fn sse(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self::http(name, url).with_legacy_sse(true)
    }

    pub fn with_legacy_sse(mut self, legacy_sse: bool) -> Self {
        self.legacy_sse = legacy_sse;
        self
    }

    /// Returns a copy with `${ENV_VAR}` and `${ENV_VAR:-default}` expanded across
    /// command, args, env values, URL, and HTTP headers.
    pub fn with_expanded_env(&self) -> Self {
        let mut cloned = self.clone();
        match &mut cloned.transport {
            McpTransportConfig::Stdio {
                command, args, env, ..
            } => {
                *command = expand_env_vars(command);
                for arg in args {
                    *arg = expand_env_vars(arg);
                }
                for val in env.values_mut() {
                    *val = expand_env_vars(val);
                }
            }
            McpTransportConfig::Http { url, headers, .. } => {
                *url = expand_env_vars(url);
                for val in headers.values_mut() {
                    *val = expand_env_vars(val);
                }
            }
        }
        cloned
    }

    pub fn normalized(mut self) -> Result<Self, McpError> {
        self.name = self.name.trim().to_owned();
        validate_server_name(&self.name)?;
        if self.timeout_ms == 0 {
            return Err(McpError::InvalidConfig(format!(
                "MCP server `{}` timeout_ms must be greater than zero",
                self.name
            )));
        }
        if self.scope == McpConfigScope::Project
            && matches!(self.transport, McpTransportConfig::Http { .. })
            && let Some(oauth) = &mut self.oauth
        {
            // Earlier versions wrote these into the file, which the worktrees do not get.
            let own = scoped_oauth_credential_key(&self.name, None);
            let generated = |label: &str| {
                label
                    .strip_prefix(own.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
            };
            if oauth_label(oauth).is_none_or(generated) {
                oauth.token_credential_key = Some(own);
            }
            oauth.expires_at_unix_ms = None;
        }
        if let Some(oauth) = &mut self.oauth {
            for url in [&mut oauth.auth_url, &mut oauth.token_url] {
                url.take_if(|url| url.trim().is_empty());
            }
        }
        match &mut self.transport {
            McpTransportConfig::Stdio { command, .. } => {
                *command = command.trim().to_owned();
                if command.is_empty() || command.contains('\0') {
                    return Err(McpError::InvalidConfig(format!(
                        "MCP stdio server `{}` requires a non-empty command",
                        self.name
                    )));
                }
            }
            McpTransportConfig::Http {
                url,
                auth_credential_key,
                auth_header,
                ..
            } => {
                *url = url.trim().to_owned();
                let validation_url = sanitize_url_for_validation(url);
                let parsed = Url::parse(&validation_url).map_err(|err| {
                    McpError::InvalidConfig(format!(
                        "MCP HTTP server `{}` has invalid url `{url}`: {err}",
                        self.name
                    ))
                })?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(McpError::InvalidConfig(format!(
                        "MCP HTTP server `{}` url must use http or https scheme",
                        self.name
                    )));
                }
                if let Some(key) = auth_credential_key.as_mut() {
                    *key = key.trim().to_owned();
                    if key.is_empty() {
                        *auth_credential_key = None;
                    } else {
                        validate_credential_key(key)?;
                    }
                }
                if let Some(header) = auth_header.as_mut() {
                    *header = header.trim().to_owned();
                    if header.is_empty() {
                        *auth_header = None;
                    }
                }
            }
        }
        Ok(self)
    }
}

/// On-disk JSON representation compatible with standard `mcp.json` (`mcpServers` map).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct McpConfigFile {
    #[serde(rename = "mcpServers", default)]
    mcp_servers: BTreeMap<String, McpServerDiskEntry>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Serialize)]
struct McpServerDiskEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth_credential_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth_header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth_scheme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oauth: Option<McpOAuthConfig>,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
    #[serde(default = "default_true")]
    requires_approval: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl<'de> Deserialize<'de> for McpServerDiskEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let mut map = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;

        fn take_opt<T: serde::de::DeserializeOwned, E: serde::de::Error>(
            map: &mut serde_json::Map<String, serde_json::Value>,
            key: &str,
        ) -> Result<Option<T>, E> {
            let Some(val) = map.remove(key) else {
                return Ok(None);
            };
            if val.is_null() {
                return Ok(None);
            }
            serde_json::from_value(val).map(Some).map_err(E::custom)
        }

        let transport_field: Option<String> = take_opt(&mut map, "transport")?;
        let type_field: Option<String> = take_opt(&mut map, "type")?;
        let transport = transport_field
            .filter(|s| !s.trim().is_empty())
            .or_else(|| type_field.filter(|s| !s.trim().is_empty()));

        let command = take_opt(&mut map, "command")?;
        let args = take_opt(&mut map, "args")?.unwrap_or_default();
        let env = take_opt(&mut map, "env")?.unwrap_or_default();
        let cwd = take_opt(&mut map, "cwd")?;
        let url = take_opt(&mut map, "url")?;
        let headers = take_opt(&mut map, "headers")?.unwrap_or_default();
        let auth_credential_key = take_opt(&mut map, "auth_credential_key")?;
        let auth_header = take_opt(&mut map, "auth_header")?;
        let auth_scheme = take_opt(&mut map, "auth_scheme")?;
        let oauth = take_opt(&mut map, "oauth")?;
        let enabled = take_opt(&mut map, "enabled")?.unwrap_or(true);
        let timeout_ms = take_opt(&mut map, "timeout_ms")?.unwrap_or(DEFAULT_MCP_TIMEOUT_MS);
        let requires_approval = take_opt(&mut map, "requires_approval")?.unwrap_or(true);
        let extra = map.into_iter().collect();

        Ok(Self {
            transport,
            command,
            args,
            env,
            cwd,
            url,
            headers,
            auth_credential_key,
            auth_header,
            auth_scheme,
            oauth,
            enabled,
            timeout_ms,
            requires_approval,
            extra,
        })
    }
}

impl McpServerDiskEntry {
    fn from_config(config: &McpServerConfig) -> Self {
        let mut oauth = config.oauth.clone();
        if config.scope == McpConfigScope::Project
            && let Some(oauth) = &mut oauth
            && oauth_label(oauth) == Some(&scoped_oauth_credential_key(&config.name, None))
        {
            oauth.token_credential_key = None;
        }
        match &config.transport {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => Self {
                transport: Some("stdio".to_owned()),
                command: Some(command.clone()),
                args: args.clone(),
                env: env.clone(),
                cwd: cwd.clone(),
                url: None,
                headers: BTreeMap::new(),
                auth_credential_key: None,
                auth_header: None,
                auth_scheme: None,
                oauth,
                enabled: config.enabled,
                timeout_ms: config.timeout_ms,
                requires_approval: config.requires_approval,
                extra: BTreeMap::new(),
            },
            McpTransportConfig::Http {
                url,
                headers,
                auth_credential_key,
                auth_header,
                auth_scheme,
            } => Self {
                transport: Some(if config.legacy_sse { "sse" } else { "http" }.to_owned()),
                command: None,
                args: Vec::new(),
                env: BTreeMap::new(),
                cwd: None,
                url: Some(url.clone()),
                headers: headers.clone(),
                auth_credential_key: auth_credential_key.clone(),
                auth_header: auth_header.clone(),
                auth_scheme: auth_scheme.clone(),
                oauth,
                enabled: config.enabled,
                timeout_ms: config.timeout_ms,
                requires_approval: config.requires_approval,
                extra: BTreeMap::new(),
            },
        }
    }

    fn into_config(
        self,
        name: String,
        scope: McpConfigScope,
        source_path: Option<PathBuf>,
    ) -> Result<McpServerConfig, McpError> {
        let inferred = self
            .transport
            .as_deref()
            .map(|t| t.trim().to_ascii_lowercase());
        let is_legacy_sse = matches!(inferred.as_deref(), Some("sse"));
        let transport = match inferred.as_deref() {
            Some("stdio") | None if self.command.is_some() => McpTransportConfig::Stdio {
                command: self.command.unwrap_or_default(),
                args: self.args,
                env: self.env,
                cwd: self.cwd,
            },
            Some(
                "http"
                | "sse"
                | "streamable_http"
                | "streamable-http"
                | "streamablehttp",
            )
            | None
                if self.url.is_some() =>
            {
                McpTransportConfig::Http {
                    url: self.url.unwrap_or_default(),
                    headers: self.headers,
                    auth_credential_key: self.auth_credential_key,
                    auth_header: self.auth_header,
                    auth_scheme: self.auth_scheme,
                }
            }
            Some(other) => {
                return Err(McpError::InvalidConfig(format!(
                    "MCP server `{name}` has unsupported or incomplete transport `{other}`"
                )));
            }
            None => {
                return Err(McpError::InvalidConfig(format!(
                    "MCP server `{name}` must specify either `command` (stdio) or `url` (http)"
                )));
            }
        };
        McpServerConfig {
            name,
            transport,
            enabled: self.enabled,
            timeout_ms: self.timeout_ms,
            requires_approval: self.requires_approval,
            scope,
            legacy_sse: is_legacy_sse,
            source_path,
            oauth: self.oauth,
        }
        .normalized()
    }
}

/// Manages global (`$LILIA_HOME/config/mcp.json`) and project (`<workspace>/.lilia/mcp.json`) MCP config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpConfigStore {
    lilia_home: PathBuf,
    workspace_root: Option<PathBuf>,
    /// The directory `workspace_root` is a worktree of.
    main_worktree: Option<PathBuf>,
}

impl McpConfigStore {
    pub fn new(lilia_home: impl Into<PathBuf>, workspace_root: Option<PathBuf>) -> Self {
        Self {
            lilia_home: lilia_home.into(),
            workspace_root,
            main_worktree: None,
        }
    }

    /// Git does not bring untracked files along into a worktree, so the servers saved in one of
    /// `project` count there as well.
    pub fn in_project(mut self, project: Option<PathBuf>) -> Self {
        self.main_worktree =
            project.filter(|project| Some(project) != self.workspace_root.as_ref());
        self
    }

    fn untracked_project_config(&self) -> Option<PathBuf> {
        let main = self
            .main_worktree
            .as_ref()
            .filter(|_| self.workspace_root.is_some())?;
        let path = main.join(".lilia").join(MCP_CONFIG_FILE_NAME);
        (path.is_file() && is_untracked(main, &path)).then_some(path)
    }

    pub fn from_data_paths(paths: &LiliaDataPaths, workspace_root: Option<PathBuf>) -> Self {
        Self::new(paths.home().to_path_buf(), workspace_root)
    }

    pub fn lilia_home(&self) -> &Path {
        &self.lilia_home
    }

    pub fn workspace_root(&self) -> Option<&Path> {
        self.workspace_root.as_deref()
    }

    pub fn with_workspace_root(&self, workspace_root: Option<PathBuf>) -> Self {
        Self {
            lilia_home: self.lilia_home.clone(),
            workspace_root,
            main_worktree: None,
        }
    }

    pub fn global_config_path(&self) -> PathBuf {
        self.lilia_home.join("config").join(MCP_CONFIG_FILE_NAME)
    }

    pub fn project_config_path(&self) -> Option<PathBuf> {
        self.workspace_root
            .as_ref()
            .map(|root| root.join(".lilia").join(MCP_CONFIG_FILE_NAME))
    }

    /// Standard workspace-root `.mcp.json` path (`<workspace>/.mcp.json`).
    pub fn workspace_mcp_json_path(&self) -> Option<PathBuf> {
        self.workspace_root
            .as_ref()
            .map(|root| root.join(WORKSPACE_MCP_CONFIG_FILE_NAME))
    }

    pub fn path_for_scope(&self, scope: McpConfigScope) -> Result<PathBuf, McpError> {
        match scope {
            McpConfigScope::Global => Ok(self.global_config_path()),
            McpConfigScope::Project => self.project_config_path().ok_or_else(|| {
                McpError::InvalidConfig(
                    "project MCP config scope requires an active workspace_root".into(),
                )
            }),
        }
    }

    fn project(&self) -> Option<&PathBuf> {
        self.main_worktree.as_ref().or(self.workspace_root.as_ref())
    }

    /// Where the credentials of `server` are kept.
    pub fn credential_space(&self, server: &McpServerConfig) -> McpCredentialSpace {
        let prefix = (server.scope == McpConfigScope::Project).then(|| {
            let project = self.project().cloned().unwrap_or_default();
            let project = project.canonicalize().unwrap_or(project);
            let path = project.as_os_str();
            let project = match path.to_str() {
                Some(path) => json!(path),
                None => json!(path.as_encoded_bytes()),
            };
            let owner = json!([project, server.name.trim(), server.destination()]);
            let digest = sha256_bytes(owner.to_string().as_bytes());
            let owner: String = digest[..16]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            format!("mcp.project.{owner}.")
        });
        McpCredentialSpace {
            server: server.name.trim().to_owned(),
            prefix,
        }
    }

    /// Everywhere a server of `scope` may use the same credentials as here: also the other
    /// worktrees of the project. `None` if that cannot be told.
    pub(crate) fn stores_sharing_credentials(&self, scope: McpConfigScope) -> Option<Vec<Self>> {
        let mut stores = vec![self.clone()];
        let Some(project) = self.project().filter(|_| scope == McpConfigScope::Project) else {
            return Some(stores);
        };
        let git = |args: &[&str]| -> Option<String> {
            let output = git_in(project).args(args).output().ok()?;
            let text = String::from_utf8(output.stdout).ok()?;
            // Not a repository: there are no worktrees.
            Some(if output.status.success() {
                text
            } else {
                String::new()
            })
        };
        let within = git(&["rev-parse", "--show-prefix"])?;
        let worktrees = git(&["worktree", "list", "--porcelain", "-z"])?;
        let roots = worktrees
            .split('\0')
            .filter_map(|line| line.strip_prefix("worktree "))
            .map(PathBuf::from);
        let directories = roots
            .flat_map(|root| [root.join(within.trim_end_matches('\n')), root])
            .chain([project.clone()]);
        for directory in directories {
            stores.push(
                self.with_workspace_root(Some(directory))
                    .in_project(Some(project.clone())),
            );
        }
        Some(stores)
    }

    /// Loads global config and overlays `<workspace>/.mcp.json` and `<workspace>/.lilia/mcp.json`
    /// cleanly by server name.
    pub fn load_merged(&self) -> Result<Vec<McpServerConfig>, McpError> {
        self.load_merged_where(|_| true)
    }

    /// Like [`Self::load_merged`], but a project server only takes the place of a global one if it
    /// `may`.
    pub fn load_merged_where(
        &self,
        may: impl Fn(&McpServerConfig) -> bool,
    ) -> Result<Vec<McpServerConfig>, McpError> {
        let mut merged = BTreeMap::new();
        for server in self.load_scope(McpConfigScope::Global)? {
            merged.insert(server.name.clone(), server);
        }
        if self.project_config_path().is_some() {
            for server in self.load_scope(McpConfigScope::Project)? {
                if !merged.contains_key(&server.name) || may(&server) {
                    merged.insert(server.name.clone(), server);
                }
            }
        }
        Ok(merged.into_values().collect())
    }

    /// Loads servers defined strictly in the given scope (for `Project`, merges `<workspace>/.mcp.json`
    /// beneath `<workspace>/.lilia/mcp.json`).
    pub fn load_scope(&self, scope: McpConfigScope) -> Result<Vec<McpServerConfig>, McpError> {
        let mut merged = BTreeMap::new();
        if scope == McpConfigScope::Project
            && let Some(path) = self.untracked_project_config()
        {
            for (name, entry) in read_config_file(&path)?.mcp_servers {
                let cfg = entry.into_config(name, scope, Some(path.clone()))?;
                merged.insert(cfg.name.clone(), cfg);
            }
        }
        if scope == McpConfigScope::Project
            && let Some(ws_mcp_json) = self.workspace_mcp_json_path()
            && ws_mcp_json.exists()
        {
            let file = read_config_file(&ws_mcp_json)?;
            for (name, entry) in file.mcp_servers {
                let cfg = entry.into_config(name, scope, Some(ws_mcp_json.clone()))?;
                merged.insert(cfg.name.clone(), cfg);
            }
        }
        let path = self.path_for_scope(scope)?;
        let file = read_config_file(&path)?;
        for (name, entry) in file.mcp_servers {
            let cfg = entry.into_config(name, scope, Some(path.clone()))?;
            merged.insert(cfg.name.clone(), cfg);
        }
        Ok(merged.into_values().collect())
    }

    fn candidate_paths_for_scope(&self, scope: McpConfigScope) -> Result<Vec<PathBuf>, McpError> {
        match scope {
            McpConfigScope::Global => Ok(vec![self.global_config_path()]),
            McpConfigScope::Project => {
                let primary = self.path_for_scope(McpConfigScope::Project)?;
                let mut paths = vec![primary];
                if let Some(ws_mcp) = self.workspace_mcp_json_path() {
                    paths.push(ws_mcp);
                }
                paths.extend(self.untracked_project_config());
                Ok(paths)
            }
        }
    }

    /// Adds or updates a server entry in the specified scope and returns the updated merged list.
    pub fn upsert_server(
        &self,
        scope: McpConfigScope,
        mut server: McpServerConfig,
    ) -> Result<Vec<McpServerConfig>, McpError> {
        server.scope = scope;
        let server = server.normalized()?;
        let valid_paths = self.candidate_paths_for_scope(scope)?;
        let path = server
            .source_path
            .as_ref()
            .filter(|p| valid_paths.iter().any(|candidate| candidate == *p))
            .cloned()
            .or_else(|| {
                valid_paths
                    .iter()
                    .find(|candidate| {
                        candidate.exists()
                            && read_config_file(candidate)
                                .ok()
                                .is_some_and(|f| f.mcp_servers.contains_key(&server.name))
                    })
                    .cloned()
            })
            .unwrap_or_else(|| valid_paths.into_iter().next().expect("non-empty scope paths"));
        let mut file = read_config_file(&path)?;
        let existing_extra = file
            .mcp_servers
            .get(&server.name)
            .map(|existing| existing.extra.clone())
            .unwrap_or_default();
        let mut entry = McpServerDiskEntry::from_config(&server);
        entry.extra = existing_extra;
        file.mcp_servers.insert(server.name.clone(), entry);
        write_config_file(&path, &file)?;
        self.load_merged()
    }

    /// Removes a server entry from its defining file in the specified scope. Returns `true` if removed.
    pub fn remove_server(&self, scope: McpConfigScope, name: &str) -> Result<bool, McpError> {
        let key = name.trim();
        let mut any_removed = false;
        for path in self.candidate_paths_for_scope(scope)? {
            if !path.exists() {
                continue;
            }
            let mut file = read_config_file(&path)?;
            if file.mcp_servers.remove(key).is_some() {
                write_config_file(&path, &file)?;
                any_removed = true;
            }
        }
        Ok(any_removed)
    }

    /// Enables or disables a server in its defining file within the specified scope.
    pub fn set_server_enabled(
        &self,
        scope: McpConfigScope,
        name: &str,
        enabled: bool,
    ) -> Result<McpServerConfig, McpError> {
        let key = name.trim();
        for path in self.candidate_paths_for_scope(scope)? {
            if !path.exists() {
                continue;
            }
            let mut file = read_config_file(&path)?;
            if let Some(entry) = file.mcp_servers.get_mut(key) {
                entry.enabled = enabled;
                let updated = entry
                    .clone()
                    .into_config(key.to_owned(), scope, Some(path.clone()))?;
                write_config_file(&path, &file)?;
                return Ok(updated);
            }
        }
        Err(McpError::ServerNotFound(key.to_owned()))
    }

    /// Imports servers from a Claude Desktop `claude_desktop_config.json` file into `scope`
    /// without overwriting existing server definitions, migrating secret-looking env keys safely.
    pub fn import_claude_desktop_config(
        &self,
        path: &Path,
        scope: McpConfigScope,
    ) -> Result<Vec<McpServerConfig>, McpError> {
        let report = self.import_claude_desktop_config_with_options(
            path,
            scope,
            ClaudeImportOptions::default(),
            &KeyringCredentialResolver,
        )?;
        Ok(report.imported)
    }

    /// Imports servers from a Claude Desktop config with explicit collision/secret-migration options
    /// and a full per-server [`ClaudeImportReport`].
    pub fn import_claude_desktop_config_with_options(
        &self,
        path: &Path,
        scope: McpConfigScope,
        options: ClaudeImportOptions,
        credentials: &dyn McpCredentialResolver,
    ) -> Result<ClaudeImportReport, McpError> {
        let mut parsed_report = parse_claude_desktop_config_raw(path)?;
        let existing_names: BTreeSet<String> = self
            .load_scope(scope)?
            .into_iter()
            .map(|s| s.name)
            .collect();

        let mut report = ClaudeImportReport {
            imported: Vec::new(),
            skipped: parsed_report.skipped,
            warnings: parsed_report.warnings,
        };

        for mut server in parsed_report.imported.drain(..) {
            if !options.overwrite && existing_names.contains(&server.name) {
                report.warnings.push(format!(
                    "skipped MCP server `{}`: already exists in {:?} scope",
                    server.name, scope
                ));
                report.skipped.push(server.name);
                continue;
            }
            server.scope = scope;
            if options.migrate_secrets {
                // Where they are kept depends on what the server looks like afterwards.
                let mut migrated = server.clone();
                let nowhere = InMemoryCredentialResolver::new();
                migrate_server_secrets(&mut migrated, Some(&nowhere), &mut Vec::new());
                let own = self
                    .credential_space(&migrated.normalized()?)
                    .resolver(credentials);
                migrate_server_secrets(&mut server, Some(&own), &mut report.warnings);
            }
            server.source_path = None;
            let server = server.normalized()?;
            self.upsert_server(scope, server.clone())?;
            report.imported.push(server);
        }
        Ok(report)
    }
}

fn git_in(repository: &Path) -> std::process::Command {
    let mut git = std::process::Command::new("git");
    git.args(["-c", "core.fsmonitor=false"])
        .current_dir(repository)
        .stdin(std::process::Stdio::null());
    lilia_platform::process_tree::ProcessTreeGuard::configure_command(&mut git, true);
    git
}

fn is_untracked(repository: &Path, file: &Path) -> bool {
    git_in(repository)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(file)
        .output()
        .is_ok_and(|output| output.status.code() == Some(1))
}

/// Options controlling Claude Desktop MCP config import behavior.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeImportOptions {
    pub overwrite: bool,
    pub migrate_secrets: bool,
}

impl Default for ClaudeImportOptions {
    fn default() -> Self {
        Self {
            overwrite: false,
            migrate_secrets: true,
        }
    }
}

/// Per-server outcome and diagnostics from importing a Claude Desktop config.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeImportReport {
    pub imported: Vec<McpServerConfig>,
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
}

/// Parses a Claude Desktop `claude_desktop_config.json` file (`mcpServers` map) into
/// normalized [`McpServerConfig`] entries without modifying disk state or keeping raw secret env values.
pub fn import_claude_desktop_config(path: &Path) -> Result<Vec<McpServerConfig>, McpError> {
    Ok(parse_claude_desktop_config_with_report(path)?.imported)
}

/// Parses a Claude Desktop `claude_desktop_config.json` file with per-server warnings and
/// sanitized names/secret placeholders without aborting on individual invalid entries.
pub fn parse_claude_desktop_config_with_report(path: &Path) -> Result<ClaudeImportReport, McpError> {
    let mut report = parse_claude_desktop_config_raw(path)?;
    for server in &mut report.imported {
        migrate_server_secrets(server, None, &mut report.warnings);
    }
    Ok(report)
}

fn parse_claude_desktop_config_raw(path: &Path) -> Result<ClaudeImportReport, McpError> {
    if !path.exists() {
        return Err(McpError::InvalidConfig(format!(
            "Claude Desktop config `{}` does not exist",
            path.display()
        )));
    }
    let file = read_config_file(path)?;
    let mut report = ClaudeImportReport::default();
    let mut seen_names = HashSet::new();

    for (raw_name, entry) in file.mcp_servers {
        let trimmed_raw = raw_name.trim();
        let name = if validate_server_name(trimmed_raw).is_ok() {
            trimmed_raw.to_owned()
        } else {
            let sanitized = sanitize_server_name(trimmed_raw);
            if sanitized.is_empty() || validate_server_name(&sanitized).is_err() {
                report.warnings.push(format!(
                    "skipped MCP server `{raw_name}`: invalid server name"
                ));
                report.skipped.push(raw_name);
                continue;
            }
            report.warnings.push(format!(
                "sanitized MCP server name `{raw_name}` -> `{sanitized}`"
            ));
            sanitized
        };
        if !seen_names.insert(name.clone()) {
            report.warnings.push(format!(
                "skipped MCP server `{raw_name}`: duplicate normalized name `{name}`"
            ));
            report.skipped.push(raw_name);
            continue;
        }
        match entry.into_config(name.clone(), McpConfigScope::Global, Some(path.to_path_buf())) {
            Ok(cfg) => report.imported.push(cfg),
            Err(err) => {
                report.warnings.push(format!(
                    "skipped MCP server `{name}`: {err}"
                ));
                report.skipped.push(name);
            }
        }
    }
    Ok(report)
}

fn sanitize_server_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
            last_dash = ch == '-';
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches(['-', '_']).to_owned()
}

fn migrate_server_secrets(
    server: &mut McpServerConfig,
    credentials: Option<&dyn McpCredentialResolver>,
    warnings: &mut Vec<String>,
) {
    let server_name = server.name.clone();
    match &mut server.transport {
        McpTransportConfig::Stdio { env, .. } => {
            for (key, value) in env.iter_mut() {
                let trimmed = value.trim();
                if trimmed.is_empty() || contains_env_placeholder(trimmed) {
                    continue;
                }
                if is_secret_env_key(key) || looks_like_raw_secret(trimmed) {
                    let cred_key = format!("mcp.{server_name}.env.{key}");
                    if let Some(resolver) = credentials
                        && resolver.store_secret(&cred_key, trimmed).is_ok()
                    {
                        *value = format!("${{keyring:{cred_key}}}");
                        warnings.push(format!(
                            "migrated secret env `{key}` for MCP server `{server_name}` to credential `{cred_key}`"
                        ));
                    } else {
                        *value = format!("${{{key}}}");
                        warnings.push(format!(
                            "replaced raw secret env `{key}` for MCP server `{server_name}` with `${{{key}}}` placeholder"
                        ));
                    }
                }
            }
        }
        McpTransportConfig::Http { headers, .. } => {
            for (header_name, value) in headers.iter_mut() {
                let trimmed = value.trim();
                if trimmed.is_empty() || contains_env_placeholder(trimmed) {
                    continue;
                }
                if is_secret_header(header_name) || looks_like_raw_secret(trimmed) {
                    let sanitized_header = sanitize_server_name(&header_name.to_ascii_uppercase());
                    let cred_key = format!("mcp.{server_name}.header.{sanitized_header}");
                    if let Some(resolver) = credentials
                        && resolver.store_secret(&cred_key, trimmed).is_ok()
                    {
                        *value = format!("${{keyring:{cred_key}}}");
                        warnings.push(format!(
                            "migrated secret header `{header_name}` for MCP server `{server_name}` to credential `{cred_key}`"
                        ));
                    } else {
                        let env_placeholder = format!(
                            "MCP_{}_{}",
                            server_name.to_ascii_uppercase().replace('-', "_"),
                            sanitized_header.replace('-', "_")
                        );
                        *value = format!("${{{env_placeholder}}}");
                        warnings.push(format!(
                            "replaced raw secret header `{header_name}` for MCP server `{server_name}` with `${{{env_placeholder}}}` placeholder"
                        ));
                    }
                }
            }
        }
    }
}

fn contains_env_placeholder(raw: &str) -> bool {
    if let Some(start) = raw.find("${") {
        raw[start + 2..].contains('}')
    } else {
        false
    }
}

fn is_secret_env_key(key: &str) -> bool {
    const SECRET_SUBSTRINGS: &[&str] =
        &["API_KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL", "PRIVATE_KEY"];
    const SECRET_PREFIXES: &[&str] = &[
        "AWS_",
        "OPENAI_",
        "ANTHROPIC_",
        "DEEPSEEK_",
        "GH_",
        "GITHUB_",
    ];
    let upper = key.to_ascii_uppercase();
    SECRET_SUBSTRINGS.iter().any(|s| upper.contains(s))
        || SECRET_PREFIXES.iter().any(|p| upper.starts_with(p))
}

fn is_secret_header(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper == "AUTHORIZATION"
        || ["API-KEY", "API_KEY", "TOKEN"]
            .iter()
            .any(|part| upper.contains(part))
}

/// Whether a header or query parameter of this name usually signs a request in.
fn names_a_sign_in(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace(['-', '_', '.'], "");
    [
        "authoriz",
        "apikey",
        "accesskey",
        "secret",
        "password",
        "passwd",
        "cookie",
        "credential",
        "signature",
    ]
    .iter()
    .any(|part| name.contains(part))
        || name.contains("auth") && !name.contains("author")
        // Unlike `max_tokens` or `token_limit`.
        || name.ends_with("token") && !name.starts_with("max") && !name.starts_with("min")
        || ["key", "xkey", "pass", "pwd", "sig"].contains(&name.as_str())
}

/// Whether the address itself contains what signs in.
fn signs_in_by_address(url: &str) -> bool {
    contains_env_placeholder(url)
        || Url::parse(&sanitize_url_for_validation(url)).is_ok_and(|url| {
            !url.username().is_empty()
                || url.password().is_some()
                || url
                    .query_pairs()
                    .any(|(name, value)| !value.is_empty() && names_a_sign_in(&name))
        })
}

/// Whether what signs in to the server is sent to another computer unencrypted.
pub fn sends_sign_in_unencrypted(server: &McpServerConfig) -> bool {
    let McpTransportConfig::Http {
        url,
        headers,
        auth_credential_key,
        ..
    } = &server.transport
    else {
        return false;
    };
    let readable = |url: &str| address::is_readable_on_the_way(&sanitize_url_for_validation(url));
    let secret_header = |(name, value): (&String, &String)| {
        names_a_sign_in(name)
            || looks_like_raw_secret(value.trim())
            || contains_env_placeholder(value)
    };
    let signs_in = auth_credential_key.is_some()
        || server.oauth.is_some()
        || headers.iter().any(secret_header)
        || signs_in_by_address(url);
    signs_in && readable(url)
        || server.oauth.as_ref().is_some_and(|oauth| {
            [&oauth.auth_url, &oauth.token_url]
                .into_iter()
                .flatten()
                .any(|url| readable(url.trim()))
        })
}

/// Fails if a server may never be reached at `url`.
pub fn check_server_address(url: &str) -> Result<(), McpError> {
    address::check(url.trim())
}

fn looks_like_raw_secret(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("sk-")
        || lower.starts_with("ghp_")
        || lower.starts_with("gho_")
        || lower.starts_with("github_pat_")
        || lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
        || lower.starts_with("bearer ")
        || value.starts_with("AIza")
}

fn sanitize_url_for_validation(raw: &str) -> String {
    let expanded = expand_env_vars(raw);
    if expanded.trim().is_empty() && raw.trim().starts_with("${") {
        "https://placeholder.invalid".to_owned()
    } else {
        let mut out = String::with_capacity(expanded.len());
        let mut rest = expanded.as_str();
        while let Some(idx) = rest.find("${") {
            out.push_str(&rest[..idx]);
            let after = &rest[idx + 2..];
            if let Some(close) = after.find('}') {
                if out.is_empty() {
                    out.push_str("https://placeholder.invalid");
                } else {
                    out.push_str("placeholder");
                }
                rest = &after[close + 1..];
            } else {
                out.push_str(&rest[idx..]);
                rest = "";
                break;
            }
        }
        out.push_str(rest);
        out
    }
}

fn read_config_file(path: &Path) -> Result<McpConfigFile, McpError> {
    if !path.exists() {
        return Ok(McpConfigFile::default());
    }
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(McpConfigFile::default());
    }
    Ok(serde_json::from_str(&raw)?)
}

fn write_config_file(path: &Path, file: &McpConfigFile) -> Result<(), McpError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let encoded = serde_json::to_string_pretty(file)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{encoded}\n"))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn validate_server_name(name: &str) -> Result<(), McpError> {
    if name.is_empty() {
        return Err(McpError::InvalidConfig(
            "MCP server name must not be empty".into(),
        ));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(McpError::InvalidConfig(format!(
            "MCP server name `{name}` must only contain ASCII letters, digits, `-`, or `_`"
        )));
    }
    Ok(())
}

/// A name for a credential of `server` that nothing refers to yet.
pub fn new_credential_label(server: &str) -> Result<String, McpError> {
    Ok(format!("mcp.{server}.{}", random_base64url_token(12)?))
}

fn validate_credential_key(key: &str) -> Result<(), McpError> {
    if key.trim().is_empty() {
        return Err(McpError::Credential(
            "credential key must not be empty".into(),
        ));
    }
    let lower = key.to_ascii_lowercase();
    if lower.starts_with("sk-")
        || lower.starts_with("bearer ")
        || key.chars().any(char::is_whitespace)
    {
        return Err(McpError::Credential(
            "auth_credential_key must be a keychain reference name, never a raw secret".into(),
        ));
    }
    Ok(())
}

/// Expands `${VAR}` and `${VAR:-default}` references using the current process environment.
pub fn expand_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("${") {
        out.push_str(&rest[..idx]);
        let after_open = &rest[idx + 2..];
        let Some(close_rel) = after_open.find('}') else {
            out.push_str(&rest[idx..]);
            return out;
        };
        let expr = &after_open[..close_rel];
        let (var_name, default_val) = match expr.split_once(":-") {
            Some((name, def)) => (name.trim(), Some(def)),
            None => (expr.trim(), None),
        };
        if var_name.is_empty()
            || !var_name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            out.push_str(&rest[idx..idx + 2 + close_rel + 1]);
        } else {
            match std::env::var(var_name) {
                Ok(val) if !val.is_empty() || default_val.is_none() => out.push_str(&val),
                _ => {
                    if let Some(def) = default_val {
                        out.push_str(def);
                    }
                }
            }
        }
        rest = &after_open[close_rel + 1..];
    }
    out.push_str(rest);
    out
}

const fn is_false(value: &bool) -> bool {
    !*value
}

const fn default_true() -> bool {
    true
}

const fn default_timeout_ms() -> u64 {
    DEFAULT_MCP_TIMEOUT_MS
}

const fn default_global_scope() -> McpConfigScope {
    McpConfigScope::Global
}

fn base64url_encode_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | (bytes[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = (bytes[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
    } else if rem == 2 {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
    }
    out
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = input.to_vec();
    let bit_len = (input.len() as u64).saturating_mul(8);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_sign_in_that_others_can_read_is_reported() {
        let server = |url: &str| McpServerConfig::http("a", url);
        let with_token = |url: &str| {
            let mut server = server(url);
            if let McpTransportConfig::Http {
                auth_credential_key,
                ..
            } = &mut server.transport
            {
                *auth_credential_key = Some("mcp.a".into());
            }
            server
        };
        let with_header = |name: &str, value: &str| {
            let mut server = server("http://192.168.1.5/mcp");
            if let McpTransportConfig::Http { headers, .. } = &mut server.transport {
                headers.insert(name.into(), value.into());
            }
            server
        };
        assert!(sends_sign_in_unencrypted(&with_token(
            "http://nas.local/mcp"
        )));
        for name in [
            "X-Api-Key",
            "X-Auth",
            "X-Auth-Key",
            "X-Access-Key",
            "Proxy-Authorization",
            "X-Key",
        ] {
            let server = with_header(name, "value");
            assert!(sends_sign_in_unencrypted(&server), "{name}");
        }
        for value in ["${MY_LOGIN}", "id ${keyring:mcp.a}"] {
            let server = with_header("X-Workspace", value);
            assert!(sends_sign_in_unencrypted(&server), "{value}");
        }
        for name in ["X-Workspace", "X-Author"] {
            let server = with_header(name, "value");
            assert!(!sends_sign_in_unencrypted(&server), "{name}");
        }
        for url in [
            "http://me:secret@nas.local/mcp",
            "http://me@nas.local/mcp",
            "http://nas.local/mcp?api_key=1",
            "http://nas.local/mcp?key=1",
            "http://nas.local/mcp?view=a&access_token=1",
            "http://nas.local/${LILIA_TEST_UNSET}/mcp",
        ] {
            assert!(sends_sign_in_unencrypted(&server(url)), "{url}");
            let encrypted = url.replace("http:", "https:");
            assert!(!sends_sign_in_unencrypted(&server(&encrypted)), "{url}");
        }
        for url in [
            "http://nas.local/mcp",
            "http://nas.local/mcp?view=all&keyword=a",
            "http://nas.local/mcp?max_tokens=100&token_limit=5",
        ] {
            assert!(!sends_sign_in_unencrypted(&server(url)), "{url}");
        }
        assert!(!sends_sign_in_unencrypted(&with_token(
            "https://a.test/mcp"
        )));
        for url in [
            "http://127.0.0.1:9000/",
            "http://localhost/",
            "http://localhost.:9000/",
            "http://0.0.0.0:9000/",
            "http://[::]:9000/",
        ] {
            assert!(!sends_sign_in_unencrypted(&with_token(url)), "{url}");
        }

        let mut signs_in_elsewhere = server("https://a.test/mcp");
        signs_in_elsewhere.oauth = Some(McpOAuthConfig {
            token_url: Some("http://login.test/token".into()),
            ..McpOAuthConfig::default()
        });
        assert!(sends_sign_in_unencrypted(&signs_in_elsewhere));
    }

    #[test]
    fn a_redirect_may_only_encrypt_the_same_service() {
        let same = |from: &str, to: &str| {
            same_service(&Url::parse(from).unwrap(), &Url::parse(to).unwrap())
        };
        assert!(same("http://a.test/mcp", "https://a.test/v2"));
        assert!(same("https://a.test:8443/", "https://a.test:8443/v2"));
        for (from, to) in [
            ("https://a.test", "http://a.test"),
            ("http://a.test", "https://b.test"),
            ("http://a.test:8080", "https://a.test"),
            ("http://a.test", "https://a.test:8443"),
        ] {
            assert!(!same(from, to), "{from} {to}");
        }
    }
}
