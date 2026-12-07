use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{PlatformError, PlatformResult};

const MAX_TITLE_CHARS: usize = 63;
const MAX_BODY_CHARS: usize = 255;
const NOTIFY_IPC_REL_DIR: &str = "run";
const NOTIFY_IPC_ADDR_FILE: &str = "notify-ipc.addr";

/// Context delivered when a user clicks/activates a desktop notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationActivation {
    pub title: String,
    pub body: String,
    pub tag: Option<String>,
}

pub type NotificationActivationCallback = Arc<dyn Fn(&NotificationActivation) + Send + Sync>;

fn activation_callback_slot() -> &'static Mutex<Option<NotificationActivationCallback>> {
    static CB: OnceLock<Mutex<Option<NotificationActivationCallback>>> = OnceLock::new();
    CB.get_or_init(|| Mutex::new(None))
}

fn activation_ipc_addr_slot() -> &'static Mutex<Option<String>> {
    static ADDR: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    ADDR.get_or_init(|| Mutex::new(None))
}

fn resolve_default_lilia_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("LILIA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home));
    }
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(profile).join(".lilia"));
        }
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".lilia"))
}

fn notify_ipc_addr_file_in_home(home: &Path) -> PathBuf {
    home.join(NOTIFY_IPC_REL_DIR).join(NOTIFY_IPC_ADDR_FILE)
}

fn persist_notify_ipc_addr_in_home(home: &Path, addr: Option<&str>) {
    let path = notify_ipc_addr_file_in_home(home);
    match addr.map(str::trim).filter(|s| !s.is_empty()) {
        Some(clean) => {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let tmp = path.with_extension("addr.tmp");
            if std::fs::write(&tmp, clean).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn read_persisted_notify_ipc_addr_from_home(home: &Path) -> Option<String> {
    let path = notify_ipc_addr_file_in_home(home);
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Registers an in-process callback invoked when a Windows tray/balloon notification is clicked.
pub fn register_notification_activation_callback(cb: Option<NotificationActivationCallback>) {
    if let Ok(mut guard) = activation_callback_slot().lock() {
        *guard = cb;
    }
}

/// Registers a loopback TCP address (`127.0.0.1:<port>`) notified when a desktop notification is
/// clicked so the host window can be brought to focus, and persists it under
/// `$LILIA_HOME/run/notify-ipc.addr` for external `lilia-service` processes.
pub fn register_notification_focus_ipc(addr: Option<&str>) {
    register_notification_focus_ipc_with_home(resolve_default_lilia_home().as_deref(), addr);
}

/// Same as [`register_notification_focus_ipc`] with an explicit `$LILIA_HOME` directory.
pub fn register_notification_focus_ipc_with_home(home: Option<&Path>, addr: Option<&str>) {
    let cleaned = addr
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Ok(mut guard) = activation_ipc_addr_slot().lock() {
        *guard = cleaned.clone();
    }
    if let Some(home_dir) = home {
        persist_notify_ipc_addr_in_home(home_dir, cleaned.as_deref());
    }
}

fn escape_json_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn resolve_ipc_target(home_override: Option<&Path>) -> Option<String> {
    activation_ipc_addr_slot()
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .or_else(|| {
            std::env::var("LILIA_NOTIFY_IPC_ADDR")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            home_override
                .map(Path::to_path_buf)
                .or_else(resolve_default_lilia_home)
                .and_then(|home| read_persisted_notify_ipc_addr_from_home(&home))
        })
}

/// Dispatches a notification activation event ONCE:
/// - If an in-process activation callback is registered, invokes it directly and does NOT also
///   send a duplicate IPC message.
/// - Otherwise (e.g. external `lilia-service`), sends `focus_window` over TCP to the registered
///   or `$LILIA_HOME/run/notify-ipc.addr` listener.
pub fn trigger_notification_activation(activation: &NotificationActivation) {
    trigger_notification_activation_with_home(activation, None);
}

fn trigger_notification_activation_with_home(
    activation: &NotificationActivation,
    home_override: Option<&Path>,
) {
    let cb = activation_callback_slot()
        .lock()
        .ok()
        .and_then(|g| g.clone());
    if let Some(callback) = cb {
        callback(activation);
        return;
    }

    if let Some(addr) = resolve_ipc_target(home_override)
        && let Ok(mut stream) = TcpStream::connect(&addr)
    {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let escaped_tag = escape_json_string(activation.tag.as_deref().unwrap_or(""));
        let payload = format!(
            "{{\"action\":\"focus_window\",\"tag\":\"{escaped_tag}\"}}\n"
        );
        let _ = stream.write_all(payload.as_bytes());
    }
}

/// Blocking loopback TCP listener for notification focus-IPC with clean wakeup on drop/shutdown.
pub struct NotificationFocusIpcServer {
    addr: SocketAddr,
    home: Option<PathBuf>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl NotificationFocusIpcServer {
    pub fn start<F>(home: Option<PathBuf>, on_focus: F) -> PlatformResult<Self>
    where
        F: Fn(Option<String>) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .map_err(|err| PlatformError::new("notify_ipc_bind_failed", err.to_string(), true))?;
        let addr = listener
            .local_addr()
            .map_err(|err| PlatformError::new("notify_ipc_addr_failed", err.to_string(), true))?;
        let addr_str = addr.to_string();
        register_notification_focus_ipc_with_home(home.as_deref(), Some(&addr_str));

        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let worker = std::thread::Builder::new()
            .name("lilia-notify-focus-ipc".to_owned())
            .spawn(move || {
                while !worker_shutdown.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if worker_shutdown.load(Ordering::Acquire) {
                                break;
                            }
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            if reader.read_line(&mut line).is_ok()
                                && let Some(tag) = parse_focus_ipc_line(&line)
                            {
                                on_focus(tag);
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|err| {
                register_notification_focus_ipc_with_home(home.as_deref(), None);
                PlatformError::new("notify_ipc_spawn_failed", err.to_string(), true)
            })?;

        Ok(Self {
            addr,
            home,
            shutdown,
            worker: Some(worker),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        register_notification_focus_ipc_with_home(self.home.as_deref(), None);
        // Wake blocking `accept()` immediately via a loopback connection.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for NotificationFocusIpcServer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn parse_focus_ipc_line(line: &str) -> Option<Option<String>> {
    let trimmed = line.trim();
    if !trimmed.contains("\"action\"") || !trimmed.contains("\"focus_window\"") {
        return None;
    }
    if let Some(tag_pos) = trimmed.find("\"tag\"") {
        let after = trimmed[tag_pos + 5..].trim_start();
        if let Some(after_colon) = after.strip_prefix(':') {
            let val = after_colon.trim_start();
            if let Some(rest) = val.strip_prefix('"') {
                let mut decoded = String::new();
                let mut chars = rest.chars();
                while let Some(ch) = chars.next() {
                    match ch {
                        '"' => {
                            let clean = decoded.trim();
                            return Some((!clean.is_empty()).then(|| clean.to_owned()));
                        }
                        '\\' => match chars.next()? {
                            'n' => decoded.push('\n'),
                            'r' => decoded.push('\r'),
                            't' => decoded.push('\t'),
                            '"' => decoded.push('"'),
                            '\\' => decoded.push('\\'),
                            other => decoded.push(other),
                        },
                        other => decoded.push(other),
                    }
                }
            }
        }
    }
    Some(None)
}

/// Sends a native desktop notification.
///
/// - Windows: Win32 `Shell_NotifyIconW` with `NIF_MESSAGE` click-to-focus activation callback/IPC.
/// - macOS: `osascript` `display notification`.
/// - Linux: `notify-send`.
pub fn send_desktop_notification(title: &str, body: &str) -> PlatformResult<()> {
    send_desktop_notification_with_tag(title, body, None)
}

/// Sends a native desktop notification tagged with `tag` for click-to-focus routing.
pub fn send_desktop_notification_with_tag(
    title: &str,
    body: &str,
    tag: Option<&str>,
) -> PlatformResult<()> {
    let clean_title = sanitize_notification_text(title, MAX_TITLE_CHARS);
    if clean_title.is_empty() {
        return Err(PlatformError::new(
            "notification_empty_title",
            "notification title must not be empty",
            false,
        ));
    }
    let clean_body = sanitize_notification_text(body, MAX_BODY_CHARS);
    let clean_tag = tag
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    send_platform_notification(&clean_title, &clean_body, clean_tag)
}

#[cfg(all(windows, not(test)))]
fn send_platform_notification(
    title: &str,
    body: &str,
    tag: Option<String>,
) -> PlatformResult<()> {
    send_windows_shell_notification(title, body, tag)
}

#[cfg(all(target_os = "macos", not(test)))]
fn send_platform_notification(
    title: &str,
    body: &str,
    tag: Option<String>,
) -> PlatformResult<()> {
    let script = build_macos_osascript(title, body);
    let child = std::process::Command::new("osascript")
        .arg("-e")
        .arg(script)
        .spawn()
        .map_err(|err| {
            PlatformError::new(
                "notification_spawn_failed",
                format!("failed to invoke osascript: {err}"),
                true,
            )
        })?;
    let activation = NotificationActivation {
        title: title.to_owned(),
        body: body.to_owned(),
        tag,
    };
    std::thread::Builder::new()
        .name("lilia-macos-notify-wait".to_owned())
        .spawn(move || {
            let mut child = child;
            if let Ok(status) = child.wait()
                && status.success()
            {
                let _ = &activation;
            }
        })
        .ok();
    Ok(())
}

#[cfg(all(target_os = "linux", not(test)))]
fn send_platform_notification(
    title: &str,
    body: &str,
    tag: Option<String>,
) -> PlatformResult<()> {
    let title_owned = title.to_owned();
    let body_owned = body.to_owned();
    std::thread::Builder::new()
        .name("lilia-linux-notify-wait".to_owned())
        .spawn(move || {
            let output = std::process::Command::new("notify-send")
                .arg("--app-name=LiliaCode")
                .arg("--wait")
                .arg("--action=default=Open")
                .arg("--")
                .arg(&title_owned)
                .arg(&body_owned)
                .output();
            match output {
                Ok(out) if out.status.success() => {
                    let action = String::from_utf8_lossy(&out.stdout);
                    if action.trim() == "default" {
                        trigger_notification_activation(&NotificationActivation {
                            title: title_owned,
                            body: body_owned,
                            tag,
                        });
                    }
                }
                _ => {
                    let _ = std::process::Command::new("notify-send")
                        .arg("--app-name=LiliaCode")
                        .arg("--")
                        .arg(&title_owned)
                        .arg(&body_owned)
                        .spawn();
                }
            }
        })
        .map_err(|err| {
            PlatformError::new(
                "notification_spawn_failed",
                format!("failed to spawn notification worker: {err}"),
                true,
            )
        })?;
    Ok(())
}

#[cfg(any(not(any(windows, target_os = "macos", target_os = "linux")), test))]
fn send_platform_notification(
    _title: &str,
    _body: &str,
    _tag: Option<String>,
) -> PlatformResult<()> {
    Ok(())
}

/// Removes any active desktop shell notification icon created by this process.
pub fn cleanup_desktop_notifications() {
    #[cfg(all(windows, not(test)))]
    cleanup_windows_shell_notification();
}

#[allow(dead_code)]
fn build_macos_osascript(title: &str, body: &str) -> String {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "display notification \"{}\" with title \"{}\"",
        esc(body),
        esc(title)
    )
}

#[cfg(windows)]
struct WinNotifyHost {
    hwnd_raw: isize,
    pending: Arc<Mutex<Option<NotificationActivation>>>,
}

#[cfg(windows)]
static WIN_NOTIFY_HOST: OnceLock<Mutex<Option<WinNotifyHost>>> = OnceLock::new();

#[cfg(windows)]
const WM_LILIA_CLEANUP_NOTIFY: u32 = 0x0400 + 0x4E;

#[cfg(windows)]
#[allow(dead_code)]
fn send_windows_shell_notification(
    title: &str,
    body: &str,
    tag: Option<String>,
) -> PlatformResult<()> {
    use core::ffi::c_void;
    use std::mem::{size_of, transmute, zeroed};
    use std::sync::mpsc;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA,
        GWLP_WNDPROC, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE, IDI_APPLICATION, LoadIconW,
        MSG, PostMessageW, SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_LBUTTONUP, WM_NCDESTROY, WM_USER, WNDPROC,
    };
    use windows::core::PCWSTR;

    const WM_LILIA_NOTIFY_CALLBACK: u32 = WM_USER + 0x4C;
    const WM_LILIA_UPDATE_NOTIFY: u32 = WM_USER + 0x4D;
    const NIN_BALLOONHIDE: u32 = WM_USER + 3;
    const NIN_BALLOONTIMEOUT: u32 = WM_USER + 4;
    const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;

    struct ActivationState {
        activation: NotificationActivation,
        triggered: bool,
        pending: Arc<Mutex<Option<NotificationActivation>>>,
        icon_added: bool,
        prev_wndproc: WNDPROC,
    }

    fn delete_notify_icon(hwnd: HWND) {
        let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 0x4C49_4C49;
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    }

    fn build_notify_icon_data(hwnd: HWND, activation: &NotificationActivation) -> NOTIFYICONDATAW {
        let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }.ok();
        let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 0x4C49_4C49; // 'LILI'
        nid.uCallbackMessage = WM_LILIA_NOTIFY_CALLBACK;
        nid.uFlags = NIF_INFO
            | NIF_TIP
            | NIF_MESSAGE
            | if icon.is_some() {
                NIF_ICON
            } else {
                Default::default()
            };
        if let Some(hicon) = icon {
            nid.hIcon = hicon;
        }
        nid.dwInfoFlags = NIIF_INFO;
        copy_utf16_slice(&activation.title, &mut nid.szInfoTitle);
        copy_utf16_slice(&activation.body, &mut nid.szInfo);
        copy_utf16_slice("LiliaCode", &mut nid.szTip);
        nid
    }

    unsafe extern "system" fn notify_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ActivationState;
        if msg == WM_LILIA_NOTIFY_CALLBACK {
            let event = (lparam.0 as u32) & 0xFFFF;
            if (event == NIN_BALLOONUSERCLICK || event == WM_LBUTTONUP) && !ptr.is_null() {
                let state = unsafe { &mut *ptr };
                if !state.triggered {
                    state.triggered = true;
                    trigger_notification_activation(&state.activation);
                }
                if state.icon_added {
                    delete_notify_icon(hwnd);
                    state.icon_added = false;
                }
            } else if (event == NIN_BALLOONTIMEOUT || event == NIN_BALLOONHIDE) && !ptr.is_null() {
                let state = unsafe { &mut *ptr };
                if state.icon_added {
                    delete_notify_icon(hwnd);
                    state.icon_added = false;
                }
            }
            return LRESULT(0);
        }
        if msg == WM_LILIA_CLEANUP_NOTIFY && !ptr.is_null() {
            let state = unsafe { &mut *ptr };
            if state.icon_added {
                delete_notify_icon(hwnd);
                state.icon_added = false;
            }
            return LRESULT(0);
        }
        if msg == WM_NCDESTROY && !ptr.is_null() {
            let state = unsafe { Box::from_raw(ptr) };
            if state.icon_added {
                delete_notify_icon(hwnd);
            }
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if msg == WM_LILIA_UPDATE_NOTIFY && !ptr.is_null() {
            let state = unsafe { &mut *ptr };
            if let Ok(mut guard) = state.pending.lock()
                && let Some(next) = guard.take()
            {
                state.activation = next;
                state.triggered = false;
                let nid = build_notify_icon_data(hwnd, &state.activation);
                if state.icon_added {
                    if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
                        state.icon_added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
                    }
                } else {
                    state.icon_added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
                }
            }
            return LRESULT(0);
        }
        if !ptr.is_null() {
            let prev = unsafe { (*ptr).prev_wndproc };
            if prev.is_some() {
                return unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let slot = WIN_NOTIFY_HOST.get_or_init(|| Mutex::new(None));
    let mut host_guard = slot.lock().map_err(|_| {
        PlatformError::new("notification_lock_poisoned", "notify lock poisoned", true)
    })?;

    if host_guard.is_none() {
        let pending = Arc::new(Mutex::new(None::<NotificationActivation>));
        let pending_worker = Arc::clone(&pending);
        let (tx, rx) = mpsc::sync_channel::<Result<isize, PlatformError>>(1);
        std::thread::Builder::new()
            .name("lilia-win-notify-host".to_string())
            .spawn(move || {
                let hmodule = match unsafe { GetModuleHandleW(PCWSTR::null()) } {
                    Ok(h) => h,
                    Err(err) => {
                        let _ = tx.send(Err(PlatformError::new(
                            "notification_module_failed",
                            format!("GetModuleHandleW failed: {err}"),
                            false,
                        )));
                        return;
                    }
                };
                let hinstance: windows::Win32::Foundation::HINSTANCE = hmodule.into();
                let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
                let hwnd = match unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        PCWSTR::null(),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        Some(HWND_MESSAGE),
                        None,
                        Some(hinstance),
                        None::<*const c_void>,
                    )
                } {
                    Ok(h) => h,
                    Err(err) => {
                        let _ = tx.send(Err(PlatformError::new(
                            "notification_window_failed",
                            format!("CreateWindowExW failed: {err}"),
                            true,
                        )));
                        return;
                    }
                };

                let prev_ptr = unsafe {
                    SetWindowLongPtrW(
                        hwnd,
                        GWLP_WNDPROC,
                        notify_wndproc as *const () as usize as isize,
                    )
                };
                let prev_wndproc: WNDPROC = if prev_ptr != 0 {
                    Some(unsafe {
                        transmute::<
                            isize,
                            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                        >(prev_ptr)
                    })
                } else {
                    None
                };

                let state = Box::new(ActivationState {
                    activation: NotificationActivation {
                        title: String::new(),
                        body: String::new(),
                        tag: None,
                    },
                    triggered: false,
                    pending: pending_worker,
                    icon_added: false,
                    prev_wndproc,
                });
                let state_ptr = Box::into_raw(state);
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
                }

                let _ = tx.send(Ok(hwnd.0 as isize));

                let mut msg: MSG = unsafe { zeroed() };
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                    }
                }
            })
            .map_err(|err| {
                PlatformError::new(
                    "notification_spawn_failed",
                    format!("failed to spawn notification host: {err}"),
                    true,
                )
            })?;

        let hwnd_raw = rx
            .recv()
            .map_err(|err| {
                PlatformError::new(
                    "notification_init_failed",
                    format!("notification host init failed: {err}"),
                    true,
                )
            })??;

        *host_guard = Some(WinNotifyHost { hwnd_raw, pending });
    }

    if let Some(host) = host_guard.as_ref() {
        if let Ok(mut pending_guard) = host.pending.lock() {
            *pending_guard = Some(NotificationActivation {
                title: title.to_owned(),
                body: body.to_owned(),
                tag,
            });
        }
        let hwnd = HWND(host.hwnd_raw as *mut c_void);
        let _ = unsafe { PostMessageW(Some(hwnd), WM_LILIA_UPDATE_NOTIFY, WPARAM(0), LPARAM(0)) };
    }
    Ok(())
}

#[cfg(windows)]
#[allow(dead_code)]
fn cleanup_windows_shell_notification() {
    use core::ffi::c_void;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

    let Some(slot) = WIN_NOTIFY_HOST.get() else {
        return;
    };
    if let Ok(guard) = slot.lock()
        && let Some(host) = guard.as_ref()
    {
        let hwnd = HWND(host.hwnd_raw as *mut c_void);
        let _ = unsafe { PostMessageW(Some(hwnd), WM_LILIA_CLEANUP_NOTIFY, WPARAM(0), LPARAM(0)) };
    }
}

#[cfg(windows)]
#[allow(dead_code)]
fn copy_utf16_slice(src: &str, dst: &mut [u16]) {
    if dst.is_empty() {
        return;
    }
    let max_units = dst.len() - 1;
    let mut written = 0usize;
    for unit in src.encode_utf16() {
        if written >= max_units {
            break;
        }
        dst[written] = unit;
        written += 1;
    }
    dst[written] = 0;
}

fn sanitize_notification_text(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw
        .chars()
        .filter(|ch| *ch != '\0' && (!ch.is_control() || *ch == ' ' || *ch == '\n'))
        .collect::<String>()
        .trim()
        .to_owned();
    let count = collapsed.chars().count();
    if count <= max_chars {
        collapsed
    } else if max_chars <= 3 {
        collapsed.chars().take(max_chars).collect()
    } else {
        let prefix: String = collapsed.chars().take(max_chars - 3).collect();
        format!("{prefix}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    static NOTIFY_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("lilia-notify-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn send_desktop_notification_validates_title_truncates_and_delivers_activation_once() {
        let _serial = NOTIFY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(send_desktop_notification("   ", "body").is_err());
        send_desktop_notification("Task Completed", "All tests passed.")
            .expect("valid notification succeeds");
        send_desktop_notification_with_tag("Approval Needed", "Confirm run", Some("run-42"))
            .expect("tagged notification succeeds");

        let long_title = "T".repeat(120);
        let sanitized = sanitize_notification_text(&long_title, MAX_TITLE_CHARS);
        assert_eq!(sanitized.chars().count(), MAX_TITLE_CHARS);
        assert!(sanitized.ends_with("..."));

        let script = build_macos_osascript("Build \"Done\"", "Path C:\\work");
        assert!(script.contains(r#"display notification "Path C:\\work" with title "Build \"Done\"""#));

        // 1. When an in-process callback IS registered, trigger_notification_activation delivers
        // ONCE via the callback and does NOT send duplicate IPC.
        let home = TempDirGuard::new();
        let ipc_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ipc listener");
        listener.set_nonblocking(true).expect("nonblocking test listener");
        let addr = listener.local_addr().unwrap().to_string();

        let captured_cb = Arc::new(Mutex::new(None::<NotificationActivation>));
        let captured_ref = Arc::clone(&captured_cb);
        register_notification_activation_callback(Some(Arc::new(move |act| {
            *captured_ref.lock().unwrap() = Some(act.clone());
        })));
        register_notification_focus_ipc_with_home(Some(home.path()), Some(&addr));
        assert_eq!(
            read_persisted_notify_ipc_addr_from_home(home.path()).as_deref(),
            Some(addr.as_str())
        );

        trigger_notification_activation_with_home(
            &NotificationActivation {
                title: "Automation".into(),
                body: "Completed".into(),
                tag: Some("auto-1".into()),
            },
            Some(home.path()),
        );
        assert_eq!(
            captured_cb.lock().unwrap().as_ref().unwrap().tag.as_deref(),
            Some("auto-1")
        );
        assert!(
            listener.accept().is_err(),
            "in-process callback must suppress duplicate IPC delivery"
        );

        // 2. When NO in-process callback is registered (e.g. external lilia-service), IPC fires via
        // the persisted $LILIA_HOME/run/notify-ipc.addr and escapes \n/\r in tag cleanly.
        register_notification_activation_callback(None);
        register_notification_focus_ipc_with_home(None, None);
        // Clear in-memory slot while leaving persisted file on disk!
        if let Ok(mut slot) = activation_ipc_addr_slot().lock() {
            *slot = None;
        }
        listener.set_nonblocking(false).expect("blocking accept");
        trigger_notification_activation_with_home(
            &NotificationActivation {
                title: "Automation".into(),
                body: "Completed".into(),
                tag: Some("line1\nline2\r\"q\"".into()),
            },
            Some(home.path()),
        );
        let (mut conn, _) = listener.accept().expect("accept focus ipc from persisted file");
        let mut msg = String::new();
        conn.read_to_string(&mut msg).unwrap();
        assert!(msg.contains("\"action\":\"focus_window\""));
        assert!(msg.contains(r#"line1\nline2\r\"q\""#));
        assert_eq!(ipc_hits.load(Ordering::Relaxed), 0);

        // Clean up persisted file
        register_notification_focus_ipc_with_home(Some(home.path()), None);
        assert!(read_persisted_notify_ipc_addr_from_home(home.path()).is_none());

        #[cfg(windows)]
        {
            let mut buf = [0u16; 8];
            copy_utf16_slice("hello world", &mut buf);
            assert_eq!(buf[7], 0);
        }
    }

    #[test]
    fn notification_focus_ipc_server_accepts_blocking_and_shuts_down_cleanly() {
        let _serial = NOTIFY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        register_notification_activation_callback(None);
        let home = TempDirGuard::new();
        let received = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let recv_ref = Arc::clone(&received);

        let server = NotificationFocusIpcServer::start(Some(home.path().to_path_buf()), move |tag| {
            recv_ref.lock().unwrap().push(tag);
        })
        .expect("start focus ipc server");

        assert_eq!(
            read_persisted_notify_ipc_addr_from_home(home.path()).as_deref(),
            Some(server.local_addr().to_string().as_str())
        );

        trigger_notification_activation_with_home(
            &NotificationActivation {
                title: "Done".into(),
                body: "Body".into(),
                tag: Some("task\n99".into()),
            },
            Some(home.path()),
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline && received.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(received.lock().unwrap().as_slice(), &[Some("task\n99".into())]);

        server.shutdown();
        assert!(read_persisted_notify_ipc_addr_from_home(home.path()).is_none());
    }
}
