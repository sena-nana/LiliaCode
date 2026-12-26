use std::fmt;
use std::sync::Arc;

use lilia_contracts::{ProductError, REMOTE_PAIRING_FINGERPRINT_PARAM};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::manager::RemoteControlManager;

/// Current Lilia remote-control wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// URI scheme emitted for PC-to-Android pairing links.
pub const PAIRING_URI_SCHEME: &str = "lilia-remote";

/// URI host expected by Android `PairingUriParser`.
pub const PAIRING_URI_HOST: &str = "pair";

/// Default display name for a PC remote host when no custom name is configured.
pub const DEFAULT_PC_NAME: &str = "Lilia PC";

/// Default LAN/service HTTP port used by the remote bridge and local service daemon.
pub const DEFAULT_REMOTE_PORT: u16 = 41478;

/// Returns [`DEFAULT_REMOTE_PORT`] for `#[serde(default = ...)]`.
pub const fn default_remote_port() -> u16 {
    DEFAULT_REMOTE_PORT
}

/// Default pairing ticket lifetime (10 minutes).
pub const DEFAULT_PAIRING_TTL_MS: u64 = 600_000;

/// Default replay window accepted for HMAC-signed remote requests (5 minutes).
pub const DEFAULT_REPLAY_WINDOW_MS: u64 = 300_000;

/// Default heartbeat interval for SSE `/events` keep-alive frames (15 seconds).
pub const DEFAULT_SSE_HEARTBEAT_MS: u64 = 15_000;

/// Lowercase HTTP header names for remote bridge authentication and SSE resume.
pub const HEADER_AUTHORIZATION: &str = "authorization";
pub const HEADER_TIMESTAMP: &str = "x-lilia-timestamp";
pub const HEADER_SIGNATURE: &str = "x-lilia-signature";
pub const HEADER_DEVICE_ID: &str = "x-lilia-device-id";
pub const HEADER_LAST_EVENT_ID: &str = "last-event-id";

/// Contract command identifiers matching `remote-control-command-contract.json`.
pub const CMD_STATUS: &str = "remote_control_status";
pub const CMD_SET_HOST_ENABLED: &str = "remote_control_set_host_enabled";
pub const CMD_SET_PC_NAME: &str = "remote_control_set_pc_name";
pub const CMD_SET_KEEP_AWAKE_ENABLED: &str = "remote_control_set_keep_awake_enabled";
pub const CMD_START_PAIRING: &str = "remote_control_start_pairing";
pub const CMD_CANCEL_PAIRING: &str = "remote_control_cancel_pairing";
pub const CMD_REVOKE_DEVICE: &str = "remote_control_revoke_device";
pub const CMD_PAIR_DEVICE: &str = "remote_control_pair_device";
pub const CMD_DISPATCH_REQUEST: &str = "remote_control_dispatch_request";

/// Structured error returned by remote-control commands and the HTTP bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct RemoteError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl RemoteError {
    /// Creates a structured remote error.
    pub fn new(code: impl Into<String>, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable,
        }
    }

    /// Creates a non-retryable `invalidRequest` error.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new("invalidRequest", message, false)
    }

    /// Creates a non-retryable `unauthorized` error (HTTP 401).
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new("unauthorized", message, false)
    }

    /// Creates a non-retryable `forbidden` error (HTTP 403, e.g. revoked device).
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new("forbidden", message, false)
    }

    /// Creates an `unavailable` error (e.g. when the PC host is disabled).
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new("unavailable", message, false)
    }

    /// Creates a retryable `rateLimited` error (HTTP 429 Too Many Requests).
    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new("rateLimited", message, true)
    }

    /// Creates an `upgradeRequired` error (HTTP 426, plaintext request where TLS is mandatory).
    pub fn upgrade_required(message: impl Into<String>) -> Self {
        Self::new("upgradeRequired", message, false)
    }

    /// Creates a `notFound` error.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("notFound", message, false)
    }

    /// Creates an `internal` error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal", message, false)
    }

    /// Wraps this error into the wire `{ "ok": false, "error": { ... } }` envelope.
    pub fn into_envelope(self) -> RemoteErrorEnvelope {
        RemoteErrorEnvelope {
            ok: false,
            error: self,
        }
    }

    /// Serializes this error as `{ "ok": false, "error": { "code", "message", "retryable" } }`.
    pub fn to_error_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": false,
            "error": self,
        })
    }
}

impl From<RemoteError> for ProductError {
    fn from(err: RemoteError) -> Self {
        match err.code.as_str() {
            "invalidRequest" => Self::InvalidInput {
                field: "remote".to_string(),
                message: err.message,
            },
            "unauthorized" | "forbidden" | "upgradeRequired" => Self::PermissionDenied {
                message: err.message,
            },
            "notFound" => Self::NotFound {
                entity: "remote_device".to_string(),
                id: err.message,
            },
            "unavailable" => Self::Unavailable {
                message: err.message,
            },
            _ => Self::InvalidState {
                message: err.message,
            },
        }
    }
}

/// Wire error envelope matching Android `RemoteEnvelopeAdapter`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteErrorEnvelope {
    pub ok: bool,
    pub error: RemoteError,
}

/// Capability flags advertised to paired Android clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCapabilities {
    pub supports_task_inbox: bool,
    pub supports_timeline_subscription: bool,
    pub supports_timeline_pagination: bool,
    pub supports_chat_send: bool,
    pub supports_interaction_response: bool,
    pub supports_interrupt: bool,
    pub supports_agent_wire: bool,
    pub supports_session_fork: bool,
    pub supports_process_session: bool,
    #[serde(default = "default_true")]
    pub supports_sse_events: bool,
    /// Messages keep the id that the phone gives them, so it can tell which ones arrived.
    #[serde(default)]
    pub supports_message_ids: bool,
}

fn default_true() -> bool {
    true
}

impl Default for RemoteCapabilities {
    fn default() -> Self {
        Self {
            supports_task_inbox: true,
            supports_timeline_subscription: true,
            supports_timeline_pagination: true,
            supports_chat_send: true,
            supports_interaction_response: true,
            supports_interrupt: true,
            supports_agent_wire: true,
            supports_session_fork: false,
            supports_process_session: false,
            supports_sse_events: true,
            supports_message_ids: true,
        }
    }
}

/// Persisted record for a trusted paired Android device (stores SHA-256 hashes and derived
/// 32-byte HMAC signing key hex only; never plaintext device tokens).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceRecord {
    pub device_id: String,
    pub device_name: String,
    pub paired_at_unix_ms: u64,
    pub last_seen_unix_ms: u64,
    pub challenge_hash_sha256: String,
    #[serde(default)]
    pub token_hash_sha256: String,
    #[serde(default)]
    pub hmac_key_hex: String,
}

impl PairedDeviceRecord {
    /// Projects this persisted record into a public summary without credential hashes.
    pub fn summary(&self) -> PairedDeviceSummary {
        PairedDeviceSummary {
            device_id: self.device_id.clone(),
            device_name: self.device_name.clone(),
            paired_at_unix_ms: self.paired_at_unix_ms,
            last_seen_unix_ms: self.last_seen_unix_ms,
        }
    }
}

impl fmt::Debug for PairedDeviceRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedDeviceRecord")
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("paired_at_unix_ms", &self.paired_at_unix_ms)
            .field("last_seen_unix_ms", &self.last_seen_unix_ms)
            .field("challenge_hash_sha256", &"<redacted>")
            .field("token_hash_sha256", &"<redacted>")
            .field("hmac_key_hex", &"<redacted>")
            .finish()
    }
}

/// Public summary of a paired device returned by status and `/pair`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDeviceSummary {
    pub device_id: String,
    pub device_name: String,
    pub paired_at_unix_ms: u64,
    pub last_seen_unix_ms: u64,
}

/// One-time credential grant returned on successful pairing (`POST /pair`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDeviceGrant {
    pub device: PairedDeviceSummary,
    pub auth_token: String,
}

impl fmt::Debug for PairedDeviceGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedDeviceGrant")
            .field("device", &self.device)
            .field("auth_token", &"<redacted>")
            .finish()
    }
}

/// Extracted authentication headers for `/dispatch` and `/events` requests.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RemoteAuthHeaders {
    pub bearer_token: Option<String>,
    pub timestamp_ms: Option<String>,
    pub signature: Option<String>,
    pub device_id: Option<String>,
}

impl fmt::Debug for RemoteAuthHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteAuthHeaders")
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("timestamp_ms", &self.timestamp_ms)
            .field("signature", &self.signature.as_ref().map(|_| "<redacted>"))
            .field("device_id", &self.device_id)
            .finish()
    }
}

/// Live event broadcast over the `GET /events` Server-Sent Events endpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBridgeEvent {
    pub id: u64,
    pub event_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "taskId")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub timestamp_unix_ms: u64,
    pub payload: serde_json::Value,
}

/// OS keep-awake controller hook attached to [`RemoteControlManager`].
pub trait KeepAwakeBackend: Send + Sync + fmt::Debug {
    fn set_awake(&self, active: bool) -> Result<(), RemoteError>;
}

/// Ephemeral in-memory pairing ticket held only while a pairing window is active.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingTicket {
    pub ticket_id: String,
    pub challenge: String,
    pub endpoint_id: String,
    pub pc_name: String,
    pub bridge_url: String,
    /// SHA-256 of the bridge certificate the client must pin; absent for plaintext URLs and for
    /// TLS terminated by an external proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_fingerprint: Option<String>,
    pub pairing_uri: String,
    pub expires_at_unix_ms: u64,
}

impl fmt::Debug for PairingTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingTicket")
            .field("ticket_id", &self.ticket_id)
            .field("challenge", &"<redacted>")
            .field("endpoint_id", &self.endpoint_id)
            .field("pc_name", &self.pc_name)
            .field("bridge_url", &self.bridge_url)
            .field("certificate_fingerprint", &self.certificate_fingerprint)
            .field("pairing_uri", &"<redacted>")
            .field("expires_at_unix_ms", &self.expires_at_unix_ms)
            .finish()
    }
}

/// Public view of an active pairing session for local PC host UI.
pub type ActivePairingView = PairingTicket;

/// Authoritative remote-control host status returned to local PC callers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteControlStatus {
    pub host_enabled: bool,
    pub state: String,
    pub pc_name: String,
    pub keep_awake_enabled: bool,
    #[serde(default)]
    pub require_hmac: bool,
    #[serde(default = "default_remote_port")]
    pub configured_port: u16,
    pub endpoint_id: String,
    pub paired_devices: Vec<PairedDeviceSummary>,
    pub active_pairing: Option<ActivePairingView>,
    pub capabilities: RemoteCapabilities,
}

/// Minimal public bridge status returned on unauthenticated `GET /status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgePublicStatus {
    pub host_enabled: bool,
    pub state: String,
    pub pc_name: String,
    pub capabilities: RemoteCapabilities,
}

impl From<&RemoteControlStatus> for BridgePublicStatus {
    fn from(status: &RemoteControlStatus) -> Self {
        Self {
            host_enabled: status.host_enabled,
            state: status.state.clone(),
            pc_name: status.pc_name.clone(),
            capabilities: status.capabilities.clone(),
        }
    }
}

/// Android endpoint descriptor submitted inside `POST /pair`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidEndpoint {
    pub endpoint_id: String,
    #[serde(default)]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub direct_addresses: Vec<String>,
}

/// Pairing payload submitted by Android `POST /pair`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairDeviceInput {
    pub ticket_id: String,
    pub challenge: String,
    pub device_name: String,
    pub protocol_version: u32,
    pub android_endpoint: AndroidEndpoint,
}

impl PairDeviceInput {
    /// Returns the stable Android endpoint identifier used as the paired device ID.
    pub fn device_id(&self) -> &str {
        &self.android_endpoint.endpoint_id
    }
}

impl fmt::Debug for PairDeviceInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairDeviceInput")
            .field("ticket_id", &self.ticket_id)
            .field("challenge", &"<redacted>")
            .field("device_name", &self.device_name)
            .field("protocol_version", &self.protocol_version)
            .field("android_endpoint", &self.android_endpoint)
            .finish()
    }
}

/// Authenticated command envelope submitted by Android `POST /dispatch`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDispatchEnvelope {
    pub id: String,
    pub protocol_version: u32,
    pub sent_at: u64,
    pub device_id: String,
    pub request: serde_json::Value,
}

/// Transport-agnostic seam for executing authenticated remote requests.
///
/// Reserving this trait keeps `RemoteControlManager` and HTTP bridge transport
/// decoupled from future `mutsuki-link` or runtime dispatch implementations.
pub trait RemoteCommandHandler: Send + Sync {
    /// Handles a validated request payload on behalf of an authenticated `device_id`.
    fn handle(
        &self,
        device_id: &str,
        request: serde_json::Value,
    ) -> Result<serde_json::Value, RemoteError>;

    /// Optional lifecycle hook invoked when this handler is attached to a live remote bridge,
    /// allowing the handler to publish live SSE events via `manager.publish_event(...)`.
    fn on_bridge_attached(&self, _manager: &Arc<RemoteControlManager>) {}
}

impl<F> RemoteCommandHandler for F
where
    F: Fn(&str, serde_json::Value) -> Result<serde_json::Value, RemoteError> + Send + Sync,
{
    fn handle(
        &self,
        device_id: &str,
        request: serde_json::Value,
    ) -> Result<serde_json::Value, RemoteError> {
        self(device_id, request)
    }
}

/// Validates and canonicalizes a bridge base URL according to `PairingUriParser.kt`.
///
/// Requires `http` or `https`, non-empty host, explicit port, no userinfo,
/// empty or `/` path, and no query or fragment.
pub fn validate_bridge_url(bridge_url: &str) -> Result<String, RemoteError> {
    let trimmed = bridge_url.trim();
    if trimmed.is_empty() {
        return Err(RemoteError::invalid_request("bridge_url cannot be empty"));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|err| RemoteError::invalid_request(format!("invalid bridge_url: {err}")))?;

    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(RemoteError::invalid_request(
            "bridge_url must use http or https",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RemoteError::invalid_request(
            "bridge_url must not include userinfo",
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| RemoteError::invalid_request("bridge_url is missing host"))?;
    let port = parsed
        .port()
        .filter(|&p| p > 0)
        .ok_or_else(|| RemoteError::invalid_request("bridge_url is missing explicit port"))?;

    let path = parsed.path();
    if !path.is_empty() && path != "/" {
        return Err(RemoteError::invalid_request(
            "bridge_url must not include a path",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(RemoteError::invalid_request(
            "bridge_url must not include query or fragment",
        ));
    }

    Ok(format!("{scheme}://{host}:{port}"))
}

/// Builds a `lilia-remote://pair?v=1&...` URI matching `PairingUriParser.kt`.
///
/// `certificate_fingerprint` is only meaningful for `https` bridge URLs.
pub fn build_pairing_uri(
    ticket_id: &str,
    challenge: &str,
    endpoint_id: &str,
    pc_name: &str,
    bridge_url: &str,
    certificate_fingerprint: Option<&str>,
) -> Result<String, RemoteError> {
    let ticket = ticket_id.trim();
    let challenge = challenge.trim();
    let endpoint = endpoint_id.trim();
    let name = pc_name.trim();
    if ticket.is_empty() {
        return Err(RemoteError::invalid_request("ticket_id cannot be empty"));
    }
    if challenge.is_empty() {
        return Err(RemoteError::invalid_request("challenge cannot be empty"));
    }
    if endpoint.is_empty() {
        return Err(RemoteError::invalid_request("endpoint_id cannot be empty"));
    }
    let normalized_bridge = validate_bridge_url(bridge_url)?;
    let display_name = if name.is_empty() {
        DEFAULT_PC_NAME
    } else {
        name
    };

    let mut uri = Url::parse(&format!("{PAIRING_URI_SCHEME}://{PAIRING_URI_HOST}"))
        .map_err(|err| RemoteError::internal(format!("failed to construct pairing uri: {err}")))?;
    uri.query_pairs_mut()
        .append_pair("v", &PROTOCOL_VERSION.to_string())
        .append_pair("ticket", ticket)
        .append_pair("challenge", challenge)
        .append_pair("endpoint", endpoint)
        .append_pair("name", display_name)
        .append_pair("bridge", &normalized_bridge);
    if let Some(fingerprint) = certificate_fingerprint {
        uri.query_pairs_mut()
            .append_pair(REMOTE_PAIRING_FINGERPRINT_PARAM, fingerprint);
    }

    Ok(uri.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_events_keep_the_json_installed_phones_read() {
        let sent = serde_json::json!({
            "id": 7,
            "eventType": "task.updated",
            "taskId": "task-1",
            "sessionId": "session-1",
            "timestampUnixMs": 1,
            "payload": { "status": "running" }
        });

        let event: RemoteBridgeEvent = serde_json::from_value(sent.clone()).unwrap();

        assert_eq!(event.conversation_id.as_deref(), Some("task-1"));
        assert_eq!(event.session_id.as_deref(), Some("session-1"));
        assert_eq!(serde_json::to_value(event).unwrap(), sent);
    }
}
