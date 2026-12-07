use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use crate::backend::BrowserError;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Minimal synchronous RFC 6455 WebSocket client for loopback Chromium DevTools Protocol.
pub(crate) struct CdpWebSocket {
    stream: TcpStream,
    read_buf: Vec<u8>,
    mask_state: u64,
}

impl CdpWebSocket {
    pub(crate) fn connect(
        host: &str,
        port: u16,
        path: &str,
        timeout: Duration,
    ) -> Result<Self, BrowserError> {
        let addr = format!("{host}:{port}");
        let mut stream = TcpStream::connect(&addr).map_err(|err| {
            BrowserError::BackendFailure(format!("CDP WebSocket connect `{addr}` failed: {err}"))
        })?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let seq = NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = u64::from(std::process::id());
        let mut nonce = [0u8; 16];
        nonce[..8].copy_from_slice(&seq.to_le_bytes());
        nonce[8..].copy_from_slice(&pid.to_le_bytes());
        let ws_key = BASE64.encode(nonce);
        let expected_accept = websocket_accept_key(&ws_key);

        let req_path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/{path}")
        };
        let handshake = format!(
            "GET {req_path} HTTP/1.1\r\n\
             Host: {host}:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(handshake.as_bytes()).map_err(|err| {
            BrowserError::BackendFailure(format!("CDP WebSocket handshake write failed: {err}"))
        })?;
        stream.flush().map_err(|err| {
            BrowserError::BackendFailure(format!("CDP WebSocket handshake flush failed: {err}"))
        })?;

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).map_err(|err| {
            BrowserError::BackendFailure(format!("CDP WebSocket handshake read failed: {err}"))
        })?;
        if !status_line.contains("101") {
            return Err(BrowserError::BackendFailure(format!(
                "CDP WebSocket upgrade rejected: {}",
                status_line.trim()
            )));
        }

        let mut accept_header = None;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).map_err(|err| {
                BrowserError::BackendFailure(format!("CDP WebSocket header read failed: {err}"))
            })?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, val)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("sec-websocket-accept")
            {
                accept_header = Some(val.trim().to_owned());
            }
        }

        if accept_header.as_deref() != Some(expected_accept.as_str()) {
            return Err(BrowserError::BackendFailure(
                "CDP WebSocket Sec-WebSocket-Accept mismatch".to_owned(),
            ));
        }

        let leftover = reader.buffer().to_vec();
        let stream = reader.into_inner();
        Ok(Self {
            stream,
            read_buf: leftover,
            mask_state: seq
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .wrapping_add(pid | 1),
        })
    }

    pub(crate) fn send_text(&mut self, payload: &str) -> Result<(), BrowserError> {
        self.send_frame(0x1, payload.as_bytes())
    }

    fn send_pong(&mut self, payload: &[u8]) -> Result<(), BrowserError> {
        self.send_frame(0xA, payload)
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), BrowserError> {
        let len = payload.len();
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | (opcode & 0x0F));
        if len < 126 {
            header.push(0x80 | (len as u8));
        } else if len <= 65535 {
            header.push(0x80 | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(0x80 | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }

        // xorshift64 masking key (client-to-server frames MUST be masked per RFC 6455).
        self.mask_state ^= self.mask_state << 13;
        self.mask_state ^= self.mask_state >> 7;
        self.mask_state ^= self.mask_state << 17;
        let mask = (self.mask_state as u32).to_be_bytes();
        header.extend_from_slice(&mask);

        let mut masked = Vec::with_capacity(len);
        for (i, byte) in payload.iter().enumerate() {
            masked.push(byte ^ mask[i & 3]);
        }

        self.stream.write_all(&header).map_err(|err| {
            BrowserError::BackendFailure(format!("CDP WebSocket header write failed: {err}"))
        })?;
        self.stream.write_all(&masked).map_err(|err| {
            BrowserError::BackendFailure(format!("CDP WebSocket payload write failed: {err}"))
        })?;
        self.stream.flush().map_err(|err| {
            BrowserError::BackendFailure(format!("CDP WebSocket flush failed: {err}"))
        })?;
        Ok(())
    }

    /// Reads the next complete text WebSocket message before `deadline`.
    /// Returns `Ok(None)` if `deadline` elapsed without a message arriving.
    pub(crate) fn read_text_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Option<String>, BrowserError> {
        let mut fragmented: Vec<u8> = Vec::new();
        let mut in_fragment = false;

        loop {
            let Some((fin, opcode, payload)) = self.read_frame_until(deadline)? else {
                if in_fragment {
                    return Err(BrowserError::BackendFailure(
                        "CDP WebSocket timed out mid-fragment".to_owned(),
                    ));
                }
                return Ok(None);
            };

            match opcode {
                0x8 => {
                    return Err(BrowserError::BackendFailure(
                        "CDP WebSocket closed by browser".to_owned(),
                    ));
                }
                0x9 => {
                    // Ping -> Pong
                    self.send_pong(&payload)?;
                }
                0xA => {
                    // Pong -> ignore
                }
                0x1 => {
                    if fin && !in_fragment {
                        let text = String::from_utf8(payload).map_err(|err| {
                            BrowserError::BackendFailure(format!(
                                "CDP WebSocket invalid UTF-8 text frame: {err}"
                            ))
                        })?;
                        return Ok(Some(text));
                    }
                    fragmented.clear();
                    fragmented.extend_from_slice(&payload);
                    in_fragment = true;
                }
                0x0 => {
                    if !in_fragment {
                        continue;
                    }
                    fragmented.extend_from_slice(&payload);
                    if fin {
                        let text =
                            String::from_utf8(std::mem::take(&mut fragmented)).map_err(|err| {
                                BrowserError::BackendFailure(format!(
                                    "CDP WebSocket invalid UTF-8 fragmented frame: {err}"
                                ))
                            })?;
                        return Ok(Some(text));
                    }
                }
                _ => {}
            }
        }
    }

    fn read_frame_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Option<(bool, u8, Vec<u8>)>, BrowserError> {
        let Some(head) = self.read_exact_until(2, deadline)? else {
            return Ok(None);
        };
        let fin = (head[0] & 0x80) != 0;
        let opcode = head[0] & 0x0F;
        let masked = (head[1] & 0x80) != 0;
        let mut len = u64::from(head[1] & 0x7F);

        if len == 126 {
            let ext = self.read_exact_until(2, deadline)?.ok_or_else(|| {
                BrowserError::BackendFailure("CDP WebSocket timeout reading 16-bit length".into())
            })?;
            len = u64::from(u16::from_be_bytes([ext[0], ext[1]]));
        } else if len == 127 {
            let ext = self.read_exact_until(8, deadline)?.ok_or_else(|| {
                BrowserError::BackendFailure("CDP WebSocket timeout reading 64-bit length".into())
            })?;
            len = u64::from_be_bytes([
                ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
        }

        let mask_key = if masked {
            let key = self.read_exact_until(4, deadline)?.ok_or_else(|| {
                BrowserError::BackendFailure("CDP WebSocket timeout reading mask key".into())
            })?;
            Some([key[0], key[1], key[2], key[3]])
        } else {
            None
        };

        let len_usize = usize::try_from(len).map_err(|_| {
            BrowserError::BackendFailure(format!("CDP WebSocket frame too large: {len}"))
        })?;
        // Cap single frame to 64 MiB to protect memory.
        if len_usize > 64 * 1024 * 1024 {
            return Err(BrowserError::BackendFailure(format!(
                "CDP WebSocket frame exceeds 64 MiB limit: {len_usize}"
            )));
        }
        let mut payload = if len_usize == 0 {
            Vec::new()
        } else {
            self.read_exact_until(len_usize, deadline)?.ok_or_else(|| {
                BrowserError::BackendFailure("CDP WebSocket timeout reading frame payload".into())
            })?
        };

        if let Some(mask) = mask_key {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i & 3];
            }
        }
        Ok(Some((fin, opcode, payload)))
    }

    fn read_exact_until(
        &mut self,
        needed: usize,
        deadline: Instant,
    ) -> Result<Option<Vec<u8>>, BrowserError> {
        let mut tmp = [0u8; 8192];
        while self.read_buf.len() < needed {
            let now = Instant::now();
            if now >= deadline {
                return if self.read_buf.is_empty() {
                    Ok(None)
                } else {
                    Err(BrowserError::BackendFailure(
                        "CDP WebSocket timed out mid-frame".to_owned(),
                    ))
                };
            }
            let remaining = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(250))
                .max(Duration::from_millis(5));
            let _ = self.stream.set_read_timeout(Some(remaining));
            match self.stream.read(&mut tmp) {
                Ok(0) => {
                    return Err(BrowserError::BackendFailure(
                        "CDP WebSocket unexpected EOF".to_owned(),
                    ));
                }
                Ok(n) => self.read_buf.extend_from_slice(&tmp[..n]),
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline && self.read_buf.is_empty() {
                        return Ok(None);
                    }
                }
                Err(err) => {
                    return Err(BrowserError::BackendFailure(format!(
                        "CDP WebSocket read failed: {err}"
                    )));
                }
            }
        }

        let out = self.read_buf.drain(..needed).collect();
        Ok(Some(out))
    }
}

/// JSON-RPC multiplexed Chromium DevTools Protocol connection.
pub(crate) struct CdpConnection {
    ws: CdpWebSocket,
    next_id: u64,
    events: VecDeque<Value>,
}

impl CdpConnection {
    pub(crate) fn connect(
        host: &str,
        port: u16,
        ws_path: &str,
        timeout: Duration,
    ) -> Result<Self, BrowserError> {
        let ws = CdpWebSocket::connect(host, port, ws_path, timeout)?;
        Ok(Self {
            ws,
            next_id: 1,
            events: VecDeque::new(),
        })
    }

    pub(crate) fn send_command(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BrowserError> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);

        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = Value::String(sid.to_owned());
        }
        let encoded = serde_json::to_string(&payload)?;
        self.ws.send_text(&encoded)?;

        let deadline = Instant::now() + timeout;
        loop {
            let Some(raw) = self.ws.read_text_until(deadline)? else {
                return Err(BrowserError::BackendFailure(format!(
                    "CDP command `{method}` timed out after {}ms",
                    timeout.as_millis()
                )));
            };
            let msg: Value = serde_json::from_str(&raw)?;
            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = msg.get("error") {
                    let message = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("CDP error");
                    return Err(BrowserError::BackendFailure(format!(
                        "CDP `{method}` failed: {message}"
                    )));
                }
                return Ok(msg.get("result").cloned().unwrap_or_else(|| json!({})));
            }
            if msg.get("method").is_some() {
                if self.events.len() >= 256 {
                    self.events.pop_front();
                }
                self.events.push_back(msg);
            }
        }
    }

    pub(crate) fn send_command_no_wait(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<(), BrowserError> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = Value::String(sid.to_owned());
        }
        let encoded = serde_json::to_string(&payload)?;
        self.ws.send_text(&encoded)
    }

    pub(crate) fn poll_events(&mut self, max_wait: Duration) -> Result<usize, BrowserError> {
        let deadline = Instant::now() + max_wait.max(Duration::from_millis(2));
        let mut received = 0usize;
        for _ in 0..64 {
            let now = Instant::now();
            if now >= deadline && received > 0 {
                break;
            }
            let frame_deadline = if received == 0 {
                deadline
            } else {
                Instant::now() + Duration::from_millis(1)
            };
            let Some(raw) = self.ws.read_text_until(frame_deadline)? else {
                break;
            };
            let msg: Value = serde_json::from_str(&raw)?;
            if msg.get("method").is_some() {
                if self.events.len() >= 256 {
                    self.events.pop_front();
                }
                self.events.push_back(msg);
                received += 1;
            }
        }
        Ok(received)
    }

    pub(crate) fn drain_events(&mut self) -> Vec<Value> {
        self.events.drain(..).collect()
    }

    pub(crate) fn clear_method_events(&mut self, method: &str) {
        self.events
            .retain(|ev| ev.get("method").and_then(Value::as_str) != Some(method));
    }

    /// Reads incoming CDP events until one matches `(session_id, method_name)` or `timeout` elapses.
    /// An empty `session_id` matches browser-level events (where CDP omits `sessionId`).
    pub(crate) fn wait_for_event(
        &mut self,
        session_id: &str,
        expected_method: &str,
        timeout: Duration,
    ) -> Result<Option<Value>, BrowserError> {
        let matches_event = |ev: &Value| {
            let sid = ev.get("sessionId").and_then(Value::as_str);
            let session_matches = if session_id.is_empty() {
                sid.is_none_or(str::is_empty)
            } else {
                sid == Some(session_id)
            };
            session_matches
                && ev.get("method").and_then(Value::as_str) == Some(expected_method)
        };

        if let Some(pos) = self.events.iter().position(matches_event) {
            return Ok(self.events.remove(pos));
        }

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let Some(raw) = self.ws.read_text_until(deadline)? else {
                return Ok(None);
            };
            let msg: Value = serde_json::from_str(&raw)?;
            if msg.get("method").is_some() {
                if matches_event(&msg) {
                    return Ok(Some(msg));
                }
                if self.events.len() >= 256 {
                    self.events.pop_front();
                }
                self.events.push_back(msg);
            }
        }
        Ok(None)
    }
}

pub(crate) fn websocket_accept_key(client_key: &str) -> String {
    let mut combined = Vec::with_capacity(client_key.len() + WS_GUID.len());
    combined.extend_from_slice(client_key.as_bytes());
    combined.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1_digest(&combined);
    BASE64.encode(digest)
}

/// Pure-Rust RFC 3174 SHA-1 used solely for RFC 6455 `Sec-WebSocket-Accept` handshake validation.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let j = i * 4;
            *word = u32::from_be_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::websocket_accept_key;

    #[test]
    fn rfc6455_websocket_accept_vector_matches() {
        assert_eq!(
            websocket_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }
}
