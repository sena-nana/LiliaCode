use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::TerminalError;

/// Default bounded scrollback buffer capacity per interactive PTY session (256 KiB).
pub const DEFAULT_PTY_SCROLLBACK_BYTES: usize = 256 * 1024;
const PTY_READ_CHUNK_BYTES: usize = 4 * 1024;
const MAX_EXIT_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// Descriptor for an available interactive shell preset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellPreset {
    pub id: String,
    pub label: String,
    pub program: String,
    pub available: bool,
}

/// Lists shell presets supported on this host OS along with their local availability.
pub fn list_available_shells() -> Vec<ShellPreset> {
    #[cfg(windows)]
    {
        let candidates = [
            ("pwsh", "PowerShell 7", "pwsh.exe"),
            ("powershell", "Windows PowerShell", "powershell.exe"),
            ("cmd", "Command Prompt", "cmd.exe"),
            ("bash", "Git Bash", "bash.exe"),
            ("wsl", "WSL", "wsl.exe"),
        ];
        candidates
            .into_iter()
            .map(|(id, label, prog)| {
                let resolved = find_executable_in_path(prog).unwrap_or_else(|| prog.to_owned());
                let available = find_executable_in_path(prog).is_some();
                ShellPreset {
                    id: id.to_owned(),
                    label: label.to_owned(),
                    program: resolved,
                    available,
                }
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        let mut presets = Vec::new();
        if let Ok(default_shell) = std::env::var("SHELL") {
            let trimmed = default_shell.trim();
            if !trimmed.is_empty() {
                presets.push(ShellPreset {
                    id: "default".to_owned(),
                    label: "Default Shell".to_owned(),
                    program: trimmed.to_owned(),
                    available: Path::new(trimmed).is_file(),
                });
            }
        }
        for (id, label, prog) in [
            ("zsh", "Zsh", "zsh"),
            ("bash", "Bash", "bash"),
            ("fish", "Fish", "fish"),
            ("sh", "POSIX sh", "/bin/sh"),
        ] {
            let resolved = find_executable_in_path(prog).unwrap_or_else(|| prog.to_owned());
            let available = if Path::new(prog).is_absolute() {
                Path::new(prog).is_file()
            } else {
                find_executable_in_path(prog).is_some()
            };
            presets.push(ShellPreset {
                id: id.to_owned(),
                label: label.to_owned(),
                program: resolved,
                available,
            });
        }
        presets
    }
}

fn find_executable_in_path(command: &str) -> Option<String> {
    let p = Path::new(command);
    if p.is_absolute() || p.components().count() > 1 {
        return p.is_file().then(|| p.to_string_lossy().into_owned());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let direct = dir.join(command);
        if direct.is_file() {
            return Some(direct.to_string_lossy().into_owned());
        }
        #[cfg(windows)]
        if p.extension().is_none() {
            for ext in ["exe", "cmd", "bat", "com"] {
                let with_ext = dir.join(format!("{command}.{ext}"));
                if with_ext.is_file() {
                    return Some(with_ext.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

/// Metadata snapshot of a persistent interactive user PTY session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtySessionInfo {
    pub session_id: String,
    pub cwd: PathBuf,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    pub pid: u32,
    pub alive: bool,
    pub exit_code: Option<i32>,
}

/// Incremental output chunk broadcast by a live PTY session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyOutputChunk {
    pub session_id: String,
    pub seq: u64,
    pub data: Vec<u8>,
    pub text: String,
}

/// Live subscription to a PTY session's stdout/stderr stream.
#[derive(Debug)]
pub struct PtyOutputSubscription {
    rx: mpsc::Receiver<PtyOutputChunk>,
    exit: mpsc::Receiver<i32>,
}

impl PtyOutputSubscription {
    /// Blocks until the next PTY output chunk arrives or the session closes.
    pub fn recv(&self) -> Result<PtyOutputChunk, mpsc::RecvError> {
        self.rx.recv()
    }

    /// Waits up to `timeout` for the next PTY output chunk.
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<PtyOutputChunk, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Attempts to read the next PTY output chunk without blocking.
    pub fn try_recv(&self) -> Result<PtyOutputChunk, mpsc::TryRecvError> {
        self.rx.try_recv()
    }

    /// Blocks until the shell process has ended, which can be some time after its output closed.
    /// `None` if it has no exit code or the session was closed.
    pub fn wait_exit_code(&self) -> Option<i32> {
        self.exit.recv().ok()
    }
}

const MAX_OSC_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum OscParseState {
    #[default]
    Idle,
    Esc,
    InOsc,
    InOscEsc,
}

#[derive(Debug, Default)]
struct Osc7Tracker {
    state: OscParseState,
    buf: Vec<u8>,
}

impl Osc7Tracker {
    fn feed(&mut self, bytes: &[u8], mut on_cwd: impl FnMut(PathBuf)) {
        for &b in bytes {
            match self.state {
                OscParseState::Idle => {
                    if b == 0x1b {
                        self.state = OscParseState::Esc;
                    }
                }
                OscParseState::Esc => {
                    if b == b']' {
                        self.buf.clear();
                        self.state = OscParseState::InOsc;
                    } else if b != 0x1b {
                        self.state = OscParseState::Idle;
                    }
                }
                OscParseState::InOsc => {
                    if b == 0x07 {
                        if let Some(cwd) = parse_osc7_cwd(&self.buf) {
                            on_cwd(cwd);
                        }
                        self.buf.clear();
                        self.state = OscParseState::Idle;
                    } else if b == 0x1b {
                        self.state = OscParseState::InOscEsc;
                    } else if b < 0x20 {
                        self.buf.clear();
                        self.state = OscParseState::Idle;
                    } else if self.buf.len() < MAX_OSC_BYTES {
                        self.buf.push(b);
                    } else {
                        self.buf.clear();
                        self.state = OscParseState::Idle;
                    }
                }
                OscParseState::InOscEsc => {
                    if b == b'\\' {
                        if let Some(cwd) = parse_osc7_cwd(&self.buf) {
                            on_cwd(cwd);
                        }
                        self.buf.clear();
                        self.state = OscParseState::Idle;
                    } else if b == b']' {
                        self.buf.clear();
                        self.state = OscParseState::InOsc;
                    } else if b == 0x1b {
                        self.buf.clear();
                        self.state = OscParseState::Esc;
                    } else {
                        self.buf.clear();
                        self.state = OscParseState::Idle;
                    }
                }
            }
        }
    }
}

fn is_local_osc7_host(host: &str) -> bool {
    if host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]"
    {
        return true;
    }
    for env_key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(local) = std::env::var(env_key) {
            let local = local.trim();
            if !local.is_empty() && host.eq_ignore_ascii_case(local) {
                return true;
            }
        }
    }
    false
}

fn parse_osc7_cwd(payload: &[u8]) -> Option<PathBuf> {
    let rest = payload.strip_prefix(b"7;")?;
    let text = std::str::from_utf8(rest).ok()?.trim();
    let after_scheme = text
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("file://"))
        .map(|_| &text[7..])?;
    let slash_idx = after_scheme.find('/')?;
    let host = &after_scheme[..slash_idx];
    let raw_path = &after_scheme[slash_idx..];
    let decoded = percent_decode_utf8(raw_path)?;
    if decoded.contains('\0') || decoded.is_empty() {
        return None;
    }
    if !is_local_osc7_host(host) {
        return None;
    }
    if host.is_empty() && decoded.starts_with("//") && !decoded.starts_with("///") {
        // RFC 8089 UNC form: file:////server/share/dir (empty host + //server/share/dir).
        let candidate = decoded.trim_end_matches(['/', '\\']);
        if candidate.len() > 2 {
            return Some(PathBuf::from(candidate));
        }
        return None;
    }
    if host.is_empty() && decoded.starts_with("/\\\\") {
        let candidate = decoded[1..].trim_end_matches(['/', '\\']);
        if candidate.len() > 2 {
            return Some(PathBuf::from(candidate));
        }
        return None;
    }
    let normalized = strip_leading_slash_for_windows_drive(&decoded);
    let candidate = if normalized.len() > 1
        && (normalized.ends_with('/') || normalized.ends_with('\\'))
        && !is_windows_drive_root(&normalized)
    {
        &normalized[..normalized.len() - 1]
    } else {
        normalized.as_str()
    };
    if candidate.starts_with('/') || is_windows_drive_prefix(candidate) {
        Some(PathBuf::from(candidate))
    } else {
        None
    }
}

fn strip_leading_slash_for_windows_drive(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        path[1..].to_owned()
    } else {
        path.to_owned()
    }
}

fn is_windows_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_windows_drive_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() == 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)? as u8;
            let lo = (bytes[i + 2] as char).to_digit(16)? as u8;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

struct SharedPtyState {
    info: PtySessionInfo,
    scrollback: VecDeque<u8>,
    max_scrollback_bytes: usize,
    utf8_carry: Vec<u8>,
    osc7: Osc7Tracker,
    next_seq: u64,
    subscribers: Vec<mpsc::Sender<PtyOutputChunk>>,
    /// `None` once nobody waits for the process any more.
    exit_watchers: Option<Vec<mpsc::Sender<i32>>>,
}

impl SharedPtyState {
    fn push_output(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let info = &mut self.info;
        self.osc7.feed(bytes, |cwd| {
            info.cwd = cwd;
        });
        let max_cap = self.max_scrollback_bytes;
        if max_cap > 0 {
            if bytes.len() >= max_cap {
                self.scrollback.clear();
                self.scrollback
                    .extend(bytes[bytes.len() - max_cap..].iter().copied());
            } else {
                let overflow = (self.scrollback.len() + bytes.len()).saturating_sub(max_cap);
                if overflow > 0 {
                    self.scrollback.drain(..overflow);
                }
                self.scrollback.extend(bytes.iter().copied());
            }
        }
        self.utf8_carry.extend_from_slice(bytes);
        let text = crate::runner::drain_valid_utf8(&mut self.utf8_carry);
        self.next_seq = self.next_seq.saturating_add(1);
        let chunk = PtyOutputChunk {
            session_id: self.info.session_id.clone(),
            seq: self.next_seq,
            data: bytes.to_vec(),
            text,
        };
        self.subscribers.retain(|tx| tx.send(chunk.clone()).is_ok());
    }

    fn output_closed(&mut self) {
        if !self.utf8_carry.is_empty() {
            let text = String::from_utf8_lossy(&self.utf8_carry).into_owned();
            self.utf8_carry.clear();
            if !text.is_empty() {
                self.next_seq = self.next_seq.saturating_add(1);
                let chunk = PtyOutputChunk {
                    session_id: self.info.session_id.clone(),
                    seq: self.next_seq,
                    data: Vec::new(),
                    text,
                };
                self.subscribers.retain(|tx| tx.send(chunk.clone()).is_ok());
            }
        }
        self.info.alive = false;
        self.subscribers.clear();
    }

    fn process_ended(&mut self, exit_code: Option<i32>) {
        let Some(watchers) = self.exit_watchers.take() else {
            return;
        };
        self.info.exit_code = exit_code;
        if let Some(code) = exit_code {
            for watcher in watchers {
                let _ = watcher.send(code);
            }
        }
    }
}

enum ProcessCheck {
    Running,
    Ended(Option<i32>),
}

/// `check` waits up to the given time for the process. The state stays readable in between.
fn follow_process(state: &Mutex<SharedPtyState>, mut check: impl FnMut(Duration) -> ProcessCheck) {
    if let Ok(mut guard) = state.lock() {
        guard.output_closed();
    }
    let mut interval = Duration::from_millis(5);
    loop {
        let checked = check(interval);
        let Ok(mut guard) = state.lock() else {
            return;
        };
        if let ProcessCheck::Ended(exit_code) = checked {
            guard.process_ended(exit_code);
        }
        if guard.exit_watchers.is_none() {
            return;
        }
        drop(guard);
        interval = (interval * 2).min(MAX_EXIT_CHECK_INTERVAL);
    }
}

struct LivePtySession {
    state: Arc<Mutex<SharedPtyState>>,
    backend: Mutex<PlatformPtyBackend>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl LivePtySession {
    fn close(&self) {
        if let Ok(mut backend) = self.backend.lock() {
            backend.close_and_terminate();
        }
        if let Ok(mut state) = self.state.lock() {
            state.process_ended(None);
        }
        if let Ok(mut thread_slot) = self.reader_thread.lock()
            && let Some(handle) = thread_slot.take()
        {
            let _ = handle.join();
        }
        if let Ok(mut state) = self.state.lock() {
            state.info.alive = false;
            state.subscribers.clear();
        }
    }
}

impl Drop for LivePtySession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Manager for persistent interactive user PTY sessions (Win32 ConPTY on Windows,
/// POSIX PTY on Unix) with live output subscriptions, bounded scrollback, resizing,
/// and clean process-tree teardown.
#[derive(Debug)]
pub struct PtySessionManager {
    max_scrollback_bytes: usize,
    next_id: AtomicU64,
    sessions: Mutex<BTreeMap<String, Arc<LivePtySession>>>,
}

impl Default for PtySessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PtySessionManager {
    /// Creates a manager with [`DEFAULT_PTY_SCROLLBACK_BYTES`] (256 KiB) per session.
    pub fn new() -> Self {
        Self::with_max_scrollback_bytes(DEFAULT_PTY_SCROLLBACK_BYTES)
    }

    /// Creates a manager with an explicit bounded scrollback size in bytes per session.
    pub fn with_max_scrollback_bytes(max_scrollback_bytes: usize) -> Self {
        Self {
            max_scrollback_bytes: max_scrollback_bytes.max(1024),
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    /// Spawns a new interactive shell inside an OS PTY rooted at `cwd` (alias for [`Self::spawn_session`]).
    pub fn spawn(
        &self,
        cwd: &Path,
        shell: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> Result<PtySessionInfo, TerminalError> {
        self.spawn_session(cwd, shell, cols, rows)
    }

    /// Spawns a new interactive shell inside an OS PTY rooted at `cwd`.
    pub fn spawn_session(
        &self,
        cwd: &Path,
        shell: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> Result<PtySessionInfo, TerminalError> {
        if cols == 0 || rows == 0 {
            return Err(TerminalError::InvalidInput(
                "PTY cols and rows must be greater than zero".into(),
            ));
        }
        let canonical_cwd = cwd.canonicalize().map_err(|err| {
            TerminalError::InvalidInput(format!(
                "invalid PTY working directory `{}`: {err}",
                cwd.display()
            ))
        })?;
        let resolved_cwd = strip_windows_verbatim_prefix(canonical_cwd);
        if !resolved_cwd.is_dir() {
            return Err(TerminalError::InvalidInput(format!(
                "PTY working directory `{}` is not a directory",
                resolved_cwd.display()
            )));
        }

        let resolved_shell = resolve_shell(shell);
        let id_num = self.next_id.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("pty-{id_num}");

        let spawned = PlatformPtyBackend::spawn(&resolved_cwd, &resolved_shell, cols, rows)?;
        let info = PtySessionInfo {
            session_id: session_id.clone(),
            cwd: resolved_cwd,
            shell: resolved_shell,
            cols,
            rows,
            pid: spawned.pid,
            alive: true,
            exit_code: None,
        };

        let state = Arc::new(Mutex::new(SharedPtyState {
            info: info.clone(),
            scrollback: VecDeque::with_capacity(self.max_scrollback_bytes.min(64 * 1024)),
            max_scrollback_bytes: self.max_scrollback_bytes,
            utf8_carry: Vec::new(),
            osc7: Osc7Tracker::default(),
            next_seq: 0,
            subscribers: Vec::new(),
            exit_watchers: Some(Vec::new()),
        }));

        let reader_state = Arc::clone(&state);
        let reader_handle = spawned.reader;
        let reader_thread = std::thread::Builder::new()
            .name(format!("lilia-pty-read-{session_id}"))
            .spawn(move || {
                reader_handle.run_read_loop(reader_state);
            })
            .map_err(TerminalError::Io)?;

        let session = Arc::new(LivePtySession {
            state,
            backend: Mutex::new(spawned.backend),
            reader_thread: Mutex::new(Some(reader_thread)),
        });

        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| TerminalError::Pty("PTY session table lock poisoned".into()))?;
        sessions.insert(session_id, session);
        Ok(info)
    }

    /// Writes raw input bytes (keystrokes, commands, control sequences) to the PTY session.
    pub fn write_input(&self, session_id: &str, data: &[u8]) -> Result<(), TerminalError> {
        let session = self.lookup_session(session_id)?;
        let mut backend = session
            .backend
            .lock()
            .map_err(|_| TerminalError::Pty("PTY backend lock poisoned".into()))?;
        backend.write_input(data)
    }

    /// Resizes the PTY grid dimensions and notifies the child process (`ResizePseudoConsole` / `SIGWINCH`).
    pub fn resize(&self, session_id: &str, cols: u16, rows: u16) -> Result<(), TerminalError> {
        if cols == 0 || rows == 0 {
            return Err(TerminalError::InvalidInput(
                "PTY cols and rows must be greater than zero".into(),
            ));
        }
        let session = self.lookup_session(session_id)?;
        {
            let mut backend = session
                .backend
                .lock()
                .map_err(|_| TerminalError::Pty("PTY backend lock poisoned".into()))?;
            backend.resize(cols, rows)?;
        }
        if let Ok(mut state) = session.state.lock() {
            state.info.cols = cols;
            state.info.rows = rows;
        }
        Ok(())
    }

    /// Subscribes to live output chunks from the PTY session.
    pub fn subscribe_output(
        &self,
        session_id: &str,
    ) -> Result<PtyOutputSubscription, TerminalError> {
        let session = self.lookup_session(session_id)?;
        let (tx, rx) = mpsc::channel();
        let (exit_tx, exit) = mpsc::channel();
        let mut state = session
            .state
            .lock()
            .map_err(|_| TerminalError::Pty("PTY state lock poisoned".into()))?;
        if state.info.alive {
            state.subscribers.push(tx);
        }
        if let Some(code) = state.info.exit_code {
            let _ = exit_tx.send(code);
        } else if let Some(watchers) = state.exit_watchers.as_mut() {
            watchers.push(exit_tx);
        }
        Ok(PtyOutputSubscription { rx, exit })
    }

    /// Returns a UTF-8 snapshot of the bounded scrollback ring buffer for `session_id`.
    pub fn read_buffer(&self, session_id: &str) -> Result<String, TerminalError> {
        let bytes = self.read_buffer_bytes(session_id)?;
        let mut start = 0;
        while start < bytes.len() && start < 3 && (bytes[start] & 0xC0) == 0x80 {
            start += 1;
        }
        Ok(String::from_utf8_lossy(&bytes[start..]).into_owned())
    }

    /// Returns a raw byte snapshot of the bounded scrollback ring buffer for `session_id`.
    pub fn read_buffer_bytes(&self, session_id: &str) -> Result<Vec<u8>, TerminalError> {
        let session = self.lookup_session(session_id)?;
        let state = session
            .state
            .lock()
            .map_err(|_| TerminalError::Pty("PTY state lock poisoned".into()))?;
        let (a, b) = state.scrollback.as_slices();
        let mut out = Vec::with_capacity(a.len() + b.len());
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        Ok(out)
    }

    /// Returns snapshots for all tracked PTY sessions.
    pub fn list_sessions(&self) -> Vec<PtySessionInfo> {
        let sessions: Vec<Arc<LivePtySession>> = self
            .sessions
            .lock()
            .map(|map| map.values().cloned().collect())
            .unwrap_or_default();
        sessions
            .into_iter()
            .filter_map(|s| s.state.lock().ok().map(|st| st.info.clone()))
            .collect()
    }

    /// Returns the current metadata snapshot for a single PTY session, if present.
    pub fn get_session(&self, session_id: &str) -> Option<PtySessionInfo> {
        let session = self.lookup_session(session_id).ok()?;
        session.state.lock().ok().map(|st| st.info.clone())
    }

    /// Terminates the PTY shell process tree and removes the session cleanly.
    pub fn close_session(&self, session_id: &str) -> Result<(), TerminalError> {
        let removed = {
            let mut sessions = self
                .sessions
                .lock()
                .map_err(|_| TerminalError::Pty("PTY session table lock poisoned".into()))?;
            sessions.remove(session_id)
        };
        let Some(session) = removed else {
            return Err(TerminalError::SessionNotFound(session_id.to_owned()));
        };
        session.close();
        Ok(())
    }

    /// Terminates and closes all active PTY sessions.
    pub fn close_all(&self) {
        let drained: Vec<Arc<LivePtySession>> = self
            .sessions
            .lock()
            .map(|mut map| {
                let values: Vec<_> = map.values().cloned().collect();
                map.clear();
                values
            })
            .unwrap_or_default();
        for session in drained {
            session.close();
        }
    }

    fn lookup_session(&self, session_id: &str) -> Result<Arc<LivePtySession>, TerminalError> {
        let sessions = self
            .sessions
            .lock()
            .map_err(|_| TerminalError::Pty("PTY session table lock poisoned".into()))?;
        sessions
            .get(session_id)
            .cloned()
            .ok_or_else(|| TerminalError::SessionNotFound(session_id.to_owned()))
    }
}

impl Drop for PtySessionManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

impl std::fmt::Debug for LivePtySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LivePtySession").finish_non_exhaustive()
    }
}

fn resolve_shell(requested: Option<&str>) -> String {
    if let Some(shell) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(preset) = list_available_shells()
            .into_iter()
            .find(|p| p.id.eq_ignore_ascii_case(shell) && p.available)
        {
            return preset.program;
        }
        return shell.to_owned();
    }
    #[cfg(windows)]
    {
        std::env::var("COMSPEC")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "cmd.exe".to_owned())
    }
    #[cfg(unix)]
    {
        std::env::var("SHELL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".to_owned())
    }
    #[cfg(not(any(windows, unix)))]
    {
        "sh".to_owned()
    }
}

fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

struct SpawnedPlatformPty {
    pid: u32,
    backend: PlatformPtyBackend,
    reader: PlatformPtyReader,
}

// ============================================================================
// Windows Native ConPTY Backend (CreatePseudoConsole + Win32 JobObject)
// ============================================================================
#[cfg(windows)]
mod platform {
    use core::ffi::c_void;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{
        PTY_READ_CHUNK_BYTES, ProcessCheck, SharedPtyState, SpawnedPlatformPty, follow_process,
    };
    use crate::TerminalError;
    use crate::runner::win_job;

    const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: *mut c_void,
        h_std_output: *mut c_void,
        h_std_error: *mut c_void,
    }

    #[repr(C)]
    struct StartupInfoExW {
        startup_info: StartupInfoW,
        lp_attribute_list: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: *mut c_void,
        h_thread: *mut c_void,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(
            h_read_pipe: *mut *mut c_void,
            h_write_pipe: *mut *mut c_void,
            lp_pipe_attributes: *mut c_void,
            n_size: u32,
        ) -> i32;
        fn CreatePseudoConsole(
            size: Coord,
            h_input: *mut c_void,
            h_output: *mut c_void,
            dw_flags: u32,
            ph_pc: *mut *mut c_void,
        ) -> i32;
        fn ResizePseudoConsole(h_pc: *mut c_void, size: Coord) -> i32;
        fn ClosePseudoConsole(h_pc: *mut c_void);
        fn InitializeProcThreadAttributeList(
            lp_attribute_list: *mut c_void,
            dw_attribute_count: u32,
            dw_flags: u32,
            lp_size: *mut usize,
        ) -> i32;
        fn UpdateProcThreadAttribute(
            lp_attribute_list: *mut c_void,
            dw_flags: u32,
            attribute: usize,
            lp_value: *mut c_void,
            cb_size: usize,
            lp_previous_value: *mut c_void,
            lp_return_size: *mut usize,
        ) -> i32;
        fn DeleteProcThreadAttributeList(lp_attribute_list: *mut c_void);
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *mut c_void,
            lp_thread_attributes: *mut c_void,
            b_inherit_handles: i32,
            dw_creation_flags: u32,
            lp_environment: *mut c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *mut StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> i32;
        fn WriteFile(
            h_file: *mut c_void,
            lp_buffer: *const u8,
            n_number_of_bytes_to_write: u32,
            lp_number_of_bytes_written: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn ReadFile(
            h_file: *mut c_void,
            lp_buffer: *mut u8,
            n_number_of_bytes_to_read: u32,
            lp_number_of_bytes_read: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
        fn GetExitCodeProcess(h_process: *mut c_void, lp_exit_code: *mut u32) -> i32;
        fn DuplicateHandle(
            h_source_process_handle: *mut c_void,
            h_source_handle: *mut c_void,
            h_target_process_handle: *mut c_void,
            lp_target_handle: *mut *mut c_void,
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_options: u32,
        ) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub(super) struct PlatformPtyBackend {
        hpc: *mut c_void,
        input_write: *mut c_void,
        job_handle: *mut c_void,
        process_handle: *mut c_void,
        thread_handle: *mut c_void,
        closed: bool,
    }

    unsafe impl Send for PlatformPtyBackend {}

    pub(super) struct PlatformPtyReader {
        output_read: *mut c_void,
        process_handle_dup: *mut c_void,
    }

    unsafe impl Send for PlatformPtyReader {}

    impl PlatformPtyReader {
        pub(super) fn run_read_loop(self, state: Arc<Mutex<SharedPtyState>>) {
            let mut buf = [0u8; PTY_READ_CHUNK_BYTES];
            loop {
                let mut bytes_read: u32 = 0;
                let ok = unsafe {
                    ReadFile(
                        self.output_read,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        &mut bytes_read,
                        null_mut(),
                    )
                };
                if ok == 0 || bytes_read == 0 {
                    break;
                }
                if let Ok(mut guard) = state.lock() {
                    guard.push_output(&buf[..bytes_read as usize]);
                }
            }

            if !self.output_read.is_null() {
                unsafe {
                    CloseHandle(self.output_read);
                }
            }
            follow_process(&state, |wait| self.check_process(wait));
            if !self.process_handle_dup.is_null() {
                unsafe {
                    CloseHandle(self.process_handle_dup);
                }
            }
        }

        fn check_process(&self, wait: Duration) -> ProcessCheck {
            if self.process_handle_dup.is_null() {
                return ProcessCheck::Ended(None);
            }
            unsafe {
                match WaitForSingleObject(self.process_handle_dup, wait.as_millis() as u32) {
                    WAIT_OBJECT_0 => {
                        let mut raw_code: u32 = 0;
                        let known = GetExitCodeProcess(self.process_handle_dup, &mut raw_code);
                        ProcessCheck::Ended((known != 0).then_some(raw_code as i32))
                    }
                    WAIT_TIMEOUT => ProcessCheck::Running,
                    _ => ProcessCheck::Ended(None),
                }
            }
        }
    }

    fn format_windows_pty_command(shell: &str) -> String {
        let trimmed = shell.trim();
        let unquoted = trimmed.trim_matches('"');
        let has_flags = trimmed.contains(" /") || trimmed.contains(" -");
        let file_name = Path::new(unquoted)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let is_bare_cmd = !has_flags
            && (file_name.eq_ignore_ascii_case("cmd.exe") || file_name.eq_ignore_ascii_case("cmd"));
        let is_bare_ps = !has_flags
            && (file_name.eq_ignore_ascii_case("powershell.exe")
                || file_name.eq_ignore_ascii_case("powershell")
                || file_name.eq_ignore_ascii_case("pwsh.exe")
                || file_name.eq_ignore_ascii_case("pwsh"));
        let quoted = if trimmed.contains(' ') && !trimmed.starts_with('"') {
            format!("\"{trimmed}\"")
        } else {
            trimmed.to_owned()
        };
        if is_bare_cmd {
            format!("{quoted} /K chcp 65001>nul")
        } else if is_bare_ps {
            format!(
                "{quoted} -NoLogo -NoExit -Command \"[Console]::InputEncoding = [System.Text.Encoding]::UTF8; [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; chcp 65001 > $null\""
            )
        } else {
            quoted
        }
    }

    impl PlatformPtyBackend {
        pub(super) fn spawn(
            cwd: &Path,
            shell: &str,
            cols: u16,
            rows: u16,
        ) -> Result<SpawnedPlatformPty, TerminalError> {
            let mut pty_in_read: *mut c_void = null_mut();
            let mut pty_in_write: *mut c_void = null_mut();
            let mut pty_out_read: *mut c_void = null_mut();
            let mut pty_out_write: *mut c_void = null_mut();

            if unsafe { CreatePipe(&mut pty_in_read, &mut pty_in_write, null_mut(), 0) } == 0 {
                return Err(TerminalError::Io(io::Error::last_os_error()));
            }
            if unsafe { CreatePipe(&mut pty_out_read, &mut pty_out_write, null_mut(), 0) } == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    CloseHandle(pty_in_read);
                    CloseHandle(pty_in_write);
                }
                return Err(TerminalError::Io(err));
            }

            let size = Coord {
                x: cols.min(i16::MAX as u16) as i16,
                y: rows.min(i16::MAX as u16) as i16,
            };
            let mut hpc: *mut c_void = null_mut();
            let hr = unsafe { CreatePseudoConsole(size, pty_in_read, pty_out_write, 0, &mut hpc) };
            // Per ConPTY docs, close the pseudoconsole-side pipe endpoints after CreatePseudoConsole.
            unsafe {
                CloseHandle(pty_in_read);
                CloseHandle(pty_out_write);
            }
            if hr != 0 || hpc.is_null() {
                unsafe {
                    CloseHandle(pty_in_write);
                    CloseHandle(pty_out_read);
                }
                return Err(TerminalError::Pty(format!(
                    "CreatePseudoConsole failed with HRESULT 0x{:08x}",
                    hr as u32
                )));
            }

            let mut attr_size: usize = 0;
            unsafe {
                InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_size);
            }
            let mut attr_buf = vec![0u8; attr_size.max(64)];
            let attr_list = attr_buf.as_mut_ptr().cast::<c_void>();
            if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    ClosePseudoConsole(hpc);
                    CloseHandle(pty_in_write);
                    CloseHandle(pty_out_read);
                }
                return Err(TerminalError::Io(err));
            }

            if unsafe {
                UpdateProcThreadAttribute(
                    attr_list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                    hpc,
                    size_of::<*mut c_void>(),
                    null_mut(),
                    null_mut(),
                )
            } == 0
            {
                let err = io::Error::last_os_error();
                unsafe {
                    DeleteProcThreadAttributeList(attr_list);
                    ClosePseudoConsole(hpc);
                    CloseHandle(pty_in_write);
                    CloseHandle(pty_out_read);
                }
                return Err(TerminalError::Io(err));
            }

            let mut si: StartupInfoExW = unsafe { zeroed() };
            si.startup_info.cb = size_of::<StartupInfoExW>() as u32;
            // Clear inherited redirected stdio handles so the child attaches its stdin/stdout/stderr
            // to the PseudoConsole's CONIN$/CONOUT$ instead of the parent process's pipes.
            si.startup_info.dw_flags = STARTF_USESTDHANDLES;
            si.startup_info.h_std_input = null_mut();
            si.startup_info.h_std_output = null_mut();
            si.startup_info.h_std_error = null_mut();
            si.lp_attribute_list = attr_list;

            let formatted_shell = format_windows_pty_command(shell);
            let mut cmd_utf16: Vec<u16> = formatted_shell
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let cwd_utf16: Vec<u16> = cwd
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            let mut env = crate::env::filtered_environment();
            env.insert("TERM".to_owned(), "xterm-256color".to_owned());
            env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
            let mut env_block = crate::env::encode_windows_utf16_env_block(&env);

            let mut pi: ProcessInformation = unsafe { zeroed() };
            let created = unsafe {
                CreateProcessW(
                    null(),
                    cmd_utf16.as_mut_ptr(),
                    null_mut(),
                    null_mut(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    env_block.as_mut_ptr().cast::<c_void>(),
                    cwd_utf16.as_ptr(),
                    &mut si.startup_info,
                    &mut pi,
                )
            };
            unsafe {
                DeleteProcThreadAttributeList(attr_list);
            }
            if created == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    ClosePseudoConsole(hpc);
                    CloseHandle(pty_in_write);
                    CloseHandle(pty_out_read);
                }
                return Err(TerminalError::Spawn {
                    program: shell.to_owned(),
                    source: err,
                });
            }

            // Attach the ConPTY shell process to a kill-on-close Win32 JobObject so
            // closing/dropping the session kills the entire shell process tree.
            let job_handle = match win_job::create_kill_on_close_job() {
                Ok(job) => {
                    if win_job::assign_process(job, pi.h_process).is_ok() {
                        job
                    } else {
                        win_job::close_only(job);
                        null_mut()
                    }
                }
                Err(_) => null_mut(),
            };

            let mut dup_proc: *mut c_void = null_mut();
            const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;
            unsafe {
                let cur = GetCurrentProcess();
                let _ = DuplicateHandle(
                    cur,
                    pi.h_process,
                    cur,
                    &mut dup_proc,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                );
            }

            Ok(SpawnedPlatformPty {
                pid: pi.dw_process_id,
                backend: Self {
                    hpc,
                    input_write: pty_in_write,
                    job_handle,
                    process_handle: pi.h_process,
                    thread_handle: pi.h_thread,
                    closed: false,
                },
                reader: PlatformPtyReader {
                    output_read: pty_out_read,
                    process_handle_dup: dup_proc,
                },
            })
        }

        pub(super) fn write_input(&mut self, data: &[u8]) -> Result<(), TerminalError> {
            if self.closed || self.input_write.is_null() {
                return Err(TerminalError::Pty("PTY session is closed".into()));
            }
            let mut offset = 0;
            while offset < data.len() {
                let remaining = &data[offset..];
                let to_write = remaining.len().min(u32::MAX as usize) as u32;
                let mut written: u32 = 0;
                let ok = unsafe {
                    WriteFile(
                        self.input_write,
                        remaining.as_ptr(),
                        to_write,
                        &mut written,
                        null_mut(),
                    )
                };
                if ok == 0 {
                    return Err(TerminalError::Io(io::Error::last_os_error()));
                }
                if written == 0 {
                    return Err(TerminalError::Pty(
                        "short write (0 bytes) to ConPTY input pipe".into(),
                    ));
                }
                offset += written as usize;
            }
            Ok(())
        }

        pub(super) fn resize(&mut self, cols: u16, rows: u16) -> Result<(), TerminalError> {
            if self.closed || self.hpc.is_null() {
                return Err(TerminalError::Pty("PTY session is closed".into()));
            }
            let size = Coord {
                x: cols.min(i16::MAX as u16) as i16,
                y: rows.min(i16::MAX as u16) as i16,
            };
            let hr = unsafe { ResizePseudoConsole(self.hpc, size) };
            if hr != 0 {
                return Err(TerminalError::Pty(format!(
                    "ResizePseudoConsole failed with HRESULT 0x{:08x}",
                    hr as u32
                )));
            }
            Ok(())
        }

        pub(super) fn close_and_terminate(&mut self) {
            if self.closed {
                return;
            }
            self.closed = true;

            if !self.job_handle.is_null() {
                win_job::terminate_and_close(self.job_handle);
                self.job_handle = null_mut();
            }
            if !self.input_write.is_null() {
                unsafe {
                    CloseHandle(self.input_write);
                }
                self.input_write = null_mut();
            }
            if !self.hpc.is_null() {
                unsafe {
                    ClosePseudoConsole(self.hpc);
                }
                self.hpc = null_mut();
            }
            if !self.thread_handle.is_null() {
                unsafe {
                    CloseHandle(self.thread_handle);
                }
                self.thread_handle = null_mut();
            }
            if !self.process_handle.is_null() {
                unsafe {
                    CloseHandle(self.process_handle);
                }
                self.process_handle = null_mut();
            }
        }
    }

    impl Drop for PlatformPtyBackend {
        fn drop(&mut self) {
            self.close_and_terminate();
        }
    }
}

// ============================================================================
// Unix POSIX PTY Backend (/dev/ptmx + setsid/TIOCSCTTY + killpg)
// ============================================================================
#[cfg(unix)]
mod platform {
    use std::ffi::{CStr, OsStr};
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{
        PTY_READ_CHUNK_BYTES, ProcessCheck, SharedPtyState, SpawnedPlatformPty, follow_process,
    };
    use crate::TerminalError;

    #[cfg(target_os = "macos")]
    const O_NOCTTY: i32 = 0x20000;
    #[cfg(not(target_os = "macos"))]
    const O_NOCTTY: i32 = 0x100;

    #[cfg(target_os = "macos")]
    const TIOCSWINSZ: u64 = 0x8008_7467;
    #[cfg(not(target_os = "macos"))]
    const TIOCSWINSZ: u64 = 0x5414;

    #[cfg(target_os = "macos")]
    const TIOCSCTTY: u64 = 0x2000_7461;
    #[cfg(not(target_os = "macos"))]
    const TIOCSCTTY: u64 = 0x540E;

    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }

    unsafe extern "C" {
        fn grantpt(fd: i32) -> i32;
        fn unlockpt(fd: i32) -> i32;
        fn ptsname(fd: i32) -> *const core::ffi::c_char;
        fn setsid() -> i32;
        fn ioctl(fd: i32, request: u64, ...) -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
    }

    pub(super) struct PlatformPtyBackend {
        master_write: Option<File>,
        child: Arc<Mutex<Option<Child>>>,
        pgid: i32,
        closed: bool,
    }

    pub(super) struct PlatformPtyReader {
        master_read: File,
        child: Arc<Mutex<Option<Child>>>,
    }

    impl PlatformPtyReader {
        pub(super) fn run_read_loop(mut self, state: Arc<Mutex<SharedPtyState>>) {
            let mut buf = [0u8; PTY_READ_CHUNK_BYTES];
            loop {
                match self.master_read.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = state.lock() {
                            guard.push_output(&buf[..n]);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            follow_process(&state, |wait| self.check_process(wait));
        }

        fn check_process(&self, wait: Duration) -> ProcessCheck {
            {
                let Ok(mut guard) = self.child.lock() else {
                    return ProcessCheck::Ended(None);
                };
                let Some(child) = guard.as_mut() else {
                    return ProcessCheck::Ended(None);
                };
                let ended = match child.try_wait() {
                    Ok(None) => None,
                    Ok(Some(status)) => Some(status.code()),
                    Err(_) => Some(None),
                };
                if let Some(exit_code) = ended {
                    *guard = None;
                    return ProcessCheck::Ended(exit_code);
                }
            }
            std::thread::sleep(wait);
            ProcessCheck::Running
        }
    }

    impl PlatformPtyBackend {
        pub(super) fn spawn(
            cwd: &Path,
            shell: &str,
            cols: u16,
            rows: u16,
        ) -> Result<SpawnedPlatformPty, TerminalError> {
            // Handles that std opens or clones are not passed on to other programs.
            let open_terminal = |path: &OsStr| {
                File::options()
                    .read(true)
                    .write(true)
                    .custom_flags(O_NOCTTY)
                    .open(path)
            };
            let master = open_terminal(OsStr::new("/dev/ptmx"))?;
            let master_fd = master.as_raw_fd();
            if unsafe { grantpt(master_fd) } != 0 || unsafe { unlockpt(master_fd) } != 0 {
                return Err(TerminalError::Io(io::Error::last_os_error()));
            }
            let slave_name = unsafe { ptsname(master_fd) };
            if slave_name.is_null() {
                return Err(TerminalError::Io(io::Error::last_os_error()));
            }
            let slave_name = unsafe { CStr::from_ptr(slave_name) };
            let slave = open_terminal(OsStr::from_bytes(slave_name.to_bytes()))?;

            let ws = Winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            unsafe {
                ioctl(master_fd, TIOCSWINSZ, &ws);
            }

            let filtered_env = crate::env::filtered_environment();
            let mut cmd = Command::new(shell);
            cmd.current_dir(cwd)
                .env_clear()
                .envs(filtered_env)
                .env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor")
                .stdin(slave.try_clone()?)
                .stdout(slave.try_clone()?)
                .stderr(slave);
            unsafe {
                cmd.pre_exec(|| {
                    if setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    let _ = ioctl(0, TIOCSCTTY, 0);
                    Ok(())
                });
            }

            let master_read = master.try_clone()?;
            let child = cmd.spawn().map_err(|source| TerminalError::Spawn {
                program: shell.to_owned(),
                source,
            })?;
            let pid = child.id();
            let shared_child = Arc::new(Mutex::new(Some(child)));

            Ok(SpawnedPlatformPty {
                pid,
                backend: Self {
                    master_write: Some(master),
                    child: Arc::clone(&shared_child),
                    pgid: i32::try_from(pid).unwrap_or(0),
                    closed: false,
                },
                reader: PlatformPtyReader {
                    master_read,
                    child: shared_child,
                },
            })
        }

        pub(super) fn write_input(&mut self, data: &[u8]) -> Result<(), TerminalError> {
            let Some(file) = self.master_write.as_mut() else {
                return Err(TerminalError::Pty("PTY session is closed".into()));
            };
            file.write_all(data)?;
            file.flush()?;
            Ok(())
        }

        pub(super) fn resize(&mut self, cols: u16, rows: u16) -> Result<(), TerminalError> {
            let Some(file) = self.master_write.as_ref() else {
                return Err(TerminalError::Pty("PTY session is closed".into()));
            };
            let ws = Winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            if unsafe { ioctl(file.as_raw_fd(), TIOCSWINSZ, &ws) } != 0 {
                return Err(TerminalError::Io(io::Error::last_os_error()));
            }
            Ok(())
        }

        pub(super) fn close_and_terminate(&mut self) {
            if self.closed {
                return;
            }
            self.closed = true;
            const SIGKILL: i32 = 9;
            if self.pgid > 0 {
                unsafe {
                    kill(-self.pgid, SIGKILL);
                }
            }
            if let Ok(mut guard) = self.child.lock()
                && let Some(mut child) = guard.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            self.master_write = None;
        }
    }

    impl Drop for PlatformPtyBackend {
        fn drop(&mut self) {
            self.close_and_terminate();
        }
    }
}

use platform::{PlatformPtyBackend, PlatformPtyReader};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_pty_state_preserves_split_multibyte_utf8_across_chunks() {
        let (tx, rx) = mpsc::channel();
        let mut state = SharedPtyState {
            info: PtySessionInfo {
                session_id: "pty-utf8".into(),
                cwd: PathBuf::from("."),
                shell: "sh".into(),
                cols: 80,
                rows: 24,
                pid: 1,
                alive: true,
                exit_code: None,
            },
            scrollback: VecDeque::new(),
            max_scrollback_bytes: 1024,
            utf8_carry: Vec::new(),
            osc7: Osc7Tracker::default(),
            next_seq: 0,
            subscribers: vec![tx],
            exit_watchers: None,
        };

        let sample = "你好世界🚀UTF8";
        let raw = sample.as_bytes();
        // Split right in the middle of 3-byte CJK and 4-byte emoji characters.
        state.push_output(&raw[..4]);
        state.push_output(&raw[4..10]);
        state.push_output(&raw[10..14]);
        state.push_output(&raw[14..]);

        let mut combined = String::new();
        while let Ok(chunk) = rx.try_recv() {
            combined.push_str(&chunk.text);
        }
        assert_eq!(combined, sample);
        assert!(!combined.contains('\u{FFFD}'));
    }

    #[test]
    fn shared_pty_state_updates_cwd_from_osc7_bel_and_st_across_chunks() {
        let mut state = SharedPtyState {
            info: PtySessionInfo {
                session_id: "pty-osc7".into(),
                cwd: PathBuf::from("/initial"),
                shell: "sh".into(),
                cols: 80,
                rows: 24,
                pid: 1,
                alive: true,
                exit_code: None,
            },
            scrollback: VecDeque::new(),
            max_scrollback_bytes: 1024,
            utf8_carry: Vec::new(),
            osc7: Osc7Tracker::default(),
            next_seq: 0,
            subscribers: Vec::new(),
            exit_watchers: None,
        };

        // 1. BEL terminator split across chunks with percent-encoded space.
        state.push_output(b"prompt$ \x1b]7;file://local");
        assert_eq!(state.info.cwd, PathBuf::from("/initial"));
        state.push_output(b"host/workspace/my%20app\x07ready");
        assert_eq!(state.info.cwd, PathBuf::from("/workspace/my app"));

        // 2. ST (\x1b\\) terminator with Windows drive path.
        state.push_output(b"\x1b]7;file:///C:/Users/dev/Lilia");
        state.push_output(b"Code/\x1b\\");
        assert_eq!(state.info.cwd, PathBuf::from("C:/Users/dev/LiliaCode"));

        // 3. Non-7 OSC sequence does not alter cwd.
        state.push_output(b"\x1b]0;Window Title\x07");
        assert_eq!(state.info.cwd, PathBuf::from("C:/Users/dev/LiliaCode"));

        // 4. UTF-8 CJK characters containing 0x9c/0x9d continuation bytes ("本", "作", "权")
        // must never be swallowed as C1 OSC triggers or terminators.
        state.push_output("输出包含本作权文本".as_bytes());
        assert_eq!(state.info.cwd, PathBuf::from("C:/Users/dev/LiliaCode"));

        // 5. Remote OSC 7 hostnames are ignored while RFC 8089 UNC paths are preserved.
        state.push_output(b"\x1b]7;file://remote-ssh-host/home/user/repo\x07");
        assert_eq!(state.info.cwd, PathBuf::from("C:/Users/dev/LiliaCode"));
        state.push_output(b"\x1b]7;file:////fileserver/share/proj\x07");
        assert_eq!(state.info.cwd, PathBuf::from("//fileserver/share/proj"));
    }
}
