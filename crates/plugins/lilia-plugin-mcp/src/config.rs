use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lilia_platform::credential::{
    DEFAULT_CREDENTIAL_SERVICE, delete_secret, read_secret, store_secret,
};
use lilia_storage::LiliaDataPaths;
use serde::{Deserialize, Serialize};
use url::Url;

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
}

/// Production credential resolver backed by the OS keyring (`lilia-platform::credential`).
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyringCredentialResolver;

impl McpCredentialResolver for KeyringCredentialResolver {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, McpError> {
        read_server_auth_token(credential_key)
    }
}

/// In-memory credential resolver for tests or explicit host injection.
#[derive(Clone, Debug, Default)]
pub struct InMemoryCredentialResolver {
    secrets: BTreeMap<String, String>,
}

impl InMemoryCredentialResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_secret(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.secrets.insert(key.into(), value.into());
        self
    }
}

impl McpCredentialResolver for InMemoryCredentialResolver {
    fn read_secret(&self, credential_key: &str) -> Result<Option<String>, McpError> {
        Ok(self.secrets.get(credential_key).cloned())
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
}

impl McpServerConfig {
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
                let parsed = Url::parse(url).map_err(|err| {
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
    #[serde(default = "default_true")]
    requires_approval: bool,
}

impl McpServerDiskEntry {
    fn from_config(config: &McpServerConfig) -> Self {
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
                enabled: config.enabled,
                timeout_ms: config.timeout_ms,
                requires_approval: config.requires_approval,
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
                enabled: config.enabled,
                timeout_ms: config.timeout_ms,
                requires_approval: config.requires_approval,
            },
        }
    }

    fn into_config(self, name: String, scope: McpConfigScope) -> Result<McpServerConfig, McpError> {
        let inferred = self
            .transport
            .as_deref()
            .map(|t| t.trim().to_ascii_lowercase());
        let is_legacy_sse = matches!(inferred.as_deref(), Some("sse"));
        let transport = match inferred.as_deref() {
            Some("stdio") | None if self.command.is_some() => McpTransportConfig::Stdio {
                command: expand_env_vars(&self.command.unwrap_or_default()),
                args: self.args.into_iter().map(|a| expand_env_vars(&a)).collect(),
                env: self
                    .env
                    .into_iter()
                    .map(|(k, v)| (k, expand_env_vars(&v)))
                    .collect(),
                cwd: self.cwd,
            },
            Some("http" | "sse" | "streamable_http" | "streamable-http") | None
                if self.url.is_some() =>
            {
                McpTransportConfig::Http {
                    url: expand_env_vars(&self.url.unwrap_or_default()),
                    headers: self
                        .headers
                        .into_iter()
                        .map(|(k, v)| (k, expand_env_vars(&v)))
                        .collect(),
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
        }
        .normalized()
    }
}

/// Manages global (`$LILIA_HOME/config/mcp.json`) and project (`<workspace>/.lilia/mcp.json`) MCP config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpConfigStore {
    lilia_home: PathBuf,
    workspace_root: Option<PathBuf>,
}

impl McpConfigStore {
    pub fn new(lilia_home: impl Into<PathBuf>, workspace_root: Option<PathBuf>) -> Self {
        Self {
            lilia_home: lilia_home.into(),
            workspace_root,
        }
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

    /// Loads global config and overlays `<workspace>/.mcp.json` and `<workspace>/.lilia/mcp.json`
    /// cleanly by server name.
    pub fn load_merged(&self) -> Result<Vec<McpServerConfig>, McpError> {
        let mut merged = BTreeMap::new();
        for server in self.load_scope(McpConfigScope::Global)? {
            merged.insert(server.name.clone(), server);
        }
        if self.project_config_path().is_some() {
            for server in self.load_scope(McpConfigScope::Project)? {
                merged.insert(server.name.clone(), server);
            }
        }
        Ok(merged.into_values().collect())
    }

    /// Loads servers defined strictly in the given scope (for `Project`, merges `<workspace>/.mcp.json`
    /// beneath `<workspace>/.lilia/mcp.json`).
    pub fn load_scope(&self, scope: McpConfigScope) -> Result<Vec<McpServerConfig>, McpError> {
        let mut merged = BTreeMap::new();
        if scope == McpConfigScope::Project
            && let Some(ws_mcp_json) = self.workspace_mcp_json_path()
            && ws_mcp_json.exists()
        {
            let file = read_config_file(&ws_mcp_json)?;
            for (name, entry) in file.mcp_servers {
                let cfg = entry.into_config(name, scope)?;
                merged.insert(cfg.name.clone(), cfg);
            }
        }
        let path = self.path_for_scope(scope)?;
        let file = read_config_file(&path)?;
        for (name, entry) in file.mcp_servers {
            let cfg = entry.into_config(name, scope)?;
            merged.insert(cfg.name.clone(), cfg);
        }
        Ok(merged.into_values().collect())
    }

    /// Adds or updates a server entry in the specified scope and returns the updated merged list.
    pub fn upsert_server(
        &self,
        scope: McpConfigScope,
        mut server: McpServerConfig,
    ) -> Result<Vec<McpServerConfig>, McpError> {
        server.scope = scope;
        let server = server.normalized()?;
        let path = self.path_for_scope(scope)?;
        let mut file = read_config_file(&path)?;
        file.mcp_servers.insert(
            server.name.clone(),
            McpServerDiskEntry::from_config(&server),
        );
        write_config_file(&path, &file)?;
        self.load_merged()
    }

    /// Removes a server entry from the specified scope. Returns `true` if removed.
    pub fn remove_server(&self, scope: McpConfigScope, name: &str) -> Result<bool, McpError> {
        let path = self.path_for_scope(scope)?;
        if !path.exists() {
            return Ok(false);
        }
        let mut file = read_config_file(&path)?;
        let removed = file.mcp_servers.remove(name.trim()).is_some();
        if removed {
            write_config_file(&path, &file)?;
        }
        Ok(removed)
    }

    /// Enables or disables a server in the specified scope.
    pub fn set_server_enabled(
        &self,
        scope: McpConfigScope,
        name: &str,
        enabled: bool,
    ) -> Result<McpServerConfig, McpError> {
        let path = self.path_for_scope(scope)?;
        let mut file = read_config_file(&path)?;
        let key = name.trim();
        let entry = file
            .mcp_servers
            .get_mut(key)
            .ok_or_else(|| McpError::ServerNotFound(key.to_owned()))?;
        entry.enabled = enabled;
        let updated = entry.clone().into_config(key.to_owned(), scope)?;
        write_config_file(&path, &file)?;
        Ok(updated)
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
