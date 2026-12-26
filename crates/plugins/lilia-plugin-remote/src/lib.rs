pub mod bridge;
mod discovery;
pub mod manager;
pub mod protocol;
pub mod store;
mod tls;

pub use bridge::{
    DEFAULT_DISPATCH_RATE_LIMIT_PER_MIN, DEFAULT_PAIR_RATE_LIMIT_PER_MIN,
    DEFAULT_RATE_LIMIT_WINDOW, DEFAULT_SHUTDOWN_DRAIN_TIMEOUT, MAX_BODY_BYTES, RemoteBridgeConfig,
    RemoteBridgeHandle, SseFrame, advertised_bridge_url, detect_lan_ipv4, parse_sse_frame,
    parse_sse_stream_chunk, start_bridge, start_bridge_with_config,
};
pub use manager::RemoteControlManager;
pub use protocol::{
    ActivePairingView, AndroidEndpoint, BridgePublicStatus, CMD_CANCEL_PAIRING,
    CMD_DISPATCH_REQUEST, CMD_PAIR_DEVICE, CMD_REVOKE_DEVICE, CMD_SET_HOST_ENABLED,
    CMD_SET_KEEP_AWAKE_ENABLED, CMD_SET_PC_NAME, CMD_START_PAIRING, CMD_STATUS,
    DEFAULT_PAIRING_TTL_MS, DEFAULT_PC_NAME, DEFAULT_REMOTE_PORT, DEFAULT_REPLAY_WINDOW_MS,
    DEFAULT_SSE_HEARTBEAT_MS, default_remote_port,
    HEADER_AUTHORIZATION, HEADER_DEVICE_ID, HEADER_LAST_EVENT_ID, HEADER_SIGNATURE,
    HEADER_TIMESTAMP, KeepAwakeBackend, PAIRING_URI_HOST, PAIRING_URI_SCHEME, PROTOCOL_VERSION,
    PairDeviceInput, PairedDeviceGrant, PairedDeviceRecord, PairedDeviceSummary, PairingTicket,
    RemoteAuthHeaders, RemoteBridgeEvent, RemoteCapabilities, RemoteCommandHandler,
    RemoteControlStatus, RemoteDispatchEnvelope, RemoteError, RemoteErrorEnvelope,
    build_pairing_uri, validate_bridge_url,
};
pub use store::{
    PersistedRemoteState, RemoteStore, RevokedDeviceRecord, STATE_FILE_NAME,
    compute_hmac_sha256_hex, constant_time_eq, hash_sha256_hex, sign_remote_request,
};
pub use tls::{TLS_IDENTITY_FILE_NAME, certificate_fingerprint};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde_json::{Value, json};
    use tempfile::tempdir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;
    use url::Url;

    use super::*;

    struct EchoHandler;

    impl RemoteCommandHandler for EchoHandler {
        fn handle(&self, device_id: &str, request: Value) -> Result<Value, RemoteError> {
            let request_type = request
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            if request_type == "fail.internal" {
                return Err(RemoteError::internal("simulated handler error"));
            }
            Ok(json!({
                "type": request_type,
                "deviceId": device_id,
                "echo": request,
            }))
        }
    }

    #[derive(Debug, Default)]
    struct RecordingKeepAwake {
        active: AtomicBool,
        transitions: AtomicUsize,
    }

    impl KeepAwakeBackend for RecordingKeepAwake {
        fn set_awake(&self, active: bool) -> Result<(), RemoteError> {
            self.active.store(active, Ordering::SeqCst);
            self.transitions.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }

    async fn read_sse_frame(
        reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    ) -> std::io::Result<String> {
        let mut frame = String::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                break;
            }
            if line == "\n" || line == "\r\n" {
                if !frame.is_empty() {
                    break;
                }
                continue;
            }
            frame.push_str(&line);
        }
        Ok(frame)
    }

    #[test]
    fn pairing_uri_builder_and_bridge_url_validation() {
        let uri_str = build_pairing_uri(
            "ticket-1",
            "challenge-secret-1",
            "pc-endpoint-1",
            "Lilia Desktop",
            "http://192.168.1.5:41478/",
            None,
        )
        .expect("valid bridge URL should produce pairing URI");

        let parsed = Url::parse(&uri_str).expect("pairing URI should be valid URL");
        assert_eq!(parsed.scheme(), "lilia-remote");
        assert_eq!(parsed.host_str(), Some("pair"));
        let query: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(query.get("v").map(String::as_str), Some("1"));
        assert_eq!(query.get("ticket").map(String::as_str), Some("ticket-1"));
        assert_eq!(
            query.get("challenge").map(String::as_str),
            Some("challenge-secret-1")
        );
        assert_eq!(
            query.get("endpoint").map(String::as_str),
            Some("pc-endpoint-1")
        );
        assert_eq!(query.get("name").map(String::as_str), Some("Lilia Desktop"));
        assert_eq!(
            query.get("bridge").map(String::as_str),
            Some("http://192.168.1.5:41478")
        );

        assert!(validate_bridge_url("https://desk.local:8443").is_ok());

        for bad in [
            "",
            "file:///tmp/lilia",
            "ws://192.168.1.5:41478",
            "http://192.168.1.5",
            "http://192.168.1.5:41478/bridge",
            "http://192.168.1.5:41478?debug=1",
            "http://192.168.1.5:41478#frag",
            "http://user:pass@192.168.1.5:41478",
        ] {
            let err = validate_bridge_url(bad).expect_err(&format!("must reject `{bad}`"));
            assert_eq!(err.code, "invalidRequest");
        }
    }

    #[test]
    fn persistence_excludes_ephemeral_ticket_challenge_and_plaintext_token() {
        let dir = tempdir().expect("tempdir");
        let remote_dir = dir.path().join("remote");

        let manager = RemoteControlManager::open_in_dir(&remote_dir).expect("open manager");
        let initial = manager.status().expect("initial status");
        assert!(!initial.host_enabled);
        assert_eq!(initial.state, "disabled");
        assert!(initial.paired_devices.is_empty());

        let err = manager
            .start_pairing("http://127.0.0.1:41478")
            .expect_err("pairing must fail while host is disabled");
        assert_eq!(err.code, "unavailable");

        manager.set_host_enabled(true).expect("enable host");
        manager.set_pc_name("Workstation").expect("set pc name");
        manager
            .set_keep_awake_enabled(true)
            .expect("set keep awake");

        let ticket = manager
            .start_pairing("http://127.0.0.1:41478")
            .expect("start pairing");
        let status_while_pairing = manager.status().expect("status while pairing");
        assert_eq!(status_while_pairing.state, "pairing");
        assert!(status_while_pairing.active_pairing.is_some());

        // Redact secrets in Debug output.
        let debug_ticket = format!("{ticket:?}");
        assert!(!debug_ticket.contains(&ticket.challenge));
        assert!(!debug_ticket.contains(&ticket.pairing_uri));
        assert!(debug_ticket.contains("<redacted>"));

        let state_raw = fs::read_to_string(manager.state_path()).expect("read state.json");
        assert!(
            !state_raw.contains(&ticket.challenge),
            "plaintext challenge must never be persisted"
        );
        assert!(
            !state_raw.contains(&ticket.ticket_id),
            "ephemeral ticket must never be persisted"
        );

        drop(manager);
        let reopened = RemoteControlManager::open_in_dir(&remote_dir).expect("reopen manager");
        let reopened_status = reopened.status().expect("reopened status");
        assert!(reopened_status.host_enabled);
        assert_eq!(reopened_status.state, "ready");
        assert_eq!(reopened_status.pc_name, "Workstation");
        assert!(reopened_status.keep_awake_enabled);
        assert_eq!(reopened_status.endpoint_id, initial.endpoint_id);
        assert!(reopened_status.active_pairing.is_none());

        let ticket2 = reopened
            .start_pairing("http://127.0.0.1:41478")
            .expect("start pairing 2");
        let pair_input = PairDeviceInput {
            ticket_id: ticket2.ticket_id.clone(),
            challenge: ticket2.challenge.clone(),
            device_name: "Pixel 9".to_string(),
            protocol_version: PROTOCOL_VERSION,
            android_endpoint: AndroidEndpoint {
                endpoint_id: "android-endpoint-1".to_string(),
                relay_url: None,
                direct_addresses: Vec::new(),
            },
        };
        let debug_pair = format!("{pair_input:?}");
        assert!(!debug_pair.contains(&ticket2.challenge));

        let grant = reopened
            .pair_device_with_token(pair_input)
            .expect("pair device with token");
        assert_eq!(grant.device.device_id, "android-endpoint-1");
        assert_eq!(grant.device.device_name, "Pixel 9");
        assert!(grant.auth_token.starts_with("lilia_rt_"));
        assert!(!format!("{grant:?}").contains(&grant.auth_token));

        let persisted_after_pair =
            fs::read_to_string(reopened.state_path()).expect("read state.json after pair");
        assert!(!persisted_after_pair.contains(&ticket2.challenge));
        assert!(
            !persisted_after_pair.contains(&grant.auth_token),
            "plaintext auth_token must never be persisted"
        );
        assert!(persisted_after_pair.contains(&hash_sha256_hex(&ticket2.challenge)));
        assert!(persisted_after_pair.contains(&hash_sha256_hex(&grant.auth_token)));

        // Reopen manager and verify Bearer + HMAC-SHA256 still authenticates using only the stored hash!
        drop(reopened);
        let reopened_again =
            RemoteControlManager::open_in_dir(&remote_dir).expect("reopen after pair");
        let ts = now_ms();
        let body = br#"{"hello":"world"}"#;
        let auth = RemoteAuthHeaders {
            bearer_token: Some(grant.auth_token.clone()),
            timestamp_ms: Some(ts.to_string()),
            signature: Some(sign_remote_request(&grant.auth_token, ts, body)),
            device_id: Some("android-endpoint-1".to_string()),
        };
        let verified_device = reopened_again
            .authenticate_request(&auth, body, Some("android-endpoint-1"))
            .expect("Bearer + HMAC must succeed across restart");
        assert_eq!(verified_device, "android-endpoint-1");

        // Disabling host cancels any active pairing.
        let _ticket3 = reopened_again
            .start_pairing("http://127.0.0.1:41478")
            .expect("start pairing 3");
        let disabled = reopened_again
            .set_host_enabled(false)
            .expect("disable host");
        assert_eq!(disabled.state, "disabled");
        assert!(disabled.active_pairing.is_none());
    }

    #[test]
    fn keep_awake_backend_engages_only_when_host_and_keep_awake_enabled_and_releases_on_drop() {
        let dir = tempdir().expect("tempdir");
        let manager = RemoteControlManager::open_in_dir(dir.path().join("remote")).expect("open");
        let backend = Arc::new(RecordingKeepAwake::default());
        manager
            .set_keep_awake_backend(Some(backend.clone()))
            .expect("attach backend");
        assert!(!backend.active.load(Ordering::SeqCst));
        assert!(!manager.is_keep_awake_active());

        // Host disabled + keep_awake enabled -> still inactive.
        manager.set_keep_awake_enabled(true).expect("keep awake on");
        assert!(!backend.active.load(Ordering::SeqCst));
        assert!(!manager.is_keep_awake_active());

        // Enable host -> engages keep-awake.
        manager.set_host_enabled(true).expect("host on");
        assert!(backend.active.load(Ordering::SeqCst));
        assert!(manager.is_keep_awake_active());

        // Toggle keep_awake off -> releases keep-awake.
        manager
            .set_keep_awake_enabled(false)
            .expect("keep awake off");
        assert!(!backend.active.load(Ordering::SeqCst));
        assert!(!manager.is_keep_awake_active());

        // Re-enable keep_awake, then drop manager -> releases automatically on Drop!
        manager.set_keep_awake_enabled(true).expect("keep awake on");
        assert!(backend.active.load(Ordering::SeqCst));
        drop(manager);
        assert!(
            !backend.active.load(Ordering::SeqCst),
            "dropping RemoteControlManager must release keep-awake automatically"
        );
    }

    #[tokio::test]
    async fn loopback_http_bridge_auth_hmac_revocation_and_sse_end_to_end() {
        let dir = tempdir().expect("tempdir");
        let manager =
            Arc::new(RemoteControlManager::open_in_dir(dir.path().join("remote")).expect("open"));
        manager.set_host_enabled(true).expect("enable host");
        manager.set_pc_name("Desk").expect("set name");
        // Installs that predate mandatory signing keep accepting Bearer-only requests.
        manager
            .set_require_hmac(false)
            .expect("optional signatures");

        let handler: Arc<dyn RemoteCommandHandler> = Arc::new(EchoHandler);
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let handle = start_bridge_with_config(
            bind_addr,
            Arc::clone(&manager),
            handler,
            RemoteBridgeConfig {
                sse_heartbeat_interval: Duration::from_millis(80),
                ..RemoteBridgeConfig::default()
            },
        )
        .await
        .expect("start bridge");
        let base_url = handle.bridge_url();
        let client = reqwest::Client::new();

        // 1. GET /status while ready (must not leak activePairing).
        let status_res: Value = client
            .get(format!("{base_url}/status"))
            .send()
            .await
            .expect("GET /status")
            .json()
            .await
            .expect("parse status json");
        assert_eq!(status_res["ok"], json!(true));
        assert_eq!(status_res["status"]["hostEnabled"], json!(true));
        assert_eq!(status_res["status"]["state"], json!("ready"));
        assert_eq!(status_res["status"]["pcName"], json!("Desk"));
        assert_eq!(
            status_res["status"]["capabilities"]["supportsSseEvents"],
            json!(true)
        );
        assert_eq!(
            status_res["status"]["capabilities"]["supportsMessageIds"],
            json!(true)
        );
        assert!(status_res["status"].get("activePairing").is_none());

        // 2. Start pairing & reject wrong challenge on POST /pair.
        let ticket = manager.start_pairing(&base_url).expect("start pairing");
        let bad_pair_resp = client
            .post(format!("{base_url}/pair"))
            .json(&json!({
                "ticketId": ticket.ticket_id,
                "challenge": "wrong-challenge",
                "deviceName": "Pixel",
                "protocolVersion": 1,
                "androidEndpoint": {
                    "endpointId": "android-1",
                    "relayUrl": null,
                    "directAddresses": []
                }
            }))
            .send()
            .await
            .expect("POST /pair wrong challenge");
        assert_eq!(bad_pair_resp.status().as_u16(), 401);

        // 3. Succeed POST /pair and capture issued high-entropy authToken.
        let good_pair_resp = client
            .post(format!("{base_url}/pair"))
            .json(&json!({
                "ticketId": ticket.ticket_id,
                "challenge": ticket.challenge,
                "deviceName": "Pixel 9",
                "protocolVersion": 1,
                "androidEndpoint": {
                    "endpointId": "android-1",
                    "relayUrl": null,
                    "directAddresses": []
                }
            }))
            .send()
            .await
            .expect("POST /pair valid");
        assert_eq!(good_pair_resp.status().as_u16(), 200);
        let good_pair_json: Value = good_pair_resp.json().await.expect("good pair json");
        assert_eq!(good_pair_json["ok"], json!(true));
        assert_eq!(good_pair_json["device"]["deviceId"], json!("android-1"));
        let auth_token = good_pair_json["authToken"]
            .as_str()
            .expect("pair must return authToken")
            .to_string();
        assert!(auth_token.len() >= 64);

        let dispatch_body = serde_json::to_vec(&json!({
            "id": "req-1",
            "protocolVersion": 1,
            "sentAt": 1710000000000u64,
            "deviceId": "android-1",
            "request": { "type": "tasks.list", "limit": 80 }
        }))
        .unwrap();

        // 4. Unauthenticated POST /dispatch fails 401.
        let unauth_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("unauth dispatch");
        assert_eq!(unauth_resp.status().as_u16(), 401);
        let unauth_json: Value = unauth_resp.json().await.unwrap();
        assert_eq!(unauth_json["error"]["code"], json!("unauthorized"));

        // 5. Wrong Bearer token fails 401.
        let wrong_tok_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer wrong-token-value")
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("wrong token dispatch");
        assert_eq!(wrong_tok_resp.status().as_u16(), 401);

        // 6. Valid Bearer token succeeds 200.
        let bearer_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("bearer dispatch");
        assert_eq!(bearer_resp.status().as_u16(), 200);
        let bearer_json: Value = bearer_resp.json().await.unwrap();
        assert_eq!(bearer_json["ok"], json!(true));
        assert_eq!(bearer_json["payload"]["type"], json!("tasks.list"));
        assert_eq!(bearer_json["payload"]["deviceId"], json!("android-1"));

        // 7. Bearer + valid HMAC-SHA256 signature succeeds 200, and exact replay fails 401!
        let ts = now_ms();
        let sig = sign_remote_request(&auth_token, ts, &dispatch_body);
        let hmac_ok = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .header("X-Lilia-Timestamp", ts.to_string())
            .header("X-Lilia-Signature", &sig)
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("hmac dispatch");
        assert_eq!(hmac_ok.status().as_u16(), 200);

        let replay_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .header("X-Lilia-Timestamp", ts.to_string())
            .header("X-Lilia-Signature", &sig)
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("replayed hmac dispatch");
        assert_eq!(replay_resp.status().as_u16(), 401);

        // 8. Expired timestamp outside replay window fails 401; tampered body fails 401.
        let expired_ts = ts.saturating_sub(DEFAULT_REPLAY_WINDOW_MS + 60_000);
        let expired_sig = sign_remote_request(&auth_token, expired_ts, &dispatch_body);
        let expired_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .header("X-Lilia-Timestamp", expired_ts.to_string())
            .header("X-Lilia-Signature", expired_sig)
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("expired hmac dispatch");
        assert_eq!(expired_resp.status().as_u16(), 401);

        let ts2 = now_ms() + 1;
        let bad_sig = sign_remote_request(&auth_token, ts2, b"tampered");
        let tampered_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .header("X-Lilia-Timestamp", ts2.to_string())
            .header("X-Lilia-Signature", bad_sig)
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("tampered hmac dispatch");
        assert_eq!(tampered_resp.status().as_u16(), 401);

        // 9. Standalone HMAC-SHA256 (without Bearer header) succeeds 200.
        let ts3 = now_ms() + 2;
        let standalone_sig = sign_remote_request(&auth_token, ts3, &dispatch_body);
        let standalone_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("X-Lilia-Device-Id", "android-1")
            .header("X-Lilia-Timestamp", ts3.to_string())
            .header("X-Lilia-Signature", standalone_sig)
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("standalone hmac dispatch");
        assert_eq!(standalone_resp.status().as_u16(), 200);

        // 10. Unauthenticated GET /events fails 401.
        let unauth_sse = client
            .get(format!("{base_url}/events"))
            .send()
            .await
            .expect("unauth GET /events");
        assert_eq!(unauth_sse.status().as_u16(), 401);

        // 11. Authenticated GET /events streams connected + live events + heartbeat + clean revocation!
        let mut sse_stream = TcpStream::connect(handle.local_addr())
            .await
            .expect("connect sse tcp");
        let sse_req = format!(
            "GET /events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: text/event-stream\r\n\r\n",
            handle.local_addr(),
            auth_token
        );
        sse_stream
            .write_all(sse_req.as_bytes())
            .await
            .expect("write sse request");
        let (read_half, _write_half) = sse_stream.into_split();
        let mut sse_reader = BufReader::new(read_half);

        // Read HTTP response headers.
        let mut header_block = String::new();
        loop {
            let mut line = String::new();
            sse_reader.read_line(&mut line).await.expect("read header");
            if line == "\r\n" || line == "\n" || line.is_empty() {
                break;
            }
            header_block.push_str(&line);
        }
        assert!(header_block.starts_with("HTTP/1.1 200 OK"));
        assert!(
            header_block
                .to_ascii_lowercase()
                .contains("text/event-stream")
        );

        // First SSE frame is `event: connected`.
        let connected_frame =
            tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut sse_reader))
                .await
                .expect("connected timeout")
                .expect("connected read");
        assert!(connected_frame.contains("event: connected"));
        assert!(connected_frame.contains("android-1"));

        // Publish a live task event and verify SSE receives it in real time.
        let emitted = manager.publish_event(
            "task.updated",
            Some("task-42".to_string()),
            Some("sess-1".to_string()),
            json!({ "status": "running" }),
        );
        let live_frame =
            tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut sse_reader))
                .await
                .expect("live event timeout")
                .expect("live event read");
        assert!(live_frame.contains(&format!("id: {}", emitted.id)));
        assert!(live_frame.contains("event: task.updated"));
        assert!(live_frame.contains("task-42"));

        // Wait for heartbeat keep-alive frame.
        let heartbeat_frame =
            tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut sse_reader))
                .await
                .expect("heartbeat timeout")
                .expect("heartbeat read");
        assert!(
            heartbeat_frame.contains(": keep-alive"),
            "expected heartbeat keep-alive, got: {heartbeat_frame}"
        );

        // 12. Revoke device: active SSE receives `event: revoked` and closes, and subsequent
        //     /dispatch & /events return 403 Forbidden!
        manager.revoke_device("android-1").expect("revoke device");
        let mut saw_revoked = false;
        for _ in 0..4 {
            let frame =
                tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut sse_reader))
                    .await
                    .expect("revoked frame timeout")
                    .expect("revoked frame read");
            if frame.contains("event: revoked") {
                saw_revoked = true;
                break;
            }
        }
        assert!(saw_revoked, "active SSE stream must receive revoked event");

        let revoked_dispatch = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("revoked dispatch");
        assert_eq!(revoked_dispatch.status().as_u16(), 403);
        let revoked_json: Value = revoked_dispatch.json().await.unwrap();
        assert_eq!(revoked_json["ok"], json!(false));
        assert_eq!(revoked_json["error"]["code"], json!("forbidden"));

        let revoked_sse = client
            .get(format!("{base_url}/events"))
            .header("Authorization", format!("Bearer {auth_token}"))
            .send()
            .await
            .expect("revoked GET /events");
        assert_eq!(revoked_sse.status().as_u16(), 403);

        // 13. Re-pair, disable host, verify POST /dispatch returns 503 unavailable.
        let ticket2 = manager.start_pairing(&base_url).expect("start pairing 2");
        let repair_resp = client
            .post(format!("{base_url}/pair"))
            .json(&json!({
                "ticketId": ticket2.ticket_id,
                "challenge": ticket2.challenge,
                "deviceName": "Pixel 9",
                "protocolVersion": 1,
                "androidEndpoint": {
                    "endpointId": "android-1",
                    "relayUrl": null,
                    "directAddresses": []
                }
            }))
            .send()
            .await
            .expect("POST /pair 2");
        assert_eq!(repair_resp.status().as_u16(), 200);
        let repair_json: Value = repair_resp.json().await.unwrap();
        let new_token = repair_json["authToken"].as_str().unwrap().to_string();

        // Old revoked token must STILL be rejected with 403 even after re-pairing!
        let old_token_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("old revoked token dispatch");
        assert_eq!(old_token_resp.status().as_u16(), 403);

        manager.set_host_enabled(false).expect("disable host");
        let disabled_dispatch = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {new_token}"))
            .body(dispatch_body)
            .send()
            .await
            .expect("POST /dispatch host disabled");
        assert_eq!(disabled_dispatch.status().as_u16(), 503);
        let disabled_json: Value = disabled_dispatch.json().await.unwrap();
        assert_eq!(disabled_json["error"]["code"], json!("unavailable"));

        // 14. Enforce >1 MiB Content-Length rejection deterministically.
        {
            use tokio::io::AsyncReadExt;
            let mut raw = TcpStream::connect(handle.local_addr())
                .await
                .expect("connect raw tcp");
            let req = format!(
                "POST /dispatch HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                handle.local_addr(),
                MAX_BODY_BYTES + 1
            );
            raw.write_all(req.as_bytes()).await.expect("write header");
            let mut resp_bytes = Vec::new();
            raw.read_to_end(&mut resp_bytes)
                .await
                .expect("read 413 response");
            let resp_text = String::from_utf8_lossy(&resp_bytes);
            assert!(
                resp_text.starts_with("HTTP/1.1 413 Payload Too Large"),
                "expected 413 response, got: {resp_text}"
            );
        }

        handle.shutdown().await;
    }

    #[test]
    fn command_constants_match_contract_json() {
        let contract: Value = serde_json::from_str(include_str!(
            "../../../lilia-contracts/contracts/remote-control-command-contract.json"
        ))
        .expect("parse remote-control-command-contract.json");
        let cmds = &contract["commands"];
        assert_eq!(cmds["status"], CMD_STATUS);
        assert_eq!(cmds["setHostEnabled"], CMD_SET_HOST_ENABLED);
        assert_eq!(cmds["setPcName"], CMD_SET_PC_NAME);
        assert_eq!(cmds["setKeepAwakeEnabled"], CMD_SET_KEEP_AWAKE_ENABLED);
        assert_eq!(cmds["startPairing"], CMD_START_PAIRING);
        assert_eq!(cmds["cancelPairing"], CMD_CANCEL_PAIRING);
        assert_eq!(cmds["revokeDevice"], CMD_REVOKE_DEVICE);
        assert_eq!(cmds["pairDevice"], CMD_PAIR_DEVICE);
        assert_eq!(cmds["dispatchRequest"], CMD_DISPATCH_REQUEST);
    }

    #[test]
    fn standalone_hmac_and_require_hmac_persist_across_manager_reload() {
        let dir = tempdir().expect("tempdir");
        let remote_dir = dir.path().join("remote");

        let manager = RemoteControlManager::open_in_dir(&remote_dir).expect("open");
        assert!(manager.require_hmac(), "new installs require signatures");
        manager.set_host_enabled(true).expect("enable host");

        let ticket = manager
            .start_pairing("http://127.0.0.1:41478")
            .expect("start pairing");
        let grant = manager
            .pair_device_with_token(PairDeviceInput {
                ticket_id: ticket.ticket_id,
                challenge: ticket.challenge,
                device_name: "Pixel 9 Pro".to_string(),
                protocol_version: PROTOCOL_VERSION,
                android_endpoint: AndroidEndpoint {
                    endpoint_id: "android-hmac-persist".to_string(),
                    relay_url: None,
                    direct_addresses: Vec::new(),
                },
            })
            .expect("pair device");

        // Plaintext auth_token must still never be written to state.json.
        let persisted_raw = fs::read_to_string(manager.state_path()).expect("read state.json");
        assert!(!persisted_raw.contains(&grant.auth_token));

        // Reload manager from disk (simulating a full PC restart with empty ephemeral memory).
        drop(manager);
        let reloaded = RemoteControlManager::open_in_dir(&remote_dir).expect("reopen");
        assert!(reloaded.require_hmac());
        assert!(reloaded.status().expect("status").require_hmac);

        let body = br#"{"type":"tasks.list"}"#;

        // 1. Bearer-only request is rejected when require_hmac == true.
        let bearer_only = RemoteAuthHeaders {
            bearer_token: Some(grant.auth_token.clone()),
            timestamp_ms: None,
            signature: None,
            device_id: Some("android-hmac-persist".to_string()),
        };
        let err = reloaded
            .authenticate_request(&bearer_only, body, Some("android-hmac-persist"))
            .expect_err("Bearer-only must fail when require_hmac is true");
        assert_eq!(err.code, "unauthorized");

        // 2. Standalone HMAC (WITHOUT Bearer header) succeeds across PC restart!
        let ts = now_ms();
        let standalone_hmac = RemoteAuthHeaders {
            bearer_token: None,
            timestamp_ms: Some(ts.to_string()),
            signature: Some(sign_remote_request(&grant.auth_token, ts, body)),
            device_id: Some("android-hmac-persist".to_string()),
        };
        let verified = reloaded
            .authenticate_request(&standalone_hmac, body, Some("android-hmac-persist"))
            .expect("standalone HMAC must survive restart via persisted signing key");
        assert_eq!(verified, "android-hmac-persist");

        // 3. Bearer + HMAC also succeeds across restart.
        let ts2 = ts + 1;
        let bearer_hmac = RemoteAuthHeaders {
            bearer_token: Some(grant.auth_token.clone()),
            timestamp_ms: Some(ts2.to_string()),
            signature: Some(sign_remote_request(&grant.auth_token, ts2, body)),
            device_id: Some("android-hmac-persist".to_string()),
        };
        let verified2 = reloaded
            .authenticate_request(&bearer_hmac, body, Some("android-hmac-persist"))
            .expect("Bearer + HMAC must succeed");
        assert_eq!(verified2, "android-hmac-persist");

        // 4. Disabling require_hmac allows Bearer-only again.
        reloaded
            .set_require_hmac(false)
            .expect("disable require_hmac");
        assert!(!reloaded.require_hmac());
        let verified3 = reloaded
            .authenticate_request(&bearer_only, body, Some("android-hmac-persist"))
            .expect("Bearer-only allowed when require_hmac is false");
        assert_eq!(verified3, "android-hmac-persist");
    }

    #[tokio::test]
    async fn bridge_enforces_sliding_window_rate_limits_and_require_hmac() {
        let dir = tempdir().expect("tempdir");
        let manager =
            Arc::new(RemoteControlManager::open_in_dir(dir.path().join("remote")).expect("open"));
        manager.set_host_enabled(true).expect("enable host");

        let handler: Arc<dyn RemoteCommandHandler> = Arc::new(EchoHandler);
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let handle = start_bridge_with_config(
            bind_addr,
            Arc::clone(&manager),
            handler,
            RemoteBridgeConfig {
                sse_heartbeat_interval: Duration::from_millis(200),
                pair_rate_limit_per_window: 2,
                dispatch_rate_limit_per_window: 3,
                rate_limit_window: Duration::from_secs(60),
                ..RemoteBridgeConfig::default()
            },
        )
        .await
        .expect("start bridge");
        let base_url = handle.bridge_url();
        let client = reqwest::Client::new();

        // Pair once (consumes 1/2 /pair slots).
        let ticket = manager.start_pairing(&base_url).expect("start pairing");
        let pair_resp = client
            .post(format!("{base_url}/pair"))
            .json(&json!({
                "ticketId": ticket.ticket_id,
                "challenge": ticket.challenge,
                "deviceName": "Pixel 9",
                "protocolVersion": 1,
                "androidEndpoint": {
                    "endpointId": "android-rl-1",
                    "relayUrl": null,
                    "directAddresses": []
                }
            }))
            .send()
            .await
            .expect("pair 1");
        assert_eq!(pair_resp.status().as_u16(), 200);
        let pair_json: Value = pair_resp.json().await.expect("pair json");
        let auth_token = pair_json["authToken"].as_str().unwrap().to_string();

        // Second /pair attempt consumes 2/2 slots (400 no active pairing).
        let pair2 = client
            .post(format!("{base_url}/pair"))
            .json(&json!({
                "ticketId": "t",
                "challenge": "c",
                "deviceName": "Pixel",
                "protocolVersion": 1,
                "androidEndpoint": { "endpointId": "a" }
            }))
            .send()
            .await
            .expect("pair 2");
        assert_eq!(pair2.status().as_u16(), 400);

        // Third /pair attempt hits sliding-window rate limit -> HTTP 429 Too Many Requests!
        let pair3 = client
            .post(format!("{base_url}/pair"))
            .json(&json!({
                "ticketId": "t",
                "challenge": "c",
                "deviceName": "Pixel",
                "protocolVersion": 1,
                "androidEndpoint": { "endpointId": "a" }
            }))
            .send()
            .await
            .expect("pair 3");
        assert_eq!(pair3.status().as_u16(), 429);
        let pair3_json: Value = pair3.json().await.expect("pair3 json");
        assert_eq!(pair3_json["error"]["code"], json!("rateLimited"));
        assert_eq!(pair3_json["error"]["retryable"], json!(true));

        // Signatures are enforced by default over HTTP /dispatch; also test its rate limit (limit=3).
        let dispatch_body = serde_json::to_vec(&json!({
            "id": "req-rl",
            "protocolVersion": 1,
            "sentAt": 1710000000000u64,
            "deviceId": "android-rl-1",
            "request": { "type": "tasks.list" }
        }))
        .unwrap();

        // Dispatch #1: Bearer-only rejected with 401 when require_hmac == true.
        let d1 = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {auth_token}"))
            .body(dispatch_body.clone())
            .send()
            .await
            .expect("dispatch 1");
        assert_eq!(d1.status().as_u16(), 401);

        // Dispatch #2 and #3: HMAC-signed succeed with 200.
        let base_ts = now_ms();
        for offset in 0..2u64 {
            let ts = base_ts + offset;
            let sig = sign_remote_request(&auth_token, ts, &dispatch_body);
            let resp = client
                .post(format!("{base_url}/dispatch"))
                .header("Content-Type", "application/json")
                .header("X-Lilia-Device-Id", "android-rl-1")
                .header("X-Lilia-Timestamp", ts.to_string())
                .header("X-Lilia-Signature", sig)
                .body(dispatch_body.clone())
                .send()
                .await
                .expect("signed dispatch");
            assert_eq!(resp.status().as_u16(), 200);
        }

        // Dispatch #4: exceeds 3/window -> HTTP 429 Too Many Requests!
        let ts4 = base_ts + 10;
        let sig4 = sign_remote_request(&auth_token, ts4, &dispatch_body);
        let d4 = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("X-Lilia-Device-Id", "android-rl-1")
            .header("X-Lilia-Timestamp", ts4.to_string())
            .header("X-Lilia-Signature", sig4)
            .body(dispatch_body)
            .send()
            .await
            .expect("dispatch 4");
        assert_eq!(d4.status().as_u16(), 429);
        let d4_json: Value = d4.json().await.expect("d4 json");
        assert_eq!(d4_json["error"]["code"], json!("rateLimited"));

        handle.shutdown().await;
    }
}
