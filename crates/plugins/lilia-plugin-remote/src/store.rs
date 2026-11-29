use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::protocol::{DEFAULT_PC_NAME, PairedDeviceRecord, RemoteError};

/// Persistence file name inside `$LILIA_HOME/remote/`.
pub const STATE_FILE_NAME: &str = "state.json";

/// Persistent host configuration and trusted devices stored in `<remote_dir>/state.json`.
///
/// Ephemeral pairing tickets and plaintext pairing challenges are intentionally excluded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedRemoteState {
    pub host_enabled: bool,
    pub pc_name: String,
    pub keep_awake_enabled: bool,
    pub endpoint_id: String,
    #[serde(default)]
    pub paired_devices: Vec<PairedDeviceRecord>,
}

impl PersistedRemoteState {
    /// Creates a fresh default state with a stable PC endpoint identifier.
    pub fn new_default() -> Self {
        Self {
            host_enabled: false,
            pc_name: default_pc_name(),
            keep_awake_enabled: false,
            endpoint_id: format!("pc-{}", Uuid::new_v4()),
            paired_devices: Vec::new(),
        }
    }
}

/// Pure user-space JSON persistence store for remote-control host state.
#[derive(Clone, Debug)]
pub struct RemoteStore {
    remote_dir: PathBuf,
    state_path: PathBuf,
}

impl RemoteStore {
    /// Targets `<remote_dir>/state.json` using standard user-space `std::fs` operations.
    pub fn new(remote_dir: impl Into<PathBuf>) -> Self {
        let remote_dir = remote_dir.into();
        let state_path = remote_dir.join(STATE_FILE_NAME);
        Self {
            remote_dir,
            state_path,
        }
    }

    /// Returns the path to `state.json`.
    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    /// Loads `state.json` from disk, or initializes and saves a fresh default state if absent.
    pub fn load_or_init(&self) -> Result<PersistedRemoteState, RemoteError> {
        fs::create_dir_all(&self.remote_dir).map_err(|err| {
            RemoteError::internal(format!(
                "failed to create remote state directory `{}`: {err}",
                self.remote_dir.display()
            ))
        })?;

        match fs::read_to_string(&self.state_path) {
            Ok(raw) => {
                let mut state: PersistedRemoteState =
                    serde_json::from_str(&raw).map_err(|err| {
                        RemoteError::internal(format!(
                            "failed to parse remote state `{}`: {err}",
                            self.state_path.display()
                        ))
                    })?;
                let mut needs_save = false;
                if state.endpoint_id.trim().is_empty() {
                    state.endpoint_id = format!("pc-{}", Uuid::new_v4());
                    needs_save = true;
                }
                if state.pc_name.trim().is_empty() {
                    state.pc_name = default_pc_name();
                    needs_save = true;
                }
                if needs_save {
                    self.save(&state)?;
                }
                Ok(state)
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let state = PersistedRemoteState::new_default();
                self.save(&state)?;
                Ok(state)
            }
            Err(err) => Err(RemoteError::internal(format!(
                "failed to read remote state `{}`: {err}",
                self.state_path.display()
            ))),
        }
    }

    /// Atomically persists state to `<remote_dir>/state.json` using user-space `std::fs`.
    pub fn save(&self, state: &PersistedRemoteState) -> Result<(), RemoteError> {
        fs::create_dir_all(&self.remote_dir).map_err(|err| {
            RemoteError::internal(format!(
                "failed to create remote state directory `{}`: {err}",
                self.remote_dir.display()
            ))
        })?;

        let serialized = serde_json::to_string_pretty(state).map_err(|err| {
            RemoteError::internal(format!("failed to serialize remote state: {err}"))
        })?;

        let temp_path = self
            .remote_dir
            .join(format!("{STATE_FILE_NAME}.tmp.{}", Uuid::new_v4()));
        fs::write(&temp_path, serialized.as_bytes()).map_err(|err| {
            RemoteError::internal(format!(
                "failed to write temporary remote state `{}`: {err}",
                temp_path.display()
            ))
        })?;

        if let Err(rename_err) = fs::rename(&temp_path, &self.state_path) {
            if self.state_path.exists() {
                let _ = fs::remove_file(&self.state_path);
            }
            if let Err(retry_err) = fs::rename(&temp_path, &self.state_path) {
                let _ = fs::remove_file(&temp_path);
                return Err(RemoteError::internal(format!(
                    "failed to replace remote state `{}`: {rename_err}; retry failed: {retry_err}",
                    self.state_path.display()
                )));
            }
        }

        Ok(())
    }
}

/// Computes lowercase hex-encoded SHA-256 of a secret/challenge string.
pub fn hash_sha256_hex(value: &str) -> String {
    let digest: [u8; 32] = Sha256::digest(value.as_bytes()).into();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(hex_nibble(byte >> 4));
        out.push(hex_nibble(byte & 0x0f));
    }
    out
}

/// Compares two strings in constant time over equal-length inputs.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a_bytes.iter().zip(b_bytes.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hex_nibble(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'a' + (n - 10)) as char,
        _ => '0',
    }
}

fn default_pc_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PC_NAME.to_string())
}
