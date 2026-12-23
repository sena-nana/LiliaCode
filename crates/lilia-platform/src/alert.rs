//! A blocking error dialog for failures that happen before any window exists.

use crate::{PlatformError, PlatformResult};

/// Shows `message` in a native dialog and returns once the user dismissed it. Fails when the system
/// has no way to show one.
///
/// - Windows: `MessageBoxW`.
/// - macOS: `osascript` `display alert`.
/// - Linux/BSD: `zenity`, else `kdialog`, else `xmessage`.
pub fn show_error_alert(title: &str, message: &str) -> PlatformResult<()> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
        };
        use windows::core::HSTRING;

        // SAFETY: both strings outlive the call, and no owner window is passed.
        let answer = unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(message),
                &HSTRING::from(title),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
            )
        };
        if answer.0 == 0 {
            return Err(PlatformError::transient(
                "alert_failed",
                windows::core::Error::from_thread(),
            ));
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        // The texts travel as arguments, so nothing in them is parsed as AppleScript.
        run_dialog(
            "osascript",
            &[
                "-e",
                "on run argv",
                "-e",
                "display alert (item 1 of argv) message (item 2 of argv) as critical",
                "-e",
                "end run",
                title,
                message,
            ],
        )
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        run_dialog(
            "zenity",
            &[
                "--error",
                "--no-markup",
                &format!("--title={title}"),
                &format!("--text={message}"),
            ],
        )
        .or_else(|_| run_dialog("kdialog", &["--title", title, "--error", message]))
        .or_else(|_| run_dialog("xmessage", &["-center", "-title", title, message]))
    }
}

/// Any exit code counts as shown: closing the dialog without the button is not a failure.
#[cfg(unix)]
fn run_dialog(program: &str, args: &[&str]) -> PlatformResult<()> {
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(drop)
        .map_err(|error| PlatformError::transient("alert_failed", error))
}
