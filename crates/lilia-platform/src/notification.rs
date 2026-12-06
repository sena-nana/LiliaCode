use crate::{PlatformError, PlatformResult};

const MAX_TITLE_CHARS: usize = 63;
const MAX_BODY_CHARS: usize = 255;

/// Sends a native desktop notification without spawning external shells.
///
/// On Windows, uses Win32 `Shell_NotifyIconW` balloon/Action Center toast notifications
/// on a non-blocking background thread. On other platforms, returns `Ok(())` cleanly.
pub fn send_desktop_notification(title: &str, body: &str) -> PlatformResult<()> {
    let clean_title = sanitize_notification_text(title, MAX_TITLE_CHARS);
    if clean_title.is_empty() {
        return Err(PlatformError::new(
            "notification_empty_title",
            "notification title must not be empty",
            false,
        ));
    }
    let clean_body = sanitize_notification_text(body, MAX_BODY_CHARS);
    send_platform_notification(&clean_title, &clean_body)
}

#[cfg(all(windows, not(test)))]
fn send_platform_notification(title: &str, body: &str) -> PlatformResult<()> {
    let title_owned = title.to_owned();
    let body_owned = body.to_owned();
    std::thread::Builder::new()
        .name("lilia-win-notify".to_string())
        .spawn(move || {
            let _ = send_windows_shell_notification(&title_owned, &body_owned);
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

#[cfg(any(not(windows), test))]
fn send_platform_notification(_title: &str, _body: &str) -> PlatformResult<()> {
    Ok(())
}

#[cfg(windows)]
#[allow(dead_code)]
fn send_windows_shell_notification(title: &str, body: &str) -> PlatformResult<()> {
    use core::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::time::Duration;

    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_MESSAGE, IDI_APPLICATION, LoadIconW, WINDOW_EX_STYLE,
        WINDOW_STYLE,
    };
    use windows::core::PCWSTR;

    let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let hmodule = unsafe { GetModuleHandleW(PCWSTR::null()) }.map_err(|err| {
        PlatformError::new(
            "notification_module_failed",
            format!("GetModuleHandleW failed: {err}"),
            false,
        )
    })?;
    let hinstance: windows::Win32::Foundation::HINSTANCE = hmodule.into();
    let _ = LRESULT(0);

    let hwnd = unsafe {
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
    }
    .map_err(|err| {
        PlatformError::new(
            "notification_window_failed",
            format!("CreateWindowExW failed: {err}"),
            true,
        )
    })?;

    let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }.ok();
    let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 0x4C49_4C49; // 'LILI'
    nid.uFlags = NIF_INFO
        | NIF_TIP
        | if icon.is_some() {
            NIF_ICON
        } else {
            Default::default()
        };
    if let Some(hicon) = icon {
        nid.hIcon = hicon;
    }
    nid.dwInfoFlags = NIIF_INFO;
    copy_utf16_slice(title, &mut nid.szInfoTitle);
    copy_utf16_slice(body, &mut nid.szInfo);
    copy_utf16_slice("LiliaCode", &mut nid.szTip);

    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
    if added {
        std::thread::sleep(Duration::from_secs(6));
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    if !added {
        return Err(PlatformError::new(
            "notification_show_failed",
            "Shell_NotifyIconW failed to display notification",
            true,
        ));
    }
    Ok(())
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

    #[test]
    fn send_desktop_notification_validates_title_and_truncates_safely() {
        assert!(send_desktop_notification("   ", "body").is_err());
        send_desktop_notification("Task Completed", "All tests passed.")
            .expect("valid notification succeeds");

        let long_title = "T".repeat(120);
        let sanitized = sanitize_notification_text(&long_title, MAX_TITLE_CHARS);
        assert_eq!(sanitized.chars().count(), MAX_TITLE_CHARS);
        assert!(sanitized.ends_with("..."));

        #[cfg(windows)]
        {
            let mut buf = [0u16; 8];
            copy_utf16_slice("hello world", &mut buf);
            assert_eq!(buf[7], 0);
        }
    }
}
