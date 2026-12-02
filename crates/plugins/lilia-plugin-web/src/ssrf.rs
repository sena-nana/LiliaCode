use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::redirect::Policy;
use url::Url;

use crate::error::WebError;

/// Policy controlling SSRF target validation.
///
/// In production builds, private/loopback/link-local addresses are unconditionally blocked.
/// Loopback allowance exists strictly under `#[cfg(test)]` for loopback HTTP integration tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SsrfPolicy {
    #[cfg(test)]
    allow_loopback: bool,
}

impl SsrfPolicy {
    pub const fn strict() -> Self {
        Self {
            #[cfg(test)]
            allow_loopback: false,
        }
    }

    #[cfg(test)]
    pub const fn allow_loopback_for_tests() -> Self {
        Self {
            allow_loopback: true,
        }
    }

    fn loopback_allowed(self) -> bool {
        #[cfg(test)]
        {
            self.allow_loopback
        }
        #[cfg(not(test))]
        {
            false
        }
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

pub(crate) type SharedRedirectError = Arc<Mutex<Option<WebError>>>;

/// Builds a blocking HTTP client pinned to `pinned_addrs` (if host is a domain name) and
/// enforcing `policy` on every redirect hop.
pub(crate) fn build_ssrf_blocking_client(
    timeout: Duration,
    policy: SsrfPolicy,
    target: &Url,
    pinned_addrs: &[SocketAddr],
    max_redirects: usize,
) -> Result<(reqwest::blocking::Client, SharedRedirectError), WebError> {
    let redirect_block: SharedRedirectError = Arc::new(Mutex::new(None));
    let redirect_block_ref = Arc::clone(&redirect_block);
    let redirect_policy = Policy::custom(move |attempt| {
        if attempt.previous().len() >= max_redirects {
            return attempt.error("too many HTTP redirects");
        }
        if let Err(err) = validate_parsed_url(attempt.url(), policy) {
            let msg = err.to_string();
            if let Ok(mut guard) = redirect_block_ref.lock() {
                *guard = Some(err);
            }
            return attempt.error(msg);
        }
        attempt.follow()
    });

    let mut builder = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .redirect(redirect_policy);
    if let Some(host) = target.host_str()
        && !pinned_addrs.is_empty()
        && host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_err()
    {
        builder = builder.resolve_to_addrs(host, pinned_addrs);
    }
    let client = builder.build().map_err(|err| WebError::Http {
        status: None,
        message: format!("failed to build HTTP client: {err}"),
    })?;
    Ok((client, redirect_block))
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
        return Some("private IPv4 network");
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
        return Some("unique-local IPv6 address");
    }
    // Link-local unicast: fe80::/10
    if (segments[0] & 0xffc0) == 0xfe80 {
        return Some("link-local IPv6 address");
    }
    // Deprecated site-local unicast: fec0::/10
    if (segments[0] & 0xffc0) == 0xfec0 {
        return Some("site-local IPv6 address");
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
