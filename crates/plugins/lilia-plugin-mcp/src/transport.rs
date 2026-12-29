use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lilia_platform::process_tree::ProcessTreeGuard;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use url::Url;

use crate::address;
use crate::callers::Callers;
use crate::config::{
    KeyringCredentialResolver, McpCredentialResolver, McpOAuthConfig, expand_env_vars, moved,
    resolve_oauth_token_set, same_origin, same_service,
};
use crate::error::McpError;
use crate::protocol::{JSONRPC_VERSION, JsonRpcRequest, JsonRpcResponse, McpElicitationRequest};

const STDERR_BUFFER_LIMIT: usize = 16 * 1024;
const SHUTDOWN_GRACE_MS: u64 = 300;
const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";

const SECRET_SUBSTRINGS: &[&str] = &["API_KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL"];
const SECRET_PREFIXES: &[&str] = &[
    "AWS_",
    "OPENAI_",
    "ANTHROPIC_",
    "DEEPSEEK_",
    "GH_",
    "GITHUB_",
];

const MAX_ELICITATION_QUEUE: usize = 256;

/// Callback invoked when a server emits `notifications/tools/list_changed`.
pub type ToolsChangedCallback = Arc<dyn Fn() + Send + Sync>;
/// Callback invoked when a server sends an `elicitation/create` request.
pub type ElicitationCallback = Arc<dyn Fn(McpElicitationRequest) + Send + Sync>;

#[derive(Default)]
struct McpEventHub {
    server_name: Mutex<Option<String>>,
    tools_list_changed: AtomicBool,
    tools_changed_cb: Mutex<Option<ToolsChangedCallback>>,
    elicitations: Mutex<VecDeque<McpElicitationRequest>>,
    elicitation_cb: Mutex<Option<ElicitationCallback>>,
    callers: Callers,
}

impl McpEventHub {
    fn new(server_name: Option<String>) -> Self {
        Self {
            server_name: Mutex::new(server_name),
            tools_list_changed: AtomicBool::new(false),
            tools_changed_cb: Mutex::new(None),
            elicitations: Mutex::new(VecDeque::new()),
            elicitation_cb: Mutex::new(None),
            callers: Callers::default(),
        }
    }

    fn handle_incoming_line(&self, trimmed: &str) -> Option<JsonRpcResponse> {
        let val: Value = serde_json::from_str(trimmed).ok()?;
        if let Some(method) = val.get("method").and_then(Value::as_str) {
            if matches!(
                method,
                "notifications/tools/list_changed"
                    | "notifications/resources/list_changed"
                    | "notifications/prompts/list_changed"
            ) {
                self.tools_list_changed.store(true, Ordering::Release);
                let cb = self.tools_changed_cb.lock().ok().and_then(|g| g.clone());
                if let Some(callback) = cb {
                    callback();
                }
            } else if method == "elicitation/create" {
                let params = val.get("params").cloned().unwrap_or(Value::Null);
                let server_name = self.server_name.lock().ok().and_then(|g| g.clone());
                let req = McpElicitationRequest {
                    directory: None,
                    sessions: self.callers.of_message(),
                    id: val.get("id").cloned().unwrap_or(Value::Null),
                    server_name,
                    message: params
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    requested_schema: params.get("requestedSchema").cloned(),
                    params,
                };
                if let Ok(mut queue) = self.elicitations.lock() {
                    if queue.len() >= MAX_ELICITATION_QUEUE {
                        queue.pop_front();
                    }
                    queue.push_back(req.clone());
                }
                let cb = self.elicitation_cb.lock().ok().and_then(|g| g.clone());
                if let Some(callback) = cb {
                    callback(req);
                }
            }
            return None;
        }
        serde_json::from_value::<JsonRpcResponse>(val).ok()
    }

    fn take_tools_list_changed(&self) -> bool {
        self.tools_list_changed.swap(false, Ordering::AcqRel)
    }

    fn set_tools_changed_callback(&self, cb: ToolsChangedCallback) {
        if let Ok(mut guard) = self.tools_changed_cb.lock() {
            *guard = Some(cb);
        }
    }

    fn drain_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.elicitations
            .lock()
            .ok()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }

    fn pending_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.elicitations
            .lock()
            .ok()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn take_elicitation(&self, id: &Value) -> Option<McpElicitationRequest> {
        let mut queue = self.elicitations.lock().ok()?;
        let index = queue.iter().position(|req| &req.id == id)?;
        queue.remove(index)
    }

    fn return_elicitation(&self, request: McpElicitationRequest) {
        if let Ok(mut queue) = self.elicitations.lock() {
            queue.push_front(request);
        }
    }

    fn set_elicitation_callback(&self, cb: ElicitationCallback) {
        if let Ok(mut guard) = self.elicitation_cb.lock() {
            *guard = Some(cb);
        }
    }
}

/// Abstract JSON-RPC 2.0 transport used by [`crate::client::McpClient`].
pub trait McpTransport: Send + Sync {
    fn send_request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, McpError>;

    fn send_notification(&self, method: &str, params: Option<Value>) -> Result<(), McpError>;

    fn send_response(&self, _id: Value, _result: Value) -> Result<(), McpError> {
        Err(McpError::Transport(
            "JSON-RPC response sending is not supported by this transport".into(),
        ))
    }

    fn stderr_tail(&self, _max_lines: usize) -> Vec<String> {
        Vec::new()
    }

    fn take_tools_list_changed(&self) -> bool {
        false
    }

    fn set_tools_changed_callback(&self, _cb: ToolsChangedCallback) {}

    fn drain_elicitations(&self) -> Vec<McpElicitationRequest> {
        Vec::new()
    }

    fn pending_elicitations(&self) -> Vec<McpElicitationRequest> {
        Vec::new()
    }

    fn take_elicitation(&self, _id: &Value) -> Option<McpElicitationRequest> {
        None
    }

    fn return_elicitation(&self, _request: McpElicitationRequest) {}

    fn set_elicitation_callback(&self, _cb: ElicitationCallback) {}

    fn is_closed(&self) -> bool {
        false
    }

    fn shutdown(&self) -> Result<(), McpError>;
}

/// Filters host environment variables, stripping secret keys before merging explicit server overrides.
pub fn filtered_stdio_environment(
    overrides: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (key, value) in std::env::vars() {
        if key.is_empty() || key.contains('=') || is_secret_env_key(&key) {
            continue;
        }
        env.insert(key, value);
    }
    for (key, value) in overrides {
        if !key.is_empty() && !key.contains('=') {
            env.insert(key.clone(), value.clone());
        }
    }
    env
}

fn is_secret_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SECRET_SUBSTRINGS.iter().any(|s| upper.contains(s))
        || SECRET_PREFIXES.iter().any(|p| upper.starts_with(p))
}

type PendingMap = HashMap<u64, mpsc::Sender<Result<JsonRpcResponse, McpError>>>;

/// Real newline-delimited JSON-RPC 2.0 transport over a spawned child process's stdin/stdout.
pub struct StdioTransport {
    next_id: AtomicU64,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    tree_guard: Mutex<Option<ProcessTreeGuard>>,
    pending: Arc<Mutex<PendingMap>>,
    stderr_buf: Arc<Mutex<String>>,
    closed: Arc<AtomicBool>,
    events: Arc<McpEventHub>,
}

impl StdioTransport {
    pub fn spawn(
        command: &str,
        args: &[String],
        env_overrides: &BTreeMap<String, String>,
        cwd: Option<&Path>,
    ) -> Result<Self, McpError> {
        Self::spawn_named(None, command, args, env_overrides, cwd)
    }

    pub fn spawn_named(
        server_name: Option<String>,
        command: &str,
        args: &[String],
        env_overrides: &BTreeMap<String, String>,
        cwd: Option<&Path>,
    ) -> Result<Self, McpError> {
        Self::spawn_named_with_credentials(
            server_name,
            command,
            args,
            env_overrides,
            cwd,
            &KeyringCredentialResolver,
        )
    }

    pub fn spawn_named_with_credentials(
        server_name: Option<String>,
        command: &str,
        args: &[String],
        env_overrides: &BTreeMap<String, String>,
        cwd: Option<&Path>,
        credentials: &dyn McpCredentialResolver,
    ) -> Result<Self, McpError> {
        let expanded_command = expand_runtime_template(command, credentials)?;
        let expanded_args = args
            .iter()
            .map(|a| expand_runtime_template(a, credentials))
            .collect::<Result<Vec<_>, _>>()?;
        let mut expanded_overrides = BTreeMap::new();
        for (k, v) in env_overrides {
            expanded_overrides.insert(k.clone(), expand_runtime_template(v, credentials)?);
        }

        let env = filtered_stdio_environment(&expanded_overrides);
        let mut cmd = build_stdio_command(&expanded_command, &expanded_args, cwd, &env);
        ProcessTreeGuard::configure_command(&mut cmd, true);
        cmd.env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd {
            // cmd.exe refuses to start in a verbatim path.
            #[cfg(windows)]
            cmd.current_dir(clean_windows_cmd_path(dir));
            #[cfg(not(windows))]
            cmd.current_dir(dir);
        }

        let mut child = cmd.spawn().map_err(|err| {
            McpError::Transport(format!(
                "failed to spawn MCP command `{expanded_command}`: {err}"
            ))
        })?;
        let tree_guard = ProcessTreeGuard::attach(&child);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Transport("failed to capture MCP child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Transport("failed to capture MCP child stdout".into()))?;
        let stderr = child.stderr.take();

        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let events = Arc::new(McpEventHub::new(server_name));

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
                                    let safe = floor_char_boundary(&guard, drain_to);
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
            let stderr_ref = Arc::clone(&stderr_buf);
            let closed_ref = Arc::clone(&closed);
            let events_ref = Arc::clone(&events);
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
                            let Some(response) = events_ref.handle_incoming_line(trimmed) else {
                                continue;
                            };
                            let Some(id) = response.id.as_ref().and_then(Value::as_u64) else {
                                continue;
                            };
                            let sender =
                                pending_ref.lock().ok().and_then(|mut map| map.remove(&id));
                            if let Some(tx) = sender {
                                let _ = tx.send(Ok(response));
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                closed_ref.store(true, Ordering::Release);
                let stderr_snapshot = stderr_ref
                    .lock()
                    .map(|g| g.trim().to_owned())
                    .unwrap_or_default();
                if let Ok(mut map) = pending_ref.lock() {
                    for (_, tx) in map.drain() {
                        let _ = tx.send(Err(McpError::ProcessExited {
                            code: None,
                            stderr: stderr_snapshot.clone(),
                        }));
                    }
                }
            });
        }

        Ok(Self {
            next_id: AtomicU64::new(1),
            stdin: Mutex::new(Some(stdin)),
            child: Mutex::new(Some(child)),
            tree_guard: Mutex::new(Some(tree_guard)),
            pending,
            stderr_buf,
            closed,
            events,
        })
    }

    fn write_json_line(&self, payload: &impl serde::Serialize) -> Result<(), McpError> {
        let mut encoded = serde_json::to_string(payload)?;
        encoded.push('\n');
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| McpError::Transport("MCP stdin mutex poisoned".into()))?;
        let Some(stdin) = guard.as_mut() else {
            self.closed.store(true, Ordering::Release);
            return Err(McpError::ProcessExited {
                code: None,
                stderr: self.stderr_snapshot(),
            });
        };
        if let Err(err) = stdin
            .write_all(encoded.as_bytes())
            .and_then(|()| stdin.flush())
        {
            if matches!(
                err.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::NotConnected
            ) || self.closed.load(Ordering::Acquire)
            {
                self.closed.store(true, Ordering::Release);
                return Err(McpError::ProcessExited {
                    code: None,
                    stderr: self.stderr_snapshot(),
                });
            }
            return Err(McpError::Transport(format!(
                "failed writing JSON-RPC to MCP stdin: {err}"
            )));
        }
        Ok(())
    }

    fn write_message(&self, request: &JsonRpcRequest) -> Result<(), McpError> {
        self.write_json_line(request)
    }

    fn stderr_snapshot(&self) -> String {
        self.stderr_buf
            .lock()
            .map(|g| g.trim().to_owned())
            .unwrap_or_default()
    }
}

impl McpTransport for StdioTransport {
    fn send_request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(McpError::ProcessExited {
                code: None,
                stderr: self.stderr_snapshot(),
            });
        }
        let _waiting = self.events.callers.enter();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| McpError::Transport("MCP pending map poisoned".into()))?;
            map.insert(id, tx);
        }

        let rpc = JsonRpcRequest::request(id, method, params);
        if let Err(err) = self.write_message(&rpc) {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(err);
        }

        match rx.recv_timeout(timeout) {
            Ok(Ok(response)) => unwrap_jsonrpc_response(response),
            Ok(Err(err)) => Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                Err(McpError::Timeout {
                    operation: method.to_owned(),
                    timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(McpError::ProcessExited {
                code: None,
                stderr: self.stderr_snapshot(),
            }),
        }
    }

    fn send_notification(&self, method: &str, params: Option<Value>) -> Result<(), McpError> {
        let rpc = JsonRpcRequest::notification(method, params);
        self.write_message(&rpc)
    }

    fn send_response(&self, id: Value, result: Value) -> Result<(), McpError> {
        let response = serde_json::json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "result": result,
        });
        self.write_json_line(&response)
    }

    fn stderr_tail(&self, max_lines: usize) -> Vec<String> {
        if max_lines == 0 {
            return Vec::new();
        }
        let Ok(guard) = self.stderr_buf.lock() else {
            return Vec::new();
        };
        let mut lines: Vec<String> = guard
            .lines()
            .map(|l| l.trim_end_matches('\r').to_owned())
            .filter(|l| !l.trim().is_empty())
            .collect();
        if lines.len() > max_lines {
            lines.drain(..lines.len() - max_lines);
        }
        lines
    }

    fn take_tools_list_changed(&self) -> bool {
        self.events.take_tools_list_changed()
    }

    fn set_tools_changed_callback(&self, cb: ToolsChangedCallback) {
        self.events.set_tools_changed_callback(cb);
    }

    fn drain_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.events.drain_elicitations()
    }

    fn pending_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.events.pending_elicitations()
    }

    fn take_elicitation(&self, id: &Value) -> Option<McpElicitationRequest> {
        self.events.take_elicitation(id)
    }

    fn return_elicitation(&self, request: McpElicitationRequest) {
        self.events.return_elicitation(request);
    }

    fn set_elicitation_callback(&self, cb: ElicitationCallback) {
        self.events.set_elicitation_callback(cb);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn shutdown(&self) -> Result<(), McpError> {
        self.closed.store(true, Ordering::Release);
        // A server that no longer reads blocks whoever writes, and would never notice the end.
        let grace = match self.stdin.try_lock() {
            Ok(mut stdin) => {
                stdin.take();
                Duration::from_millis(SHUTDOWN_GRACE_MS)
            }
            Err(_) => Duration::ZERO,
        };
        if let Ok(mut child_guard) = self.child.lock()
            && let Some(mut child) = child_guard.take()
        {
            let deadline = Instant::now() + grace;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Ok(mut guard) = self.tree_guard.lock()
            && let Some(mut tree_guard) = guard.take()
        {
            tree_guard.terminate();
        }
        Ok(())
    }
}

fn build_stdio_command(
    command: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Command {
    #[cfg(windows)]
    {
        if let Some(shim) = resolve_windows_cmd_shim(command, cwd, env) {
            let comspec = env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("COMSPEC"))
                .map(|(_, v)| v.as_str())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("cmd.exe");
            let mut cmd = Command::new(comspec);
            cmd.arg("/C").arg(shim).args(args);
            return cmd;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (cwd, env);
    }
    let mut cmd = Command::new(command);
    cmd.args(args);
    cmd
}

#[cfg(windows)]
fn clean_windows_cmd_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.into_owned()
    };
    stripped.replace('/', "\\")
}

#[cfg(windows)]
fn resolve_windows_cmd_shim(
    command: &str,
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    let cmd_path = Path::new(command);
    if cmd_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        return Some(clean_windows_cmd_path(cmd_path));
    }
    if cmd_path.extension().is_some() {
        return None;
    }
    if cmd_path.components().count() > 1 {
        let base = if cmd_path.is_absolute() {
            cmd_path.to_path_buf()
        } else if let Some(dir) = cwd {
            dir.join(cmd_path)
        } else {
            cmd_path.to_path_buf()
        };
        for ext in ["exe", "com", "cmd", "bat"] {
            let mut candidate = base.as_os_str().to_os_string();
            candidate.push(".");
            candidate.push(ext);
            let candidate_path = PathBuf::from(candidate);
            if candidate_path.is_file() {
                if ext == "cmd" || ext == "bat" {
                    return Some(clean_windows_cmd_path(&candidate_path));
                }
                return None;
            }
        }
        return None;
    }
    let path_os = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| std::ffi::OsString::from(v))
        .or_else(|| std::env::var_os("PATH"))?;
    for dir in std::env::split_paths(&path_os) {
        for ext in ["exe", "com", "cmd", "bat"] {
            let candidate = dir.join(format!("{command}.{ext}"));
            if candidate.is_file() {
                if ext == "cmd" || ext == "bat" {
                    return Some(clean_windows_cmd_path(&candidate));
                }
                return None;
            }
        }
    }
    None
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Real Streamable HTTP / SSE MCP transport (POST JSON-RPC + JSON or `text/event-stream` parsing,
/// with legacy `GET /sse` + `event: endpoint` + `POST` fallback).
pub struct StreamableHttpTransport {
    endpoint: String,
    headers: BTreeMap<String, String>,
    auth_credential_key: Option<String>,
    auth_header: String,
    auth_scheme: String,
    oauth: Option<McpOAuthConfig>,
    oauth_refresh_lock: Mutex<()>,
    credentials: Arc<dyn McpCredentialResolver>,
    legacy_sse: bool,
    legacy_state: Mutex<Option<LegacySseSession>>,
    sse_listen_started: AtomicBool,
    sse_closed: Arc<AtomicBool>,
    session_id: Mutex<Option<String>>,
    next_id: AtomicU64,
    events: Arc<McpEventHub>,
}

#[derive(Clone)]
struct LegacySseSession {
    post_endpoint: String,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<JsonRpcResponse>>>>,
    closed: Arc<AtomicBool>,
}

impl StreamableHttpTransport {
    pub fn new(
        endpoint: String,
        headers: BTreeMap<String, String>,
        auth_credential_key: Option<String>,
        auth_header: Option<String>,
        auth_scheme: Option<String>,
        credentials: Arc<dyn McpCredentialResolver>,
    ) -> Self {
        Self {
            endpoint,
            headers,
            auth_credential_key,
            auth_header: auth_header.unwrap_or_else(|| "Authorization".to_owned()),
            auth_scheme: auth_scheme.unwrap_or_else(|| "Bearer".to_owned()),
            oauth: None,
            oauth_refresh_lock: Mutex::new(()),
            credentials,
            legacy_sse: false,
            legacy_state: Mutex::new(None),
            sse_listen_started: AtomicBool::new(false),
            sse_closed: Arc::new(AtomicBool::new(false)),
            session_id: Mutex::new(None),
            next_id: AtomicU64::new(1),
            events: Arc::new(McpEventHub::new(None)),
        }
    }

    fn effective_endpoint(&self) -> Result<String, McpError> {
        let endpoint = expand_runtime_template(&self.endpoint, self.credentials.as_ref())?;
        address::check(&endpoint)?;
        Ok(endpoint)
    }

    pub fn with_legacy_sse(mut self, legacy_sse: bool) -> Self {
        self.legacy_sse = legacy_sse;
        self
    }

    pub fn with_server_name(self, server_name: impl Into<String>) -> Self {
        if let Ok(mut guard) = self.events.server_name.lock() {
            *guard = Some(server_name.into());
        }
        self
    }

    pub fn with_oauth(mut self, oauth: Option<McpOAuthConfig>) -> Self {
        self.oauth = oauth;
        self
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().ok().and_then(|guard| guard.clone())
    }

    fn clear_session(&self) {
        if let Ok(mut guard) = self.session_id.lock() {
            *guard = None;
        }
        self.sse_closed.store(true, Ordering::Release);
        if let Ok(mut legacy) = self.legacy_state.lock()
            && let Some(session) = legacy.take()
        {
            session.closed.store(true, Ordering::Release);
        }
    }

    fn maybe_start_streamable_sse_listener(&self, endpoint: &str) {
        if self.sse_closed.load(Ordering::Acquire)
            || self
                .sse_listen_started
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return;
        }
        let Ok(mut headers) = self.build_headers() else {
            return;
        };
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        let builder = self.client_builder();
        let endpoint_owned = endpoint.to_owned();
        let closed = Arc::clone(&self.sse_closed);
        let events = Arc::clone(&self.events);
        let _ = std::thread::Builder::new()
            .name("mcp-streamable-sse".to_owned())
            .spawn(move || {
                let Ok(client) = builder.connect_timeout(Duration::from_secs(10)).build() else {
                    return;
                };
                let Ok(resp) = client.get(&endpoint_owned).headers(headers).send() else {
                    return;
                };
                let status = resp.status();
                let is_sse = resp
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
                if !status.is_success() || !is_sse {
                    return;
                }
                let mut reader = BufReader::new(resp);
                let mut raw_line = String::new();
                let mut data_lines: Vec<String> = Vec::new();
                loop {
                    if closed.load(Ordering::Acquire) {
                        break;
                    }
                    raw_line.clear();
                    let read_bytes = match reader.read_line(&mut raw_line) {
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    let line = raw_line.trim_end_matches(&['\r', '\n'][..]);
                    if read_bytes == 0 || line.is_empty() {
                        if !data_lines.is_empty() {
                            let payload = data_lines.join("\n");
                            data_lines.clear();
                            let trimmed = payload.trim();
                            if !trimmed.is_empty() && trimmed != "[DONE]" {
                                let _ = events.handle_incoming_line(trimmed);
                            }
                        }
                        if read_bytes == 0 {
                            break;
                        }
                        continue;
                    }
                    if line.starts_with(':') {
                        continue;
                    }
                    if let Some(rest) = line.strip_prefix("data:") {
                        data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                    }
                }
            });
    }

    fn active_legacy_session(&self) -> Option<LegacySseSession> {
        self.legacy_state.lock().ok().and_then(|guard| {
            guard
                .as_ref()
                .filter(|s| !s.closed.load(Ordering::Acquire))
                .cloned()
        })
    }

    fn ensure_legacy_sse_connected(&self, timeout: Duration) -> Result<LegacySseSession, McpError> {
        if let Some(existing) = self.active_legacy_session() {
            return Ok(existing);
        }
        let endpoint = self.effective_endpoint()?;
        let mut headers = self.build_headers()?;
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        let client = self
            .client_builder()
            .connect_timeout(timeout)
            .build()
            .map_err(|err| {
                McpError::Transport(format!("failed to build SSE HTTP client: {err}"))
            })?;
        let response = client
            .get(&endpoint)
            .headers(headers)
            .send()
            .map_err(|err| {
                request_error(&err, || format!("HTTP GET `{endpoint}` failed: {err}"))
            })?;
        let answered_by = response.url().clone();
        self.capture_session_header(response.headers());
        let status = response.status();
        if !status.is_success() {
            let body = response.text().unwrap_or_default();
            return Err(McpError::Transport(format!(
                "MCP legacy SSE GET `{endpoint}` returned status {}: {}",
                status.as_u16(),
                truncate_for_error(&body, 300)
            )));
        }

        let base_url = Url::parse(&endpoint).map_err(|err| {
            McpError::InvalidConfig(format!("invalid MCP SSE URL `{endpoint}`: {err}"))
        })?;
        let base_url = if same_service(&base_url, &answered_by) {
            answered_by
        } else {
            base_url
        };
        let pending: Arc<Mutex<HashMap<u64, mpsc::Sender<JsonRpcResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (endpoint_tx, endpoint_rx) = mpsc::channel::<Result<String, McpError>>();

        let reader_pending = Arc::clone(&pending);
        let reader_closed = Arc::clone(&closed);
        let reader_events = Arc::clone(&self.events);
        std::thread::spawn(move || {
            let mut buf_reader = BufReader::new(response);
            let mut raw_line = String::new();
            let mut event_name = String::new();
            let mut data_lines: Vec<String> = Vec::new();
            let mut endpoint_sent = false;

            loop {
                if reader_closed.load(Ordering::Acquire) {
                    break;
                }
                raw_line.clear();
                let read_bytes = match buf_reader.read_line(&mut raw_line) {
                    Ok(n) => n,
                    Err(err) => {
                        if !endpoint_sent {
                            let _ = endpoint_tx.send(Err(McpError::Transport(format!(
                                "failed reading legacy SSE stream: {err}"
                            ))));
                        }
                        break;
                    }
                };
                let line = raw_line.trim_end_matches(['\r', '\n']);
                if read_bytes == 0 || line.is_empty() {
                    if !data_lines.is_empty() {
                        let payload = data_lines.join("\n");
                        data_lines.clear();
                        let trimmed = payload.trim();
                        if event_name == "endpoint" && !endpoint_sent {
                            endpoint_sent = true;
                            match base_url.join(trimmed) {
                                Ok(resolved) if !same_service(&base_url, &resolved) => {
                                    let address = lilia_storage::visible(resolved.as_str());
                                    let _ =
                                        endpoint_tx.send(Err(McpError::EndpointElsewhere(address)));
                                }
                                Ok(resolved) => {
                                    let _ = endpoint_tx.send(Ok(resolved.into()));
                                }
                                Err(err) => {
                                    let _ = endpoint_tx.send(Err(McpError::Protocol(format!(
                                        "invalid SSE endpoint URI `{trimmed}`: {err}"
                                    ))));
                                }
                            }
                        } else if !trimmed.is_empty()
                            && trimmed != "[DONE]"
                            && let Some(resp) = reader_events.handle_incoming_line(trimmed)
                            && let Some(id) = resp.id.as_ref().and_then(Value::as_u64)
                            && let Ok(mut map) = reader_pending.lock()
                            && let Some(tx) = map.remove(&id)
                        {
                            let _ = tx.send(resp);
                        }
                    }
                    event_name.clear();
                    if read_bytes == 0 {
                        break;
                    }
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    event_name = rest.trim().to_owned();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                }
            }
            reader_closed.store(true, Ordering::Release);
            if !endpoint_sent {
                let _ = endpoint_tx.send(Err(McpError::Protocol(
                    "legacy SSE stream closed before sending `endpoint` event".to_owned(),
                )));
            }
        });

        let post_endpoint = endpoint_rx.recv_timeout(timeout).map_err(|_| {
            closed.store(true, Ordering::Release);
            McpError::Timeout {
                operation: "sse/endpoint".to_owned(),
                timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            }
        })??;

        let session = LegacySseSession {
            post_endpoint,
            pending,
            closed,
        };
        if let Ok(mut guard) = self.legacy_state.lock() {
            *guard = Some(session.clone());
        }
        Ok(session)
    }

    fn send_via_legacy_sse(
        &self,
        id: u64,
        rpc: &JsonRpcRequest,
        timeout: Duration,
        method: &str,
    ) -> Result<Value, McpError> {
        let session = self.ensure_legacy_sse_connected(timeout)?;
        let (tx, rx) = mpsc::channel();
        if let Ok(mut map) = session.pending.lock() {
            map.insert(id, tx);
        }
        let headers = self.build_headers()?;
        let client = self.client_with_timeout(timeout)?;
        let response = client
            .post(&session.post_endpoint)
            .headers(headers)
            .json(rpc)
            .send()
            .map_err(|err| {
                if let Ok(mut map) = session.pending.lock() {
                    map.remove(&id);
                }
                if err.is_timeout() {
                    McpError::Timeout {
                        operation: method.to_owned(),
                        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    }
                } else {
                    request_error(&err, || {
                        format!("HTTP POST `{}` failed: {err}", session.post_endpoint)
                    })
                }
            })?;
        self.capture_session_header(response.headers());
        let status = response.status();
        if status.as_u16() == 404 || status.as_u16() == 410 {
            if let Ok(mut map) = session.pending.lock() {
                map.remove(&id);
            }
            let body = response.text().unwrap_or_default();
            self.clear_session();
            return Err(McpError::SessionExpired {
                status: status.as_u16(),
                message: truncate_for_error(&body, 300).to_owned(),
            });
        }
        if !status.is_success() {
            if let Ok(mut map) = session.pending.lock() {
                map.remove(&id);
            }
            let body = response.text().unwrap_or_default();
            return Err(McpError::Transport(format!(
                "MCP SSE POST `{}` returned status {}: {}",
                session.post_endpoint,
                status.as_u16(),
                truncate_for_error(&body, 300)
            )));
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = response.text().unwrap_or_default();
        if !body.trim().is_empty() {
            if let Ok(mut map) = session.pending.lock() {
                map.remove(&id);
            }
            if content_type.contains("text/event-stream") {
                let parsed = parse_sse_jsonrpc_response_with_events(&body, id, Some(&self.events))?;
                return unwrap_jsonrpc_response(parsed);
            }
            let parsed: JsonRpcResponse = serde_json::from_str(&body).map_err(|err| {
                McpError::Protocol(format!(
                    "invalid JSON-RPC response from MCP SSE endpoint: {err}"
                ))
            })?;
            return unwrap_jsonrpc_response(parsed);
        }

        let parsed = rx.recv_timeout(timeout).map_err(|_| {
            if let Ok(mut map) = session.pending.lock() {
                map.remove(&id);
            }
            McpError::Timeout {
                operation: method.to_owned(),
                timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            }
        })?;
        unwrap_jsonrpc_response(parsed)
    }

    fn build_headers(&self) -> Result<HeaderMap, McpError> {
        let mut map = HeaderMap::new();
        map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        map.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        for (name, value) in &self.headers {
            let expanded_value = expand_runtime_template(value, self.credentials.as_ref())?;
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
                McpError::InvalidConfig(format!("invalid HTTP header `{name}`: {err}"))
            })?;
            let header_val = HeaderValue::from_str(&expanded_value).map_err(|err| {
                McpError::InvalidConfig(format!("invalid HTTP header value for `{name}`: {err}"))
            })?;
            map.insert(header_name, header_val);
        }
        if let Some(key) = self.auth_credential_key.as_deref() {
            let secret = self.credentials.read_secret(key)?.ok_or_else(|| {
                McpError::Credential(format!("MCP auth credential `{key}` not found in keychain"))
            })?;
            let formatted = if self.auth_scheme.trim().is_empty() {
                secret
            } else {
                format!("{} {}", self.auth_scheme.trim(), secret)
            };
            let header_name =
                HeaderName::from_bytes(self.auth_header.as_bytes()).map_err(|err| {
                    McpError::InvalidConfig(format!(
                        "invalid auth_header `{}`: {err}",
                        self.auth_header
                    ))
                })?;
            let header_val = HeaderValue::from_str(&formatted)
                .map_err(|err| McpError::Credential(format!("invalid auth header value: {err}")))?;
            map.insert(header_name, header_val);
        } else if let Some(ref oauth) = self.oauth {
            let _refresh_guard = self
                .oauth_refresh_lock
                .lock()
                .map_err(|_| McpError::Transport("MCP OAuth refresh lock poisoned".into()))?;
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if let Some(resolved) =
                resolve_oauth_token_set(oauth, self.credentials.as_ref(), now_ms)?
            {
                let scheme = resolved
                    .token_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Bearer");
                let formatted = format!("{scheme} {}", resolved.access_token);
                let header_val = HeaderValue::from_str(&formatted).map_err(|err| {
                    McpError::Credential(format!("invalid OAuth header value: {err}"))
                })?;
                map.insert(HeaderName::from_static("authorization"), header_val);
            }
        }
        if let Some(session_id) = self.session_id()
            && let Ok(val) = HeaderValue::from_str(&session_id)
        {
            map.insert(HeaderName::from_static(MCP_SESSION_ID_HEADER), val);
        }
        Ok(map)
    }

    fn capture_session_header(&self, headers: &HeaderMap) {
        if let Some(value) = headers
            .get(MCP_SESSION_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            && let Ok(mut guard) = self.session_id.lock()
        {
            *guard = Some(value.to_owned());
        }
    }

    /// Redirects to other addresses lose the usual authorization header, but no other one.
    fn client_builder(&self) -> reqwest::blocking::ClientBuilder {
        let usual = |name: &str| name.eq_ignore_ascii_case("authorization");
        let client = address::client();
        if self.headers.keys().all(|name| usual(name))
            && (self.auth_credential_key.is_none() || usual(&self.auth_header))
        {
            client
        } else {
            same_origin(client)
        }
    }

    fn client_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<reqwest::blocking::Client, McpError> {
        self.client_builder()
            .timeout(timeout)
            .build()
            .map_err(|err| McpError::Transport(format!("failed to build HTTP client: {err}")))
    }
}

impl McpTransport for StreamableHttpTransport {
    fn send_request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        let _waiting = self.events.callers.enter();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let rpc = JsonRpcRequest::request(id, method, params);
        if self.legacy_sse || self.active_legacy_session().is_some() {
            return self.send_via_legacy_sse(id, &rpc, timeout, method);
        }

        let endpoint = self.effective_endpoint()?;
        let headers = self.build_headers()?;
        let client = self.client_with_timeout(timeout)?;
        let response = client
            .post(&endpoint)
            .headers(headers)
            .json(&rpc)
            .send()
            .map_err(|err| {
                if err.is_timeout() {
                    McpError::Timeout {
                        operation: method.to_owned(),
                        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    }
                } else {
                    request_error(&err, || format!("HTTP POST `{endpoint}` failed: {err}"))
                }
            })?;

        self.capture_session_header(response.headers());
        let status = response.status();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if !status.is_success() {
            let status_code = status.as_u16();
            let body = response.text().unwrap_or_default();
            if (status_code == 404 || status_code == 410) && self.session_id().is_some() {
                self.clear_session();
                return Err(McpError::SessionExpired {
                    status: status_code,
                    message: truncate_for_error(&body, 300).to_owned(),
                });
            }
            if method == "initialize" && (status_code == 404 || status_code == 405) {
                return self.send_via_legacy_sse(id, &rpc, timeout, method);
            }
            return Err(McpError::Transport(format!(
                "MCP HTTP server returned status {}: {}",
                status_code,
                truncate_for_error(&body, 300)
            )));
        }

        let result = if content_type.contains("text/event-stream") {
            let parsed =
                read_sse_jsonrpc_response(response, id, timeout, method, Some(&self.events))?;
            unwrap_jsonrpc_response(parsed)
        } else {
            let body = response
                .text()
                .map_err(|err| McpError::Transport(format!("failed reading HTTP body: {err}")))?;
            let parsed: JsonRpcResponse = serde_json::from_str(&body).map_err(|err| {
                McpError::Protocol(format!(
                    "invalid JSON-RPC response from MCP HTTP server: {err}"
                ))
            })?;
            unwrap_jsonrpc_response(parsed)
        };
        if result.is_ok() && method == "initialize" {
            self.maybe_start_streamable_sse_listener(&endpoint);
        }
        result
    }

    fn send_notification(&self, method: &str, params: Option<Value>) -> Result<(), McpError> {
        let rpc = JsonRpcRequest::notification(method, params);
        let headers = self.build_headers()?;
        let client = self.client_with_timeout(Duration::from_secs(10))?;
        let target_url = if let Some(session) = self.active_legacy_session() {
            session.post_endpoint
        } else if self.legacy_sse {
            self.ensure_legacy_sse_connected(Duration::from_secs(10))?
                .post_endpoint
        } else {
            self.effective_endpoint()?
        };
        let response = client
            .post(&target_url)
            .headers(headers)
            .json(&rpc)
            .send()
            .map_err(|err| {
                request_error(&err, || {
                    format!("HTTP notification `{method}` failed on `{target_url}`: {err}")
                })
            })?;
        self.capture_session_header(response.headers());
        let status = response.status();
        if !status.is_success() {
            let status_code = status.as_u16();
            let body = response.text().unwrap_or_default();
            if (status_code == 404 || status_code == 410) && self.session_id().is_some() {
                self.clear_session();
                return Err(McpError::SessionExpired {
                    status: status_code,
                    message: truncate_for_error(&body, 200).to_owned(),
                });
            }
            return Err(McpError::Transport(format!(
                "MCP notification `{method}` rejected with HTTP {}: {}",
                status_code,
                truncate_for_error(&body, 200)
            )));
        }
        Ok(())
    }

    fn send_response(&self, id: Value, result: Value) -> Result<(), McpError> {
        let payload = serde_json::json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "result": result,
        });
        let headers = self.build_headers()?;
        let client = self.client_with_timeout(Duration::from_secs(10))?;
        let target_url = if let Some(session) = self.active_legacy_session() {
            session.post_endpoint
        } else if self.legacy_sse {
            self.ensure_legacy_sse_connected(Duration::from_secs(10))?
                .post_endpoint
        } else {
            self.effective_endpoint()?
        };
        let response = client
            .post(&target_url)
            .headers(headers)
            .json(&payload)
            .send()
            .map_err(|err| {
                request_error(&err, || {
                    format!("HTTP response POST failed on `{target_url}`: {err}")
                })
            })?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().unwrap_or_default();
            return Err(McpError::Transport(format!(
                "MCP HTTP response rejected with HTTP {}: {}",
                status.as_u16(),
                truncate_for_error(&body, 200)
            )));
        }
        Ok(())
    }

    fn take_tools_list_changed(&self) -> bool {
        self.events.take_tools_list_changed()
    }

    fn set_tools_changed_callback(&self, cb: ToolsChangedCallback) {
        self.events.set_tools_changed_callback(cb);
    }

    fn drain_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.events.drain_elicitations()
    }

    fn pending_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.events.pending_elicitations()
    }

    fn take_elicitation(&self, id: &Value) -> Option<McpElicitationRequest> {
        self.events.take_elicitation(id)
    }

    fn return_elicitation(&self, request: McpElicitationRequest) {
        self.events.return_elicitation(request);
    }

    fn set_elicitation_callback(&self, cb: ElicitationCallback) {
        self.events.set_elicitation_callback(cb);
    }

    fn shutdown(&self) -> Result<(), McpError> {
        self.sse_closed.store(true, Ordering::Release);
        let session = self
            .session_id
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Ok(mut legacy) = self.legacy_state.lock()
            && let Some(sse) = legacy.take()
        {
            sse.closed.store(true, Ordering::Release);
        }
        if let Some(session_id) = session
            && let Ok(endpoint) = self.effective_endpoint()
            && let Ok(client) = self.client_with_timeout(Duration::from_secs(5))
            && let Ok(mut headers) = self.build_headers()
            && let Ok(val) = HeaderValue::from_str(&session_id)
        {
            headers.insert(HeaderName::from_static(MCP_SESSION_ID_HEADER), val);
            let _ = client.delete(&endpoint).headers(headers).send();
        }
        Ok(())
    }
}

impl Drop for StreamableHttpTransport {
    fn drop(&mut self) {
        self.sse_closed.store(true, Ordering::Release);
        if let Ok(mut legacy) = self.legacy_state.lock()
            && let Some(sse) = legacy.take()
        {
            sse.closed.store(true, Ordering::Release);
        }
    }
}

/// Incrementally reads a `text/event-stream` response and returns as soon as the JSON-RPC
/// response matching `expected_id` arrives without waiting for persistent SSE streams to close.
fn read_sse_jsonrpc_response<R: Read>(
    reader: R,
    expected_id: u64,
    timeout: Duration,
    operation: &str,
    events: Option<&McpEventHub>,
) -> Result<JsonRpcResponse, McpError> {
    let mut buf_reader = BufReader::new(reader);
    let mut data_lines: Vec<String> = Vec::new();
    let mut last_response: Option<JsonRpcResponse> = None;
    let mut raw_line = String::new();

    loop {
        raw_line.clear();
        let read_bytes = buf_reader.read_line(&mut raw_line).map_err(|err| {
            if err.kind() == std::io::ErrorKind::TimedOut
                || err.kind() == std::io::ErrorKind::WouldBlock
            {
                McpError::Timeout {
                    operation: operation.to_owned(),
                    timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                }
            } else {
                McpError::Transport(format!("failed reading SSE stream: {err}"))
            }
        })?;

        let line = raw_line.trim_end_matches(&['\r', '\n'][..]);
        if read_bytes == 0 || line.is_empty() {
            if !data_lines.is_empty() {
                let payload = data_lines.join("\n");
                data_lines.clear();
                let trimmed = payload.trim();
                if !trimmed.is_empty() && trimmed != "[DONE]" {
                    let parsed_resp = if let Some(hub) = events {
                        hub.handle_incoming_line(trimmed)
                    } else {
                        serde_json::from_str::<JsonRpcResponse>(trimmed).ok()
                    };
                    if let Some(response) = parsed_resp {
                        if response.id.as_ref().and_then(Value::as_u64) == Some(expected_id) {
                            return Ok(response);
                        }
                        if response.id.is_some() {
                            last_response = Some(response);
                        }
                    }
                }
            }
            if read_bytes == 0 {
                break;
            }
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
        }
    }

    last_response.ok_or_else(|| {
        McpError::Protocol(format!(
            "SSE response stream did not contain a JSON-RPC response for id {expected_id}"
        ))
    })
}

/// Parses a `text/event-stream` response body and extracts the JSON-RPC response matching `expected_id`.
pub fn parse_sse_jsonrpc_response(
    body: &str,
    expected_id: u64,
) -> Result<JsonRpcResponse, McpError> {
    parse_sse_jsonrpc_response_with_events(body, expected_id, None)
}

fn parse_sse_jsonrpc_response_with_events(
    body: &str,
    expected_id: u64,
    events: Option<&McpEventHub>,
) -> Result<JsonRpcResponse, McpError> {
    read_sse_jsonrpc_response(
        std::io::Cursor::new(body.as_bytes()),
        expected_id,
        Duration::ZERO,
        "sse",
        events,
    )
}

fn expand_runtime_template(
    raw: &str,
    credentials: &dyn McpCredentialResolver,
) -> Result<String, McpError> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("${") {
        out.push_str(&rest[..idx]);
        let after_open = &rest[idx + 2..];
        let Some(close_rel) = after_open.find('}') else {
            out.push_str(&rest[idx..]);
            return Ok(out);
        };
        let expr = &after_open[..close_rel];
        if let Some(cred_key) = expr.strip_prefix("keyring:") {
            let trimmed_key = cred_key.trim();
            if let Some(secret) = credentials.read_secret(trimmed_key)? {
                out.push_str(&secret);
            }
        } else {
            let slice = &rest[idx..idx + 2 + close_rel + 1];
            out.push_str(&expand_env_vars(slice));
        }
        rest = &after_open[close_rel + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn request_error(err: &reqwest::Error, otherwise: impl FnOnce() -> String) -> McpError {
    moved(err, "MCP 服务").unwrap_or_else(|| McpError::Transport(otherwise()))
}

fn unwrap_jsonrpc_response(response: JsonRpcResponse) -> Result<Value, McpError> {
    if let Some(err) = response.error {
        return Err(McpError::JsonRpc {
            code: err.code,
            message: err.message,
            data: err.data,
        });
    }
    response.result.ok_or_else(|| {
        McpError::Protocol("JSON-RPC response contained neither `result` nor `error`".into())
    })
}

fn truncate_for_error(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    &text[..floor_char_boundary(text, max_bytes)]
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}
