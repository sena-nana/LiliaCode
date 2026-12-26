use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;
use url::form_urlencoded;

use crate::discovery::LanAnnouncer;
use crate::manager::RemoteControlManager;
use crate::protocol::{
    BridgePublicStatus, DEFAULT_SSE_HEARTBEAT_MS, HEADER_AUTHORIZATION, HEADER_DEVICE_ID,
    HEADER_LAST_EVENT_ID, HEADER_SIGNATURE, HEADER_TIMESTAMP, PairDeviceInput, PairedDeviceSummary,
    RemoteAuthHeaders, RemoteBridgeEvent, RemoteCommandHandler, RemoteDispatchEnvelope,
    RemoteError,
};

/// Maximum HTTP request body size accepted by the local bridge (1 MiB).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Default overall socket read timeout for incoming HTTP requests (prevents Slowloris hangs).
pub const DEFAULT_REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Default sliding-window rate limit for `POST /pair` (requests per minute).
pub const DEFAULT_PAIR_RATE_LIMIT_PER_MIN: usize = 10;
/// Default sliding-window rate limit for `POST /dispatch` (requests per minute).
pub const DEFAULT_DISPATCH_RATE_LIMIT_PER_MIN: usize = 120;
/// Default sliding-window duration for bridge rate limiting (60 seconds).
pub const DEFAULT_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
/// Default grace window for draining active connections on `RemoteBridgeHandle::shutdown`.
pub const DEFAULT_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// First byte of every TLS connection (`ContentType::handshake`); never valid in an HTTP method.
const TLS_HANDSHAKE_RECORD: u8 = 0x16;

/// Configuration options for the local remote-control HTTP(S)/SSE bridge.
#[derive(Clone, Debug)]
pub struct RemoteBridgeConfig {
    pub sse_heartbeat_interval: Duration,
    pub pair_rate_limit_per_window: usize,
    pub dispatch_rate_limit_per_window: usize,
    pub rate_limit_window: Duration,
    pub shutdown_drain_timeout: Duration,
    /// Indicates TLS is terminated by a reverse proxy/tunnel in front of the bridge, so the
    /// bridge itself serves plaintext only.
    pub behind_tls_proxy: bool,
    /// Announces the bridge over mDNS while it is bound to a non-loopback address.
    pub announce_on_lan: bool,
}

impl Default for RemoteBridgeConfig {
    fn default() -> Self {
        Self {
            sse_heartbeat_interval: Duration::from_millis(DEFAULT_SSE_HEARTBEAT_MS),
            pair_rate_limit_per_window: DEFAULT_PAIR_RATE_LIMIT_PER_MIN,
            dispatch_rate_limit_per_window: DEFAULT_DISPATCH_RATE_LIMIT_PER_MIN,
            rate_limit_window: DEFAULT_RATE_LIMIT_WINDOW,
            shutdown_drain_timeout: DEFAULT_SHUTDOWN_DRAIN_TIMEOUT,
            behind_tls_proxy: false,
            announce_on_lan: true,
        }
    }
}

/// Parsed Server-Sent Event frame emitted by `GET /events`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseFrame {
    pub id: Option<u64>,
    pub event: String,
    pub data: String,
}

/// Parses one complete SSE event block (separated by `\n\n` or `\r\n\r\n`).
pub fn parse_sse_frame(block: &str) -> Option<SseFrame> {
    let mut id: Option<u64> = None;
    let mut event = String::from("message");
    let mut data_lines: Vec<String> = Vec::new();
    for raw_line in block.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("id:") {
            id = rest.trim().parse::<u64>().ok();
        } else if let Some(rest) = line.strip_prefix("event:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                event = trimmed.to_owned();
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_owned());
        }
    }
    if data_lines.is_empty() && id.is_none() {
        return None;
    }
    Some(SseFrame {
        id,
        event,
        data: data_lines.join("\n"),
    })
}

/// Incrementally extracts completed [`SseFrame`] entries from a buffered SSE stream.
pub fn parse_sse_stream_chunk(buf: &mut String, incoming: &str) -> Vec<SseFrame> {
    buf.push_str(&incoming.replace("\r\n", "\n"));
    let mut frames = Vec::new();
    while let Some(idx) = buf.find("\n\n") {
        let block = buf[..idx].to_owned();
        buf.drain(..idx + 2);
        if let Some(frame) = parse_sse_frame(&block) {
            frames.push(frame);
        }
    }
    frames
}

/// Detects the primary non-loopback local IPv4 address using a non-transmitting UDP route probe.
pub fn detect_lan_ipv4() -> Option<std::net::Ipv4Addr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Returns the base URL a bridge bound to `addr` hands to clients: `https` once it is reachable
/// from the LAN, with an unspecified address resolved via [`detect_lan_ipv4`].
pub fn advertised_bridge_url(addr: SocketAddr) -> String {
    let scheme = if addr.ip().is_loopback() {
        "http"
    } else {
        "https"
    };
    let ip = if addr.ip().is_unspecified() {
        IpAddr::V4(detect_lan_ipv4().unwrap_or(std::net::Ipv4Addr::LOCALHOST))
    } else {
        addr.ip()
    };
    format!("{scheme}://{}", SocketAddr::new(ip, addr.port()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RateLimitBucket {
    Pair,
    Dispatch,
}

#[derive(Default)]
struct RateLimiterState {
    per_ip: HashMap<(IpAddr, RateLimitBucket), VecDeque<Instant>>,
    global: HashMap<RateLimitBucket, VecDeque<Instant>>,
}

struct SlidingWindowRateLimiter {
    window: Duration,
    pair_limit: usize,
    dispatch_limit: usize,
    state: Mutex<RateLimiterState>,
}

impl SlidingWindowRateLimiter {
    fn new(config: &RemoteBridgeConfig) -> Self {
        Self {
            window: config.rate_limit_window.max(Duration::from_millis(50)),
            pair_limit: config.pair_rate_limit_per_window,
            dispatch_limit: config.dispatch_rate_limit_per_window,
            state: Mutex::new(RateLimiterState::default()),
        }
    }

    fn allow(&self, peer_ip: IpAddr, bucket: RateLimitBucket) -> bool {
        let per_ip_limit = match bucket {
            RateLimitBucket::Pair => self.pair_limit,
            RateLimitBucket::Dispatch => self.dispatch_limit,
        };
        if per_ip_limit == 0 {
            return true;
        }
        let global_limit = per_ip_limit.saturating_mul(4).max(per_ip_limit);
        let now = Instant::now();
        let cutoff = now.checked_sub(self.window);

        let Ok(mut state) = self.state.lock() else {
            return true;
        };

        if state.per_ip.len() > 256 {
            state.per_ip.retain(|_, queue| {
                if let Some(c) = cutoff {
                    while queue.front().is_some_and(|&ts| ts < c) {
                        queue.pop_front();
                    }
                }
                !queue.is_empty()
            });
        }

        let ip_len = {
            let queue = state.per_ip.entry((peer_ip, bucket)).or_default();
            if let Some(c) = cutoff {
                while queue.front().is_some_and(|&ts| ts < c) {
                    queue.pop_front();
                }
            }
            queue.len()
        };
        let global_len = {
            let queue = state.global.entry(bucket).or_default();
            if let Some(c) = cutoff {
                while queue.front().is_some_and(|&ts| ts < c) {
                    queue.pop_front();
                }
            }
            queue.len()
        };

        if ip_len >= per_ip_limit || global_len >= global_limit {
            return false;
        }

        state
            .per_ip
            .entry((peer_ip, bucket))
            .or_default()
            .push_back(now);
        state.global.entry(bucket).or_default().push_back(now);
        true
    }
}

/// Running local HTTP/1.1 JSON + SSE bridge handle.
pub struct RemoteBridgeHandle {
    local_addr: SocketAddr,
    behind_tls_proxy: bool,
    shutdown_tx: watch::Sender<bool>,
    active_connections: Arc<AtomicUsize>,
    task: Option<JoinHandle<()>>,
    announcer: Option<JoinHandle<()>>,
}

impl RemoteBridgeHandle {
    /// Returns the bound local socket address (useful when binding `127.0.0.1:0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the base URL for pairing, see [`advertised_bridge_url`].
    pub fn bridge_url(&self) -> String {
        let url = advertised_bridge_url(self.local_addr);
        if self.behind_tls_proxy {
            url.replacen("https://", "http://", 1)
        } else {
            url
        }
    }

    /// Returns the number of currently active in-flight HTTP/SSE connection tasks.
    pub fn active_connections(&self) -> usize {
        self.active_connections.load(Ordering::Acquire)
    }

    /// Signals the accept loop and active SSE streams to stop and drains in-flight connections.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(announcer) = self.announcer.take() {
            let _ = announcer.await;
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for RemoteBridgeHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Starts the lightweight async HTTP/1.1 JSON + SSE bridge on `addr` with default configuration.
pub async fn start_bridge(
    addr: SocketAddr,
    manager: Arc<RemoteControlManager>,
    handler: Arc<dyn RemoteCommandHandler>,
) -> Result<RemoteBridgeHandle, RemoteError> {
    start_bridge_with_config(addr, manager, handler, RemoteBridgeConfig::default()).await
}

/// Starts the lightweight async HTTP/1.1 JSON + SSE bridge on `addr` with explicit configuration.
pub async fn start_bridge_with_config(
    addr: SocketAddr,
    manager: Arc<RemoteControlManager>,
    handler: Arc<dyn RemoteCommandHandler>,
    config: RemoteBridgeConfig,
) -> Result<RemoteBridgeHandle, RemoteError> {
    let tls = if config.behind_tls_proxy {
        None
    } else {
        Some(manager.tls_identity()?)
    };
    handler.on_bridge_attached(&manager);

    let listener = TcpListener::bind(addr)
        .await
        .map_err(|err| RemoteError::internal(format!("failed to bind bridge on {addr}: {err}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|err| RemoteError::internal(format!("failed to read bridge local_addr: {err}")))?;
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let announcer = match &tls {
        Some(identity) if config.announce_on_lan && !local_addr.ip().is_loopback() => {
            LanAnnouncer::new(local_addr.ip(), local_addr.port(), identity.fingerprint())
                .ok()
                .map(|announcer| {
                    tokio::spawn(
                        announcer.run(manager.subscribe_announced_name(), shutdown_rx.clone()),
                    )
                })
        }
        _ => None,
    };
    let tls_acceptor = tls.map(|identity| TlsAcceptor::from(identity.server_config()));
    let behind_tls_proxy = config.behind_tls_proxy;
    let rate_limiter = Arc::new(SlidingWindowRateLimiter::new(&config));
    let active_connections = Arc::new(AtomicUsize::new(0));
    let task_active = Arc::clone(&active_connections);
    let drain_timeout = config.shutdown_drain_timeout;

    let task = tokio::spawn(async move {
        let mut conns: JoinSet<()> = JoinSet::new();
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, peer)) => {
                            let mgr = Arc::clone(&manager);
                            let cmd_handler = Arc::clone(&handler);
                            let conn_shutdown = shutdown_rx.clone();
                            let conn_config = config.clone();
                            let conn_limiter = Arc::clone(&rate_limiter);
                            let conn_tls = tls_acceptor.clone();
                            let conn_counter = Arc::clone(&task_active);
                            conn_counter.fetch_add(1, Ordering::AcqRel);
                            conns.spawn(async move {
                                struct ConnCounterGuard(Arc<AtomicUsize>);
                                impl Drop for ConnCounterGuard {
                                    fn drop(&mut self) {
                                        self.0.fetch_sub(1, Ordering::AcqRel);
                                    }
                                }
                                let _guard = ConnCounterGuard(conn_counter);
                                accept_connection(
                                    stream,
                                    conn_tls,
                                    ConnectionContext {
                                        peer_ip: peer.ip().to_canonical(),
                                        manager: mgr,
                                        handler: cmd_handler,
                                        config: conn_config,
                                        rate_limiter: conn_limiter,
                                        shutdown_rx: conn_shutdown,
                                    },
                                )
                                .await;
                            });
                        }
                        Err(_) => {
                            if *shutdown_rx.borrow() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        drop(listener);
        if !conns.is_empty() {
            let drain = async { while conns.join_next().await.is_some() {} };
            if tokio::time::timeout(drain_timeout, drain).await.is_err() {
                conns.shutdown().await;
            }
        }
    });

    Ok(RemoteBridgeHandle {
        local_addr,
        behind_tls_proxy,
        shutdown_tx,
        active_connections,
        task: Some(task),
        announcer,
    })
}

struct ConnectionContext {
    peer_ip: IpAddr,
    manager: Arc<RemoteControlManager>,
    handler: Arc<dyn RemoteCommandHandler>,
    config: RemoteBridgeConfig,
    rate_limiter: Arc<SlidingWindowRateLimiter>,
    shutdown_rx: watch::Receiver<bool>,
}

/// Serves TLS and plaintext HTTP on the same port, so devices paired before TLS existed reach the
/// bridge at the address they saved.
async fn accept_connection(
    mut stream: TcpStream,
    tls: Option<TlsAcceptor>,
    context: ConnectionContext,
) {
    let mut first = [0u8; 1];
    let peeked = tokio::time::timeout(DEFAULT_REQUEST_READ_TIMEOUT, stream.peek(&mut first)).await;
    if !matches!(peeked, Ok(Ok(1..))) {
        return;
    }
    if first[0] == TLS_HANDSHAKE_RECORD {
        let Some(acceptor) = tls else { return };
        if let Ok(Ok(stream)) =
            tokio::time::timeout(DEFAULT_REQUEST_READ_TIMEOUT, acceptor.accept(stream)).await
        {
            handle_connection(stream, false, context).await;
        }
        return;
    }

    let exposed = !context.peer_ip.is_loopback() && !context.config.behind_tls_proxy;
    if exposed && !context.manager.allows_plaintext_lan() {
        // Read the request first: closing with unread data would reset the connection and lose
        // the response.
        let _ = read_http_request(&mut stream).await;
        let (status, reason, body) = plaintext_refused();
        let _ = write_json_response(&mut stream, status, reason, &body).await;
        return;
    }
    handle_connection(stream, exposed, context).await;
}

fn plaintext_refused() -> (u16, &'static str, serde_json::Value) {
    error_response(RemoteError::upgrade_required(
        "这台电脑仅接受加密连接，请重新配对。",
    ))
}

/// `exposed` marks plaintext traffic from the LAN, which may serve devices that are already
/// paired but must never hand out new credentials.
async fn handle_connection<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    exposed: bool,
    context: ConnectionContext,
) {
    let ConnectionContext {
        peer_ip,
        manager,
        handler,
        config,
        rate_limiter,
        shutdown_rx,
    } = context;
    let req = match read_http_request(&mut stream).await {
        Ok(req) => req,
        Err((status, reason, err)) => {
            let _ = write_json_response(&mut stream, status, reason, &err.to_error_json()).await;
            return;
        }
    };

    if req.method == "GET" && req.path == "/events" {
        handle_sse_events(stream, req, manager, config, shutdown_rx).await;
        return;
    }

    let (status, reason, body) = if exposed && req.path == "/pair" {
        plaintext_refused()
    } else {
        route_request(req, peer_ip, manager, handler, rate_limiter).await
    };
    let _ = write_json_response(&mut stream, status, reason, &body).await;
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl ParsedHttpRequest {
    fn auth_headers(&self) -> RemoteAuthHeaders {
        let bearer_token = self
            .headers
            .get(HEADER_AUTHORIZATION)
            .and_then(|value| parse_bearer_token(value));
        RemoteAuthHeaders {
            bearer_token,
            timestamp_ms: self.headers.get(HEADER_TIMESTAMP).cloned(),
            signature: self.headers.get(HEADER_SIGNATURE).cloned(),
            device_id: self.headers.get(HEADER_DEVICE_ID).cloned(),
        }
    }

    fn last_event_id(&self) -> Option<u64> {
        self.headers
            .get(HEADER_LAST_EVENT_ID)
            .or_else(|| self.query.get("lastEventId"))
            .and_then(|raw| raw.trim().parse::<u64>().ok())
    }
}

fn parse_bearer_token(header_value: &str) -> Option<String> {
    let trimmed = header_value.trim();
    if trimmed.len() < 7 {
        return None;
    }
    let (scheme, rest) = trimmed.split_at(7);
    if !scheme.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = rest.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

async fn read_http_request<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<ParsedHttpRequest, (u16, &'static str, RemoteError)> {
    read_http_request_with_timeout(stream, DEFAULT_REQUEST_READ_TIMEOUT).await
}

async fn read_http_request_with_timeout<S: AsyncRead + Unpin>(
    stream: &mut S,
    timeout: Duration,
) -> Result<ParsedHttpRequest, (u16, &'static str, RemoteError)> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end;

    loop {
        if let Some(pos) = find_header_end(&buf) {
            header_end = pos;
            break;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err((
                431,
                "Request Header Fields Too Large",
                RemoteError::invalid_request("HTTP headers exceed maximum size"),
            ));
        }
        let read = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .map_err(|_| {
                (
                    408,
                    "Request Timeout",
                    RemoteError::invalid_request("HTTP request header read timed out"),
                )
            })?
            .map_err(|err| {
                (
                    400,
                    "Bad Request",
                    RemoteError::invalid_request(format!("failed to read HTTP request: {err}")),
                )
            })?;
        if read == 0 {
            return Err((
                400,
                "Bad Request",
                RemoteError::invalid_request("unexpected EOF before HTTP header terminator"),
            ));
        }
        buf.extend_from_slice(&chunk[..read]);
    }

    let header_bytes = &buf[..header_end];
    let header_text = std::str::from_utf8(header_bytes).map_err(|_| {
        (
            400,
            "Bad Request",
            RemoteError::invalid_request("HTTP headers must be valid UTF-8"),
        )
    })?;

    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or_else(|| {
        (
            400,
            "Bad Request",
            RemoteError::invalid_request("missing HTTP request line"),
        )
    })?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| {
            (
                400,
                "Bad Request",
                RemoteError::invalid_request("missing HTTP method"),
            )
        })?
        .to_ascii_uppercase();
    let raw_target = parts.next().ok_or_else(|| {
        (
            400,
            "Bad Request",
            RemoteError::invalid_request("missing HTTP target"),
        )
    })?;
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => {
            let parsed_query: HashMap<String, String> =
                form_urlencoded::parse(q.as_bytes()).into_owned().collect();
            (p.to_string(), parsed_query)
        }
        None => (raw_target.to_string(), HashMap::new()),
    };

    let mut headers = HashMap::new();
    let mut content_length: usize = 0;
    let mut is_chunked = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            let lower = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if lower == "content-length" {
                content_length = value.parse::<usize>().map_err(|_| {
                    (
                        400,
                        "Bad Request",
                        RemoteError::invalid_request("invalid Content-Length header"),
                    )
                })?;
            } else if lower == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
            headers.insert(lower, value.to_string());
        }
    }

    if is_chunked {
        return Err((
            400,
            "Bad Request",
            RemoteError::invalid_request("chunked transfer encoding is not supported"),
        ));
    }

    if content_length > MAX_BODY_BYTES {
        return Err((
            413,
            "Payload Too Large",
            RemoteError::invalid_request(format!(
                "request body exceeds {MAX_BODY_BYTES} byte limit"
            )),
        ));
    }

    let body_start = header_end + 4;
    let already_read = buf.len().saturating_sub(body_start);
    if already_read > content_length {
        let body = buf[body_start..body_start + content_length].to_vec();
        return Ok(ParsedHttpRequest {
            method,
            path,
            query,
            headers,
            body,
        });
    }

    let mut body = Vec::with_capacity(content_length);
    body.extend_from_slice(&buf[body_start..]);
    let remaining = content_length - already_read;
    if remaining > 0 {
        let mut tail = vec![0u8; remaining];
        tokio::time::timeout_at(deadline, stream.read_exact(&mut tail))
            .await
            .map_err(|_| {
                (
                    408,
                    "Request Timeout",
                    RemoteError::invalid_request("HTTP request body read timed out"),
                )
            })?
            .map_err(|err| {
                (
                    400,
                    "Bad Request",
                    RemoteError::invalid_request(format!("incomplete HTTP request body: {err}")),
                )
            })?;
        body.extend_from_slice(&tail);
    }

    Ok(ParsedHttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

async fn handle_sse_events<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    req: ParsedHttpRequest,
    manager: Arc<RemoteControlManager>,
    config: RemoteBridgeConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let auth = req.auth_headers();
    let query_device_id = req.query.get("deviceId").cloned();
    let conversation_filter = req
        .query
        .get("taskId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let last_event_id = req.last_event_id().map(|id| manager.known_event_id(id));

    let auth_mgr = Arc::clone(&manager);
    let auth_result = tokio::task::spawn_blocking(move || {
        auth_mgr.authenticate_request(&auth, &[], query_device_id.as_deref())
    })
    .await;

    let device_id = match auth_result {
        Ok(Ok(device_id)) => device_id,
        Ok(Err(err)) => {
            let (status, reason, body) = error_response(err);
            let _ = write_json_response(&mut stream, status, reason, &body).await;
            return;
        }
        Err(err) => {
            let (status, reason, body) = error_response(RemoteError::internal(format!(
                "bridge SSE auth task failed: {err}"
            )));
            let _ = write_json_response(&mut stream, status, reason, &body).await;
            return;
        }
    };

    // Subscribe BEFORE fetching missed events and sending headers so no live events are lost.
    let mut event_rx = manager.subscribe_events();
    let mut revocation_rx = manager.subscribe_revocations();
    let endpoint_id = manager.status().map(|s| s.endpoint_id).unwrap_or_default();
    let heartbeat_ms = u64::try_from(config.sse_heartbeat_interval.as_millis())
        .unwrap_or(DEFAULT_SSE_HEARTBEAT_MS);

    let sse_header = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Type: text/event-stream; charset=utf-8\r\n",
        "Cache-Control: no-cache, no-transform\r\n",
        "Connection: keep-alive\r\n",
        "X-Accel-Buffering: no\r\n",
        "\r\n"
    );
    if stream.write_all(sse_header.as_bytes()).await.is_err() {
        return;
    }

    let connected_payload = serde_json::json!({
        "deviceId": device_id,
        "endpointId": endpoint_id,
        "heartbeatMs": heartbeat_ms,
    });
    let connected_frame = format!("event: connected\ndata: {connected_payload}\n\n");
    if stream.write_all(connected_frame.as_bytes()).await.is_err() {
        return;
    }

    let mut highest_sent_id: u64 = last_event_id.unwrap_or(0);
    if let Some(after_id) = last_event_id {
        for missed in manager.events_since(after_id) {
            if event_matches_conversation_filter(&missed, conversation_filter.as_deref()) {
                let frame = format_sse_event_frame(&missed);
                if stream.write_all(frame.as_bytes()).await.is_err() {
                    return;
                }
                highest_sent_id = highest_sent_id.max(missed.id);
            }
        }
    }
    if stream.flush().await.is_err() {
        return;
    }

    let (mut read_half, mut write_half) = tokio::io::split(stream);
    let mut read_buf = [0u8; 64];
    let mut heartbeat =
        tokio::time::interval(config.sse_heartbeat_interval.max(Duration::from_millis(20)));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip the immediate first tick so we only emit keep-alives after one interval elapses.
    heartbeat.tick().await;

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            read_res = read_half.read(&mut read_buf) => {
                match read_res {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            revoked = revocation_rx.recv() => {
                match revoked {
                    Ok(revoked_id) if revoked_id == device_id => {
                        let frame = format!(
                            "event: revoked\ndata: {}\n\n",
                            serde_json::json!({ "deviceId": device_id })
                        );
                        let _ = write_half.write_all(frame.as_bytes()).await;
                        let _ = write_half.flush().await;
                        break;
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            event = event_rx.recv() => {
                match event {
                    Ok(ev) => {
                        if ev.id <= highest_sent_id {
                            continue;
                        }
                        if !event_matches_conversation_filter(&ev, conversation_filter.as_deref()) {
                            continue;
                        }
                        let frame = format_sse_event_frame(&ev);
                        if write_half.write_all(frame.as_bytes()).await.is_err()
                            || write_half.flush().await.is_err()
                        {
                            break;
                        }
                        highest_sent_id = ev.id;
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        let note = format!(": lagged {skipped}\n\n");
                        if write_half.write_all(note.as_bytes()).await.is_err()
                            || write_half.flush().await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = heartbeat.tick() => {
                if write_half.write_all(b": keep-alive\n\n").await.is_err()
                    || write_half.flush().await.is_err()
                {
                    break;
                }
            }
        }
    }

    let _ = write_half.shutdown().await;
}

fn event_matches_conversation_filter(
    event: &RemoteBridgeEvent,
    conversation_filter: Option<&str>,
) -> bool {
    match (conversation_filter, event.conversation_id.as_deref()) {
        (None, _) => true,
        (Some(_), None) => true,
        (Some(target), Some(ev_conversation)) => target == ev_conversation,
    }
}

fn format_sse_event_frame(event: &RemoteBridgeEvent) -> String {
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    format!(
        "id: {}\nevent: {}\ndata: {}\n\n",
        event.id, event.event_type, data
    )
}

async fn route_request(
    req: ParsedHttpRequest,
    peer_ip: IpAddr,
    manager: Arc<RemoteControlManager>,
    handler: Arc<dyn RemoteCommandHandler>,
    rate_limiter: Arc<SlidingWindowRateLimiter>,
) -> (u16, &'static str, serde_json::Value) {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/status") => {
            let res = tokio::task::spawn_blocking(move || manager.status()).await;
            match res {
                Ok(Ok(status)) => (
                    200,
                    "OK",
                    serde_json::json!({
                        "ok": true,
                        "status": BridgePublicStatus::from(&status),
                    }),
                ),
                Ok(Err(err)) => error_response(err),
                Err(err) => error_response(RemoteError::internal(format!(
                    "bridge status task failed: {err}"
                ))),
            }
        }
        ("POST", "/pair") => {
            if !rate_limiter.allow(peer_ip, RateLimitBucket::Pair) {
                return error_response(RemoteError::rate_limited(
                    "too many pairing requests; please retry shortly",
                ));
            }
            let input: PairDeviceInput = match serde_json::from_slice(&req.body) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return error_response(RemoteError::invalid_request(format!(
                        "invalid /pair JSON body: {err}"
                    )));
                }
            };
            let res =
                tokio::task::spawn_blocking(move || manager.pair_device_with_token(input)).await;
            match res {
                Ok(Ok(grant)) => {
                    #[derive(Serialize)]
                    #[serde(rename_all = "camelCase")]
                    struct PairAuthDescriptor<'a> {
                        scheme: &'static str,
                        token: &'a str,
                        signature_header: &'static str,
                        timestamp_header: &'static str,
                        signature_algorithm: &'static str,
                    }
                    #[derive(Serialize)]
                    #[serde(rename_all = "camelCase")]
                    struct PairOk<'a> {
                        ok: bool,
                        device: PairedDeviceSummary,
                        auth_token: &'a str,
                        auth: PairAuthDescriptor<'a>,
                    }
                    let body = serde_json::to_value(PairOk {
                        ok: true,
                        device: grant.device,
                        auth_token: &grant.auth_token,
                        auth: PairAuthDescriptor {
                            scheme: "Bearer",
                            token: &grant.auth_token,
                            signature_header: "X-Lilia-Signature",
                            timestamp_header: "X-Lilia-Timestamp",
                            signature_algorithm: "HMAC-SHA256",
                        },
                    })
                    .unwrap_or_else(|err| {
                        RemoteError::internal(format!("serialization error: {err}")).to_error_json()
                    });
                    (200, "OK", body)
                }
                Ok(Err(err)) => error_response(err),
                Err(err) => error_response(RemoteError::internal(format!(
                    "bridge pair task failed: {err}"
                ))),
            }
        }
        ("POST", "/dispatch") => {
            if !rate_limiter.allow(peer_ip, RateLimitBucket::Dispatch) {
                return error_response(RemoteError::rate_limited(
                    "too many dispatch requests; please retry shortly",
                ));
            }
            let auth = req.auth_headers();
            let raw_body = req.body;
            let envelope: RemoteDispatchEnvelope = match serde_json::from_slice(&raw_body) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return error_response(RemoteError::invalid_request(format!(
                        "invalid /dispatch JSON body: {err}"
                    )));
                }
            };
            let res = tokio::task::spawn_blocking(move || {
                manager.dispatch_authenticated_envelope(
                    &auth,
                    &raw_body,
                    envelope,
                    handler.as_ref(),
                )
            })
            .await;
            match res {
                Ok(Ok(payload)) => (
                    200,
                    "OK",
                    serde_json::json!({
                        "ok": true,
                        "payload": payload,
                    }),
                ),
                Ok(Err(err)) => error_response(err),
                Err(err) => error_response(RemoteError::internal(format!(
                    "bridge dispatch task failed: {err}"
                ))),
            }
        }
        _ => error_response(RemoteError::not_found(format!(
            "unsupported route: {} {}",
            req.method, req.path
        ))),
    }
}

fn error_response(err: RemoteError) -> (u16, &'static str, serde_json::Value) {
    let (status, reason) = match err.code.as_str() {
        "invalidRequest" => (400, "Bad Request"),
        "unauthorized" => (401, "Unauthorized"),
        "forbidden" => (403, "Forbidden"),
        "notFound" => (404, "Not Found"),
        "upgradeRequired" => (426, "Upgrade Required"),
        "rateLimited" => (429, "Too Many Requests"),
        "unavailable" => (503, "Service Unavailable"),
        _ => (500, "Internal Server Error"),
    };
    (status, reason, err.to_error_json())
}

async fn write_json_response<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: u16,
    reason: &str,
    body: &serde_json::Value,
) -> std::io::Result<()> {
    let payload = serde_json::to_vec(body).unwrap_or_else(|_| {
        b"{\"ok\":false,\"error\":{\"code\":\"internal\",\"message\":\"json encode failed\",\"retryable\":false}}".to_vec()
    });
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&payload).await?;
    stream.shutdown().await
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    #[tokio::test]
    async fn slowloris_stalled_request_times_out_with_408() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let client_task = tokio::spawn(async move {
            let mut client = TcpStream::connect(addr).await.expect("connect");
            let _ = client
                .write_all(b"GET /status HTTP/1.1\r\nHost: localhost")
                .await;
            // Intentionally stall without sending `\r\n\r\n`
            tokio::time::sleep(Duration::from_millis(400)).await;
        });

        let (mut server_stream, _) = listener.accept().await.expect("accept");
        let err = read_http_request_with_timeout(&mut server_stream, Duration::from_millis(80))
            .await
            .err()
            .expect("stalled request must time out");
        assert_eq!(err.0, 408);
        assert_eq!(err.1, "Request Timeout");
        let _ = client_task.await;
    }

    #[tokio::test]
    async fn shutdown_drains_inflight_dispatch_connections_gracefully() {
        struct SlowAckHandler {
            started: Arc<tokio::sync::Notify>,
            release: Arc<std::sync::atomic::AtomicBool>,
        }

        impl RemoteCommandHandler for SlowAckHandler {
            fn handle(
                &self,
                _device_id: &str,
                _request: serde_json::Value,
            ) -> Result<serde_json::Value, RemoteError> {
                self.started.notify_one();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !self.release.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(serde_json::json!({ "status": "drained" }))
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let manager = Arc::new(RemoteControlManager::open_in_dir(dir.path()).unwrap());
        manager.set_host_enabled(true).unwrap();

        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handler = Arc::new(SlowAckHandler {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        });

        let handle = start_bridge(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            Arc::clone(&manager),
            handler,
        )
        .await
        .expect("start bridge");
        let base_url = handle.bridge_url();
        let addr = handle.local_addr();
        let client = reqwest::Client::new();

        let ticket = manager.start_pairing(&base_url).unwrap();
        let pair_json: serde_json::Value = client
            .post(format!("{base_url}/pair"))
            .json(&serde_json::json!({
                "ticketId": ticket.ticket_id,
                "challenge": ticket.challenge,
                "deviceName": "Drain Device",
                "protocolVersion": 1,
                "androidEndpoint": { "endpointId": "dev-drain" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let bearer = pair_json["authToken"].as_str().unwrap().to_owned();

        let body = serde_json::to_vec(&serde_json::json!({
            "id": "cmd-drain-1",
            "protocolVersion": 1,
            "sentAt": 1,
            "deviceId": "dev-drain",
            "request": { "type": "ping" }
        }))
        .unwrap();
        let timestamp = unix_ms();
        let signature = crate::sign_remote_request(&bearer, timestamp, &body);
        let req_bytes = format!(
            "POST /dispatch HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\nX-Lilia-Timestamp: {timestamp}\r\nX-Lilia-Signature: {signature}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );

        let client_fut = tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(req_bytes.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
            let mut resp = Vec::new();
            stream.read_to_end(&mut resp).await.unwrap();
            String::from_utf8_lossy(&resp).into_owned()
        });

        started.notified().await;
        assert!(handle.active_connections() >= 1);

        let release_clone = Arc::clone(&release);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            release_clone.store(true, Ordering::Release);
        });

        handle.shutdown().await;
        let response = client_fut.await.unwrap();
        assert!(
            response.contains("HTTP/1.1 200 OK") && response.contains("drained"),
            "expected drained 200 OK response, got: {response}"
        );
    }

    #[tokio::test]
    async fn sse_parser_handles_events_and_reconnect() {
        struct NoopHandler;
        impl RemoteCommandHandler for NoopHandler {
            fn handle(
                &self,
                _device_id: &str,
                _request: serde_json::Value,
            ) -> Result<serde_json::Value, RemoteError> {
                Ok(serde_json::json!({ "ok": true }))
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let manager = Arc::new(RemoteControlManager::open_in_dir(dir.path()).unwrap());
        manager.set_host_enabled(true).unwrap();

        let handle = start_bridge(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            Arc::clone(&manager),
            Arc::new(NoopHandler),
        )
        .await
        .expect("loopback bridge");
        let base_url = handle.bridge_url();
        let addr = handle.local_addr();
        let client = reqwest::Client::new();
        let ticket = manager.start_pairing(&base_url).unwrap();
        let pair_json: serde_json::Value = client
            .post(format!("{base_url}/pair"))
            .json(&serde_json::json!({
                "ticketId": ticket.ticket_id,
                "challenge": ticket.challenge,
                "deviceName": "SSE Probe",
                "protocolVersion": 1,
                "androidEndpoint": { "endpointId": "dev-sse" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let bearer = pair_json["authToken"].as_str().unwrap().to_owned();

        let ev1 = manager.publish_event("task.updated", Some("t1".into()), None, serde_json::json!({ "seq": 1 }));
        let _ev2 = manager.publish_event("turn.completed", Some("t1".into()), None, serde_json::json!({ "seq": 2 }));

        let mut stream = TcpStream::connect(addr).await.unwrap();
        let timestamp = unix_ms();
        let signature = crate::sign_remote_request(&bearer, timestamp, b"");
        let req = format!(
            "GET /events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\nX-Lilia-Timestamp: {timestamp}\r\nX-Lilia-Signature: {signature}\r\nLast-Event-ID: {}\r\nConnection: keep-alive\r\n\r\n",
            ev1.id
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw_buf = [0u8; 4096];
        let mut text = String::new();
        let mut parsed = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && parsed.is_empty() {
            if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(250), stream.read(&mut raw_buf)).await {
                if n == 0 {
                    break;
                }
                let chunk = String::from_utf8_lossy(&raw_buf[..n]);
                let body_part = if text.is_empty() {
                    if let Some((_, b)) = chunk.split_once("\r\n\r\n") {
                        b.to_owned()
                    } else {
                        String::new()
                    }
                } else {
                    chunk.into_owned()
                };
                parsed.extend(parse_sse_stream_chunk(&mut text, &body_part));
            }
        }
        assert!(
            parsed.iter().any(|f| f.event == "turn.completed"),
            "expected replayed turn.completed frame after Last-Event-ID, got: {parsed:?}"
        );
        drop(stream);
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn a_client_ahead_of_the_clock_gets_the_events_there_are_and_new_ones() {
        use serde_json::Value;

        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(RemoteControlManager::open_in_dir(dir.path()).unwrap());
        manager.set_host_enabled(true).unwrap();
        let handler = |_: &str, request: Value| -> Result<Value, RemoteError> { Ok(request) };
        let handle = start_bridge(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            Arc::clone(&manager),
            Arc::new(handler),
        )
        .await
        .unwrap();
        let addr = handle.local_addr();
        let ticket = manager.start_pairing(&handle.bridge_url()).unwrap();
        let paired: Value = reqwest::Client::new()
            .post(format!("{}/pair", handle.bridge_url()))
            .json(&serde_json::json!({
                "ticketId": ticket.ticket_id,
                "challenge": ticket.challenge,
                "deviceName": "Probe",
                "protocolVersion": 1,
                "androidEndpoint": { "endpointId": "probe" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let bearer = paired["authToken"].as_str().unwrap();
        let publish = |kind| manager.publish_event(kind, None, None, Value::Null).id;
        let next = publish("test.before") + 1;

        for ahead in [next, next + 3_600_000] {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let timestamp = unix_ms();
            let signature = crate::sign_remote_request(bearer, timestamp, b"");
            let request = format!(
                "GET /events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\n\
                 X-Lilia-Timestamp: {timestamp}\r\nX-Lilia-Signature: {signature}\r\n\
                 Last-Event-ID: {ahead}\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut received = String::new();
            for wanted in ["test.before", "test.live"] {
                let read = async {
                    let mut buffer = [0u8; 4096];
                    while !received.contains(wanted) {
                        let count = stream.read(&mut buffer).await.unwrap();
                        assert_ne!(count, 0, "{received}");
                        received.push_str(&String::from_utf8_lossy(&buffer[..count]));
                    }
                };
                let in_time = tokio::time::timeout(Duration::from_secs(20), read).await;
                assert!(in_time.is_ok(), "no {wanted}");
                if wanted == "test.before" {
                    // The next connection is ahead of this one too.
                    publish("test.live");
                }
            }
        }
        handle.shutdown().await;
    }
}
