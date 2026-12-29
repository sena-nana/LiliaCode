use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use lilia_platform::process_tree::ProcessTreeGuard;
use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};
use lilia_storage::LiliaDataPaths;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::CodingError;

pub const LSP_CONFIG_FILE_NAME: &str = "lsp.json";
pub const DEFAULT_LSP_TIMEOUT_MS: u64 = 15_000;
const SHUTDOWN_GRACE_MS: u64 = 300;
const STDERR_BUFFER_LIMIT: usize = 16 * 1024;
const DIAGNOSTICS_SETTLE_WAIT_MS: u64 = 1200;
const INITIAL_DIAGNOSTICS_SETTLE_WAIT_MS: u64 = 4000;
const MAX_LSP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_LSP_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_OPEN_LSP_DOCS: usize = 64;

const SECRET_SUBSTRINGS: &[&str] = &["API_KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL"];
const SECRET_PREFIXES: &[&str] = &[
    "AWS_",
    "OPENAI_",
    "ANTHROPIC_",
    "DEEPSEEK_",
    "GH_",
    "GITHUB_",
];

/// Configuration for a single stdio Language Server Protocol (LSP) server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LspServerConfig {
    pub language_id: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_lsp_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initialization_options: Option<Value>,
}

/// Built-in default LSP server configurations for Rust, TypeScript/JavaScript, Python, and Go.
pub fn default_lsp_server_configs() -> Vec<LspServerConfig> {
    vec![
        LspServerConfig {
            language_id: "rust".to_owned(),
            command: "rust-analyzer".to_owned(),
            args: Vec::new(),
            extensions: vec!["rs".to_owned()],
            enabled: true,
            timeout_ms: DEFAULT_LSP_TIMEOUT_MS,
            initialization_options: None,
        },
        LspServerConfig {
            language_id: "typescript".to_owned(),
            command: "typescript-language-server".to_owned(),
            args: vec!["--stdio".to_owned()],
            extensions: vec![
                "ts".to_owned(),
                "tsx".to_owned(),
                "js".to_owned(),
                "jsx".to_owned(),
                "mjs".to_owned(),
                "cjs".to_owned(),
            ],
            enabled: true,
            timeout_ms: DEFAULT_LSP_TIMEOUT_MS,
            initialization_options: None,
        },
        LspServerConfig {
            language_id: "python".to_owned(),
            command: "pyright-langserver".to_owned(),
            args: vec!["--stdio".to_owned()],
            extensions: vec!["py".to_owned(), "pyi".to_owned()],
            enabled: true,
            timeout_ms: DEFAULT_LSP_TIMEOUT_MS,
            initialization_options: None,
        },
        LspServerConfig {
            language_id: "go".to_owned(),
            command: "gopls".to_owned(),
            args: Vec::new(),
            extensions: vec!["go".to_owned()],
            enabled: true,
            timeout_ms: DEFAULT_LSP_TIMEOUT_MS,
            initialization_options: None,
        },
    ]
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct LspConfigFile {
    #[serde(default)]
    servers: Vec<LspServerConfig>,
}

/// Loads and persists `$LILIA_HOME/config/lsp.json` overlaid cleanly over defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspConfigStore {
    lilia_home: PathBuf,
}

impl LspConfigStore {
    pub fn new(lilia_home: impl Into<PathBuf>) -> Self {
        Self {
            lilia_home: lilia_home.into(),
        }
    }

    pub fn from_data_paths(paths: &LiliaDataPaths) -> Self {
        Self::new(paths.home().to_path_buf())
    }

    pub fn config_path(&self) -> PathBuf {
        self.lilia_home.join("config").join(LSP_CONFIG_FILE_NAME)
    }

    /// Loads defaults and overlays entries from `$LILIA_HOME/config/lsp.json` by `language_id`.
    pub fn load_effective(&self) -> Result<Vec<LspServerConfig>, CodingError> {
        let mut by_lang: BTreeMap<String, LspServerConfig> = BTreeMap::new();
        for cfg in default_lsp_server_configs() {
            by_lang.insert(cfg.language_id.to_ascii_lowercase(), cfg);
        }
        let path = self.config_path();
        if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            if !raw.trim().is_empty() {
                let parsed: LspConfigFile = serde_json::from_str(&raw).map_err(|err| {
                    CodingError::InvalidInput(format!(
                        "invalid LSP config `{}`: {err}",
                        path.display()
                    ))
                })?;
                for cfg in parsed.servers {
                    if cfg.language_id.trim().is_empty() || cfg.command.trim().is_empty() {
                        return Err(CodingError::InvalidInput(
                            "LSP server config requires non-empty `language_id` and `command`"
                                .into(),
                        ));
                    }
                    by_lang.insert(cfg.language_id.to_ascii_lowercase(), cfg);
                }
            }
        }
        Ok(by_lang.into_values().collect())
    }

    pub fn save_overrides(&self, servers: &[LspServerConfig]) -> Result<(), CodingError> {
        let path = self.config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = LspConfigFile {
            servers: servers.to_vec(),
        };
        let encoded = serde_json::to_string_pretty(&file)
            .map_err(|err| CodingError::InvalidInput(err.to_string()))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, format!("{encoded}\n"))?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn upsert_server(
        &self,
        config: LspServerConfig,
    ) -> Result<Vec<LspServerConfig>, CodingError> {
        let path = self.config_path();
        let mut overrides = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            if raw.trim().is_empty() {
                Vec::new()
            } else {
                serde_json::from_str::<LspConfigFile>(&raw)
                    .map_err(|err| CodingError::InvalidInput(err.to_string()))?
                    .servers
            }
        } else {
            Vec::new()
        };
        if let Some(existing) = overrides
            .iter_mut()
            .find(|s| s.language_id.eq_ignore_ascii_case(&config.language_id))
        {
            *existing = config;
        } else {
            overrides.push(config);
        }
        self.save_overrides(&overrides)?;
        self.load_effective()
    }
}

/// 0-based LSP position (`line`, `character`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

/// 0-based LSP range (`start`..`end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

/// Resolved file location returned by `textDocument/definition` or `textDocument/references`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspLocation {
    pub uri: String,
    pub path: Option<String>,
    pub range: LspRange,
}

/// Single diagnostic reported via `textDocument/publishDiagnostics`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDiagnostic {
    pub range: LspRange,
    pub severity: Option<u32>,
    pub code: Option<String>,
    pub source: Option<String>,
    pub message: String,
}

/// Diagnostics bucket for a single file URI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspFileDiagnostics {
    pub uri: String,
    pub path: Option<String>,
    pub diagnostics: Vec<LspDiagnostic>,
}

/// Parsed response from `textDocument/hover`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspHoverResult {
    pub contents: String,
    pub range: Option<LspRange>,
}

/// Single completion item parsed from `textDocument/completion`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspCompletionItem {
    pub label: String,
    pub kind: Option<u32>,
    pub detail: Option<String>,
    pub insert_text: Option<String>,
}

/// Push callback invoked when an active LSP server publishes diagnostics for a URI.
pub type DiagnosticsCallback = Arc<dyn Fn(LspFileDiagnostics) + Send + Sync>;

/// Converts a filesystem path into a canonical `file://` URI string.
pub fn path_to_file_uri(path: &Path) -> Result<String, CodingError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let canonical = std::fs::canonicalize(&abs).unwrap_or(abs);
    let cleaned = strip_windows_verbatim_prefix(&canonical);
    Url::from_file_path(&cleaned)
        .map(|u| u.to_string())
        .map_err(|()| {
            CodingError::InvalidInput(format!(
                "failed converting `{}` to file:// URI",
                cleaned.display()
            ))
        })
}

/// Converts a `file://` URI back into a [`PathBuf`].
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let parsed = Url::parse(uri).ok()?;
    if parsed.scheme() != "file" {
        return None;
    }
    parsed.to_file_path().ok()
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

fn normalize_uri_key(uri: &str) -> String {
    if let Some(path) = file_uri_to_path(uri)
        && let Ok(canon) = path_to_file_uri(&path)
    {
        return canon;
    }
    uri.to_owned()
}

/// Writes one `Content-Length`-framed JSON-RPC 2.0 LSP message.
pub fn write_lsp_message(writer: &mut impl Write, payload: &Value) -> Result<(), CodingError> {
    let body = serde_json::to_vec(payload)
        .map_err(|err| CodingError::InvalidInput(format!("LSP JSON encode error: {err}")))?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes())?;
    writer.write_all(&body)?;
    writer.flush()?;
    Ok(())
}

/// Reads one `Content-Length`-framed JSON-RPC 2.0 LSP message. Returns `Ok(None)` on clean EOF.
pub fn read_lsp_message(reader: &mut impl BufRead) -> Result<Option<Value>, CodingError> {
    let mut content_length: Option<usize> = None;
    let mut saw_header = false;
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            if !saw_header {
                return Ok(None);
            }
            return Err(CodingError::Lsp(
                "unexpected EOF while reading LSP headers".into(),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if saw_header {
                break;
            }
            continue;
        }
        saw_header = true;
        if let Some((name, val)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let parsed = val.trim().parse::<usize>().map_err(|err| {
                CodingError::Lsp(format!("invalid LSP Content-Length header `{val}`: {err}"))
            })?;
            content_length = Some(parsed);
        }
    }

    let length = content_length
        .ok_or_else(|| CodingError::Lsp("LSP message missing Content-Length header".into()))?;
    if length > MAX_LSP_MESSAGE_BYTES {
        return Err(CodingError::Lsp(format!(
            "LSP message Content-Length {length} exceeds maximum {MAX_LSP_MESSAGE_BYTES}"
        )));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let value: Value = serde_json::from_slice(&body)
        .map_err(|err| CodingError::Lsp(format!("invalid LSP JSON body: {err}")))?;
    Ok(Some(value))
}

type PendingLspMap = HashMap<u64, mpsc::Sender<Result<Value, CodingError>>>;

struct DiagnosticsStore {
    by_uri: BTreeMap<String, Vec<LspDiagnostic>>,
    uri_generations: BTreeMap<String, u64>,
    generation: u64,
    active_progress: BTreeSet<String>,
    progress_end_generation: u64,
}

#[derive(Clone, Debug)]
struct OpenDocEntry {
    version: i32,
    text: String,
    last_used: u64,
}

#[derive(Default)]
struct OpenDocsState {
    docs: BTreeMap<String, OpenDocEntry>,
    access_seq: u64,
}

impl OpenDocsState {
    fn touch_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }
}

/// Real `Content-Length`-framed stdio LSP client with full lifecycle, diagnostics capture,
/// definition/references/hover requests, and clean shutdown.
pub struct LspClient {
    language_id: String,
    workspace_root: PathBuf,
    default_timeout: Duration,
    next_id: AtomicU64,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Mutex<Option<Child>>,
    tree_guard: Mutex<Option<ProcessTreeGuard>>,
    pending: Arc<Mutex<PendingLspMap>>,
    diagnostics: Arc<(Mutex<DiagnosticsStore>, Condvar)>,
    open_docs: Mutex<OpenDocsState>,
    stderr_buf: Arc<Mutex<String>>,
    closed: Arc<AtomicBool>,
    initialized: AtomicBool,
    capabilities: Mutex<Value>,
}

impl LspClient {
    /// Spawns the configured stdio LSP server, runs `initialize`, and sends `initialized`.
    pub fn start(config: &LspServerConfig, workspace_root: &Path) -> Result<Self, CodingError> {
        Self::start_with_callback(config, workspace_root, Arc::new(Mutex::new(None)))
    }

    pub fn start_with_callback(
        config: &LspServerConfig,
        workspace_root: &Path,
        diagnostics_callback: Arc<Mutex<Option<DiagnosticsCallback>>>,
    ) -> Result<Self, CodingError> {
        if !config.enabled {
            return Err(CodingError::Lsp(format!(
                "LSP server for `{}` is disabled",
                config.language_id
            )));
        }
        let (resolved_cmd, resolved_args) = resolve_lsp_command_with_fallbacks(config);
        let mut cmd = build_lsp_command(&resolved_cmd, &resolved_args);
        ProcessTreeGuard::configure_command(&mut cmd, true);
        cmd.current_dir(workspace_root)
            .env_clear()
            .envs(filtered_lsp_env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|err| {
            CodingError::Lsp(format!(
                "failed to spawn LSP server `{resolved_cmd}` for `{}`: {err}",
                config.language_id
            ))
        })?;
        let tree_guard = ProcessTreeGuard::attach(&child);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CodingError::Lsp("failed to capture LSP stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CodingError::Lsp("failed to capture LSP stdout".into()))?;
        let stderr = child.stderr.take();

        let stdin_arc = Arc::new(Mutex::new(Some(stdin)));
        let pending: Arc<Mutex<PendingLspMap>> = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics = Arc::new((
            Mutex::new(DiagnosticsStore {
                by_uri: BTreeMap::new(),
                uri_generations: BTreeMap::new(),
                generation: 0,
                active_progress: BTreeSet::new(),
                progress_end_generation: 0,
            }),
            Condvar::new(),
        ));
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
            let diag_ref = Arc::clone(&diagnostics);
            let stdin_reply = Arc::clone(&stdin_arc);
            let stderr_ref = Arc::clone(&stderr_buf);
            let closed_ref = Arc::clone(&closed);
            let root_for_reader = workspace_root.to_path_buf();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                while let Ok(Some(msg)) = read_lsp_message(&mut reader) {
                    handle_incoming_lsp_message(
                        msg,
                        &pending_ref,
                        &diag_ref,
                        &stdin_reply,
                        &root_for_reader,
                        &diagnostics_callback,
                    );
                }
                closed_ref.store(true, Ordering::Release);
                let stderr_snapshot = stderr_ref
                    .lock()
                    .map(|g| g.trim().to_owned())
                    .unwrap_or_default();
                if let Ok(mut map) = pending_ref.lock() {
                    for (_, tx) in map.drain() {
                        let _ = tx.send(Err(CodingError::Lsp(format!(
                            "LSP server exited unexpectedly: {stderr_snapshot}"
                        ))));
                    }
                }
            });
        }

        let client = Self {
            language_id: config.language_id.clone(),
            workspace_root: workspace_root.to_path_buf(),
            default_timeout: Duration::from_millis(config.timeout_ms.max(500)),
            next_id: AtomicU64::new(1),
            stdin: stdin_arc,
            child: Mutex::new(Some(child)),
            tree_guard: Mutex::new(Some(tree_guard)),
            pending,
            diagnostics,
            open_docs: Mutex::new(OpenDocsState::default()),
            stderr_buf,
            closed,
            initialized: AtomicBool::new(false),
            capabilities: Mutex::new(Value::Null),
        };
        let init_result = client.initialize(config.initialization_options.clone())?;
        client.initialized.store(true, Ordering::Release);
        if let Ok(mut guard) = client.capabilities.lock() {
            *guard = init_result
                .get("capabilities")
                .cloned()
                .unwrap_or(Value::Null);
        }
        Ok(client)
    }

    pub fn language_id(&self) -> &str {
        &self.language_id
    }

    pub fn capabilities(&self) -> Value {
        self.capabilities
            .lock()
            .map(|g| g.clone())
            .unwrap_or(Value::Null)
    }

    /// Sends LSP `initialize` request followed by `initialized` notification.
    pub fn initialize(&self, initialization_options: Option<Value>) -> Result<Value, CodingError> {
        let root_uri = path_to_file_uri(&self.workspace_root)?;
        let root_name = self
            .workspace_root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace");
        let mut params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": root_name }],
            "clientInfo": {
                "name": "LiliaCode",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {
                "window": {
                    "workDoneProgress": true
                },
                "textDocument": {
                    "synchronization": {
                        "didSave": true,
                        "willSave": false
                    },
                    "publishDiagnostics": {
                        "relatedInformation": true
                    },
                    "definition": { "linkSupport": true },
                    "references": {},
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "completion": { "completionItem": { "snippetSupport": false } }
                }
            }
        });
        if let Some(opts) = initialization_options {
            params["initializationOptions"] = opts;
        }
        let result = self.send_request("initialize", params)?;
        self.send_notification("initialized", json!({}))?;
        Ok(result)
    }

    /// Sends `textDocument/didOpen` for `path`, evicting the least-recently-used buffer if open
    /// documents exceed [`MAX_OPEN_LSP_DOCS`].
    pub fn did_open(&self, path: &Path, language_id: &str, text: &str) -> Result<(), CodingError> {
        let uri = path_to_file_uri(path)?;
        let evicted_uri = {
            let mut state = self
                .open_docs
                .lock()
                .map_err(|_| CodingError::Lsp("LSP open_docs mutex poisoned".into()))?;
            if state.docs.contains_key(&uri) {
                drop(state);
                return self.did_change(path, text);
            }
            if state.docs.len() >= MAX_OPEN_LSP_DOCS {
                state
                    .docs
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(k, _)| k.clone())
                    .and_then(|oldest_key| {
                        state.docs.remove(&oldest_key)?;
                        Some(oldest_key)
                    })
            } else {
                None
            }
        };
        if let Some(evicted) = evicted_uri {
            let _ = self.send_did_close_uri(&evicted);
        }
        self.send_notification(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": 1,
                    "text": text,
                }
            }),
        )?;
        if let Ok(mut state) = self.open_docs.lock() {
            let seq = state.touch_seq();
            state.docs.insert(
                uri,
                OpenDocEntry {
                    version: 1,
                    text: text.to_owned(),
                    last_used: seq,
                },
            );
        }
        Ok(())
    }

    /// Sends `textDocument/didChange` (full sync) for an already opened document.
    pub fn did_change(&self, path: &Path, text: &str) -> Result<(), CodingError> {
        let uri = path_to_file_uri(path)?;
        let next_version = {
            let mut state = self
                .open_docs
                .lock()
                .map_err(|_| CodingError::Lsp("LSP open_docs mutex poisoned".into()))?;
            let seq = state.touch_seq();
            let next = state.docs.get(&uri).map(|e| e.version + 1).unwrap_or(1);
            state.docs.insert(
                uri.clone(),
                OpenDocEntry {
                    version: next,
                    text: text.to_owned(),
                    last_used: seq,
                },
            );
            next
        };
        self.send_notification(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": next_version },
                "contentChanges": [{ "text": text }],
            }),
        )
    }

    /// Sends `textDocument/didClose` if `path` is currently tracked as open, removing its buffer state.
    pub fn did_close(&self, path: &Path) -> Result<bool, CodingError> {
        let uri = path_to_file_uri(path)?;
        self.did_close_uri(&uri)
    }

    /// Sends `textDocument/didClose` for an open `uri` and removes its open buffer state.
    pub fn did_close_uri(&self, uri: &str) -> Result<bool, CodingError> {
        let key = normalize_uri_key(uri);
        let removed = {
            let mut state = self
                .open_docs
                .lock()
                .map_err(|_| CodingError::Lsp("LSP open_docs mutex poisoned".into()))?;
            state.docs.remove(&key).is_some()
        };
        if removed {
            self.send_did_close_uri(&key)?;
        }
        Ok(removed)
    }

    /// Closes all currently open documents cleanly via `textDocument/didClose`.
    pub fn close_all_documents(&self) {
        let uris: Vec<String> = if let Ok(mut state) = self.open_docs.lock() {
            state
                .docs
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .filter_map(|k| {
                    state.docs.remove(&k)?;
                    Some(k)
                })
                .collect()
        } else {
            Vec::new()
        };
        for uri in uris {
            let _ = self.send_did_close_uri(&uri);
        }
    }

    /// Returns the URIs of currently tracked open documents.
    pub fn open_document_uris(&self) -> Vec<String> {
        self.open_docs
            .lock()
            .map(|state| state.docs.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn send_did_close_uri(&self, uri: &str) -> Result<(), CodingError> {
        self.send_notification(
            "textDocument/didClose",
            json!({
                "textDocument": { "uri": uri }
            }),
        )
    }

    /// Sends `textDocument/didSave` notification for `path`.
    pub fn did_save(&self, path: &Path, text: Option<&str>) -> Result<(), CodingError> {
        let uri = path_to_file_uri(path)?;
        let mut params = json!({ "textDocument": { "uri": uri } });
        if let Some(body) = text {
            params["text"] = Value::String(body.to_owned());
        }
        self.send_notification("textDocument/didSave", params)
    }

    /// Ensures `path` is opened and up-to-date with `text` on the language server.
    pub fn ensure_document_synced(
        &self,
        path: &Path,
        language_id: &str,
        text: &str,
    ) -> Result<bool, CodingError> {
        let uri = path_to_file_uri(path)?;
        let existing = {
            let mut state = self
                .open_docs
                .lock()
                .map_err(|_| CodingError::Lsp("LSP open_docs mutex poisoned".into()))?;
            let seq = state.touch_seq();
            state.docs.get_mut(&uri).map(|entry| {
                entry.last_used = seq;
                entry.text.clone()
            })
        };
        match existing {
            None => {
                self.did_open(path, language_id, text)?;
                Ok(true)
            }
            Some(previous) if previous != text => {
                self.did_change(path, text)?;
                Ok(true)
            }
            Some(_) => Ok(false),
        }
    }

    /// Returns true if the server currently has any active `window/workDoneProgress` / `$/progress` tasks.
    pub fn has_active_progress(&self) -> bool {
        let (lock, _) = &*self.diagnostics;
        lock.lock()
            .map(|store| !store.active_progress.is_empty())
            .unwrap_or(false)
    }

    /// Waits for active `$/progress` tasks to settle and `publishDiagnostics` for `uri` to advance.
    pub fn wait_for_uri_diagnostics_settled(
        &self,
        uri: &str,
        previous_generation: u64,
        settle_timeout: Duration,
        progress_timeout: Duration,
    ) {
        let key = normalize_uri_key(uri);
        let (lock, cvar) = &*self.diagnostics;
        let Ok(mut guard) = lock.lock() else {
            return;
        };

        // Phase 1: Wait while background workDoneProgress (e.g. rust-analyzer indexing/check) is active.
        let progress_deadline = Instant::now() + progress_timeout;
        while !guard.active_progress.is_empty() {
            let remaining = progress_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next_guard, wait_res) = match cvar.wait_timeout(guard, remaining) {
                Ok(pair) => pair,
                Err(_) => return,
            };
            guard = next_guard;
            if wait_res.timed_out() {
                break;
            }
        }

        // Phase 2: Wait up to `settle_timeout` for diagnostics targeting `key` (or new progress).
        let mut settle_deadline = Instant::now() + settle_timeout;
        loop {
            let uri_updated =
                guard.uri_generations.get(&key).copied().unwrap_or(0) > previous_generation;
            if uri_updated && guard.active_progress.is_empty() {
                break;
            }
            // If server started a fresh progress token before emitting diagnostics, wait for it too,
            // then reset the post-progress settle deadline so delayed `publishDiagnostics` still lands.
            if !guard.active_progress.is_empty() {
                let remaining_prog = progress_deadline.saturating_duration_since(Instant::now());
                if remaining_prog.is_zero() {
                    break;
                }
                let (next_guard, wait_res) = match cvar.wait_timeout(guard, remaining_prog) {
                    Ok(pair) => pair,
                    Err(_) => return,
                };
                guard = next_guard;
                if wait_res.timed_out() {
                    break;
                }
                if guard.active_progress.is_empty() {
                    settle_deadline = Instant::now() + settle_timeout;
                }
                continue;
            }
            let remaining = settle_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next_guard, wait_res) = match cvar.wait_timeout(guard, remaining) {
                Ok(pair) => pair,
                Err(_) => return,
            };
            guard = next_guard;
            if wait_res.timed_out() {
                break;
            }
        }
    }

    /// Waits briefly for a `publishDiagnostics` notification update when a document was just synced.
    pub fn wait_for_diagnostics_update(&self, previous_generation: u64, timeout: Duration) {
        let (lock, cvar) = &*self.diagnostics;
        if let Ok(guard) = lock.lock() {
            let _ = cvar.wait_timeout_while(guard, timeout, |store| {
                store.generation <= previous_generation
            });
        }
    }

    /// Waits briefly for a `publishDiagnostics` notification specifically targeting `uri`.
    pub fn wait_for_uri_diagnostics_update(
        &self,
        uri: &str,
        previous_generation: u64,
        timeout: Duration,
    ) {
        let key = normalize_uri_key(uri);
        let (lock, cvar) = &*self.diagnostics;
        if let Ok(guard) = lock.lock() {
            let _ = cvar.wait_timeout_while(guard, timeout, |store| {
                store.uri_generations.get(&key).copied().unwrap_or(0) <= previous_generation
            });
        }
    }

    pub fn diagnostics_generation(&self) -> u64 {
        let (lock, _) = &*self.diagnostics;
        lock.lock().map(|s| s.generation).unwrap_or(0)
    }

    pub fn diagnostics_generation_for_uri(&self, uri: &str) -> u64 {
        let key = normalize_uri_key(uri);
        let (lock, _) = &*self.diagnostics;
        lock.lock()
            .map(|s| s.uri_generations.get(&key).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    /// Returns collected diagnostics for `path` (or all tracked files when `path` is `None`).
    pub fn diagnostics(&self, path: Option<&Path>) -> Result<Vec<LspFileDiagnostics>, CodingError> {
        let target_uri = match path {
            Some(p) => Some(path_to_file_uri(p)?),
            None => None,
        };
        let (lock, _) = &*self.diagnostics;
        let guard = lock
            .lock()
            .map_err(|_| CodingError::Lsp("LSP diagnostics mutex poisoned".into()))?;
        let mut out = Vec::new();
        for (uri, diags) in &guard.by_uri {
            if let Some(ref filter) = target_uri
                && uri != filter
            {
                continue;
            }
            out.push(LspFileDiagnostics {
                uri: uri.clone(),
                path: file_uri_to_path(uri).map(|p| p.to_string_lossy().into_owned()),
                diagnostics: diags.clone(),
            });
        }
        Ok(out)
    }

    /// Executes `textDocument/definition` at 0-based `(line, character)`.
    pub fn definition(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<LspLocation>, CodingError> {
        let uri = path_to_file_uri(path)?;
        let result = self.send_request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character },
            }),
        )?;
        Ok(parse_lsp_locations(&result))
    }

    /// Executes `textDocument/references` at 0-based `(line, character)`.
    pub fn references(
        &self,
        path: &Path,
        line: u32,
        character: u32,
        include_declaration: bool,
    ) -> Result<Vec<LspLocation>, CodingError> {
        let uri = path_to_file_uri(path)?;
        let result = self.send_request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character },
                "context": { "includeDeclaration": include_declaration },
            }),
        )?;
        Ok(parse_lsp_locations(&result))
    }

    /// Executes `textDocument/hover` at 0-based `(line, character)`.
    pub fn hover(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Option<LspHoverResult>, CodingError> {
        let uri = path_to_file_uri(path)?;
        let result = self.send_request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character },
            }),
        )?;
        Ok(parse_lsp_hover(&result))
    }

    /// Executes `textDocument/completion` at 0-based `(line, character)`.
    pub fn completion(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<LspCompletionItem>, CodingError> {
        let uri = path_to_file_uri(path)?;
        let result = self.send_request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character },
            }),
        )?;
        Ok(parse_lsp_completions(&result))
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Performs LSP `shutdown` request + `exit` notification and cleanly stops the child process.
    pub fn shutdown(&self) -> Result<(), CodingError> {
        if !self.closed.swap(true, Ordering::AcqRel) && self.initialized.load(Ordering::Acquire) {
            self.close_all_documents();
            let _ = self.send_request_with_timeout("shutdown", Value::Null, Duration::from_secs(2));
            let _ = self.send_notification("exit", Value::Null);
        } else if let Ok(mut state) = self.open_docs.lock() {
            state.docs.clear();
        }
        if let Ok(mut guard) = self.stdin.lock() {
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

    fn send_request(&self, method: &str, params: Value) -> Result<Value, CodingError> {
        self.send_request_with_timeout(method, params, self.default_timeout)
    }

    fn send_request_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CodingError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| CodingError::Lsp("LSP pending map poisoned".into()))?;
            map.insert(id, tx);
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.write_payload(&payload) {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(err);
        }

        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                Err(CodingError::Lsp(format!(
                    "LSP request `{method}` timed out after {}ms",
                    timeout.as_millis()
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let stderr = self
                    .stderr_buf
                    .lock()
                    .map(|g| g.trim().to_owned())
                    .unwrap_or_default();
                Err(CodingError::Lsp(format!(
                    "LSP server disconnected during `{method}`: {stderr}"
                )))
            }
        }
    }

    fn send_notification(&self, method: &str, params: Value) -> Result<(), CodingError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_payload(&payload)
    }

    fn write_payload(&self, payload: &Value) -> Result<(), CodingError> {
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| CodingError::Lsp("LSP stdin mutex poisoned".into()))?;
        let Some(stdin) = guard.as_mut() else {
            return Err(CodingError::Lsp("LSP client is shut down".into()));
        };
        write_lsp_message(stdin, payload)
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Whether language servers may run in a directory. They run code of the project in it.
type Permission = Box<dyn Fn(&Path) -> bool + Send + Sync>;

/// Manages lazily-started [`LspClient`] instances across workspaces and languages.
pub struct LspManager {
    permission: Permission,
    configs: Mutex<Vec<LspServerConfig>>,
    clients: Mutex<BTreeMap<(PathBuf, String), Arc<LspClient>>>,
    start_lock: Mutex<()>,
    diagnostics_callback: Arc<Mutex<Option<DiagnosticsCallback>>>,
}

impl LspManager {
    pub fn new(configs: Vec<LspServerConfig>) -> Self {
        Self {
            permission: Box::new(|_| false),
            configs: Mutex::new(configs),
            clients: Mutex::new(BTreeMap::new()),
            start_lock: Mutex::new(()),
            diagnostics_callback: Arc::new(Mutex::new(None)),
        }
    }

    /// Without one, no server starts anywhere.
    pub fn with_permission(
        mut self,
        permission: impl Fn(&Path) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.permission = Box::new(permission);
        self
    }

    /// Stops the servers in directories where they may not run any more.
    pub fn stop_refused(&self) {
        self.stop_where(|root| !(self.permission)(root));
    }

    /// Stops the servers in these directories.
    pub fn stop_in(&self, directories: &[PathBuf]) {
        self.stop_where(|root| directories.iter().any(|directory| directory == root));
    }

    fn stop_where(&self, is_over: impl Fn(&Path) -> bool) {
        let Ok(running) = self.clients.lock().map(|clients| clients.clone()) else {
            return;
        };
        // The answer can take a while, and others wait for the lock.
        for (key, client) in running {
            if is_over(&key.0) {
                self.stop(&key, &client);
            }
        }
    }

    fn stop(&self, key: &(PathBuf, String), client: &Arc<LspClient>) {
        if let Ok(mut clients) = self.clients.lock()
            && clients.get(key).is_some_and(|it| Arc::ptr_eq(it, client))
        {
            clients.remove(key);
        }
        let _ = client.shutdown();
    }

    pub fn set_diagnostics_callback(&self, cb: Option<DiagnosticsCallback>) {
        if let Ok(mut guard) = self.diagnostics_callback.lock() {
            *guard = cb;
        }
    }

    /// Checks whether the configured LSP executable (or known fallback binary) exists on `PATH`.
    pub fn is_server_available(&self, config: &LspServerConfig) -> bool {
        if !config.enabled {
            return false;
        }
        let (resolved_cmd, _) = resolve_lsp_command_with_fallbacks(config);
        is_command_available(&resolved_cmd)
    }

    /// Lists configured LSP servers together with real local binary availability.
    pub fn available_configs(&self) -> Vec<(LspServerConfig, bool)> {
        self.configs()
            .into_iter()
            .map(|cfg| {
                let avail = self.is_server_available(&cfg);
                (cfg, avail)
            })
            .collect()
    }

    pub fn with_defaults() -> Self {
        Self::new(default_lsp_server_configs())
    }

    pub fn from_lilia_home(lilia_home: &Path) -> Result<Self, CodingError> {
        let store = LspConfigStore::new(lilia_home);
        let configs = store.load_effective()?;
        Ok(Self::new(configs))
    }

    pub fn configs(&self) -> Vec<LspServerConfig> {
        self.configs.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn config_for_path(&self, path: &Path) -> Option<LspServerConfig> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())?
            .to_ascii_lowercase();
        let configs = self.configs.lock().ok()?;
        configs
            .iter()
            .find(|cfg| {
                cfg.enabled
                    && cfg
                        .extensions
                        .iter()
                        .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))
            })
            .cloned()
    }

    /// Ensures an LSP client is running for `path`, syncs the file buffer, and returns diagnostics.
    pub fn diagnostics(
        &self,
        sandbox: &WorkspaceSandbox,
        path: Option<&str>,
    ) -> Result<Vec<LspFileDiagnostics>, CodingError> {
        self.diagnostics_with_content(sandbox, path, None)
    }

    /// Ensures an LSP client is running for `path`, optionally syncing in-memory unsaved `content`,
    /// and returns diagnostics.
    pub fn diagnostics_with_content(
        &self,
        sandbox: &WorkspaceSandbox,
        path: Option<&str>,
        content_override: Option<&str>,
    ) -> Result<Vec<LspFileDiagnostics>, CodingError> {
        if let Some(raw_path) = path {
            let resolved = match sandbox.resolve_existing(raw_path) {
                Ok(p) => p,
                Err(WorkspaceError::NotFound { .. }) => {
                    self.close_missing_document_if_open(sandbox, raw_path);
                    return Err(WorkspaceError::NotFound {
                        path: raw_path.to_owned(),
                    }
                    .into());
                }
                Err(err) => return Err(err.into()),
            };
            let owned_content;
            let content = match content_override {
                Some(in_memory) => in_memory,
                None => {
                    owned_content = read_lsp_document(sandbox, raw_path)?;
                    &owned_content
                }
            };
            let (client, lang_id, just_started) =
                self.client_for_file_with_status(sandbox.root(), &resolved)?;
            let target_uri = path_to_file_uri(&resolved)?;
            let uri_gen_before = client.diagnostics_generation_for_uri(&target_uri);
            let synced = client.ensure_document_synced(&resolved, &lang_id, content)?;
            if synced || just_started || client.has_active_progress() {
                let settle_ms = if just_started {
                    INITIAL_DIAGNOSTICS_SETTLE_WAIT_MS
                } else {
                    DIAGNOSTICS_SETTLE_WAIT_MS
                };
                let progress_timeout = client
                    .default_timeout
                    .max(Duration::from_millis(INITIAL_DIAGNOSTICS_SETTLE_WAIT_MS));
                client.wait_for_uri_diagnostics_settled(
                    &target_uri,
                    uri_gen_before,
                    Duration::from_millis(settle_ms),
                    progress_timeout,
                );
            }
            let mut diags = client.diagnostics(Some(&resolved))?;
            normalize_diagnostic_paths(sandbox, &mut diags);
            return Ok(diags);
        }

        // Collect all diagnostics from currently active clients for this workspace root.
        let root_key = sandbox.root().to_path_buf();
        if !(self.permission)(&root_key) {
            return Err(CodingError::CodeHintsOff);
        }
        let active: Vec<Arc<LspClient>> = self
            .clients
            .lock()
            .map_err(|_| CodingError::Lsp("LSP clients mutex poisoned".into()))?
            .iter()
            .filter(|((root, _), _)| root == &root_key)
            .map(|(_, client)| Arc::clone(client))
            .collect();
        let mut combined = Vec::new();
        for client in active {
            let mut diags = client.diagnostics(None)?;
            normalize_diagnostic_paths(sandbox, &mut diags);
            combined.extend(diags);
        }
        Ok(combined)
    }

    /// A client whose copy of `path` is `content_override`, the text in the editor, or else the file.
    fn synced_client(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
        content_override: Option<&str>,
    ) -> Result<(Arc<LspClient>, PathBuf), CodingError> {
        let resolved = sandbox.resolve_existing(path)?;
        let content = match content_override {
            Some(in_memory) => Cow::Borrowed(in_memory),
            None => Cow::Owned(read_lsp_document(sandbox, path)?),
        };
        let (client, lang_id) = self.client_for_file(sandbox.root(), &resolved)?;
        client.ensure_document_synced(&resolved, &lang_id, &content)?;
        Ok((client, resolved))
    }

    pub fn definition(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
        content_override: Option<&str>,
        line: u32,
        character: u32,
    ) -> Result<Vec<LspLocation>, CodingError> {
        let (client, resolved) = self.synced_client(sandbox, path, content_override)?;
        let mut locs = client.definition(&resolved, line, character)?;
        normalize_location_paths(sandbox, &mut locs);
        Ok(locs)
    }

    pub fn references(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
        content_override: Option<&str>,
        line: u32,
        character: u32,
        include_declaration: bool,
    ) -> Result<Vec<LspLocation>, CodingError> {
        let (client, resolved) = self.synced_client(sandbox, path, content_override)?;
        let mut locs = client.references(&resolved, line, character, include_declaration)?;
        normalize_location_paths(sandbox, &mut locs);
        Ok(locs)
    }

    pub fn hover(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
        content_override: Option<&str>,
        line: u32,
        character: u32,
    ) -> Result<Option<LspHoverResult>, CodingError> {
        let (client, resolved) = self.synced_client(sandbox, path, content_override)?;
        client.hover(&resolved, line, character)
    }

    /// Requests LSP completion items at `(line, character)` using optional unsaved buffer `content`.
    pub fn completion(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
        content_override: Option<&str>,
        line: u32,
        character: u32,
    ) -> Result<Vec<LspCompletionItem>, CodingError> {
        let (client, resolved) = self.synced_client(sandbox, path, content_override)?;
        client.completion(&resolved, line, character)
    }

    /// Synchronizes an editor tab's initial or unsaved buffer with the LSP server (`didOpen`/`didChange`).
    pub fn sync_open_document(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
        content: &str,
    ) -> Result<(), CodingError> {
        let resolved = sandbox.resolve_existing(path)?;
        let (client, lang_id) = self.client_for_file(sandbox.root(), &resolved)?;
        let _ = client.ensure_document_synced(&resolved, &lang_id, content)?;
        Ok(())
    }

    /// Pushes in-memory buffer edits to an already-active LSP client (`didChange`), or opens it lazily.
    pub fn notify_document_changed(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
        content: &str,
    ) -> Result<(), CodingError> {
        self.sync_open_document(sandbox, path, content)
    }

    pub fn notify_document_saved(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
    ) -> Result<(), CodingError> {
        let resolved = sandbox.resolve_existing(path)?;
        let content = read_lsp_document(sandbox, path)?;
        let (client, lang_id) = self.client_for_file(sandbox.root(), &resolved)?;
        client.ensure_document_synced(&resolved, &lang_id, &content)?;
        client.did_save(&resolved, Some(&content))
    }

    /// Sends `textDocument/didClose` for `path` on an active LSP client without starting a new one.
    pub fn close_document(
        &self,
        sandbox: &WorkspaceSandbox,
        path: &str,
    ) -> Result<bool, CodingError> {
        let resolved = sandbox.resolve_existing(path)?;
        let Some(cfg) = self.config_for_path(&resolved) else {
            return Ok(false);
        };
        let key = (
            sandbox.root().to_path_buf(),
            cfg.language_id.to_ascii_lowercase(),
        );
        let client = self
            .clients
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).cloned())
            .filter(|c| !c.is_closed());
        match client {
            Some(c) => c.did_close(&resolved),
            None => Ok(false),
        }
    }

    /// Sends `textDocument/didClose` for all open documents on active clients in `sandbox`.
    pub fn close_workspace_documents(&self, sandbox: &WorkspaceSandbox) {
        let root_key = sandbox.root().to_path_buf();
        let active: Vec<Arc<LspClient>> = self
            .clients
            .lock()
            .ok()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|((root, _), client)| root == &root_key && !client.is_closed())
                    .map(|(_, client)| Arc::clone(client))
                    .collect()
            })
            .unwrap_or_default();
        for client in active {
            client.close_all_documents();
        }
    }

    fn close_missing_document_if_open(&self, sandbox: &WorkspaceSandbox, raw_path: &str) {
        let candidate = if Path::new(raw_path).is_absolute() {
            PathBuf::from(raw_path)
        } else {
            sandbox.root().join(raw_path)
        };
        let Ok(uri) = path_to_file_uri(&candidate) else {
            return;
        };
        let root_key = sandbox.root().to_path_buf();
        let active: Vec<Arc<LspClient>> = self
            .clients
            .lock()
            .ok()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|((root, _), client)| root == &root_key && !client.is_closed())
                    .map(|(_, client)| Arc::clone(client))
                    .collect()
            })
            .unwrap_or_default();
        for client in active {
            let _ = client.did_close_uri(&uri);
        }
    }

    pub fn has_active_client_for_path(&self, sandbox: &WorkspaceSandbox, path: &str) -> bool {
        let Ok(resolved) = sandbox.resolve_existing(path) else {
            return false;
        };
        let Some(cfg) = self.config_for_path(&resolved) else {
            return false;
        };
        let key = (
            sandbox.root().to_path_buf(),
            cfg.language_id.to_ascii_lowercase(),
        );
        self.clients
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).map(|client| !client.is_closed()))
            .unwrap_or(false)
    }

    pub fn shutdown_all(&self) {
        if let Ok(mut guard) = self.clients.lock() {
            for (_, client) in std::mem::take(&mut *guard) {
                let _ = client.shutdown();
            }
        }
    }

    fn client_for_file(
        &self,
        workspace_root: &Path,
        file_path: &Path,
    ) -> Result<(Arc<LspClient>, String), CodingError> {
        let (client, lang_id, _) = self.client_for_file_with_status(workspace_root, file_path)?;
        Ok((client, lang_id))
    }

    fn client_for_file_with_status(
        &self,
        workspace_root: &Path,
        file_path: &Path,
    ) -> Result<(Arc<LspClient>, String, bool), CodingError> {
        let cfg = self.config_for_path(file_path).ok_or_else(|| {
            CodingError::Lsp(format!(
                "no enabled LSP server configured for `{}`",
                file_path.display()
            ))
        })?;
        let key = (
            workspace_root.to_path_buf(),
            cfg.language_id.to_ascii_lowercase(),
        );
        {
            let mut guard = self
                .clients
                .lock()
                .map_err(|_| CodingError::Lsp("LSP clients mutex poisoned".into()))?;
            if let Some(existing) = guard.get(&key) {
                if !existing.is_closed() {
                    return Ok((Arc::clone(existing), cfg.language_id, false));
                }
                guard.remove(&key);
            }
        }

        if !(self.permission)(workspace_root) {
            return Err(CodingError::CodeHintsOff);
        }
        let _start_guard = self
            .start_lock
            .lock()
            .map_err(|_| CodingError::Lsp("LSP start mutex poisoned".into()))?;
        {
            let mut guard = self
                .clients
                .lock()
                .map_err(|_| CodingError::Lsp("LSP clients mutex poisoned".into()))?;
            if let Some(existing) = guard.get(&key) {
                if !existing.is_closed() {
                    return Ok((Arc::clone(existing), cfg.language_id, false));
                }
                guard.remove(&key);
            }
        }

        let callback = Arc::clone(&self.diagnostics_callback);
        let started = LspClient::start_with_callback(&cfg, workspace_root, callback);
        let started = Arc::new(started.map_err(|err| {
            if is_server_missing(&cfg) {
                CodingError::LspServerMissing(cfg.command.clone())
            } else {
                err
            }
        })?);
        self.clients
            .lock()
            .map_err(|_| CodingError::Lsp("LSP clients mutex poisoned".into()))?
            .insert(key.clone(), Arc::clone(&started));
        // Refused while it started, when `stop_refused` could not see it.
        if !(self.permission)(workspace_root) {
            self.stop(&key, &started);
            return Err(CodingError::CodeHintsOff);
        }
        Ok((started, cfg.language_id, true))
    }
}

impl Drop for LspManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

fn read_lsp_document(sandbox: &WorkspaceSandbox, path: &str) -> Result<String, CodingError> {
    let read = sandbox.read_text_bounded(path, Some(MAX_LSP_DOCUMENT_BYTES))?;
    if read.truncated {
        return Err(CodingError::Lsp(format!(
            "file `{path}` exceeds maximum LSP document size ({MAX_LSP_DOCUMENT_BYTES} bytes)"
        )));
    }
    Ok(read.content)
}

fn resolve_lsp_command_with_fallbacks(config: &LspServerConfig) -> (String, Vec<String>) {
    if is_command_available(&config.command) {
        return (config.command.clone(), config.args.clone());
    }
    match config.command.as_str() {
        "rust-analyzer" => {
            if let Some(resolved) = rustup_which_rust_analyzer() {
                return (resolved, config.args.clone());
            }
        }
        "pyright-langserver" if is_command_available("basedpyright-langserver") => {
            let args = if config.args.is_empty() {
                vec!["--stdio".to_owned()]
            } else {
                config.args.clone()
            };
            return ("basedpyright-langserver".to_owned(), args);
        }
        "typescript-language-server" if is_command_available("vtsls") => {
            let args = if config.args.is_empty() {
                vec!["--stdio".to_owned()]
            } else {
                config.args.clone()
            };
            return ("vtsls".to_owned(), args);
        }
        _ => {}
    }
    (config.command.clone(), config.args.clone())
}

/// Whether a server did not start because it is not there.
fn is_server_missing(config: &LspServerConfig) -> bool {
    let (command, _) = resolve_lsp_command_with_fallbacks(config);
    let Some(directory) = command_directory(&command) else {
        return true;
    };
    // rustup puts a stand-in next to itself, whether the component is installed or not.
    command == "rust-analyzer"
        && command_directory("rustup") == Some(directory)
        && rustup_which_rust_analyzer().is_none()
}

fn is_command_available(command: &str) -> bool {
    command_directory(command).is_some()
}

/// Where a program is found.
fn command_directory(command: &str) -> Option<PathBuf> {
    let cmd_path = Path::new(command);
    if cmd_path.components().count() > 1 || cmd_path.is_absolute() {
        let directory = cmd_path.parent().unwrap_or(cmd_path);
        return cmd_path.is_file().then(|| directory.to_path_buf());
    }
    let mut names = vec![command.to_owned()];
    if cfg!(windows) && cmd_path.extension().is_none() {
        names.extend(["exe", "com", "cmd", "bat"].map(|ext| format!("{command}.{ext}")));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .find(|dir| names.iter().any(|name| dir.join(name).is_file()))
}

fn rustup_which_rust_analyzer() -> Option<String> {
    let mut cmd = Command::new("rustup");
    cmd.args(["which", "rust-analyzer"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    ProcessTreeGuard::configure_command(&mut cmd, true);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let candidate = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !candidate.is_empty() && Path::new(&candidate).is_file() {
        Some(candidate)
    } else {
        None
    }
}

fn build_lsp_command(command: &str, args: &[String]) -> Command {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let cmd_path = Path::new(command);
        let needs_cmd_wrapper = if cmd_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        {
            true
        } else if cmd_path.extension().is_none() && cmd_path.components().count() == 1 {
            resolve_windows_cmd_shim(command).is_some()
        } else {
            false
        };
        let mut cmd = if needs_cmd_wrapper {
            let resolved = resolve_windows_cmd_shim(command).unwrap_or_else(|| command.to_owned());
            let mut c = Command::new("cmd");
            c.arg("/C").arg(resolved).args(args);
            c
        } else {
            let mut c = Command::new(command);
            c.args(args);
            c
        };
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = Command::new(command);
        cmd.args(args);
        cmd
    }
}

#[cfg(target_os = "windows")]
fn resolve_windows_cmd_shim(command: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for ext in ["exe", "com", "cmd", "bat"] {
            let candidate = dir.join(format!("{command}.{ext}"));
            if candidate.is_file() {
                if ext == "cmd" || ext == "bat" {
                    return Some(candidate.to_string_lossy().into_owned());
                }
                return None;
            }
        }
    }
    None
}

fn handle_incoming_lsp_message(
    msg: Value,
    pending: &Arc<Mutex<PendingLspMap>>,
    diagnostics: &Arc<(Mutex<DiagnosticsStore>, Condvar)>,
    stdin_reply: &Arc<Mutex<Option<ChildStdin>>>,
    workspace_root: &Path,
    diagnostics_callback: &Arc<Mutex<Option<DiagnosticsCallback>>>,
) {
    let has_method = msg.get("method").and_then(Value::as_str);
    let has_id = msg.get("id");

    // 1. Server-to-client request (has both `id` and `method`) -> reply politely so servers don't stall.
    if let (Some(method), Some(id)) = (has_method, has_id) {
        if method == "window/workDoneProgress/create"
            && let Some(token) = msg
                .get("params")
                .and_then(|p| p.get("token"))
                .and_then(progress_token_key)
        {
            let (lock, cvar) = &**diagnostics;
            if let Ok(mut store) = lock.lock() {
                store.active_progress.insert(token);
                cvar.notify_all();
            }
        }
        let reply_result = match method {
            "workspace/configuration" => {
                let count = msg
                    .get("params")
                    .and_then(|p| p.get("items"))
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                Value::Array(vec![Value::Null; count])
            }
            _ => Value::Null,
        };
        let reply = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": reply_result,
        });
        if let Ok(mut guard) = stdin_reply.lock()
            && let Some(stdin) = guard.as_mut()
        {
            let _ = write_lsp_message(stdin, &reply);
        }
        return;
    }

    // 2. Notification from server (`method` without `id`)
    if let Some(method) = has_method {
        if method == "textDocument/publishDiagnostics"
            && let Some(params) = msg.get("params")
            && let Some(raw_uri) = params.get("uri").and_then(Value::as_str)
        {
            let uri_key = normalize_uri_key(raw_uri);
            let parsed_diags: Vec<LspDiagnostic> = params
                .get("diagnostics")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(parse_lsp_diagnostic).collect())
                .unwrap_or_default();
            let (lock, cvar) = &**diagnostics;
            if let Ok(mut store) = lock.lock() {
                store.by_uri.insert(uri_key.clone(), parsed_diags.clone());
                store.generation = store.generation.wrapping_add(1);
                let uri_gen = store.uri_generations.entry(uri_key.clone()).or_insert(0);
                *uri_gen = uri_gen.wrapping_add(1);
                cvar.notify_all();
            }
            if let Some(cb) = diagnostics_callback
                .lock()
                .ok()
                .and_then(|guard| guard.clone())
            {
                let canon_root = std::fs::canonicalize(workspace_root)
                    .unwrap_or_else(|_| workspace_root.to_path_buf());
                let rel_or_abs = file_uri_to_path(&uri_key).map(|abs| {
                    let canon_abs = std::fs::canonicalize(&abs).unwrap_or(abs);
                    if let Ok(rel) = canon_abs.strip_prefix(&canon_root) {
                        rel.to_string_lossy().replace('\\', "/")
                    } else {
                        canon_abs.to_string_lossy().into_owned()
                    }
                });
                cb(LspFileDiagnostics {
                    uri: uri_key,
                    path: rel_or_abs,
                    diagnostics: parsed_diags,
                });
            }
        } else if method == "$/progress"
            && let Some(params) = msg.get("params")
            && let Some(token) = params.get("token").and_then(progress_token_key)
        {
            let kind = params
                .get("value")
                .and_then(|v| v.get("kind"))
                .and_then(Value::as_str);
            let (lock, cvar) = &**diagnostics;
            if let Ok(mut store) = lock.lock() {
                match kind {
                    Some("begin") | Some("report") => {
                        store.active_progress.insert(token);
                    }
                    Some("end") => {
                        store.active_progress.remove(&token);
                        store.progress_end_generation =
                            store.progress_end_generation.wrapping_add(1);
                    }
                    _ => {}
                }
                cvar.notify_all();
            }
        }
        return;
    }

    // 3. Response to our client request (`id` without `method`)
    if let Some(id) = has_id.and_then(Value::as_u64) {
        let sender = pending.lock().ok().and_then(|mut map| map.remove(&id));
        if let Some(tx) = sender {
            if let Some(err) = msg.get("error") {
                let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown LSP error");
                let _ = tx.send(Err(CodingError::Lsp(format!(
                    "LSP JSON-RPC error {code}: {message}"
                ))));
            } else {
                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                let _ = tx.send(Ok(result));
            }
        }
    }
}

fn progress_token_key(token: &Value) -> Option<String> {
    match token {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_lsp_range(val: &Value) -> Option<LspRange> {
    let start = val.get("start")?;
    let end = val.get("end")?;
    Some(LspRange {
        start: LspPosition {
            line: start.get("line")?.as_u64()? as u32,
            character: start.get("character")?.as_u64()? as u32,
        },
        end: LspPosition {
            line: end.get("line")?.as_u64()? as u32,
            character: end.get("character")?.as_u64()? as u32,
        },
    })
}

fn parse_lsp_diagnostic(val: &Value) -> Option<LspDiagnostic> {
    let range = parse_lsp_range(val.get("range")?)?;
    let message = val.get("message")?.as_str()?.to_owned();
    let severity = val
        .get("severity")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let code = val.get("code").map(|c| match c {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    });
    let source = val.get("source").and_then(Value::as_str).map(str::to_owned);
    Some(LspDiagnostic {
        range,
        severity,
        code,
        source,
        message,
    })
}

fn parse_lsp_locations(val: &Value) -> Vec<LspLocation> {
    match val {
        Value::Null => Vec::new(),
        Value::Array(items) => items.iter().filter_map(parse_single_location).collect(),
        Value::Object(_) => parse_single_location(val).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn parse_single_location(val: &Value) -> Option<LspLocation> {
    // Handle standard Location (`uri` + `range`) AND LocationLink (`targetUri` + `targetSelectionRange`/`targetRange`).
    let (uri, range_val) = if let Some(uri) = val.get("uri").and_then(Value::as_str) {
        (uri, val.get("range")?)
    } else {
        let uri = val.get("targetUri").and_then(Value::as_str)?;
        let r = val
            .get("targetSelectionRange")
            .or_else(|| val.get("targetRange"))?;
        (uri, r)
    };
    let range = parse_lsp_range(range_val)?;
    let path = file_uri_to_path(uri).map(|p| p.to_string_lossy().into_owned());
    Some(LspLocation {
        uri: uri.to_owned(),
        path,
        range,
    })
}

fn parse_lsp_hover(val: &Value) -> Option<LspHoverResult> {
    if val.is_null() {
        return None;
    }
    let contents_val = val.get("contents")?;
    let contents = extract_hover_text(contents_val);
    if contents.trim().is_empty() {
        return None;
    }
    let range = val.get("range").and_then(parse_lsp_range);
    Some(LspHoverResult { contents, range })
}

fn parse_lsp_completions(val: &Value) -> Vec<LspCompletionItem> {
    let arr = match val {
        Value::Array(items) => Some(items),
        Value::Object(map) => map.get("items").and_then(Value::as_array),
        _ => None,
    };
    let Some(items) = arr else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let label = item.get("label").and_then(Value::as_str)?.to_owned();
            if label.trim().is_empty() {
                return None;
            }
            let kind = item.get("kind").and_then(Value::as_u64).map(|k| k as u32);
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let insert_text = item
                .get("insertText")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some(LspCompletionItem {
                label,
                kind,
                detail,
                insert_text,
            })
        })
        .collect()
}

fn extract_hover_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            if let Some(v) = map.get("value").and_then(Value::as_str) {
                if let Some(lang) = map.get("language").and_then(Value::as_str) {
                    format!("```{lang}\n{v}\n```")
                } else {
                    v.to_owned()
                }
            } else {
                String::new()
            }
        }
        Value::Array(items) => items
            .iter()
            .map(extract_hover_text)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn normalize_location_paths(sandbox: &WorkspaceSandbox, locs: &mut [LspLocation]) {
    for loc in locs {
        if let Some(abs) = file_uri_to_path(&loc.uri) {
            let canon = std::fs::canonicalize(&abs).unwrap_or(abs);
            if let Ok(rel) = sandbox.relative_path(&canon) {
                loc.path = Some(rel);
            }
        }
    }
}

fn normalize_diagnostic_paths(sandbox: &WorkspaceSandbox, diags: &mut [LspFileDiagnostics]) {
    for entry in diags {
        if let Some(abs) = file_uri_to_path(&entry.uri) {
            let canon = std::fs::canonicalize(&abs).unwrap_or(abs);
            if let Ok(rel) = sandbox.relative_path(&canon) {
                entry.path = Some(rel);
            }
        }
    }
}

fn filtered_lsp_env() -> BTreeMap<String, String> {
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

const fn default_true() -> bool {
    true
}

const fn default_lsp_timeout_ms() -> u64 {
    DEFAULT_LSP_TIMEOUT_MS
}
