use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use url::form_urlencoded;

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
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// Configuration options for the local remote-control HTTP/SSE bridge.
#[derive(Clone, Debug)]
pub struct RemoteBridgeConfig {
    pub sse_heartbeat_interval: Duration,
    pub pair_rate_limit_per_window: usize,
    pub dispatch_rate_limit_per_window: usize,
    pub rate_limit_window: Duration,
}

impl Default for RemoteBridgeConfig {
    fn default() -> Self {
        Self {
            sse_heartbeat_interval: Duration::from_millis(DEFAULT_SSE_HEARTBEAT_MS),
            pair_rate_limit_per_window: DEFAULT_PAIR_RATE_LIMIT_PER_MIN,
            dispatch_rate_limit_per_window: DEFAULT_DISPATCH_RATE_LIMIT_PER_MIN,
            rate_limit_window: DEFAULT_RATE_LIMIT_WINDOW,
        }
    }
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
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl RemoteBridgeHandle {
    /// Returns the bound local socket address (useful when binding `127.0.0.1:0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the canonical HTTP base URL (`http://<ip>:<port>`) for pairing.
    pub fn bridge_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    /// Signals the accept loop and active SSE streams to stop and waits for shutdown.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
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
    handler.on_bridge_attached(&manager);

    let listener = TcpListener::bind(addr)
        .await
        .map_err(|err| RemoteError::internal(format!("failed to bind bridge on {addr}: {err}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|err| RemoteError::internal(format!("failed to read bridge local_addr: {err}")))?;
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let rate_limiter = Arc::new(SlidingWindowRateLimiter::new(&config));

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, peer)) => {
                            let mgr = Arc::clone(&manager);
                            let cmd_handler = Arc::clone(&handler);
                            let conn_shutdown = shutdown_rx.clone();
                            let conn_config = config.clone();
                            let conn_limiter = Arc::clone(&rate_limiter);
                            tokio::spawn(async move {
                                handle_connection(
                                    stream,
                                    peer.ip(),
                                    mgr,
                                    cmd_handler,
                                    conn_config,
                                    conn_limiter,
                                    conn_shutdown,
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
    });

    Ok(RemoteBridgeHandle {
        local_addr,
        shutdown_tx,
        task: Some(task),
    })
}

async fn handle_connection(
    mut stream: TcpStream,
    peer_ip: IpAddr,
    manager: Arc<RemoteControlManager>,
    handler: Arc<dyn RemoteCommandHandler>,
    config: RemoteBridgeConfig,
    rate_limiter: Arc<SlidingWindowRateLimiter>,
    shutdown_rx: watch::Receiver<bool>,
) {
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

    let (status, reason, body) = route_request(req, peer_ip, manager, handler, rate_limiter).await;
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

async fn read_http_request(
    stream: &mut TcpStream,
) -> Result<ParsedHttpRequest, (u16, &'static str, RemoteError)> {
    read_http_request_with_timeout(stream, DEFAULT_REQUEST_READ_TIMEOUT).await
}

async fn read_http_request_with_timeout(
    stream: &mut TcpStream,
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

async fn handle_sse_events(
    mut stream: TcpStream,
    req: ParsedHttpRequest,
    manager: Arc<RemoteControlManager>,
    config: RemoteBridgeConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let auth = req.auth_headers();
    let query_device_id = req.query.get("deviceId").cloned();
    let task_filter = req
        .query
        .get("taskId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let last_event_id = req.last_event_id();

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
            if event_matches_task_filter(&missed, task_filter.as_deref()) {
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

    let (mut read_half, mut write_half) = stream.into_split();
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
                        if !event_matches_task_filter(&ev, task_filter.as_deref()) {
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

fn event_matches_task_filter(event: &RemoteBridgeEvent, task_filter: Option<&str>) -> bool {
    match (task_filter, event.task_id.as_deref()) {
        (None, _) => true,
        (Some(_), None) => true,
        (Some(target), Some(ev_task)) => target == ev_task,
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
        "rateLimited" => (429, "Too Many Requests"),
        "unavailable" => (503, "Service Unavailable"),
        _ => (500, "Internal Server Error"),
    };
    (status, reason, err.to_error_json())
}

async fn write_json_response(
    stream: &mut TcpStream,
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
    stream.flush().await
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
