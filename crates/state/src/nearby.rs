//! Presence hints, not authentication. No capability, actual host name, or
//! stable user identity is sent or accepted through DNS-SD. A ticket received
//! separately is always needed to authenticate a transfer.
use anyhow::{Context, Result, bail, ensure};
use mdns_sd::{
    DaemonEvent, DaemonStatus, IfKind, IfPredicate, MDNS_PORT, RecvTimeoutError, ResolvedService,
    ServiceDaemon, ServiceEvent, ServiceInfo,
};
use std::{
    collections::BTreeMap,
    net::IpAddr,
    time::{Duration, Instant},
};

const SERVICE: &str = "_teleport._udp.local.";
const VERSION: &str = "1";
const MAX_DEVICES: usize = 256;
const SETUP: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Random per-announcement identifier. Not a trusted peer or device key.
    pub id: String,
    pub port: u16,
    pub addresses: Vec<IpAddr>,
}

fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

type Filter = fn(IpAddr) -> bool;

// Ensure even early errors stop the worker and release its multicast sockets.
struct Daemon(ServiceDaemon);
impl Daemon {
    fn start(port: u16, allow: Filter) -> Result<Self> {
        let d = Self(ServiceDaemon::new_with_port(port).context("mDNS unavailable")?);
        d.0.disable_interface(IfKind::All)?;
        d.0.enable_interface(IfKind::Predicate(IfPredicate::new(move |i| allow(i.ip()))))?;
        let DaemonStatus::Running(state) = d.0.status()?.recv_timeout(SETUP)? else {
            bail!("mDNS not running")
        };
        ensure!(
            state.enabled_intfs().iter().any(|i| [i.ipv4(), i.ipv6()]
                .into_iter()
                .flatten()
                .any(|m| m.is_joined() && m.addrs().iter().any(|a| allow(*a)))),
            "mDNS unavailable: no multicast membership on an eligible local interface"
        );
        Ok(d)
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        if let Ok(done) = self.0.shutdown() {
            let _ = done.recv_timeout(Duration::from_millis(200));
        }
    }
}

/// Dropping this guard unregisters the announcement. Cached entries from a
/// crashed process may remain visible until the short DNS TTL elapses.
#[must_use = "keep the guard alive only while the transfer listener is running"]
pub struct Announcement {
    daemon: Daemon,
    id: String,
    fullname: String,
}
impl Announcement {
    pub fn id(&self) -> &str {
        &self.id
    }
}
impl Drop for Announcement {
    fn drop(&mut self) {
        if let Ok(done) = self.daemon.0.unregister(&self.fullname) {
            let _ = done.recv_timeout(Duration::from_millis(250));
        }
    }
}

fn info(id: &str, port: u16) -> Result<ServiceInfo> {
    let name = format!("teleport-{id}");
    let properties = [("v", VERSION)];
    let mut svc = ServiceInfo::new(
        SERVICE,
        &name,
        &format!("{name}.local."),
        "",
        port,
        &properties[..],
    )?
    .enable_addr_auto();
    svc.set_host_ttl(30)?;
    svc.set_other_ttl(30)?;
    Ok(svc)
}

/// Explicitly announce the real bound UDP port, and only on private or
/// link-local interfaces. No hostname, transfer name or ticket parameter.
pub fn announce(port: u16) -> Result<Announcement> {
    ensure!(port != 0, "a bound, non-zero UDP port is required");
    publish(Daemon::start(MDNS_PORT, local)?, port)
}

fn publish(daemon: Daemon, port: u16) -> Result<Announcement> {
    let mut bytes = [0; 12];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("unable to randomize mDNS alias"))?;
    let id = bytes.map(|b| format!("{b:02x}")).concat();
    let svc = info(&id, port)?;
    let fullname = svc.get_fullname().to_owned();
    let monitor = daemon.0.monitor()?;
    daemon.0.register(svc)?;
    let guard = Announcement {
        daemon,
        id,
        fullname,
    };
    // Registration is asynchronous. A queued command alone is not evidence
    // that the daemon found a usable interface and announced the service.
    let deadline = Instant::now() + SETUP;
    loop {
        ensure!(Instant::now() < deadline, "mDNS announcement not confirmed");
        match monitor
            .recv_deadline(deadline)
            .context("mDNS announcement not confirmed")?
        {
            DaemonEvent::Announce(name, _) if name.eq_ignore_ascii_case(&guard.fullname) => {
                return Ok(guard);
            }
            DaemonEvent::Error(_) => bail!("mDNS announcement failed"),
            DaemonEvent::NameChange(_) => {
                bail!("mDNS alias conflict; retry to choose a fresh alias")
            }
            _ => {}
        }
    }
}

fn device(s: &ResolvedService, allow: Filter) -> Option<Device> {
    if !s.is_valid()
        || s.ty_domain != SERVICE
        || s.get_property_val_str("v") != Some(VERSION)
        || s.port == 0
    {
        return None;
    }
    let alias = s.fullname.strip_suffix(SERVICE)?.strip_suffix('.')?;
    let id = alias.strip_prefix("teleport-")?;
    // Never forward arbitrary network-controlled strings to a terminal.
    if id.len() != 24
        || !id.bytes().all(|c| c.is_ascii_hexdigit())
        || !s.host.eq_ignore_ascii_case(&format!("{alias}.local."))
    {
        return None;
    }
    let mut addresses: Vec<IpAddr> = s
        .addresses
        .iter()
        .map(|a| a.to_ip_addr())
        .filter(|a| allow(*a))
        .collect();
    addresses.sort_unstable();
    addresses.dedup();
    addresses.truncate(16);
    if addresses.is_empty() {
        return None;
    }
    Some(Device {
        id: id.to_ascii_lowercase(),
        port: s.port,
        addresses,
    })
}

/// Query only the Teleport mDNS service type for a bounded interval.
/// Returns no devices if no valid announcement was resolved; never probes the
/// advertised addresses. An empty list is not proof that there are no peers.
pub fn discover(timeout: Duration) -> Result<Vec<Device>> {
    ensure!(
        !timeout.is_zero() && timeout <= Duration::from_secs(60),
        "discovery duration must be greater than zero and at most 60 seconds"
    );
    browse(Daemon::start(MDNS_PORT, local)?, timeout, local)
}
fn browse(daemon: Daemon, timeout: Duration, allow: Filter) -> Result<Vec<Device>> {
    let monitor = daemon.0.monitor()?;
    let events = daemon.0.browse(SERVICE)?;
    let deadline = Instant::now() + timeout;
    let mut devices = BTreeMap::new();
    while Instant::now() < deadline {
        match events.recv_deadline(deadline) {
            Ok(ServiceEvent::ServiceResolved(s)) => {
                if let Some(device) = device(&s, allow)
                    && (devices.len() < MAX_DEVICES || devices.contains_key(s.get_fullname()))
                {
                    devices.insert(s.fullname.clone(), device);
                }
            }
            Ok(ServiceEvent::ServiceRemoved(_, name)) => {
                devices.remove(&name);
            }
            Ok(ServiceEvent::SearchStopped(_)) => bail!("mDNS search stopped unexpectedly"),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => bail!("mDNS service unavailable"),
        }
    }
    daemon.0.stop_browse(SERVICE)?;
    ensure!(
        !monitor
            .try_iter()
            .any(|e| matches!(e, DaemonEvent::Error(_))),
        "mDNS encountered a network error"
    );
    Ok(devices.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "00112233445566778899aabb";

    #[test]
    fn rejects_invalid_options_without_binding_sockets() {
        assert!(announce(0).is_err());
        assert!(discover(Duration::ZERO).is_err());
        assert!(discover(Duration::from_secs(61)).is_err());
    }

    #[test]
    fn anonymous_service_and_untrusted_records() -> Result<()> {
        let mut s = info(ID, 3212)?.as_resolved_service();
        assert_eq!(s.get_hostname(), format!("teleport-{ID}.local."));
        assert_eq!(s.get_properties().iter().count(), 1);
        assert_eq!(s.get_property_val_str("v"), Some("1"));
        s.addresses.insert("192.168.0.20".parse::<IpAddr>()?.into());
        s.addresses.insert("203.0.113.30".parse::<IpAddr>()?.into());
        let result = device(&s, local).unwrap();
        assert_eq!(result.id, ID);
        assert_eq!(result.addresses, vec!["192.168.0.20".parse::<IpAddr>()?]);
        s.port = 0;
        assert!(device(&s, local).is_none());
        s.port = 3212;
        s.fullname = format!("teleport-\x1b[2J.{SERVICE}");
        assert!(device(&s, local).is_none());
        Ok(())
    }

    /// Requires UDP multicast on loopback; uses no real network interface.
    #[test]
    #[ignore = "opt-in loopback multicast integration test"]
    fn loopback_discovery() -> Result<()> {
        let bind = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let port = bind.local_addr()?.port();
        drop(bind);
        let loopback: Filter = |ip| ip.is_ipv4() && ip.is_loopback();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let guard = publish(Daemon::start(port, loopback)?, udp.local_addr()?.port())?;
        let found = browse(
            Daemon::start(port, loopback)?,
            Duration::from_secs(3),
            loopback,
        )?;
        assert!(found.iter().any(|d| d.id == guard.id()
            && d.addresses.iter().all(IpAddr::is_loopback)
            && d.port == udp.local_addr().unwrap().port()));
        Ok(())
    }
}
