use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::TerminalError;

/// Default bounded scrollback buffer capacity per interactive PTY session (256 KiB).
pub const DEFAULT_PTY_SCROLLBACK_BYTES: usize = 256 * 1024;
const PTY_READ_CHUNK_BYTES: usize = 4 * 1024;
const MAX_WAITING_INPUT_BYTES: usize = 8 * 1024 * 1024;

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

/// What a live PTY session reports. The subscription ends once both its shell and its output have
/// ended, in either order, or the session is closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtyEvent {
    Output(PtyOutputChunk),
    /// The session counts as ended. Comes again if the exit code is known only later.
    Ended {
        exit_code: Option<i32>,
    },
}

/// Live subscription to a PTY session's stdout/stderr stream.
#[derive(Debug)]
pub struct PtyOutputSubscription {
    rx: mpsc::Receiver<PtyEvent>,
}

impl PtyOutputSubscription {
    /// Blocks until the next PTY event arrives or the session closes.
    pub fn recv(&self) -> Result<PtyEvent, mpsc::RecvError> {
        self.rx.recv()
    }

    /// Waits up to `timeout` for the next PTY event.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<PtyEvent, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Attempts to read the next PTY event without blocking.
    pub fn try_recv(&self) -> Result<PtyEvent, mpsc::TryRecvError> {
        self.rx.try_recv()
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
    subscribers: Vec<mpsc::Sender<PtyEvent>>,
    output_open: bool,
    shell_running: bool,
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
        self.report(PtyEvent::Output(chunk));
    }

    fn report(&mut self, event: PtyEvent) {
        self.subscribers.retain(|tx| tx.send(event.clone()).is_ok());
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
                self.report(PtyEvent::Output(chunk));
            }
        }
        self.output_open = false;
        self.ended(false);
    }

    fn shell_ended(&mut self, exit_code: Option<i32>) {
        if !self.shell_running {
            return;
        }
        self.shell_running = false;
        self.info.exit_code = exit_code;
        self.ended(exit_code.is_some());
    }

    fn ended(&mut self, code_is_new: bool) {
        if self.info.alive || code_is_new {
            self.info.alive = false;
            self.report(PtyEvent::Ended {
                exit_code: self.info.exit_code,
            });
        }
        if !self.output_open && !self.shell_running {
            self.subscribers.clear();
        }
    }
}

/// Input that the programs in the terminal have not taken yet. A thread of its own passes it on,
/// so that nobody waits for a program that does not read.
#[derive(Default)]
struct InputQueue {
    input: Mutex<WaitingInput>,
    changed: Condvar,
}

#[derive(Default)]
struct WaitingInput {
    bytes: VecDeque<u8>,
    closed: bool,
}

impl InputQueue {
    fn lock(&self) -> MutexGuard<'_, WaitingInput> {
        self.input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Waits for input. `None` once the queue is closed.
    fn next(&self) -> Option<MutexGuard<'_, WaitingInput>> {
        let input = self
            .changed
            .wait_while(self.lock(), |input| input.bytes.is_empty() && !input.closed)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (!input.closed).then_some(input)
    }

    fn close(&self) {
        *self.lock() = WaitingInput {
            bytes: VecDeque::new(),
            closed: true,
        };
        self.changed.notify_all();
    }
}

/// The keys with which the terminal interrupts, quits or suspends its program at the moment.
#[derive(Default)]
struct SignalKeys {
    keys: Vec<u8>,
    discard_input: bool,
}

/// Longer input is text that was pasted or composed.
fn is_key_press(input: &[u8]) -> bool {
    matches!(input, [] | [_] | [0x1b, _])
}

/// Text must not act as a key. A program that asked for marked pastes and handles the keys itself
/// gets the text as it is.
fn without_signal_keys(text: &[u8], active: &[u8]) -> Vec<u8> {
    const USUAL: [u8; 3] = [0x03, 0x1a, 0x1c];
    let marked = text.starts_with(b"\x1b[200~");
    let mut text = text.to_vec();
    text.retain(|byte| !active.contains(byte) && (marked || !USUAL.contains(byte)));
    text
}

struct LivePtySession {
    input: Arc<InputQueue>,
    state: Arc<Mutex<SharedPtyState>>,
    backend: Mutex<PlatformPtyBackend>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl LivePtySession {
    fn start_thread(
        &self,
        name: String,
        run: impl FnOnce() + Send + 'static,
    ) -> Result<(), TerminalError> {
        let thread = std::thread::Builder::new().name(name).spawn(run)?;
        if let Ok(mut threads) = self.threads.lock() {
            threads.push(thread);
        }
        Ok(())
    }

    fn write_input(&self, data: &[u8]) -> Result<(), TerminalError> {
        let backend = self
            .backend
            .lock()
            .map_err(|_| TerminalError::Pty("PTY backend lock poisoned".into()))?;
        let mut waiting = self.input.lock();
        if waiting.closed {
            return Err(TerminalError::Pty("PTY session is closed".into()));
        }
        let keys = backend.signal_keys();
        let text;
        let data = if is_key_press(data) {
            // Such a key discards what was not read before it, as the terminal itself does. Behind
            // that input it would never arrive.
            if keys.discard_input && data.iter().any(|byte| keys.keys.contains(byte)) {
                waiting.bytes.clear();
                backend.discard_unread_input();
            }
            data
        } else {
            text = without_signal_keys(data, &keys.keys);
            &text
        };
        if waiting.bytes.len() + data.len() > MAX_WAITING_INPUT_BYTES {
            return Err(TerminalError::TooMuchInput);
        }
        waiting.bytes.extend(data);
        self.input.changed.notify_all();
        Ok(())
    }

    fn close(&self) {
        self.input.close();
        if let Ok(mut backend) = self.backend.lock() {
            let shell_ended = backend.terminate();
            if let Ok(mut threads) = self.threads.lock() {
                // A shell that cannot be ended is not waited for.
                for thread in threads.drain(..).filter(|_| shell_ended) {
                    let _ = thread.join();
                }
            }
            backend.release();
        }
        if let Ok(mut state) = self.state.lock() {
            state.shell_ended(None);
            state.output_closed();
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
            output_open: true,
            shell_running: true,
        }));

        let session = Arc::new(LivePtySession {
            input: Arc::default(),
            state: Arc::clone(&state),
            backend: Mutex::new(spawned.backend),
            threads: Mutex::new(Vec::new()),
        });
        let reader_state = Arc::clone(&state);
        let reader = spawned.reader;
        session.start_thread(format!("lilia-pty-read-{session_id}"), move || {
            reader.run_read_loop(&reader_state);
            if let Ok(mut state) = reader_state.lock() {
                state.output_closed();
            }
        })?;
        let input = Arc::clone(&session.input);
        let writer = spawned.writer;
        session.start_thread(format!("lilia-pty-write-{session_id}"), move || {
            writer.run_write_loop(&input);
            input.close();
        })?;
        let shell = spawned.shell;
        session.start_thread(format!("lilia-pty-wait-{session_id}"), move || {
            let exit_code = shell.wait();
            if let Ok(mut state) = state.lock() {
                state.shell_ended(exit_code);
            }
        })?;

        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| TerminalError::Pty("PTY session table lock poisoned".into()))?;
        sessions.insert(session_id, session);
        Ok(info)
    }

    /// Passes raw input bytes (keystrokes, commands, control sequences) to the PTY session, in
    /// order and without waiting until they are read. Either all of `data` is taken or nothing.
    /// Pasted text loses the characters that would interrupt, quit or suspend the program.
    pub fn write_input(&self, session_id: &str, data: &[u8]) -> Result<(), TerminalError> {
        self.lookup_session(session_id)?.write_input(data)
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
        let mut state = session
            .state
            .lock()
            .map_err(|_| TerminalError::Pty("PTY state lock poisoned".into()))?;
        if !state.info.alive {
            let _ = tx.send(PtyEvent::Ended {
                exit_code: state.info.exit_code,
            });
        }
        if state.output_open || state.shell_running {
            state.subscribers.push(tx);
        }
        Ok(PtyOutputSubscription { rx })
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
    writer: PlatformPtyWriter,
    shell: PlatformShell,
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
    use std::sync::Mutex;

    use super::{InputQueue, PTY_READ_CHUNK_BYTES, SharedPtyState, SignalKeys, SpawnedPlatformPty};
    use crate::TerminalError;
    use crate::runner::win_job;

    const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const WAIT_OBJECT_0: u32 = 0;
    const INFINITE: u32 = u32::MAX;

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
        fn TerminateProcess(h_process: *mut c_void, u_exit_code: u32) -> i32;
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
        job_handle: *mut c_void,
        process_handle: *mut c_void,
        thread_handle: *mut c_void,
        closed: bool,
    }

    unsafe impl Send for PlatformPtyBackend {}

    pub(super) struct PlatformPtyReader {
        output_read: *mut c_void,
    }

    unsafe impl Send for PlatformPtyReader {}

    pub(super) struct PlatformPtyWriter {
        input_write: *mut c_void,
    }

    unsafe impl Send for PlatformPtyWriter {}

    impl PlatformPtyWriter {
        /// Closing the pseudo console ends a write that waits for room.
        pub(super) fn run_write_loop(self, queue: &InputQueue) {
            while let Some(mut waiting) = queue.next() {
                let count = waiting.bytes.len().min(PTY_READ_CHUNK_BYTES);
                let chunk: Vec<u8> = waiting.bytes.drain(..count).collect();
                drop(waiting);
                let mut rest = chunk.as_slice();
                while !rest.is_empty() {
                    let mut written: u32 = 0;
                    let ok = unsafe {
                        WriteFile(
                            self.input_write,
                            rest.as_ptr(),
                            rest.len() as u32,
                            &mut written,
                            null_mut(),
                        )
                    };
                    if ok == 0 || written == 0 {
                        return;
                    }
                    rest = &rest[written as usize..];
                }
            }
        }
    }

    impl Drop for PlatformPtyWriter {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.input_write);
            }
        }
    }

    pub(super) struct PlatformShell {
        process_handle: *mut c_void,
    }

    unsafe impl Send for PlatformShell {}

    impl PlatformShell {
        pub(super) fn wait(self) -> Option<i32> {
            unsafe {
                let mut raw_code: u32 = 0;
                let known = WaitForSingleObject(self.process_handle, INFINITE) == WAIT_OBJECT_0
                    && GetExitCodeProcess(self.process_handle, &mut raw_code) != 0;
                CloseHandle(self.process_handle);
                known.then_some(raw_code as i32)
            }
        }
    }

    impl PlatformPtyReader {
        pub(super) fn run_read_loop(self, state: &Mutex<SharedPtyState>) {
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
            let duplicated = unsafe {
                let cur = GetCurrentProcess();
                DuplicateHandle(
                    cur,
                    pi.h_process,
                    cur,
                    &mut dup_proc,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            let backend = Self {
                hpc,
                job_handle,
                process_handle: pi.h_process,
                thread_handle: pi.h_thread,
                closed: false,
            };
            let writer = PlatformPtyWriter {
                input_write: pty_in_write,
            };
            if duplicated == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    CloseHandle(pty_out_read);
                }
                return Err(TerminalError::Io(err));
            }

            Ok(SpawnedPlatformPty {
                pid: pi.dw_process_id,
                backend,
                reader: PlatformPtyReader {
                    output_read: pty_out_read,
                },
                writer,
                shell: PlatformShell {
                    process_handle: dup_proc,
                },
            })
        }

        pub(super) fn signal_keys(&self) -> SignalKeys {
            SignalKeys::default()
        }

        pub(super) fn discard_unread_input(&self) {}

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

        /// Says whether the shell has ended.
        pub(super) fn terminate(&mut self) -> bool {
            const LONGEST_WAIT_MS: u32 = 3_000;
            if self.closed {
                return true;
            }
            self.closed = true;

            if !self.job_handle.is_null() {
                win_job::terminate_and_close(self.job_handle);
                self.job_handle = null_mut();
            } else if !self.process_handle.is_null() {
                unsafe {
                    TerminateProcess(self.process_handle, 1);
                }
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
            if self.process_handle.is_null() {
                return true;
            }
            let waited = unsafe { WaitForSingleObject(self.process_handle, LONGEST_WAIT_MS) };
            unsafe {
                CloseHandle(self.process_handle);
            }
            self.process_handle = null_mut();
            waited == WAIT_OBJECT_0
        }

        pub(super) fn release(&mut self) {}
    }

    impl Drop for PlatformPtyBackend {
        fn drop(&mut self) {
            self.terminate();
        }
    }
}

// ============================================================================
// Unix POSIX PTY Backend (/dev/ptmx + setsid/TIOCSCTTY)
// ============================================================================
#[cfg(unix)]
mod platform {
    use std::collections::BTreeSet;
    use std::ffi::{CStr, OsStr, OsString, c_char};
    use std::fs::File;
    use std::io::{self, PipeReader, PipeWriter, Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command};
    use std::sync::Mutex;

    use super::{InputQueue, PTY_READ_CHUNK_BYTES, SharedPtyState, SignalKeys, SpawnedPlatformPty};
    use crate::TerminalError;

    #[cfg(target_os = "macos")]
    const O_NOCTTY: i32 = 0x20000;
    #[cfg(not(target_os = "macos"))]
    const O_NOCTTY: i32 = 0x100;

    #[cfg(target_os = "macos")]
    const O_NONBLOCK: i32 = 0x4;
    #[cfg(not(target_os = "macos"))]
    const O_NONBLOCK: i32 = 0x800;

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
        fn ptsname_r(fd: i32, name: *mut c_char, length: usize) -> i32;
        fn setsid() -> i32;
        fn ioctl(fd: i32, request: u64, ...) -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
        fn getsid(pid: i32) -> i32;
        fn getpgid(pid: i32) -> i32;
        fn waitid(id_type: i32, id: u32, info: *mut SigInfo, options: i32) -> i32;
        fn tcgetattr(fd: i32, settings: *mut Termios) -> i32;
        fn tcflush(fd: i32, queue: i32) -> i32;
        fn poll(fds: *mut PollFd, count: PollCount, timeout: i32) -> i32;
        #[cfg(target_os = "macos")]
        fn proc_listallpids(buffer: *mut core::ffi::c_void, size: i32) -> i32;
    }

    #[cfg(target_os = "macos")]
    type PollCount = u32;
    #[cfg(not(target_os = "macos"))]
    type PollCount = core::ffi::c_ulong;

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    /// `siginfo_t`. Larger and more strictly aligned than any of the supported systems needs.
    #[repr(C, align(16))]
    struct SigInfo([i32; 32]);

    /// `struct termios`. Larger and more strictly aligned than any of the supported systems needs.
    #[repr(C, align(16))]
    struct Termios([u8; 256]);

    impl Termios {
        #[cfg(target_os = "macos")]
        fn signal_keys(&self) -> SignalKeys {
            self.read_signal_keys(24, 0x80, 0x8000_0000, [32 + 8, 32 + 9, 32 + 10], 0xff)
        }

        #[cfg(not(target_os = "macos"))]
        fn signal_keys(&self) -> SignalKeys {
            self.read_signal_keys(12, 0x1, 0x80, [17, 17 + 1, 17 + 10], 0)
        }

        fn read_signal_keys(
            &self,
            local_flags: usize,
            signals: u32,
            keeps_input: u32,
            keys: [usize; 3],
            no_key: u8,
        ) -> SignalKeys {
            let flags: [u8; 4] = std::array::from_fn(|at| self.0[local_flags + at]);
            let flags = u32::from_ne_bytes(flags);
            if flags & signals == 0 {
                return SignalKeys::default();
            }
            let keys = keys.into_iter().map(|at| self.0[at]);
            SignalKeys {
                keys: keys.filter(|key| *key != no_key).collect(),
                discard_input: flags & keeps_input == 0,
            }
        }
    }

    const SI_CODE: usize = 2;
    #[cfg(all(not(target_os = "macos"), target_pointer_width = "64"))]
    const SI_STATUS: usize = 6;
    #[cfg(not(all(not(target_os = "macos"), target_pointer_width = "64")))]
    const SI_STATUS: usize = 5;

    pub(super) struct PlatformPtyBackend {
        master: Option<File>,
        slave_name: OsString,
        stop: Option<PipeWriter>,
        /// Collected only when the session is closed: until then its number, which is also the
        /// number of the terminal's session, cannot be given to another process.
        child: Option<Child>,
    }

    /// The handle is not passed on to other programs.
    fn open_terminal(path: &OsStr, flags: i32) -> io::Result<File> {
        File::options()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY | flags)
            .open(path)
    }

    pub(super) struct PlatformPtyReader {
        master_read: File,
        stop: PipeReader,
    }

    impl PlatformPtyReader {
        /// Reads until every program has let go of the terminal or the session is closed.
        pub(super) fn run_read_loop(mut self, state: &Mutex<SharedPtyState>) {
            let mut buf = [0u8; PTY_READ_CHUNK_BYTES];
            loop {
                if wait_for(&self.master_read, POLLIN, &self.stop).is_none() {
                    break;
                }
                match self.master_read.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = state.lock() {
                            guard.push_output(&buf[..n]);
                        }
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(_) => break,
                }
            }
        }
    }

    const POLLIN: i16 = 0x1;
    const POLLOUT: i16 = 0x4;

    /// What `terminal` is ready for. `None` once `stop` has ended.
    fn wait_for(terminal: &File, events: i16, stop: &PipeReader) -> Option<i16> {
        let entry = |fd, events| PollFd {
            fd,
            events,
            revents: 0,
        };
        let mut fds = [
            entry(stop.as_raw_fd(), POLLIN),
            entry(terminal.as_raw_fd(), events),
        ];
        while unsafe { poll(fds.as_mut_ptr(), fds.len() as PollCount, -1) } < 0 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return None;
            }
        }
        (fds[0].revents == 0).then_some(fds[1].revents)
    }

    pub(super) struct PlatformPtyWriter {
        master: File,
        stop: PipeReader,
    }

    impl PlatformPtyWriter {
        /// Writes until no program has the terminal open any more or the session is closed.
        pub(super) fn run_write_loop(mut self, queue: &InputQueue) {
            while let Some(waiting) = queue.next() {
                drop(waiting);
                let Some(ready) = wait_for(&self.master, POLLOUT, &self.stop) else {
                    return;
                };
                let Some(mut waiting) = queue.next() else {
                    return;
                };
                match self.master.write(waiting.bytes.as_slices().0) {
                    Ok(count) => drop(waiting.bytes.drain(..count)),
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err)
                        if err.kind() == io::ErrorKind::WouldBlock && ready & !POLLOUT == 0 => {}
                    Err(_) => return,
                }
            }
        }
    }

    pub(super) struct PlatformShell {
        pid: u32,
    }

    impl PlatformShell {
        /// Leaves the ended process for the backend to collect.
        pub(super) fn wait(self) -> Option<i32> {
            const P_PID: i32 = 1;
            const WEXITED: i32 = 4;
            #[cfg(target_os = "macos")]
            const WNOWAIT: i32 = 0x20;
            #[cfg(not(target_os = "macos"))]
            const WNOWAIT: i32 = 0x0100_0000;
            const CLD_EXITED: i32 = 1;

            let mut info = SigInfo([0; 32]);
            while unsafe { waitid(P_PID, self.pid, &mut info, WEXITED | WNOWAIT) } != 0 {
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return None;
                }
            }
            (info.0[SI_CODE] == CLD_EXITED).then_some(info.0[SI_STATUS] & 0xff)
        }
    }

    #[cfg(target_os = "macos")]
    fn all_pids() -> Vec<i32> {
        let room = unsafe { proc_listallpids(core::ptr::null_mut(), 0) }.max(0) as usize + 256;
        let mut pids = vec![0i32; room];
        let size = (room * size_of::<i32>()) as i32;
        let found = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), size) };
        pids.truncate(found.max(0) as usize);
        pids
    }

    #[cfg(not(target_os = "macos"))]
    fn all_pids() -> Vec<i32> {
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect()
    }

    /// Kills everything that still runs in the terminal's session. A shell gives each background
    /// job a process group of its own.
    fn kill_session(session: i32) {
        const SIGKILL: i32 = 9;
        let mut killed = BTreeSet::from([session]);
        unsafe {
            kill(-session, SIGKILL);
        }
        loop {
            let left: BTreeSet<i32> = all_pids()
                .into_iter()
                .filter(|pid| *pid > 0 && unsafe { getsid(*pid) } == session)
                .map(|pid| unsafe { getpgid(pid) })
                .filter(|group| *group > 0 && !killed.contains(group))
                .collect();
            if left.is_empty() {
                return;
            }
            for group in left {
                unsafe {
                    kill(-group, SIGKILL);
                }
                killed.insert(group);
            }
        }
    }

    impl PlatformPtyBackend {
        pub(super) fn spawn(
            cwd: &Path,
            shell: &str,
            cols: u16,
            rows: u16,
        ) -> Result<SpawnedPlatformPty, TerminalError> {
            let master = open_terminal(OsStr::new("/dev/ptmx"), O_NONBLOCK)?;
            let master_fd = master.as_raw_fd();
            if unsafe { grantpt(master_fd) } != 0 || unsafe { unlockpt(master_fd) } != 0 {
                return Err(TerminalError::Io(io::Error::last_os_error()));
            }
            let mut slave_name = [0 as c_char; 128];
            if unsafe { ptsname_r(master_fd, slave_name.as_mut_ptr(), slave_name.len()) } != 0 {
                return Err(TerminalError::Io(io::Error::last_os_error()));
            }
            let slave_name = unsafe { CStr::from_ptr(slave_name.as_ptr()) };
            let slave_name = OsStr::from_bytes(slave_name.to_bytes()).to_owned();
            let slave = open_terminal(&slave_name, 0)?;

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
            let (stop, stop_threads) = io::pipe()?;
            let writer = PlatformPtyWriter {
                master: master.try_clone()?,
                stop: stop.try_clone()?,
            };
            let child = cmd.spawn().map_err(|source| TerminalError::Spawn {
                program: shell.to_owned(),
                source,
            })?;
            let pid = child.id();

            Ok(SpawnedPlatformPty {
                pid,
                backend: Self {
                    master: Some(master),
                    slave_name,
                    stop: Some(stop_threads),
                    child: Some(child),
                },
                reader: PlatformPtyReader { master_read, stop },
                writer,
                shell: PlatformShell { pid },
            })
        }

        pub(super) fn signal_keys(&self) -> SignalKeys {
            let mut settings = Termios([0; 256]);
            match &self.master {
                Some(master) if unsafe { tcgetattr(master.as_raw_fd(), &mut settings) } == 0 => {
                    settings.signal_keys()
                }
                _ => SignalKeys::default(),
            }
        }

        pub(super) fn discard_unread_input(&self) {
            #[cfg(target_os = "macos")]
            const TCIFLUSH: i32 = 1;
            #[cfg(not(target_os = "macos"))]
            const TCIFLUSH: i32 = 0;
            // Linux keeps input that has no room yet apart, on the side that wrote it.
            #[cfg(not(target_os = "macos"))]
            if let Some(master) = &self.master {
                const TCOFLUSH: i32 = 1;
                unsafe {
                    tcflush(master.as_raw_fd(), TCOFLUSH);
                }
            }
            if let Ok(slave) = open_terminal(&self.slave_name, O_NONBLOCK) {
                unsafe {
                    tcflush(slave.as_raw_fd(), TCIFLUSH);
                }
            }
        }

        pub(super) fn resize(&mut self, cols: u16, rows: u16) -> Result<(), TerminalError> {
            let Some(file) = self.master.as_ref() else {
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

        /// Says whether the shell has ended or is about to.
        pub(super) fn terminate(&mut self) -> bool {
            if let Some(child) = &self.child
                && let Ok(session) = i32::try_from(child.id())
            {
                kill_session(session);
            }
            self.stop = None;
            self.master = None;
            true
        }

        pub(super) fn release(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    impl Drop for PlatformPtyBackend {
        fn drop(&mut self) {
            self.terminate();
            self.release();
        }
    }
}

use platform::{PlatformPtyBackend, PlatformPtyReader, PlatformPtyWriter, PlatformShell};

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
            output_open: true,
            shell_running: true,
        };

        let sample = "你好世界🚀UTF8";
        let raw = sample.as_bytes();
        // Split right in the middle of 3-byte CJK and 4-byte emoji characters.
        state.push_output(&raw[..4]);
        state.push_output(&raw[4..10]);
        state.push_output(&raw[10..14]);
        state.push_output(&raw[14..]);

        let mut combined = String::new();
        while let Ok(PtyEvent::Output(chunk)) = rx.try_recv() {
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
            output_open: true,
            shell_running: true,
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
