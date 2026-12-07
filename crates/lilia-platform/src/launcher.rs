use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{PlatformError, PlatformResult};

/// Relative directory under `$LILIA_HOME` holding runtime lock files.
pub const INSTANCE_LOCK_REL_DIR: &str = "run";

/// Single-instance lock & IPC descriptor file name inside `$LILIA_HOME/run/`.
pub const INSTANCE_LOCK_FILE_NAME: &str = "instance.json";

const IPC_CONNECT_TIMEOUT: Duration = Duration::from_millis(1_500);
const IPC_IO_TIMEOUT: Duration = Duration::from_millis(2_000);
const MAX_IPC_LINE_BYTES: usize = 64 * 1024;
const MAX_ACQUIRE_ATTEMPTS: usize = 4;

/// Structured CLI launch / handoff request forwarded to or queued for the primary desktop instance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchRequest {
    pub project_path: Option<PathBuf>,
    pub mode: Option<String>,
    pub new_task_title: Option<String>,
    pub prompt: Option<String>,
    pub import_legacy_path: Option<PathBuf>,
}

impl LaunchRequest {
    /// Returns `true` if no launch action fields are set.
    pub fn is_empty(&self) -> bool {
        self.project_path.is_none()
            && self.mode.is_none()
            && self.new_task_title.is_none()
            && self.prompt.is_none()
            && self.import_legacy_path.is_none()
    }
}

/// Result of attempting to claim single-instance ownership for a `$LILIA_HOME`.
#[derive(Debug)]
pub enum SingleInstanceOutcome {
    /// This process is the primary instance and holds the lock + IPC listener until dropped.
    Primary(SingleInstanceGuard),
    /// An already-running primary instance accepted the forwarded [`LaunchRequest`].
    Forwarded,
}

/// RAII guard owning the single-instance lock file and local loopback IPC listener.
#[derive(Debug)]
pub struct SingleInstanceGuard {
    lock_path: PathBuf,
    local_addr: SocketAddr,
    pid: u32,
    token: String,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SingleInstanceGuard {
    /// Path to `$LILIA_HOME/run/instance.json`.
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// Loopback socket address of the local single-instance IPC listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Process ID recorded in the lock file.
    pub fn pid(&self) -> u32 {
        self.pid
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.local_addr, Duration::from_millis(250));
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if let Ok(raw) = fs::read_to_string(&self.lock_path)
            && let Ok(record) = parse_instance_lock_json(&raw)
            && record.pid == self.pid
            && record.port == self.local_addr.port()
            && constant_time_eq(&record.token, &self.token)
        {
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

type LaunchCallback = Arc<dyn Fn(LaunchRequest) + Send + Sync>;

struct LaunchHandoffHub {
    queue: Mutex<VecDeque<LaunchRequest>>,
    callback: Mutex<Option<LaunchCallback>>,
}

impl LaunchHandoffHub {
    fn global() -> &'static Self {
        static HUB: OnceLock<LaunchHandoffHub> = OnceLock::new();
        HUB.get_or_init(|| LaunchHandoffHub {
            queue: Mutex::new(VecDeque::new()),
            callback: Mutex::new(None),
        })
    }

    fn enqueue(&self, request: LaunchRequest) {
        let cb = self.callback.lock().ok().and_then(|guard| guard.clone());
        if let Some(cb) = cb {
            cb(request);
            return;
        }
        if let Ok(mut queue) = self.queue.lock() {
            queue.push_back(request);
        }
    }

    fn take_pending(&self) -> Vec<LaunchRequest> {
        match self.queue.lock() {
            Ok(mut queue) => queue.drain(..).collect(),
            Err(poisoned) => poisoned.into_inner().drain(..).collect(),
        }
    }

    fn has_pending(&self) -> bool {
        match self.queue.lock() {
            Ok(queue) => !queue.is_empty(),
            Err(poisoned) => !poisoned.into_inner().is_empty(),
        }
    }

    fn set_callback(&self, callback: Option<LaunchCallback>) {
        if let Ok(mut slot) = self.callback.lock() {
            *slot = callback.clone();
        }
        if let Some(cb) = callback {
            for pending in self.take_pending() {
                cb(pending);
            }
        }
    }
}

/// Enqueues a [`LaunchRequest`] into the process handoff queue (or dispatches to the active callback).
pub fn enqueue_launch_request(request: LaunchRequest) {
    LaunchHandoffHub::global().enqueue(request);
}

/// Drains and returns all pending [`LaunchRequest`] items in FIFO order.
pub fn take_pending_launch_requests() -> Vec<LaunchRequest> {
    LaunchHandoffHub::global().take_pending()
}

/// Returns `true` if at least one [`LaunchRequest`] is waiting in the handoff queue.
pub fn has_pending_launch_requests() -> bool {
    LaunchHandoffHub::global().has_pending()
}

/// Registers (or clears) a direct callback for incoming [`LaunchRequest`] handoffs.
///
/// Any requests already queued are immediately delivered to the new callback in FIFO order.
pub fn set_launch_request_callback(callback: Option<Arc<dyn Fn(LaunchRequest) + Send + Sync>>) {
    LaunchHandoffHub::global().set_callback(callback);
}

/// Claims single-instance ownership for `lilia_home`, or forwards `initial_request` to the
/// already-running primary instance over local loopback IPC.
///
/// Incoming requests (and non-empty `initial_request` on cold start) are delivered to the
/// process handoff queue readable via [`take_pending_launch_requests`] or
/// [`set_launch_request_callback`].
pub fn acquire_single_instance(
    lilia_home: &Path,
    initial_request: LaunchRequest,
) -> PlatformResult<SingleInstanceOutcome> {
    acquire_single_instance_with_handler(lilia_home, initial_request, enqueue_launch_request)
}

/// Claims single-instance ownership for `lilia_home`, invoking `on_request` for every forwarded
/// [`LaunchRequest`] (and for a non-empty `initial_request` when becoming primary).
pub fn acquire_single_instance_with_handler<F>(
    lilia_home: &Path,
    initial_request: LaunchRequest,
    on_request: F,
) -> PlatformResult<SingleInstanceOutcome>
where
    F: Fn(LaunchRequest) + Send + Sync + 'static,
{
    let run_dir = lilia_home.join(INSTANCE_LOCK_REL_DIR);
    fs::create_dir_all(&run_dir).map_err(|error| {
        PlatformError::new(
            "single_instance_dir_failed",
            format!(
                "failed to create runtime lock directory {}: {error}",
                run_dir.display()
            ),
            true,
        )
    })?;
    let lock_path = run_dir.join(INSTANCE_LOCK_FILE_NAME);
    let handler: LaunchCallback = Arc::new(on_request);

    for _attempt in 0..MAX_ACQUIRE_ATTEMPTS {
        if lock_path.exists() {
            match try_forward_to_existing(&lock_path, &initial_request) {
                ExistingLockState::Forwarded => return Ok(SingleInstanceOutcome::Forwarded),
                ExistingLockState::Stale => {
                    let _ = fs::remove_file(&lock_path);
                }
            }
        }

        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .map_err(|error| {
                PlatformError::new(
                    "single_instance_bind_failed",
                    format!("failed to bind single-instance IPC listener: {error}"),
                    true,
                )
            })?;
        let local_addr = listener.local_addr().map_err(|error| {
            PlatformError::new(
                "single_instance_bind_failed",
                format!("failed to read single-instance listener address: {error}"),
                true,
            )
        })?;

        let pid = std::process::id();
        let token = generate_ipc_token()?;
        let record = InstanceLockRecord {
            pid,
            port: local_addr.port(),
            token: token.clone(),
            started_at_unix_ms: now_unix_ms(),
        };
        let encoded = encode_instance_lock_json(&record);

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                if let Err(error) = file
                    .write_all(encoded.as_bytes())
                    .and_then(|_| file.flush())
                {
                    let _ = fs::remove_file(&lock_path);
                    return Err(PlatformError::new(
                        "single_instance_lock_write_failed",
                        format!(
                            "failed to write single-instance lock {}: {error}",
                            lock_path.display()
                        ),
                        true,
                    ));
                }
                drop(file);

                if !initial_request.is_empty() {
                    handler(initial_request);
                }

                let shutdown = Arc::new(AtomicBool::new(false));
                let shutdown_worker = Arc::clone(&shutdown);
                let expected_token = token.clone();
                let worker_handler = Arc::clone(&handler);

                let thread = std::thread::Builder::new()
                    .name("lilia-single-instance".to_string())
                    .spawn(move || {
                        run_ipc_listener(listener, expected_token, shutdown_worker, worker_handler);
                    })
                    .map_err(|error| {
                        let _ = fs::remove_file(&lock_path);
                        PlatformError::new(
                            "single_instance_thread_failed",
                            format!("failed to spawn single-instance IPC thread: {error}"),
                            true,
                        )
                    })?;

                return Ok(SingleInstanceOutcome::Primary(SingleInstanceGuard {
                    lock_path,
                    local_addr,
                    pid,
                    token,
                    shutdown,
                    thread: Some(thread),
                }));
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                drop(listener);
                continue;
            }
            Err(error) => {
                return Err(PlatformError::new(
                    "single_instance_lock_failed",
                    format!(
                        "failed to create single-instance lock {}: {error}",
                        lock_path.display()
                    ),
                    true,
                ));
            }
        }
    }

    Err(PlatformError::new(
        "single_instance_contention",
        format!(
            "failed to acquire or forward single-instance lock at {} after {MAX_ACQUIRE_ATTEMPTS} attempts",
            lock_path.display()
        ),
        true,
    ))
}

#[derive(Debug, PartialEq, Eq)]
struct InstanceLockRecord {
    pid: u32,
    port: u16,
    token: String,
    started_at_unix_ms: u64,
}

enum ExistingLockState {
    Forwarded,
    Stale,
}

fn try_forward_to_existing(lock_path: &Path, request: &LaunchRequest) -> ExistingLockState {
    let Ok(raw) = fs::read_to_string(lock_path) else {
        return ExistingLockState::Stale;
    };
    let Ok(record) = parse_instance_lock_json(&raw) else {
        return ExistingLockState::Stale;
    };
    if record.port == 0 || record.token.is_empty() || !is_process_alive(record.pid) {
        return ExistingLockState::Stale;
    }

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), record.port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, IPC_CONNECT_TIMEOUT) else {
        return ExistingLockState::Stale;
    };
    let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));

    let payload = encode_ipc_request_line(&record.token, request);
    if stream.write_all(payload.as_bytes()).is_err() || stream.flush().is_err() {
        return ExistingLockState::Stale;
    }

    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    match reader.read_line(&mut response) {
        Ok(n) if n > 0 && parse_ipc_ack_ok(&response) => ExistingLockState::Forwarded,
        _ => ExistingLockState::Stale,
    }
}

fn run_ipc_listener(
    listener: TcpListener,
    expected_token: String,
    shutdown: Arc<AtomicBool>,
    handler: LaunchCallback,
) {
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(mut stream) = incoming else {
            if shutdown.load(Ordering::SeqCst) {
                break;
            }
            continue;
        };
        let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
        handle_ipc_connection(&mut stream, &expected_token, &handler);
    }
}

fn handle_ipc_connection(stream: &mut TcpStream, expected_token: &str, handler: &LaunchCallback) {
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 256];
    loop {
        match std::io::Read::read(stream, &mut byte) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(pos) = byte[..n].iter().position(|&b| b == b'\n') {
                    buf.extend_from_slice(&byte[..pos]);
                    break;
                }
                buf.extend_from_slice(&byte[..n]);
                if buf.len() > MAX_IPC_LINE_BYTES {
                    let _ = stream.write_all(b"{\"ok\":false,\"error\":\"payload_too_large\"}\n");
                    let _ = stream.flush();
                    return;
                }
            }
            Err(_) => return,
        }
    }

    if buf.is_empty() {
        return;
    }
    let Ok(line) = std::str::from_utf8(&buf) else {
        let _ = stream.write_all(b"{\"ok\":false,\"error\":\"invalid_utf8\"}\n");
        let _ = stream.flush();
        return;
    };

    let Ok((token, request)) = parse_ipc_request_line(line) else {
        let _ = stream.write_all(b"{\"ok\":false,\"error\":\"invalid_request\"}\n");
        let _ = stream.flush();
        return;
    };

    if !constant_time_eq(&token, expected_token) {
        let _ = stream.write_all(b"{\"ok\":false,\"error\":\"unauthorized\"}\n");
        let _ = stream.flush();
        return;
    }

    handler(request);
    let _ = stream.write_all(b"{\"ok\":true}\n");
    let _ = stream.flush();
}

/// Checks whether an OS process with the given `pid` is currently alive.
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        const ERROR_ACCESS_DENIED: u32 = 5;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(
                dw_desired_access: u32,
                b_inherit_handle: i32,
                dw_process_id: u32,
            ) -> *mut core::ffi::c_void;
            fn GetExitCodeProcess(h_process: *mut core::ffi::c_void, lp_exit_code: *mut u32)
            -> i32;
            fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
            fn GetLastError() -> u32;
        }

        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
        }
        let mut exit_code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        unsafe {
            CloseHandle(handle);
        }
        ok != 0 && exit_code == STILL_ACTIVE
    }
    #[cfg(unix)]
    {
        const EPERM: i32 = 1;
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let Ok(raw_pid) = i32::try_from(pid) else {
            return false;
        };
        if unsafe { kill(raw_pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(EPERM)
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        false
    }
}

fn generate_ipc_token() -> PlatformResult<String> {
    let mut bytes = [0u8; 32];
    #[cfg(target_os = "windows")]
    {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn SystemFunction036(random_buffer: *mut u8, random_buffer_length: u32) -> u8;
        }
        let ok = unsafe { SystemFunction036(bytes.as_mut_ptr(), bytes.len() as u32) };
        if ok == 0 {
            return Err(PlatformError::new(
                "single_instance_rng_failed",
                "OS CSPRNG failed while generating single-instance IPC token",
                true,
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut urandom = fs::File::open("/dev/urandom").map_err(|error| {
            PlatformError::new(
                "single_instance_rng_failed",
                format!("failed to open /dev/urandom: {error}"),
                true,
            )
        })?;
        urandom.read_exact(&mut bytes).map_err(|error| {
            PlatformError::new(
                "single_instance_rng_failed",
                format!("failed to read /dev/urandom: {error}"),
                true,
            )
        })?;
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(hex_nibble(b >> 4));
        out.push(hex_nibble(b & 0x0f));
    }
    Ok(out)
}

fn hex_nibble(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'a' + (n - 10)) as char,
        _ => '0',
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn encode_opt_str(value: Option<&str>) -> String {
    match value {
        Some(v) => json_escape(v),
        None => "null".to_string(),
    }
}

fn encode_instance_lock_json(record: &InstanceLockRecord) -> String {
    format!(
        "{{\"pid\":{},\"port\":{},\"token\":{},\"started_at_unix_ms\":{}}}\n",
        record.pid,
        record.port,
        json_escape(&record.token),
        record.started_at_unix_ms
    )
}

fn encode_ipc_request_line(token: &str, req: &LaunchRequest) -> String {
    let project_path = req
        .project_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let import_legacy_path = req
        .import_legacy_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    format!(
        "{{\"token\":{},\"project_path\":{},\"mode\":{},\"new_task_title\":{},\"prompt\":{},\"import_legacy_path\":{}}}\n",
        json_escape(token),
        encode_opt_str(project_path.as_deref()),
        encode_opt_str(req.mode.as_deref()),
        encode_opt_str(req.new_task_title.as_deref()),
        encode_opt_str(req.prompt.as_deref()),
        encode_opt_str(import_legacy_path.as_deref()),
    )
}

fn parse_instance_lock_json(raw: &str) -> Result<InstanceLockRecord, ()> {
    let fields = parse_flat_json_object(raw)?;
    let pid = match fields.get("pid") {
        Some(JsonScalar::Number(v)) => u32::try_from(*v).map_err(|_| ())?,
        _ => return Err(()),
    };
    let port = match fields.get("port") {
        Some(JsonScalar::Number(v)) => u16::try_from(*v).map_err(|_| ())?,
        _ => return Err(()),
    };
    let token = match fields.get("token") {
        Some(JsonScalar::String(v)) => v.clone(),
        _ => return Err(()),
    };
    let started_at_unix_ms = match fields.get("started_at_unix_ms") {
        Some(JsonScalar::Number(v)) => *v,
        None => 0,
        _ => return Err(()),
    };
    Ok(InstanceLockRecord {
        pid,
        port,
        token,
        started_at_unix_ms,
    })
}

fn parse_ipc_request_line(raw: &str) -> Result<(String, LaunchRequest), ()> {
    let fields = parse_flat_json_object(raw)?;
    let token = match fields.get("token") {
        Some(JsonScalar::String(v)) => v.clone(),
        _ => return Err(()),
    };
    let project_path = match fields.get("project_path") {
        Some(JsonScalar::String(v)) => Some(PathBuf::from(v)),
        Some(JsonScalar::Null) | None => None,
        _ => return Err(()),
    };
    let mode = match fields.get("mode") {
        Some(JsonScalar::String(v)) => Some(v.clone()),
        Some(JsonScalar::Null) | None => None,
        _ => return Err(()),
    };
    let new_task_title = match fields.get("new_task_title") {
        Some(JsonScalar::String(v)) => Some(v.clone()),
        Some(JsonScalar::Null) | None => None,
        _ => return Err(()),
    };
    let prompt = match fields.get("prompt") {
        Some(JsonScalar::String(v)) => Some(v.clone()),
        Some(JsonScalar::Null) | None => None,
        _ => return Err(()),
    };
    let import_legacy_path = match fields.get("import_legacy_path") {
        Some(JsonScalar::String(v)) => Some(PathBuf::from(v)),
        Some(JsonScalar::Null) | None => None,
        _ => return Err(()),
    };
    Ok((
        token,
        LaunchRequest {
            project_path,
            mode,
            new_task_title,
            prompt,
            import_legacy_path,
        },
    ))
}

fn parse_ipc_ack_ok(raw: &str) -> bool {
    parse_flat_json_object(raw)
        .ok()
        .and_then(|map| map.get("ok").cloned())
        == Some(JsonScalar::Bool(true))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JsonScalar {
    String(String),
    Number(u64),
    Bool(bool),
    Null,
}

fn parse_flat_json_object(raw: &str) -> Result<std::collections::HashMap<String, JsonScalar>, ()> {
    let mut chars = raw.chars().peekable();
    skip_ws(&mut chars);
    if chars.next() != Some('{') {
        return Err(());
    }
    let mut map = std::collections::HashMap::new();
    skip_ws(&mut chars);
    if chars.peek() == Some(&'}') {
        chars.next();
        return Ok(map);
    }
    loop {
        skip_ws(&mut chars);
        let key = parse_json_string(&mut chars)?;
        skip_ws(&mut chars);
        if chars.next() != Some(':') {
            return Err(());
        }
        skip_ws(&mut chars);
        let value = parse_json_scalar(&mut chars)?;
        map.insert(key, value);
        skip_ws(&mut chars);
        match chars.next() {
            Some(',') => continue,
            Some('}') => break,
            _ => return Err(()),
        }
    }
    Ok(map)
}

fn skip_ws(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while matches!(chars.peek(), Some(' ' | '\t' | '\r' | '\n')) {
        chars.next();
    }
}

fn parse_json_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<String, ()> {
    if chars.next() != Some('"') {
        return Err(());
    }
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('b') => out.push('\u{0008}'),
                Some('f') => out.push('\u{000c}'),
                Some('u') => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next().ok_or(())?);
                    }
                    let code = u32::from_str_radix(&hex, 16).map_err(|_| ())?;
                    let decoded = char::from_u32(code).ok_or(())?;
                    out.push(decoded);
                }
                _ => return Err(()),
            },
            c => out.push(c),
        }
    }
    Err(())
}

fn parse_json_scalar(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Result<JsonScalar, ()> {
    match chars.peek() {
        Some('"') => parse_json_string(chars).map(JsonScalar::String),
        Some('t') => {
            expect_literal(chars, "true")?;
            Ok(JsonScalar::Bool(true))
        }
        Some('f') => {
            expect_literal(chars, "false")?;
            Ok(JsonScalar::Bool(false))
        }
        Some('n') => {
            expect_literal(chars, "null")?;
            Ok(JsonScalar::Null)
        }
        Some(c) if c.is_ascii_digit() => {
            let mut digits = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    digits.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            digits
                .parse::<u64>()
                .map(JsonScalar::Number)
                .map_err(|_| ())
        }
        _ => Err(()),
    }
}

fn expect_literal(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    expected: &str,
) -> Result<(), ()> {
    for target in expected.chars() {
        if chars.next() != Some(target) {
            return Err(());
        }
    }
    Ok(())
}

/// Hands a path to the OS default handler. The path is canonicalised first, so
/// a missing target fails here instead of silently opening nothing.
pub fn open_path(path: PathBuf) -> PlatformResult<()> {
    let path = resolve(path, "path_open_invalid")?;
    default_opener()
        .arg(&path)
        .spawn()
        .map_err(|error| {
            PlatformError::new(
                "path_open_failed",
                format!("failed to open {}: {error}", path.display()),
                true,
            )
        })
        .map(drop)
}

/// Only HTTP and HTTPS are launched. Anything else — `file:`, `javascript:`, a
/// bare executable path — is rejected before reaching the OS.
pub fn open_external(uri: &str) -> PlatformResult<()> {
    let uri = validated_external_uri(uri)?;
    default_opener()
        .arg(&uri)
        .spawn()
        .map_err(|error| {
            PlatformError::new(
                "external_open_failed",
                format!("failed to open `{uri}`: {error}"),
                true,
            )
        })
        .map(drop)
}

pub fn open_terminal(path: PathBuf) -> PlatformResult<()> {
    let path = validated_directory(path)?;
    #[cfg(target_os = "windows")]
    {
        match Command::new("wt.exe").arg("-d").arg(&path).spawn() {
            Ok(_) => return Ok(()),
            Err(windows_terminal_error) => {
                Command::new("powershell.exe")
                    .args(["-NoExit", "-Command", "Set-Location", "-LiteralPath"])
                    .arg(&path)
                    .spawn()
                    .map_err(|powershell_error| {
                        PlatformError::new(
                            "terminal_open_failed",
                            format!(
                                "failed to open a terminal for {}: Windows Terminal: {windows_terminal_error}; PowerShell: {powershell_error}",
                                path.display()
                            ),
                            true,
                        )
                    })?;
            }
        }
    }
    #[cfg(target_os = "macos")]
    Command::new("open")
        .args(["-a", "Terminal"])
        .arg(&path)
        .spawn()
        .map_err(|error| terminal_failure(&path, error))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    Command::new("x-terminal-emulator")
        .arg("--working-directory")
        .arg(&path)
        .spawn()
        .map_err(|error| terminal_failure(&path, error))?;
    Ok(())
}

pub fn open_code_editor(path: PathBuf) -> PlatformResult<()> {
    let path = validated_directory(path)?;
    let mut errors = Vec::new();
    #[cfg(target_os = "windows")]
    {
        let mut executable = Command::new("code.exe");
        executable.arg(&path);
        if spawn_ok(&mut executable, &mut errors) {
            return Ok(());
        }
        let mut command_script = Command::new("cmd.exe");
        command_script
            .args(["/D", "/S", "/C", "code.cmd"])
            .arg(&path);
        if spawn_ok(&mut command_script, &mut errors) {
            return Ok(());
        }
    }
    let mut path_command = Command::new("code");
    path_command.arg(&path);
    if spawn_ok(&mut path_command, &mut errors) {
        return Ok(());
    }
    Err(PlatformError::new(
        "code_editor_open_failed",
        format!(
            "failed to open {} in VS Code: {}",
            path.display(),
            errors.join("; ")
        ),
        true,
    ))
}

/// Canonicalises and requires an existing directory. Used for every launcher
/// that hands a working directory to another process.
pub fn validated_directory(path: PathBuf) -> PlatformResult<PathBuf> {
    let path = resolve(path, "workspace_directory_invalid")?;
    if !path.is_dir() {
        return Err(PlatformError::rejected(
            "workspace_directory_invalid",
            format!("{} is not a directory", path.display()),
        ));
    }
    Ok(path)
}

pub fn validated_external_uri(uri: &str) -> PlatformResult<String> {
    let uri = uri.trim();
    if uri.is_empty() || uri.chars().any(char::is_control) {
        return Err(PlatformError::rejected(
            "external_uri_invalid",
            "external URI must be a non-empty HTTP or HTTPS URL",
        ));
    }
    let scheme = uri
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    if !matches!(scheme.as_deref(), Some("http" | "https")) {
        return Err(PlatformError::rejected(
            "external_uri_unsupported",
            "only HTTP and HTTPS links are opened",
        ));
    }
    Ok(uri.to_owned())
}

fn resolve(path: PathBuf, code: &'static str) -> PlatformResult<PathBuf> {
    path.canonicalize()
        .map(platform_compatible_path)
        .map_err(|error| {
            PlatformError::rejected(
                code,
                format!("failed to resolve {}: {error}", path.display()),
            )
        })
}

/// Windows canonicalisation yields `\\?\` extended paths, which `explorer.exe`
/// and most shells refuse.
fn platform_compatible_path(path: PathBuf) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let value = path.to_string_lossy();
        if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = value.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn default_opener() -> Command {
    #[cfg(target_os = "windows")]
    return Command::new("explorer.exe");
    #[cfg(target_os = "macos")]
    return Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    return Command::new("xdg-open");
}

#[cfg(unix)]
fn terminal_failure(path: &std::path::Path, error: std::io::Error) -> PlatformError {
    PlatformError::new(
        "terminal_open_failed",
        format!("failed to open a terminal for {}: {error}", path.display()),
        true,
    )
}

fn spawn_ok(command: &mut Command, errors: &mut Vec<String>) -> bool {
    match command.spawn() {
        Ok(_) => true,
        Err(error) => {
            errors.push(error.to_string());
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn external_links_accept_web_urls_and_reject_local_or_executable_schemes() {
        assert_eq!(
            validated_external_uri(" HTTPS://example.com/docs ").unwrap(),
            "HTTPS://example.com/docs"
        );
        assert_eq!(
            validated_external_uri("file:///C:/Windows/System32/cmd.exe")
                .unwrap_err()
                .code,
            "external_uri_unsupported"
        );
        assert_eq!(
            validated_external_uri("javascript:alert(1)")
                .unwrap_err()
                .code,
            "external_uri_unsupported"
        );
    }

    #[test]
    fn workspace_targets_require_an_existing_directory() {
        let directory = std::env::temp_dir().join(format!(
            "lilia-platform-directory-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        assert!(validated_directory(directory.clone()).unwrap().is_dir());

        let file = directory.join("file.txt");
        std::fs::write(&file, b"not a directory").unwrap();
        assert_eq!(
            validated_directory(file).unwrap_err().code,
            "workspace_directory_invalid"
        );
        assert_eq!(
            validated_directory(directory.join("missing"))
                .unwrap_err()
                .code,
            "workspace_directory_invalid"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn single_instance_forwards_launch_request_and_rejects_bad_token() {
        let home = std::env::temp_dir().join(format!(
            "lilia-single-instance-forward-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&home).unwrap();

        let (tx, rx) = mpsc::channel::<LaunchRequest>();
        let initial = LaunchRequest {
            project_path: Some(PathBuf::from(r"C:\Work\Initial Project")),
            mode: Some("standard".to_string()),
            new_task_title: None,
            prompt: None,
            import_legacy_path: None,
        };

        let primary = acquire_single_instance_with_handler(&home, initial.clone(), move |req| {
            let _ = tx.send(req);
        })
        .expect("acquire primary");

        let guard = match primary {
            SingleInstanceOutcome::Primary(g) => g,
            SingleInstanceOutcome::Forwarded => panic!("first instance must become primary"),
        };

        assert!(guard.lock_path().exists());
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), initial);

        // Raw client with wrong token must be rejected and must NOT deliver to handler.
        {
            let mut raw = TcpStream::connect(guard.local_addr()).expect("connect raw");
            raw.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let bad_line = encode_ipc_request_line(
                "wrong-token",
                &LaunchRequest {
                    project_path: Some(PathBuf::from(r"C:\Work\Evil")),
                    ..Default::default()
                },
            );
            raw.write_all(bad_line.as_bytes()).unwrap();
            raw.flush().unwrap();
            let mut resp = String::new();
            BufReader::new(raw).read_line(&mut resp).unwrap();
            assert!(!parse_ipc_ack_ok(&resp));
            assert!(resp.contains("unauthorized"));
        }
        assert!(rx.recv_timeout(Duration::from_millis(120)).is_err());

        // Second invocation with real LaunchRequest must forward cleanly and return Forwarded.
        let forwarded_req = LaunchRequest {
            project_path: Some(PathBuf::from(r"C:\Work\Second Repo")),
            mode: Some("code".to_string()),
            new_task_title: Some("Fix \"quotes\" & \\path\\".to_string()),
            prompt: Some("Review this diff".to_string()),
            import_legacy_path: Some(PathBuf::from(r"C:\Legacy\lilia.db")),
        };
        let second = acquire_single_instance_with_handler(&home, forwarded_req.clone(), |_| {
            panic!("second instance handler must not be called when forwarded");
        })
        .expect("forward second");
        assert!(matches!(second, SingleInstanceOutcome::Forwarded));

        let received = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(received, forwarded_req);

        let lock_path = guard.lock_path().to_path_buf();
        drop(guard);
        assert!(
            !lock_path.exists(),
            "dropping primary guard must remove its own instance.json"
        );

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn single_instance_recovers_from_stale_dead_pid_and_corrupted_lock_files() {
        let home = std::env::temp_dir().join(format!(
            "lilia-single-instance-stale-{}",
            uuid::Uuid::new_v4()
        ));
        let run_dir = home.join(INSTANCE_LOCK_REL_DIR);
        fs::create_dir_all(&run_dir).unwrap();
        let lock_path = run_dir.join(INSTANCE_LOCK_FILE_NAME);

        // 1. Stale lock pointing to dead PID (u32::MAX - 3 is never a live process).
        let stale_record = InstanceLockRecord {
            pid: u32::MAX - 3,
            port: 1,
            token: "stale-token".to_string(),
            started_at_unix_ms: 1,
        };
        fs::write(&lock_path, encode_instance_lock_json(&stale_record)).unwrap();

        let (tx, _rx) = mpsc::channel();
        let outcome =
            acquire_single_instance_with_handler(&home, LaunchRequest::default(), move |req| {
                let _ = tx.send(req);
            })
            .expect("recover from stale dead-pid lock");
        let guard = match outcome {
            SingleInstanceOutcome::Primary(g) => g,
            SingleInstanceOutcome::Forwarded => panic!("must recover stale lock as primary"),
        };
        assert_eq!(guard.pid(), std::process::id());
        drop(guard);

        // 2. Corrupted JSON lock file must also be cleaned and recovered.
        fs::write(&lock_path, b"{not valid json").unwrap();
        let outcome2 =
            acquire_single_instance_with_handler(&home, LaunchRequest::default(), |_| {})
                .expect("recover from corrupted lock");
        let guard2 = match outcome2 {
            SingleInstanceOutcome::Primary(g) => g,
            SingleInstanceOutcome::Forwarded => panic!("must recover corrupted lock as primary"),
        };
        drop(guard2);
        assert!(!lock_path.exists());

        // 3. Stale lock with alive PID (current process) but closed/unreachable port must recover.
        let closed_port = {
            let tmp = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .expect("ephemeral port");
            tmp.local_addr().unwrap().port()
        };
        let unreachable_record = InstanceLockRecord {
            pid: std::process::id(),
            port: closed_port,
            token: "orphan-token".to_string(),
            started_at_unix_ms: 2,
        };
        fs::write(&lock_path, encode_instance_lock_json(&unreachable_record)).unwrap();
        let outcome3 =
            acquire_single_instance_with_handler(&home, LaunchRequest::default(), |_| {})
                .expect("recover from unreachable port lock");
        assert!(matches!(outcome3, SingleInstanceOutcome::Primary(_)));
        drop(outcome3);

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn handoff_queue_buffers_and_drains_in_fifo_order() {
        let r1 = LaunchRequest {
            project_path: Some(PathBuf::from("/tmp/repo-a")),
            ..Default::default()
        };
        let r2 = LaunchRequest {
            new_task_title: Some("Investigate".to_string()),
            ..Default::default()
        };
        set_launch_request_callback(None);
        let _ = take_pending_launch_requests();

        enqueue_launch_request(r1.clone());
        enqueue_launch_request(r2.clone());
        assert!(has_pending_launch_requests());

        let drained = take_pending_launch_requests();
        assert_eq!(drained, vec![r1, r2]);
        assert!(!has_pending_launch_requests());
    }
}
