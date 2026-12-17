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

/// Only advertise RFC 1918 LAN IPv4 addresses on mDNS — never loopback or Tailscale/CGNAT
/// (`100.64/10`), since Tailscale IPs are stable overlay addresses that do not use LAN multicast.
fn lan_ipv4s(bound: &[SocketAddr]) -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = bound
        .iter()
        .filter_map(|a| match a.ip() {
            IpAddr::V4(v4) if crate::net::is_lan(v4) => Some(v4),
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
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        port = self.port,
                        "failed to initialize mDNS daemon; LAN discovery disabled"
                    );
                    return;
                }
            }
        }
        let Some(daemon) = &self.daemon else { return };
        let tag: String = self.fp_prefix.chars().take(12).collect();
        let instance = format!("estado-{tag}");
        let host = format!("estado-{tag}.local.");
        let ip_refs: Vec<IpAddr> = ips.iter().copied().map(IpAddr::V4).collect();
        let props = [("fp", self.fp_prefix.as_str())];
        match ServiceInfo::new(
            SERVICE_TYPE,
            &instance,
            &host,
            ip_refs.as_slice(),
            self.port,
            &props[..],
        ) {
            Ok(info) => match daemon.register(info) {
                Ok(()) => {
                    tracing::info!(
                        service_type = SERVICE_TYPE,
                        instance = %instance,
                        port = self.port,
                        ips = ?ips,
                        "mDNS service registered"
                    );
                    self.ips = ips;
                }
                Err(err) => {
                    tracing::warn!(
                        service_type = SERVICE_TYPE,
                        instance = %instance,
                        port = self.port,
                        error = %err,
                        "mDNS service registration failed"
                    );
                }
            },
            Err(err) => {
                tracing::warn!(
                    service_type = SERVICE_TYPE,
                    instance = %instance,
                    port = self.port,
                    error = %err,
                    "failed to build mDNS service info"
                );
            }
        }
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        if let Some(d) = self.daemon.take() {
            tracing::debug!(port = self.port, "mDNS advertiser shutting down");
            let _ = d.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_ipv4s_excludes_loopback_and_tailscale() {
        let bound: Vec<SocketAddr> = [
            "127.0.0.1:37823",
            "100.64.0.9:37823",
            "192.168.1.20:37823",
            "10.0.1.5:37823",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
        assert_eq!(
            lan_ipv4s(&bound),
            vec![
                "10.0.1.5".parse::<Ipv4Addr>().unwrap(),
                "192.168.1.20".parse::<Ipv4Addr>().unwrap(),
            ]
        );
    }
}
