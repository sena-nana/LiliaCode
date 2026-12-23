use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use keyring_core::{CredentialStore, Entry, Error as KeyringError};

use crate::{PlatformError, PlatformResult};

/// Canonical OS keychain service namespace for LiliaCode secrets.
pub const DEFAULT_CREDENTIAL_SERVICE: &str = "liliacode";

/// Error code for a system without a reachable keyring service.
pub const CREDENTIAL_STORE_UNAVAILABLE: &str = "credential_store_unavailable";

/// Connecting can block for seconds, and one screen may ask for many credentials.
const UNAVAILABLE_MEMORY: Duration = Duration::from_secs(10);

static SELECTION: StoreSelection = StoreSelection::new(native_credential_store);

/// Replaces the credential store used by the whole process. Tests install an in-memory store
/// with it so that they never touch the user's keyring.
pub fn set_credential_store(store: Arc<CredentialStore>) {
    SELECTION.install(store);
}

#[derive(Clone)]
struct SelectedStore {
    store: Arc<CredentialStore>,
    /// Connected by us, so it may be replaced when its connection breaks.
    native: bool,
}

struct SelectionState {
    selected: Option<SelectedStore>,
    unavailable: Option<(Instant, PlatformError)>,
}

struct StoreSelection {
    connect: fn() -> keyring_core::Result<Arc<CredentialStore>>,
    state: Mutex<SelectionState>,
    /// Held while connecting, apart from `state` so that a remembered failure stays readable.
    connecting: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StoreSelection {
    const fn new(connect: fn() -> keyring_core::Result<Arc<CredentialStore>>) -> Self {
        Self {
            connect,
            state: Mutex::new(SelectionState {
                selected: None,
                unavailable: None,
            }),
            connecting: Mutex::new(()),
        }
    }

    fn install(&self, store: Arc<CredentialStore>) {
        let mut state = lock(&self.state);
        state.selected = Some(SelectedStore {
            store,
            native: false,
        });
        state.unavailable = None;
    }

    /// The selected store or the remembered failure, or `None` when a connection must be tried.
    fn known(&self) -> Option<PlatformResult<SelectedStore>> {
        let state = lock(&self.state);
        if let Some(selected) = &state.selected {
            return Some(Ok(selected.clone()));
        }
        state
            .unavailable
            .as_ref()
            .filter(|(since, _)| since.elapsed() < UNAVAILABLE_MEMORY)
            .map(|(_, error)| Err(error.clone()))
    }

    fn select(&self) -> PlatformResult<SelectedStore> {
        if let Some(known) = self.known() {
            return known;
        }
        let _connecting = lock(&self.connecting);
        self.known().unwrap_or_else(|| self.connect())
    }

    /// Tries to connect even when a recent attempt failed.
    fn recheck(&self) {
        let _connecting = lock(&self.connecting);
        if !matches!(self.known(), Some(Ok(_))) {
            let _ = self.connect();
        }
    }

    /// The caller holds `connecting`.
    fn connect(&self) -> PlatformResult<SelectedStore> {
        let connected = (self.connect)();
        let mut state = lock(&self.state);
        if let Some(installed) = &state.selected {
            return Ok(installed.clone());
        }
        match connected {
            Ok(store) => {
                let selected = SelectedStore {
                    store,
                    native: true,
                };
                state.selected = Some(selected.clone());
                state.unavailable = None;
                Ok(selected)
            }
            Err(error) => {
                let error = store_unavailable(error);
                state.unavailable = Some((Instant::now(), error.clone()));
                Err(error)
            }
        }
    }

    fn discard(&self, broken: &SelectedStore, unavailable: Option<PlatformError>) {
        let mut state = lock(&self.state);
        if state
            .selected
            .as_ref()
            .is_some_and(|selected| Arc::ptr_eq(&selected.store, &broken.store))
        {
            state.selected = None;
            state.unavailable = unavailable.map(|error| (Instant::now(), error));
        }
    }

    /// For user actions, which must not fail because of a remembered failure.
    fn run_rechecked<T>(
        &self,
        error_code: &'static str,
        operation: impl Fn(&CredentialStore) -> keyring_core::Result<T>,
    ) -> PlatformResult<T> {
        self.recheck();
        self.run(error_code, operation)
    }

    /// Runs `operation`, reconnecting once when the keyring service went away since the store was
    /// connected. `operation` must be safe to repeat.
    fn run<T>(
        &self,
        error_code: &'static str,
        operation: impl Fn(&CredentialStore) -> keyring_core::Result<T>,
    ) -> PlatformResult<T> {
        let selected = self.select()?;
        let error = match operation(selected.store.as_ref()) {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        if !selected.native || !is_connection_lost(&error) {
            return Err(map_keyring_error(error_code, error));
        }
        self.discard(&selected, None);
        let reconnected = self.select()?;
        operation(reconnected.store.as_ref()).map_err(|error| {
            if reconnected.native && is_connection_lost(&error) {
                let error = store_unavailable(error);
                self.discard(&reconnected, Some(error.clone()));
                error
            } else {
                map_keyring_error(error_code, error)
            }
        })
    }
}

/// Whether the Secret Service or the session opened with it is gone.
#[cfg(target_os = "linux")]
fn is_connection_lost(error: &KeyringError) -> bool {
    use zbus::fdo;

    fn fdo_lost(error: &fdo::Error) -> bool {
        match error {
            fdo::Error::ZBus(error) => zbus_lost(error),
            fdo::Error::ServiceUnknown(_)
            | fdo::Error::NameHasNoOwner(_)
            | fdo::Error::NoReply(_)
            | fdo::Error::Disconnected(_) => true,
            _ => false,
        }
    }

    fn zbus_lost(error: &zbus::Error) -> bool {
        match error {
            zbus::Error::InputOutput(_) => true,
            zbus::Error::FDO(error) => fdo_lost(error),
            zbus::Error::MethodError(name, ..) => matches!(
                name.as_str(),
                "org.freedesktop.Secret.Error.NoSession"
                    | "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.DBus.Error.NoReply"
                    | "org.freedesktop.DBus.Error.Disconnected"
            ),
            _ => false,
        }
    }

    let (KeyringError::PlatformFailure(error) | KeyringError::NoStorageAccess(error)) = error
    else {
        return false;
    };
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error.as_ref());
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref::<zbus::Error>() {
            return zbus_lost(error);
        }
        if let Some(error) = error.downcast_ref::<fdo::Error>() {
            return fdo_lost(error);
        }
        cause = error.source();
    }
    false
}

/// The other systems reach their credential store without a connection.
#[cfg(not(target_os = "linux"))]
fn is_connection_lost(_error: &KeyringError) -> bool {
    false
}

#[cfg(windows)]
fn native_credential_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(windows_native_keyring_store::Store::new()?)
}

#[cfg(target_os = "macos")]
fn native_credential_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(apple_native_keyring_store::keychain::Store::new()?)
}

#[cfg(target_os = "linux")]
fn native_credential_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(zbus_secret_service_keyring_store::Store::new()?)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn native_credential_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Err(KeyringError::NoDefaultStore)
}

fn store_unavailable(error: KeyringError) -> PlatformError {
    let message = if cfg!(target_os = "linux") {
        "未检测到可用的系统密钥服务，请启动 GNOME Keyring 或 KWallet 后重试".to_owned()
    } else {
        error.to_string()
    };
    PlatformError::transient(CREDENTIAL_STORE_UNAVAILABLE, message)
}

fn map_keyring_error(code: &'static str, error: KeyringError) -> PlatformError {
    #[cfg(target_os = "macos")]
    if let KeyringError::PlatformFailure(ref inner) | KeyringError::NoStorageAccess(ref inner) =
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
    match error {
        KeyringError::NoDefaultStore => store_unavailable(error),
        KeyringError::Invalid(..) | KeyringError::TooLong(..) => {
            PlatformError::rejected(code, error.to_string())
        }
        _ => PlatformError::transient(code, error),
    }
}

/// One OS keychain entry, addressed by `(service, key)`.
///
/// The caller owns the naming policy: this type neither invents service names
/// nor decides which keys may be copied between services.
pub struct CredentialEntry {
    service: String,
    key: String,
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
        Ok(Self {
            service: service.to_owned(),
            key: trimmed.to_owned(),
        })
    }

    fn build(&self, store: &CredentialStore) -> keyring_core::Result<Entry> {
        store.build(&self.service, &self.key, None)
    }

    /// `Ok(None)` means the entry does not exist.
    pub fn read(&self) -> PlatformResult<Option<Vec<u8>>> {
        SELECTION.run("credential_read_failed", |store| {
            absent_as_none(self.build(store)?.get_secret())
        })
    }

    pub fn write(&self, secret: &[u8]) -> PlatformResult<()> {
        #[cfg(target_os = "macos")]
        if let Err(err) = self.delete()
            && err.code == "credential_owner_mismatch"
        {
            return Err(err);
        }
        SELECTION.run_rechecked("credential_write_failed", |store| {
            self.build(store)?.set_secret(secret)
        })
    }

    /// Deleting an absent entry succeeds, so callers can converge on "gone".
    pub fn delete(&self) -> PlatformResult<()> {
        SELECTION.run_rechecked("credential_delete_failed", |store| {
            absent_as_none(self.build(store)?.delete_credential()).map(drop)
        })
    }
}

fn absent_as_none<T>(result: keyring_core::Result<T>) -> keyring_core::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(KeyringError::NoEntry) => Ok(None),
        Err(error) => Err(error),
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
        let spec =
            std::collections::HashMap::from([("service", trimmed_service), ("user", trimmed_key)]);
        SELECTION.run("credential_read_failed", |store| {
            Ok(absent_as_none(store.search(&spec))?
                .unwrap_or_default()
                .iter()
                .any(|entry| {
                    entry.get_specifiers().is_some_and(|(service, key)| {
                        service == trimmed_service && key == trimmed_key
                    })
                }))
        })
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

/// Probes an explicit OS keyring `service` backend without persisting test secrets, connecting
/// again even right after a failed attempt.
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

    SELECTION.recheck();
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

    type Connection = keyring_core::Result<Arc<CredentialStore>>;

    thread_local! {
        static CONNECTIONS: std::cell::RefCell<std::collections::VecDeque<Connection>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }

    fn selection_connecting_to(
        connections: impl IntoIterator<Item = Connection>,
    ) -> StoreSelection {
        CONNECTIONS.set(connections.into_iter().collect());
        StoreSelection::new(|| {
            CONNECTIONS.with_borrow_mut(|connections| {
                connections
                    .pop_front()
                    .expect("unexpected connection attempt")
            })
        })
    }

    fn mock_store() -> Arc<CredentialStore> {
        keyring_core::mock::Store::new().expect("mock store")
    }

    fn read_from(selection: &StoreSelection) -> PlatformResult<Vec<u8>> {
        selection.run("credential_read_failed", |store| {
            store.build("service", "key", None)?.get_secret()
        })
    }

    fn write_to(store: &CredentialStore, secret: &[u8]) {
        let entry = store.build("service", "key", None).expect("build entry");
        entry.set_secret(secret).expect("write secret");
    }

    #[test]
    fn a_failed_connection_is_remembered_until_an_explicit_recheck() {
        let store = mock_store();
        write_to(store.as_ref(), b"secret");
        let selection = selection_connecting_to([Err(KeyringError::NoDefaultStore), Ok(store)]);

        for _ in 0..2 {
            let error = read_from(&selection).expect_err("no store");
            assert_eq!(error.code, CREDENTIAL_STORE_UNAVAILABLE);
        }
        assert_eq!(CONNECTIONS.with_borrow(|left| left.len()), 1);

        selection.recheck();
        assert_eq!(read_from(&selection).expect("read"), b"secret");
    }

    #[test]
    fn a_user_action_connects_despite_a_remembered_failure() {
        let selection =
            selection_connecting_to([Err(KeyringError::NoDefaultStore), Ok(mock_store())]);
        read_from(&selection).expect_err("no store");

        selection
            .run_rechecked("credential_write_failed", |store| {
                store.build("service", "key", None)?.set_secret(b"saved")
            })
            .expect("write");
        assert_eq!(read_from(&selection).expect("read"), b"saved");
    }

    #[test]
    fn only_a_rejected_parameter_is_not_worth_retrying() {
        let too_long = KeyringError::TooLong("user".into(), 1);
        let invalid = KeyringError::Invalid("user".into(), "bad".into());
        for error in [too_long, invalid] {
            assert!(!map_keyring_error("credential_write_failed", error).retryable);
        }
        let locked = KeyringError::NoStorageAccess("locked".into());
        assert!(map_keyring_error("credential_write_failed", locked).retryable);
    }

    #[test]
    fn a_remembered_failure_expires() {
        let store = mock_store();
        write_to(store.as_ref(), b"secret");
        let selection = selection_connecting_to([Err(KeyringError::NoDefaultStore), Ok(store)]);
        read_from(&selection).expect_err("no store");

        let expired = Instant::now()
            .checked_sub(UNAVAILABLE_MEMORY)
            .expect("the clock started earlier");
        lock(&selection.state).unavailable.as_mut().unwrap().0 = expired;
        assert_eq!(read_from(&selection).expect("read"), b"secret");
    }

    #[cfg(target_os = "linux")]
    fn break_connection(store: &CredentialStore) {
        let entry = store.build("service", "key", None).expect("build entry");
        let closed = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        entry
            .as_any()
            .downcast_ref::<keyring_core::mock::Cred>()
            .expect("mock credential")
            .set_error(KeyringError::PlatformFailure(Box::new(
                zbus::Error::InputOutput(Arc::new(closed)),
            )));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_lost_connection_is_replaced_once() {
        let [first, second, third] = [mock_store(), mock_store(), mock_store()];
        for store in [&first, &second, &third] {
            write_to(store.as_ref(), b"secret");
        }
        break_connection(first.as_ref());
        let selection = selection_connecting_to([Ok(first), Ok(Arc::clone(&second)), Ok(third)]);
        assert_eq!(read_from(&selection).expect("reconnected"), b"secret");

        break_connection(second.as_ref());
        assert_eq!(read_from(&selection).expect("reconnected again"), b"secret");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_connection_lost_twice_reports_an_unavailable_store() {
        let [first, second] = [mock_store(), mock_store()];
        break_connection(first.as_ref());
        break_connection(second.as_ref());
        let selection = selection_connecting_to([Ok(first), Ok(second)]);
        for _ in 0..2 {
            let error = read_from(&selection).expect_err("connection lost twice");
            assert_eq!(error.code, CREDENTIAL_STORE_UNAVAILABLE);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_installed_store_is_never_replaced() {
        let installed = mock_store();
        write_to(installed.as_ref(), b"installed");
        break_connection(installed.as_ref());
        let selection = selection_connecting_to([]);
        selection.install(installed);

        let error = read_from(&selection).expect_err("the error is reported as is");
        assert_eq!(error.code, "credential_read_failed");
        selection.recheck();
        assert_eq!(read_from(&selection).expect("read"), b"installed");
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
        assert!(!has_secret_in(DEFAULT_CREDENTIAL_SERVICE, &key).expect("has_secret_in"));

        store_secret(&key, "initial-secret").expect("store initial secret");
        assert!(has_secret(&key));
        assert!(
            has_secret_in(DEFAULT_CREDENTIAL_SERVICE, &key).expect("has_secret_in after store")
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
        assert!(has_secret_in(DEFAULT_CREDENTIAL_SERVICE, &key).expect("metadata check"));

        let err = store_secret(&key, "replaced-by-lilia")
            .expect_err("cross-binary overwrite must fail fast with owner mismatch");
        assert_eq!(err.code, "credential_owner_mismatch");
    }
}
