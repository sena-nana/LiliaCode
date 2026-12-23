use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};
use serde::{Deserialize, Serialize};

use crate::env::filtered_environment;
use crate::isolation::isolated_command;
use crate::{
    CommandIsolation, DEFAULT_TIMEOUT_MS, TerminalError, TerminalExecOutput, TerminalExecRequest,
    TerminalPluginConfig,
};

const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);
const TERMINATED_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
pub(crate) const POST_EXIT_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(1_000);
pub(crate) const PIPE_READ_CHUNK_BYTES: usize = 4 * 1024;

/// Output stream identifier for incremental terminal chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStreamKind {
    Stdout,
    Stderr,
}

/// Incremental output chunk emitted while a sandboxed command is executing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalStreamChunk {
    pub stream: TerminalStreamKind,
    pub text: String,
    pub elapsed_ms: u64,
}

/// Cooperative cancellation token for interrupting an in-flight sandboxed command and its
/// entire OS process tree.
#[derive(Clone, Debug, Default)]
pub struct TerminalCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl TerminalCancelToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Signals cancellation; the running process tree is terminated promptly.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Executes a direct program + args command inside `sandbox` with a cleared/filtered
/// environment, OS process-tree isolation, bounded stdout/stderr capture, and wall-clock timeout.
pub fn run_sandboxed_command(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &TerminalExecRequest,
) -> Result<TerminalExecOutput, TerminalError> {
    let cancel = TerminalCancelToken::new();
    run_sandboxed_command_streaming(sandbox, config, request, &cancel, |_| {})
}

/// A command spawned as the root of its own OS process tree, with piped output.
pub(crate) struct SpawnedCommand {
    pub(crate) child: Child,
    pub(crate) process_tree: ProcessTreeGuard,
    pub(crate) cwd: PathBuf,
}

pub(crate) fn spawn_sandboxed_command(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &TerminalExecRequest,
    isolation: &CommandIsolation,
    stdin: Stdio,
) -> Result<SpawnedCommand, TerminalError> {
    validate_exec_inputs(sandbox, config, request)?;
    let cwd = resolve_working_directory(sandbox, request.cwd.as_deref())?;
    let env = filtered_environment();
    let mut command = match isolation {
        CommandIsolation::Off => build_exec_command(&request.program, &request.args, &cwd, &env)?,
        CommandIsolation::On(settings) => isolated_command(
            sandbox.root(),
            &cwd,
            &request.program,
            &request.args,
            settings,
        )?,
    };
    command
        .current_dir(&cwd)
        .env_clear()
        .envs(env)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_tree_spawn(&mut command);
    let child = command.spawn().map_err(|source| TerminalError::Spawn {
        program: request.program.clone(),
        source,
    })?;
    let process_tree = ProcessTreeGuard::attach(&child)?;
    Ok(SpawnedCommand {
        child,
        process_tree,
        cwd,
    })
}

/// Executes a direct program + args command inside `sandbox`, streaming incremental UTF-8
/// [`TerminalStreamChunk`]s to `on_chunk` as bytes arrive, isolating the process tree via a
/// Win32 JobObject (or Unix process group), and supporting immediate cancellation via `cancel`.
/// The isolation policy is the one `config` resolves for a command without a session.
pub fn run_sandboxed_command_streaming<F>(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &TerminalExecRequest,
    cancel: &TerminalCancelToken,
    on_chunk: F,
) -> Result<TerminalExecOutput, TerminalError>
where
    F: FnMut(TerminalStreamChunk) + Send + 'static,
{
    let isolation = config.isolation_for(None);
    run_isolated_command_streaming(sandbox, config, request, &isolation, cancel, on_chunk)
}

pub(crate) fn run_isolated_command_streaming<F>(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &TerminalExecRequest,
    isolation: &CommandIsolation,
    cancel: &TerminalCancelToken,
    on_chunk: F,
) -> Result<TerminalExecOutput, TerminalError>
where
    F: FnMut(TerminalStreamChunk) + Send + 'static,
{
    let timeout_ms = request
        .timeout_ms
        .unwrap_or_else(|| DEFAULT_TIMEOUT_MS.min(config.max_timeout_ms))
        .min(config.max_timeout_ms);
    let max_output_bytes = request
        .max_output_bytes
        .unwrap_or(config.max_output_bytes)
        .min(config.max_output_bytes);

    let start = Instant::now();
    if cancel.is_cancelled() {
        return Ok(TerminalExecOutput {
            exit_code: None,
            timed_out: false,
            cancelled: true,
            stdout: String::new(),
            stderr: String::new(),
            truncated: false,
            duration_ms: 0,
        });
    }

    let deadline = start + Duration::from_millis(timeout_ms);
    let SpawnedCommand {
        mut child,
        mut process_tree,
        ..
    } = spawn_sandboxed_command(sandbox, config, request, isolation, Stdio::null())?;

    let remaining_stream_budget = Arc::new(AtomicUsize::new(max_output_bytes));
    let truncated = Arc::new(AtomicBool::new(false));
    let callback = Arc::new(Mutex::new(on_chunk));

    let stdout_rx = spawn_streaming_pipe_reader(
        child.stdout.take(),
        TerminalStreamKind::Stdout,
        start,
        max_output_bytes,
        Arc::clone(&remaining_stream_budget),
        Arc::clone(&truncated),
        Arc::clone(&callback),
    );
    let stderr_rx = spawn_streaming_pipe_reader(
        child.stderr.take(),
        TerminalStreamKind::Stderr,
        start,
        max_output_bytes,
        Arc::clone(&remaining_stream_budget),
        Arc::clone(&truncated),
        Arc::clone(&callback),
    );

    let mut timed_out = false;
    let mut cancelled = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None => {
                if cancel.is_cancelled() {
                    cancelled = true;
                    process_tree.terminate(&mut child);
                    let _ = child.wait();
                    break None;
                }
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    process_tree.terminate(&mut child);
                    let _ = child.wait();
                    break None;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(CHILD_POLL_INTERVAL));
            }
        }
    };

    // Ensure any lingering grandchildren are terminated even on normal exit.
    process_tree.close();

    let terminated_early = timed_out || cancelled;
    let stdout_cap = collect_pipe_capture(stdout_rx, terminated_early);
    let stderr_cap = collect_pipe_capture(stderr_rx, terminated_early);
    let (stdout, stderr, combined_truncated) =
        finalize_head_tail_streams(stdout_cap, stderr_cap, max_output_bytes);
    let was_truncated = truncated.load(Ordering::Acquire) || combined_truncated;
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let exit_code = if terminated_early {
        None
    } else {
        status.and_then(|s| s.code())
    };

    Ok(TerminalExecOutput {
        exit_code,
        timed_out,
        cancelled,
        stdout,
        stderr,
        truncated: was_truncated,
        duration_ms,
    })
}

fn validate_exec_inputs(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &TerminalExecRequest,
) -> Result<(), TerminalError> {
    let trimmed_prog = request.program.trim();
    if trimmed_prog.is_empty()
        || request.program.contains('\0')
        || request.program.contains('\r')
        || request.program.contains('\n')
    {
        return Err(TerminalError::InvalidInput(
            "program must be a non-empty executable name without null bytes or newlines".into(),
        ));
    }
    let prog_path = Path::new(trimmed_prog);
    if prog_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(TerminalError::Workspace(WorkspaceError::PathEscape {
            path: request.program.clone(),
        }));
    }
    // Relative paths with subdirectories (including `./...`) must stay inside the workspace sandbox.
    if !prog_path.is_absolute() && (trimmed_prog.contains('/') || trimmed_prog.contains('\\')) {
        let resolved = {
            #[cfg(windows)]
            {
                let mut resolved = sandbox.resolve_existing(trimmed_prog);
                if resolved.is_err() && prog_path.extension().is_none() {
                    for ext in ["exe", "cmd", "bat", "com"] {
                        let candidate = format!("{trimmed_prog}.{ext}");
                        if let Ok(path) = sandbox.resolve_existing(&candidate) {
                            resolved = Ok(path);
                            break;
                        }
                    }
                }
                resolved
            }
            #[cfg(not(windows))]
            {
                sandbox.resolve_existing(trimmed_prog)
            }
        };
        resolved?;
    }
    for (idx, arg) in request.args.iter().enumerate() {
        if arg.contains('\0') {
            return Err(TerminalError::InvalidInput(format!(
                "args[{idx}] must not contain null bytes"
            )));
        }
    }
    if config.max_timeout_ms == 0 {
        return Err(TerminalError::InvalidInput(
            "max_timeout_ms must be greater than zero".into(),
        ));
    }
    if config.max_output_bytes == 0 {
        return Err(TerminalError::InvalidInput(
            "max_output_bytes must be greater than zero".into(),
        ));
    }
    if request.timeout_ms == Some(0) {
        return Err(TerminalError::InvalidInput(
            "timeout_ms must be greater than zero".into(),
        ));
    }
    if request.max_output_bytes == Some(0) {
        return Err(TerminalError::InvalidInput(
            "max_output_bytes must be greater than zero".into(),
        ));
    }
    Ok(())
}

fn resolve_working_directory(
    sandbox: &WorkspaceSandbox,
    cwd: Option<&str>,
) -> Result<PathBuf, TerminalError> {
    let Some(raw_cwd) = cwd else {
        return Ok(sandbox.root().to_path_buf());
    };
    if raw_cwd.trim().is_empty() || raw_cwd == "." {
        return Ok(sandbox.root().to_path_buf());
    }
    let resolved = sandbox.resolve_existing(raw_cwd)?;
    if !resolved.is_dir() {
        return Err(TerminalError::Workspace(WorkspaceError::NotADirectory {
            path: raw_cwd.to_owned(),
        }));
    }
    Ok(resolved)
}

#[derive(Default)]
struct StreamCapture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total_bytes: usize,
    max_bytes: usize,
    truncated: bool,
}

impl StreamCapture {
    fn new(max_bytes: usize) -> Self {
        Self {
            head: Vec::with_capacity(max_bytes.min(16 * 1024)),
            tail: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
            truncated: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(bytes.len());
        if !self.truncated && self.head.len() + bytes.len() <= self.max_bytes {
            self.head.extend_from_slice(bytes);
            return;
        }
        let head_cap = self.max_bytes / 2;
        let tail_cap = self.max_bytes.saturating_sub(head_cap);
        if !self.truncated {
            self.truncated = true;
            if self.head.len() > head_cap {
                let overflow: Vec<u8> = self.head.drain(head_cap..).collect();
                self.push_tail(&overflow, tail_cap);
            }
        }
        let room = head_cap.saturating_sub(self.head.len()).min(bytes.len());
        let (head_part, tail_part) = bytes.split_at(room);
        self.head.extend_from_slice(head_part);
        self.push_tail(tail_part, tail_cap);
    }

    fn push_tail(&mut self, bytes: &[u8], tail_cap: usize) {
        if tail_cap == 0 {
            return;
        }
        if bytes.len() >= tail_cap {
            self.tail.clear();
            self.tail
                .extend(bytes[bytes.len() - tail_cap..].iter().copied());
        } else {
            let overflow = (self.tail.len() + bytes.len()).saturating_sub(tail_cap);
            if overflow > 0 {
                self.tail.drain(..overflow);
            }
            self.tail.extend(bytes.iter().copied());
        }
    }

    fn render(mut self, limit: usize) -> (String, bool) {
        if limit == 0 {
            return (String::new(), self.total_bytes > 0);
        }
        if !self.truncated && self.head.len() <= limit {
            return (decode_output_bytes(self.head, false), false);
        }
        let (tail_a, tail_b) = self.tail.as_slices();
        let mut combined_tail = Vec::with_capacity(tail_a.len() + tail_b.len());
        combined_tail.extend_from_slice(tail_a);
        combined_tail.extend_from_slice(tail_b);

        if !self.truncated {
            // Was within per-stream cap, but combined stdout+stderr exceeded `max_output_bytes`.
            let total_len = self.head.len();
            let head_cap = limit / 2;
            let tail_cap = limit.saturating_sub(head_cap);
            let head_part = self.head[..head_cap.min(total_len)].to_vec();
            let tail_start = total_len.saturating_sub(tail_cap);
            let tail_part = self.head[tail_start..].to_vec();
            return (
                format_head_tail(head_part, tail_part, total_len, limit),
                true,
            );
        }

        let marker_reserve = if limit >= 256 { 32 } else { 0 };
        let usable = limit.saturating_sub(marker_reserve).max(1);
        let head_cap = (usable / 2).min(self.head.len());
        let tail_cap = usable.saturating_sub(head_cap).min(combined_tail.len());
        self.head.truncate(head_cap);
        let tail_start = combined_tail.len().saturating_sub(tail_cap);
        let tail_part = combined_tail[tail_start..].to_vec();
        (
            format_head_tail(self.head, tail_part, self.total_bytes, limit),
            true,
        )
    }
}

fn format_head_tail(
    mut head: Vec<u8>,
    mut tail: Vec<u8>,
    total_bytes: usize,
    limit: usize,
) -> String {
    trim_incomplete_utf8_tail(&mut head);
    trim_incomplete_utf8_head(&mut tail);
    let head_str = decode_output_bytes(head, true);
    let tail_str = decode_output_bytes(tail, true);
    if limit >= 256 {
        let omitted = total_bytes.saturating_sub(head_str.len() + tail_str.len());
        let marker = format!("\n...[truncated {omitted} bytes]...\n");
        let combined = format!("{head_str}{marker}{tail_str}");
        if combined.len() <= limit {
            return combined;
        }
    }
    let mut out = format!("{head_str}{tail_str}");
    if out.len() > limit {
        let mut end = limit;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

fn trim_incomplete_utf8_head(bytes: &mut Vec<u8>) {
    let mut drop_n = 0usize;
    while drop_n < bytes.len() && drop_n < 3 && (bytes[drop_n] & 0xC0) == 0x80 {
        drop_n += 1;
    }
    if drop_n > 0 {
        bytes.drain(..drop_n);
    }
}

fn spawn_streaming_pipe_reader<R, F>(
    pipe: Option<R>,
    stream: TerminalStreamKind,
    start: Instant,
    max_stream_bytes: usize,
    remaining_stream_budget: Arc<AtomicUsize>,
    truncated: Arc<AtomicBool>,
    callback: Arc<Mutex<F>>,
) -> mpsc::Receiver<StreamCapture>
where
    R: Read + Send + 'static,
    F: FnMut(TerminalStreamChunk) + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut capture = StreamCapture::new(max_stream_bytes);
        let mut utf8_carry = Vec::new();
        if let Some(mut reader) = pipe {
            let mut chunk = [0u8; PIPE_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let slice = &chunk[..n];
                        capture.push(slice);
                        if capture.truncated {
                            truncated.store(true, Ordering::Release);
                        }
                        let granted = claim_budget(&remaining_stream_budget, n);
                        if granted > 0 {
                            utf8_carry.extend_from_slice(&slice[..granted]);
                            let text = drain_valid_utf8(&mut utf8_carry);
                            if !text.is_empty() {
                                emit_chunk(&callback, stream, text, start);
                            }
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        if !utf8_carry.is_empty() {
            let text = decode_output_bytes(utf8_carry, false);
            if !text.is_empty() {
                emit_chunk(&callback, stream, text, start);
            }
        }
        let _ = tx.send(capture);
    });
    rx
}

fn finalize_head_tail_streams(
    stdout_cap: StreamCapture,
    stderr_cap: StreamCapture,
    max_output_bytes: usize,
) -> (String, String, bool) {
    let out_len = stdout_cap.total_bytes;
    let err_len = stderr_cap.total_bytes;
    let total = out_len.saturating_add(err_len);
    if total <= max_output_bytes && !stdout_cap.truncated && !stderr_cap.truncated {
        let (out_s, out_t) = stdout_cap.render(max_output_bytes);
        let (err_s, err_t) = stderr_cap.render(max_output_bytes);
        return (out_s, err_s, out_t || err_t);
    }

    let half = max_output_bytes / 2;
    let (out_budget, err_budget) = if out_len <= half {
        (out_len, max_output_bytes.saturating_sub(out_len))
    } else if err_len <= max_output_bytes.saturating_sub(half) {
        (max_output_bytes.saturating_sub(err_len), err_len)
    } else {
        (half, max_output_bytes.saturating_sub(half))
    };

    let (out_s, out_t) = stdout_cap.render(out_budget);
    let remaining_for_err = max_output_bytes.saturating_sub(out_s.len()).min(err_budget);
    let (err_s, err_t) = stderr_cap.render(remaining_for_err);
    (out_s, err_s, out_t || err_t || total > max_output_bytes)
}

fn emit_chunk<F>(callback: &Arc<Mutex<F>>, stream: TerminalStreamKind, text: String, start: Instant)
where
    F: FnMut(TerminalStreamChunk),
{
    if let Ok(mut cb) = callback.lock() {
        cb(TerminalStreamChunk {
            stream,
            text,
            elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        });
    }
}

pub(crate) fn drain_valid_utf8(buf: &mut Vec<u8>) -> String {
    match std::str::from_utf8(buf) {
        Ok(valid) => {
            let out = valid.to_owned();
            buf.clear();
            out
        }
        Err(err) => {
            let valid_up_to = err.valid_up_to();
            if let Some(error_len) = err.error_len() {
                let mut out = String::new();
                if valid_up_to > 0 {
                    out.push_str(std::str::from_utf8(&buf[..valid_up_to]).unwrap_or_default());
                }
                out.push('\u{FFFD}');
                let consumed = valid_up_to + error_len;
                buf.drain(..consumed);
                if !buf.is_empty() {
                    out.push_str(&drain_valid_utf8(buf));
                }
                out
            } else if valid_up_to > 0 {
                let out = std::str::from_utf8(&buf[..valid_up_to])
                    .unwrap_or_default()
                    .to_owned();
                buf.drain(..valid_up_to);
                out
            } else {
                String::new()
            }
        }
    }
}

fn claim_budget(remaining: &AtomicUsize, want: usize) -> usize {
    let mut granted = 0;
    let _ = remaining.try_update(Ordering::AcqRel, Ordering::Acquire, |avail| {
        let take = avail.min(want);
        granted = take;
        Some(avail - take)
    });
    granted
}

fn collect_pipe_capture(
    rx: mpsc::Receiver<StreamCapture>,
    terminated_early: bool,
) -> StreamCapture {
    let grace = if terminated_early {
        TERMINATED_PIPE_DRAIN_GRACE
    } else {
        POST_EXIT_PIPE_DRAIN_GRACE
    };
    rx.recv_timeout(grace).unwrap_or_default()
}

pub(crate) fn decode_output_bytes(mut bytes: Vec<u8>, truncated: bool) -> String {
    if truncated {
        trim_incomplete_utf8_tail(&mut bytes);
    }
    if let Ok(utf8) = std::str::from_utf8(&bytes) {
        return utf8.to_owned();
    }
    #[cfg(windows)]
    {
        if let Some(decoded) = try_decode_windows_oem_or_ansi(&bytes) {
            return decoded;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(windows)]
fn try_decode_windows_oem_or_ansi(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    const MB_ERR_INVALID_CHARS: u32 = 0x0000_0008;
    const CP_ACP: u32 = 0;
    const CP_OEMCP: u32 = 1;

    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            dw_flags: u32,
            lp_multi_byte_str: *const u8,
            cb_multi_byte: i32,
            lp_wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }

    let Ok(len) = i32::try_from(bytes.len()) else {
        return None;
    };
    for cp in [CP_OEMCP, CP_ACP] {
        let needed = unsafe {
            MultiByteToWideChar(
                cp,
                MB_ERR_INVALID_CHARS,
                bytes.as_ptr(),
                len,
                std::ptr::null_mut(),
                0,
            )
        };
        if needed <= 0 {
            continue;
        }
        let mut wide = vec![0u16; needed as usize];
        let written = unsafe {
            MultiByteToWideChar(
                cp,
                MB_ERR_INVALID_CHARS,
                bytes.as_ptr(),
                len,
                wide.as_mut_ptr(),
                needed,
            )
        };
        if written > 0 {
            wide.truncate(written as usize);
            return Some(String::from_utf16_lossy(&wide));
        }
    }
    None
}

fn trim_incomplete_utf8_tail(bytes: &mut Vec<u8>) {
    let trim_limit = bytes.len().saturating_sub(3);
    while bytes.len() > trim_limit {
        let check_from = bytes.len().saturating_sub(4);
        if std::str::from_utf8(&bytes[check_from..]).is_ok() {
            break;
        }
        if bytes.last().is_some_and(|b| *b >= 0x80) {
            bytes.pop();
        } else {
            break;
        }
    }
}

fn build_exec_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<Command, TerminalError> {
    #[cfg(windows)]
    {
        if let Some(shim_target) = resolve_windows_cmd_shim(program, cwd, env) {
            if has_unsafe_cmd_metachars(&shim_target) {
                return Err(TerminalError::InvalidInput(
                    "Windows batch shim path contains unsafe shell metacharacters".into(),
                ));
            }
            for (idx, arg) in args.iter().enumerate() {
                if has_unsafe_cmd_metachars(arg) {
                    return Err(TerminalError::InvalidInput(format!(
                        "args[{idx}] contains unsafe cmd.exe shell metacharacters for batch shim execution"
                    )));
                }
            }
            let comspec = env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("COMSPEC"))
                .map(|(_, v)| v.as_str())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("cmd.exe");
            let mut cmd = Command::new(comspec);
            cmd.arg("/C").arg(shim_target).args(args);
            return Ok(cmd);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (cwd, env);
    }
    let mut cmd = Command::new(program);
    cmd.args(args);
    Ok(cmd)
}

#[cfg(windows)]
fn has_unsafe_cmd_metachars(value: &str) -> bool {
    value.chars().any(|ch| {
        matches!(
            ch,
            '&' | '|' | '<' | '>' | '^' | '%' | '!' | '\r' | '\n' | '\0'
        )
    })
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
    program: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    let prog_path = Path::new(program);
    if prog_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        return Some(clean_windows_cmd_path(prog_path));
    }
    if prog_path.extension().is_some() {
        return None;
    }
    if prog_path.components().count() > 1 {
        let base = if prog_path.is_absolute() {
            prog_path.to_path_buf()
        } else {
            cwd.join(prog_path)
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
            let candidate = dir.join(format!("{program}.{ext}"));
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

#[cfg(windows)]
fn configure_process_tree_spawn(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(unix)]
fn configure_process_tree_spawn(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            unsafe extern "C" {
                fn setsid() -> i32;
            }
            if setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(any(windows, unix)))]
fn configure_process_tree_spawn(_command: &mut Command) {}

/// OS-level process-tree isolation guard.
///
/// On Windows, wraps a Win32 JobObject configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
/// so all descendant processes are terminated on timeout, cancellation, or drop.
/// On Unix, tracks the child's session/process-group leader PID and signals `-pgid` with `SIGKILL`.
pub(crate) struct ProcessTreeGuard {
    #[cfg(windows)]
    job_handle: *mut core::ffi::c_void,
    #[cfg(unix)]
    pgid: i32,
    terminated: bool,
}

#[cfg(windows)]
unsafe impl Send for ProcessTreeGuard {}

#[cfg(windows)]
pub(crate) mod win_job {
    use core::ffi::c_void;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;

    pub const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct JobObjectBasicLimitInformation {
        pub per_process_user_time_limit: i64,
        pub per_job_user_time_limit: i64,
        pub limit_flags: u32,
        pub minimum_working_set_size: usize,
        pub maximum_working_set_size: usize,
        pub active_process_limit: u32,
        pub affinity: usize,
        pub priority_class: u32,
        pub scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct IoCounters {
        pub read_operation_count: u64,
        pub write_operation_count: u64,
        pub other_operation_count: u64,
        pub read_transfer_count: u64,
        pub write_transfer_count: u64,
        pub other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct JobObjectExtendedLimitInformation {
        pub basic_limit_information: JobObjectBasicLimitInformation,
        pub io_info: IoCounters,
        pub process_memory_limit: usize,
        pub job_memory_limit: usize,
        pub peak_process_memory_used: usize,
        pub peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16)
        -> *mut c_void;
        pub fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        pub fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        pub fn TerminateJobObject(h_job: *mut c_void, u_exit_code: u32) -> i32;
        pub fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub fn create_kill_on_close_job() -> io::Result<*mut c_void> {
        let job = unsafe { CreateJobObjectW(null_mut(), null_mut()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut info: JobObjectExtendedLimitInformation = unsafe { zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            unsafe {
                CloseHandle(job);
            }
            return Err(err);
        }
        Ok(job)
    }

    pub fn assign_process(job: *mut c_void, process_handle: *mut c_void) -> io::Result<()> {
        let ok = unsafe { AssignProcessToJobObject(job, process_handle) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn terminate_and_close(job: *mut c_void) {
        if !job.is_null() {
            unsafe {
                TerminateJobObject(job, 1);
                CloseHandle(job);
            }
        }
    }

    pub fn close_only(job: *mut c_void) {
        if !job.is_null() {
            unsafe {
                CloseHandle(job);
            }
        }
    }
}

impl ProcessTreeGuard {
    #[cfg(windows)]
    pub(crate) fn attach(child: &Child) -> Result<Self, TerminalError> {
        use std::os::windows::io::AsRawHandle;

        let job_handle = win_job::create_kill_on_close_job()?;
        let process_handle = child.as_raw_handle().cast::<core::ffi::c_void>();
        if let Err(err) = win_job::assign_process(job_handle, process_handle) {
            // If the child already exited instantaneously before assignment, ERROR_ACCESS_DENIED
            // or similar may occur; clean up the empty job handle and let try_wait reap it.
            win_job::close_only(job_handle);
            let _ = err;
            return Ok(Self {
                job_handle: std::ptr::null_mut(),
                terminated: false,
            });
        }
        Ok(Self {
            job_handle,
            terminated: false,
        })
    }

    #[cfg(unix)]
    pub(crate) fn attach(child: &Child) -> Result<Self, TerminalError> {
        Ok(Self {
            pgid: i32::try_from(child.id()).unwrap_or(0),
            terminated: false,
        })
    }

    #[cfg(not(any(windows, unix)))]
    pub(crate) fn attach(_child: &Child) -> Result<Self, TerminalError> {
        Ok(Self { terminated: false })
    }

    pub(crate) fn terminate(&mut self, child: &mut Child) {
        if self.terminated {
            return;
        }
        self.terminated = true;

        #[cfg(windows)]
        {
            if !self.job_handle.is_null() {
                win_job::terminate_and_close(self.job_handle);
                self.job_handle = std::ptr::null_mut();
            } else {
                let _ = child.kill();
            }
        }

        #[cfg(unix)]
        {
            const SIGKILL: i32 = 9;
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            if self.pgid > 0 {
                unsafe {
                    kill(-self.pgid, SIGKILL);
                }
            }
            let _ = child.kill();
        }

        #[cfg(not(any(windows, unix)))]
        {
            let _ = child.kill();
        }
    }

    pub(crate) fn close(&mut self) {
        #[cfg(windows)]
        {
            if !self.job_handle.is_null() {
                win_job::close_only(self.job_handle);
                self.job_handle = std::ptr::null_mut();
            }
        }
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            if !self.job_handle.is_null() {
                win_job::terminate_and_close(self.job_handle);
                self.job_handle = std::ptr::null_mut();
            }
        }

        #[cfg(unix)]
        {
            if !self.terminated && self.pgid > 0 {
                const SIGKILL: i32 = 9;
                unsafe extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                unsafe {
                    kill(-self.pgid, SIGKILL);
                }
                self.terminated = true;
            }
        }
    }
}
