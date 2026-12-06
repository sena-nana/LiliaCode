use std::path::{Path, PathBuf};

use crate::{PlatformError, PlatformResult};

pub const DEFAULT_AUTOSTART_APP_NAME: &str = "LiliaCode";
pub const MACOS_LAUNCH_AGENT_LABEL: &str = "dev.liliacode.desktop";
pub const LINUX_AUTOSTART_DESKTOP_FILE: &str = "liliacode.desktop";

fn sanitize_autostart_slug(app_name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in app_name.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "liliacode".to_owned()
    } else {
        trimmed
    }
}

/// Returns the macOS LaunchAgent label for `app_name`.
pub fn macos_launch_agent_label_for(app_name: &str) -> String {
    let clean = app_name.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case(DEFAULT_AUTOSTART_APP_NAME) {
        MACOS_LAUNCH_AGENT_LABEL.to_owned()
    } else {
        format!("dev.liliacode.{}", sanitize_autostart_slug(clean))
    }
}

/// Returns the macOS LaunchAgent plist path under `<home_dir>/Library/LaunchAgents/`.
pub fn macos_launch_agent_path(home_dir: &Path) -> PathBuf {
    macos_launch_agent_path_for(home_dir, DEFAULT_AUTOSTART_APP_NAME)
}

/// Returns the macOS LaunchAgent plist path for `app_name` under `<home_dir>/Library/LaunchAgents/`.
pub fn macos_launch_agent_path_for(home_dir: &Path, app_name: &str) -> PathBuf {
    let label = macos_launch_agent_label_for(app_name);
    home_dir
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{label}.plist"))
}

/// Renders a macOS `LaunchAgents` plist file with `RunAtLoad = true`.
pub fn render_macos_launch_agent_plist(
    label: &str,
    executable: &Path,
    args: &[&str],
) -> String {
    let mut program_args = String::new();
    program_args.push_str(&format!(
        "        <string>{}</string>\n",
        xml_escape(&executable.to_string_lossy())
    ));
    for arg in args {
        program_args.push_str(&format!("        <string>{}</string>\n", xml_escape(arg)));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{}</string>
    <key>ProgramArguments</key>
    <array>
{program_args}    </array>
    <key>RunAtLoad</key>
    <true/>
</dict>
</plist>
"#,
        xml_escape(label)
    )
}

/// Returns the Linux XDG autostart `.desktop` path under `<xdg_config_home>/autostart/`.
pub fn linux_autostart_desktop_path(xdg_config_home: &Path) -> PathBuf {
    linux_autostart_desktop_path_for(xdg_config_home, DEFAULT_AUTOSTART_APP_NAME)
}

/// Returns the Linux XDG autostart `.desktop` path for `app_name` under `<xdg_config_home>/autostart/`.
pub fn linux_autostart_desktop_path_for(xdg_config_home: &Path, app_name: &str) -> PathBuf {
    let clean = app_name.trim();
    let filename = if clean.is_empty() || clean.eq_ignore_ascii_case(DEFAULT_AUTOSTART_APP_NAME) {
        LINUX_AUTOSTART_DESKTOP_FILE.to_owned()
    } else {
        format!("{}.desktop", sanitize_autostart_slug(clean))
    };
    xdg_config_home.join("autostart").join(filename)
}

/// Renders an XDG autostart `.desktop` entry.
pub fn render_linux_autostart_desktop_entry(
    app_name: &str,
    executable: &Path,
    args: &[&str],
) -> String {
    let mut exec_parts = vec![quote_desktop_exec(&executable.to_string_lossy())];
    for arg in args {
        exec_parts.push(quote_desktop_exec(arg));
    }
    format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={}\nExec={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        app_name.replace(['\r', '\n'], " "),
        exec_parts.join(" ")
    )
}

fn windows_quote_arg(arg: &str, force_quote: bool) -> String {
    let needs_quotes = force_quote
        || arg.is_empty()
        || arg.chars().any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                backslashes = 0;
                out.push('"');
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Formats a Windows `HKCU\...\Run` command line string (`"C:\...\liliacode.exe" --arg`)
/// compatible with Win32 `CommandLineToArgvW` quoting rules.
pub fn windows_run_command_value(executable: &Path, args: &[&str]) -> String {
    let mut out = windows_quote_arg(&executable.to_string_lossy(), true);
    for arg in args {
        out.push(' ');
        out.push_str(&windows_quote_arg(arg, false));
    }
    out
}

/// Enables or disables OS-level launch-at-login for the current user.
pub fn set_autostart_enabled(
    app_name: &str,
    executable: &Path,
    args: &[&str],
    enabled: bool,
) -> PlatformResult<()> {
    let clean_name = app_name.trim();
    if clean_name.is_empty() {
        return Err(PlatformError::rejected(
            "autostart_invalid_name",
            "autostart app name must not be empty",
        ));
    }

    #[cfg(windows)]
    {
        windows_set_hkcu_run(clean_name, executable, args, enabled)
    }
    #[cfg(target_os = "macos")]
    {
        let home = home_dir_from_env()?;
        let label = macos_launch_agent_label_for(clean_name);
        let plist_path = macos_launch_agent_path_for(&home, clean_name);
        if enabled {
            if let Some(parent) = plist_path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    PlatformError::new("autostart_io_failed", err.to_string(), true)
                })?;
            }
            let content = render_macos_launch_agent_plist(&label, executable, args);
            std::fs::write(&plist_path, content).map_err(|err| {
                PlatformError::new("autostart_io_failed", err.to_string(), true)
            })?;
        } else if plist_path.exists() {
            std::fs::remove_file(&plist_path).map_err(|err| {
                PlatformError::new("autostart_io_failed", err.to_string(), true)
            })?;
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let config_home = xdg_config_home_from_env()?;
        let desktop_path = linux_autostart_desktop_path_for(&config_home, clean_name);
        if enabled {
            if let Some(parent) = desktop_path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    PlatformError::new("autostart_io_failed", err.to_string(), true)
                })?;
            }
            let content = render_linux_autostart_desktop_entry(clean_name, executable, args);
            std::fs::write(&desktop_path, content).map_err(|err| {
                PlatformError::new("autostart_io_failed", err.to_string(), true)
            })?;
        } else if desktop_path.exists() {
            std::fs::remove_file(&desktop_path).map_err(|err| {
                PlatformError::new("autostart_io_failed", err.to_string(), true)
            })?;
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (executable, args, enabled);
        Ok(())
    }
}

/// Checks whether OS-level launch-at-login is currently registered for `app_name`.
pub fn is_autostart_enabled(app_name: &str) -> PlatformResult<bool> {
    let clean_name = app_name.trim();
    if clean_name.is_empty() {
        return Ok(false);
    }

    #[cfg(windows)]
    {
        windows_is_hkcu_run_enabled(clean_name)
    }
    #[cfg(target_os = "macos")]
    {
        let home = home_dir_from_env()?;
        Ok(macos_launch_agent_path_for(&home, clean_name).exists())
    }
    #[cfg(target_os = "linux")]
    {
        let config_home = xdg_config_home_from_env()?;
        Ok(linux_autostart_desktop_path_for(&config_home, clean_name).exists())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Ok(false)
    }
}

#[cfg(windows)]
mod win_reg {
    use core::ffi::c_void;
    use std::path::Path;

    use crate::{PlatformError, PlatformResult};

    const HKEY_CURRENT_USER: *mut c_void = 0x8000_0001u32 as usize as *mut c_void;
    const KEY_READ: u32 = 0x0002_0019;
    const KEY_SET_VALUE: u32 = 0x0000_0002;
    const REG_SZ: u32 = 1;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0";

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegCreateKeyExW(
            h_key: *mut c_void,
            lp_sub_key: *const u16,
            reserved: u32,
            lp_class: *const u16,
            dw_options: u32,
            sam_desired: u32,
            lp_security_attributes: *const c_void,
            phk_result: *mut *mut c_void,
            lpdw_disposition: *mut u32,
        ) -> i32;
        fn RegOpenKeyExW(
            h_key: *mut c_void,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut *mut c_void,
        ) -> i32;
        fn RegSetValueExW(
            h_key: *mut c_void,
            lp_value_name: *const u16,
            reserved: u32,
            dw_type: u32,
            lp_data: *const u8,
            cb_data: u32,
        ) -> i32;
        fn RegDeleteValueW(h_key: *mut c_void, lp_value_name: *const u16) -> i32;
        fn RegQueryValueExW(
            h_key: *mut c_void,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;
        fn RegCloseKey(h_key: *mut c_void) -> i32;
    }

    pub(super) fn set_hkcu_run(
        app_name: &str,
        executable: &Path,
        args: &[&str],
        enabled: bool,
    ) -> PlatformResult<()> {
        let subkey_w: Vec<u16> = RUN_SUBKEY.encode_utf16().collect();
        let name_w: Vec<u16> = app_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey: *mut c_void = std::ptr::null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey_w.as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_SET_VALUE | KEY_READ,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(PlatformError::new(
                "autostart_registry_open_failed",
                format!("RegCreateKeyExW failed with code {status}"),
                true,
            ));
        }

        let op_status = if enabled {
            let cmd_val = super::windows_run_command_value(executable, args);
            let cmd_w: Vec<u16> = cmd_val.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_len = (cmd_w.len() * std::mem::size_of::<u16>()) as u32;
            unsafe {
                RegSetValueExW(
                    hkey,
                    name_w.as_ptr(),
                    0,
                    REG_SZ,
                    cmd_w.as_ptr().cast::<u8>(),
                    byte_len,
                )
            }
        } else {
            let s = unsafe { RegDeleteValueW(hkey, name_w.as_ptr()) };
            if s == ERROR_FILE_NOT_FOUND {
                ERROR_SUCCESS
            } else {
                s
            }
        };
        unsafe {
            RegCloseKey(hkey);
        }
        if op_status != ERROR_SUCCESS {
            return Err(PlatformError::new(
                "autostart_registry_write_failed",
                format!("Registry update failed with code {op_status}"),
                true,
            ));
        }
        Ok(())
    }

    pub(super) fn is_hkcu_run_enabled(app_name: &str) -> PlatformResult<bool> {
        let subkey_w: Vec<u16> = RUN_SUBKEY.encode_utf16().collect();
        let name_w: Vec<u16> = app_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey: *mut c_void = std::ptr::null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey_w.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        if status != ERROR_SUCCESS {
            return Err(PlatformError::new(
                "autostart_registry_open_failed",
                format!("RegOpenKeyExW failed with code {status}"),
                true,
            ));
        }
        let mut size: u32 = 0;
        let query_status = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        match query_status {
            ERROR_SUCCESS => Ok(size > 2),
            ERROR_FILE_NOT_FOUND => Ok(false),
            other => Err(PlatformError::new(
                "autostart_registry_read_failed",
                format!("RegQueryValueExW failed with code {other}"),
                true,
            )),
        }
    }
}

#[cfg(windows)]
fn windows_set_hkcu_run(
    app_name: &str,
    executable: &Path,
    args: &[&str],
    enabled: bool,
) -> PlatformResult<()> {
    win_reg::set_hkcu_run(app_name, executable, args, enabled)
}

#[cfg(windows)]
fn windows_is_hkcu_run_enabled(app_name: &str) -> PlatformResult<bool> {
    win_reg::is_hkcu_run_enabled(app_name)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn home_dir_from_env() -> PlatformResult<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            PlatformError::new(
                "autostart_missing_home",
                "HOME environment variable is not set",
                false,
            )
        })
}

#[cfg(target_os = "linux")]
fn xdg_config_home_from_env() -> PlatformResult<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(home_dir_from_env()?.join(".config"))
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn quote_desktop_exec(arg: &str) -> String {
    let pct_escaped = arg.replace('%', "%%");
    let needs_quotes = pct_escaped.is_empty()
        || pct_escaped.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\''
                        | '\\'
                        | '>'
                        | '<'
                        | '~'
                        | '|'
                        | '&'
                        | ';'
                        | '$'
                        | '*'
                        | '?'
                        | '#'
                        | '('
                        | ')'
                        | '`'
                )
        });
    if !needs_quotes {
        return pct_escaped;
    }
    let mut out = String::with_capacity(pct_escaped.len() + 2);
    out.push('"');
    for ch in pct_escaped.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\r' | '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_renders_windows_macos_and_linux_entries_cleanly() {
        let exe = Path::new("/Applications/LiliaCode.app/Contents/MacOS/liliacode");
        let plist = render_macos_launch_agent_plist(
            MACOS_LAUNCH_AGENT_LABEL,
            exe,
            &["--minimized", "--tag", "a&b"],
        );
        assert!(plist.contains("<string>dev.liliacode.desktop</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<true/>"));
        assert!(plist.contains("<string>a&amp;b</string>"));

        let desktop = render_linux_autostart_desktop_entry(
            "LiliaCode",
            Path::new("/usr/local/bin/liliacode"),
            &["--tray"],
        );
        assert!(desktop.contains("[Desktop Entry]"));
        assert!(desktop.contains("Exec=/usr/local/bin/liliacode --tray"));
        assert!(desktop.contains("X-GNOME-Autostart-enabled=true"));

        let win_val = windows_run_command_value(
            Path::new(r"C:\Program Files\LiliaCode\liliacode.exe"),
            &[
                "--background",
                "--workspace",
                r"C:\My Projects\demo\",
                "",
                r#"say "hi"\"#,
            ],
        );
        assert_eq!(
            win_val,
            r#""C:\Program Files\LiliaCode\liliacode.exe" --background --workspace "C:\My Projects\demo\\" "" "say \"hi\"\\""#
        );

        let special_desktop = render_linux_autostart_desktop_entry(
            "Custom App",
            Path::new("/opt/lilia/liliacode"),
            &["--tag", "100%", "$HOME&calc;foo`bar`", ""],
        );
        assert!(special_desktop.contains(r#"Exec=/opt/lilia/liliacode --tag 100%% "\$HOME&calc;foo\`bar\`" """#));

        assert_eq!(
            macos_launch_agent_path(Path::new("/Users/alice")),
            PathBuf::from("/Users/alice/Library/LaunchAgents/dev.liliacode.desktop.plist")
        );
        assert_eq!(
            macos_launch_agent_path_for(Path::new("/Users/alice"), "Lilia Helper"),
            PathBuf::from("/Users/alice/Library/LaunchAgents/dev.liliacode.lilia-helper.plist")
        );
        assert_eq!(
            linux_autostart_desktop_path(Path::new("/home/alice/.config")),
            PathBuf::from("/home/alice/.config/autostart/liliacode.desktop")
        );
        assert_eq!(
            linux_autostart_desktop_path_for(Path::new("/home/alice/.config"), "Lilia Helper"),
            PathBuf::from("/home/alice/.config/autostart/lilia-helper.desktop")
        );

        assert!(
            set_autostart_enabled("   ", exe, &[], true).is_err(),
            "empty app name must be rejected"
        );
        assert!(!is_autostart_enabled("   ").unwrap());

        #[cfg(windows)]
        {
            let test_key = format!("LiliaCodeTest_{}", uuid::Uuid::new_v4());
            set_autostart_enabled(
                &test_key,
                Path::new(r"C:\Program Files\LiliaCode\liliacode.exe"),
                &["--minimized"],
                true,
            )
            .expect("set HKCU Run test entry");
            assert!(is_autostart_enabled(&test_key).expect("query HKCU Run test entry"));
            set_autostart_enabled(
                &test_key,
                Path::new(r"C:\Program Files\LiliaCode\liliacode.exe"),
                &[],
                false,
            )
            .expect("delete HKCU Run test entry");
            assert!(!is_autostart_enabled(&test_key).expect("verify deleted"));
        }
    }
}
