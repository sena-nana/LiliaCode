//! Drives a LAN-bound bridge the way the Android client does: pinned TLS, signed requests and
//! DNS-SD discovery.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lilia_plugin_remote::{
    RemoteBridgeHandle, RemoteCommandHandler, RemoteControlManager, RemoteError, STATE_FILE_NAME,
    certificate_fingerprint, detect_lan_ipv4, sign_remote_request, start_bridge,
};
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{CryptoProvider, aws_lc_rs, verify_tls13_signature};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};
use url::Url;

#[derive(Debug)]
struct PinnedCertificate {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if certificate_fingerprint(end_entity) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not offered".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

async fn connect_pinned(
    addr: SocketAddr,
    fingerprint: &str,
) -> std::io::Result<TlsStream<TcpStream>> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCertificate {
            fingerprint: fingerprint.to_owned(),
            provider,
        }))
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
        .connect(
            ServerName::IpAddress(addr.ip().into()),
            TcpStream::connect(addr).await?,
        )
        .await
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    method: &str,
    path: &str,
    headers: &str,
    body: &[u8],
) -> (u16, Value) {
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: pc\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.expect("send head");
    stream.write_all(body).await.expect("send body");
    stream.flush().await.expect("flush");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("complete response");
    let status = response[9..12].parse().expect("status code");
    let body = response.split_once("\r\n\r\n").expect("response body").1;
    (status, serde_json::from_str(body).expect("JSON response"))
}

fn echo(device_id: &str, request: Value) -> Result<Value, RemoteError> {
    Ok(json!({ "deviceId": device_id, "echo": request }))
}

async fn start(manager: &Arc<RemoteControlManager>, bind: Ipv4Addr) -> RemoteBridgeHandle {
    let handler: Arc<dyn RemoteCommandHandler> = Arc::new(echo);
    start_bridge(
        SocketAddr::new(IpAddr::V4(bind), 0),
        Arc::clone(manager),
        handler,
    )
    .await
    .expect("start bridge")
}

fn open_enabled(dir: &Path) -> Arc<RemoteControlManager> {
    let manager = Arc::new(RemoteControlManager::open_in_dir(dir).expect("open manager"));
    manager.set_host_enabled(true).expect("enable host");
    manager
}

fn lan_addr(bridge: &RemoteBridgeHandle) -> SocketAddr {
    let ip = detect_lan_ipv4().expect("a non-loopback IPv4 address");
    SocketAddr::new(IpAddr::V4(ip), bridge.local_addr().port())
}

fn pairing_query(uri: &str) -> HashMap<String, String> {
    Url::parse(uri)
        .expect("pairing URI")
        .query_pairs()
        .into_owned()
        .collect()
}

fn pair_body(link: &HashMap<String, String>, device: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "ticketId": link["ticket"],
        "challenge": link["challenge"],
        "deviceName": "Pixel",
        "protocolVersion": 1,
        "androidEndpoint": { "endpointId": device },
    }))
    .expect("pair body")
}

fn dispatch_body(device: &str) -> Vec<u8> {
    dispatch_body_with_id(device, "request-1")
}

/// Two requests of one device within a millisecond differ only by their id.
fn dispatch_body_with_id(device: &str, id: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "id": id,
        "protocolVersion": 1,
        "sentAt": 1,
        "deviceId": device,
        "request": { "type": "tasks.list" },
    }))
    .expect("dispatch body")
}

fn signed_headers(token: &str, body: &[u8]) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    format!(
        "Authorization: Bearer {token}\r\nX-Lilia-Timestamp: {now}\r\nX-Lilia-Signature: {}\r\n",
        sign_remote_request(token, now, body)
    )
}

/// A body nested far beyond the depth a JSON parser may follow.
fn too_deep_body(device: &str, layers: usize) -> Vec<u8> {
    let mut request = String::from("1");
    for _ in 0..layers {
        let text = format!("{}{request}{}", "[".repeat(120), "]".repeat(120));
        let text = text.replace('\\', "\\u005c").replace('"', "\\u0022");
        request = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    format!(
        r#"{{"id":"1","protocolVersion":1,"sentAt":1,"deviceId":"{device}","request":{request}}}"#
    )
    .into_bytes()
}

#[tokio::test]
async fn a_body_nested_too_deep_is_refused_and_the_bridge_goes_on() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = open_enabled(dir.path());
    let bridge = start(&manager, Ipv4Addr::UNSPECIFIED).await;
    let addr = lan_addr(&bridge);
    let ticket = manager
        .start_pairing(&bridge.bridge_url())
        .expect("start pairing");
    let link = pairing_query(&ticket.pairing_uri);
    let send = async |path, headers: String, body: Vec<u8>| {
        let stream = connect_pinned(addr, &link["fp"]).await.expect("pinned TLS");
        exchange(stream, "POST", path, &headers, &body).await
    };

    let deep = too_deep_body("phone", 100);
    let (status, reply) = send("/dispatch", String::new(), deep.clone()).await;
    assert_eq!(status, 401, "{reply}");
    let unknown = String::from("Authorization: Bearer unknown\r\n");
    let (status, reply) = send("/dispatch", unknown.clone(), deep.clone()).await;
    assert_eq!(status, 401, "{reply}");
    // Whoever has not logged in learns nothing about the body, not even that it is no JSON.
    let (status, reply) = send("/dispatch", unknown, b"no JSON".to_vec()).await;
    assert_eq!(status, 401, "{reply}");
    // `/pair` takes far smaller bodies.
    let (status, reply) = send("/pair", String::new(), too_deep_body("phone", 20)).await;
    assert_eq!(status, 400, "{reply}");

    let (status, paired) = send("/pair", String::new(), pair_body(&link, "phone")).await;
    assert_eq!(status, 200, "{paired}");
    let token = paired["authToken"].as_str().expect("token");
    let (status, reply) = send("/dispatch", signed_headers(token, &deep), deep).await;
    assert_eq!(status, 400, "{reply}");

    let other = dispatch_body("other");
    let (status, reply) = send("/dispatch", signed_headers(token, &other), other).await;
    assert_eq!(status, 403, "{reply}");
    let body = dispatch_body("phone");
    let (status, reply) = send("/dispatch", signed_headers(token, &body), body).await;
    assert_eq!(status, 200, "{reply}");
}

#[tokio::test]
async fn a_refused_request_is_answered_without_its_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = open_enabled(dir.path());
    let bridge = start(&manager, Ipv4Addr::LOCALHOST).await;
    let addr = bridge.local_addr();
    for authorization in [
        "",
        "Authorization: Bearer unknown\r\n",
        "Authorization: Bearer\u{e9}x\r\n",
    ] {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let head =
            format!("POST /dispatch HTTP/1.1\r\nContent-Length: 1000000\r\n{authorization}\r\n");
        stream.write_all(head.as_bytes()).await.expect("send head");
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut answer))
            .await
            .expect("answered before the body arrives")
            .expect("answer");
        assert!(
            answer.starts_with("HTTP/1.1 401"),
            "{authorization}: {answer}"
        );
    }
    // A client that sends everything first still gets its answer.
    let stream = TcpStream::connect(addr).await.expect("connect");
    let (status, _) = exchange(stream, "POST", "/pair", "", &vec![b' '; 900_000]).await;
    assert_eq!(status, 413);
}

#[tokio::test]
async fn idle_connections_do_not_keep_a_phone_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = open_enabled(dir.path());
    let bridge = start(&manager, Ipv4Addr::UNSPECIFIED).await;
    let addr = lan_addr(&bridge);
    let ticket = manager
        .start_pairing(&bridge.bridge_url())
        .expect("start pairing");
    let link = pairing_query(&ticket.pairing_uri);
    let connect = async || connect_pinned(addr, &link["fp"]).await;
    let stream = connect().await.expect("pinned TLS");
    let (status, paired) = exchange(stream, "POST", "/pair", "", &pair_body(&link, "phone")).await;
    assert_eq!(status, 200, "{paired}");
    let token = paired["authToken"].as_str().expect("token");

    // Streams of paired phones do not count.
    let mut streams = Vec::new();
    for _ in 0..80 {
        let mut stream = connect().await.expect("pinned TLS");
        let head = format!(
            "GET /events HTTP/1.1\r\nHost: pc\r\n{}\r\n",
            signed_headers(token, b"")
        );
        stream
            .write_all(head.as_bytes())
            .await
            .expect("open stream");
        read_until(&mut stream, "event: connected").await;
        streams.push(stream);
        // The same signature at the same time would count as a replay.
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    // The phone above comes from the network address of this computer.
    let flooding = async || {
        TcpStream::connect((Ipv4Addr::LOCALHOST, addr.port()))
            .await
            .expect("connect")
    };
    let mut idle = Vec::new();
    for _ in 0..200 {
        idle.push(flooding().await);
    }
    let still_open = async |idle: &mut Vec<TcpStream>| {
        let mut open = 0;
        for stream in idle {
            let read = tokio::time::timeout(Duration::from_millis(5), stream.read_u8()).await;
            open += usize::from(read.is_err());
        }
        open
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while still_open(&mut idle).await > 64 && Instant::now() < deadline {}
    assert_eq!(still_open(&mut idle).await, 64);

    let body = dispatch_body("phone");
    let stream = connect().await.expect("another address is served");
    let headers = signed_headers(token, &body);
    let (status, reply) = exchange(stream, "POST", "/dispatch", &headers, &body).await;
    assert_eq!(status, 200, "{reply}");
    manager.publish_event("task.updated", None, None, json!({ "status": "running" }));
    for stream in &mut streams {
        read_until(stream, "event: task.updated").await;
    }

    drop(idle);
    let deadline = Instant::now() + Duration::from_secs(5);
    while bridge.active_connections() > streams.len() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (status, _) = exchange(flooding().await, "GET", "/status", "", b"").await;
    assert_eq!(status, 200, "places are free again");
}

/// Only reading their bodies is limited, not how long the commands take.
#[tokio::test(flavor = "multi_thread")]
async fn many_commands_with_only_a_signature_run_at_the_same_time() {
    const COMMANDS: usize = 12;
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = open_enabled(dir.path());
    let running = Arc::new(AtomicUsize::new(0));
    let handler: Arc<dyn RemoteCommandHandler> = Arc::new({
        let running = Arc::clone(&running);
        move |_: &str, _: Value| {
            running.fetch_add(1, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(10);
            while running.load(Ordering::SeqCst) < COMMANDS && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(json!({ "together": running.load(Ordering::SeqCst) }))
        }
    });
    let local = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0);
    let bridge = start_bridge(local, Arc::clone(&manager), handler)
        .await
        .expect("start bridge");
    let addr = bridge.local_addr();
    let ticket = manager
        .start_pairing(&bridge.bridge_url())
        .expect("start pairing");
    let link = pairing_query(&ticket.pairing_uri);
    let stream = TcpStream::connect(addr).await.expect("connect");
    let (status, paired) = exchange(stream, "POST", "/pair", "", &pair_body(&link, "phone")).await;
    assert_eq!(status, 200, "{paired}");
    let token = paired["authToken"].as_str().expect("token");

    let mut commands = tokio::task::JoinSet::new();
    for started in 1..=COMMANDS {
        let body = dispatch_body_with_id("phone", &format!("request-{started}"));
        let headers = signed_headers(token, &body);
        let (_, signature_only) = headers.split_once("\r\n").expect("token comes first");
        let signature_only = format!("X-Lilia-Device-Id: phone\r\n{signature_only}");
        commands.spawn(async move {
            let stream = TcpStream::connect(addr).await.expect("connect");
            exchange(stream, "POST", "/dispatch", &signature_only, &body).await
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while running.load(Ordering::SeqCst) < started && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    while let Some(answer) = commands.join_next().await {
        let (status, reply) = answer.expect("answer");
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["payload"]["together"], COMMANDS, "{reply}");
    }
}

#[tokio::test]
async fn pairing_link_pins_tls_and_only_signed_requests_are_served() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = open_enabled(dir.path());
    let bridge = start(&manager, Ipv4Addr::UNSPECIFIED).await;
    let addr = lan_addr(&bridge);

    let ticket = manager
        .start_pairing(&bridge.bridge_url())
        .expect("start pairing");
    let link = pairing_query(&ticket.pairing_uri);
    assert_eq!(link["bridge"], format!("https://{addr}"));
    let fingerprint = &link["fp"];

    let stream = connect_pinned(addr, fingerprint).await.expect("pinned TLS");
    let (status, paired) = exchange(stream, "POST", "/pair", "", &pair_body(&link, "phone")).await;
    assert_eq!(status, 200, "{paired}");
    let token = paired["authToken"].as_str().expect("token");

    let body = dispatch_body("phone");
    let stream = connect_pinned(addr, fingerprint).await.expect("pinned TLS");
    let (status, reply) = exchange(
        stream,
        "POST",
        "/dispatch",
        &signed_headers(token, &body),
        &body,
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["payload"]["deviceId"], "phone");

    let stream = connect_pinned(addr, fingerprint).await.expect("pinned TLS");
    let unsigned = format!("Authorization: Bearer {token}\r\n");
    let (status, reply) = exchange(stream, "POST", "/dispatch", &unsigned, &body).await;
    assert_eq!(status, 401, "{reply}");

    // Server-sent events must reach the client as they happen, not when a buffer fills.
    let mut stream = connect_pinned(addr, fingerprint).await.expect("pinned TLS");
    let head = format!(
        "GET /events HTTP/1.1\r\nHost: pc\r\n{}\r\n",
        signed_headers(token, b"")
    );
    stream
        .write_all(head.as_bytes())
        .await
        .expect("open stream");
    read_until(&mut stream, "event: connected").await;
    manager.publish_event("task.updated", None, None, json!({ "status": "running" }));
    read_until(&mut stream, "event: task.updated").await;
    drop(stream);
    bridge.shutdown().await;
}

async fn read_until(stream: &mut TlsStream<TcpStream>, needle: &str) {
    let mut seen = String::new();
    let mut buffer = [0u8; 2048];
    tokio::time::timeout(Duration::from_secs(5), async {
        while !seen.contains(needle) {
            let read = stream.read(&mut buffer).await.expect("read events");
            assert_ne!(read, 0, "stream closed before `{needle}`: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for `{needle}`"));
}

#[tokio::test]
async fn another_pc_cannot_impersonate_the_paired_one() {
    let paired_dir = tempfile::tempdir().expect("tempdir");
    let other_dir = tempfile::tempdir().expect("tempdir");
    let paired = open_enabled(paired_dir.path());
    let other = open_enabled(other_dir.path());
    let paired_bridge = start(&paired, Ipv4Addr::UNSPECIFIED).await;
    let other_bridge = start(&other, Ipv4Addr::UNSPECIFIED).await;
    let fingerprint = paired
        .start_pairing(&paired_bridge.bridge_url())
        .expect("start pairing")
        .certificate_fingerprint
        .expect("https link carries a fingerprint");

    connect_pinned(lan_addr(&paired_bridge), &fingerprint)
        .await
        .expect("the paired PC is accepted");
    connect_pinned(lan_addr(&other_bridge), &fingerprint)
        .await
        .expect_err("a different certificate must abort the handshake");

    // The identity survives a restart, so the pin does too.
    let port_before = paired_bridge.local_addr().port();
    paired_bridge.shutdown().await;
    drop(paired);
    let reopened = open_enabled(paired_dir.path());
    let restarted = start(&reopened, Ipv4Addr::UNSPECIFIED).await;
    connect_pinned(lan_addr(&restarted), &fingerprint)
        .await
        .unwrap_or_else(|err| panic!("pin must survive a restart (was :{port_before}): {err}"));
    restarted.shutdown().await;
    other_bridge.shutdown().await;
}

#[tokio::test]
async fn plaintext_lan_serves_only_devices_paired_before_tls_existed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = open_enabled(dir.path());
    let bridge = start(&manager, Ipv4Addr::UNSPECIFIED).await;
    let plain = TcpStream::connect(lan_addr(&bridge))
        .await
        .expect("connect");
    let (status, reply) = exchange(plain, "GET", "/status", "", b"").await;
    assert_eq!(status, 426, "{reply}");

    let ticket = manager
        .start_pairing(&bridge.bridge_url())
        .expect("start pairing");
    let link = pairing_query(&ticket.pairing_uri);
    let stream = connect_pinned(lan_addr(&bridge), &link["fp"])
        .await
        .expect("pinned TLS");
    let (_, paired) = exchange(stream, "POST", "/pair", "", &pair_body(&link, "phone")).await;
    let token = paired["authToken"].as_str().expect("token").to_owned();
    bridge.shutdown().await;
    drop(manager);

    // Rewrite the state as an older version stored it: neither field existed.
    let state_path = dir.path().join(STATE_FILE_NAME);
    let mut state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).expect("read state"))
            .expect("state JSON");
    let fields = state.as_object_mut().expect("state object");
    fields.remove("require_hmac");
    fields.remove("allow_plaintext_lan");
    std::fs::write(&state_path, state.to_string()).expect("write old state");

    let upgraded = open_enabled(dir.path());
    let bridge = start(&upgraded, Ipv4Addr::UNSPECIFIED).await;
    let body = dispatch_body("phone");
    let plain = TcpStream::connect(lan_addr(&bridge))
        .await
        .expect("connect");
    let bearer = format!("Authorization: Bearer {token}\r\n");
    let (status, reply) = exchange(plain, "POST", "/dispatch", &bearer, &body).await;
    assert_eq!(status, 200, "{reply}");

    let ticket = upgraded
        .start_pairing(&bridge.bridge_url())
        .expect("start pairing");
    let link = pairing_query(&ticket.pairing_uri);
    let plain = TcpStream::connect(lan_addr(&bridge))
        .await
        .expect("connect");
    let (status, reply) = exchange(plain, "POST", "/pair", "", &pair_body(&link, "new")).await;
    assert_eq!(
        status, 426,
        "new credentials never cross plaintext: {reply}"
    );
    bridge.shutdown().await;
}

struct Browser {
    daemon: ServiceDaemon,
    events: mdns_sd::Receiver<ServiceEvent>,
}

impl Browser {
    fn start() -> Self {
        let daemon = ServiceDaemon::new().expect("mDNS browser");
        let events = daemon
            .browse("_lilia-remote._tcp.local.")
            .expect("browse service type");
        Self { daemon, events }
    }

    fn resolved(&self, port: u16, name: &str, timeout: Duration) -> Option<ResolvedService> {
        let deadline = Instant::now() + timeout;
        while let Ok(event) = self.events.recv_deadline(deadline) {
            if let ServiceEvent::ServiceResolved(service) = event
                && service.get_port() == port
                && mdns_sd::instance_name_unescaped(service.get_fullname()) == name
            {
                return Some(*service);
            }
        }
        None
    }

    fn removed(&self, fullname: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while let Ok(event) = self.events.recv_deadline(deadline) {
            if matches!(event, ServiceEvent::ServiceRemoved(_, name) if name == fullname) {
                return true;
            }
        }
        false
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lan_bridge_is_discoverable_by_name_and_fingerprint_only_while_enabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = open_enabled(dir.path());
    manager.set_pc_name("书房 v1.2").expect("set name");
    let bridge = start(&manager, Ipv4Addr::UNSPECIFIED).await;
    let addr = lan_addr(&bridge);
    let browser = Browser::start();

    let service = browser
        .resolved(addr.port(), "书房 v1.2", Duration::from_secs(10))
        .expect("bridge is discoverable");
    let IpAddr::V4(ip) = addr.ip() else {
        unreachable!("IPv4 bridge")
    };
    assert!(service.get_addresses_v4().contains(&ip));
    let published: Vec<&str> = service
        .get_properties()
        .iter()
        .map(|property| property.key())
        .collect();
    assert_eq!(published, ["fp"], "nothing but the fingerprint may leak");
    let fingerprint = service.get_property_val_str("fp").expect("fingerprint");
    connect_pinned(addr, fingerprint)
        .await
        .expect("announced fingerprint matches the served certificate");

    manager.set_pc_name("客厅").expect("rename");
    let renamed = browser
        .resolved(addr.port(), "客厅", Duration::from_secs(10))
        .expect("rename is announced");
    manager.set_host_enabled(false).expect("disable host");
    assert!(
        browser.removed(renamed.get_fullname(), Duration::from_secs(10)),
        "a disabled host must disappear"
    );
    bridge.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn loopback_bridge_stays_plaintext_and_unannounced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = open_enabled(dir.path());
    manager.set_pc_name("仅本机").expect("set name");
    let bridge = start(&manager, Ipv4Addr::LOCALHOST).await;
    let ticket = manager
        .start_pairing(&bridge.bridge_url())
        .expect("start pairing");
    let link = pairing_query(&ticket.pairing_uri);
    assert_eq!(link["bridge"], format!("http://{}", bridge.local_addr()));
    assert!(!link.contains_key("fp"));

    let browser = Browser::start();
    let port = bridge.local_addr().port();
    assert!(
        browser
            .resolved(port, "仅本机", Duration::from_secs(3))
            .is_none()
    );
    bridge.shutdown().await;
}

#[test]
fn events_of_a_new_process_follow_those_a_client_already_has() {
    let dir = tempfile::tempdir().unwrap();
    let publish = |manager: &RemoteControlManager| {
        manager.publish_event("automation.run", None, None, json!({}))
    };
    let known = publish(&open_enabled(dir.path()));
    // The next process starts later by the clock.
    std::thread::sleep(Duration::from_millis(5));

    let manager = open_enabled(dir.path());
    let missed = publish(&manager);

    let events = manager.events_since(known.id);
    assert!(events.iter().any(|event| event.id == missed.id));
}
