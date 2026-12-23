use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lilia_plugin_workspace::WorkspaceSandbox;
use serde::{Deserialize, Serialize};

use crate::runner::{
    PIPE_READ_CHUNK_BYTES, POST_EXIT_PIPE_DRAIN_GRACE, ProcessTreeGuard, SpawnedCommand,
    decode_output_bytes, drain_valid_utf8, spawn_sandboxed_command,
};
use crate::{
    CommandIsolation, TerminalCancelToken, TerminalError, TerminalExecRequest, TerminalPluginConfig,
};

/// Live processes one session may keep at a time.
pub const DEFAULT_MAX_LIVE_PROCESSES: usize = 16;
/// Output retained per process before the oldest bytes are dropped (1 MiB).
pub const DEFAULT_PROCESS_BUFFER_BYTES: usize = 1024 * 1024;
/// How long `terminal.start` waits for early output when `wait_ms` is omitted.
pub const DEFAULT_START_WAIT_MS: u64 = 1_000;
/// Upper bound for every `wait_ms`.
pub const MAX_PROCESS_WAIT_MS: u64 = 30_000;

const MAX_FINISHED_PROCESSES: usize = 16;
const MAX_LABEL_CHARS: usize = 80;
const MAX_QUEUED_INPUT_BYTES: usize = 1024 * 1024;
const INPUT_DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// Output counts as settled after this much silence, so a read does not return half a burst.
const OUTPUT_SETTLE: Duration = Duration::from_millis(100);
const MAX_OUTPUT_SETTLE: Duration = Duration::from_millis(500);
const WAIT_SLICE: Duration = Duration::from_millis(50);
const MAX_EXIT_POLL_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalStartRequest {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalReadRequest {
    pub process_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    /// Absolute output position to read from instead of continuing after the previous read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalWriteRequest {
    pub process_id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub close_stdin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalStopRequest {
    pub process_id: String,
}

/// State of a process together with a slice of its merged stdout/stderr.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessOutput {
    pub process_id: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    /// The process was ended by a stop request rather than on its own.
    pub stopped: bool,
    /// The wait was interrupted; no output was consumed.
    pub cancelled: bool,
    pub output: String,
    /// Bytes that were discarded before this slice because they were not read in time.
    pub dropped_bytes: u64,
    /// More output is already available behind this slice.
    pub has_more: bool,
    pub next_cursor: u64,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessWriteResult {
    pub process_id: String,
    /// `false` when the process has not consumed the input yet; the input stays queued.
    pub delivered: bool,
    pub stdin_open: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub process_id: String,
    pub session_id: Option<String>,
    pub label: Option<String>,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub pid: u32,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub stopped: bool,
    pub started_at_unix_ms: u64,
    pub duration_ms: u64,
    pub unread_bytes: u64,
}

struct OutputBuffer {
    bytes: VecDeque<u8>,
    start: u64,
    capacity: usize,
}

struct OutputSlice {
    text: String,
    dropped: u64,
    next: u64,
}

impl OutputBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            start: 0,
            capacity: capacity.max(4),
        }
    }

    fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    fn push(&mut self, text: &str) {
        self.bytes.extend(text.as_bytes());
        let mut excess = self.bytes.len().saturating_sub(self.capacity);
        if excess > 0 {
            excess = self.char_boundary(excess);
            self.bytes.drain(..excess);
            self.start += excess as u64;
        }
    }

    fn char_boundary(&self, mut index: usize) -> usize {
        while self
            .bytes
            .get(index)
            .is_some_and(|byte| byte & 0xC0 == 0x80)
        {
            index += 1;
        }
        index
    }

    fn slice(&self, cursor: u64, max_bytes: usize) -> OutputSlice {
        let cursor = cursor.min(self.end());
        let from = self.char_boundary(cursor.saturating_sub(self.start) as usize);
        let limit = from.saturating_add(max_bytes).min(self.bytes.len());
        let mut to = limit;
        while to > from && self.bytes.get(to).is_some_and(|byte| byte & 0xC0 == 0x80) {
            to -= 1;
        }
        if to == from {
            to = self.char_boundary(limit);
        }
        let bytes: Vec<u8> = self.bytes.range(from..to).copied().collect();
        OutputSlice {
            text: String::from_utf8_lossy(&bytes).into_owned(),
            dropped: self.start.saturating_sub(cursor),
            next: self.start + to as u64,
        }
    }
}

struct ProcessExit {
    code: Option<i32>,
    duration: Duration,
}

struct ProcessState {
    buffer: OutputBuffer,
    read_cursor: u64,
    last_output: Instant,
    open_readers: usize,
    stopped: bool,
    exit: Option<ProcessExit>,
}

struct ProcessHandle {
    child: Child,
    /// Present until the child has been reaped.
    tree: Option<ProcessTreeGuard>,
}

struct InputJob {
    bytes: Vec<u8>,
    delivered: mpsc::SyncSender<std::io::Result<()>>,
}

struct AgentProcess {
    id: String,
    sequence: u64,
    session_id: Option<String>,
    label: Option<String>,
    program: String,
    args: Vec<String>,
    cwd: String,
    pid: u32,
    started: Instant,
    started_at_unix_ms: u64,
    handle: Mutex<ProcessHandle>,
    input: Mutex<Option<mpsc::Sender<InputJob>>>,
    queued_input_bytes: Arc<AtomicUsize>,
    state: Mutex<ProcessState>,
    changed: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl AgentProcess {
    fn is_live(&self) -> bool {
        lock(&self.state).exit.is_none()
    }

    fn is_fully_read(&self) -> bool {
        let state = lock(&self.state);
        state.exit.is_some() && state.read_cursor >= state.buffer.end()
    }

    fn terminate(&self) -> bool {
        let mut handle = lock(&self.handle);
        let ProcessHandle { child, tree } = &mut *handle;
        let Some(tree) = tree else {
            return false;
        };
        lock(&self.state).stopped = true;
        tree.terminate(child);
        drop(handle);
        self.changed.notify_all();
        true
    }

    fn wait_for_exit(&self, timeout: Duration) {
        let _ = self
            .changed
            .wait_timeout_while(lock(&self.state), timeout, |state| state.exit.is_none());
    }

    /// Waits until output beyond `cursor` has settled, the process exits or `timeout` passes.
    /// Returns `false` when `cancel` ended the wait.
    fn wait_for_output(
        &self,
        cursor: Option<u64>,
        timeout: Duration,
        cancel: &TerminalCancelToken,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        let mut output_seen_at = None;
        let mut state = lock(&self.state);
        loop {
            if cancel.is_cancelled() {
                return false;
            }
            let now = Instant::now();
            if state.exit.is_some() || now >= deadline {
                return true;
            }
            if state.buffer.end() > cursor.unwrap_or(state.read_cursor) {
                let seen_at = *output_seen_at.get_or_insert(now);
                if state.last_output.elapsed() >= OUTPUT_SETTLE
                    || now.duration_since(seen_at) >= MAX_OUTPUT_SETTLE
                {
                    return true;
                }
            }
            state = self
                .changed
                .wait_timeout(state, WAIT_SLICE.min(deadline - now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn output(&self, state: &ProcessState, slice: OutputSlice, cancelled: bool) -> ProcessOutput {
        ProcessOutput {
            process_id: self.id.clone(),
            running: state.exit.is_none(),
            exit_code: state.exit.as_ref().and_then(|exit| exit.code),
            stopped: state.stopped,
            cancelled,
            has_more: slice.next < state.buffer.end(),
            output: slice.text,
            dropped_bytes: slice.dropped,
            next_cursor: slice.next,
            duration_ms: self.duration_ms(state),
        }
    }

    fn duration_ms(&self, state: &ProcessState) -> u64 {
        millis(
            state
                .exit
                .as_ref()
                .map_or_else(|| self.started.elapsed(), |exit| exit.duration),
        )
    }

    fn consume_output(&self, cursor: Option<u64>, max_bytes: usize) -> ProcessOutput {
        let mut state = lock(&self.state);
        let slice = state
            .buffer
            .slice(cursor.unwrap_or(state.read_cursor), max_bytes);
        state.read_cursor = state.read_cursor.max(slice.next);
        self.output(&state, slice, false)
    }

    fn cancelled_output(&self) -> ProcessOutput {
        let state = lock(&self.state);
        let slice = OutputSlice {
            text: String::new(),
            dropped: 0,
            next: state.read_cursor,
        };
        self.output(&state, slice, true)
    }

    fn info(&self) -> ProcessInfo {
        let state = lock(&self.state);
        ProcessInfo {
            process_id: self.id.clone(),
            session_id: self.session_id.clone(),
            label: self.label.clone(),
            program: self.program.clone(),
            args: self.args.clone(),
            cwd: self.cwd.clone(),
            pid: self.pid,
            running: state.exit.is_none(),
            exit_code: state.exit.as_ref().and_then(|exit| exit.code),
            stopped: state.stopped,
            started_at_unix_ms: self.started_at_unix_ms,
            duration_ms: self.duration_ms(&state),
            unread_bytes: state.buffer.end() - state.read_cursor.max(state.buffer.start),
        }
    }

    fn append_output(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut state = lock(&self.state);
        state.buffer.push(text);
        state.last_output = Instant::now();
        drop(state);
        self.changed.notify_all();
    }

    fn pump_output(&self, mut pipe: impl Read) {
        let mut chunk = [0u8; PIPE_READ_CHUNK_BYTES];
        let mut pending = Vec::new();
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    pending.extend_from_slice(&chunk[..count]);
                    self.append_output(&drain_valid_utf8(&mut pending));
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        self.append_output(&decode_output_bytes(pending, false));
        lock(&self.state).open_readers -= 1;
        self.changed.notify_all();
    }

    fn supervise(&self) {
        let mut poll = Duration::from_millis(10);
        let status = loop {
            {
                let mut handle = lock(&self.handle);
                match handle.child.try_wait() {
                    Ok(None) => {}
                    result => {
                        // Dropping the guard also ends descendants the process left behind.
                        handle.tree = None;
                        break result.ok().flatten();
                    }
                }
            }
            let _ = self.changed.wait_timeout(lock(&self.state), poll);
            poll = (poll * 2).min(MAX_EXIT_POLL_INTERVAL);
        };
        let duration = self.started.elapsed();
        lock(&self.input).take();
        let mut state = self
            .changed
            .wait_timeout_while(lock(&self.state), POST_EXIT_PIPE_DRAIN_GRACE, |state| {
                state.open_readers > 0
            })
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        state.exit = Some(ProcessExit {
            code: status.and_then(|status| status.code()),
            duration,
        });
        drop(state);
        self.changed.notify_all();
    }

    fn write(
        &self,
        request: &TerminalWriteRequest,
        cancel: &TerminalCancelToken,
    ) -> Result<ProcessWriteResult, TerminalError> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let length = request.text.len();
        {
            let mut input = lock(&self.input);
            let Some(queue) = input.as_ref() else {
                return Err(TerminalError::ProcessInputClosed(self.id.clone()));
            };
            if length > 0 {
                if self.queued_input_bytes.load(Ordering::Acquire) + length > MAX_QUEUED_INPUT_BYTES
                {
                    return Err(TerminalError::InvalidInput(format!(
                        "process `{}` is not reading its input; at most {MAX_QUEUED_INPUT_BYTES} bytes can be queued",
                        self.id
                    )));
                }
                self.queued_input_bytes.fetch_add(length, Ordering::AcqRel);
                let job = InputJob {
                    bytes: request.text.clone().into_bytes(),
                    delivered: sender,
                };
                if queue.send(job).is_err() {
                    input.take();
                    return Err(TerminalError::ProcessInputClosed(self.id.clone()));
                }
            }
            if request.close_stdin {
                input.take();
            }
        }
        let deadline = Instant::now() + INPUT_DELIVERY_TIMEOUT;
        let delivered = length == 0
            || loop {
                match receiver.recv_timeout(WAIT_SLICE) {
                    Ok(Ok(())) => break true,
                    Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(TerminalError::ProcessInputClosed(self.id.clone()));
                    }
                    Err(mpsc::RecvTimeoutError::Timeout)
                        if cancel.is_cancelled() || Instant::now() >= deadline =>
                    {
                        break false;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            };
        Ok(ProcessWriteResult {
            process_id: self.id.clone(),
            delivered,
            stdin_open: lock(&self.input).is_some(),
        })
    }
}

fn pump_input(
    mut stdin: ChildStdin,
    jobs: mpsc::Receiver<InputJob>,
    queued_input_bytes: Arc<AtomicUsize>,
) {
    for job in jobs {
        let result = stdin.write_all(&job.bytes).and_then(|()| stdin.flush());
        queued_input_bytes.fetch_sub(job.bytes.len(), Ordering::AcqRel);
        let failed = result.is_err();
        let _ = job.delivered.try_send(result);
        if failed {
            break;
        }
    }
}

struct ManagerInner {
    next_sequence: AtomicU64,
    max_live_per_session: usize,
    buffer_bytes: usize,
    processes: Mutex<BTreeMap<String, Arc<AgentProcess>>>,
}

impl Drop for ManagerInner {
    fn drop(&mut self) {
        for process in lock(&self.processes).values() {
            process.terminate();
        }
    }
}

/// Owner of the long-running processes started by agent sessions.
///
/// Clones share the same processes; every process tree is killed once the last clone is dropped.
#[derive(Clone)]
pub struct AgentProcessManager {
    inner: Arc<ManagerInner>,
}

impl std::fmt::Debug for AgentProcessManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentProcessManager")
            .field("processes", &lock(&self.inner.processes).len())
            .finish_non_exhaustive()
    }
}

impl Default for AgentProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentProcessManager {
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_LIVE_PROCESSES, DEFAULT_PROCESS_BUFFER_BYTES)
    }

    pub fn with_limits(max_live_per_session: usize, buffer_bytes: usize) -> Self {
        Self {
            inner: Arc::new(ManagerInner {
                next_sequence: AtomicU64::new(1),
                max_live_per_session,
                buffer_bytes,
                processes: Mutex::new(BTreeMap::new()),
            }),
        }
    }

    /// Starts a process owned by `session_id` and waits briefly for its first output.
    /// Cancelling during that wait stops the process again.
    pub(crate) fn start(
        &self,
        sandbox: &WorkspaceSandbox,
        config: &TerminalPluginConfig,
        isolation: &CommandIsolation,
        session_id: Option<&str>,
        request: TerminalStartRequest,
        cancel: &TerminalCancelToken,
    ) -> Result<ProcessOutput, TerminalError> {
        let wait = wait_duration(request.wait_ms.unwrap_or(DEFAULT_START_WAIT_MS))?;
        let max_bytes = output_limit(request.max_output_bytes, config)?;
        let label = request
            .label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned);
        if label
            .as_ref()
            .is_some_and(|label| label.chars().count() > MAX_LABEL_CHARS)
        {
            return Err(TerminalError::InvalidInput(format!(
                "label must be at most {MAX_LABEL_CHARS} characters"
            )));
        }
        let command = TerminalExecRequest {
            args: request.args,
            cwd: request.cwd,
            ..TerminalExecRequest::new(request.program)
        };
        let process = self.spawn(sandbox, config, isolation, session_id, label, command)?;
        if !process.wait_for_output(None, wait, cancel) {
            process.terminate();
            process.wait_for_exit(STOP_TIMEOUT);
            lock(&self.inner.processes).remove(&process.id);
            return Ok(process.cancelled_output());
        }
        Ok(process.consume_output(None, max_bytes))
    }

    fn spawn(
        &self,
        sandbox: &WorkspaceSandbox,
        config: &TerminalPluginConfig,
        isolation: &CommandIsolation,
        session_id: Option<&str>,
        label: Option<String>,
        command: TerminalExecRequest,
    ) -> Result<Arc<AgentProcess>, TerminalError> {
        let mut processes = lock(&self.inner.processes);
        prune_finished(&mut processes, session_id);
        let live = processes
            .values()
            .filter(|process| process.session_id.as_deref() == session_id && process.is_live())
            .count();
        if live >= self.inner.max_live_per_session {
            return Err(TerminalError::ProcessLimit(self.inner.max_live_per_session));
        }

        let SpawnedCommand {
            mut child,
            process_tree,
            cwd,
        } = spawn_sandboxed_command(sandbox, config, &command, isolation, Stdio::piped())?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (input, jobs) = mpsc::channel();
        let sequence = self.inner.next_sequence.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let process = Arc::new(AgentProcess {
            id: format!("proc-{sequence}"),
            sequence,
            session_id: session_id.map(str::to_owned),
            label,
            program: command.program,
            args: command.args,
            cwd: cwd.to_string_lossy().into_owned(),
            pid: child.id(),
            started,
            started_at_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, millis),
            handle: Mutex::new(ProcessHandle {
                child,
                tree: Some(process_tree),
            }),
            input: Mutex::new(Some(input)),
            queued_input_bytes: Arc::new(AtomicUsize::new(0)),
            state: Mutex::new(ProcessState {
                buffer: OutputBuffer::new(self.inner.buffer_bytes),
                read_cursor: 0,
                last_output: started,
                open_readers: usize::from(stdout.is_some()) + usize::from(stderr.is_some()),
                stopped: false,
                exit: None,
            }),
            changed: Condvar::new(),
        });
        processes.insert(process.id.clone(), Arc::clone(&process));
        drop(processes);

        if let Some(stdin) = stdin {
            let queued = Arc::clone(&process.queued_input_bytes);
            std::thread::spawn(move || pump_input(stdin, jobs, queued));
        }
        if let Some(pipe) = stdout {
            let process = Arc::clone(&process);
            std::thread::spawn(move || process.pump_output(pipe));
        }
        if let Some(pipe) = stderr {
            let process = Arc::clone(&process);
            std::thread::spawn(move || process.pump_output(pipe));
        }
        let supervised = Arc::clone(&process);
        std::thread::spawn(move || supervised.supervise());
        Ok(process)
    }

    fn owned(
        &self,
        session_id: Option<&str>,
        process_id: &str,
    ) -> Result<Arc<AgentProcess>, TerminalError> {
        self.find(process_id)
            .filter(|process| process.session_id.as_deref() == session_id)
            .ok_or_else(|| TerminalError::ProcessNotFound(process_id.to_owned()))
    }

    fn find(&self, process_id: &str) -> Option<Arc<AgentProcess>> {
        lock(&self.inner.processes).get(process_id).cloned()
    }

    pub(crate) fn read(
        &self,
        config: &TerminalPluginConfig,
        session_id: Option<&str>,
        request: &TerminalReadRequest,
        cancel: &TerminalCancelToken,
    ) -> Result<ProcessOutput, TerminalError> {
        let process = self.owned(session_id, &request.process_id)?;
        let wait = wait_duration(request.wait_ms.unwrap_or(0))?;
        let max_bytes = output_limit(request.max_output_bytes, config)?;
        if !process.wait_for_output(request.cursor, wait, cancel) {
            return Ok(process.cancelled_output());
        }
        Ok(process.consume_output(request.cursor, max_bytes))
    }

    pub(crate) fn write(
        &self,
        session_id: Option<&str>,
        request: &TerminalWriteRequest,
        cancel: &TerminalCancelToken,
    ) -> Result<ProcessWriteResult, TerminalError> {
        if request.text.is_empty() && !request.close_stdin {
            return Err(TerminalError::InvalidInput(
                "text must not be empty unless close_stdin is set".into(),
            ));
        }
        self.owned(session_id, &request.process_id)?
            .write(request, cancel)
    }

    pub(crate) fn stop(
        &self,
        config: &TerminalPluginConfig,
        session_id: Option<&str>,
        request: &TerminalStopRequest,
    ) -> Result<ProcessOutput, TerminalError> {
        let process = self.owned(session_id, &request.process_id)?;
        process.terminate();
        process.wait_for_exit(STOP_TIMEOUT);
        Ok(process.consume_output(None, config.max_output_bytes))
    }

    pub(crate) fn list(&self, session_id: Option<&str>) -> Vec<ProcessInfo> {
        let mut processes = self.list_all();
        processes.retain(|process| process.session_id.as_deref() == session_id);
        processes
    }

    /// Lists the processes of every session in start order.
    pub fn list_all(&self) -> Vec<ProcessInfo> {
        let mut processes: Vec<_> = lock(&self.inner.processes).values().cloned().collect();
        processes.sort_by_key(|process| process.sequence);
        processes.iter().map(|process| process.info()).collect()
    }

    /// Returns output from `cursor` on without affecting what the owning agent reads next.
    pub fn peek_output(
        &self,
        process_id: &str,
        cursor: u64,
        max_bytes: usize,
    ) -> Result<ProcessOutput, TerminalError> {
        let process = self
            .find(process_id)
            .ok_or_else(|| TerminalError::ProcessNotFound(process_id.to_owned()))?;
        let state = lock(&process.state);
        let slice = state.buffer.slice(cursor, max_bytes);
        Ok(process.output(&state, slice, false))
    }

    /// The last output of a process, without affecting what the owning agent reads next.
    pub fn tail_output(&self, process_id: &str, max_bytes: usize) -> Option<String> {
        let process = self.find(process_id)?;
        let state = lock(&process.state);
        let cursor = state.buffer.end().saturating_sub(max_bytes as u64);
        Some(state.buffer.slice(cursor, max_bytes).text)
    }

    /// Kills one process tree. The process stays listed so its owner can see that it was stopped.
    /// Returns `false` when it had already exited or does not exist.
    pub fn stop_process(&self, process_id: &str) -> bool {
        self.find(process_id)
            .is_some_and(|process| process.terminate())
    }

    /// Kills and forgets all processes of `session_id`, returning how many were still running.
    pub fn stop_session(&self, session_id: &str) -> usize {
        self.stop_matching(|process| process.session_id.as_deref() == Some(session_id))
    }

    /// Kills and forgets all processes, returning how many were still running.
    pub fn stop_all(&self) -> usize {
        self.stop_matching(|_| true)
    }

    fn stop_matching(&self, matches: impl Fn(&AgentProcess) -> bool) -> usize {
        let mut stopped = 0;
        lock(&self.inner.processes).retain(|_, process| {
            if !matches(process) {
                return true;
            }
            stopped += usize::from(process.terminate());
            false
        });
        stopped
    }
}

fn prune_finished(processes: &mut BTreeMap<String, Arc<AgentProcess>>, session_id: Option<&str>) {
    processes.retain(|_, process| {
        process.session_id.as_deref() != session_id || !process.is_fully_read()
    });
    let mut finished: Vec<(u64, String)> = processes
        .values()
        .filter(|process| process.session_id.as_deref() == session_id && !process.is_live())
        .map(|process| (process.sequence, process.id.clone()))
        .collect();
    finished.sort_unstable();
    let excess = finished.len().saturating_sub(MAX_FINISHED_PROCESSES);
    for (_, id) in finished.into_iter().take(excess) {
        processes.remove(&id);
    }
}

fn wait_duration(wait_ms: u64) -> Result<Duration, TerminalError> {
    if wait_ms > MAX_PROCESS_WAIT_MS {
        return Err(TerminalError::InvalidInput(format!(
            "wait_ms must be at most {MAX_PROCESS_WAIT_MS}"
        )));
    }
    Ok(Duration::from_millis(wait_ms))
}

fn output_limit(
    requested: Option<usize>,
    config: &TerminalPluginConfig,
) -> Result<usize, TerminalError> {
    if requested == Some(0) {
        return Err(TerminalError::InvalidInput(
            "max_output_bytes must be greater than zero".into(),
        ));
    }
    Ok(requested
        .unwrap_or(config.max_output_bytes)
        .min(config.max_output_bytes))
}
