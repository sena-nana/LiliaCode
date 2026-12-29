use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use crate::protocol::{
    ActivePairingView, DEFAULT_PAIRING_TTL_MS, DEFAULT_REMOTE_PORT, DEFAULT_REPLAY_WINDOW_MS,
    KeepAwakeBackend, PROTOCOL_VERSION, PairDeviceInput, PairedDeviceGrant, PairedDeviceRecord,
    PairedDeviceSummary, PairingTicket, RemoteAuthHeaders, RemoteBridgeEvent, RemoteCapabilities,
    RemoteCommandHandler, RemoteControlStatus, RemoteDispatchEnvelope, RemoteError,
    build_pairing_uri, validate_bridge_url,
};
use crate::store::{
    PersistedRemoteState, RemoteStore, RevokedDeviceRecord, compute_hmac_sha256_hex,
    constant_time_eq, decode_hex, hash_sha256_hex,
};
use crate::tls::BridgeTlsIdentity;

const MAX_RECENT_EVENTS: usize = 256;
const EVENT_CHANNEL_CAPACITY: usize = 256;
const REVOCATION_CHANNEL_CAPACITY: usize = 64;
const LAST_SEEN_PERSIST_INTERVAL_MS: u64 = 30_000;

/// What the headers of a request already prove.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientProof {
    /// The token of a paired device.
    Token,
    /// Nothing before its signature is checked, which covers the body.
    SignatureOnly,
}

struct RuntimeState {
    persisted: PersistedRemoteState,
    active_pairing: Option<PairingTicket>,
    ephemeral_device_secrets: HashMap<String, String>,
    last_seen_persisted_at: HashMap<String, u64>,
    replay_cache: HashMap<String, u64>,
    recent_events: VecDeque<RemoteBridgeEvent>,
    keep_awake_active: bool,
}

impl std::fmt::Debug for RuntimeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeState")
            .field("persisted", &self.persisted)
            .field("active_pairing", &self.active_pairing)
            .field(
                "ephemeral_device_secrets_count",
                &self.ephemeral_device_secrets.len(),
            )
            .field("replay_cache_count", &self.replay_cache.len())
            .field("recent_events_count", &self.recent_events.len())
            .field("keep_awake_active", &self.keep_awake_active)
            .finish()
    }
}

/// PC-authoritative manager for LiliaCode Remote Control state, pairing, authentication,
/// SSE event broadcast, and keep-awake lifecycle.
#[derive(Debug)]
pub struct RemoteControlManager {
    store: RemoteStore,
    state: Mutex<RuntimeState>,
    keep_awake_backend: Mutex<Option<Arc<dyn KeepAwakeBackend>>>,
    next_event_id: AtomicU64,
    replay_window_ms: AtomicU64,
    event_tx: broadcast::Sender<RemoteBridgeEvent>,
    revocation_tx: broadcast::Sender<String>,
    configured_port_tx: watch::Sender<u16>,
    /// PC name to announce on the LAN, or `None` while the host is disabled.
    announced_name_tx: watch::Sender<Option<String>>,
    tls_identity: Mutex<Option<Arc<BridgeTlsIdentity>>>,
}

impl RemoteControlManager {
    /// Opens or initializes remote-control state in `dir` (`$LILIA_HOME/remote`).
    ///
    /// Ephemeral pairing tickets and plaintext device tokens are never loaded from disk.
    pub fn open_in_dir(dir: impl Into<PathBuf>) -> Result<Self, RemoteError> {
        let store = RemoteStore::new(dir);
        let persisted = store.load_or_init()?;
        let last_seen_persisted_at = persisted
            .paired_devices
            .iter()
            .map(|dev| (dev.device_id.clone(), dev.last_seen_unix_ms))
            .collect();
        let (event_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (revocation_tx, _) = broadcast::channel(REVOCATION_CHANNEL_CAPACITY);
        let initial_port = if persisted.configured_port == 0 {
            DEFAULT_REMOTE_PORT
        } else {
            persisted.configured_port
        };
        let (configured_port_tx, _) = watch::channel(initial_port);
        let (announced_name_tx, _) = watch::channel(announced_name(&persisted));
        Ok(Self {
            store,
            state: Mutex::new(RuntimeState {
                persisted,
                active_pairing: None,
                ephemeral_device_secrets: HashMap::new(),
                last_seen_persisted_at,
                replay_cache: HashMap::new(),
                recent_events: VecDeque::with_capacity(MAX_RECENT_EVENTS),
                keep_awake_active: false,
            }),
            keep_awake_backend: Mutex::new(None),
            // Above those of an earlier process, so that a client that comes back gets all of them.
            next_event_id: AtomicU64::new(now_unix_ms()),
            replay_window_ms: AtomicU64::new(DEFAULT_REPLAY_WINDOW_MS),
            event_tx,
            revocation_tx,
            configured_port_tx,
            announced_name_tx,
            tls_identity: Mutex::new(None),
        })
    }

    /// Reads the stored status without creating or changing any file, so it is safe while another
    /// process owns the manager. A pairing in progress exists only in that process and is absent.
    pub fn stored_status(dir: impl Into<PathBuf>) -> Result<RemoteControlStatus, RemoteError> {
        let persisted = RemoteStore::new(dir).load()?.unwrap_or_else(|| {
            let mut state = PersistedRemoteState::new_default();
            // Nothing is stored yet, so this home has no stable identifier to report.
            state.endpoint_id.clear();
            state
        });
        Ok(stored_state_status(&persisted, None))
    }

    /// Returns the path to the persisted `state.json` file.
    pub fn state_path(&self) -> &Path {
        self.store.state_path()
    }

    /// Returns the bridge TLS identity, creating and persisting it on first use.
    ///
    /// Once loaded, pairing links for `https` bridge URLs carry its fingerprint.
    pub(crate) fn tls_identity(&self) -> Result<Arc<BridgeTlsIdentity>, RemoteError> {
        let mut slot = self
            .tls_identity
            .lock()
            .map_err(|_| RemoteError::internal("bridge TLS identity lock poisoned"))?;
        if let Some(identity) = slot.as_ref() {
            return Ok(Arc::clone(identity));
        }
        let identity = Arc::new(BridgeTlsIdentity::load_or_create(self.store.remote_dir())?);
        *slot = Some(Arc::clone(&identity));
        Ok(identity)
    }

    /// Returns `true` when devices paired before TLS existed may keep using plaintext HTTP.
    pub fn allows_plaintext_lan(&self) -> bool {
        self.state
            .lock()
            .map(|guard| guard.persisted.allow_plaintext_lan.unwrap_or(false))
            .unwrap_or(false)
    }

    /// Subscribes to the PC name to announce on the LAN (`None` while the host is disabled).
    pub(crate) fn subscribe_announced_name(&self) -> watch::Receiver<Option<String>> {
        self.announced_name_tx.subscribe()
    }

    /// Overrides the HMAC timestamp replay window (defaults to [`DEFAULT_REPLAY_WINDOW_MS`]).
    pub fn set_replay_window_ms(&self, window_ms: u64) {
        self.replay_window_ms
            .store(window_ms.max(1_000), Ordering::Relaxed);
    }

    /// Returns `true` when requests to `/dispatch` and `/events` must include a valid
    /// `X-Lilia-Signature` HMAC-SHA256 signature (defaults to `true` for new installs).
    pub fn require_hmac(&self) -> bool {
        self.state
            .lock()
            .map(|guard| guard.persisted.require_hmac)
            .unwrap_or(false)
    }

    /// Persists whether HMAC-SHA256 request signing is mandatory for remote bridge calls.
    pub fn set_require_hmac(&self, require: bool) -> Result<RemoteControlStatus, RemoteError> {
        let status = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
            guard.persisted.require_hmac = require;
            self.store.save(&guard.persisted)?;
            expire_stale_pairing(&mut guard, now_unix_ms());
            build_status(&guard)
        };
        self.publish_event(
            "host.status",
            None,
            None,
            json!({
                "hostEnabled": status.host_enabled,
                "state": status.state,
                "keepAwakeEnabled": status.keep_awake_enabled,
                "requireHmac": status.require_hmac,
            }),
        );
        Ok(status)
    }

    /// Returns the persisted preferred LAN/service bridge port (defaults to [`DEFAULT_REMOTE_PORT`]).
    pub fn configured_port(&self) -> u16 {
        self.state
            .lock()
            .map(|guard| {
                if guard.persisted.configured_port == 0 {
                    DEFAULT_REMOTE_PORT
                } else {
                    guard.persisted.configured_port
                }
            })
            .unwrap_or(DEFAULT_REMOTE_PORT)
    }

    /// Persists the preferred LAN/service bridge port in `remote/state.json`.
    pub fn set_configured_port(&self, port: u16) -> Result<RemoteControlStatus, RemoteError> {
        if port == 0 {
            return Err(RemoteError::invalid_request(
                "configured_port must be greater than zero",
            ));
        }
        let status = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
            guard.persisted.configured_port = port;
            self.store.save(&guard.persisted)?;
            expire_stale_pairing(&mut guard, now_unix_ms());
            build_status(&guard)
        };
        let _ = self.configured_port_tx.send(port);
        self.publish_event(
            "host.status",
            None,
            None,
            json!({
                "hostEnabled": status.host_enabled,
                "state": status.state,
                "keepAwakeEnabled": status.keep_awake_enabled,
                "requireHmac": status.require_hmac,
                "configuredPort": status.configured_port,
            }),
        );
        Ok(status)
    }

    /// Subscribes to changes in the persisted preferred bridge port.
    pub fn subscribe_configured_port(&self) -> watch::Receiver<u16> {
        self.configured_port_tx.subscribe()
    }

    /// Installs or clears the OS keep-awake backend, immediately reconciling the active
    /// wake lock with `host_enabled && keep_awake_enabled`.
    pub fn set_keep_awake_backend(
        &self,
        backend: Option<Arc<dyn KeepAwakeBackend>>,
    ) -> Result<(), RemoteError> {
        let previous = {
            let mut slot = self
                .keep_awake_backend
                .lock()
                .map_err(|_| RemoteError::internal("keep-awake backend lock poisoned"))?;
            let prev = slot.take();
            *slot = backend.clone();
            prev
        };

        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;

        if guard.keep_awake_active
            && let Some(prev) = previous
        {
            let _ = prev.set_awake(false);
            guard.keep_awake_active = false;
        }

        let want = guard.persisted.host_enabled && guard.persisted.keep_awake_enabled;
        if let Some(next) = backend {
            if want {
                next.set_awake(true)?;
                guard.keep_awake_active = true;
            }
        } else {
            guard.keep_awake_active = false;
        }
        Ok(())
    }

    /// Returns `true` when the keep-awake wake lock is currently engaged.
    pub fn is_keep_awake_active(&self) -> bool {
        self.state
            .lock()
            .map(|guard| guard.keep_awake_active)
            .unwrap_or(false)
    }

    /// Publishes a live event to all connected `GET /events` SSE subscribers and retains it in
    /// the bounded replay buffer for `Last-Event-ID` reconnects.
    pub fn publish_event(
        &self,
        event_type: impl Into<String>,
        conversation_id: Option<String>,
        session_id: Option<String>,
        payload: Value,
    ) -> RemoteBridgeEvent {
        let event = RemoteBridgeEvent {
            id: self.next_event_id.fetch_add(1, Ordering::Relaxed),
            event_type: event_type.into(),
            conversation_id,
            session_id,
            timestamp_unix_ms: now_unix_ms(),
            payload,
        };
        if let Ok(mut guard) = self.state.lock() {
            if guard.recent_events.len() >= MAX_RECENT_EVENTS {
                guard.recent_events.pop_front();
            }
            guard.recent_events.push_back(event.clone());
        }
        let _ = self.event_tx.send(event.clone());
        event
    }

    /// Subscribes to live [`RemoteBridgeEvent`] broadcasts.
    pub fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent> {
        self.event_tx.subscribe()
    }

    /// Subscribes to revoked `device_id` notifications so active SSE streams close immediately.
    pub fn subscribe_revocations(&self) -> broadcast::Receiver<String> {
        self.revocation_tx.subscribe()
    }

    /// An id that no event has yet is from before the clock was set back, and says nothing about
    /// what the client has.
    pub(crate) fn known_event_id(&self, id: u64) -> u64 {
        match id < self.next_event_id.load(Ordering::Relaxed) {
            true => id,
            false => 0,
        }
    }

    /// Returns buffered events with `id > after_event_id` for `Last-Event-ID` SSE resume.
    pub fn events_since(&self, after_event_id: u64) -> Vec<RemoteBridgeEvent> {
        self.state
            .lock()
            .map(|guard| {
                guard
                    .recent_events
                    .iter()
                    .filter(|ev| ev.id > after_event_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns the current authoritative host status snapshot (`remote_control_status`).
    pub fn status(&self) -> Result<RemoteControlStatus, RemoteError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        expire_stale_pairing(&mut guard, now_unix_ms());
        Ok(build_status(&guard))
    }

    /// Enables or disables the remote-control host (`remote_control_set_host_enabled`).
    ///
    /// Disabling the host also cancels any active pairing session and releases keep-awake.
    pub fn set_host_enabled(&self, enabled: bool) -> Result<RemoteControlStatus, RemoteError> {
        let status = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
            guard.persisted.host_enabled = enabled;
            if !enabled {
                guard.active_pairing = None;
            }
            self.store.save(&guard.persisted)?;
            self.announced_name_tx
                .send_replace(announced_name(&guard.persisted));
            self.reconcile_keep_awake_locked(&mut guard)?;
            expire_stale_pairing(&mut guard, now_unix_ms());
            build_status(&guard)
        };
        self.publish_event(
            "host.status",
            None,
            None,
            json!({
                "hostEnabled": status.host_enabled,
                "state": status.state,
                "keepAwakeEnabled": status.keep_awake_enabled,
            }),
        );
        Ok(status)
    }

    /// Updates the PC display name (`remote_control_set_pc_name`).
    pub fn set_pc_name(&self, pc_name: &str) -> Result<RemoteControlStatus, RemoteError> {
        let trimmed = pc_name.trim();
        if trimmed.is_empty() {
            return Err(RemoteError::invalid_request("pc_name cannot be empty"));
        }

        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        guard.persisted.pc_name = trimmed.to_string();
        if let Some(ticket) = guard.active_pairing.as_mut() {
            ticket.pc_name = trimmed.to_string();
            ticket.pairing_uri = build_pairing_uri(
                &ticket.ticket_id,
                &ticket.challenge,
                &ticket.endpoint_id,
                &ticket.pc_name,
                &ticket.bridge_url,
                ticket.certificate_fingerprint.as_deref(),
            )?;
        }
        self.store.save(&guard.persisted)?;
        self.announced_name_tx
            .send_replace(announced_name(&guard.persisted));
        expire_stale_pairing(&mut guard, now_unix_ms());
        Ok(build_status(&guard))
    }

    /// Toggles keep-awake preference (`remote_control_set_keep_awake_enabled`).
    pub fn set_keep_awake_enabled(
        &self,
        enabled: bool,
    ) -> Result<RemoteControlStatus, RemoteError> {
        let status = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
            guard.persisted.keep_awake_enabled = enabled;
            self.store.save(&guard.persisted)?;
            self.reconcile_keep_awake_locked(&mut guard)?;
            expire_stale_pairing(&mut guard, now_unix_ms());
            build_status(&guard)
        };
        self.publish_event(
            "host.status",
            None,
            None,
            json!({
                "hostEnabled": status.host_enabled,
                "state": status.state,
                "keepAwakeEnabled": status.keep_awake_enabled,
            }),
        );
        Ok(status)
    }

    /// Starts an ephemeral in-memory pairing session (`remote_control_start_pairing`).
    pub fn start_pairing(&self, bridge_url: &str) -> Result<ActivePairingView, RemoteError> {
        let normalized_bridge = validate_bridge_url(bridge_url)?;
        let certificate_fingerprint = if normalized_bridge.starts_with("https://") {
            self.tls_identity
                .lock()
                .map_err(|_| RemoteError::internal("bridge TLS identity lock poisoned"))?
                .as_ref()
                .map(|identity| identity.fingerprint().to_owned())
        } else {
            None
        };

        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        if !guard.persisted.host_enabled {
            return Err(RemoteError::unavailable(
                "remote control host must be enabled before starting pairing",
            ));
        }

        let ticket_id = format!("ticket-{}", Uuid::new_v4());
        // 256-bit CSPRNG challenge backed by OS entropy via uuid v4.
        let challenge = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let endpoint_id = guard.persisted.endpoint_id.clone();
        let pc_name = guard.persisted.pc_name.clone();
        let pairing_uri = build_pairing_uri(
            &ticket_id,
            &challenge,
            &endpoint_id,
            &pc_name,
            &normalized_bridge,
            certificate_fingerprint.as_deref(),
        )?;
        let expires_at_unix_ms = now_unix_ms().saturating_add(DEFAULT_PAIRING_TTL_MS);

        let ticket = PairingTicket {
            ticket_id,
            challenge,
            endpoint_id,
            pc_name,
            bridge_url: normalized_bridge,
            certificate_fingerprint,
            pairing_uri,
            expires_at_unix_ms,
        };
        guard.active_pairing = Some(ticket.clone());
        Ok(ticket)
    }

    /// Cancels any active pairing session (`remote_control_cancel_pairing`).
    pub fn cancel_pairing(&self) -> Result<RemoteControlStatus, RemoteError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        guard.active_pairing = None;
        Ok(build_status(&guard))
    }

    /// Validates a pairing request, registers the trusted Android device, and returns its
    /// summary (`remote_control_pair_device`).
    pub fn pair_device(&self, input: PairDeviceInput) -> Result<PairedDeviceSummary, RemoteError> {
        self.pair_device_with_token(input).map(|grant| grant.device)
    }

    /// Validates a pairing request, registers the trusted Android device, persists ONLY the
    /// SHA-256 hash of the newly issued high-entropy device secret, and returns the one-time
    /// [`PairedDeviceGrant`] containing `auth_token`.
    pub fn pair_device_with_token(
        &self,
        input: PairDeviceInput,
    ) -> Result<PairedDeviceGrant, RemoteError> {
        if input.protocol_version != PROTOCOL_VERSION {
            return Err(RemoteError::invalid_request(format!(
                "unsupported remote protocol version: {}",
                input.protocol_version
            )));
        }
        let device_id = input.device_id().trim().to_string();
        if device_id.is_empty() {
            return Err(RemoteError::invalid_request(
                "androidEndpoint.endpointId cannot be empty",
            ));
        }
        let ticket_id = input.ticket_id.trim();
        let challenge = input.challenge.trim();
        if ticket_id.is_empty() || challenge.is_empty() {
            return Err(RemoteError::invalid_request(
                "ticketId and challenge are required",
            ));
        }
        let device_name = {
            let trimmed = input.device_name.trim();
            if trimmed.is_empty() {
                "Android Device".to_string()
            } else {
                trimmed.to_string()
            }
        };

        let now = now_unix_ms();
        let grant = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
            if !guard.persisted.host_enabled {
                return Err(RemoteError::unavailable("remote control host is disabled"));
            }

            let Some(active) = guard.active_pairing.as_ref() else {
                return Err(RemoteError::invalid_request("no active pairing session"));
            };
            if now >= active.expires_at_unix_ms {
                guard.active_pairing = None;
                return Err(RemoteError::invalid_request("pairing ticket expired"));
            }

            let expected_ticket_hash = hash_sha256_hex(&active.ticket_id);
            let actual_ticket_hash = hash_sha256_hex(ticket_id);
            let expected_challenge_hash = hash_sha256_hex(&active.challenge);
            let actual_challenge_hash = hash_sha256_hex(challenge);

            if !constant_time_eq(&expected_ticket_hash, &actual_ticket_hash)
                || !constant_time_eq(&expected_challenge_hash, &actual_challenge_hash)
            {
                return Err(RemoteError::unauthorized(
                    "invalid pairing ticket or challenge",
                ));
            }

            guard.active_pairing = None;

            // 256-bit OS-CSPRNG device token (73 bytes > 64-byte SHA-256 block size).
            // Only its SHA-256 digest hex is persisted; per RFC 2104 the raw 32-byte digest
            // is mathematically identical as the HMAC-SHA256 key so standalone HMAC survives restarts.
            let auth_token = format!(
                "lilia_rt_{}{}",
                Uuid::new_v4().simple(),
                Uuid::new_v4().simple()
            );
            let token_hash_sha256 = hash_sha256_hex(&auth_token);
            let hmac_key_hex = token_hash_sha256.clone();

            let record = PairedDeviceRecord {
                device_id: device_id.clone(),
                device_name: device_name.clone(),
                paired_at_unix_ms: now,
                last_seen_unix_ms: now,
                challenge_hash_sha256: actual_challenge_hash,
                token_hash_sha256,
                hmac_key_hex,
            };
            let summary = record.summary();

            if let Some(existing) = guard
                .persisted
                .paired_devices
                .iter_mut()
                .find(|dev| dev.device_id == device_id)
            {
                *existing = record;
            } else {
                guard.persisted.paired_devices.push(record);
            }
            guard
                .ephemeral_device_secrets
                .insert(device_id.clone(), auth_token.clone());
            guard.last_seen_persisted_at.insert(device_id, now);

            self.store.save(&guard.persisted)?;
            PairedDeviceGrant {
                device: summary,
                auth_token,
            }
        };

        self.publish_event(
            "device.paired",
            None,
            None,
            json!({
                "deviceId": grant.device.device_id,
                "deviceName": grant.device.device_name,
            }),
        );

        Ok(grant)
    }

    /// Revokes a paired Android device (`remote_control_revoke_device`).
    ///
    /// Subsequent HTTP requests using the revoked device or token are rejected with `403 Forbidden`,
    /// and any open SSE `/events` streams for that device are terminated.
    pub fn revoke_device(&self, device_id: &str) -> Result<RemoteControlStatus, RemoteError> {
        let target = device_id.trim();
        if target.is_empty() {
            return Err(RemoteError::invalid_request("device_id cannot be empty"));
        }

        let now = now_unix_ms();
        let status = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
            let Some(pos) = guard
                .persisted
                .paired_devices
                .iter()
                .position(|dev| dev.device_id == target)
            else {
                return Err(RemoteError::not_found(format!(
                    "paired device `{target}` not found"
                )));
            };

            let removed = guard.persisted.paired_devices.remove(pos);
            guard.ephemeral_device_secrets.remove(target);
            guard.last_seen_persisted_at.remove(target);
            guard.persisted.revoked_devices.push(RevokedDeviceRecord {
                device_id: removed.device_id,
                token_hash_sha256: removed.token_hash_sha256,
                revoked_at_unix_ms: now,
            });

            self.store.save(&guard.persisted)?;
            expire_stale_pairing(&mut guard, now);
            build_status(&guard)
        };

        let _ = self.revocation_tx.send(target.to_string());
        self.publish_event("device.revoked", None, None, json!({ "deviceId": target }));
        Ok(status)
    }

    /// Whether a request could come from a paired device, as far as its headers tell. Fails like
    /// [`Self::authenticate_request`].
    pub(crate) fn check_known_client(
        &self,
        auth: &RemoteAuthHeaders,
    ) -> Result<ClientProof, RemoteError> {
        let state = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        identify_client(&state, auth, None)?;
        let has_token = auth
            .bearer_token
            .as_deref()
            .is_some_and(|token| !token.trim().is_empty());
        Ok(if has_token {
            ClientProof::Token
        } else {
            ClientProof::SignatureOnly
        })
    }

    /// Authenticates HTTP headers (`Authorization: Bearer <token>` and/or `X-Lilia-Signature`
    /// HMAC-SHA256 over `"{timestamp}.{body}"` with constant-time compare and replay window).
    ///
    /// Returns the authenticated `device_id`, or `401 unauthorized` / `403 forbidden` / `503 unavailable`.
    pub fn authenticate_request(
        &self,
        auth: &RemoteAuthHeaders,
        raw_body: &[u8],
        expected_device_id: Option<&str>,
    ) -> Result<String, RemoteError> {
        let now = now_unix_ms();
        let replay_window = self.replay_window_ms.load(Ordering::Relaxed);
        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        let (authenticated_device_id, signing_secret_bytes) =
            identify_client(&guard, auth, expected_device_id)?;
        let signature = auth
            .signature
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if guard.persisted.require_hmac && signature.is_none() {
            return Err(RemoteError::unauthorized(
                "HMAC signature (X-Lilia-Signature and X-Lilia-Timestamp) is required",
            ));
        }

        if let Some(sig_header) = signature {
            let raw_ts = auth
                .timestamp_ms
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RemoteError::unauthorized(
                        "X-Lilia-Timestamp header is required with X-Lilia-Signature",
                    )
                })?;
            let ts_ms = raw_ts
                .parse::<u64>()
                .map_err(|_| RemoteError::unauthorized("invalid X-Lilia-Timestamp header value"))?;
            if now.abs_diff(ts_ms) > replay_window {
                return Err(RemoteError::unauthorized(
                    "request timestamp is outside the allowed replay window",
                ));
            }

            let provided_hex = sig_header
                .strip_prefix("sha256=")
                .or_else(|| sig_header.strip_prefix("SHA256="))
                .unwrap_or(sig_header)
                .trim()
                .to_ascii_lowercase();

            let prefix = format!("{raw_ts}.");
            let mut signing_input = Vec::with_capacity(prefix.len() + raw_body.len());
            signing_input.extend_from_slice(prefix.as_bytes());
            signing_input.extend_from_slice(raw_body);
            let expected_hex = compute_hmac_sha256_hex(&signing_secret_bytes, &signing_input);

            if !constant_time_eq(&expected_hex, &provided_hex) {
                return Err(RemoteError::unauthorized("invalid X-Lilia-Signature"));
            }

            // Prune expired replay cache entries and reject exact signature replays.
            guard
                .replay_cache
                .retain(|_, seen_ts| now.abs_diff(*seen_ts) <= replay_window);
            let replay_key = format!("{authenticated_device_id}:{raw_ts}:{provided_hex}");
            if guard.replay_cache.contains_key(&replay_key) {
                return Err(RemoteError::unauthorized(
                    "replayed signed request rejected",
                ));
            }
            guard.replay_cache.insert(replay_key, ts_ms);
        }

        self.record_device_last_seen_locked(&mut guard, &authenticated_device_id, now)?;

        Ok(authenticated_device_id)
    }

    /// Authenticates an HTTP `/dispatch` request by its headers (Bearer token and/or HMAC-SHA256
    /// signature) and executes the envelope in `raw_body` via `handler`.
    ///
    /// The body is not parsed for anyone who has not logged in.
    pub fn dispatch_authenticated(
        &self,
        auth: &RemoteAuthHeaders,
        raw_body: &[u8],
        handler: &dyn RemoteCommandHandler,
    ) -> Result<Value, RemoteError> {
        let device_id = self.authenticate_request(auth, raw_body, None)?;
        let envelope: RemoteDispatchEnvelope = serde_json::from_slice(raw_body).map_err(|err| {
            RemoteError::invalid_request(format!("invalid /dispatch JSON body: {err}"))
        })?;
        validate_dispatch_envelope(&envelope)?;
        if envelope.device_id.trim() != device_id {
            return Err(RemoteError::forbidden(
                "authentication does not match deviceId",
            ));
        }
        handler.handle(&device_id, envelope.request)
    }

    /// Direct in-process dispatch for local runtime callers (`remote_control_dispatch_request`).
    pub fn dispatch_envelope(
        &self,
        envelope: RemoteDispatchEnvelope,
        handler: &dyn RemoteCommandHandler,
    ) -> Result<Value, RemoteError> {
        validate_dispatch_envelope(&envelope)?;
        let device_id = envelope.device_id.trim().to_string();

        let now = now_unix_ms();
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
            if !guard.persisted.host_enabled {
                return Err(RemoteError::unavailable("remote control host is disabled"));
            }

            if guard
                .persisted
                .paired_devices
                .iter()
                .any(|dev| dev.device_id == device_id)
            {
                self.record_device_last_seen_locked(&mut guard, &device_id, now)?;
            } else if guard
                .persisted
                .revoked_devices
                .iter()
                .any(|rev| rev.device_id == device_id)
            {
                return Err(RemoteError::forbidden("remote device has been revoked"));
            } else {
                return Err(RemoteError::unauthorized(
                    "Android device is not paired or has been revoked",
                ));
            }
        }

        handler.handle(&device_id, envelope.request)
    }

    fn record_device_last_seen_locked(
        &self,
        guard: &mut RuntimeState,
        device_id: &str,
        now: u64,
    ) -> Result<(), RemoteError> {
        let Some(dev) = guard
            .persisted
            .paired_devices
            .iter_mut()
            .find(|dev| dev.device_id == device_id)
        else {
            return Ok(());
        };
        dev.last_seen_unix_ms = now;
        let should_persist = match guard.last_seen_persisted_at.get(device_id).copied() {
            Some(prev) => now.saturating_sub(prev) >= LAST_SEEN_PERSIST_INTERVAL_MS,
            None => true,
        };
        if should_persist {
            self.store.save(&guard.persisted)?;
            guard
                .last_seen_persisted_at
                .insert(device_id.to_owned(), now);
        }
        Ok(())
    }

    fn reconcile_keep_awake_locked(&self, guard: &mut RuntimeState) -> Result<(), RemoteError> {
        let backend = self
            .keep_awake_backend
            .lock()
            .map_err(|_| RemoteError::internal("keep-awake backend lock poisoned"))?
            .clone();
        let want = guard.persisted.host_enabled && guard.persisted.keep_awake_enabled;
        if let Some(backend) = backend {
            if want != guard.keep_awake_active {
                backend.set_awake(want)?;
                guard.keep_awake_active = want;
            }
        } else {
            guard.keep_awake_active = false;
        }
        Ok(())
    }
}

impl Drop for RemoteControlManager {
    fn drop(&mut self) {
        let was_active = self
            .state
            .lock()
            .map(|mut guard| {
                let prev = guard.keep_awake_active;
                guard.keep_awake_active = false;
                prev
            })
            .unwrap_or(false);
        if was_active
            && let Ok(slot) = self.keep_awake_backend.lock()
            && let Some(backend) = slot.as_ref()
        {
            let _ = backend.set_awake(false);
        }
    }
}

fn validate_dispatch_envelope(envelope: &RemoteDispatchEnvelope) -> Result<(), RemoteError> {
    if envelope.protocol_version != PROTOCOL_VERSION {
        return Err(RemoteError::invalid_request(format!(
            "unsupported remote protocol version: {}",
            envelope.protocol_version
        )));
    }
    if envelope.id.trim().is_empty() {
        return Err(RemoteError::invalid_request("envelope id cannot be empty"));
    }
    if envelope.device_id.trim().is_empty() {
        return Err(RemoteError::invalid_request(
            "envelope deviceId cannot be empty",
        ));
    }
    Ok(())
}

fn expire_stale_pairing(state: &mut RuntimeState, now: u64) {
    if let Some(ticket) = state.active_pairing.as_ref()
        && now >= ticket.expires_at_unix_ms
    {
        state.active_pairing = None;
    }
}

fn announced_name(state: &PersistedRemoteState) -> Option<String> {
    state.host_enabled.then(|| state.pc_name.clone())
}

/// The device that a request names and what signs its requests. Without a token only the signature
/// can prove that it is this device.
fn identify_client(
    state: &RuntimeState,
    auth: &RemoteAuthHeaders,
    expected_device_id: Option<&str>,
) -> Result<(String, Vec<u8>), RemoteError> {
    let expected_device = expected_device_id.map(str::trim).filter(|s| !s.is_empty());
    let header_device = auth
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let (Some(exp), Some(hdr)) = (expected_device, header_device)
        && exp != hdr
    {
        return Err(RemoteError::forbidden(
            "X-Lilia-Device-Id header does not match request deviceId",
        ));
    }
    let claimed_device = expected_device.or(header_device);

    if !state.persisted.host_enabled {
        return Err(RemoteError::unavailable("remote control host is disabled"));
    }

    let bearer = auth
        .bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let signature = auth
        .signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if bearer.is_none() && signature.is_none() {
        return Err(RemoteError::unauthorized(
            "missing Authorization Bearer token or X-Lilia-Signature header",
        ));
    }

    if let Some(token) = bearer {
        let token_hash = hash_sha256_hex(token);
        let matched = state
            .persisted
            .paired_devices
            .iter()
            .find(|dev| {
                !dev.token_hash_sha256.is_empty()
                    && constant_time_eq(&dev.token_hash_sha256, &token_hash)
            })
            .map(|dev| dev.device_id.clone());

        if let Some(dev_id) = matched {
            if let Some(claimed) = claimed_device
                && claimed != dev_id
            {
                return Err(RemoteError::forbidden(
                    "authentication token does not match deviceId",
                ));
            }
            Ok((dev_id, token.as_bytes().to_vec()))
        } else {
            let token_is_revoked = state.persisted.revoked_devices.iter().any(|rev| {
                !rev.token_hash_sha256.is_empty()
                    && constant_time_eq(&rev.token_hash_sha256, &token_hash)
            });
            let claimed_is_revoked = claimed_device.is_some_and(|claimed| {
                !state
                    .persisted
                    .paired_devices
                    .iter()
                    .any(|dev| dev.device_id == claimed)
                    && state
                        .persisted
                        .revoked_devices
                        .iter()
                        .any(|rev| rev.device_id == claimed)
            });
            if token_is_revoked || claimed_is_revoked {
                return Err(RemoteError::forbidden("remote device has been revoked"));
            }
            Err(RemoteError::unauthorized("invalid authentication token"))
        }
    } else {
        // Standalone HMAC-SHA256 authentication using device_id + in-memory secret or
        // persisted per-device HMAC signing key (survives host restarts).
        let Some(dev_id) = claimed_device else {
            return Err(RemoteError::unauthorized(
                "HMAC signature authentication requires X-Lilia-Device-Id",
            ));
        };
        let active_dev = state
            .persisted
            .paired_devices
            .iter()
            .find(|dev| dev.device_id == dev_id)
            .cloned();
        let Some(dev) = active_dev else {
            let is_revoked = state
                .persisted
                .revoked_devices
                .iter()
                .any(|rev| rev.device_id == dev_id);
            if is_revoked {
                return Err(RemoteError::forbidden("remote device has been revoked"));
            }
            return Err(RemoteError::unauthorized("unknown remote device"));
        };
        let secret_bytes = if let Some(secret) = state.ephemeral_device_secrets.get(dev_id) {
            secret.as_bytes().to_vec()
        } else {
            let persisted_key_hex = if !dev.hmac_key_hex.is_empty() {
                dev.hmac_key_hex.as_str()
            } else {
                dev.token_hash_sha256.as_str()
            };
            decode_hex(persisted_key_hex).ok_or_else(|| {
                RemoteError::unauthorized("Bearer authentication required after host restart")
            })?
        };
        Ok((dev_id.to_string(), secret_bytes))
    }
}

fn build_status(state: &RuntimeState) -> RemoteControlStatus {
    stored_state_status(&state.persisted, state.active_pairing.clone())
}

fn stored_state_status(
    state: &PersistedRemoteState,
    active_pairing: Option<PairingTicket>,
) -> RemoteControlStatus {
    let status_state = if !state.host_enabled {
        "disabled"
    } else if active_pairing.is_some() {
        "pairing"
    } else {
        "ready"
    };

    RemoteControlStatus {
        host_enabled: state.host_enabled,
        state: status_state.to_string(),
        pc_name: state.pc_name.clone(),
        keep_awake_enabled: state.keep_awake_enabled,
        require_hmac: state.require_hmac,
        configured_port: if state.configured_port == 0 {
            DEFAULT_REMOTE_PORT
        } else {
            state.configured_port
        },
        endpoint_id: state.endpoint_id.clone(),
        paired_devices: state
            .paired_devices
            .iter()
            .map(PairedDeviceRecord::summary)
            .collect(),
        active_pairing,
        capabilities: RemoteCapabilities::default(),
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
