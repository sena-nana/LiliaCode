use std::net::IpAddr;
use std::time::Duration;

use lilia_contracts::{REMOTE_DISCOVERY_FINGERPRINT_KEY, REMOTE_DISCOVERY_SERVICE_TYPE};
use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use tokio::sync::watch;

/// DNS labels hold at most 63 bytes.
const MAX_INSTANCE_NAME_BYTES: usize = 63;
const GOODBYE_TIMEOUT: Duration = Duration::from_millis(500);

/// Announces the bridge over mDNS/DNS-SD while a remote host is enabled.
///
/// Only the PC name, port and certificate fingerprint are published.
pub(crate) struct LanAnnouncer {
    daemon: ServiceDaemon,
    bind_ip: IpAddr,
    port: u16,
    fingerprint: String,
    announced: Option<String>,
}

impl LanAnnouncer {
    pub(crate) fn new(bind_ip: IpAddr, port: u16, fingerprint: &str) -> mdns_sd::Result<Self> {
        let daemon = ServiceDaemon::new()?;
        daemon.disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6])?;
        if bind_ip.is_ipv4() {
            daemon.disable_interface(IfKind::IPv6)?;
        }
        Ok(Self {
            daemon,
            bind_ip,
            port,
            fingerprint: fingerprint.to_owned(),
            announced: None,
        })
    }

    /// Keeps the announcement in sync with `name` until `shutdown` flips.
    pub(crate) async fn run(
        mut self,
        mut name: watch::Receiver<Option<String>>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        loop {
            let current = name.borrow_and_update().clone();
            self.announce(current.as_deref());
            tokio::select! {
                changed = name.changed() => if changed.is_err() { break },
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
        let _ = tokio::task::spawn_blocking(move || {
            self.withdraw();
            drop(self);
        })
        .await;
    }

    /// Discovery is a convenience: a network that refuses multicast must not stop the bridge.
    fn announce(&mut self, name: Option<&str>) {
        self.withdraw();
        let Some(service) = name.and_then(|name| self.service_info(name).ok()) else {
            return;
        };
        let fullname = service.get_fullname().to_owned();
        if self.daemon.register(service).is_ok() {
            self.announced = Some(fullname);
        }
    }

    fn withdraw(&mut self) {
        if let Some(fullname) = self.announced.take()
            && let Ok(done) = self.daemon.unregister(&fullname)
        {
            let _ = done.recv_timeout(GOODBYE_TIMEOUT);
        }
    }

    fn service_info(&self, pc_name: &str) -> mdns_sd::Result<ServiceInfo> {
        let service_type = format!("{REMOTE_DISCOVERY_SERVICE_TYPE}.local.");
        let host = format!("lilia-{}.local.", &self.fingerprint[..12]);
        let properties = [(REMOTE_DISCOVERY_FINGERPRINT_KEY, self.fingerprint.as_str())];
        let name = instance_name(pc_name);
        if self.bind_ip.is_unspecified() {
            ServiceInfo::new(&service_type, name, &host, "", self.port, &properties[..])
                .map(ServiceInfo::enable_addr_auto)
        } else {
            ServiceInfo::new(
                &service_type,
                name,
                &host,
                self.bind_ip,
                self.port,
                &properties[..],
            )
        }
    }
}

impl Drop for LanAnnouncer {
    fn drop(&mut self) {
        if let Some(fullname) = self.announced.take() {
            let _ = self.daemon.unregister(&fullname);
        }
        let _ = self.daemon.shutdown();
    }
}

fn instance_name(pc_name: &str) -> &str {
    let mut end = pc_name.len().min(MAX_INSTANCE_NAME_BYTES);
    while !pc_name.is_char_boundary(end) {
        end -= 1;
    }
    pc_name[..end].trim_end()
}
