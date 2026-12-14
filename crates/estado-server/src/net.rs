//! Which addresses the server listens on: 127.0.0.1 and the machine's private IPv4
//! addresses (LAN and Tailscale), never a public one unless `--listen` names it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// The server's port when `--listen` gives none: "ESTAD" on a phone keypad.
pub const DEFAULT_PORT: u16 = 37823;

/// RFC 1918 local-network IPv4 address (10/8, 172.16/12, 192.168/16).
pub fn is_lan(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

/// Tailscale / carrier-grade NAT IPv4 address (100.64/10).
pub fn is_cgnat(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

/// LAN (10/8, 172.16/12, 192.168/16) or Tailscale / carrier-grade NAT (100.64/10).
pub fn is_private(ip: Ipv4Addr) -> bool {
    is_lan(ip) || is_cgnat(ip)
}

/// Order private IPv4 addresses so RFC 1918 LAN addresses always come before
/// Tailscale / CGNAT (100.64/10), preserving OS interface order within each group.
fn sort_private_lan_first(ips: &mut [Ipv4Addr]) {
    ips.sort_by_key(|ip| if is_lan(*ip) { 0u8 } else { 1u8 });
}

/// 127.0.0.1 first, then RFC 1918 LAN addresses, then Tailscale / CGNAT addresses.
pub fn local_addrs() -> Vec<Ipv4Addr> {
    let mut out = vec![Ipv4Addr::LOCALHOST];
    // SAFETY: getifaddrs fills a linked list we only read, then free with freeifaddrs.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut p = head;
        while !p.is_null() {
            let ifa = &*p;
            let up = ifa.ifa_flags & (libc::IFF_UP as libc::c_uint) != 0;
            if up
                && !ifa.ifa_addr.is_null()
                && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET
            {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if is_private(ip) && !out.contains(&ip) {
                    out.push(ip);
                }
            }
            p = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    sort_private_lan_first(&mut out[1..]);
    out
}

/// `IP` or `IP:PORT` (`[v6]:PORT` too); a bare IP gets `port`.
pub fn parse_listen(s: &str, port: u16) -> Result<SocketAddr, String> {
    let s = s.trim();
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Ok(a);
    }
    s.parse::<IpAddr>()
        .map(|ip| SocketAddr::new(ip, port))
        .map_err(|_| format!("not an address: {s:?} (use IP or IP:PORT)"))
}

/// Loopback or private: what the server may listen on without being told.
pub fn is_servable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || is_private(v4),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    #[test]
    fn private_ranges() {
        for s in [
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.1.20",
            "100.64.0.1",
            "100.127.255.255",
        ] {
            assert!(is_private(ip(s)), "{s} is private");
        }
        for s in [
            "172.15.255.255",
            "172.32.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "8.8.8.8",
            "192.169.0.1",
            "127.0.0.1",
            "0.0.0.0",
        ] {
            assert!(!is_private(ip(s)), "{s} is not private");
        }
    }

    #[test]
    fn local_addrs_has_loopback_first_and_no_public() {
        let a = local_addrs();
        assert_eq!(a[0], Ipv4Addr::LOCALHOST);
        assert!(a[1..].iter().all(|ip| is_private(*ip)), "{a:?}");
        let mut d = a.clone();
        d.dedup();
        assert_eq!(a, d);
    }

    #[test]
    fn sort_private_puts_lan_before_tailscale() {
        let mut ips = vec![
            ip("100.64.0.9"),
            ip("192.168.1.20"),
            ip("100.64.0.1"),
            ip("10.0.0.5"),
        ];
        sort_private_lan_first(&mut ips);
        assert_eq!(
            ips,
            vec![
                ip("192.168.1.20"),
                ip("10.0.0.5"),
                ip("100.64.0.9"),
                ip("100.64.0.1"),
            ]
        );
    }

    #[test]
    fn parse_listen_forms() {
        assert_eq!(
            parse_listen("127.0.0.1", 9).unwrap(),
            "127.0.0.1:9".parse().unwrap()
        );
        assert_eq!(
            parse_listen("127.0.0.1:0", 9).unwrap(),
            "127.0.0.1:0".parse().unwrap()
        );
        assert_eq!(
            parse_listen("[::1]:5", 9).unwrap(),
            "[::1]:5".parse().unwrap()
        );
        assert!(parse_listen("localhost", 9).is_err());
        assert!(is_servable("192.168.0.2".parse().unwrap()));
        assert!(!is_servable("0.0.0.0".parse().unwrap()));
        assert!(!is_servable("8.8.4.4".parse().unwrap()));
    }
}
