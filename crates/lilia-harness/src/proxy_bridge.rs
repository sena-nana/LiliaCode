use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, Url};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use crate::HarnessError;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_REQUEST_BODY_BYTES: usize = 32 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const SOCKET_READ_TIMEOUT: Duration = Duration::from_secs(30);
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_IDLE_READ_TIMEOUT: Duration = Duration::from_secs(120);

/// Returns `true` when `endpoint` is a plain `http://` URL targeting a non-loopback host
/// (e.g., a LAN IP or hostname), which Mutsuki's built-in HTTP adapters reject unless bridged
/// through a local loopback reverse proxy.
pub fn is_non_loopback_http_endpoint(endpoint: &str) -> bool {
    let Ok(url) = Url::parse(endpoint.trim()) else {
        return false;
    };
    if !url.scheme().eq_ignore_ascii_case("http") {
        return false;
    }
    !is_loopback_host(url.host_str())
}

fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(raw) = host else {
        return false;
    };
    let clean = raw.trim().trim_start_matches('[').trim_end_matches(']');
    clean.eq_ignore_ascii_case("localhost") || clean == "127.0.0.1" || clean == "::1"
}

/// Lightweight local loopback HTTP/1.1 streaming reverse proxy (`127.0.0.1:0`) backed by
/// async `reqwest::Client`.
///
/// Enables Mutsuki's strict HTTPS/loopback adapters to route through configured `http://`,
/// `https://`, or `socks5://`/`socks5h://` proxies AND non-loopback `http://` LAN endpoints,
/// while streaming SSE chunks incrementally via `Transfer-Encoding: chunked` with per-chunk
/// idle timeout (no total request duration cap) and graceful retirement for in-flight streams.
pub struct LocalProxyBridge {
    addr: SocketAddr,
    local_endpoint: String,
    accept_shutdown: Arc<AtomicBool>,
    stream_abort: Arc<AtomicBool>,
    accept_notify: Arc<Notify>,
    driver_thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for LocalProxyBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalProxyBridge")
            .field("addr", &self.addr)
            .field("local_endpoint", &self.local_endpoint)
            .finish_non_exhaustive()
    }
}

impl LocalProxyBridge {
    /// Starts a loopback proxy bridge targeting `upstream_endpoint` (optionally via `proxy_url`).
    pub fn start(upstream_endpoint: &str, proxy_url: Option<&str>) -> Result<Self, HarnessError> {
        let upstream = Url::parse(upstream_endpoint.trim()).map_err(|err| {
            HarnessError::Agent(format!(
                "invalid upstream endpoint `{upstream_endpoint}`: {err}"
            ))
        })?;
        let scheme = upstream.scheme().to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(HarnessError::Agent(format!(
                "upstream endpoint `{upstream_endpoint}` must use http:// or https://"
            )));
        }
        let host = upstream.host_str().ok_or_else(|| {
            HarnessError::Agent(format!(
                "upstream endpoint `{upstream_endpoint}` is missing a host"
            ))
        })?;
        let host_authority = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let upstream_origin = match upstream.port() {
            Some(port) => format!("{scheme}://{host_authority}:{port}"),
            None => format!("{scheme}://{host_authority}"),
        };
        let upstream_base_path = upstream.path().trim_end_matches('/').to_owned();
        let upstream_base_query = upstream
            .query()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_owned);

        let mut client_builder = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        if let Some(raw_proxy) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
            crate::provider_config::validate_proxy_url(raw_proxy)?;
            let proxy = reqwest::Proxy::all(raw_proxy).map_err(|err| {
                HarnessError::Agent(format!("invalid proxy_url `{raw_proxy}`: {err}"))
            })?;
            client_builder = client_builder.proxy(proxy);
        } else {
            client_builder = client_builder.no_proxy();
        }
        let client = client_builder.build().map_err(|err| {
            HarnessError::Agent(format!("failed building proxy HTTP client: {err}"))
        })?;

        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        std_listener.set_nonblocking(true)?;
        let addr = std_listener.local_addr()?;
        let local_endpoint = if upstream_base_path.is_empty() {
            format!("http://{addr}")
        } else {
            format!("http://{addr}{upstream_base_path}")
        };

        let accept_shutdown = Arc::new(AtomicBool::new(false));
        let stream_abort = Arc::new(AtomicBool::new(false));
        let accept_notify = Arc::new(Notify::new());
        let accept_shutdown_loop = Arc::clone(&accept_shutdown);
        let stream_abort_loop = Arc::clone(&stream_abort);
        let accept_notify_loop = Arc::clone(&accept_notify);
        let target_cfg = Arc::new(UpstreamTarget {
            origin: upstream_origin,
            base_path: upstream_base_path,
            base_query: upstream_base_query,
            client,
        });

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let driver_thread = thread::Builder::new()
            .name(format!("lilia-proxy-bridge-{}", addr.port()))
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.to_string()));
                        return;
                    }
                };
                rt.block_on(async move {
                    let listener = match TcpListener::from_std(std_listener) {
                        Ok(l) => l,
                        Err(err) => {
                            let _ = ready_tx.send(Err(err.to_string()));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    let mut inflight = Vec::new();
                    loop {
                        if accept_shutdown_loop.load(Ordering::Acquire) {
                            break;
                        }
                        tokio::select! {
                            _ = accept_notify_loop.notified() => {
                                if accept_shutdown_loop.load(Ordering::Acquire) {
                                    break;
                                }
                            }
                            accepted = listener.accept() => {
                                match accepted {
                                    Ok((stream, _)) => {
                                        if accept_shutdown_loop.load(Ordering::Acquire) {
                                            break;
                                        }
                                        let target = Arc::clone(&target_cfg);
                                        let abort = Arc::clone(&stream_abort_loop);
                                        inflight.retain(|h: &tokio::task::JoinHandle<()>| !h.is_finished());
                                        inflight.push(tokio::spawn(async move {
                                            let _ = handle_connection(stream, &target, &abort).await;
                                        }));
                                    }
                                    Err(_) => {
                                        tokio::time::sleep(Duration::from_millis(10)).await;
                                    }
                                }
                            }
                        }
                    }
                    if !stream_abort_loop.load(Ordering::Acquire) {
                        for handle in inflight {
                            let _ = handle.await;
                        }
                    }
                });
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => return Err(HarnessError::Agent(msg)),
            Err(_) => {
                return Err(HarnessError::Agent(
                    "proxy bridge driver thread exited before ready".into(),
                ));
            }
        }

        Ok(Self {
            addr,
            local_endpoint,
            accept_shutdown,
            stream_abort,
            accept_notify,
            driver_thread: Some(driver_thread),
        })
    }

    /// Stops accepting new connections while letting already-active SSE streams drain naturally.
    pub fn retire(&self) {
        self.accept_shutdown.store(true, Ordering::Release);
        self.accept_notify.notify_waiters();
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn local_origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn local_endpoint(&self) -> &str {
        &self.local_endpoint
    }
}

impl Drop for LocalProxyBridge {
    fn drop(&mut self) {
        self.stream_abort.store(true, Ordering::Release);
        self.accept_shutdown.store(true, Ordering::Release);
        self.accept_notify.notify_waiters();
        if let Some(handle) = self.driver_thread.take() {
            let _ = handle.join();
        }
    }
}

struct UpstreamTarget {
    origin: String,
    base_path: String,
    base_query: Option<String>,
    client: Client,
}

impl UpstreamTarget {
    fn resolve_target_url(&self, raw_target: &str) -> String {
        let path_and_query =
            if raw_target.starts_with("http://") || raw_target.starts_with("https://") {
                Url::parse(raw_target)
                    .map(|u| {
                        let mut out = u.path().to_owned();
                        if let Some(q) = u.query() {
                            out.push('?');
                            out.push_str(q);
                        }
                        out
                    })
                    .unwrap_or_else(|_| "/".to_owned())
            } else if raw_target.starts_with('/') {
                raw_target.to_owned()
            } else {
                format!("/{raw_target}")
            };

        let (path_only, incoming_query) = match path_and_query.split_once('?') {
            Some((p, q)) => (p, Some(q).filter(|s| !s.is_empty())),
            None => (path_and_query.as_str(), None),
        };
        let needs_base_prefix = !self.base_path.is_empty()
            && path_only != self.base_path
            && !path_only.starts_with(&format!("{}/", self.base_path));
        let merged_query = merge_query_strings(self.base_query.as_deref(), incoming_query);
        let mut out = if needs_base_prefix {
            format!("{}{}{}", self.origin, self.base_path, path_only)
        } else {
            format!("{}{}", self.origin, path_only)
        };
        if let Some(query) = merged_query {
            out.push('?');
            out.push_str(&query);
        }
        out
    }
}

fn merge_query_strings(base: Option<&str>, incoming: Option<&str>) -> Option<String> {
    let base = base.map(str::trim).filter(|s| !s.is_empty());
    let incoming = incoming.map(str::trim).filter(|s| !s.is_empty());
    match (base, incoming) {
        (None, None) => None,
        (Some(b), None) => Some(b.to_owned()),
        (None, Some(i)) => Some(i.to_owned()),
        (Some(b), Some(i)) => {
            let incoming_keys: HashSet<&str> = i
                .split('&')
                .filter(|seg| !seg.is_empty())
                .map(|seg| seg.split_once('=').map_or(seg, |(k, _)| k))
                .collect();
            let mut merged: Vec<&str> = b
                .split('&')
                .filter(|seg| !seg.is_empty())
                .filter(|seg| {
                    let key = seg.split_once('=').map_or(*seg, |(k, _)| k);
                    !incoming_keys.contains(key)
                })
                .collect();
            merged.extend(i.split('&').filter(|seg| !seg.is_empty()));
            if merged.is_empty() {
                None
            } else {
                Some(merged.join("&"))
            }
        }
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    target: &UpstreamTarget,
    stream_abort: &AtomicBool,
) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    let (read_half, mut write_half) = stream.split();
    let mut reader = BufReader::new(read_half);

    let parsed = match tokio::time::timeout(
        SOCKET_READ_TIMEOUT,
        read_http_request(&mut reader, &mut write_half),
    )
    .await
    {
        Ok(Ok(Some(req))) => req,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(err)) => {
            if matches!(
                err.kind(),
                std::io::ErrorKind::InvalidData | std::io::ErrorKind::UnexpectedEof
            ) {
                let msg = err.to_string();
                let (code, reason) = if msg.contains("exceeds") {
                    (413, "Payload Too Large")
                } else {
                    (400, "Bad Request")
                };
                let _ = write_simple_error(&mut write_half, code, reason, &msg).await;
            }
            return Err(err);
        }
        Err(_) => return Ok(()),
    };
    let (method_str, raw_target, headers, body) = parsed;

    let method = match Method::from_bytes(method_str.as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            return write_simple_error(&mut write_half, 400, "Bad Request", "invalid HTTP method")
                .await;
        }
    };
    let is_head = method == Method::HEAD;
    let target_url = target.resolve_target_url(&raw_target);

    let mut req_builder = target.client.request(method, &target_url).headers(headers);
    if !body.is_empty() {
        req_builder = req_builder.body(body);
    }

    let mut upstream_resp =
        match tokio::time::timeout(UPSTREAM_IDLE_READ_TIMEOUT, req_builder.send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                return write_simple_error(
                    &mut write_half,
                    502,
                    "Bad Gateway",
                    &format!("upstream proxy request failed: {err}"),
                )
                .await;
            }
            Err(_) => {
                return write_simple_error(
                    &mut write_half,
                    504,
                    "Gateway Timeout",
                    "upstream proxy response headers timed out",
                )
                .await;
            }
        };

    let status = upstream_resp.status();
    let reason = status.canonical_reason().unwrap_or("OK");
    let mut header_block = format!("HTTP/1.1 {} {reason}\r\n", status.as_u16());

    let conn_tokens = connection_header_tokens(upstream_resp.headers());
    for (name, val) in upstream_resp.headers() {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop_header(&lower, &conn_tokens)
            || lower == "content-length"
            || lower == "transfer-encoding"
        {
            continue;
        }
        if let Ok(val_str) = val.to_str() {
            header_block.push_str(name.as_str());
            header_block.push_str(": ");
            header_block.push_str(val_str);
            header_block.push_str("\r\n");
        }
    }

    let no_body = is_head
        || status.as_u16() == 204
        || status.as_u16() == 304
        || (100..200).contains(&status.as_u16());
    if no_body {
        header_block.push_str("Connection: close\r\n\r\n");
        tokio::time::timeout(
            SOCKET_WRITE_TIMEOUT,
            write_half.write_all(header_block.as_bytes()),
        )
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "write timeout"))??;
        write_half.flush().await?;
        return Ok(());
    }

    header_block.push_str("Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
    tokio::time::timeout(
        SOCKET_WRITE_TIMEOUT,
        write_half.write_all(header_block.as_bytes()),
    )
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "write timeout"))??;
    write_half.flush().await?;

    loop {
        if stream_abort.load(Ordering::Acquire) {
            break;
        }
        match tokio::time::timeout(UPSTREAM_IDLE_READ_TIMEOUT, upstream_resp.chunk()).await {
            Ok(Ok(None)) => {
                let _ = write_half.write_all(b"0\r\n\r\n").await;
                let _ = write_half.flush().await;
                break;
            }
            Ok(Ok(Some(chunk))) => {
                if chunk.is_empty() {
                    continue;
                }
                let chunk_hdr = format!("{:x}\r\n", chunk.len());
                if tokio::time::timeout(SOCKET_WRITE_TIMEOUT, async {
                    write_half.write_all(chunk_hdr.as_bytes()).await?;
                    write_half.write_all(&chunk).await?;
                    write_half.write_all(b"\r\n").await?;
                    write_half.flush().await
                })
                .await
                .is_err()
                {
                    break;
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    Ok(())
}

type ParsedHttpRequest = (String, String, HeaderMap, Vec<u8>);

async fn read_line_bounded<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return String::from_utf8(buf).map(Some).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid UTF-8 in HTTP line",
                )
            });
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "HTTP line exceeds maximum allowed size",
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return String::from_utf8(buf).map(Some).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid UTF-8 in HTTP line",
                )
            });
        }
        let len = available.len();
        if buf.len() + len > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP line exceeds maximum allowed size",
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

async fn read_http_request<R: tokio::io::AsyncBufRead + Unpin, W: AsyncWriteExt + Unpin>(
    reader: &mut R,
    writer: &mut W,
) -> std::io::Result<Option<ParsedHttpRequest>> {
    let Some(request_line) = read_line_bounded(reader, MAX_HEADER_BYTES).await? else {
        return Ok(None);
    };
    let trimmed_line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed_line.split_whitespace();
    let Some(method) = parts.next() else {
        return Ok(None);
    };
    let Some(target) = parts.next() else {
        return Ok(None);
    };

    let mut raw_headers: Vec<(String, String)> = Vec::new();
    let mut header_bytes = request_line.len();
    loop {
        let remaining = MAX_HEADER_BYTES.saturating_sub(header_bytes);
        if remaining == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP request headers exceed maximum allowed size",
            ));
        }
        let Some(line) = read_line_bounded(reader, remaining).await? else {
            break;
        };
        header_bytes += line.len();
        let clean = line.trim_end_matches(['\r', '\n']);
        if clean.is_empty() {
            break;
        }
        if let Some((k, v)) = clean.split_once(':') {
            raw_headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }

    let mut expect_100 = false;
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut conn_tokens: HashSet<String> = HashSet::new();
    for (k, v) in &raw_headers {
        let lower = k.to_ascii_lowercase();
        if lower == "connection" {
            for token in v.split(',') {
                let t = token.trim().to_ascii_lowercase();
                if !t.is_empty() {
                    conn_tokens.insert(t);
                }
            }
        } else if lower == "expect" && v.eq_ignore_ascii_case("100-continue") {
            expect_100 = true;
        } else if lower == "content-length" {
            let len = v.parse::<usize>().map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid Content-Length")
            })?;
            content_length = Some(len);
        } else if lower == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
            is_chunked = true;
        }
    }

    if !is_chunked
        && let Some(len) = content_length
        && len > MAX_REQUEST_BODY_BYTES
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "HTTP request body exceeds maximum allowed size",
        ));
    }

    if expect_100 {
        writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        writer.flush().await?;
    }

    let body = if is_chunked {
        read_chunked_body(reader).await?
    } else if let Some(len) = content_length {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).await?;
        buf
    } else {
        Vec::new()
    };

    let mut headers = HeaderMap::new();
    for (k, v) in raw_headers {
        let lower = k.to_ascii_lowercase();
        if is_hop_by_hop_header(&lower, &conn_tokens)
            || lower == "host"
            || lower == "content-length"
        {
            continue;
        }
        if let (Ok(hname), Ok(hval)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            headers.append(hname, hval);
        }
    }

    Ok(Some((method.to_owned(), target.to_owned(), headers, body)))
}

async fn read_chunked_body<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(size_line) = read_line_bounded(reader, MAX_HEADER_BYTES).await? else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "premature EOF while reading chunk size",
            ));
        };
        let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_part, 16).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid chunk size")
        })?;
        if size == 0 {
            loop {
                let Some(trailer) = read_line_bounded(reader, MAX_HEADER_BYTES).await? else {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "premature EOF while reading chunk trailers",
                    ));
                };
                if trailer.trim().is_empty() {
                    break;
                }
            }
            break;
        }
        let next_len = out.len().checked_add(size).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP chunked request body exceeds maximum allowed size",
            )
        })?;
        if next_len > MAX_REQUEST_BODY_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP chunked request body exceeds maximum allowed size",
            ));
        }
        let mut chunk = vec![0u8; size];
        reader.read_exact(&mut chunk).await?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).await?;
        if crlf != *b"\r\n" {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid chunk terminator",
            ));
        }
    }
    Ok(out)
}

fn connection_header_tokens(headers: &HeaderMap) -> HashSet<String> {
    let mut tokens = HashSet::new();
    for val in headers.get_all("connection") {
        if let Ok(s) = val.to_str() {
            for item in s.split(',') {
                let t = item.trim().to_ascii_lowercase();
                if !t.is_empty() {
                    tokens.insert(t);
                }
            }
        }
    }
    tokens
}

fn is_hop_by_hop_header(lower_name: &str, connection_tokens: &HashSet<String>) -> bool {
    matches!(
        lower_name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
    ) || connection_tokens.contains(lower_name)
}

async fn write_simple_error<W: AsyncWriteExt + Unpin>(
    stream: &mut W,
    code: u16,
    reason: &str,
    message: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}",
        message.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener as StdTcpListener, TcpStream as StdTcpStream};
    use std::time::Instant;

    #[test]
    fn proxy_bridge_supports_socks_preserves_query_disables_redirects_and_bounds_body() {
        // 1. Accept socks5:// / socks5h:// and reject unsupported schemes upfront.
        let socks_bridge =
            LocalProxyBridge::start("http://127.0.0.1:9999/v1", Some("socks5://127.0.0.1:1080"))
                .expect("socks5 proxy should be supported");
        drop(socks_bridge);

        let err = LocalProxyBridge::start("http://127.0.0.1:9999/v1", Some("ftp://127.0.0.1:21"))
            .expect_err("unsupported proxy scheme should be rejected");
        assert!(err.to_string().contains("socks5://"));

        // 2. IPv6 formatting helper must not double-bracket `[::1]`.
        let bridge_v6 = LocalProxyBridge::start("http://[::1]:59999/v1?api-version=2025-01", None)
            .expect("start IPv6 bridge");
        assert!(!bridge_v6.local_addr().to_string().contains("[["));
        let drop_start = Instant::now();
        drop(bridge_v6);
        assert!(
            drop_start.elapsed() < Duration::from_secs(2),
            "Drop should finish quickly without hanging"
        );

        // 3. Preserve upstream query params, disable redirects, and enforce body size / chunked EOF.
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind upstream");
        let port = listener.local_addr().unwrap().port();
        let seen_targets = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen_targets);
        let upstream_handle = thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.expect("accept");
                let mut buf = [0_u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let target = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                seen_srv.lock().unwrap().push(target.clone());
                if target.starts_with("/v1/redir") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/should-not-follow\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                } else {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                    );
                }
            }
        });

        let bridge = LocalProxyBridge::start(
            &format!("http://127.0.0.1:{port}/v1?api-version=2025-01"),
            None,
        )
        .expect("start bridge");

        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let resp = client
            .get(format!(
                "{}/chat/completions?stream=true",
                bridge.local_endpoint()
            ))
            .send()
            .expect("GET chat/completions");
        assert_eq!(resp.status().as_u16(), 200);

        let redir = client
            .get(format!("{}/redir", bridge.local_endpoint()))
            .send()
            .expect("GET redir");
        assert_eq!(redir.status().as_u16(), 302);

        // Oversized Content-Length (>32 MiB) -> 413 Payload Too Large.
        let mut raw_oversize = StdTcpStream::connect(bridge.local_addr()).unwrap();
        write!(
            raw_oversize,
            "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
            MAX_REQUEST_BODY_BYTES + 1
        )
        .unwrap();
        let mut status_buf = String::new();
        let _ = raw_oversize.read_to_string(&mut status_buf);
        assert!(status_buf.contains("413"), "got: {status_buf}");

        // Premature chunked EOF -> 400 Bad Request (never forwarded as complete).
        let mut raw_chunked = StdTcpStream::connect(bridge.local_addr()).unwrap();
        write!(
            raw_chunked,
            "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n"
        )
        .unwrap();
        let _ = raw_chunked.shutdown(std::net::Shutdown::Write);
        let mut chunk_resp = String::new();
        let _ = raw_chunked.read_to_string(&mut chunk_resp);
        assert!(chunk_resp.contains("400"), "got: {chunk_resp}");

        drop(bridge);
        let _ = upstream_handle.join();
        let recorded = seen_targets.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert_eq!(
            recorded[0],
            "/v1/chat/completions?api-version=2025-01&stream=true"
        );
        assert_eq!(recorded[1], "/v1/redir?api-version=2025-01");
    }
}
