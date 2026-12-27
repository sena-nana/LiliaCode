use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use lilia_contracts::{PluginUi, UiRefusal, visible};
use lilia_platform::process_tree::ProcessTreeGuard;
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentError, AgentPermissionMode, AgentResult,
    AgentToolDescriptor, AgentToolExecuteRequest, CONTEXT_SOURCE_PROVIDER,
    ContextInjectionPlacement, ContextItemRef, ContextPriority, ContextProvenance,
    ContextProviderRequest, ContextProviderResult, PermissionDecisionKind, ToolSideEffect,
    ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    AgentContextProviderCollectProtocol, ToolBuilder, orchestration_runner, result_event,
    runtime_failure, task_payload, unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, DomainEvent, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::CreatorError;
use crate::manifest::{PluginTool, UserPluginEntrypoint, UserPluginManifest, UserPluginToolSpec};

/// Mutsuki plugin ID hosting dynamically reloaded user plugins.
pub const USER_PLUGINS_HOST_PLUGIN_ID: &str = "lilia.plugin.creator.user_plugins";
/// Mutsuki runner ID dispatching dynamically loaded user plugin tools.
pub const USER_PLUGIN_RUNNER_ID: &str = "lilia.plugin.creator.user_plugins.runner";
/// Mutsuki task protocol handled by [`CreatorPluginRunner`] for dynamically loaded user tools.
pub const USER_PLUGIN_TOOL_PROTOCOL: &str = "lilia.creator.user_plugin/execute@1";

const STDERR_BUFFER_LIMIT: usize = 16 * 1024;
const SHUTDOWN_GRACE_MS: u64 = 300;
/// What a plugin may take to answer while LiliaCode opens, whatever it says of its calls.
const MAX_START_TIMEOUT: Duration = Duration::from_secs(30);
const SECRET_SUBSTRINGS: &[&str] = &["API_KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL"];
const SECRET_PREFIXES: &[&str] = &[
    "AWS_",
    "OPENAI_",
    "ANTHROPIC_",
    "DEEPSEEK_",
    "GH_",
    "GITHUB_",
];

/// Protocol marker for executing tools belonging to dynamically loaded user plugins.
#[derive(Clone, Debug)]
pub struct UserPluginToolProtocol;

impl SdkProtocol for UserPluginToolProtocol {
    const PROTOCOL_ID: &'static str = USER_PLUGIN_TOOL_PROTOCOL;
}

impl ProtocolSpec for UserPluginToolProtocol {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProcessHandshakeResult {
    pub plugin_id: String,
    pub version: String,
    #[serde(default)]
    pub protocol_id: Option<String>,
    #[serde(default)]
    pub tools: Vec<UserPluginToolSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProcessConformanceReport {
    pub handshake: ProcessHandshakeResult,
    pub listed_tools: Vec<UserPluginToolSpec>,
    pub probe_tool: Option<String>,
    pub probe_output: Option<Value>,
}

/// Snapshot of a live user plugin loaded inside [`CreatorPluginRuntime`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedPluginSnapshot {
    pub plugin_id: String,
    pub version: String,
    pub generation: u64,
    pub scope_id: String,
    pub tools: Vec<String>,
    #[serde(default)]
    pub context_providers: Vec<String>,
    pub live_process: bool,
}

type Answer = Result<Value, CreatorError>;
type PendingRpcMap = HashMap<u64, mpsc::Sender<Answer>>;

struct Line {
    text: String,
    /// Learns that the line could not be written.
    sender: mpsc::Sender<Answer>,
}

/// Real newline-delimited JSON-RPC 2.0 stdio client for a process-isolated user plugin.
pub struct ProcessPluginClient {
    plugin_id: String,
    default_timeout: Duration,
    next_id: AtomicU64,
    /// Written by a thread of its own, because a program that does not read lets the writer wait.
    lines: Mutex<Option<mpsc::Sender<Line>>>,
    child: Mutex<Option<Child>>,
    tree_guard: Mutex<Option<ProcessTreeGuard>>,
    pending: Arc<Mutex<PendingRpcMap>>,
    stderr_buf: Arc<Mutex<String>>,
    closed: Arc<AtomicBool>,
    /// A request timed out, and nothing came from the process since.
    silent: Arc<AtomicBool>,
}

impl ProcessPluginClient {
    pub fn spawn(
        plugin_id: &str,
        plugin_dir: &Path,
        entrypoint: &UserPluginEntrypoint,
    ) -> Result<Self, CreatorError> {
        let resolved_command = resolve_entrypoint_command(plugin_dir, &entrypoint.command);
        let resolved_args: Vec<String> = entrypoint
            .args
            .iter()
            .map(|arg| resolve_entrypoint_arg(plugin_dir, arg))
            .collect();

        let mut cmd = Command::new(&resolved_command);
        cmd.args(&resolved_args)
            .current_dir(plugin_dir)
            .env_clear()
            .envs(filtered_plugin_env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        ProcessTreeGuard::configure_command(&mut cmd, true);

        let mut child = cmd.spawn().map_err(|err| {
            CreatorError::NotStarted(format!(
                "failed to spawn user plugin `{plugin_id}` (`{resolved_command}`): {err}"
            ))
        })?;
        let tree_guard = ProcessTreeGuard::attach(&child);
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| CreatorError::Runtime("failed to capture plugin stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CreatorError::Runtime("failed to capture plugin stdout".into()))?;
        let stderr = child.stderr.take();

        let pending: Arc<Mutex<PendingRpcMap>> = Arc::new(Mutex::new(HashMap::new()));
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let silent = Arc::new(AtomicBool::new(false));

        if let Some(mut err_pipe) = stderr {
            let stderr_ref = Arc::clone(&stderr_buf);
            std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                loop {
                    match err_pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            let text = String::from_utf8_lossy(&chunk[..n]);
                            if let Ok(mut guard) = stderr_ref.lock() {
                                guard.push_str(&text);
                                if guard.len() > STDERR_BUFFER_LIMIT {
                                    let drain_to = guard.len() - STDERR_BUFFER_LIMIT;
                                    let mut safe = drain_to;
                                    while safe > 0 && !guard.is_char_boundary(safe) {
                                        safe -= 1;
                                    }
                                    guard.drain(..safe);
                                }
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            });
        }

        {
            let pending_ref = Arc::clone(&pending);
            let closed_ref = Arc::clone(&closed);
            let silent_ref = Arc::clone(&silent);
            let plugin_id_owned = plugin_id.to_owned();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                                continue;
                            };
                            let Some(id) = val.get("id").and_then(Value::as_u64) else {
                                continue;
                            };
                            silent_ref.store(false, Ordering::Release);
                            let sender =
                                pending_ref.lock().ok().and_then(|mut map| map.remove(&id));
                            if let Some(tx) = sender {
                                if let Some(err) = val.get("error") {
                                    let code =
                                        err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
                                    let msg = err
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("plugin error");
                                    let _ = tx.send(Err(CreatorError::Runtime(format!(
                                        "plugin `{plugin_id_owned}` RPC error {code}: {msg}"
                                    ))));
                                } else {
                                    let res = val.get("result").cloned().unwrap_or(Value::Null);
                                    let _ = tx.send(Ok(res));
                                }
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                closed_ref.store(true, Ordering::Release);
                if let Ok(mut map) = pending_ref.lock() {
                    map.clear();
                }
            });
        }

        let (lines, to_write) = mpsc::channel::<Line>();
        std::thread::spawn(move || {
            for Line { text, sender } in to_write {
                let written = stdin.write_all(text.as_bytes()).and_then(|_| stdin.flush());
                if let Err(err) = written {
                    let _ = sender.send(Err(CreatorError::NotSent(format!(
                        "failed writing to the plugin: {err}"
                    ))));
                }
            }
        });

        Ok(Self {
            plugin_id: plugin_id.to_owned(),
            default_timeout: Duration::from_millis(entrypoint.timeout_ms.max(500)),
            next_id: AtomicU64::new(1),
            lines: Mutex::new(Some(lines)),
            child: Mutex::new(Some(child)),
            tree_guard: Mutex::new(Some(tree_guard)),
            pending,
            stderr_buf,
            closed,
            silent,
        })
    }

    pub fn handshake(&self) -> Result<ProcessHandshakeResult, CreatorError> {
        let result = self.send_request("plugin/handshake", json!({}), self.start_timeout())?;
        serde_json::from_value(result).map_err(|err| {
            CreatorError::Runtime(format!(
                "invalid `plugin/handshake` response from `{}`: {err}",
                self.plugin_id
            ))
        })
    }

    pub fn list_tools(&self) -> Result<Vec<UserPluginToolSpec>, CreatorError> {
        let result = self.send_request("tools/list", json!({}), self.start_timeout())?;
        let tools_val = result.get("tools").cloned().unwrap_or_else(|| json!([]));
        serde_json::from_value(tools_val).map_err(|err| {
            CreatorError::Runtime(format!(
                "invalid `tools/list` response from `{}`: {err}",
                self.plugin_id
            ))
        })
    }

    pub fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, CreatorError> {
        self.call_tool_within(name, arguments, self.default_timeout)
    }

    fn start_timeout(&self) -> Duration {
        self.default_timeout.min(MAX_START_TIMEOUT)
    }

    fn call_tool_within(
        &self,
        name: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<Value, CreatorError> {
        let result = self.send_request(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
            timeout,
        )?;
        Ok(result.get("output").cloned().unwrap_or(result))
    }

    pub fn collect_context(
        &self,
        provider_id: &str,
        input: Value,
        query: Option<&str>,
    ) -> Result<Value, CreatorError> {
        let result = self.send_request(
            "context/collect",
            json!({
                "provider_id": provider_id,
                "input": input,
                "query": query,
            }),
            self.default_timeout,
        )?;
        Ok(result.get("output").cloned().unwrap_or(result))
    }

    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        if let Ok(mut guard) = self.lines.lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let deadline = Instant::now() + Duration::from_millis(SHUTDOWN_GRACE_MS);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => {
                        if let Ok(mut tree) = self.tree_guard.lock()
                            && let Some(mut guard) = tree.take()
                        {
                            guard.terminate();
                        }
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Ok(mut tree) = self.tree_guard.lock()
            && let Some(mut guard) = tree.take()
        {
            guard.terminate();
        }
    }

    fn send_request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CreatorError> {
        if self.closed.load(Ordering::Acquire) {
            let stderr = self
                .stderr_buf
                .lock()
                .map(|g| g.trim().to_owned())
                .unwrap_or_default();
            return Err(CreatorError::NotSent(format!(
                "plugin `{}` process is closed: {stderr}",
                self.plugin_id
            )));
        }
        if self.silent.load(Ordering::Acquire) {
            return Err(CreatorError::NotSent(format!(
                "plugin `{}` has not answered since a request timed out",
                self.plugin_id
            )));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| CreatorError::Runtime("plugin pending map poisoned".into()))?;
            map.insert(id, tx.clone());
        }
        // Those that wait when the process ends are told so once.
        if self.closed.load(Ordering::Acquire) {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(CreatorError::NotSent(format!(
                "plugin `{}` process has ended",
                self.plugin_id
            )));
        }
        let mut encoded = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        encoded.push('\n');

        let line = Line {
            text: encoded,
            sender: tx,
        };
        let is_open = {
            let lines = self
                .lines
                .lock()
                .map_err(|_| CreatorError::Runtime("plugin stdin mutex poisoned".into()))?;
            lines.as_ref().is_some_and(|lines| lines.send(line).is_ok())
        };
        if !is_open {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(CreatorError::NotSent(format!(
                "plugin `{}` stdin closed",
                self.plugin_id
            )));
        }

        let effect = if method == "tools/call" {
            "; whether the call took effect is not known, so check before repeating it"
        } else {
            ""
        };
        match rx.recv_timeout(timeout) {
            Ok(res) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                res
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                self.silent.store(true, Ordering::Release);
                Err(CreatorError::TimedOut(format!(
                    "plugin `{}` timed out on `{method}` after {}ms{effect}",
                    self.plugin_id,
                    timeout.as_millis()
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let stderr = self
                    .stderr_buf
                    .lock()
                    .map(|g| g.trim().to_owned())
                    .unwrap_or_default();
                Err(CreatorError::Exited(format!(
                    "plugin `{}` process exited during `{method}`{effect}: {stderr}",
                    self.plugin_id
                )))
            }
        }
    }
}

impl Drop for ProcessPluginClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Resolves an executable [`UserPluginEntrypoint`] for either an explicit `Process` manifest
/// or a built `RustCrate` binary under `target/debug` / `target/release`.
pub fn resolve_plugin_entrypoint(
    plugin_dir: &Path,
    manifest: &UserPluginManifest,
) -> Option<UserPluginEntrypoint> {
    if let Some(entry) = manifest.entrypoint.clone() {
        return Some(entry);
    }
    if manifest.kind != crate::manifest::UserPluginKind::RustCrate {
        return None;
    }
    let normalized_ident: String = manifest
        .plugin_id
        .chars()
        .map(|ch| match ch {
            'a'..='z' | '0'..='9' | '_' => ch,
            _ => '_',
        })
        .collect();
    let ident_bin = if normalized_ident.starts_with(|c: char| c.is_ascii_digit()) {
        format!("plugin_{normalized_ident}")
    } else {
        normalized_ident
    };
    let ext = std::env::consts::EXE_SUFFIX;
    for profile in ["debug", "release"] {
        for base in [&ident_bin, &manifest.plugin_id] {
            let rel = format!("target/{profile}/{base}{ext}");
            if plugin_dir.join(&rel).is_file() {
                return Some(UserPluginEntrypoint {
                    command: format!("./{rel}"),
                    args: Vec::new(),
                    timeout_ms: crate::manifest::DEFAULT_PLUGIN_RPC_TIMEOUT_MS,
                });
            }
        }
    }
    None
}

/// Starts the program of a plugin and learns its tools, with whether each asks.
pub(crate) fn start_plugin(
    plugin_dir: &Path,
    manifest: &UserPluginManifest,
    entrypoint: &UserPluginEntrypoint,
) -> Result<
    (
        ProcessPluginClient,
        ProcessHandshakeResult,
        Vec<UserPluginToolSpec>,
    ),
    CreatorError,
> {
    let wrong = |error: String, shown: &str| CreatorError::ValidationFailed {
        plugin_id: manifest.plugin_id.clone(),
        errors: vec![error],
        shown: vec![shown.to_owned()],
    };
    let client = ProcessPluginClient::spawn(&manifest.plugin_id, plugin_dir, entrypoint)?;
    let handshake = client.handshake()?;
    if handshake.plugin_id != manifest.plugin_id {
        return Err(wrong(
            format!(
                "handshake plugin_id `{}` does not match manifest `{}`",
                handshake.plugin_id, manifest.plugin_id
            ),
            "程序回应的编号与 manifest.json 中的不同",
        ));
    }
    let mut listed_tools = client.list_tools()?;
    for spec in &mut listed_tools {
        spec.requires_approval = Some(manifest.asks(spec));
        if !spec.input_schema.is_null() && !spec.input_schema.is_object() {
            return Err(wrong(
                format!(
                    "conformance failure: tool `{}` input_schema must be a JSON object",
                    spec.name
                ),
                &format!("工具“{}”的参数格式不正确", visible(&spec.name)),
            ));
        }
    }
    for expected in &manifest.tools {
        if !listed_tools.iter().any(|t| &t.name == expected) {
            return Err(wrong(
                format!(
                    "conformance failure: manifest tool `{expected}` missing from `tools/list`"
                ),
                &format!("程序没有提供工具“{}”", visible(expected)),
            ));
        }
    }
    Ok((client, handshake, listed_tools))
}

/// Runs a real spawn + handshake + `tools/list` schema conformance check (plus non-destructive
/// probe when safe) against an executable user plugin and returns both the report and live client.
pub fn run_process_conformance_and_keep_client(
    plugin_dir: &Path,
    manifest: &UserPluginManifest,
) -> Result<(ProcessConformanceReport, ProcessPluginClient), CreatorError> {
    let entrypoint = resolve_plugin_entrypoint(plugin_dir, manifest).ok_or_else(|| {
        CreatorError::ValidationFailed {
            plugin_id: manifest.plugin_id.clone(),
            errors: vec!["plugin manifest has no runnable `entrypoint` or built binary".into()],
            shown: vec!["没有可以启动的程序".to_owned()],
        }
    })?;
    let (client, handshake, listed_tools) = start_plugin(plugin_dir, manifest, &entrypoint)?;

    // Only issue a `tools/call` probe when a tool is explicitly non-privileged and has no required
    // input fields, avoiding unintended side effects or schema rejection on arbitrary user tools.
    let probe_candidate = listed_tools.iter().find(|spec| {
        !spec.asks()
            && spec
                .input_schema
                .get("required")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
    });
    let (probe_tool, probe_output) = if let Some(first) = probe_candidate {
        match client.call_tool_within(&first.name, json!({}), client.start_timeout()) {
            Ok(output) => (Some(first.name.clone()), Some(output)),
            Err(err) => {
                client.shutdown();
                return Err(err);
            }
        }
    } else {
        (None, None)
    };

    Ok((
        ProcessConformanceReport {
            handshake,
            listed_tools,
            probe_tool,
            probe_output,
        },
        client,
    ))
}

/// Runs a real spawn + handshake + `tools/list` conformance check against an executable user plugin.
pub fn run_process_conformance_check(
    plugin_dir: &Path,
    manifest: &UserPluginManifest,
) -> Result<ProcessConformanceReport, CreatorError> {
    let (report, client) = run_process_conformance_and_keep_client(plugin_dir, manifest)?;
    client.shutdown();
    Ok(report)
}

/// Builds a Mutsuki [`AgentToolDescriptor`] routed to [`USER_PLUGIN_TOOL_PROTOCOL`].
pub fn descriptor_for_user_tool(plugin_id: &str, spec: &UserPluginToolSpec) -> AgentToolDescriptor {
    let desc = if spec.description.trim().is_empty() {
        format!("User plugin `{plugin_id}` tool `{}`", spec.name)
    } else {
        spec.description.clone()
    };
    let schema = if spec.input_schema.is_object() {
        spec.input_schema.clone()
    } else {
        json!({ "type": "object", "properties": {}, "additionalProperties": true })
    };
    let mut descriptor = ToolBuilder::for_protocol::<UserPluginToolProtocol>(&spec.name, &desc)
        .input_schema(schema)
        .side_effect(if spec.asks() {
            ToolSideEffect::ExternalWrite
        } else {
            ToolSideEffect::None
        })
        .requires_approval(spec.asks())
        .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

pub(crate) struct LoadedUserPlugin {
    pub plugin_id: String,
    /// To be shown.
    pub name: String,
    pub version: String,
    pub generation: u64,
    pub scope_id: String,
    pub plugin_dir: PathBuf,
    pub entrypoint: Option<UserPluginEntrypoint>,
    pub client: Option<Arc<ProcessPluginClient>>,
    pub descriptors: Vec<AgentToolDescriptor>,
    pub context_providers: Vec<String>,
    pub interface: Option<Result<PluginUi, UiRefusal>>,
}

/// What a loaded plugin offers to add to the interface.
pub(crate) struct LoadedInterface {
    pub plugin_id: String,
    pub name: String,
    pub ui: Result<PluginUi, UiRefusal>,
}

pub(crate) type LoadedContents = (Vec<PluginTool>, Option<Result<PluginUi, UiRefusal>>);

/// Thread-safe runtime registry of live loaded user plugins and their tool routing table.
#[derive(Default)]
pub struct CreatorPluginRuntime {
    plugins: Mutex<BTreeMap<String, LoadedUserPlugin>>,
    tool_routes: Mutex<BTreeMap<String, String>>,
    context_routes: Mutex<BTreeMap<String, String>>,
    retired_tools: Mutex<BTreeSet<String>>,
    allowlist_sync: Mutex<()>,
    respawning: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    changing: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
}

impl CreatorPluginRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn swap_plugin_with_diff(
        &self,
        loaded: LoadedUserPlugin,
    ) -> (Option<LoadedUserPlugin>, Vec<String>) {
        let plugin_id = loaded.plugin_id.clone();
        let new_tool_names: BTreeSet<String> =
            loaded.descriptors.iter().map(|d| d.name.clone()).collect();
        let new_context_providers: Vec<String> = loaded.context_providers.clone();

        let previous = {
            let mut plugins = self
                .plugins
                .lock()
                .expect("creator runtime plugins mutex poisoned");
            plugins.insert(plugin_id.clone(), loaded)
        };

        let mut routes = self
            .tool_routes
            .lock()
            .expect("creator runtime tool_routes mutex poisoned");
        let mut ctx_routes = self
            .context_routes
            .lock()
            .expect("creator runtime context_routes mutex poisoned");
        let mut retired = self
            .retired_tools
            .lock()
            .expect("creator runtime retired_tools mutex poisoned");
        let mut removed_tools = Vec::new();
        if let Some(prev) = &previous {
            for desc in &prev.descriptors {
                if !new_tool_names.contains(&desc.name)
                    && routes.get(&desc.name).is_some_and(|p| p == &plugin_id)
                {
                    routes.remove(&desc.name);
                    retired.insert(desc.name.clone());
                    removed_tools.push(desc.name.clone());
                }
            }
            for cp in &prev.context_providers {
                if !new_context_providers.contains(cp)
                    && ctx_routes.get(cp).is_some_and(|p| p == &plugin_id)
                {
                    ctx_routes.remove(cp);
                }
            }
        }
        for name in new_tool_names {
            retired.remove(&name);
            routes.insert(name, plugin_id.clone());
        }
        for cp in new_context_providers {
            let trimmed = cp.trim();
            if !trimmed.is_empty() {
                ctx_routes.insert(trimmed.to_owned(), plugin_id.clone());
            }
        }
        removed_tools.sort();
        (previous, removed_tools)
    }

    /// Unloads `plugin_id` from the live runtime, removing all of its tool routes and marking
    /// those tools as retired. Returns the removed entry (if loaded) and removed tool names.
    pub(crate) fn unload_plugin(&self, plugin_id: &str) -> (Option<LoadedUserPlugin>, Vec<String>) {
        let removed_entry = {
            let mut plugins = self
                .plugins
                .lock()
                .expect("creator runtime plugins mutex poisoned");
            plugins.remove(plugin_id)
        };

        let mut routes = self
            .tool_routes
            .lock()
            .expect("creator runtime tool_routes mutex poisoned");
        let mut ctx_routes = self
            .context_routes
            .lock()
            .expect("creator runtime context_routes mutex poisoned");
        let mut retired = self
            .retired_tools
            .lock()
            .expect("creator runtime retired_tools mutex poisoned");
        let mut removed_tools = Vec::new();
        routes.retain(|tool, owner| {
            if owner == plugin_id {
                retired.insert(tool.clone());
                removed_tools.push(tool.clone());
                false
            } else {
                true
            }
        });
        ctx_routes.retain(|_, owner| owner != plugin_id);
        removed_tools.sort();
        (removed_entry, removed_tools)
    }

    /// Returns the set of currently active user-plugin tool names.
    pub fn active_tools(&self) -> BTreeSet<String> {
        self.tool_routes
            .lock()
            .map(|routes| routes.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns the set of user-plugin tool names that were removed/renamed or unloaded.
    pub fn retired_tools(&self) -> BTreeSet<String> {
        self.retired_tools
            .lock()
            .map(|retired| retired.clone())
            .unwrap_or_default()
    }

    pub(crate) fn allowlist_sync_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.allowlist_sync
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Returns `true` when `tool_name` is currently backed by a loaded user plugin.
    pub fn is_tool_active(&self, tool_name: &str) -> bool {
        self.tool_routes
            .lock()
            .map(|routes| routes.contains_key(tool_name))
            .unwrap_or(false)
    }

    /// Returns the loaded Mutsuki tool descriptor for a dynamically registered user plugin tool.
    pub fn descriptor_for_tool(&self, tool_name: &str) -> Option<AgentToolDescriptor> {
        let plugin_id = self.tool_routes.lock().ok()?.get(tool_name).cloned()?;
        let plugins = self.plugins.lock().ok()?;
        plugins
            .get(&plugin_id)?
            .descriptors
            .iter()
            .find(|desc| desc.name == tool_name)
            .cloned()
    }

    /// Executes a tool of a loaded user plugin. A process that had ended is started again, but a
    /// request that reached it is never repeated, because it may have taken effect.
    pub fn execute_user_tool(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<Value, CreatorError> {
        let plugin_id = {
            let routes = self
                .tool_routes
                .lock()
                .map_err(|_| CreatorError::Runtime("tool_routes mutex poisoned".into()))?;
            routes.get(tool_name).cloned().ok_or_else(|| {
                CreatorError::invalid_input(
                    format!("no loaded user plugin provides tool `{tool_name}`"),
                    "扩展没有这个工具",
                )
            })?
        };
        let client = self.get_plugin_client(&plugin_id)?;
        match client.call_tool(tool_name, arguments.clone()) {
            Err(CreatorError::NotSent(_)) => self
                .respawn_plugin_client(&plugin_id, &client)?
                .call_tool(tool_name, arguments),
            outcome => outcome,
        }
    }

    fn get_plugin_client(&self, plugin_id: &str) -> Result<Arc<ProcessPluginClient>, CreatorError> {
        let plugins = self
            .plugins
            .lock()
            .map_err(|_| CreatorError::Runtime("plugins mutex poisoned".into()))?;
        let entry = plugins.get(plugin_id).ok_or_else(|| {
            CreatorError::Runtime(format!("user plugin `{plugin_id}` is not loaded"))
        })?;
        entry.client.clone().ok_or_else(|| {
            CreatorError::Runtime(format!(
                "user plugin `{plugin_id}` has no runnable process backend"
            ))
        })
    }

    fn respawn_plugin_client(
        &self,
        plugin_id: &str,
        failed: &Arc<ProcessPluginClient>,
    ) -> Result<Arc<ProcessPluginClient>, CreatorError> {
        let plugin = self
            .respawning
            .lock()
            .map_err(|_| CreatorError::Runtime("respawning mutex poisoned".into()))?
            .entry(plugin_id.to_owned())
            .or_default()
            .clone();
        let _guard = plugin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (plugin_dir, entrypoint, old_client) = {
            let plugins = self
                .plugins
                .lock()
                .map_err(|_| CreatorError::Runtime("plugins mutex poisoned".into()))?;
            let entry = plugins.get(plugin_id).ok_or_else(|| {
                CreatorError::Runtime(format!("user plugin `{plugin_id}` is not loaded"))
            })?;
            let entrypoint = entry.entrypoint.clone().ok_or_else(|| {
                CreatorError::Runtime(format!(
                    "user plugin `{plugin_id}` has no entrypoint for respawn"
                ))
            })?;
            (entry.plugin_dir.clone(), entrypoint, entry.client.clone())
        };
        if let Some(old) = old_client {
            // A call that ran next to this one already replaced the process.
            if !Arc::ptr_eq(&old, failed) {
                return Ok(old);
            }
            old.shutdown();
        }
        let fresh = Arc::new(ProcessPluginClient::spawn(
            plugin_id,
            &plugin_dir,
            &entrypoint,
        )?);
        if let Err(err) = fresh.handshake() {
            fresh.shutdown();
            return Err(err);
        }
        let mut plugins = self
            .plugins
            .lock()
            .map_err(|_| CreatorError::Runtime("plugins mutex poisoned".into()))?;
        if let Some(entry) = plugins.get_mut(plugin_id) {
            entry.client = Some(Arc::clone(&fresh));
            Ok(fresh)
        } else {
            drop(plugins);
            fresh.shutdown();
            Err(CreatorError::Runtime(format!(
                "user plugin `{plugin_id}` was unloaded during respawn"
            )))
        }
    }

    /// Returns the list of active context provider IDs declared by loaded user plugins.
    pub fn active_context_providers(&self) -> Vec<String> {
        self.context_routes
            .lock()
            .map(|routes| routes.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Collects context from a loaded user plugin's declared context provider via `context/collect`.
    pub fn collect_user_context(
        &self,
        provider_id: &str,
        input: Value,
        query: Option<&str>,
    ) -> Result<ContextProviderResult, CreatorError> {
        let plugin_id = {
            let routes = self
                .context_routes
                .lock()
                .map_err(|_| CreatorError::Runtime("context_routes mutex poisoned".into()))?;
            routes.get(provider_id).cloned().ok_or_else(|| {
                CreatorError::invalid_input(
                    format!("no loaded user plugin provides context provider `{provider_id}`"),
                    "扩展没有提供这项背景信息",
                )
            })?
        };
        let client = self.get_plugin_client(&plugin_id)?;
        let raw = match client.collect_context(provider_id, input.clone(), query) {
            Ok(val) => val,
            Err(CreatorError::NotSent(_)) => {
                let fresh = self.respawn_plugin_client(&plugin_id, &client)?;
                fresh.collect_context(provider_id, input, query)?
            }
            Err(err) => return Err(err),
        };
        let summary = match &raw {
            Value::String(text) => text.clone(),
            Value::Object(map) => map
                .get("summary")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| raw.to_string()),
            _ => raw.to_string(),
        };
        let estimated_bytes = summary.len() as u64;
        let estimated_tokens = estimated_bytes.div_ceil(4).max(1);
        let priority = raw.get("priority").and_then(Value::as_i64).unwrap_or(0) as i32;
        let required = raw
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(ContextProviderResult {
            provider_id: provider_id.to_owned(),
            summary,
            details: raw
                .get("details")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok()),
            estimated_tokens,
            estimated_bytes,
            priority,
            required,
            placement: ContextInjectionPlacement::Trailing,
        })
    }

    /// Collects context items from all loaded user plugins declaring `context_providers`.
    pub fn collect_all_user_context_items(
        &self,
        source_version: &str,
        input: &Value,
        query: Option<&str>,
    ) -> Vec<ContextItemRef> {
        self.try_collect_all_user_context_items(source_version, input, query, &BTreeSet::new())
            .unwrap_or_default()
    }

    /// Collects context items from loaded user plugins declaring `context_providers` that are not
    /// in `skip_providers`, propagating collection errors and preserving priority.
    pub fn try_collect_all_user_context_items(
        &self,
        source_version: &str,
        input: &Value,
        query: Option<&str>,
        skip_providers: &BTreeSet<String>,
    ) -> Result<Vec<ContextItemRef>, CreatorError> {
        let mut items = Vec::new();
        for provider_id in self.active_context_providers() {
            if skip_providers.contains(&provider_id) {
                continue;
            }
            let res = self.collect_user_context(&provider_id, input.clone(), query)?;
            if res.summary.trim().is_empty() {
                continue;
            }
            let priority = if res.required {
                ContextPriority::Required
            } else if res.priority > 0 {
                ContextPriority::High
            } else if res.priority < 0 {
                ContextPriority::Low
            } else {
                ContextPriority::Normal
            };
            items.push(ContextItemRef {
                item_id: format!("user_plugin:{provider_id}"),
                category: "user_plugin_context".to_owned(),
                summary: res.summary,
                details: res.details,
                priority,
                estimated_tokens: res.estimated_tokens,
                estimated_bytes: res.estimated_bytes,
                provenance: ContextProvenance::new(
                    provider_id.clone(),
                    CONTEXT_SOURCE_PROVIDER,
                    format!("user_plugin:{provider_id}"),
                    source_version,
                ),
                required: res.required,
                placement: ContextInjectionPlacement::Trailing,
            });
        }
        Ok(items)
    }

    /// Only one loads, unloads or deletes a plugin at a time, and the last one counts.
    pub(crate) fn change_lock(&self, plugin_id: &str) -> Arc<Mutex<()>> {
        self.changing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(plugin_id.to_owned())
            .or_default()
            .clone()
    }

    /// What the loaded plugins add to the interface, whether or not the user wants it.
    pub(crate) fn interfaces(&self) -> Vec<LoadedInterface> {
        let Ok(plugins) = self.plugins.lock() else {
            return Vec::new();
        };
        let interface = |plugin: &LoadedUserPlugin| {
            Some(LoadedInterface {
                plugin_id: plugin.plugin_id.clone(),
                name: plugin.name.clone(),
                ui: plugin.interface.clone()?,
            })
        };
        plugins.values().filter_map(interface).collect()
    }

    /// The tools and the interface of a loaded plugin, which may have changed on the disk since.
    pub(crate) fn loaded_contents(&self, plugin_id: &str) -> Option<LoadedContents> {
        let plugins = self.plugins.lock().ok()?;
        let plugin = plugins.get(plugin_id)?;
        let tools = plugin.descriptors.iter().map(|tool| PluginTool {
            name: visible(&tool.name),
            description: visible(&tool.description),
            asks: tool.requires_approval,
        });
        Some((tools.collect(), plugin.interface.clone()))
    }

    /// The plugin that calls of `tool` go to.
    pub fn plugin_of_tool(&self, tool: &str) -> Option<String> {
        self.tool_routes.lock().ok()?.get(tool).cloned()
    }

    /// Whether calls of `tool` go to this plugin, rather than to one loaded later.
    pub(crate) fn has_tool(&self, plugin_id: &str, tool: &str) -> bool {
        self.tool_routes
            .lock()
            .is_ok_and(|routes| routes.get(tool).is_some_and(|owner| owner == plugin_id))
    }

    pub fn loaded_plugins(&self) -> Vec<LoadedPluginSnapshot> {
        let Ok(plugins) = self.plugins.lock() else {
            return Vec::new();
        };
        plugins
            .values()
            .map(|p| LoadedPluginSnapshot {
                plugin_id: p.plugin_id.clone(),
                version: p.version.clone(),
                generation: p.generation,
                scope_id: p.scope_id.clone(),
                tools: p.descriptors.iter().map(|d| d.name.clone()).collect(),
                context_providers: p.context_providers.clone(),
                live_process: p.client.is_some(),
            })
            .collect()
    }

    pub fn shutdown_all(&self) {
        let mut removed = Vec::new();
        if let Ok(mut plugins) = self.plugins.lock() {
            for (_, entry) in std::mem::take(&mut *plugins) {
                for desc in &entry.descriptors {
                    removed.push(desc.name.clone());
                }
                if let Some(client) = entry.client {
                    client.shutdown();
                }
            }
        }
        if let Ok(mut routes) = self.tool_routes.lock() {
            for (tool, _) in std::mem::take(&mut *routes) {
                removed.push(tool);
            }
        }
        if let Ok(mut ctx_routes) = self.context_routes.lock() {
            ctx_routes.clear();
        }
        if let Ok(mut retired) = self.retired_tools.lock() {
            for tool in removed {
                retired.insert(tool);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn shutdown_plugin_process_for_test(&self, plugin_id: &str) {
        if let Ok(plugins) = self.plugins.lock()
            && let Some(entry) = plugins.get(plugin_id)
            && let Some(client) = &entry.client
        {
            client.shutdown();
        }
    }
}

impl Drop for CreatorPluginRuntime {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

/// Builds the Mutsuki `PluginBuilder` hosting [`CreatorPluginRunner`] for dynamically loaded user tools
/// plus any statically declared user-plugin `context_providers`.
pub fn user_plugins_plugin(runtime: Arc<CreatorPluginRuntime>) -> PluginBuilder {
    user_plugins_plugin_with_context_providers(runtime, &[])
}

/// Builds the Mutsuki `PluginBuilder` hosting [`CreatorPluginRunner`] plus direct
/// `AgentContextProviderCollectProtocol` runners for declared user-plugin context provider IDs.
pub fn user_plugins_plugin_with_context_providers(
    runtime: Arc<CreatorPluginRuntime>,
    context_provider_ids: &[String],
) -> PluginBuilder {
    let mut builder = PluginBuilder::new(USER_PLUGINS_HOST_PLUGIN_ID)
        .protocol::<UserPluginToolProtocol>()
        .runner(Box::new(CreatorPluginRunner::new(Arc::clone(&runtime))));
    if !context_provider_ids.is_empty() {
        builder = builder.protocol::<AgentContextProviderCollectProtocol>();
        let mut seen = BTreeSet::new();
        for provider_id in context_provider_ids {
            let trimmed = provider_id.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                builder = builder.runner(Box::new(UserPluginContextRunner::new(
                    trimmed.to_owned(),
                    Arc::clone(&runtime),
                )));
            }
        }
    }
    builder
}

/// Mutsuki [`Runner`] handling `AgentContextProviderCollectProtocol` for a user plugin context provider.
pub struct UserPluginContextRunner {
    descriptor: RunnerDescriptor,
    provider_id: String,
    runtime: Arc<CreatorPluginRuntime>,
}

impl UserPluginContextRunner {
    pub fn new(provider_id: String, runtime: Arc<CreatorPluginRuntime>) -> Self {
        let descriptor = orchestration_runner(provider_id.clone(), USER_PLUGINS_HOST_PLUGIN_ID)
            .accepts::<AgentContextProviderCollectProtocol>()
            .build();
        Self {
            descriptor,
            provider_id,
            runtime,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL {
            return Err(unsupported_protocol(USER_PLUGINS_HOST_PLUGIN_ID, task));
        }
        let request: ContextProviderRequest = task_payload(USER_PLUGINS_HOST_PLUGIN_ID, task)?;
        if request.provider_id != self.provider_id {
            return Err(runtime_failure(
                USER_PLUGINS_HOST_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(format!(
                    "user plugin context runner `{}` cannot serve `{}`",
                    self.provider_id, request.provider_id
                )),
            ));
        }
        let output = self
            .runtime
            .collect_user_context(
                &request.provider_id,
                request.input,
                request.query.as_deref(),
            )
            .map_err(|err| {
                runtime_failure(
                    USER_PLUGINS_HOST_PLUGIN_ID,
                    &task.task_id,
                    AgentError::provider_unavailable(err.to_string()),
                )
            })?;
        let encoded = serde_json::to_value(&output).map_err(|err| {
            runtime_failure(
                USER_PLUGINS_HOST_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(err.to_string()),
            )
        })?;
        let mut result = RunnerResult::completed(task.task_id.clone());
        result.output = Some(encoded.clone());
        result.events.push(DomainEvent {
            event_id: format!("{}:{}", task.task_id, self.provider_id),
            kind: "lilia.creator.user_plugin.context_collected".into(),
            payload: encoded,
        });
        Ok(result)
    }
}

impl Runner for UserPluginContextRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

/// Mutsuki [`Runner`] executing dynamically loaded user plugin tools via [`CreatorPluginRuntime`].
#[derive(Clone)]
pub struct CreatorPluginRunner {
    descriptor: RunnerDescriptor,
    runtime: Arc<CreatorPluginRuntime>,
}

impl CreatorPluginRunner {
    pub fn new(runtime: Arc<CreatorPluginRuntime>) -> Self {
        let descriptor = orchestration_runner(USER_PLUGIN_RUNNER_ID, USER_PLUGINS_HOST_PLUGIN_ID)
            .accepts::<UserPluginToolProtocol>()
            .build();
        Self {
            descriptor,
            runtime,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != USER_PLUGIN_TOOL_PROTOCOL {
            return Err(unsupported_protocol(USER_PLUGINS_HOST_PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(USER_PLUGINS_HOST_PLUGIN_ID, task)?;
        let descriptor = self
            .runtime
            .descriptor_for_tool(&request.name)
            .ok_or_else(|| {
                runtime_failure(
                    USER_PLUGINS_HOST_PLUGIN_ID,
                    &task.task_id,
                    AgentError::not_found(format!(
                        "no loaded user plugin provides tool `{}`",
                        request.name
                    )),
                )
            })?;
        validate_user_tool_authorization(&descriptor, &request)
            .map_err(|err| runtime_failure(USER_PLUGINS_HOST_PLUGIN_ID, &task.task_id, err))?;
        let output = self
            .runtime
            .execute_user_tool(&request.name, request.input)
            .map_err(|err| {
                runtime_failure(
                    USER_PLUGINS_HOST_PLUGIN_ID,
                    &task.task_id,
                    AgentError::new(err.code(), err.to_string()),
                )
            })?;
        result_event(
            task.task_id.clone(),
            "lilia.creator.user_plugin.executed",
            output,
        )
    }
}

fn validate_user_tool_authorization(
    descriptor: &AgentToolDescriptor,
    execution: &AgentToolExecuteRequest,
) -> AgentResult<()> {
    let mutates_state = matches!(
        descriptor.side_effect,
        ToolSideEffect::WorkspaceWrite | ToolSideEffect::ExternalWrite
    );
    if !descriptor.requires_approval && !mutates_state {
        return Ok(());
    }
    if execution.permission_mode == AgentPermissionMode::ReadOnly {
        return Err(AgentError::new(
            "agent.permission.read_only",
            format!(
                "user plugin tool `{}` is blocked by read-only policy",
                execution.name
            ),
        ));
    }
    let approval = execution.approval.as_ref().ok_or_else(|| {
        AgentError::new(
            "agent.approval_required",
            format!(
                "user plugin tool `{}` requires explicit approval",
                execution.name
            ),
        )
    })?;
    let req = &approval.request;
    let dec = &approval.decision;
    if dec.decision != PermissionDecisionKind::Approved {
        return Err(AgentError::new(
            "agent.permission.denied",
            format!(
                "user plugin tool `{}` approval decision is `{:?}`, expected Approved",
                execution.name, dec.decision
            ),
        ));
    }
    if req.session_id.trim().is_empty() || req.action_id.trim().is_empty() {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval request must specify non-empty session_id and action_id",
        ));
    }
    if req.tool != execution.name || req.side_effect != descriptor.side_effect {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            format!(
                "approval request does not match tool `{}` and side effect `{:?}`",
                execution.name, descriptor.side_effect
            ),
        ));
    }
    let Some(call_id) = execution.call_id.as_deref() else {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "tool call_id is required to bind approval decision",
        ));
    };
    if call_id.trim().is_empty() || req.action_id != call_id {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval action_id does not match tool call_id",
        ));
    }
    if let Some(session_id) = execution.session_id.as_deref()
        && (session_id.trim().is_empty() || req.session_id != session_id)
    {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval session_id does not match tool session_id",
        ));
    }
    if dec.session_id != req.session_id
        || dec.turn_id != req.turn_id
        || dec.action_id != req.action_id
        || dec.version != req.version
    {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval decision must bind session, turn, action, and version",
        ));
    }
    Ok(())
}

impl Runner for CreatorPluginRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

fn resolve_entrypoint_command(plugin_dir: &Path, command: &str) -> String {
    let trimmed = command.trim();
    if trimmed.starts_with("./") || trimmed.starts_with(".\\") {
        let rel = trimmed.trim_start_matches("./").trim_start_matches(".\\");
        return plugin_dir.join(rel).to_string_lossy().into_owned();
    }
    let candidate = plugin_dir.join(trimmed);
    if candidate.is_file() {
        return candidate.to_string_lossy().into_owned();
    }
    trimmed.to_owned()
}

fn resolve_entrypoint_arg(plugin_dir: &Path, arg: &str) -> String {
    if let Some(rel) = arg.strip_prefix("./").or_else(|| arg.strip_prefix(".\\")) {
        let joined: PathBuf = plugin_dir.join(rel);
        return joined.to_string_lossy().into_owned();
    }
    arg.to_owned()
}

/// The environment of LiliaCode without its keys.
pub(crate) fn filtered_plugin_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (k, v) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if k.is_empty()
            || k.contains('=')
            || SECRET_SUBSTRINGS.iter().any(|s| upper.contains(s))
            || SECRET_PREFIXES.iter().any(|p| upper.starts_with(p))
        {
            continue;
        }
        env.insert(k, v);
    }
    env
}
