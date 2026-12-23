use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::protocol::{
    DEFAULT_PC_NAME, DEFAULT_REMOTE_PORT, PairedDeviceRecord, RemoteError, default_remote_port,
};

/// Persistence file name inside `$LILIA_HOME/remote/`.
pub const STATE_FILE_NAME: &str = "state.json";

/// Persisted record of a revoked device so future requests return `403 Forbidden`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokedDeviceRecord {
    pub device_id: String,
    #[serde(default)]
    pub token_hash_sha256: String,
    pub revoked_at_unix_ms: u64,
}

impl fmt::Debug for RevokedDeviceRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevokedDeviceRecord")
            .field("device_id", &self.device_id)
            .field("token_hash_sha256", &"<redacted>")
            .field("revoked_at_unix_ms", &self.revoked_at_unix_ms)
            .finish()
    }
}

/// Persistent host configuration and trusted devices stored in `<remote_dir>/state.json`.
///
/// Ephemeral pairing tickets, plaintext pairing challenges, and plaintext device tokens
/// are intentionally excluded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedRemoteState {
    pub host_enabled: bool,
    pub pc_name: String,
    pub keep_awake_enabled: bool,
    /// Fresh installs require signed requests; states written before the field existed keep `false`.
    #[serde(default)]
    pub require_hmac: bool,
    /// Whether LAN clients may still use plaintext HTTP. `None` marks a state written before TLS
    /// existed; [`RemoteStore::load_or_init`] resolves it so already paired devices keep working.
    #[serde(default)]
    pub allow_plaintext_lan: Option<bool>,
    #[serde(default = "default_remote_port")]
    pub configured_port: u16,
    pub endpoint_id: String,
    #[serde(default)]
    pub paired_devices: Vec<PairedDeviceRecord>,
    #[serde(default)]
    pub revoked_devices: Vec<RevokedDeviceRecord>,
}

impl PersistedRemoteState {
    /// Creates a fresh default state with a stable PC endpoint identifier.
    pub fn new_default() -> Self {
        Self {
            host_enabled: false,
            pc_name: default_pc_name(),
            keep_awake_enabled: false,
            require_hmac: true,
            allow_plaintext_lan: Some(false),
            configured_port: DEFAULT_REMOTE_PORT,
            endpoint_id: format!("pc-{}", Uuid::new_v4()),
            paired_devices: Vec::new(),
            revoked_devices: Vec::new(),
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

    /// Returns the directory holding `state.json` and the bridge TLS identity.
    pub fn remote_dir(&self) -> &Path {
        &self.remote_dir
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
                if state.configured_port == 0 {
                    state.configured_port = DEFAULT_REMOTE_PORT;
                    needs_save = true;
                }
                if state.allow_plaintext_lan.is_none() {
                    state.allow_plaintext_lan = Some(!state.paired_devices.is_empty());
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
        // The state holds per-device signing keys.
        write_private_file(&temp_path, serialized.as_bytes()).map_err(|err| {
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

/// Creates `path` readable by its owner only.
pub(crate) fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// Computes lowercase hex-encoded SHA-256 of a secret/challenge string.
pub fn hash_sha256_hex(value: &str) -> String {
    let digest: [u8; 32] = Sha256::digest(value.as_bytes()).into();
    encode_hex(&digest)
}

/// Computes lowercase hex-encoded RFC 2104 HMAC-SHA256 over `data` using `secret`.
pub fn compute_hmac_sha256_hex(secret: &[u8], data: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if secret.len() > BLOCK_SIZE {
        let hashed: [u8; 32] = Sha256::digest(secret).into();
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_digest: [u8; 32] = inner.finalize().into();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let outer_digest: [u8; 32] = outer.finalize().into();

    encode_hex(&outer_digest)
}

/// Signs a remote HTTP request (`"{timestamp_ms}." || body`) with HMAC-SHA256, returning
/// the canonical `X-Lilia-Signature` header value (`sha256=<hex>`).
pub fn sign_remote_request(token: &str, timestamp_ms: u64, body: &[u8]) -> String {
    let prefix = format!("{timestamp_ms}.");
    let mut message = Vec::with_capacity(prefix.len() + body.len());
    message.extend_from_slice(prefix.as_bytes());
    message.extend_from_slice(body);
    let hex = compute_hmac_sha256_hex(token.as_bytes(), &message);
    format!("sha256={hex}")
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

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(hex_nibble(byte >> 4));
        out.push(hex_nibble(byte & 0x0f));
    }
    out
}

pub(crate) fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let trimmed = hex.trim();
    if trimmed.is_empty() || !trimmed.len().is_multiple_of(2) {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(chunks.len());
    for &[hi_byte, lo_byte] in chunks {
        let hi = decode_hex_nibble(hi_byte)?;
        let lo = decode_hex_nibble(lo_byte)?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc4231_test_vectors() {
        // RFC 4231 Test Case 1
        let key1 = [0x0bu8; 20];
        let data1 = b"Hi There";
        assert_eq!(
            compute_hmac_sha256_hex(&key1, data1),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );

        // RFC 4231 Test Case 2
        let key2 = b"Jefe";
        let data2 = b"what do ya want for nothing?";
        assert_eq!(
            compute_hmac_sha256_hex(key2, data2),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );

        // RFC 4231 Test Case 6 (key > 64 bytes block size)
        let key6 = [0xaau8; 131];
        let data6 = b"Test Using Larger Than Block-Size Key - Hash Key First";
        assert_eq!(
            compute_hmac_sha256_hex(&key6, data6),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn persisted_state_defaults_and_preserves_configured_port() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = RemoteStore::new(dir.path().join("remote"));
        let initial = store.load_or_init().expect("load default state");
        assert_eq!(initial.configured_port, DEFAULT_REMOTE_PORT);

        let mut updated = initial.clone();
        updated.configured_port = 42123;
        store.save(&updated).expect("save updated port");

        let reloaded = store.load_or_init().expect("reload persisted state");
        assert_eq!(reloaded.configured_port, 42123);

        assert!(initial.require_hmac);
        assert_eq!(initial.allow_plaintext_lan, Some(false));

        // Legacy JSON without configured_port should fall back cleanly to DEFAULT_REMOTE_PORT.
        fs::write(
            store.state_path(),
            serde_json::json!({
                "host_enabled": false,
                "pc_name": "Legacy PC",
                "keep_awake_enabled": false,
                "endpoint_id": "pc-legacy"
            })
            .to_string(),
        )
        .expect("write legacy state");
        let migrated = store.load_or_init().expect("load legacy state");
        assert_eq!(migrated.configured_port, DEFAULT_REMOTE_PORT);
        assert!(!migrated.require_hmac, "legacy value must not be changed");
        assert_eq!(
            migrated.allow_plaintext_lan,
            Some(false),
            "no paired device depends on plaintext"
        );
    }
}
