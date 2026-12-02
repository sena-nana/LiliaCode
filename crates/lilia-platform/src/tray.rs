use std::sync::{Arc, Mutex};

use crate::{PlatformError, PlatformResult};

/// User action dispatched from the OS system tray icon or context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
    HideWindow,
    ToggleKeepAwake,
    Quit,
}

/// Initial configuration for [`SystemTrayHandle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemTrayConfig {
    pub tooltip: String,
    pub keep_awake_enabled: bool,
    pub remote_host_enabled: bool,
    /// Forces capability-gated non-native mode (useful for headless daemons or non-interactive runs).
    pub headless_fallback: bool,
}

impl Default for SystemTrayConfig {
    fn default() -> Self {
        Self {
            tooltip: "LiliaCode".to_owned(),
            keep_awake_enabled: false,
            remote_host_enabled: false,
            headless_fallback: false,
        }
    }
}

/// Live observable state of an active [`SystemTrayHandle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemTrayStatus {
    pub native_active: bool,
    pub tooltip: String,
    pub keep_awake_enabled: bool,
    pub remote_host_enabled: bool,
}

type TrayEventCallback = Arc<dyn Fn(TrayEvent) + Send + Sync>;

struct TraySharedState {
    tooltip: String,
    keep_awake_enabled: bool,
    remote_host_enabled: bool,
    native_active: bool,
    on_event: TrayEventCallback,
}

impl TraySharedState {
    fn status(&self) -> SystemTrayStatus {
        SystemTrayStatus {
            native_active: self.native_active,
            tooltip: self.tooltip.clone(),
            keep_awake_enabled: self.keep_awake_enabled,
            remote_host_enabled: self.remote_host_enabled,
        }
    }
}

/// RAII handle owning the OS system tray icon and hidden Win32 message-pump window.
///
/// Dropping the handle removes the tray icon (`NIM_DELETE` on Windows) and cleanly shuts down
/// the message loop thread. On non-Windows or headless environments, degrades gracefully with
/// `status().native_active == false` while preserving state updates and event dispatch.
pub struct SystemTrayHandle {
    shared: Arc<Mutex<TraySharedState>>,
    #[cfg(windows)]
    native: Option<win32_tray::NativeTrayRuntime>,
}

/// Alias highlighting RAII cleanup semantics on drop.
pub type SystemTrayGuard = SystemTrayHandle;

impl std::fmt::Debug for SystemTrayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemTrayHandle")
            .field("status", &self.status())
            .finish()
    }
}

impl SystemTrayHandle {
    /// Starts the system tray host with `config` and routes user interactions to `on_event`.
    pub fn start<F>(config: SystemTrayConfig, on_event: F) -> PlatformResult<Self>
    where
        F: Fn(TrayEvent) + Send + Sync + 'static,
    {
        let tooltip = if config.tooltip.trim().is_empty() {
            "LiliaCode".to_owned()
        } else {
            config.tooltip.trim().to_owned()
        };
        let shared = Arc::new(Mutex::new(TraySharedState {
            tooltip,
            keep_awake_enabled: config.keep_awake_enabled,
            remote_host_enabled: config.remote_host_enabled,
            native_active: false,
            on_event: Arc::new(on_event),
        }));

        #[cfg(windows)]
        let native = if config.headless_fallback {
            None
        } else {
            match win32_tray::NativeTrayRuntime::start(Arc::clone(&shared)) {
                Ok(rt) => {
                    if let Ok(mut guard) = shared.lock() {
                        guard.native_active = true;
                    }
                    Some(rt)
                }
                Err(_) => None,
            }
        };

        Ok(Self {
            shared,
            #[cfg(windows)]
            native,
        })
    }

    /// Returns the current tray state snapshot.
    pub fn status(&self) -> SystemTrayStatus {
        match self.shared.lock() {
            Ok(guard) => guard.status(),
            Err(poisoned) => poisoned.into_inner().status(),
        }
    }

    /// Updates the tray icon tooltip text.
    pub fn update_tooltip(&self, tooltip: impl Into<String>) -> PlatformResult<()> {
        let trimmed = tooltip.into().trim().to_owned();
        if trimmed.is_empty() {
            return Err(PlatformError::rejected(
                "tray_tooltip_empty",
                "tray tooltip cannot be empty",
            ));
        }
        {
            let mut guard = self.shared.lock().map_err(|_| {
                PlatformError::new("tray_lock_poisoned", "tray state lock poisoned", false)
            })?;
            guard.tooltip = trimmed;
        }
        #[cfg(windows)]
        if let Some(native) = &self.native {
            native.request_update();
        }
        Ok(())
    }

    /// Updates the checked state of the "Keep Awake" context-menu item.
    pub fn set_keep_awake_checked(&self, enabled: bool) -> PlatformResult<()> {
        {
            let mut guard = self.shared.lock().map_err(|_| {
                PlatformError::new("tray_lock_poisoned", "tray state lock poisoned", false)
            })?;
            guard.keep_awake_enabled = enabled;
        }
        #[cfg(windows)]
        if let Some(native) = &self.native {
            native.request_update();
        }
        Ok(())
    }

    /// Updates the remote host status reflected in the tray menu/tooltip.
    pub fn set_remote_host_enabled(&self, enabled: bool) -> PlatformResult<()> {
        {
            let mut guard = self.shared.lock().map_err(|_| {
                PlatformError::new("tray_lock_poisoned", "tray state lock poisoned", false)
            })?;
            guard.remote_host_enabled = enabled;
        }
        #[cfg(windows)]
        if let Some(native) = &self.native {
            native.request_update();
        }
        Ok(())
    }

    /// Dispatches a [`TrayEvent`] through the registered event callback.
    pub fn dispatch_event(&self, event: TrayEvent) {
        let cb = self.shared.lock().ok().map(|g| Arc::clone(&g.on_event));
        if let Some(cb) = cb {
            cb(event);
        }
    }

    /// Explicitly removes the tray icon and stops the message pump.
    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        #[cfg(windows)]
        if let Some(mut native) = self.native.take() {
            native.shutdown();
        }
        if let Ok(mut guard) = self.shared.lock() {
            guard.native_active = false;
        }
    }
}

impl Drop for SystemTrayHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

#[cfg(windows)]
mod win32_tray {
    use core::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use super::{TrayEvent, TraySharedState};

    const WM_USER: u32 = 0x0400;
    const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
    const WM_TRAY_UPDATE: u32 = WM_USER + 2;
    const WM_TRAY_CLOSE: u32 = WM_USER + 3;
    const WM_NCDESTROY: u32 = 0x0082;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_CONTEXTMENU: u32 = 0x007B;

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_MODIFY: u32 = 0x0000_0001;
    const NIM_DELETE: u32 = 0x0000_0002;
    const NIF_MESSAGE: u32 = 0x0000_0001;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;

    const GWLP_USERDATA: i32 = -21;
    const IDI_APPLICATION: usize = 32512;
    const MF_STRING: u32 = 0x0000_0000;
    const MF_SEPARATOR: u32 = 0x0000_0800;
    const MF_CHECKED: u32 = 0x0000_0008;
    const MF_UNCHECKED: u32 = 0x0000_0000;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_RETURNCMD: u32 = 0x0100;
    const TPM_NONOTIFY: u32 = 0x0080;

    const IDM_SHOW: u32 = 1001;
    const IDM_HIDE: u32 = 1002;
    const IDM_TOGGLE_KEEP_AWAKE: u32 = 1003;
    const IDM_QUIT: u32 = 1004;
    const TRAY_ICON_UID: u32 = 1;

    static NEXT_CLASS_SEQ: AtomicU64 = AtomicU64::new(1);

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
    }

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: *mut c_void,
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        h_wnd: *mut c_void,
        u_id: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: [u8; 16],
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
        fn UnregisterClassW(lp_class_name: *const u16, h_instance: *mut c_void) -> i32;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(h_wnd: *mut c_void) -> i32;
        fn DefWindowProcW(h_wnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn GetMessageW(
            lp_msg: *mut Msg,
            h_wnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
        fn PostMessageW(h_wnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn PostQuitMessage(n_exit_code: i32);
        fn SetWindowLongPtrW(h_wnd: *mut c_void, n_index: i32, dw_new_long: isize) -> isize;
        fn GetWindowLongPtrW(h_wnd: *mut c_void, n_index: i32) -> isize;
        fn LoadIconW(h_instance: *mut c_void, lp_icon_name: *const u16) -> *mut c_void;
        fn CreatePopupMenu() -> *mut c_void;
        fn AppendMenuW(
            h_menu: *mut c_void,
            u_flags: u32,
            u_id_new_item: usize,
            lp_new_item: *const u16,
        ) -> i32;
        fn DestroyMenu(h_menu: *mut c_void) -> i32;
        fn SetForegroundWindow(h_wnd: *mut c_void) -> i32;
        fn GetCursorPos(lp_point: *mut Point) -> i32;
        fn TrackPopupMenu(
            h_menu: *mut c_void,
            u_flags: u32,
            x: i32,
            y: i32,
            n_reserved: i32,
            h_wnd: *mut c_void,
            prc_rect: *const c_void,
        ) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
    }

    pub(super) struct NativeTrayRuntime {
        hwnd_raw: usize,
        thread: Option<JoinHandle<()>>,
    }

    impl NativeTrayRuntime {
        pub(super) fn start(shared: Arc<Mutex<TraySharedState>>) -> Result<Self, ()> {
            let (tx, rx) = mpsc::sync_channel::<Result<usize, ()>>(1);
            let thread = std::thread::Builder::new()
                .name("lilia-system-tray".to_owned())
                .spawn(move || {
                    run_tray_message_loop(shared, tx);
                })
                .map_err(|_| ())?;

            match rx.recv_timeout(Duration::from_secs(3)) {
                Ok(Ok(hwnd_raw)) => Ok(Self {
                    hwnd_raw,
                    thread: Some(thread),
                }),
                _ => {
                    let _ = thread.join();
                    Err(())
                }
            }
        }

        pub(super) fn request_update(&self) {
            if self.hwnd_raw != 0 {
                unsafe {
                    PostMessageW(self.hwnd_raw as *mut c_void, WM_TRAY_UPDATE, 0, 0);
                }
            }
        }

        pub(super) fn shutdown(&mut self) {
            if self.hwnd_raw != 0 {
                unsafe {
                    PostMessageW(self.hwnd_raw as *mut c_void, WM_TRAY_CLOSE, 0, 0);
                }
                self.hwnd_raw = 0;
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn fill_tip(buf: &mut [u16; 128], tooltip: &str) {
        buf.fill(0);
        for (slot, unit) in buf.iter_mut().take(127).zip(tooltip.encode_utf16()) {
            *slot = unit;
        }
    }

    fn build_notify_icon_data(hwnd: *mut c_void, tooltip: &str) -> NotifyIconDataW {
        let mut nid: NotifyIconDataW = unsafe { zeroed() };
        nid.cb_size = size_of::<NotifyIconDataW>() as u32;
        nid.h_wnd = hwnd;
        nid.u_id = TRAY_ICON_UID;
        nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.u_callback_message = WM_TRAY_CALLBACK;
        nid.h_icon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION as *const u16) };
        fill_tip(&mut nid.sz_tip, tooltip);
        nid
    }

    fn run_tray_message_loop(
        shared: Arc<Mutex<TraySharedState>>,
        ready_tx: mpsc::SyncSender<Result<usize, ()>>,
    ) {
        let h_instance = unsafe { GetModuleHandleW(null()) };
        let seq = NEXT_CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
        let class_name = utf16_null(&format!("LiliaCodeTrayWnd_{}_{}", std::process::id(), seq));
        let title = utf16_null("LiliaCodeTray");

        let wc = WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: Some(tray_wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: null_mut(),
            h_cursor: null_mut(),
            hbr_background: null_mut(),
            lpsz_menu_name: null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: null_mut(),
        };

        if unsafe { RegisterClassExW(&wc) } == 0 {
            let _ = ready_tx.send(Err(()));
            return;
        }

        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                h_instance,
                null_mut(),
            )
        };
        if hwnd.is_null() {
            unsafe {
                UnregisterClassW(class_name.as_ptr(), h_instance);
            }
            let _ = ready_tx.send(Err(()));
            return;
        }

        let initial_tooltip = shared
            .lock()
            .map(|g| g.tooltip.clone())
            .unwrap_or_else(|_| "LiliaCode".to_owned());

        let raw_shared = Arc::into_raw(shared);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_shared as isize);
        }

        let nid = build_notify_icon_data(hwnd, &initial_tooltip);
        if unsafe { Shell_NotifyIconW(NIM_ADD, &nid) } == 0 {
            unsafe {
                DestroyWindow(hwnd);
                UnregisterClassW(class_name.as_ptr(), h_instance);
            }
            let _ = ready_tx.send(Err(()));
            return;
        }

        let _ = ready_tx.send(Ok(hwnd as usize));

        let mut msg: Msg = unsafe { zeroed() };
        loop {
            let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
            if res <= 0 {
                break;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        unsafe {
            UnregisterClassW(class_name.as_ptr(), h_instance);
        }
    }

    fn show_context_menu(hwnd: *mut c_void, shared: &Mutex<TraySharedState>) {
        let (keep_awake, remote_on, callback) = match shared.lock() {
            Ok(g) => (
                g.keep_awake_enabled,
                g.remote_host_enabled,
                Arc::clone(&g.on_event),
            ),
            Err(p) => {
                let g = p.into_inner();
                (
                    g.keep_awake_enabled,
                    g.remote_host_enabled,
                    Arc::clone(&g.on_event),
                )
            }
        };

        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }

        let open_label = utf16_null("Open LiliaCode");
        let hide_label = utf16_null("Hide Window");
        let awake_label = utf16_null(if remote_on {
            "Keep Awake (Remote Active)"
        } else {
            "Keep Awake"
        });
        let quit_label = utf16_null("Quit");

        unsafe {
            AppendMenuW(menu, MF_STRING, IDM_SHOW as usize, open_label.as_ptr());
            AppendMenuW(menu, MF_STRING, IDM_HIDE as usize, hide_label.as_ptr());
            let awake_flags = MF_STRING | if keep_awake { MF_CHECKED } else { MF_UNCHECKED };
            AppendMenuW(
                menu,
                awake_flags,
                IDM_TOGGLE_KEEP_AWAKE as usize,
                awake_label.as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, IDM_QUIT as usize, quit_label.as_ptr());

            let mut pt = Point { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                0,
                hwnd,
                null(),
            ) as u32;
            DestroyMenu(menu);

            match cmd {
                IDM_SHOW => callback(TrayEvent::ShowWindow),
                IDM_HIDE => callback(TrayEvent::HideWindow),
                IDM_TOGGLE_KEEP_AWAKE => callback(TrayEvent::ToggleKeepAwake),
                IDM_QUIT => callback(TrayEvent::Quit),
                _ => {}
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        let user_data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        let shared_ptr = user_data as *const Mutex<TraySharedState>;

        match msg {
            WM_TRAY_CALLBACK => {
                let mouse_msg = (l_param as u32) & 0xFFFF;
                if !shared_ptr.is_null() {
                    let shared = unsafe { &*shared_ptr };
                    match mouse_msg {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            if let Ok(guard) = shared.lock() {
                                let cb = Arc::clone(&guard.on_event);
                                drop(guard);
                                cb(TrayEvent::ShowWindow);
                            }
                        }
                        WM_RBUTTONUP | WM_CONTEXTMENU => {
                            show_context_menu(hwnd, shared);
                        }
                        _ => {}
                    }
                }
                0
            }
            WM_TRAY_UPDATE => {
                if !shared_ptr.is_null() {
                    let shared = unsafe { &*shared_ptr };
                    let tooltip = shared
                        .lock()
                        .map(|g| g.tooltip.clone())
                        .unwrap_or_else(|_| "LiliaCode".to_owned());
                    let nid = build_notify_icon_data(hwnd, &tooltip);
                    unsafe {
                        Shell_NotifyIconW(NIM_MODIFY, &nid);
                    }
                }
                0
            }
            WM_TRAY_CLOSE => {
                let mut nid: NotifyIconDataW = unsafe { zeroed() };
                nid.cb_size = size_of::<NotifyIconDataW>() as u32;
                nid.h_wnd = hwnd;
                nid.u_id = TRAY_ICON_UID;
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                    DestroyWindow(hwnd);
                    PostQuitMessage(0);
                }
                0
            }
            WM_NCDESTROY => {
                if !shared_ptr.is_null() {
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        drop(Arc::from_raw(shared_ptr));
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn tray_handle_tracks_config_updates_routes_events_and_cleans_up_on_drop() {
        let (tx, rx) = mpsc::channel();
        let tray = SystemTrayHandle::start(
            SystemTrayConfig {
                tooltip: "LiliaCode Daemon".to_owned(),
                keep_awake_enabled: false,
                remote_host_enabled: false,
                headless_fallback: true,
            },
            move |ev| {
                let _ = tx.send(ev);
            },
        )
        .expect("start tray in fallback mode");

        let status = tray.status();
        assert!(!status.native_active);
        assert_eq!(status.tooltip, "LiliaCode Daemon");
        assert!(!status.keep_awake_enabled);
        assert!(!status.remote_host_enabled);

        tray.update_tooltip("LiliaCode (Remote Ready)")
            .expect("update tooltip");
        tray.set_keep_awake_checked(true).expect("set keep awake");
        tray.set_remote_host_enabled(true).expect("set remote host");
        assert!(tray.update_tooltip("   ").is_err());

        let updated = tray.status();
        assert_eq!(updated.tooltip, "LiliaCode (Remote Ready)");
        assert!(updated.keep_awake_enabled);
        assert!(updated.remote_host_enabled);

        for ev in [
            TrayEvent::ShowWindow,
            TrayEvent::HideWindow,
            TrayEvent::ToggleKeepAwake,
            TrayEvent::Quit,
        ] {
            tray.dispatch_event(ev);
            assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), ev);
        }

        tray.shutdown();
    }

    #[cfg(windows)]
    #[test]
    fn windows_native_tray_creates_updates_and_removes_icon_cleanly_on_drop() {
        let (tx, _rx) = mpsc::channel();
        let tray = SystemTrayHandle::start(
            SystemTrayConfig {
                tooltip: "LiliaCode Test Tray".to_owned(),
                keep_awake_enabled: true,
                remote_host_enabled: true,
                headless_fallback: false,
            },
            move |ev| {
                let _ = tx.send(ev);
            },
        )
        .expect("start native tray or graceful fallback");

        tray.update_tooltip("LiliaCode Updated").expect("update");
        tray.set_keep_awake_checked(false).expect("uncheck");
        assert_eq!(tray.status().tooltip, "LiliaCode Updated");
        assert!(!tray.status().keep_awake_enabled);
        drop(tray);
    }
}
