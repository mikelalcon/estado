//! Zero-config LAN auto-discovery (`_estado._tcp.local.`) for already-paired servers whose
//! DHCP IP address changed. Clients still pin the full 64-char SHA-256 certificate
//! fingerprint during TLS handshake before sending any Bearer token, so spoofed mDNS
//! announcements can never impersonate a server or steal credentials.

use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

/// Standard DNS-SD service type advertised by `estado serve` on private LAN interfaces.
pub const SERVICE_TYPE: &str = "_estado._tcp.local.";

/// Public certificate fingerprint prefix carried in the mDNS TXT `fp` record (64 bits).
pub const FP_PREFIX_LEN: usize = 16;

/// RFC 1918 local-network IPv4 address (`10/8`, `172.16/12`, `192.168/16`).
pub fn is_lan_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

/// Tailscale / carrier-grade NAT IPv4 address (`100.64/10`).
pub fn is_cgnat_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

/// True when `addr` (`IP:PORT` or bare IP) is a loopback or RFC 1918 LAN address
/// (preferred ahead of Tailscale `100.64/10` or remote addresses).
pub fn is_lan_or_loopback_addr(addr: &str) -> bool {
    let ip = addr
        .parse::<SocketAddr>()
        .map(|sa| sa.ip())
        .or_else(|_| addr.parse::<IpAddr>())
        .ok();
    match ip {
        Some(IpAddr::V4(v4)) => v4.is_loopback() || is_lan_ipv4(v4),
        Some(IpAddr::V6(v6)) => v6.is_loopback(),
        None => false,
    }
}

/// Lowercase 16-hex-char prefix of a certificate SHA-256 fingerprint.
pub fn fp_prefix(fingerprint: &str) -> String {
    fingerprint
        .chars()
        .take(FP_PREFIX_LEN)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Browse `_estado._tcp.local.` on the local network for up to `timeout`, returning any
/// non-loopback `IP:PORT` addresses advertised by a server whose `fp` TXT prefix matches
/// `fingerprint`. Returns an empty list if mDNS is unavailable or nothing matches.
pub fn discover_by_fingerprint(fingerprint: &str, timeout: Duration) -> Vec<String> {
    let want = fp_prefix(fingerprint);
    if want.len() < 12 {
        return Vec::new();
    }
    let started = Instant::now();
    let mdns = match ServiceDaemon::new() {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(error = %e, "mDNS daemon unavailable for LAN discovery");
            return Vec::new();
        }
    };
    let rx = match mdns.browse(SERVICE_TYPE) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, service = SERVICE_TYPE, "mDNS browse failed");
            let _ = mdns.shutdown();
            return Vec::new();
        }
    };

    tracing::debug!(
        fp_prefix = %want,
        timeout_ms = timeout.as_millis() as u64,
        "starting mDNS discovery"
    );

    let deadline = started + timeout;
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut grace_until: Option<Instant> = None;
    let mut timed_out = false;

    loop {
        let now = Instant::now();
        let stop_at = match grace_until {
            Some(g) => g.min(deadline),
            None => deadline,
        };
        if now >= stop_at {
            if found.is_empty() {
                timed_out = true;
            }
            break;
        }
        let wait = stop_at.saturating_duration_since(now);
        match rx.recv_timeout(wait) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let matches = info
                    .get_property_val_str("fp")
                    .is_some_and(|v| v.eq_ignore_ascii_case(&want));
                if !matches {
                    continue;
                }
                let port = info.get_port();
                let mut v4s: Vec<Ipv4Addr> = info
                    .get_addresses_v4()
                    .into_iter()
                    .filter(|ip| !ip.is_loopback() && !is_cgnat_ipv4(*ip))
                    .collect();
                // Prefer RFC 1918 LAN addresses in deterministic order.
                v4s.sort_by_key(|ip| (!is_lan_ipv4(*ip), *ip));
                for ip in v4s {
                    let addr = format!("{ip}:{port}");
                    if seen.insert(addr.clone()) {
                        tracing::debug!(fp_prefix = %want, addr = %addr, "mDNS discovery hit");
                        found.push(addr);
                    }
                }
                if !found.is_empty() && grace_until.is_none() {
                    // Wait briefly for any other interfaces, then return promptly.
                    grace_until = Some(Instant::now() + Duration::from_millis(150));
                }
            }
            Ok(_) => {}
            Err(_) => {
                if found.is_empty() {
                    timed_out = true;
                }
                break;
            }
        }
    }

    let _ = mdns.stop_browse(SERVICE_TYPE);
    let _ = mdns.shutdown();
    tracing::debug!(
        fp_prefix = %want,
        hits = found.len(),
        timed_out,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "mDNS discovery finished"
    );
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fp_prefix_lowercases_and_truncates() {
        let fp = "ABCDEF0123456789deadbeef0000111122223333444455556666777788889999";
        assert_eq!(fp_prefix(fp), "abcdef0123456789");
        assert_eq!(fp_prefix("short"), "short");
    }

    #[test]
    fn classifies_lan_loopback_and_tailscale_addrs() {
        assert!(is_lan_or_loopback_addr("192.168.1.20:37823"));
        assert!(is_lan_or_loopback_addr("10.0.0.5:37823"));
        assert!(is_lan_or_loopback_addr("172.16.1.2:37823"));
        assert!(is_lan_or_loopback_addr("127.0.0.1:37823"));
        assert!(!is_lan_or_loopback_addr("100.64.0.9:37823"));
        assert!(!is_lan_or_loopback_addr("100.64.0.1:37823"));
        assert!(!is_lan_or_loopback_addr("example.com:37823"));
        assert!(is_cgnat_ipv4("100.64.0.9".parse().unwrap()));
        assert!(!is_cgnat_ipv4("192.168.1.20".parse().unwrap()));
    }
}
