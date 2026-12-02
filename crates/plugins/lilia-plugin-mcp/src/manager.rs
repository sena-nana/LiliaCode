use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mutsuki_agent_contracts::AgentToolDescriptor;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::McpClient;
use crate::config::{
    KeyringCredentialResolver, McpConfigScope, McpConfigStore, McpCredentialResolver,
    McpServerConfig,
};
use crate::error::McpError;
use crate::protocol::{
    McpImplementation, McpInitializeResult, McpPromptDefinition, McpResourceDefinition,
    McpToolCallResult, McpToolDefinition,
};
use crate::tools::{descriptor_for_mcp_tool, parse_mcp_tool_name};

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
    pub last_error: Option<String>,
}

/// Manages configured MCP servers, active client connections, and tool dispatch.
pub struct McpManager {
    store: Mutex<McpConfigStore>,
    credentials: Arc<dyn McpCredentialResolver>,
    connections: Mutex<BTreeMap<String, ConnectedMcpServer>>,
    last_errors: Mutex<BTreeMap<String, String>>,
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
            connections: Mutex::new(BTreeMap::new()),
            last_errors: Mutex::new(BTreeMap::new()),
        }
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
        let client = match McpClient::connect(&config, Arc::clone(&self.credentials)) {
            Ok(client) => Arc::new(client),
            Err(err) => {
                self.record_error(name, err.to_string());
                return Err(err);
            }
        };

        let tools = match client.list_tools() {
            Ok(tools) => tools,
            Err(err) => {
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
        let status = status_from_parts(&config, Some(&connected), None);
        if let Ok(mut guard) = self.connections.lock() {
            guard.insert(config.name.clone(), connected);
        }
        self.clear_error(&config.name);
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
                statuses.push(status_from_parts(&server, None, None));
                continue;
            }
            match self.connect_server(&server.name) {
                Ok(status) => statuses.push(status),
                Err(err) => {
                    statuses.push(status_from_parts(&server, None, Some(err.to_string())));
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
        Ok(configs
            .iter()
            .map(|cfg| status_from_parts(cfg, conns.get(&cfg.name), errs.get(&cfg.name).cloned()))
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
                statuses.push(status_from_parts(&server, None, None));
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
                    statuses.push(status_from_parts(&server, Some(entry), None));
                }
                continue;
            }
            match self.connect_server(&server.name) {
                Ok(status) => statuses.push(status),
                Err(err) => statuses.push(status_from_parts(&server, None, Some(err.to_string()))),
            }
        }
        statuses
    }

    /// Returns Mutsuki [`AgentToolDescriptor`] entries for every tool on every connected MCP server,
    /// namespaced as `mcp.<server>.<tool>` in deterministic sorted order.
    pub fn tool_descriptors(&self) -> Vec<AgentToolDescriptor> {
        let Ok(conns) = self.connections.lock() else {
            return Vec::new();
        };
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
        descriptors
    }

    /// Returns whether the server hosting `namespaced_name` requires explicit user approval.
    pub fn tool_requires_approval(&self, namespaced_name: &str) -> Result<bool, McpError> {
        let (server_name, _) = parse_mcp_tool_name(namespaced_name).ok_or_else(|| {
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
        Ok(entry.config.requires_approval)
    }

    /// Executes an MCP tool identified by `mcp.<server>.<tool>`.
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
        let client = self.connected_client(server_name)?;
        client.call_tool(tool_name, arguments)
    }

    /// Lists live resources from a connected MCP server.
    pub fn list_resources(
        &self,
        server_name: &str,
    ) -> Result<Vec<McpResourceDefinition>, McpError> {
        let client = self.connected_client(server_name)?;
        client.list_resources()
    }

    /// Lists live prompts from a connected MCP server.
    pub fn list_prompts(&self, server_name: &str) -> Result<Vec<McpPromptDefinition>, McpError> {
        let client = self.connected_client(server_name)?;
        client.list_prompts()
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
        crate::config::McpTransportConfig::Http { url, .. } => ("http".to_owned(), url.clone()),
    };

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
        last_error,
    }
}
