//! Advertise `estado serve` over LAN mDNS (`_estado._tcp.local.`) so paired devices can
//! automatically reconnect after a DHCP IP change. Only the port and a 16-hex-char prefix of
//! the public TLS certificate fingerprint are broadcast — never tokens, project names, or
//! user/host names. Loopback-only servers do not advertise on mDNS.

use estado_client::discover::{SERVICE_TYPE, fp_prefix};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub struct Advertiser {
    daemon: Option<ServiceDaemon>,
    fp_prefix: String,
    port: u16,
    ips: Vec<Ipv4Addr>,
}

fn lan_ipv4s(bound: &[SocketAddr]) -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = bound
        .iter()
        .filter_map(|a| match a.ip() {
            IpAddr::V4(v4) if !v4.is_loopback() => Some(v4),
            _ => None,
        })
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

impl Advertiser {
    /// Start advertising if `bound` contains at least one non-loopback IPv4 address.
    /// Failures to bind multicast sockets are non-fatal (server still serves normally).
    pub fn start(fingerprint: &str, port: u16, bound: &[SocketAddr]) -> Self {
        let fp = fp_prefix(fingerprint);
        let mut adv = Self {
            daemon: None,
            fp_prefix: fp,
            port,
            ips: Vec::new(),
        };
        adv.update(bound);
        adv
    }

    /// Re-register with the current set of non-loopback IPv4 addresses whenever it changes.
    pub fn update(&mut self, bound: &[SocketAddr]) {
        let ips = lan_ipv4s(bound);
        if ips.is_empty() || ips == self.ips {
            return;
        }
        if self.daemon.is_none() {
            match ServiceDaemon::new() {
                Ok(d) => self.daemon = Some(d),
                Err(_) => return,
            }
        }
        let Some(daemon) = &self.daemon else { return };
        let tag: String = self.fp_prefix.chars().take(12).collect();
        let instance = format!("estado-{tag}");
        let host = format!("estado-{tag}.local.");
        let ip_refs: Vec<IpAddr> = ips.iter().copied().map(IpAddr::V4).collect();
        let props = [("fp", self.fp_prefix.as_str())];
        if let Ok(info) = ServiceInfo::new(
            SERVICE_TYPE,
            &instance,
            &host,
            ip_refs.as_slice(),
            self.port,
            &props[..],
        ) && daemon.register(info).is_ok()
        {
            self.ips = ips;
        }
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        if let Some(d) = self.daemon.take() {
            let _ = d.shutdown();
        }
    }
}
