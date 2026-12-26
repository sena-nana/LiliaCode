use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lilia_storage::{ProjectCommand, ProjectConsent};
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
    consent: Option<ProjectConsent>,
    /// Runs the global servers for all directories.
    shared: Option<Arc<McpManager>>,
    /// The names of servers that do not come from `shared`, as last read.
    own: Mutex<BTreeSet<String>>,
    starts: Mutex<Starts>,
    starts_changed: Condvar,
    history: Arc<McpStartHistory>,
    /// Managers of the same directory that still end their servers.
    predecessors: Mutex<Vec<Arc<McpManager>>>,
    stopping: Mutex<()>,
    reconnecting: Mutex<()>,
    elicitations: Arc<Mutex<VecDeque<McpElicitationRequest>>>,
    elicitation_callback: Arc<Mutex<Option<ElicitationCallback>>>,
    tools_changed_callback: Arc<Mutex<Option<ToolsChangedCallback>>>,
}

/// Servers on their way up.
#[derive(Default)]
struct Starts {
    stopped: bool,
    last_id: u64,
    /// Attempts whose process may exist without being known yet.
    spawning: usize,
    running: BTreeMap<String, Start>,
}

struct Start {
    id: u64,
    config: McpServerConfig,
    client: Option<Arc<McpClient>>,
}

/// Ends the attempt however its thread leaves it.
struct StartAttempt<'a> {
    manager: &'a McpManager,
    config: McpServerConfig,
    id: u64,
}

impl Drop for StartAttempt<'_> {
    fn drop(&mut self) {
        self.manager.take_start(&self.config.name, Some(self.id));
    }
}

/// What became of earlier starts. Outlives the manager, so that a run does not wait for the same
/// failure again.
#[derive(Default)]
pub struct McpStartHistory(Mutex<BTreeMap<String, (McpServerConfig, StartOutcome)>>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartOutcome {
    Failed,
    Disconnected,
    /// Took longer than a run waits.
    Slow,
}

impl McpStartHistory {
    fn of(&self, config: &McpServerConfig) -> Option<StartOutcome> {
        lock(&self.0)
            .get(&config.name)
            .filter(|(known, _)| known == config)
            .map(|(_, outcome)| *outcome)
    }

    fn record(&self, config: &McpServerConfig, outcome: StartOutcome) {
        lock(&self.0).insert(config.name.clone(), (config.clone(), outcome));
    }

    fn forget(&self, name: &str) {
        lock(&self.0).remove(name);
    }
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
            consent: None,
            shared: None,
            own: Mutex::default(),
            starts: Mutex::default(),
            starts_changed: Condvar::new(),
            history: Arc::default(),
            predecessors: Mutex::default(),
            stopping: Mutex::default(),
            reconnecting: Mutex::default(),
            elicitations: Arc::new(Mutex::new(VecDeque::new())),
            elicitation_callback: Arc::new(Mutex::new(None)),
            tools_changed_callback: Arc::new(Mutex::new(None)),
        }
    }

    /// Lets the project servers that `consent` allows start. Without it none does.
    pub fn with_consent(mut self, consent: ProjectConsent) -> Self {
        self.consent = Some(consent);
        self
    }

    /// Leaves the global servers to `shared`, except those whose directory depends on this one.
    pub fn with_shared(mut self, shared: Arc<McpManager>) -> Self {
        self.shared = Some(shared);
        self
    }

    pub fn with_history(mut self, history: Arc<McpStartHistory>) -> Self {
        self.history = history;
        self
    }

    /// Starts nothing before `predecessors` have ended their servers, which may hold a port.
    pub fn after(self, predecessors: Vec<Arc<McpManager>>) -> Self {
        *lock(&self.predecessors) = predecessors;
        self
    }

    fn is_shared(&self, config: &McpServerConfig) -> bool {
        self.shared.is_some()
            && config.scope == McpConfigScope::Global
            && (!config.runs_in_workspace() || self.config_store().workspace_root().is_none())
    }

    /// The manager that runs `name` for this directory.
    fn owner(&self, name: &str) -> &McpManager {
        match &self.shared {
            Some(shared) if !lock(&self.own).contains(name) => shared,
            _ => self,
        }
    }

    /// Lets the project server `name` run, provided it is still the one the user has `seen`.
    pub fn accept_server(
        &self,
        scope: McpConfigScope,
        name: &str,
        seen: Option<&ProjectCommand>,
    ) -> Result<(), McpError> {
        let command = self
            .config_store()
            .load_scope(scope)?
            .iter()
            .find(|server| server.name == name.trim())
            .ok_or_else(|| McpError::ServerNotFound(name.to_owned()))?
            .project_command();
        if command.as_ref() != seen {
            return Err(McpError::ServerChanged(name.trim().to_owned()));
        }
        self.accept(command.as_ref())
    }

    /// Lets the server run that the user just set up.
    pub fn accept_saved(&self, server: &McpServerConfig) -> Result<(), McpError> {
        self.accept(server.project_command().as_ref())
    }

    fn accept(&self, command: Option<&ProjectCommand>) -> Result<(), McpError> {
        match (&self.consent, command) {
            (Some(consent), Some(command)) => Ok(consent.record([command], true)?),
            _ => Ok(()),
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
        lock(&self.owner(server_name).elicitations).retain(|req| {
            !(req.server_name.as_deref() == Some(server_name) && req.id == request_id)
        });
        Ok(())
    }

    pub fn refresh_server_tools(&self, name: &str) -> Result<Vec<McpToolDefinition>, McpError> {
        let client = self.connected_client(name)?;
        let tools = client.list_tools()?;
        if let Some(entry) = lock(&self.owner(name).connections).get_mut(name)
            && Arc::ptr_eq(&entry.client, &client)
        {
            entry.tools = tools.clone();
        }
        Ok(tools)
    }

    pub fn config_store(&self) -> McpConfigStore {
        self.store.lock().expect("mcp store mutex poisoned").clone()
    }

    /// The servers that count in this directory. One of the project that the user has not allowed
    /// does not take the place of a global one.
    pub fn load_configured_servers(&self) -> Result<Vec<McpServerConfig>, McpError> {
        let configured = self
            .config_store()
            .load_merged_where(|server| self.allows(server))?;
        *lock(&self.own) = configured
            .iter()
            .filter(|config| !self.is_shared(config))
            .map(|config| config.name.clone())
            .collect();
        Ok(configured)
    }

    /// Also the servers of the project that do not count because of a global one.
    pub fn load_shown_servers(&self) -> Result<Vec<McpServerConfig>, McpError> {
        let mut servers = self.load_configured_servers()?;
        let store = self.config_store();
        if store.workspace_root().is_some() {
            for server in store.load_scope(McpConfigScope::Project)? {
                if !servers.contains(&server) {
                    servers.push(server);
                }
            }
        }
        Ok(servers)
    }

    fn allows(&self, server: &McpServerConfig) -> bool {
        server.project_command().is_none_or(|command| {
            self.consent
                .as_ref()
                .is_some_and(|consent| consent.allows(&command))
        })
    }

    pub fn upsert_server(
        &self,
        scope: McpConfigScope,
        server: McpServerConfig,
    ) -> Result<Vec<McpServerConfig>, McpError> {
        let name = server.name.trim().to_owned();
        let merged = self.config_store().upsert_server(scope, server)?;
        self.end_changed(scope, &name);
        Ok(merged)
    }

    pub fn remove_server(&self, scope: McpConfigScope, name: &str) -> Result<bool, McpError> {
        let trimmed = name.trim();
        let existing = self
            .config_store()
            .load_scope(scope)
            .ok()
            .and_then(|list| list.into_iter().find(|server| server.name == trimmed));
        let removed = self.config_store().remove_server(scope, name)?;
        if removed {
            self.end_changed(scope, trimmed);
            if let Some(existing) = existing {
                self.delete_unused_credentials(&existing);
            }
        }
        Ok(removed)
    }

    /// The same server may be configured in the project directory and in its worktrees, which then
    /// share its credentials.
    fn delete_unused_credentials(&self, removed: &McpServerConfig) {
        let store = self.config_store();
        let keys = |server: &McpServerConfig| -> Vec<String> {
            let space = store.credential_space(server);
            server
                .credential_labels()
                .map(|label| space.key(label))
                .filter(|key| key.starts_with("mcp."))
                .collect()
        };
        let Some(stores) = store.stores_sharing_credentials(removed.scope) else {
            return;
        };
        let mut used = Vec::new();
        for store in stores {
            // One that cannot be read may still use them.
            let Ok(servers) = store.load_scope(removed.scope) else {
                return;
            };
            used.extend(servers.iter().flat_map(&keys));
        }
        for key in keys(removed) {
            if !used.contains(&key) {
                let _ = crate::config::delete_server_auth_token(&key);
            }
        }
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
            self.end_changed(scope, name);
        }
        Ok(updated)
    }

    /// Ends `name` where a change of its definition in `scope` matters.
    fn end_changed(&self, scope: McpConfigScope, name: &str) {
        let _ = self.end_server(name);
        if scope == McpConfigScope::Global
            && let Some(shared) = &self.shared
        {
            let _ = shared.end_server(name);
        }
    }

    /// Connects (or reconnects) a single named MCP server and discovers its tools, resources, and prompts.
    pub fn connect_server(&self, name: &str) -> Result<McpServerStatus, McpError> {
        let config = self
            .load_configured_servers()?
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| McpError::ServerNotFound(name.to_owned()))?;
        if self.is_shared(&config)
            && let Some(shared) = &self.shared
        {
            return shared.connect_server(name);
        }
        let attempt = self.begin_start(config)?;
        self.run_start(attempt)
    }

    /// Takes over from any earlier attempt to start the same server.
    fn begin_start(&self, config: McpServerConfig) -> Result<StartAttempt<'_>, McpError> {
        if !config.enabled {
            return Err(McpError::ServerDisabled(config.name));
        }
        if !self.allows(&config) {
            let _ = self.end_server(&config.name);
            let err = McpError::ServerNotAccepted(config.name.clone());
            self.record_error(&config.name, err.to_string());
            return Err(err);
        }
        let (id, replaced) = {
            let mut starts = lock(&self.starts);
            if starts.stopped {
                return Err(McpError::ServerNotConnected(config.name));
            }
            starts.last_id += 1;
            let id = starts.last_id;
            let start = Start {
                id,
                config: config.clone(),
                client: None,
            };
            (id, starts.running.insert(config.name.clone(), start))
        };
        if let Some(client) = replaced.and_then(|start| start.client) {
            let _ = client.shutdown();
        }
        Ok(StartAttempt {
            manager: self,
            config,
            id,
        })
    }

    fn run_start(&self, attempt: StartAttempt<'_>) -> Result<McpServerStatus, McpError> {
        let predecessors = lock(&self.predecessors).clone();
        for predecessor in predecessors {
            predecessor.stop();
        }
        lock(&self.predecessors).clear();
        let config = &attempt.config;
        self.end_connection(&config.name)?;
        let result = self
            .create_client(&attempt)
            .and_then(|client| self.open_client(&attempt, client));
        match result {
            Ok(status) => {
                self.clear_error(&config.name);
                self.clear_stderr_tail(&config.name);
                self.report_tools();
                Ok(status)
            }
            // Someone else stopped or replaced it, which is not a failure of the server.
            Err(_) if !lock(&self.starts).is_current(&config.name, attempt.id) => {
                Err(McpError::ServerNotConnected(config.name.clone()))
            }
            Err(err) => {
                self.record_error(&config.name, err.to_string());
                self.history.record(config, StartOutcome::Failed);
                Err(err)
            }
        }
    }

    /// Registers the client before it is asked anything, so that stopping ends it at once.
    fn create_client(&self, attempt: &StartAttempt<'_>) -> Result<Arc<McpClient>, McpError> {
        let config = &attempt.config;
        let superseded = || McpError::ServerNotConnected(config.name.clone());
        {
            let mut starts = lock(&self.starts);
            if !starts.is_current(&config.name, attempt.id) {
                return Err(superseded());
            }
            starts.spawning += 1;
        }
        let mut launch = config.clone();
        if let crate::config::McpTransportConfig::Stdio { cwd, .. } = &mut launch.transport
            && config.runs_in_workspace()
            && let Some(root) = self.config_store().workspace_root()
        {
            *cwd = Some(match cwd.take() {
                Some(cwd) => root.join(cwd),
                None => root.to_path_buf(),
            });
        }
        let credentials = self
            .config_store()
            .credential_space(config)
            .resolver(Arc::clone(&self.credentials));
        let client = McpClient::create_uninitialized(&launch, Arc::new(credentials)).map(Arc::new);
        let mut starts = lock(&self.starts);
        let current = starts.is_current(&config.name, attempt.id);
        if current
            && let Ok(client) = &client
            && let Some(start) = starts.running.get_mut(&config.name)
        {
            start.client = Some(Arc::clone(client));
        }
        drop(starts);
        if !current && let Ok(client) = &client {
            let _ = client.shutdown();
        }
        lock(&self.starts).spawning -= 1;
        self.starts_changed.notify_all();
        if current { client } else { Err(superseded()) }
    }

    fn open_client(
        &self,
        attempt: &StartAttempt<'_>,
        client: Arc<McpClient>,
    ) -> Result<McpServerStatus, McpError> {
        let config = &attempt.config;
        let name = config.name.as_str();
        // Wire elicitation & tools/list_changed notifications BEFORE initialize() so events
        // emitted during handshake are captured immediately.
        {
            let server_name_elicit = config.name.clone();
            let elicit_queue = Arc::clone(&self.elicitations);
            let elicit_cb_slot = Arc::clone(&self.elicitation_callback);
            let directory = self
                .config_store()
                .workspace_root()
                .map(std::path::Path::to_path_buf);
            client.set_elicitation_callback(Arc::new(move |mut req| {
                if req.server_name.is_none() {
                    req.server_name = Some(server_name_elicit.clone());
                }
                req.directory.clone_from(&directory);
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
            return Err(err);
        }

        let _ = client.take_tools_list_changed();
        let tools = match client.list_tools() {
            Ok(tools) => tools,
            Err(err) => {
                self.record_stderr_tail(name, client.stderr_tail(DEFAULT_STDERR_TAIL_LINES));
                let _ = client.shutdown();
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
        let status = status_from_parts(config, Some(&connected), None, None);
        let mut starts = lock(&self.starts);
        if !starts.is_current(name, attempt.id) {
            drop(starts);
            let _ = connected.client.shutdown();
            return Err(McpError::ServerNotConnected(config.name.clone()));
        }
        self.history.forget(name);
        lock(&self.connections).insert(config.name.clone(), connected);
        starts.running.remove(name);
        drop(starts);
        self.starts_changed.notify_all();
        Ok(status)
    }

    /// Removes the attempt `id`, or whichever there is, to start `name`.
    fn take_start(&self, name: &str, id: Option<u64>) -> Option<Start> {
        let mut starts = lock(&self.starts);
        let wanted = starts
            .running
            .get(name)
            .is_some_and(|start| id.is_none_or(|id| id == start.id));
        let start = wanted.then(|| starts.running.remove(name)).flatten();
        drop(starts);
        self.starts_changed.notify_all();
        start
    }

    fn report_tools(&self) {
        let callback = lock(&self.tools_changed_callback).clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    pub fn disconnect_server(&self, name: &str) -> Result<(), McpError> {
        self.owner(name).end_server(name)
    }

    fn end_server(&self, name: &str) -> Result<(), McpError> {
        if let Some(client) = self.take_start(name, None).and_then(|start| start.client) {
            client.shutdown()?;
        }
        self.end_connection(name)
    }

    fn end_connection(&self, name: &str) -> Result<(), McpError> {
        let removed = lock(&self.connections).remove(name);
        if let Some(entry) = removed {
            entry.client.shutdown()?;
        }
        Ok(())
    }

    /// Disconnects `name` until its configuration changes or the directory is opened again.
    pub fn leave_off(&self, name: &str) -> Result<(), McpError> {
        let configured = self.load_configured_servers()?;
        let owner = self.owner(name);
        if let Some(config) = configured.iter().find(|server| server.name == name) {
            owner.history.record(config, StartOutcome::Disconnected);
        }
        owner.end_server(name)
    }

    pub fn shutdown_all(&self) {
        let connected = std::mem::take(&mut *lock(&self.connections));
        let clients: Vec<_> = connected.into_values().map(|entry| entry.client).collect();
        shut_down(&clients);
    }

    /// Ends the servers of this directory for good. Returns once none of them runs, also none that
    /// was just starting.
    pub fn stop(&self) {
        let _stopping = lock(&self.stopping);
        let starting = {
            let mut starts = lock(&self.starts);
            starts.stopped = true;
            std::mem::take(&mut starts.running)
        };
        self.starts_changed.notify_all();
        let mut clients: Vec<_> = starting
            .into_values()
            .filter_map(|start| start.client)
            .collect();
        let connected = std::mem::take(&mut *lock(&self.connections));
        clients.extend(connected.into_values().map(|entry| entry.client));
        shut_down(&clients);
        let starts = lock(&self.starts);
        drop(
            self.starts_changed
                .wait_while(starts, |starts| starts.spawning > 0),
        );
    }

    /// Lists all configured servers along with live connection status, discovered tools, and errors.
    pub fn list_servers(&self) -> Result<Vec<McpServerStatus>, McpError> {
        let shown = self.load_shown_servers()?;
        let effective = self.load_configured_servers()?;
        Ok(shown
            .iter()
            .map(|config| {
                let mut status = if effective.contains(config) {
                    self.owner(&config.name).status_of(config)
                } else {
                    status_from_parts(config, None, None, None)
                };
                if config.enabled && !status.connected && !self.allows(config) {
                    let err = McpError::ServerNotAccepted(config.name.clone());
                    status.last_error = Some(err.to_string());
                }
                status
            })
            .collect())
    }

    fn status_of(&self, config: &McpServerConfig) -> McpServerStatus {
        let error = lock(&self.last_errors).get(&config.name).cloned();
        let tail = lock(&self.last_stderr_tails).get(&config.name).cloned();
        let connections = lock(&self.connections);
        status_from_parts(config, connections.get(&config.name), error, tail)
    }

    /// Brings the connections in line with the configuration: starts what is enabled, also after a
    /// failure, and ends what is gone, disabled or configured differently. Waits for the outcome.
    pub fn reconcile(self: &Arc<Self>) -> Vec<McpServerStatus> {
        for config in self.load_configured_servers().unwrap_or_default() {
            self.owner(&config.name).history.forget(&config.name);
        }
        self.ensure_started();
        self.wait_started(None, &|| false);
        self.list_servers().unwrap_or_default()
    }

    /// Like [`Self::reconcile`], but leaves servers alone that failed or were disconnected, and
    /// does not wait.
    pub fn ensure_started(self: &Arc<Self>) {
        let Ok(configured) = self.load_configured_servers() else {
            return;
        };
        let (shared, own): (Vec<_>, Vec<_>) = configured
            .into_iter()
            .partition(|config| self.is_shared(config));
        self.end_outdated(&own);
        self.start_all(own);
        if let Some(manager) = &self.shared
            && let Ok(all) = manager.load_configured_servers()
        {
            manager.end_outdated(&all);
            manager.start_all(shared);
        }
    }

    fn end_outdated(&self, configured: &[McpServerConfig]) {
        let mut running: Vec<McpServerConfig> = lock(&self.connections)
            .values()
            .map(|entry| entry.config.clone())
            .collect();
        running.extend(
            lock(&self.starts)
                .running
                .values()
                .map(|start| start.config.clone()),
        );
        for config in running {
            if !config.enabled || !configured.contains(&config) {
                let _ = self.end_server(&config.name);
            }
        }
    }

    fn start_all(self: &Arc<Self>, configured: Vec<McpServerConfig>) {
        for config in configured {
            let left_off = matches!(
                self.history.of(&config),
                Some(StartOutcome::Failed | StartOutcome::Disconnected)
            );
            let up = lock(&self.connections).contains_key(&config.name)
                || lock(&self.starts).running.contains_key(&config.name);
            if !config.enabled || left_off || up {
                continue;
            }
            // Registered here already, so that whoever waits next sees it.
            let Ok(attempt) = self.begin_start(config) else {
                continue;
            };
            let (config, id) = (attempt.config.clone(), attempt.id);
            std::mem::forget(attempt);
            let manager = Arc::clone(self);
            std::thread::spawn(move || {
                let _ = manager.run_start(StartAttempt {
                    manager: &manager,
                    config,
                    id,
                });
            });
        }
    }

    /// Waits until the servers of this directory that are being started have connected or failed.
    /// With a `limit`, those that exceeded one before are not waited for.
    pub fn wait_started(&self, limit: Option<Duration>, cancelled: &dyn Fn() -> bool) {
        let deadline = limit.map(|limit| Instant::now() + limit);
        while !cancelled() {
            let own = lock(&self.own).clone();
            let mut starting = self.starting(|name| self.shared.is_none() || own.contains(name));
            if let Some(shared) = &self.shared {
                starting.extend(shared.starting(|name| !own.contains(name)));
            }
            if limit.is_some() {
                starting.retain(|config| {
                    self.owner(&config.name).history.of(config) != Some(StartOutcome::Slow)
                });
            }
            if starting.is_empty() {
                return;
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                for config in &starting {
                    self.owner(&config.name)
                        .history
                        .record(config, StartOutcome::Slow);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn starting(&self, wanted: impl Fn(&str) -> bool) -> Vec<McpServerConfig> {
        lock(&self.starts)
            .running
            .values()
            .filter(|start| wanted(&start.config.name))
            .map(|start| start.config.clone())
            .collect()
    }

    /// The servers this directory should have but that failed to start as they are configured.
    pub fn failed_servers(&self) -> Vec<McpServerConfig> {
        self.load_configured_servers()
            .unwrap_or_default()
            .into_iter()
            .filter(|config| {
                config.enabled
                    && self.owner(&config.name).history.of(config) == Some(StartOutcome::Failed)
            })
            .collect()
    }

    /// Returns Mutsuki [`AgentToolDescriptor`] entries for every tool on every connected MCP server,
    /// namespaced as `mcp.<server>.<tool>` in deterministic sorted order, plus the built-in
    /// read-only `mcp.read_resource` and `mcp.get_prompt` meta-tools when at least one server is
    /// connected.
    pub fn tool_descriptors(&self) -> Vec<AgentToolDescriptor> {
        let mut descriptors = self.own_tools(|_| true);
        if let Some(shared) = &self.shared {
            let own = lock(&self.own).clone();
            descriptors.extend(shared.own_tools(|name| !own.contains(name)));
        }
        if !self.has_connections() {
            return Vec::new();
        }
        descriptors.sort_by(|a, b| a.name.cmp(&b.name));
        descriptors.extend(builtin_tool_descriptors());
        descriptors
    }

    fn has_connections(&self) -> bool {
        !lock(&self.connections).is_empty()
            || self.shared.as_ref().is_some_and(|shared| {
                let own = lock(&self.own);
                lock(&shared.connections)
                    .keys()
                    .any(|name| !own.contains(name))
            })
    }

    fn own_tools(&self, wanted: impl Fn(&str) -> bool) -> Vec<AgentToolDescriptor> {
        lock(&self.connections)
            .iter()
            .filter(|(name, _)| wanted(name))
            .flat_map(|(name, entry)| {
                entry
                    .tools
                    .iter()
                    .map(|tool| descriptor_for_mcp_tool(name, tool, entry.config.requires_approval))
            })
            .collect()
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
        let conns = lock(&self.owner(server_name).connections);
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
        let conns = lock(&self.owner(server_name).connections);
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
        let client = self.connected_client(server_name).or_else(|_| {
            let owner = self.owner(server_name);
            let _until_reconnected = lock(&owner.reconnecting);
            owner.connected_client(server_name)
        })?;
        let client = if client.is_closed() {
            self.reconnect(server_name, &client)?
        } else {
            client
        };
        match op(&client) {
            Ok(res) => Ok(res),
            Err(err) => {
                let lost = match &err {
                    McpError::ProcessExited { .. } | McpError::SessionExpired { .. } => true,
                    McpError::Transport(_) => client.is_closed() || self.is_stdio(server_name),
                    _ => false,
                };
                if !lost {
                    return Err(err);
                }
                op(&*self.reconnect(server_name, &client)?)
            }
        }
    }

    /// Several runs may lose the same connection; the first one replaces it for all.
    fn reconnect(
        &self,
        server_name: &str,
        lost: &Arc<McpClient>,
    ) -> Result<Arc<McpClient>, McpError> {
        let owner = self.owner(server_name);
        let _reconnecting = lock(&owner.reconnecting);
        if let Ok(client) = owner.connected_client(server_name)
            && !Arc::ptr_eq(&client, lost)
            && !client.is_closed()
        {
            return Ok(client);
        }
        owner.connect_server(server_name)?;
        owner.connected_client(server_name)
    }

    fn is_stdio(&self, server_name: &str) -> bool {
        lock(&self.owner(server_name).connections)
            .get(server_name)
            .is_some_and(|entry| {
                matches!(
                    entry.config.transport,
                    crate::config::McpTransportConfig::Stdio { .. }
                )
            })
    }

    fn connected_client(&self, server_name: &str) -> Result<Arc<McpClient>, McpError> {
        lock(&self.owner(server_name).connections)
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
}

impl Starts {
    fn is_current(&self, name: &str, id: u64) -> bool {
        !self.stopped && self.running.get(name).is_some_and(|start| start.id == id)
    }
}

fn shut_down(clients: &[Arc<McpClient>]) {
    std::thread::scope(|scope| {
        for client in clients {
            scope.spawn(move || client.shutdown());
        }
    });
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
