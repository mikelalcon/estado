//! Zero-config LAN auto-discovery (`_estado._tcp.local.`) for already-paired servers whose
//! DHCP IP address changed. Clients still pin the full 64-char SHA-256 certificate
//! fingerprint during TLS handshake before sending any Bearer token, so spoofed mDNS
//! announcements can never impersonate a server or steal credentials.

use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Standard DNS-SD service type advertised by `estado serve` on private LAN interfaces.
pub const SERVICE_TYPE: &str = "_estado._tcp.local.";

/// Public certificate fingerprint prefix carried in the mDNS TXT `fp` record (64 bits).
pub const FP_PREFIX_LEN: usize = 16;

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
    let Ok(mdns) = ServiceDaemon::new() else {
        return Vec::new();
    };
    let Ok(rx) = mdns.browse(SERVICE_TYPE) else {
        let _ = mdns.shutdown();
        return Vec::new();
    };

    let deadline = Instant::now() + timeout;
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut grace_until: Option<Instant> = None;

    loop {
        let now = Instant::now();
        let stop_at = match grace_until {
            Some(g) => g.min(deadline),
            None => deadline,
        };
        if now >= stop_at {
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
                for ip in info.get_addresses_v4() {
                    if ip.is_loopback() {
                        continue;
                    }
                    let addr = format!("{ip}:{port}");
                    if seen.insert(addr.clone()) {
                        found.push(addr);
                    }
                }
                if !found.is_empty() && grace_until.is_none() {
                    // Wait briefly for any other interfaces, then return promptly.
                    grace_until = Some(Instant::now() + Duration::from_millis(150));
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }

    let _ = mdns.stop_browse(SERVICE_TYPE);
    let _ = mdns.shutdown();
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
}
