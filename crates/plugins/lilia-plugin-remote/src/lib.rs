pub mod bridge;
pub mod manager;
pub mod protocol;
pub mod store;

pub use bridge::{MAX_BODY_BYTES, RemoteBridgeHandle, start_bridge};
pub use manager::RemoteControlManager;
pub use protocol::{
    ActivePairingView, AndroidEndpoint, BridgePublicStatus, CMD_CANCEL_PAIRING,
    CMD_DISPATCH_REQUEST, CMD_PAIR_DEVICE, CMD_REVOKE_DEVICE, CMD_SET_HOST_ENABLED,
    CMD_SET_KEEP_AWAKE_ENABLED, CMD_SET_PC_NAME, CMD_START_PAIRING, CMD_STATUS,
    DEFAULT_PAIRING_TTL_MS, DEFAULT_PC_NAME, PAIRING_URI_HOST, PAIRING_URI_SCHEME,
    PROTOCOL_VERSION, PairDeviceInput, PairedDeviceRecord, PairedDeviceSummary, PairingTicket,
    RemoteCapabilities, RemoteCommandHandler, RemoteControlStatus, RemoteDispatchEnvelope,
    RemoteError, RemoteErrorEnvelope, build_pairing_uri, validate_bridge_url,
};
pub use store::{PersistedRemoteState, RemoteStore, STATE_FILE_NAME, hash_sha256_hex};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;

    use serde_json::{Value, json};
    use tempfile::tempdir;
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

    #[test]
    fn pairing_uri_builder_and_bridge_url_validation() {
        let uri_str = build_pairing_uri(
            "ticket-1",
            "challenge-secret-1",
            "pc-endpoint-1",
            "Lilia Desktop",
            "http://192.168.1.5:41478/",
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
    fn persistence_excludes_ephemeral_ticket_and_plaintext_challenge() {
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

        // Reopen without completing pairing: ephemeral pairing ticket must not survive restart.
        drop(manager);
        let reopened = RemoteControlManager::open_in_dir(&remote_dir).expect("reopen manager");
        let reopened_status = reopened.status().expect("reopened status");
        assert!(reopened_status.host_enabled);
        assert_eq!(reopened_status.state, "ready");
        assert_eq!(reopened_status.pc_name, "Workstation");
        assert!(reopened_status.keep_awake_enabled);
        assert_eq!(reopened_status.endpoint_id, initial.endpoint_id);
        assert!(reopened_status.active_pairing.is_none());

        // Start a fresh pairing session, complete pairing, and confirm only SHA-256 hash is persisted.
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

        let paired = reopened.pair_device(pair_input).expect("pair device");
        assert_eq!(paired.device_id, "android-endpoint-1");
        assert_eq!(paired.device_name, "Pixel 9");

        let persisted_after_pair =
            fs::read_to_string(reopened.state_path()).expect("read state.json after pair");
        assert!(!persisted_after_pair.contains(&ticket2.challenge));
        assert!(persisted_after_pair.contains(&hash_sha256_hex(&ticket2.challenge)));

        // Disabling host cancels any active pairing.
        let _ticket3 = reopened
            .start_pairing("http://127.0.0.1:41478")
            .expect("start pairing 3");
        let disabled = reopened.set_host_enabled(false).expect("disable host");
        assert_eq!(disabled.state, "disabled");
        assert!(disabled.active_pairing.is_none());

        drop(reopened);
        let reopened_again =
            RemoteControlManager::open_in_dir(&remote_dir).expect("reopen after pair");
        let final_status = reopened_again.status().expect("final status");
        assert_eq!(final_status.paired_devices.len(), 1);
        assert_eq!(
            final_status.paired_devices[0].device_id,
            "android-endpoint-1"
        );
    }

    #[tokio::test]
    async fn loopback_http_bridge_end_to_end() {
        let dir = tempdir().expect("tempdir");
        let manager =
            Arc::new(RemoteControlManager::open_in_dir(dir.path().join("remote")).expect("open"));
        manager.set_host_enabled(true).expect("enable host");
        manager.set_pc_name("Desk").expect("set name");

        let handler: Arc<dyn RemoteCommandHandler> = Arc::new(EchoHandler);
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let handle = start_bridge(bind_addr, Arc::clone(&manager), handler)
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
            status_res["status"]["capabilities"]["supportsTaskInbox"],
            json!(true)
        );
        assert!(status_res["status"].get("activePairing").is_none());

        // 2. Start pairing, verify /status transitions to "pairing".
        let ticket = manager.start_pairing(&base_url).expect("start pairing");
        let pairing_status: Value = client
            .get(format!("{base_url}/status"))
            .send()
            .await
            .expect("GET /status pairing")
            .json()
            .await
            .expect("parse pairing status");
        assert_eq!(pairing_status["status"]["state"], json!("pairing"));

        // 3. Reject bad challenge on POST /pair.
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
        let bad_pair_json: Value = bad_pair_resp.json().await.expect("bad pair json");
        assert_eq!(bad_pair_json["ok"], json!(false));
        assert_eq!(bad_pair_json["error"]["code"], json!("unauthorized"));

        // 4. Succeed POST /pair with matching ticket + challenge.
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

        // 5. Authenticated POST /dispatch succeeds.
        let dispatch_resp = client
            .post(format!("{base_url}/dispatch"))
            .json(&json!({
                "id": "req-1",
                "protocolVersion": 1,
                "sentAt": 1710000000000u64,
                "deviceId": "android-1",
                "request": { "type": "tasks.list", "limit": 80 }
            }))
            .send()
            .await
            .expect("POST /dispatch valid");
        assert_eq!(dispatch_resp.status().as_u16(), 200);
        let dispatch_json: Value = dispatch_resp.json().await.expect("dispatch json");
        assert_eq!(dispatch_json["ok"], json!(true));
        assert_eq!(dispatch_json["payload"]["type"], json!("tasks.list"));
        assert_eq!(dispatch_json["payload"]["deviceId"], json!("android-1"));

        // 6. Unknown device POST /dispatch is rejected with unauthorized.
        let unknown_resp = client
            .post(format!("{base_url}/dispatch"))
            .json(&json!({
                "id": "req-2",
                "protocolVersion": 1,
                "sentAt": 1710000000001u64,
                "deviceId": "unknown-device",
                "request": { "type": "tasks.list" }
            }))
            .send()
            .await
            .expect("POST /dispatch unknown");
        assert_eq!(unknown_resp.status().as_u16(), 401);
        let unknown_json: Value = unknown_resp.json().await.expect("unknown json");
        assert_eq!(unknown_json["ok"], json!(false));
        assert_eq!(unknown_json["error"]["code"], json!("unauthorized"));

        // 7. Revoked device POST /dispatch is rejected with unauthorized.
        manager.revoke_device("android-1").expect("revoke device");
        let revoked_resp = client
            .post(format!("{base_url}/dispatch"))
            .json(&json!({
                "id": "req-3",
                "protocolVersion": 1,
                "sentAt": 1710000000002u64,
                "deviceId": "android-1",
                "request": { "type": "tasks.list" }
            }))
            .send()
            .await
            .expect("POST /dispatch revoked");
        assert_eq!(revoked_resp.status().as_u16(), 401);
        let revoked_json: Value = revoked_resp.json().await.expect("revoked json");
        assert_eq!(revoked_json["ok"], json!(false));
        assert_eq!(revoked_json["error"]["code"], json!("unauthorized"));

        // 8. Re-pair, disable host, verify POST /dispatch is rejected with unavailable.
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

        manager.set_host_enabled(false).expect("disable host");
        let disabled_dispatch = client
            .post(format!("{base_url}/dispatch"))
            .json(&json!({
                "id": "req-4",
                "protocolVersion": 1,
                "sentAt": 1710000000003u64,
                "deviceId": "android-1",
                "request": { "type": "tasks.list" }
            }))
            .send()
            .await
            .expect("POST /dispatch host disabled");
        assert_eq!(disabled_dispatch.status().as_u16(), 503);
        let disabled_json: Value = disabled_dispatch.json().await.expect("disabled json");
        assert_eq!(disabled_json["ok"], json!(false));
        assert_eq!(disabled_json["error"]["code"], json!("unavailable"));

        // 9. Enforce >1 MiB Content-Length rejection deterministically.
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut raw = tokio::net::TcpStream::connect(handle.local_addr())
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
            let (_, json_part) = resp_text
                .split_once("\r\n\r\n")
                .expect("http response separator");
            let oversized_json: Value = serde_json::from_str(json_part).expect("oversized json");
            assert_eq!(oversized_json["ok"], json!(false));
            assert_eq!(oversized_json["error"]["code"], json!("invalidRequest"));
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
}
