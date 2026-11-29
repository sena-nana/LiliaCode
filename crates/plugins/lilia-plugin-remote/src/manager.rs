use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use crate::protocol::{
    ActivePairingView, DEFAULT_PAIRING_TTL_MS, PROTOCOL_VERSION, PairDeviceInput,
    PairedDeviceRecord, PairedDeviceSummary, PairingTicket, RemoteCapabilities,
    RemoteCommandHandler, RemoteControlStatus, RemoteDispatchEnvelope, RemoteError,
    build_pairing_uri, validate_bridge_url,
};
use crate::store::{PersistedRemoteState, RemoteStore, constant_time_eq, hash_sha256_hex};

#[derive(Debug)]
struct RuntimeState {
    persisted: PersistedRemoteState,
    active_pairing: Option<PairingTicket>,
}

/// PC-authoritative manager for LiliaCode Remote Control state, pairing, and dispatch.
#[derive(Debug)]
pub struct RemoteControlManager {
    store: RemoteStore,
    state: Mutex<RuntimeState>,
}

impl RemoteControlManager {
    /// Opens or initializes remote-control state in `dir` (`$LILIA_HOME/remote`).
    ///
    /// Ephemeral pairing tickets are never loaded from disk.
    pub fn open_in_dir(dir: impl Into<PathBuf>) -> Result<Self, RemoteError> {
        let store = RemoteStore::new(dir);
        let persisted = store.load_or_init()?;
        Ok(Self {
            store,
            state: Mutex::new(RuntimeState {
                persisted,
                active_pairing: None,
            }),
        })
    }

    /// Returns the path to the persisted `state.json` file.
    pub fn state_path(&self) -> &Path {
        self.store.state_path()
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
    /// Disabling the host also cancels any active pairing session.
    pub fn set_host_enabled(&self, enabled: bool) -> Result<RemoteControlStatus, RemoteError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        guard.persisted.host_enabled = enabled;
        if !enabled {
            guard.active_pairing = None;
        }
        self.store.save(&guard.persisted)?;
        expire_stale_pairing(&mut guard, now_unix_ms());
        Ok(build_status(&guard))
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
            )?;
        }
        self.store.save(&guard.persisted)?;
        expire_stale_pairing(&mut guard, now_unix_ms());
        Ok(build_status(&guard))
    }

    /// Toggles keep-awake preference (`remote_control_set_keep_awake_enabled`).
    pub fn set_keep_awake_enabled(
        &self,
        enabled: bool,
    ) -> Result<RemoteControlStatus, RemoteError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        guard.persisted.keep_awake_enabled = enabled;
        self.store.save(&guard.persisted)?;
        expire_stale_pairing(&mut guard, now_unix_ms());
        Ok(build_status(&guard))
    }

    /// Starts an ephemeral in-memory pairing session (`remote_control_start_pairing`).
    pub fn start_pairing(&self, bridge_url: &str) -> Result<ActivePairingView, RemoteError> {
        let normalized_bridge = validate_bridge_url(bridge_url)?;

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
        )?;
        let expires_at_unix_ms = now_unix_ms().saturating_add(DEFAULT_PAIRING_TTL_MS);

        let ticket = PairingTicket {
            ticket_id,
            challenge,
            endpoint_id,
            pc_name,
            bridge_url: normalized_bridge,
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

    /// Validates a pairing request and registers the trusted Android device (`remote_control_pair_device`).
    pub fn pair_device(&self, input: PairDeviceInput) -> Result<PairedDeviceSummary, RemoteError> {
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

        let record = PairedDeviceRecord {
            device_id: device_id.clone(),
            device_name,
            paired_at_unix_ms: now,
            last_seen_unix_ms: now,
            challenge_hash_sha256: actual_challenge_hash,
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

        self.store.save(&guard.persisted)?;
        Ok(summary)
    }

    /// Revokes a paired Android device (`remote_control_revoke_device`).
    pub fn revoke_device(&self, device_id: &str) -> Result<RemoteControlStatus, RemoteError> {
        let target = device_id.trim();
        if target.is_empty() {
            return Err(RemoteError::invalid_request("device_id cannot be empty"));
        }

        let mut guard = self
            .state
            .lock()
            .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
        let before = guard.persisted.paired_devices.len();
        guard
            .persisted
            .paired_devices
            .retain(|dev| dev.device_id != target);
        if guard.persisted.paired_devices.len() == before {
            return Err(RemoteError::not_found(format!(
                "paired device `{target}` not found"
            )));
        }

        self.store.save(&guard.persisted)?;
        expire_stale_pairing(&mut guard, now_unix_ms());
        Ok(build_status(&guard))
    }

    /// Authenticates an incoming dispatch envelope and delegates to `handler`
    /// (`remote_control_dispatch_request`).
    pub fn dispatch_envelope(
        &self,
        envelope: RemoteDispatchEnvelope,
        handler: &dyn RemoteCommandHandler,
    ) -> Result<serde_json::Value, RemoteError> {
        if envelope.protocol_version != PROTOCOL_VERSION {
            return Err(RemoteError::invalid_request(format!(
                "unsupported remote protocol version: {}",
                envelope.protocol_version
            )));
        }
        if envelope.id.trim().is_empty() {
            return Err(RemoteError::invalid_request("envelope id cannot be empty"));
        }
        let device_id = envelope.device_id.trim().to_string();
        if device_id.is_empty() {
            return Err(RemoteError::invalid_request(
                "envelope deviceId cannot be empty",
            ));
        }

        let now = now_unix_ms();
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| RemoteError::internal("remote control state lock poisoned"))?;
            if !guard.persisted.host_enabled {
                return Err(RemoteError::unavailable("remote control host is disabled"));
            }

            let Some(device) = guard
                .persisted
                .paired_devices
                .iter_mut()
                .find(|dev| dev.device_id == device_id)
            else {
                return Err(RemoteError::unauthorized(
                    "Android device is not paired or has been revoked",
                ));
            };
            device.last_seen_unix_ms = now;
            self.store.save(&guard.persisted)?;
        }

        handler.handle(&device_id, envelope.request)
    }
}

fn expire_stale_pairing(state: &mut RuntimeState, now: u64) {
    if let Some(ticket) = state.active_pairing.as_ref()
        && now >= ticket.expires_at_unix_ms
    {
        state.active_pairing = None;
    }
}

fn build_status(state: &RuntimeState) -> RemoteControlStatus {
    let status_state = if !state.persisted.host_enabled {
        "disabled"
    } else if state.active_pairing.is_some() {
        "pairing"
    } else {
        "ready"
    };

    RemoteControlStatus {
        host_enabled: state.persisted.host_enabled,
        state: status_state.to_string(),
        pc_name: state.persisted.pc_name.clone(),
        keep_awake_enabled: state.persisted.keep_awake_enabled,
        endpoint_id: state.persisted.endpoint_id.clone(),
        paired_devices: state
            .persisted
            .paired_devices
            .iter()
            .map(PairedDeviceRecord::summary)
            .collect(),
        active_pairing: state.active_pairing.clone(),
        capabilities: RemoteCapabilities::default(),
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
