use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::Command;
use std::time::Duration;

pub const DEFAULT_GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/sena-nana/LiliaCode/releases/latest";
const MAX_UPDATE_RESPONSE_BYTES: usize = 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseCheckInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub release_notes: Option<String>,
    pub published_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateCheckOutcome {
    pub checked: bool,
    pub info: Option<ReleaseCheckInfo>,
    pub error: Option<String>,
}

/// Checks GitHub Releases latest endpoint in a completely fail-safe manner (never panics or
/// propagates fatal errors on offline/timeout/rate-limit/invalid-response).
pub fn check_latest_release(current_version: &str, api_url: Option<&str>) -> UpdateCheckOutcome {
    let endpoint = api_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GITHUB_RELEASES_API);
    check_latest_release_with_fetcher(current_version, endpoint, default_http_get_json)
}

/// Deterministic test seam allowing release checks against custom HTTP fetchers.
pub fn check_latest_release_with_fetcher<F>(
    current_version: &str,
    api_url: &str,
    fetcher: F,
) -> UpdateCheckOutcome
where
    F: FnOnce(&str) -> Result<String, String>,
{
    let raw_json = match fetcher(api_url) {
        Ok(body) => body,
        Err(err) => {
            return UpdateCheckOutcome {
                checked: false,
                info: None,
                error: Some(err),
            };
        }
    };
    match parse_github_release_json(current_version, &raw_json) {
        Some(info) => UpdateCheckOutcome {
            checked: true,
            info: Some(info),
            error: None,
        },
        None => UpdateCheckOutcome {
            checked: false,
            info: None,
            error: Some("GitHub Releases response missing tag_name".to_owned()),
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreId {
    Num(u64),
    Str(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Str(_)) => Ordering::Less,
            (Self::Str(_), Self::Num(_)) => Ordering::Greater,
            (Self::Str(a), Self::Str(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedSemver {
    nums: Vec<u64>,
    pre: Option<Vec<PreId>>,
}

impl Ord for ParsedSemver {
    fn cmp(&self, other: &Self) -> Ordering {
        let max_len = self.nums.len().max(other.nums.len());
        for i in 0..max_len {
            let a = self.nums.get(i).copied().unwrap_or(0);
            let b = other.nums.get(i).copied().unwrap_or(0);
            match a.cmp(&b) {
                Ordering::Equal => {}
                ord => return ord,
            }
        }
        match (&self.pre, &other.pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => {
                for (ia, ib) in a.iter().zip(b.iter()) {
                    match ia.cmp(ib) {
                        Ordering::Equal => {}
                        ord => return ord,
                    }
                }
                a.len().cmp(&b.len())
            }
        }
    }
}

impl PartialOrd for ParsedSemver {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Compares dotted semantic versions (supporting 3- and 4-part versions and SemVer pre-release
/// ordering; non-semver tags like `"nightly"` are never treated as newer than semver).
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let Some(cur) = parse_semver(current) else {
        return false;
    };
    let Some(lat) = parse_semver(latest) else {
        return false;
    };
    lat > cur
}

fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre) = match without_build.split_once('-') {
        Some((lhs, rhs)) => {
            let rhs_trimmed = rhs.trim();
            if rhs_trimmed.is_empty() {
                return None;
            }
            let mut ids = Vec::new();
            for part in rhs_trimmed.split('.') {
                if part.is_empty() {
                    return None;
                }
                if part.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(n) = part.parse::<u64>()
                {
                    ids.push(PreId::Num(n));
                } else {
                    ids.push(PreId::Str(part.to_owned()));
                }
            }
            (lhs, Some(ids))
        }
        None => (without_build, None),
    };
    let mut nums = Vec::new();
    for part in core.split('.') {
        if part.is_empty() {
            return None;
        }
        nums.push(part.parse::<u64>().ok()?);
    }
    if nums.is_empty() {
        return None;
    }
    Some(ParsedSemver { nums, pre })
}

/// Parses GitHub Releases `/releases/latest` JSON payload top-level fields safely via structural
/// JSON parsing so nested objects (`author.html_url`, `assets[].*`) never shadow top-level keys.
pub fn parse_github_release_json(
    current_version: &str,
    json_body: &str,
) -> Option<ReleaseCheckInfo> {
    let JsonValue::Object(root) = parse_json(json_body).ok()? else {
        return None;
    };
    let tag_name = root
        .get("tag_name")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let latest_clean = tag_name.trim_start_matches(['v', 'V']).to_owned();
    let release_url = root
        .get("html_url")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("https://github.com/sena-nana/LiliaCode/releases/tag/{tag_name}"));
    let release_notes = root
        .get("body")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let published_at = root
        .get("published_at")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let update_available = is_newer_version(current_version, &latest_clean);
    Some(ReleaseCheckInfo {
        current_version: current_version.trim().to_owned(),
        latest_version: latest_clean,
        update_available,
        release_url,
        release_notes,
        published_at,
    })
}

#[derive(Debug, Clone, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number,
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, ()> {
        match self.peek().ok_or(())? {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.expect_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.expect_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.skip_number(),
            _ => Err(()),
        }
    }

    fn expect_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, ()> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(())
        }
    }

    fn skip_number(&mut self) -> Result<JsonValue, ()> {
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(());
        }
        Ok(JsonValue::Number)
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(());
        }
        self.pos += 1;
        let mut raw = Vec::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return String::from_utf8(raw).map_err(|_| ()),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos).ok_or(())?;
                    self.pos += 1;
                    match esc {
                        b'"' => raw.push(b'"'),
                        b'\\' => raw.push(b'\\'),
                        b'/' => raw.push(b'/'),
                        b'n' => raw.push(b'\n'),
                        b'r' => raw.push(b'\r'),
                        b't' => raw.push(b'\t'),
                        b'b' => raw.push(0x08),
                        b'f' => raw.push(0x0C),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&code) {
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err(());
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(());
                                }
                                let combined = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                char::from_u32(combined).ok_or(())?
                            } else {
                                char::from_u32(code as u32).ok_or(())?
                            };
                            let mut utf8 = [0u8; 4];
                            raw.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
                        }
                        _ => return Err(()),
                    }
                }
                other => raw.push(other),
            }
        }
        Err(())
    }

    fn parse_hex4(&mut self) -> Result<u16, ()> {
        let slice = self.bytes.get(self.pos..self.pos + 4).ok_or(())?;
        let text = std::str::from_utf8(slice).map_err(|_| ())?;
        let val = u16::from_str_radix(text, 16).map_err(|_| ())?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_array(&mut self) -> Result<JsonValue, ()> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            match self.peek().ok_or(())? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, ()> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            if self.peek() != Some(b'"') {
                return Err(());
            }
            let key = self.parse_string()?;
            if self.peek() != Some(b':') {
                return Err(());
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            match self.peek().ok_or(())? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(()),
            }
        }
    }
}

fn parse_json(input: &str) -> Result<JsonValue, ()> {
    let mut parser = JsonParser::new(input);
    let val = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(());
    }
    Ok(val)
}

fn default_http_get_json(url: &str) -> Result<String, String> {
    if let Some(rest) = url.strip_prefix("http://") {
        return plain_http_get(rest);
    }
    if !url.starts_with("https://") {
        return Err(format!("unsupported update check URL scheme: {url}"));
    }
    // Use system `curl` for TLS HTTPS without pulling extra TLS crates into `lilia-platform`.
    let mut cmd = Command::new("curl");
    cmd.args([
        "--silent",
        "--show-error",
        "--fail",
        "--location",
        "--connect-timeout",
        "5",
        "--max-time",
        "8",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        "User-Agent: LiliaCode-UpdateCheck/0.1",
        url,
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd
        .output()
        .map_err(|err| format!("failed to invoke curl for update check: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "update check request failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if output.stdout.len() > MAX_UPDATE_RESPONSE_BYTES {
        return Err("update check response exceeded 1 MiB cap".to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn plain_http_get(host_and_path: &str) -> Result<String, String> {
    let (authority, path) = match host_and_path.split_once('/') {
        Some((auth, p)) => (auth, format!("/{p}")),
        None => (host_and_path, "/".to_owned()),
    };
    let addr_spec = if authority.contains(':') {
        authority.to_owned()
    } else {
        format!("{authority}:80")
    };
    let sock_addr = addr_spec
        .to_socket_addrs()
        .map_err(|err| format!("failed resolving `{addr_spec}`: {err}"))?
        .next()
        .ok_or_else(|| format!("no address resolved for `{addr_spec}`"))?;
    let mut stream = TcpStream::connect_timeout(&sock_addr, CONNECT_TIMEOUT)
        .map_err(|err| format!("failed connecting to `{addr_spec}`: {err}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nAccept: application/vnd.github+json\r\nUser-Agent: LiliaCode-UpdateCheck/0.1\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|err| format!("failed sending HTTP request: {err}"))?;

    let mut raw = Vec::new();
    let mut chunk_buf = [0u8; 8192];
    loop {
        let n = stream
            .read(&mut chunk_buf)
            .map_err(|err| format!("failed reading HTTP response: {err}"))?;
        if n == 0 {
            break;
        }
        if raw.len() + n > MAX_UPDATE_RESPONSE_BYTES {
            return Err("HTTP response exceeded 1 MiB limit".to_owned());
        }
        raw.extend_from_slice(&chunk_buf[..n]);
    }

    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "invalid HTTP response framing".to_owned())?;
    let head = std::str::from_utf8(&raw[..head_end])
        .map_err(|_| "non-UTF8 HTTP response headers".to_owned())?;
    let body_bytes = &raw[head_end + 4..];

    let status_line = head.lines().next().unwrap_or("");
    let status_code = status_line.split_whitespace().nth(1).unwrap_or("");
    if status_code != "200" {
        return Err(format!("HTTP error: {status_line}"));
    }

    let is_chunked = head.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });

    let decoded = if is_chunked {
        decode_http_chunked_body(body_bytes)?
    } else {
        body_bytes.to_vec()
    };

    String::from_utf8(decoded).map_err(|_| "HTTP response body is not valid UTF-8".to_owned())
}

fn decode_http_chunked_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    loop {
        let line_rel = raw[cursor..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "invalid chunked encoding: missing chunk size CRLF".to_owned())?;
        let size_line = std::str::from_utf8(&raw[cursor..cursor + line_rel])
            .map_err(|_| "invalid chunked encoding: non-UTF8 size".to_owned())?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("invalid chunked size `{hex_part}`"))?;
        cursor += line_rel + 2;
        if chunk_len == 0 {
            break;
        }
        if cursor + chunk_len + 2 > raw.len() {
            return Err("invalid chunked encoding: truncated chunk payload".to_owned());
        }
        out.extend_from_slice(&raw[cursor..cursor + chunk_len]);
        if &raw[cursor + chunk_len..cursor + chunk_len + 2] != b"\r\n" {
            return Err("invalid chunked encoding: missing chunk trailer CRLF".to_owned());
        }
        cursor += chunk_len + 2;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn semver_comparison_and_github_release_loopback_check_and_fail_safe_work() {
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0-beta.1", "0.1.0"));
        assert!(is_newer_version("0.1.0-alpha.1", "0.1.0-alpha.2"));
        assert!(is_newer_version("0.1.0-alpha.1", "0.1.0-beta"));
        assert!(!is_newer_version("0.1.0-beta", "0.1.0-alpha.9"));
        assert!(is_newer_version("1.2.3", "1.2.3.1"));
        assert!(!is_newer_version("1.2.3.2", "1.2.3.1"));
        assert!(!is_newer_version("0.2.0", "nightly"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));

        // Nested author.html_url and assets must NOT shadow top-level fields.
        let nested_json = r#"{
            "author": { "html_url": "https://github.com/wrong-user", "tag_name": "v9.9.9" },
            "assets": [{ "html_url": "https://github.com/wrong-asset" }],
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/sena-nana/LiliaCode/releases/tag/v0.3.0",
            "body": "Line 1\nLine 2",
            "published_at": "2026-12-06T00:00:00Z"
        }"#;
        let parsed = parse_github_release_json("0.2.0", nested_json).expect("parse nested");
        assert_eq!(parsed.latest_version, "0.3.0");
        assert_eq!(
            parsed.release_url,
            "https://github.com/sena-nana/LiliaCode/releases/tag/v0.3.0"
        );
        assert!(parsed.update_available);

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock github api");
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf);
            let body = r#"{"tag_name":"v0.2.5","html_url":"https://github.com/sena-nana/LiliaCode/releases/tag/v0.2.5","body":"Bug fixes\nand polish","published_at":"2026-12-06T00:00:00Z"}"#;
            let chunk = format!("{:x}\r\n{}\r\n0\r\n\r\n", body.len(), body);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{chunk}"
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        let url = format!("http://{addr}/repos/sena-nana/LiliaCode/releases/latest");
        let outcome = check_latest_release("0.2.0", Some(&url));
        srv.join().expect("join");
        assert!(outcome.checked);
        assert!(outcome.error.is_none());
        let info = outcome.info.expect("release info");
        assert_eq!(info.latest_version, "0.2.5");
        assert!(info.update_available);
        assert_eq!(
            info.release_url,
            "https://github.com/sena-nana/LiliaCode/releases/tag/v0.2.5"
        );
        assert_eq!(info.release_notes.as_deref(), Some("Bug fixes\nand polish"));

        // Over 1 MiB response is capped safely.
        let big_listener = TcpListener::bind("127.0.0.1:0").expect("bind big server");
        let big_addr = big_listener.local_addr().unwrap();
        let big_srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = big_listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let filler = vec![b'a'; MAX_UPDATE_RESPONSE_BYTES + 1024];
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(&filler);
            }
        });
        let big_url = format!("http://{big_addr}/big");
        let capped = check_latest_release("0.2.0", Some(&big_url));
        big_srv.join().expect("join big");
        assert!(!capped.checked);
        assert!(capped.error.as_deref().is_some_and(|e| e.contains("1 MiB")));

        // Fail-safe on unreachable endpoint
        let bad = check_latest_release("0.2.0", Some("http://127.0.0.1:1/unreachable"));
        assert!(!bad.checked);
        assert!(bad.info.is_none());
        assert!(bad.error.is_some());
    }
}
