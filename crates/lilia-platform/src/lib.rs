//! OS ports for LiliaCode.
//!
//! Everything here talks to the operating system and nothing here knows what a
//! project, task or agent is. Product policy — which credential keys may be
//! imported, which update channel exists — stays with the caller.

pub mod credential;
pub mod launcher;
pub mod notification;
pub mod power;
pub mod process_tree;

mod error;

pub use credential::{
    CredentialEntry, DEFAULT_CREDENTIAL_SERVICE, delete_secret, has_secret, read_secret,
    store_secret,
};
pub use error::{PlatformError, PlatformResult};
pub use notification::send_desktop_notification;
