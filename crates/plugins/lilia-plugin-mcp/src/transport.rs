use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use lilia_platform::process_tree::ProcessTreeGuard;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use crate::config::McpCredentialResolver;
use crate::error::McpError;
use crate::protocol::{JsonRpcRequest, JsonRpcResponse};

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

/// Abstract JSON-RPC 2.0 transport used by [`crate::client::McpClient`].
pub trait McpTransport: Send + Sync {
    fn send_request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, McpError>;

    fn send_notification(&self, method: &str, params: Option<Value>) -> Result<(), McpError>;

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
}

impl StdioTransport {
    pub fn spawn(
        command: &str,
        args: &[String],
        env_overrides: &BTreeMap<String, String>,
        cwd: Option<&Path>,
    ) -> Result<Self, McpError> {
        let env = filtered_stdio_environment(env_overrides);
        let mut cmd = build_stdio_command(command, args, cwd, &env);
        ProcessTreeGuard::configure_command(&mut cmd, true);
        cmd.env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        let mut child = cmd.spawn().map_err(|err| {
            McpError::Transport(format!("failed to spawn MCP command `{command}`: {err}"))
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
                            let Ok(response) = serde_json::from_str::<JsonRpcResponse>(trimmed)
                            else {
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
        })
    }

    fn write_message(&self, request: &JsonRpcRequest) -> Result<(), McpError> {
        let mut encoded = serde_json::to_string(request)?;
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

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn shutdown(&self) -> Result<(), McpError> {
        self.closed.store(true, Ordering::Release);
        if let Ok(mut stdin_guard) = self.stdin.lock() {
            stdin_guard.take();
        }
        if let Ok(mut child_guard) = self.child.lock()
            && let Some(mut child) = child_guard.take()
        {
            let deadline = Instant::now() + Duration::from_millis(SHUTDOWN_GRACE_MS);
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

/// Real Streamable HTTP / SSE MCP transport (POST JSON-RPC + JSON or `text/event-stream` parsing).
pub struct StreamableHttpTransport {
    endpoint: String,
    headers: BTreeMap<String, String>,
    auth_credential_key: Option<String>,
    auth_header: String,
    auth_scheme: String,
    credentials: Arc<dyn McpCredentialResolver>,
    session_id: Mutex<Option<String>>,
    next_id: AtomicU64,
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
            credentials,
            session_id: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().ok().and_then(|guard| guard.clone())
    }

    fn build_headers(&self) -> Result<HeaderMap, McpError> {
        let mut map = HeaderMap::new();
        map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        map.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        for (name, value) in &self.headers {
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
                McpError::InvalidConfig(format!("invalid HTTP header `{name}`: {err}"))
            })?;
            let header_val = HeaderValue::from_str(value).map_err(|err| {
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

    fn client_with_timeout(timeout: Duration) -> Result<reqwest::blocking::Client, McpError> {
        reqwest::blocking::Client::builder()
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
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let rpc = JsonRpcRequest::request(id, method, params);
        let headers = self.build_headers()?;
        let client = Self::client_with_timeout(timeout)?;
        let response = client
            .post(&self.endpoint)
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
                    McpError::Transport(format!("HTTP POST `{}` failed: {err}", self.endpoint))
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
            let body = response.text().unwrap_or_default();
            return Err(McpError::Transport(format!(
                "MCP HTTP server returned status {}: {}",
                status.as_u16(),
                truncate_for_error(&body, 300)
            )));
        }

        if content_type.contains("text/event-stream") {
            let parsed = read_sse_jsonrpc_response(response, id, timeout, method)?;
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
        }
    }

    fn send_notification(&self, method: &str, params: Option<Value>) -> Result<(), McpError> {
        let rpc = JsonRpcRequest::notification(method, params);
        let headers = self.build_headers()?;
        let client = Self::client_with_timeout(Duration::from_secs(10))?;
        let response = client
            .post(&self.endpoint)
            .headers(headers)
            .json(&rpc)
            .send()
            .map_err(|err| {
                McpError::Transport(format!(
                    "HTTP notification `{method}` failed on `{}`: {err}",
                    self.endpoint
                ))
            })?;
        self.capture_session_header(response.headers());
        let status = response.status();
        if !status.is_success() {
            let body = response.text().unwrap_or_default();
            return Err(McpError::Transport(format!(
                "MCP notification `{method}` rejected with HTTP {}: {}",
                status.as_u16(),
                truncate_for_error(&body, 200)
            )));
        }
        Ok(())
    }

    fn shutdown(&self) -> Result<(), McpError> {
        let session = self
            .session_id
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(session_id) = session
            && let Ok(client) = Self::client_with_timeout(Duration::from_secs(5))
            && let Ok(mut headers) = self.build_headers()
            && let Ok(val) = HeaderValue::from_str(&session_id)
        {
            headers.insert(HeaderName::from_static(MCP_SESSION_ID_HEADER), val);
            let _ = client.delete(&self.endpoint).headers(headers).send();
        }
        Ok(())
    }
}

/// Incrementally reads a `text/event-stream` response and returns as soon as the JSON-RPC
/// response matching `expected_id` arrives without waiting for persistent SSE streams to close.
fn read_sse_jsonrpc_response<R: Read>(
    reader: R,
    expected_id: u64,
    timeout: Duration,
    operation: &str,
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
                if !trimmed.is_empty()
                    && trimmed != "[DONE]"
                    && let Ok(response) = serde_json::from_str::<JsonRpcResponse>(trimmed)
                {
                    if response.id.as_ref().and_then(Value::as_u64) == Some(expected_id) {
                        return Ok(response);
                    }
                    if response.id.is_some() {
                        last_response = Some(response);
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
    let mut data_lines: Vec<&str> = Vec::new();
    let mut last_response: Option<JsonRpcResponse> = None;

    for raw_line in body.lines().chain(std::iter::once("")) {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !data_lines.is_empty() {
                let payload = data_lines.join("\n");
                data_lines.clear();
                let trimmed = payload.trim();
                if trimmed.is_empty() || trimmed == "[DONE]" {
                    continue;
                }
                if let Ok(response) = serde_json::from_str::<JsonRpcResponse>(trimmed) {
                    if response.id.as_ref().and_then(Value::as_u64) == Some(expected_id) {
                        return Ok(response);
                    }
                    if response.id.is_some() {
                        last_response = Some(response);
                    }
                }
            }
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }

    last_response.ok_or_else(|| {
        McpError::Protocol(format!(
            "SSE response stream did not contain a JSON-RPC response for id {expected_id}"
        ))
    })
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
