//! Which addresses a server, or whoever answers for it, may send requests to.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;

use reqwest::blocking::{Client, ClientBuilder};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use url::{Host, Url};

use crate::error::McpError;

const MAX_REDIRECTS: usize = 10;

/// Why a request was not sent.
#[derive(Clone, Debug, thiserror::Error)]
pub(crate) enum Refused {
    #[error("link-local or metadata address")]
    Reserved(String),
    #[error("not encrypted")]
    NotEncrypted(String),
}

impl From<Refused> for McpError {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Reserved(host) => Self::AddressRefused(host),
            Refused::NotEncrypted(host) => Self::NotEncrypted(host),
        }
    }
}

/// Addresses that belong to the network itself or hand out the credentials of a cloud machine.
fn is_reserved(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_link_local()
                || ip == Ipv4Addr::new(100, 100, 100, 200)
                || ip == Ipv4Addr::new(168, 63, 129, 16)
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            // IPv4 addresses are also reached in these notations.
            let [a, b, c, d, e, f, high, low] = segments;
            if matches!(
                [a, b, c, d, e, f],
                [0, 0, 0, 0, 0, 0xffff] | [0x64, 0xff9b, 0, 0, 0, 0] | [0, 0, 0, 0, 0, 0]
            ) {
                let ip = Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
                return is_reserved(ip.into());
            }
            ip.is_unicast_link_local()
                || segments[..2] == [0xfd00, 0xec2]
                || ip == Ipv6Addr::new(0xfd20, 0xce, 0, 0, 0, 0, 0, 0x254)
        }
    }
}

fn host_name(url: &Url) -> String {
    lilia_storage::visible(url.host_str().unwrap_or_default())
}

fn address_of(url: &Url) -> Option<IpAddr> {
    match url.host()? {
        Host::Ipv4(ip) => Some(ip.into()),
        Host::Ipv6(ip) => Some(ip.into()),
        Host::Domain(_) => None,
    }
}

/// Names are checked again when they are looked up.
fn not_reserved(url: &Url) -> Result<(), Refused> {
    match address_of(url) {
        Some(ip) if is_reserved(ip) => Err(Refused::Reserved(host_name(url))),
        _ => Ok(()),
    }
}

pub(crate) fn check(url: &str) -> Result<(), McpError> {
    if let Ok(url) = Url::parse(url) {
        not_reserved(&url)?;
    }
    Ok(())
}

/// Whether what is sent there can be read on the way to another computer.
pub(crate) fn is_readable_on_the_way(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| url.scheme() == "http" && !is_this_computer(&url))
}

pub(crate) fn is_this_computer(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => {
            let name = name.strip_suffix('.').unwrap_or(name);
            name == "localhost" || name.ends_with(".localhost")
        }
        _ => address_of(url).is_some_and(|ip| {
            let ip = ip.to_canonical();
            ip.is_loopback() || ip.is_unspecified()
        }),
    }
}

/// Where a sign-in may lead that a server describes.
#[derive(Clone)]
pub(crate) struct SignInAddresses {
    unencrypted: Option<Url>,
}

impl SignInAddresses {
    /// Whoever uses an unencrypted server may also sign in unencrypted on the same computer.
    pub(crate) fn named_by(server: &Url) -> Self {
        let unencrypted = server.scheme() == "http" || is_this_computer(server);
        Self {
            unencrypted: unencrypted.then(|| server.clone()),
        }
    }

    pub(crate) fn check(&self, url: &Url) -> Result<(), Refused> {
        not_reserved(url)?;
        let same_computer = |server: &Url| {
            server.host() == url.host() || is_this_computer(server) && is_this_computer(url)
        };
        let allowed = match url.scheme() {
            "https" => true,
            "http" => self.unencrypted.as_ref().is_some_and(same_computer),
            _ => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(Refused::NotEncrypted(host_name(url)))
        }
    }

    pub(crate) fn client(&self) -> ClientBuilder {
        let allowed = self.clone();
        following(move |url| allowed.check(url))
    }
}

/// A client that follows redirects, but not to reserved addresses.
pub(crate) fn client() -> ClientBuilder {
    following(not_reserved)
}

fn following(check: impl Fn(&Url) -> Result<(), Refused> + Send + Sync + 'static) -> ClientBuilder {
    Client::builder()
        .referer(false)
        .dns_resolver(Arc::new(Lookup))
        .redirect(Policy::custom(move |attempt| {
            if let Err(refused) = check(attempt.url()) {
                attempt.error(refused)
            } else if attempt.previous().len() > MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        }))
}

struct Lookup;

impl Resolve for Lookup {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let found = tokio::task::spawn_blocking(move || {
                let found = (host.as_str(), 0).to_socket_addrs()?;
                usable(&host, found).map_err(Box::<dyn std::error::Error + Send + Sync>::from)
            })
            .await??;
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// A computer of the local network may have a link-local address besides its usual one.
fn usable(host: &str, found: impl Iterator<Item = SocketAddr>) -> Result<Vec<SocketAddr>, Refused> {
    let (reserved, usable): (Vec<_>, Vec<_>) = found.partition(|address| is_reserved(address.ip()));
    if usable.is_empty() && !reserved.is_empty() {
        return Err(Refused::Reserved(lilia_storage::visible(host)));
    }
    Ok(usable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(url: &str) -> Url {
        Url::parse(url).unwrap()
    }

    #[test]
    fn link_local_and_metadata_addresses_are_refused_in_every_notation() {
        for refused in [
            "http://169.254.169.254/latest",
            "http://2852039166/",
            "http://0xa9fea9fe/",
            "https://[::ffff:169.254.169.254]/",
            "https://[64:ff9b::a9fe:a9fe]/",
            "https://[fe80::1]/",
            "https://[fd00:ec2::254]/",
            "https://100.100.100.200/",
        ] {
            assert!(check(refused).is_err(), "{refused}");
        }
        for allowed in [
            "http://127.0.0.1:9000/",
            "http://[::1]:9000/",
            "http://192.168.1.5/mcp",
            "http://[fd12:3456::1]/",
            "https://example.com/",
        ] {
            assert!(check(allowed).is_ok(), "{allowed}");
        }
    }

    #[test]
    fn a_name_is_refused_when_it_only_leads_to_reserved_addresses() {
        let reserved: SocketAddr = "169.254.169.254:0".parse().unwrap();
        let lan: SocketAddr = "192.168.1.5:0".parse().unwrap();
        assert!(usable("a.test", [reserved].into_iter()).is_err());
        assert_eq!(
            usable("a.test", [reserved, lan].into_iter()).unwrap(),
            [lan]
        );
    }

    #[test]
    fn a_sign_in_is_encrypted_unless_it_stays_on_the_computer_of_an_unencrypted_server() {
        let remote = SignInAddresses::named_by(&url("https://mcp.test/"));
        assert!(remote.check(&url("https://login.test/")).is_ok());
        assert!(remote.check(&url("http://login.test/")).is_err());
        assert!(remote.check(&url("http://127.0.0.1:80/")).is_err());
        assert!(remote.check(&url("file:///etc/passwd")).is_err());

        for (server, same) in [
            ("http://nas.local:9000/mcp", "http://nas.local/login"),
            ("http://192.168.1.5/mcp", "http://192.168.1.5:9001/login"),
        ] {
            let lan = SignInAddresses::named_by(&url(server));
            assert!(lan.check(&url(same)).is_ok(), "{server}");
            assert!(lan.check(&url("https://login.test/")).is_ok());
            assert!(lan.check(&url("http://192.168.1.6/login")).is_err());
            assert!(lan.check(&url("http://127.0.0.1/login")).is_err());
            assert!(lan.check(&url("http://169.254.169.254/")).is_err());
        }

        for server in [
            "http://localhost:9000/mcp",
            "http://localhost.:9000/mcp",
            "http://0.0.0.0:9000/mcp",
            "http://[::]:9000/mcp",
        ] {
            let local = SignInAddresses::named_by(&url(server));
            assert!(local.check(&url(server)).is_ok(), "{server}");
            assert!(local.check(&url("http://127.0.0.1:9001/")).is_ok());
            assert!(local.check(&url("http://192.168.1.5/")).is_err());
        }
    }
}
