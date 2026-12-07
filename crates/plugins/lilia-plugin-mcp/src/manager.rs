use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mutsuki_agent_contracts::{AgentToolDescriptor, ToolSideEffect};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::McpClient;
use crate::config::{
    KeyringCredentialResolver, McpConfigScope, McpConfigStore, McpCredentialResolver,
    McpServerConfig,
};
use crate::error::McpError;
use crate::protocol::{
    McpElicitationRequest, McpImplementation, McpInitializeResult, McpPromptDefinition,
    McpResourceDefinition, McpToolCallResult, McpToolDefinition,
};
use crate::tools::{
    TOOL_GET_PROMPT, TOOL_LIST_PROMPTS, TOOL_LIST_RESOURCES, TOOL_READ_RESOURCE,
    builtin_tool_descriptors, descriptor_for_mcp_tool, parse_mcp_tool_name, tool_side_effect,
};
use crate::transport::{ElicitationCallback, ToolsChangedCallback};

const DEFAULT_STDERR_TAIL_LINES: usize = 50;
const MAX_MANAGER_ELICITATIONS: usize = 256;

struct ConnectedMcpServer {
    config: McpServerConfig,
    client: Arc<McpClient>,
    initialize: Option<McpInitializeResult>,
    tools: Vec<McpToolDefinition>,
    resources: Vec<McpResourceDefinition>,
    prompts: Vec<McpPromptDefinition>,
}

/// Read-only status snapshot of a configured MCP server for UI and diagnostics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub scope: McpConfigScope,
    pub enabled: bool,
    pub connected: bool,
    pub requires_approval: bool,
    pub timeout_ms: u64,
    pub transport_kind: String,
    pub endpoint_summary: String,
    pub server_info: Option<McpImplementation>,
    pub tool_names: Vec<String>,
    pub resource_count: usize,
    pub prompt_count: usize,
    #[serde(default)]
    pub resources: Vec<McpResourceDefinition>,
    #[serde(default)]
    pub prompts: Vec<McpPromptDefinition>,
    #[serde(default)]
    pub stderr_tail: Vec<String>,
    pub last_error: Option<String>,
}

/// Manages configured MCP servers, active client connections, and tool dispatch.
pub struct McpManager {
    store: Mutex<McpConfigStore>,
    credentials: Arc<dyn McpCredentialResolver>,
    connections: Arc<Mutex<BTreeMap<String, ConnectedMcpServer>>>,
    last_errors: Mutex<BTreeMap<String, String>>,
    last_stderr_tails: Mutex<BTreeMap<String, Vec<String>>>,
    elicitations: Arc<Mutex<VecDeque<McpElicitationRequest>>>,
    elicitation_callback: Arc<Mutex<Option<ElicitationCallback>>>,
    tools_changed_callback: Arc<Mutex<Option<ToolsChangedCallback>>>,
}

impl McpManager {
    pub fn new(store: McpConfigStore) -> Self {
        Self::with_credentials(store, Arc::new(KeyringCredentialResolver))
    }

    pub fn with_credentials(
        store: McpConfigStore,
        credentials: Arc<dyn McpCredentialResolver>,
    ) -> Self {
        Self {
            store: Mutex::new(store),
            credentials,
            connections: Arc::new(Mutex::new(BTreeMap::new())),
            last_errors: Mutex::new(BTreeMap::new()),
            last_stderr_tails: Mutex::new(BTreeMap::new()),
            elicitations: Arc::new(Mutex::new(VecDeque::new())),
            elicitation_callback: Arc::new(Mutex::new(None)),
            tools_changed_callback: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_tools_changed_callback(&self, cb: ToolsChangedCallback) {
        if let Ok(mut guard) = self.tools_changed_callback.lock() {
            *guard = Some(cb);
        }
    }

    pub fn set_elicitation_callback(&self, cb: ElicitationCallback) {
        if let Ok(mut guard) = self.elicitation_callback.lock() {
            *guard = Some(cb);
        }
    }

    pub fn pending_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.elicitations
            .lock()
            .ok()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn take_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.elicitations
            .lock()
            .ok()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn respond_elicitation(
        &self,
        server_name: &str,
        request_id: Value,
        action: &str,
        content: Option<Value>,
    ) -> Result<(), McpError> {
        let client = self.connected_client(server_name)?;
        client.respond_elicitation(request_id.clone(), action, content)?;
        if let Ok(mut queue) = self.elicitations.lock() {
            queue.retain(|req| {
                !(req.server_name.as_deref() == Some(server_name) && req.id == request_id)
            });
        }
        Ok(())
    }

    pub fn refresh_server_tools(&self, name: &str) -> Result<Vec<McpToolDefinition>, McpError> {
        let client = self.connected_client(name)?;
        let tools = client.list_tools()?;
        if let Ok(mut guard) = self.connections.lock()
            && let Some(entry) = guard.get_mut(name)
            && Arc::ptr_eq(&entry.client, &client)
        {
            entry.tools = tools.clone();
        }
        Ok(tools)
    }

    pub fn set_workspace_root(&self, workspace_root: Option<PathBuf>) {
        if let Ok(mut guard) = self.store.lock() {
            *guard = guard.with_workspace_root(workspace_root);
        }
    }

    pub fn config_store(&self) -> McpConfigStore {
        self.store.lock().expect("mcp store mutex poisoned").clone()
    }

    pub fn load_configured_servers(&self) -> Result<Vec<McpServerConfig>, McpError> {
        self.config_store().load_merged()
    }

    pub fn upsert_server(
        &self,
        scope: McpConfigScope,
        server: McpServerConfig,
    ) -> Result<Vec<McpServerConfig>, McpError> {
        let name = server.name.trim().to_owned();
        let merged = self.config_store().upsert_server(scope, server)?;
        let _ = self.disconnect_server(&name);
        Ok(merged)
    }

    pub fn remove_server(&self, scope: McpConfigScope, name: &str) -> Result<bool, McpError> {
        let trimmed = name.trim();
        if let Ok(list) = self.config_store().load_scope(scope)
            && let Some(existing) = list.into_iter().find(|s| s.name == trimmed)
        {
            if let crate::config::McpTransportConfig::Http {
                auth_credential_key: Some(key),
                ..
            } = existing.transport
            {
                let _ = crate::config::delete_server_auth_token(&key);
            }
            if let Some(oauth) = existing.oauth {
                if let Some(key) = oauth
                    .token_credential_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = crate::config::delete_oauth_tokens(key);
                }
                if let Some(key) = oauth
                    .refresh_credential_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = crate::config::delete_server_auth_token(key);
                }
            }
        }
        let removed = self.config_store().remove_server(scope, name)?;
        if removed {
            let _ = self.disconnect_server(name);
        }
        Ok(removed)
    }

    pub fn set_server_enabled(
        &self,
        scope: McpConfigScope,
        name: &str,
        enabled: bool,
    ) -> Result<McpServerConfig, McpError> {
        let updated = self
            .config_store()
            .set_server_enabled(scope, name, enabled)?;
        if !enabled {
            let _ = self.disconnect_server(name);
        }
        Ok(updated)
    }

    /// Connects (or reconnects) a single named MCP server and discovers its tools, resources, and prompts.
    pub fn connect_server(&self, name: &str) -> Result<McpServerStatus, McpError> {
        let servers = self.load_configured_servers()?;
        let config = servers
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| McpError::ServerNotFound(name.to_owned()))?;
        if !config.enabled {
            return Err(McpError::ServerDisabled(config.name));
        }

        let _ = self.disconnect_server(name);
        let client = match McpClient::create_uninitialized(&config, Arc::clone(&self.credentials)) {
            Ok(client) => Arc::new(client),
            Err(err) => {
                self.record_error(name, err.to_string());
                return Err(err);
            }
        };

        // Wire elicitation & tools/list_changed notifications BEFORE initialize() so events
        // emitted during handshake are captured immediately.
        {
            let server_name_elicit = config.name.clone();
            let elicit_queue = Arc::clone(&self.elicitations);
            let elicit_cb_slot = Arc::clone(&self.elicitation_callback);
            client.set_elicitation_callback(Arc::new(move |mut req| {
                if req.server_name.is_none() {
                    req.server_name = Some(server_name_elicit.clone());
                }
                if let Ok(mut queue) = elicit_queue.lock() {
                    if queue.len() >= MAX_MANAGER_ELICITATIONS {
                        queue.pop_front();
                    }
                    queue.push_back(req.clone());
                }
                let cb = elicit_cb_slot.lock().ok().and_then(|g| g.clone());
                if let Some(callback) = cb {
                    callback(req);
                }
            }));

            let server_name_tools = config.name.clone();
            let client_weak = Arc::downgrade(&client);
            let conns_ref = Arc::clone(&self.connections);
            let tools_cb_slot = Arc::clone(&self.tools_changed_callback);
            client.set_tools_changed_callback(Arc::new(move || {
                let Some(client_arc) = client_weak.upgrade() else {
                    return;
                };
                if client_arc.initialize_info().is_none() {
                    return;
                }
                let server = server_name_tools.clone();
                let conns = Arc::clone(&conns_ref);
                let cb_slot = Arc::clone(&tools_cb_slot);
                let _ = std::thread::Builder::new()
                    .name(format!("mcp-tools-refresh-{server}"))
                    .spawn(move || {
                        let _ = client_arc.take_tools_list_changed();
                        let updated = if let Ok(tools) = client_arc.list_tools() {
                            let resources = client_arc.list_resources().ok();
                            let prompts = client_arc.list_prompts().ok();
                            let mut changed = false;
                            if let Ok(mut guard) = conns.lock()
                                && let Some(entry) = guard.get_mut(&server)
                                && Arc::ptr_eq(&entry.client, &client_arc)
                            {
                                entry.tools = tools;
                                if let Some(res) = resources {
                                    entry.resources = res;
                                }
                                if let Some(prm) = prompts {
                                    entry.prompts = prm;
                                }
                                changed = true;
                            }
                            changed
                        } else {
                            false
                        };
                        if updated
                            && let Some(cb) = cb_slot.lock().ok().and_then(|g| g.clone())
                        {
                            cb();
                        }
                    });
            }));
        }

        if let Err(err) = client.initialize() {
            self.record_stderr_tail(name, client.stderr_tail(DEFAULT_STDERR_TAIL_LINES));
            let _ = client.shutdown();
            self.record_error(name, err.to_string());
            return Err(err);
        }

        let _ = client.take_tools_list_changed();
        let tools = match client.list_tools() {
            Ok(tools) => tools,
            Err(err) => {
                self.record_stderr_tail(name, client.stderr_tail(DEFAULT_STDERR_TAIL_LINES));
                let _ = client.shutdown();
                self.record_error(name, err.to_string());
                return Err(err);
            }
        };
        let resources = match client.list_resources() {
            Ok(resources) => resources,
            Err(McpError::JsonRpc { code: -32601, .. }) => Vec::new(),
            Err(_) => Vec::new(),
        };
        let prompts = match client.list_prompts() {
            Ok(prompts) => prompts,
            Err(McpError::JsonRpc { code: -32601, .. }) => Vec::new(),
            Err(_) => Vec::new(),
        };

        let initialize = client.initialize_info();
        let connected = ConnectedMcpServer {
            config: config.clone(),
            client,
            initialize,
            tools,
            resources,
            prompts,
        };
        let status = status_from_parts(&config, Some(&connected), None, None);
        if let Ok(mut guard) = self.connections.lock() {
            guard.insert(config.name.clone(), connected);
        }
        self.clear_error(&config.name);
        self.clear_stderr_tail(&config.name);
        Ok(status)
    }

    /// Connects all enabled configured servers, recording per-server errors without aborting others.
    pub fn connect_all_enabled(&self) -> Vec<McpServerStatus> {
        let Ok(servers) = self.load_configured_servers() else {
            return Vec::new();
        };
        let mut statuses = Vec::with_capacity(servers.len());
        for server in servers {
            if !server.enabled {
                statuses.push(status_from_parts(&server, None, None, None));
                continue;
            }
            match self.connect_server(&server.name) {
                Ok(status) => statuses.push(status),
                Err(err) => {
                    let tail = self.last_stderr_tail(&server.name);
                    statuses.push(status_from_parts(
                        &server,
                        None,
                        Some(err.to_string()),
                        tail,
                    ));
                }
            }
        }
        statuses
    }

    pub fn disconnect_server(&self, name: &str) -> Result<(), McpError> {
        let removed = self
            .connections
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(name));
        if let Some(entry) = removed {
            entry.client.shutdown()?;
        }
        Ok(())
    }

    pub fn shutdown_all(&self) {
        if let Ok(mut guard) = self.connections.lock() {
            for (_, entry) in std::mem::take(&mut *guard) {
                let _ = entry.client.shutdown();
            }
        }
    }

    /// Lists all configured servers along with live connection status, discovered tools, and errors.
    pub fn list_servers(&self) -> Result<Vec<McpServerStatus>, McpError> {
        let configs = self.load_configured_servers()?;
        let conns = self
            .connections
            .lock()
            .map_err(|_| McpError::Transport("MCP connections mutex poisoned".into()))?;
        let errs = self
            .last_errors
            .lock()
            .map_err(|_| McpError::Transport("MCP errors mutex poisoned".into()))?;
        let tails = self
            .last_stderr_tails
            .lock()
            .map_err(|_| McpError::Transport("MCP stderr tails mutex poisoned".into()))?;
        Ok(configs
            .iter()
            .map(|cfg| {
                status_from_parts(
                    cfg,
                    conns.get(&cfg.name),
                    errs.get(&cfg.name).cloned(),
                    tails.get(&cfg.name).cloned(),
                )
            })
            .collect())
    }

    /// Updates the workspace root and reconciles active MCP connections with the newly merged
    /// global + project configuration (disconnecting stale/disabled/project-changed servers and
    /// best-effort connecting enabled servers).
    pub fn sync_workspace_servers(&self, workspace_root: Option<PathBuf>) -> Vec<McpServerStatus> {
        self.set_workspace_root(workspace_root);
        let Ok(configured) = self.load_configured_servers() else {
            return Vec::new();
        };
        let configured_map: BTreeMap<String, McpServerConfig> = configured
            .iter()
            .map(|cfg| (cfg.name.clone(), cfg.clone()))
            .collect();

        let to_disconnect: Vec<String> = self
            .connections
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|(name, entry)| match configured_map.get(*name) {
                        None => true,
                        Some(new_cfg) => !new_cfg.enabled || new_cfg != &entry.config,
                    })
                    .map(|(name, _)| name.clone())
                    .collect()
            })
            .unwrap_or_default();
        for name in to_disconnect {
            let _ = self.disconnect_server(&name);
        }

        let mut statuses = Vec::with_capacity(configured.len());
        for server in configured {
            if !server.enabled {
                statuses.push(status_from_parts(&server, None, None, None));
                continue;
            }
            let already_connected = self
                .connections
                .lock()
                .ok()
                .is_some_and(|guard| guard.contains_key(&server.name));
            if already_connected {
                if let Ok(guard) = self.connections.lock()
                    && let Some(entry) = guard.get(&server.name)
                {
                    statuses.push(status_from_parts(&server, Some(entry), None, None));
                }
                continue;
            }
            match self.connect_server(&server.name) {
                Ok(status) => statuses.push(status),
                Err(err) => {
                    let tail = self.last_stderr_tail(&server.name);
                    statuses.push(status_from_parts(&server, None, Some(err.to_string()), tail));
                }
            }
        }
        statuses
    }

    /// Returns Mutsuki [`AgentToolDescriptor`] entries for every tool on every connected MCP server,
    /// namespaced as `mcp.<server>.<tool>` in deterministic sorted order, plus the built-in
    /// read-only `mcp.read_resource` and `mcp.get_prompt` meta-tools when at least one server is
    /// connected.
    pub fn tool_descriptors(&self) -> Vec<AgentToolDescriptor> {
        let Ok(conns) = self.connections.lock() else {
            return Vec::new();
        };
        if conns.is_empty() {
            return Vec::new();
        }
        let mut descriptors = Vec::new();
        for (server_name, entry) in conns.iter() {
            let mut tools = entry.tools.clone();
            tools.sort_by(|a, b| a.name.cmp(&b.name));
            for tool in &tools {
                descriptors.push(descriptor_for_mcp_tool(
                    server_name,
                    tool,
                    entry.config.requires_approval,
                ));
            }
        }
        descriptors.extend(builtin_tool_descriptors());
        descriptors
    }

    /// Returns whether the server hosting `namespaced_name` requires explicit user approval.
    pub fn tool_requires_approval(&self, namespaced_name: &str) -> Result<bool, McpError> {
        if matches!(
            namespaced_name,
            TOOL_READ_RESOURCE | TOOL_GET_PROMPT | TOOL_LIST_RESOURCES | TOOL_LIST_PROMPTS
        ) {
            return Ok(false);
        }
        let (server_name, tool_name) = parse_mcp_tool_name(namespaced_name).ok_or_else(|| {
            McpError::Protocol(format!(
                "invalid MCP tool name `{namespaced_name}`, expected `mcp.<server>.<tool>`"
            ))
        })?;
        let conns = self
            .connections
            .lock()
            .map_err(|_| McpError::Transport("MCP connections mutex poisoned".into()))?;
        let entry = conns
            .get(server_name)
            .ok_or_else(|| McpError::ServerNotConnected(server_name.to_owned()))?;
        let is_read_only = entry
            .tools
            .iter()
            .find(|t| t.name == tool_name)
            .is_some_and(|t| tool_side_effect(t) == ToolSideEffect::ExternalRead);
        Ok(entry.config.requires_approval && !is_read_only)
    }

    /// Returns the classified [`ToolSideEffect`] for `namespaced_name` (respecting MCP
    /// `annotations.readOnlyHint == true` as [`ToolSideEffect::ExternalRead`]).
    pub fn tool_side_effect(&self, namespaced_name: &str) -> Result<ToolSideEffect, McpError> {
        if matches!(
            namespaced_name,
            TOOL_READ_RESOURCE | TOOL_GET_PROMPT | TOOL_LIST_RESOURCES | TOOL_LIST_PROMPTS
        ) {
            return Ok(ToolSideEffect::ExternalRead);
        }
        let (server_name, tool_name) = parse_mcp_tool_name(namespaced_name).ok_or_else(|| {
            McpError::Protocol(format!(
                "invalid MCP tool name `{namespaced_name}`, expected `mcp.<server>.<tool>`"
            ))
        })?;
        let conns = self
            .connections
            .lock()
            .map_err(|_| McpError::Transport("MCP connections mutex poisoned".into()))?;
        let entry = conns
            .get(server_name)
            .ok_or_else(|| McpError::ServerNotConnected(server_name.to_owned()))?;
        Ok(entry
            .tools
            .iter()
            .find(|t| t.name == tool_name)
            .map(tool_side_effect)
            .unwrap_or(ToolSideEffect::ExternalWrite))
    }

    /// Executes an MCP tool identified by `mcp.<server>.<tool>`, automatically reconnecting once
    /// if a stdio server process exited or closed before/during the call.
    pub fn call_namespaced_tool(
        &self,
        namespaced_name: &str,
        arguments: Value,
    ) -> Result<McpToolCallResult, McpError> {
        let (server_name, tool_name) = parse_mcp_tool_name(namespaced_name).ok_or_else(|| {
            McpError::Protocol(format!(
                "invalid MCP tool name `{namespaced_name}`, expected `mcp.<server>.<tool>`"
            ))
        })?;
        self.call_with_reconnect(server_name, |client| {
            client.call_tool(tool_name, arguments.clone())
        })
    }

    /// Lists live resources from a connected MCP server.
    pub fn list_resources(
        &self,
        server_name: &str,
    ) -> Result<Vec<McpResourceDefinition>, McpError> {
        self.call_with_reconnect(server_name, |client| client.list_resources())
    }

    /// Lists live prompts from a connected MCP server.
    pub fn list_prompts(&self, server_name: &str) -> Result<Vec<McpPromptDefinition>, McpError> {
        self.call_with_reconnect(server_name, |client| client.list_prompts())
    }

    /// Reads an MCP resource (`resources/read`) from a connected server.
    pub fn read_resource(&self, server_name: &str, uri: &str) -> Result<Value, McpError> {
        self.call_with_reconnect(server_name, |client| client.read_resource(uri))
    }

    /// Fetches a rendered MCP prompt (`prompts/get`) from a connected server.
    pub fn get_prompt(
        &self,
        server_name: &str,
        name: &str,
        arguments: Option<Value>,
    ) -> Result<Value, McpError> {
        self.call_with_reconnect(server_name, |client| {
            client.get_prompt(name, arguments.clone())
        })
    }

    fn call_with_reconnect<T, F>(&self, server_name: &str, mut op: F) -> Result<T, McpError>
    where
        F: FnMut(&McpClient) -> Result<T, McpError>,
    {
        let is_stdio = self
            .connections
            .lock()
            .ok()
            .and_then(|guard| {
                guard.get(server_name).map(|entry| {
                    matches!(
                        entry.config.transport,
                        crate::config::McpTransportConfig::Stdio { .. }
                    )
                })
            })
            .unwrap_or(false);
        let client = match self.connected_client(server_name) {
            Ok(client) if !client.is_closed() => client,
            Ok(_) => {
                self.connect_server(server_name)?;
                self.connected_client(server_name)?
            }
            Err(err) => return Err(err),
        };
        match op(&client) {
            Ok(res) => Ok(res),
            Err(McpError::ProcessExited { .. }) | Err(McpError::SessionExpired { .. }) => {
                self.connect_server(server_name)?;
                let fresh = self.connected_client(server_name)?;
                op(&fresh)
            }
            Err(McpError::Transport(_)) if is_stdio || client.is_closed() => {
                self.connect_server(server_name)?;
                let fresh = self.connected_client(server_name)?;
                op(&fresh)
            }
            Err(err) => Err(err),
        }
    }

    fn connected_client(&self, server_name: &str) -> Result<Arc<McpClient>, McpError> {
        let conns = self
            .connections
            .lock()
            .map_err(|_| McpError::Transport("MCP connections mutex poisoned".into()))?;
        conns
            .get(server_name)
            .map(|entry| Arc::clone(&entry.client))
            .ok_or_else(|| McpError::ServerNotConnected(server_name.to_owned()))
    }

    fn record_error(&self, server_name: &str, error: String) {
        if let Ok(mut guard) = self.last_errors.lock() {
            guard.insert(server_name.to_owned(), error);
        }
    }

    fn clear_error(&self, server_name: &str) {
        if let Ok(mut guard) = self.last_errors.lock() {
            guard.remove(server_name);
        }
    }

    fn record_stderr_tail(&self, server_name: &str, tail: Vec<String>) {
        if !tail.is_empty()
            && let Ok(mut guard) = self.last_stderr_tails.lock()
        {
            guard.insert(server_name.to_owned(), tail);
        }
    }

    fn clear_stderr_tail(&self, server_name: &str) {
        if let Ok(mut guard) = self.last_stderr_tails.lock() {
            guard.remove(server_name);
        }
    }

    fn last_stderr_tail(&self, server_name: &str) -> Option<Vec<String>> {
        self.last_stderr_tails
            .lock()
            .ok()
            .and_then(|guard| guard.get(server_name).cloned())
    }
}

impl Drop for McpManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

fn status_from_parts(
    config: &McpServerConfig,
    connected: Option<&ConnectedMcpServer>,
    last_error: Option<String>,
    last_stderr_tail: Option<Vec<String>>,
) -> McpServerStatus {
    let (transport_kind, endpoint_summary) = match &config.transport {
        crate::config::McpTransportConfig::Stdio { command, args, .. } => {
            let summary = if args.is_empty() {
                command.clone()
            } else {
                format!("{command} {}", args.join(" "))
            };
            ("stdio".to_owned(), summary)
        }
        crate::config::McpTransportConfig::Http { url, .. } => {
            let kind = if config.legacy_sse { "sse" } else { "http" };
            (kind.to_owned(), url.clone())
        }
    };

    let stderr_tail = connected
        .map(|c| c.client.stderr_tail(DEFAULT_STDERR_TAIL_LINES))
        .filter(|tail| !tail.is_empty())
        .or(last_stderr_tail)
        .unwrap_or_default();

    McpServerStatus {
        name: config.name.clone(),
        scope: config.scope,
        enabled: config.enabled,
        connected: connected.is_some(),
        requires_approval: config.requires_approval,
        timeout_ms: config.timeout_ms,
        transport_kind,
        endpoint_summary,
        server_info: connected.and_then(|c| c.initialize.as_ref()?.server_info.clone()),
        tool_names: connected
            .map(|c| {
                c.tools
                    .iter()
                    .map(|t| crate::tools::format_mcp_tool_name(&config.name, &t.name))
                    .collect()
            })
            .unwrap_or_default(),
        resource_count: connected.map(|c| c.resources.len()).unwrap_or(0),
        prompt_count: connected.map(|c| c.prompts.len()).unwrap_or(0),
        resources: connected.map(|c| c.resources.clone()).unwrap_or_default(),
        prompts: connected.map(|c| c.prompts.clone()).unwrap_or_default(),
        stderr_tail,
        last_error,
    }
}
