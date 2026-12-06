use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};
use serde::{Deserialize, Serialize};

use crate::env::filtered_environment;
use crate::{
    DEFAULT_TIMEOUT_MS, TerminalError, TerminalExecOutput, TerminalExecRequest,
    TerminalPluginConfig,
};

const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);
const TERMINATED_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
const POST_EXIT_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(1_000);
const PIPE_READ_CHUNK_BYTES: usize = 4 * 1024;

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

/// Executes a direct program + args command inside `sandbox`, streaming incremental UTF-8
/// [`TerminalStreamChunk`]s to `on_chunk` as bytes arrive, isolating the process tree via a
/// Win32 JobObject (or Unix process group), and supporting immediate cancellation via `cancel`.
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
    validate_exec_inputs(config, request)?;
    let resolved_cwd = resolve_working_directory(sandbox, request.cwd.as_deref())?;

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

    let env = filtered_environment();
    let deadline = start + Duration::from_millis(timeout_ms);

    let mut command = build_exec_command(&request.program, &request.args, &resolved_cwd, &env);
    command
        .current_dir(&resolved_cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    configure_process_tree_spawn(&mut command);

    let mut child = command.spawn().map_err(|source| TerminalError::Spawn {
        program: request.program.clone(),
        source,
    })?;

    let mut process_tree = ProcessTreeGuard::attach(&child)?;

    let remaining_budget = Arc::new(AtomicUsize::new(max_output_bytes));
    let truncated = Arc::new(AtomicBool::new(false));
    let callback = Arc::new(Mutex::new(on_chunk));

    let stdout_rx = spawn_streaming_pipe_reader(
        child.stdout.take(),
        TerminalStreamKind::Stdout,
        start,
        Arc::clone(&remaining_budget),
        Arc::clone(&truncated),
        Arc::clone(&callback),
    );
    let stderr_rx = spawn_streaming_pipe_reader(
        child.stderr.take(),
        TerminalStreamKind::Stderr,
        start,
        Arc::clone(&remaining_budget),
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
    let stdout_bytes = collect_pipe_bytes(stdout_rx, terminated_early);
    let stderr_bytes = collect_pipe_bytes(stderr_rx, terminated_early);
    let was_truncated = truncated.load(Ordering::Acquire);

    let stdout = decode_output(stdout_bytes, was_truncated);
    let stderr = decode_output(stderr_bytes, was_truncated);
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
    config: &TerminalPluginConfig,
    request: &TerminalExecRequest,
) -> Result<(), TerminalError> {
    if request.program.trim().is_empty() || request.program.contains('\0') {
        return Err(TerminalError::InvalidInput(
            "program must be a non-empty executable name without null bytes".into(),
        ));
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

fn spawn_streaming_pipe_reader<R, F>(
    pipe: Option<R>,
    stream: TerminalStreamKind,
    start: Instant,
    remaining_budget: Arc<AtomicUsize>,
    truncated: Arc<AtomicBool>,
    callback: Arc<Mutex<F>>,
) -> mpsc::Receiver<Vec<u8>>
where
    R: Read + Send + 'static,
    F: FnMut(TerminalStreamChunk) + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut captured = Vec::new();
        let mut utf8_carry = Vec::new();
        if let Some(mut reader) = pipe {
            let mut chunk = [0u8; PIPE_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let granted = claim_budget(&remaining_budget, n);
                        if granted > 0 {
                            let slice = &chunk[..granted];
                            captured.extend_from_slice(slice);
                            utf8_carry.extend_from_slice(slice);
                            let text = drain_valid_utf8(&mut utf8_carry);
                            if !text.is_empty() {
                                emit_chunk(&callback, stream, text, start);
                            }
                        }
                        if granted < n {
                            truncated.store(true, Ordering::Release);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        if !utf8_carry.is_empty() {
            let text = String::from_utf8_lossy(&utf8_carry).into_owned();
            if !text.is_empty() {
                emit_chunk(&callback, stream, text, start);
            }
        }
        let _ = tx.send(captured);
    });
    rx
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
    let _ = remaining.fetch_update(Ordering::AcqRel, Ordering::Acquire, |avail| {
        let take = avail.min(want);
        granted = take;
        Some(avail - take)
    });
    granted
}

fn collect_pipe_bytes(rx: mpsc::Receiver<Vec<u8>>, terminated_early: bool) -> Vec<u8> {
    let grace = if terminated_early {
        TERMINATED_PIPE_DRAIN_GRACE
    } else {
        POST_EXIT_PIPE_DRAIN_GRACE
    };
    rx.recv_timeout(grace).unwrap_or_default()
}

fn decode_output(mut bytes: Vec<u8>, truncated: bool) -> String {
    if truncated {
        trim_incomplete_utf8_tail(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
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
) -> Command {
    #[cfg(windows)]
    {
        if let Some(shim_target) = resolve_windows_cmd_shim(program, cwd, env) {
            let comspec = env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("COMSPEC"))
                .map(|(_, v)| v.as_str())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("cmd.exe");
            let mut cmd = Command::new(comspec);
            cmd.arg("/C").arg(shim_target).args(args);
            return cmd;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (cwd, env);
    }
    let mut cmd = Command::new(program);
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
