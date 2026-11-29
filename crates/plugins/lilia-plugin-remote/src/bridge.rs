use std::net::SocketAddr;
use std::sync::Arc;

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::manager::RemoteControlManager;
use crate::protocol::{
    BridgePublicStatus, PairDeviceInput, PairedDeviceSummary, RemoteCommandHandler,
    RemoteDispatchEnvelope, RemoteError,
};

/// Maximum HTTP request body size accepted by the local bridge (1 MiB).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// Running local HTTP/1.1 JSON bridge handle.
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

    /// Signals the accept loop to stop and waits for the server task to finish.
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

/// Starts the lightweight async HTTP/1.1 JSON bridge on `addr`.
pub async fn start_bridge(
    addr: SocketAddr,
    manager: Arc<RemoteControlManager>,
    handler: Arc<dyn RemoteCommandHandler>,
) -> Result<RemoteBridgeHandle, RemoteError> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|err| RemoteError::internal(format!("failed to bind bridge on {addr}: {err}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|err| RemoteError::internal(format!("failed to read bridge local_addr: {err}")))?;
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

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
                        Ok((stream, _peer)) => {
                            let mgr = Arc::clone(&manager);
                            let cmd_handler = Arc::clone(&handler);
                            tokio::spawn(async move {
                                handle_connection(stream, mgr, cmd_handler).await;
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
    manager: Arc<RemoteControlManager>,
    handler: Arc<dyn RemoteCommandHandler>,
) {
    let req = match read_http_request(&mut stream).await {
        Ok(req) => req,
        Err((status, reason, err)) => {
            let _ = write_json_response(&mut stream, status, reason, &err.to_error_json()).await;
            return;
        }
    };

    let (status, reason, body) = route_request(req, manager, handler).await;
    let _ = write_json_response(&mut stream, status, reason, &body).await;
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    body: Vec<u8>,
}

async fn read_http_request(
    stream: &mut TcpStream,
) -> Result<ParsedHttpRequest, (u16, &'static str, RemoteError)> {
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
        let read = stream.read(&mut chunk).await.map_err(|err| {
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
    let path = raw_target
        .split('?')
        .next()
        .unwrap_or(raw_target)
        .to_string();

    let mut content_length: usize = 0;
    let mut is_chunked = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse::<usize>().map_err(|_| {
                    (
                        400,
                        "Bad Request",
                        RemoteError::invalid_request("invalid Content-Length header"),
                    )
                })?;
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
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
        // Keep exact content_length bytes; ignore trailing bytes if any.
        let body = buf[body_start..body_start + content_length].to_vec();
        return Ok(ParsedHttpRequest { method, path, body });
    }

    let mut body = Vec::with_capacity(content_length);
    body.extend_from_slice(&buf[body_start..]);
    let remaining = content_length - already_read;
    if remaining > 0 {
        let mut tail = vec![0u8; remaining];
        stream.read_exact(&mut tail).await.map_err(|err| {
            (
                400,
                "Bad Request",
                RemoteError::invalid_request(format!("incomplete HTTP request body: {err}")),
            )
        })?;
        body.extend_from_slice(&tail);
    }

    Ok(ParsedHttpRequest { method, path, body })
}

async fn route_request(
    req: ParsedHttpRequest,
    manager: Arc<RemoteControlManager>,
    handler: Arc<dyn RemoteCommandHandler>,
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
            let input: PairDeviceInput = match serde_json::from_slice(&req.body) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return error_response(RemoteError::invalid_request(format!(
                        "invalid /pair JSON body: {err}"
                    )));
                }
            };
            let res = tokio::task::spawn_blocking(move || manager.pair_device(input)).await;
            match res {
                Ok(Ok(device)) => {
                    #[derive(Serialize)]
                    struct PairOk {
                        ok: bool,
                        device: PairedDeviceSummary,
                    }
                    let body =
                        serde_json::to_value(PairOk { ok: true, device }).unwrap_or_else(|err| {
                            RemoteError::internal(format!("serialization error: {err}"))
                                .to_error_json()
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
            let envelope: RemoteDispatchEnvelope = match serde_json::from_slice(&req.body) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return error_response(RemoteError::invalid_request(format!(
                        "invalid /dispatch JSON body: {err}"
                    )));
                }
            };
            let res = tokio::task::spawn_blocking(move || {
                manager.dispatch_envelope(envelope, handler.as_ref())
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
        "notFound" => (404, "Not Found"),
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
