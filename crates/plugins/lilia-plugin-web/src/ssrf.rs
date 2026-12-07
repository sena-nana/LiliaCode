use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use reqwest::Method;
use reqwest::header::{HeaderMap, LOCATION};
use reqwest::redirect::Policy;
use serde_json::Value;
use url::Url;

use crate::error::WebError;

/// Policy controlling SSRF target validation.
///
/// In production builds, private/loopback/link-local addresses are blocked by `strict()`.
/// `allow_private_endpoints()` is strictly for user-configured local/LAN search engines (e.g. SearXNG),
/// while still enforcing `http`/`https` and blocking link-local / cloud metadata ranges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SsrfPolicy {
    #[cfg(test)]
    allow_loopback: bool,
    allow_private_endpoints: bool,
}

impl SsrfPolicy {
    pub const fn strict() -> Self {
        Self {
            #[cfg(test)]
            allow_loopback: false,
            allow_private_endpoints: false,
        }
    }

    pub const fn allow_private_endpoints() -> Self {
        Self {
            #[cfg(test)]
            allow_loopback: true,
            allow_private_endpoints: true,
        }
    }

    #[cfg(test)]
    pub const fn allow_loopback_for_tests() -> Self {
        Self {
            allow_loopback: true,
            allow_private_endpoints: false,
        }
    }

    fn loopback_allowed(self) -> bool {
        #[cfg(test)]
        {
            self.allow_loopback || self.allow_private_endpoints
        }
        #[cfg(not(test))]
        {
            self.allow_private_endpoints
        }
    }

    const fn private_allowed(self) -> bool {
        self.allow_private_endpoints
    }
}

/// Validates that `raw_url` uses `http`/`https`, has a valid host, and does not resolve to
/// loopback, private, link-local, or reserved IP ranges.
pub fn validate_public_url(raw_url: &str, policy: SsrfPolicy) -> Result<Url, WebError> {
    validate_and_resolve_url(raw_url, policy).map(|(url, _)| url)
}

/// Validates `raw_url` and returns both the parsed [`Url`] and the verified resolved [`SocketAddr`]s
/// so callers can pin DNS resolution and prevent DNS-rebinding TOCTOU.
pub fn validate_and_resolve_url(
    raw_url: &str,
    policy: SsrfPolicy,
) -> Result<(Url, Vec<SocketAddr>), WebError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(WebError::InvalidUrl("URL must not be empty".into()));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|err| WebError::InvalidUrl(format!("failed to parse `{trimmed}`: {err}")))?;
    let addrs = validate_and_resolve_parsed_url(&parsed, policy)?;
    Ok((parsed, addrs))
}

/// Validates an already-parsed [`Url`] against strict HTTP(S) scheme and SSRF rules.
pub fn validate_parsed_url(url: &Url, policy: SsrfPolicy) -> Result<(), WebError> {
    validate_and_resolve_parsed_url(url, policy).map(|_| ())
}

/// Validates an already-parsed [`Url`] and returns verified resolved socket addresses.
pub fn validate_and_resolve_parsed_url(
    url: &Url,
    policy: SsrfPolicy,
) -> Result<Vec<SocketAddr>, WebError> {
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(WebError::InvalidUrl(format!(
                "unsupported URL scheme `{other}`; only http and https are allowed"
            )));
        }
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(WebError::InvalidUrl(
            "URLs with embedded userinfo credentials are not permitted".into(),
        ));
    }

    let Some(host_str) = url.host_str() else {
        return Err(WebError::InvalidUrl("URL must include a host".into()));
    };
    let host_lower = host_str.trim_end_matches('.').to_ascii_lowercase();
    if host_lower.is_empty() {
        return Err(WebError::InvalidUrl("URL host must not be empty".into()));
    }

    if !policy.loopback_allowed()
        && (host_lower == "localhost"
            || host_lower.ends_with(".localhost")
            || host_lower.ends_with(".local")
            || host_lower.ends_with(".internal")
            || host_lower == "metadata.google.internal")
    {
        return Err(WebError::SsrfBlocked {
            host: host_str.to_owned(),
            reason: "local or internal hostname is disallowed".into(),
        });
    }

    let port = url.port_or_known_default().unwrap_or(80);
    // Direct IP literal check (handles both IPv4 and bracketed IPv6).
    let unbracketed = host_lower.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        check_ip_allowed(host_str, ip, policy)?;
        return Ok(vec![SocketAddr::new(ip, port)]);
    }

    // Fail-closed DNS resolution check so domains pointing to private/loopback IPs
    // or failing resolution cannot bypass SSRF validation.
    let resolved: Vec<SocketAddr> = (host_str, port)
        .to_socket_addrs()
        .map_err(|err| WebError::SsrfBlocked {
            host: host_str.to_owned(),
            reason: format!("DNS resolution failed: {err}"),
        })?
        .collect();
    if resolved.is_empty() {
        return Err(WebError::SsrfBlocked {
            host: host_str.to_owned(),
            reason: "DNS resolution returned no addresses".into(),
        });
    }
    for socket_addr in &resolved {
        check_ip_allowed(host_str, socket_addr.ip(), policy)?;
    }

    Ok(resolved)
}

/// Optional explicit proxy env var (`LILIA_HTTP_PROXY`) alongside standard
/// `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` (honoring `NO_PROXY`).
/// Defaults to `.no_proxy()` when unset so implicit OS proxies cannot bypass SSRF checks.
pub const OPT_IN_PROXY_ENV_VAR: &str = "LILIA_HTTP_PROXY";

fn read_nonempty_env(keys: &[&str]) -> Option<(String, String)> {
    for key in keys {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(((*key).to_owned(), trimmed.to_owned()));
            }
        }
    }
    None
}

fn is_host_excluded_by_no_proxy(target_url: &Url) -> bool {
    let Some(host) = target_url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    let Some((_, no_proxy_raw)) = read_nonempty_env(&["NO_PROXY", "no_proxy"]) else {
        return false;
    };
    for token in no_proxy_raw.split(',') {
        let pat = token.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        if pat == "*" {
            return true;
        }
        let pat_host = pat
            .split(':')
            .next()
            .unwrap_or(pat.as_str())
            .trim_start_matches('.');
        if host == pat_host || (!pat_host.is_empty() && host.ends_with(&format!(".{pat_host}"))) {
            return true;
        }
    }
    false
}

fn resolve_proxy_for_url(target_url: &Url) -> Option<(String, String)> {
    if let Some(explicit) = read_nonempty_env(&[OPT_IN_PROXY_ENV_VAR]) {
        return Some(explicit);
    }
    if is_host_excluded_by_no_proxy(target_url) {
        return None;
    }
    let keys: &[&str] = if target_url.scheme() == "https" {
        &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
    } else {
        &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
    };
    read_nonempty_env(keys)
}

pub(crate) fn build_ssrf_http_client(
    timeout: Duration,
    target_url: &Url,
    resolved_addrs: &[SocketAddr],
) -> Result<reqwest::blocking::Client, WebError> {
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .redirect(Policy::none());

    if let Some((env_key, proxy_raw)) = resolve_proxy_for_url(target_url) {
        let proxy_url = Url::parse(&proxy_raw).map_err(|err| {
            WebError::InvalidUrl(format!(
                "invalid `{env_key}` proxy URL `{proxy_raw}`: {err}"
            ))
        })?;
        if !matches!(
            proxy_url.scheme(),
            "http" | "https" | "socks5" | "socks5h"
        ) {
            return Err(WebError::InvalidUrl(format!(
                "`{env_key}` must use http, https, socks5, or socks5h scheme"
            )));
        }
        let proxy = reqwest::Proxy::all(proxy_url.as_str()).map_err(|err| WebError::Http {
            status: None,
            message: format!("failed configuring `{env_key}` proxy: {err}"),
        })?;
        builder = builder.proxy(proxy);
    } else {
        builder = builder.no_proxy();
        if let Some(host) = target_url.host_str()
            && !resolved_addrs.is_empty()
            && host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .is_err()
        {
            builder = builder.resolve_to_addrs(host, resolved_addrs);
        }
    }

    builder.build().map_err(|err| WebError::Http {
        status: None,
        message: format!("failed to build HTTP client: {err}"),
    })
}

/// Executes an HTTP request with per-hop SSRF validation, DNS pinning, and opt-in proxy support.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_with_ssrf_redirects(
    provider: &str,
    method: Method,
    initial_url: Url,
    initial_addrs: Vec<SocketAddr>,
    headers: &HeaderMap,
    json_body: Option<&Value>,
    timeout: Duration,
    policy: SsrfPolicy,
    max_redirects: usize,
) -> Result<reqwest::blocking::Response, WebError> {
    let mut current_method = method;
    let mut current_url = initial_url;
    let mut current_addrs = initial_addrs;
    let mut send_body = json_body;
    let mut redirects_followed = 0usize;

    loop {
        let client = build_ssrf_http_client(timeout, &current_url, &current_addrs)?;

        let mut req = client.request(current_method.clone(), current_url.clone());
        for (name, value) in headers {
            req = req.header(name, value);
        }
        if let Some(body) = send_body {
            req = req.json(body);
        }

        let resp = req.send().map_err(|err| {
            if err.is_timeout() {
                WebError::Timeout {
                    timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                }
            } else {
                WebError::ProviderError {
                    provider: provider.to_owned(),
                    message: err.to_string(),
                }
            }
        })?;

        if resp.status().is_redirection() {
            let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
                return Ok(resp);
            };
            if redirects_followed >= max_redirects {
                return Err(WebError::ProviderError {
                    provider: provider.to_owned(),
                    message: "too many HTTP redirects".into(),
                });
            }
            let next_url = current_url
                .join(loc)
                .map_err(|err| WebError::InvalidUrl(err.to_string()))?;
            let next_addrs = validate_and_resolve_parsed_url(&next_url, policy)?;
            if !matches!(resp.status().as_u16(), 307 | 308) && current_method == Method::POST {
                current_method = Method::GET;
                send_body = None;
            }
            current_url = next_url;
            current_addrs = next_addrs;
            redirects_followed += 1;
            continue;
        }
        return Ok(resp);
    }
}

/// Checks whether a single IP address is blocked by SSRF rules.
pub fn is_blocked_ip(ip: IpAddr, policy: SsrfPolicy) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4, policy),
        IpAddr::V6(v6) => is_blocked_ipv6(v6, policy),
    }
}

fn check_ip_allowed(host: &str, ip: IpAddr, policy: SsrfPolicy) -> Result<(), WebError> {
    if let Some(reason) = is_blocked_ip(ip, policy) {
        return Err(WebError::SsrfBlocked {
            host: host.to_owned(),
            reason: format!("{reason} ({ip})"),
        });
    }
    Ok(())
}

fn is_blocked_ipv4(ip: Ipv4Addr, policy: SsrfPolicy) -> Option<&'static str> {
    if ip.is_loopback() {
        return if policy.loopback_allowed() {
            None
        } else {
            Some("loopback IPv4 address")
        };
    }
    let [a, b, c, _] = ip.octets();
    if ip.is_unspecified() || a == 0 {
        return Some("unspecified IPv4 network");
    }
    if ip.is_private() {
        return if policy.private_allowed() {
            None
        } else {
            Some("private IPv4 network")
        };
    }
    if ip.is_link_local() {
        return Some("link-local / cloud metadata IPv4 network");
    }
    if a == 100 && (64..=127).contains(&b) {
        return Some("carrier-grade NAT IPv4 network");
    }
    if ip.is_multicast() {
        return Some("multicast IPv4 address");
    }
    if ip.is_broadcast() || a >= 240 {
        return Some("reserved or broadcast IPv4 address");
    }
    if (a == 192 && b == 0 && c == 2)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || (a == 198 && (b == 18 || b == 19))
    {
        return Some("documentation or benchmark IPv4 network");
    }
    None
}

fn is_blocked_ipv6(ip: Ipv6Addr, policy: SsrfPolicy) -> Option<&'static str> {
    if let Some(mapped_v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped_v4, policy);
    }
    let segments = ip.segments();
    // IPv4-compatible IPv6 addresses: ::/96 (excluding :: and ::1 handled below)
    if segments[0..6] == [0, 0, 0, 0, 0, 0] && !ip.is_unspecified() && !ip.is_loopback() {
        let compat = Ipv4Addr::new(
            (segments[6] >> 8) as u8,
            (segments[6] & 0xff) as u8,
            (segments[7] >> 8) as u8,
            (segments[7] & 0xff) as u8,
        );
        return is_blocked_ipv4(compat, policy);
    }
    if ip.is_loopback() {
        return if policy.loopback_allowed() {
            None
        } else {
            Some("loopback IPv6 address")
        };
    }
    if ip.is_unspecified() {
        return Some("unspecified IPv6 address");
    }
    if ip.is_multicast() {
        return Some("multicast IPv6 address");
    }
    // Unique local addresses: fc00::/7
    if (segments[0] & 0xfe00) == 0xfc00 {
        return if policy.private_allowed() {
            None
        } else {
            Some("unique-local IPv6 address")
        };
    }
    // Link-local unicast: fe80::/10
    if (segments[0] & 0xffc0) == 0xfe80 {
        return Some("link-local IPv6 address");
    }
    // Deprecated site-local unicast: fec0::/10
    if (segments[0] & 0xffc0) == 0xfec0 {
        return if policy.private_allowed() {
            None
        } else {
            Some("site-local IPv6 address")
        };
    }
    // NAT64: 64:ff9b::/96 and 64:ff9b:1::/48
    if segments[0] == 0x0064
        && segments[1] == 0xff9b
        && (segments[2..6] == [0, 0, 0, 0] || segments[2] == 0x0001)
    {
        return Some("NAT64 IPv6 address");
    }
    // 6to4 tunnel: 2002::/16
    if segments[0] == 0x2002 {
        return Some("6to4 tunnel IPv6 address");
    }
    // Teredo tunnel: 2001::/32
    if segments[0] == 0x2001 && segments[1] == 0x0000 {
        return Some("Teredo tunnel IPv6 address");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{SsrfPolicy, validate_public_url};

    #[test]
    fn allow_private_endpoints_permits_localhost_and_lan_but_blocks_metadata() {
        let policy = SsrfPolicy::allow_private_endpoints();
        assert!(validate_public_url("http://localhost:8080/search", policy).is_ok());
        assert!(validate_public_url("http://192.168.1.50:8080", policy).is_ok());
        assert!(validate_public_url("http://169.254.169.254/latest/meta-data/", policy).is_err());
        assert!(validate_public_url("file:///etc/passwd", policy).is_err());
    }
}
