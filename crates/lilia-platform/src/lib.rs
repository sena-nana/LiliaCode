//! OS ports for LiliaCode.
//!
//! Everything here talks to the operating system and nothing here knows what a
//! project, task or agent is. Product policy — which credential keys may be
//! imported, which update channel exists — stays with the caller.

pub mod alert;
pub mod autostart;
pub mod credential;
pub mod git_read;
pub mod launcher;
pub mod notification;
pub mod power;
pub mod process_tree;
pub mod update_check;

mod error;

pub use alert::show_error_alert;
pub use autostart::{
    DEFAULT_AUTOSTART_APP_NAME, LINUX_AUTOSTART_DESKTOP_FILE, MACOS_LAUNCH_AGENT_LABEL,
    is_autostart_enabled, set_autostart_enabled,
};
pub use credential::{
    CREDENTIAL_STORE_UNAVAILABLE, CredentialEntry, DEFAULT_CREDENTIAL_SERVICE, KeyringStatus,
    check_keyring_status, check_keyring_status_for, delete_secret, has_secret, has_secret_in,
    read_secret, set_credential_store, store_secret,
};
pub use error::{PlatformError, PlatformResult};
pub use notification::{
    NotificationActivation, NotificationActivationCallback, cleanup_desktop_notifications,
    register_notification_activation_callback, register_notification_focus_ipc,
    send_desktop_notification, send_desktop_notification_with_tag,
    trigger_notification_activation,
};
pub use update_check::{
    DEFAULT_GITHUB_RELEASES_API, ReleaseCheckInfo, UpdateCheckOutcome, check_latest_release,
    check_latest_release_with_fetcher, is_newer_version, parse_github_release_json,
};
