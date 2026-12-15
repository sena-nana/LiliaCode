use crate::{PlatformError, PlatformResult};

/// Canonical OS keychain service namespace for LiliaCode secrets.
pub const DEFAULT_CREDENTIAL_SERVICE: &str = "liliacode";

/// One OS keychain entry, addressed by `(service, key)`.
///
/// The caller owns the naming policy: this type neither invents service names
/// nor decides which keys may be copied between services.
pub struct CredentialEntry {
    inner: keyring::Entry,
}

fn map_keyring_error(code: &'static str, error: keyring::Error) -> PlatformError {
    #[cfg(target_os = "macos")]
    if let keyring::Error::PlatformFailure(ref inner) | keyring::Error::NoStorageAccess(ref inner) =
        error
    {
        let debug = format!("{inner:?}");
        if debug.contains("code: -25244") {
            return PlatformError::new(
                "credential_owner_mismatch",
                "系统钥匙串中已存在由旧版本保存的凭据，当前版本无法直接覆盖，请重新输入并保存 API Key",
                false,
            );
        }
        if debug.contains("code: -25293") || debug.contains("code: -128") {
            return PlatformError::transient(
                code,
                "系统钥匙串授权失败，请允许访问登录钥匙串，或重新输入 API Key 后保存",
            );
        }
        if debug.contains("code: -25308") {
            return PlatformError::transient(
                code,
                "系统钥匙串当前已锁定，请先解锁登录钥匙串后重试",
            );
        }
    }
    PlatformError::transient(code, error)
}

impl CredentialEntry {
    pub fn open(service: &str, key: &str) -> PlatformResult<Self> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(PlatformError::rejected(
                "credential_key_invalid",
                "credential key must not be empty",
            ));
        }
        keyring::Entry::new(service, trimmed)
            .map(|inner| Self { inner })
            .map_err(|error| {
                PlatformError::new("credential_entry_failed", error.to_string(), false)
            })
    }

    /// `Ok(None)` means the entry does not exist.
    pub fn read(&self) -> PlatformResult<Option<Vec<u8>>> {
        match self.inner.get_secret() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(map_keyring_error("credential_read_failed", error)),
        }
    }

    pub fn write(&self, secret: &[u8]) -> PlatformResult<()> {
        #[cfg(target_os = "macos")]
        if let Err(err) = self.delete()
            && err.code == "credential_owner_mismatch"
        {
            return Err(err);
        }
        self.inner
            .set_secret(secret)
            .map_err(|error| map_keyring_error("credential_write_failed", error))
    }

    /// Deleting an absent entry succeeds, so callers can converge on "gone".
    pub fn delete(&self) -> PlatformResult<()> {
        match self.inner.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(map_keyring_error("credential_delete_failed", error)),
        }
    }
}

/// Stores a non-empty UTF-8 secret in the default LiliaCode OS keychain service.
pub fn store_secret(key: &str, secret: &str) -> PlatformResult<()> {
    store_secret_in(DEFAULT_CREDENTIAL_SERVICE, key, secret)
}

/// Stores a non-empty UTF-8 secret in an explicit OS keychain `service`.
pub fn store_secret_in(service: &str, key: &str, secret: &str) -> PlatformResult<()> {
    let trimmed_secret = secret.trim();
    if trimmed_secret.is_empty() {
        return Err(PlatformError::rejected(
            "credential_secret_invalid",
            "credential secret must not be empty",
        ));
    }
    let entry = CredentialEntry::open(service, key)?;
    entry.write(trimmed_secret.as_bytes())
}

/// Reads a UTF-8 secret from the default LiliaCode OS keychain service.
///
/// Returns `Ok(None)` when `key` is empty, no entry exists, or the stored value is whitespace-only.
pub fn read_secret(key: &str) -> PlatformResult<Option<String>> {
    read_secret_in(DEFAULT_CREDENTIAL_SERVICE, key)
}

/// Reads a UTF-8 secret from an explicit OS keychain `service`.
pub fn read_secret_in(service: &str, key: &str) -> PlatformResult<Option<String>> {
    let trimmed_key = key.trim();
    if trimmed_key.is_empty() {
        return Ok(None);
    }
    let entry = CredentialEntry::open(service, trimmed_key)?;
    let Some(bytes) = entry.read()? else {
        return Ok(None);
    };
    let secret = String::from_utf8(bytes).map_err(|_| {
        PlatformError::new(
            "credential_invalid_utf8",
            "stored credential is not valid UTF-8",
            false,
        )
    })?;
    let trimmed_secret = secret.trim();
    if trimmed_secret.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed_secret.to_owned()))
    }
}

/// Deletes a secret from the default LiliaCode OS keychain service.
///
/// Empty keys and absent entries succeed idempotently.
pub fn delete_secret(key: &str) -> PlatformResult<()> {
    delete_secret_in(DEFAULT_CREDENTIAL_SERVICE, key)
}

/// Deletes a secret from an explicit OS keychain `service`.
pub fn delete_secret_in(service: &str, key: &str) -> PlatformResult<()> {
    let trimmed_key = key.trim();
    if trimmed_key.is_empty() {
        return Ok(());
    }
    let entry = CredentialEntry::open(service, trimmed_key)?;
    entry.delete()
}

/// Returns `true` when an entry exists under `(service, key)` without decrypting on macOS.
pub fn has_secret_in(service: &str, key: &str) -> PlatformResult<bool> {
    let trimmed_service = service.trim();
    let trimmed_key = key.trim();
    if trimmed_service.is_empty() || trimmed_key.is_empty() {
        return Ok(false);
    }

    #[cfg(target_os = "macos")]
    {
        if let Err(err) = keyring::Entry::store_status() {
            return Err(PlatformError::transient("credential_read_failed", err));
        }
        let spec = std::collections::HashMap::from([
            ("service", trimmed_service),
            ("user", trimmed_key),
        ]);
        match keyring_core::Entry::search(&spec) {
            Ok(entries) => Ok(!entries.is_empty()),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(error) => Err(map_keyring_error("credential_read_failed", error)),
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        Ok(read_secret_in(trimmed_service, trimmed_key)?.is_some())
    }
}

/// Returns `true` when a non-empty UTF-8 secret is currently stored under `key`.
pub fn has_secret(key: &str) -> bool {
    has_secret_in(DEFAULT_CREDENTIAL_SERVICE, key).unwrap_or(false)
}

/// Diagnostic snapshot describing whether the OS keyring backend is accessible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyringStatus {
    pub service: String,
    pub available: bool,
    pub probe_succeeded: bool,
    pub backend_detail: String,
    pub error: Option<String>,
}

/// Probes the default LiliaCode OS keyring backend without persisting test secrets.
pub fn check_keyring_status() -> KeyringStatus {
    check_keyring_status_for(DEFAULT_CREDENTIAL_SERVICE)
}

/// Probes an explicit OS keyring `service` backend without persisting test secrets.
pub fn check_keyring_status_for(service: &str) -> KeyringStatus {
    let backend_detail = if cfg!(windows) {
        "windows-credential-manager"
    } else if cfg!(target_os = "macos") {
        "macos-keychain"
    } else if cfg!(target_os = "linux") {
        "linux-secret-service"
    } else {
        "unknown-keyring"
    }
    .to_owned();

    let clean_service = service.trim();
    if clean_service.is_empty() {
        return KeyringStatus {
            service: String::new(),
            available: false,
            probe_succeeded: false,
            backend_detail,
            error: Some("keyring service name must not be empty".to_owned()),
        };
    }

    match CredentialEntry::open(clean_service, "__lilia_keyring_probe__") {
        Ok(entry) => match entry.read() {
            Ok(_) => KeyringStatus {
                service: clean_service.to_owned(),
                available: true,
                probe_succeeded: true,
                backend_detail,
                error: None,
            },
            Err(err) => KeyringStatus {
                service: clean_service.to_owned(),
                available: false,
                probe_succeeded: false,
                backend_detail,
                error: Some(err.to_string()),
            },
        },
        Err(err) => KeyringStatus {
            service: clean_service.to_owned(),
            available: false,
            probe_succeeded: false,
            backend_detail,
            error: Some(err.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_helpers_validate_empty_keys_and_secrets() {
        assert_eq!(DEFAULT_CREDENTIAL_SERVICE, "liliacode");

        let err = store_secret("   ", "secret").expect_err("empty key rejected");
        assert_eq!(err.code, "credential_key_invalid");

        let err = store_secret("test.key", "   ").expect_err("empty secret rejected");
        assert_eq!(err.code, "credential_secret_invalid");

        assert_eq!(read_secret("   ").expect("empty key reads None"), None);
        assert!(!has_secret("   "));
        delete_secret("   ").expect("empty key delete is idempotent");

        let bad_status = check_keyring_status_for("   ");
        assert!(!bad_status.available);
        assert!(bad_status.error.is_some());

        let status = check_keyring_status();
        assert_eq!(status.service, DEFAULT_CREDENTIAL_SERVICE);
        assert!(!status.backend_detail.is_empty());
    }

    struct SecretCleanupGuard(String);

    impl Drop for SecretCleanupGuard {
        fn drop(&mut self) {
            let _ = delete_secret(&self.0);
        }
    }

    #[test]
    fn secret_roundtrip_overwrite_and_existence_check() {
        if !check_keyring_status().available {
            return;
        }
        let key = format!("test.lilia.roundtrip.{}", uuid::Uuid::new_v4());
        let _cleanup = SecretCleanupGuard(key.clone());

        assert!(!has_secret(&key));
        assert_eq!(
            has_secret_in(DEFAULT_CREDENTIAL_SERVICE, &key).expect("has_secret_in"),
            false
        );

        store_secret(&key, "initial-secret").expect("store initial secret");
        assert!(has_secret(&key));
        assert_eq!(
            has_secret_in(DEFAULT_CREDENTIAL_SERVICE, &key).expect("has_secret_in after store"),
            true
        );

        store_secret(&key, "updated-secret").expect("overwrite secret");
        assert_eq!(
            read_secret(&key).expect("read updated secret").as_deref(),
            Some("updated-secret")
        );

        delete_secret(&key).expect("delete secret");
        assert!(!has_secret(&key));
        assert_eq!(read_secret(&key).expect("read deleted secret"), None);
    }

    #[cfg(target_os = "macos")]
    struct SecurityCliCleanupGuard(String);

    #[cfg(target_os = "macos")]
    impl Drop for SecurityCliCleanupGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("/usr/bin/security")
                .args([
                    "delete-generic-password",
                    "-s",
                    DEFAULT_CREDENTIAL_SERVICE,
                    "-a",
                    &self.0,
                ])
                .output();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cross_binary_entry_checks_existence_and_reports_owner_mismatch() {
        if !check_keyring_status().available {
            return;
        }
        let key = format!("test.lilia.crossbin.{}", uuid::Uuid::new_v4());
        let _cleanup = SecurityCliCleanupGuard(key.clone());

        let status = std::process::Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-s",
                DEFAULT_CREDENTIAL_SERVICE,
                "-a",
                &key,
                "-w",
                "initial-secret",
            ])
            .status()
            .expect("run /usr/bin/security add-generic-password");
        assert!(
            status.success(),
            "failed to seed keychain entry with /usr/bin/security"
        );

        assert!(has_secret(&key));
        assert_eq!(
            has_secret_in(DEFAULT_CREDENTIAL_SERVICE, &key).expect("metadata check"),
            true
        );

        let err = store_secret(&key, "replaced-by-lilia")
            .expect_err("cross-binary overwrite must fail fast with owner mismatch");
        assert_eq!(err.code, "credential_owner_mismatch");
    }
}
