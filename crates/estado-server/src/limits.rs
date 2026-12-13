//! Keeping slow, idle or greedy clients from holding the server: a deadline on the socket
//! itself, connection slots that free themselves, a per-address cap on connections that
//! have not shown a token yet, and a per-client cap on event streams.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The TCP socket under rustls. While `until` is set, every read waits at most until then
/// and fails after it, so the deadline covers the TLS handshake and partial TLS records,
/// not just whole reads of the decrypted stream.
pub struct DeadlineSock {
    pub tcp: TcpStream,
    pub until: Option<Instant>,
}

impl Read for DeadlineSock {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(until) = self.until {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.tcp.set_read_timeout(Some(left))?;
        }
        self.tcp.read(buf)
    }
}

impl Write for DeadlineSock {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

/// One of a bounded number of slots; given back when dropped, also on a panic.
pub struct Slot {
    count: Arc<AtomicUsize>,
}

impl Slot {
    /// A slot if fewer than `max` are taken.
    pub fn take(count: &Arc<AtomicUsize>, max: usize) -> Option<Slot> {
        let mut n = count.load(Ordering::SeqCst);
        loop {
            if n >= max {
                return None;
            }
            match count.compare_exchange(n, n + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => {
                    return Some(Slot {
                        count: count.clone(),
                    });
                }
                Err(now) => n = now,
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Connections per address that have not shown a valid token yet.
#[derive(Default)]
pub struct PerIp {
    m: Mutex<HashMap<IpAddr, usize>>,
}

/// A connection counted against its address until it authenticates or ends.
pub struct Pending {
    per_ip: Arc<PerIp>,
    ip: IpAddr,
}

impl PerIp {
    pub fn take(self: &Arc<Self>, ip: IpAddr, max: usize) -> Option<Pending> {
        let mut m = self.m.lock().unwrap_or_else(|e| e.into_inner());
        let n = m.entry(ip).or_insert(0);
        if *n >= max {
            return None;
        }
        *n += 1;
        Some(Pending {
            per_ip: self.clone(),
            ip,
        })
    }

    pub fn count(&self, ip: IpAddr) -> usize {
        let m = self.m.lock().unwrap_or_else(|e| e.into_inner());
        m.get(&ip).copied().unwrap_or(0)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut m = self.per_ip.m.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.ip);
            }
        }
    }
}

/// A client's open streams, oldest first: each one's id and its "ended" flag.
type Open = VecDeque<(u64, Arc<AtomicBool>)>;

/// Open event streams per client; opening one more than allowed ends that client's oldest.
#[derive(Default)]
pub struct Streams {
    m: Mutex<HashMap<String, Open>>,
    next: AtomicU64,
}

/// An open stream: `ended()` turns true when a newer stream of the same client pushed it
/// out. Dropping it forgets it.
pub struct Ticket {
    streams: Arc<Streams>,
    client: String,
    id: u64,
    ended: Arc<AtomicBool>,
}

impl Streams {
    pub fn open(self: &Arc<Self>, client: &str, max: usize) -> Ticket {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let ended = Arc::new(AtomicBool::new(false));
        let mut m = self.m.lock().unwrap_or_else(|e| e.into_inner());
        let q = m.entry(client.to_string()).or_default();
        q.push_back((id, ended.clone()));
        while q.len() > max {
            if let Some((_, old)) = q.pop_front() {
                old.store(true, Ordering::SeqCst);
            }
        }
        Ticket {
            streams: self.clone(),
            client: client.to_string(),
            id,
            ended,
        }
    }
}

impl Ticket {
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut m = self.streams.m.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(q) = m.get_mut(&self.client) {
            q.retain(|(id, _)| *id != self.id);
            if q.is_empty() {
                m.remove(&self.client);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_come_back_on_drop_and_on_panic() {
        let n = Arc::new(AtomicUsize::new(0));
        let a = Slot::take(&n, 2).unwrap();
        let _b = Slot::take(&n, 2).unwrap();
        assert!(Slot::take(&n, 2).is_none());
        drop(a);
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let n2 = n.clone();
        let r = std::thread::spawn(move || {
            let _s = Slot::take(&n2, 2).unwrap();
            panic!("handler panicked");
        })
        .join();
        assert!(r.is_err());
        assert_eq!(
            n.load(Ordering::SeqCst),
            1,
            "the panicking thread's slot came back"
        );
    }

    #[test]
    fn per_ip_counts_until_dropped() {
        let p = Arc::new(PerIp::default());
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let other: IpAddr = "192.168.1.9".parse().unwrap();
        let held: Vec<_> = (0..3).map(|_| p.take(ip, 3).unwrap()).collect();
        assert!(p.take(ip, 3).is_none());
        assert!(p.take(other, 3).is_some());
        drop(held);
        assert_eq!(p.count(ip), 0);
        assert!(p.take(ip, 3).is_some());
    }

    #[test]
    fn a_fifth_stream_ends_the_oldest() {
        let s = Arc::new(Streams::default());
        let t: Vec<_> = (0..4).map(|_| s.open("pixel", 4)).collect();
        let other = s.open("laptop", 4);
        assert!(t.iter().all(|t| !t.ended()));
        let fifth = s.open("pixel", 4);
        assert!(t[0].ended());
        assert!(t[1..].iter().all(|t| !t.ended()) && !fifth.ended() && !other.ended());
        drop(t);
        let again: Vec<_> = (0..3).map(|_| s.open("pixel", 4)).collect();
        assert!(!fifth.ended() && again.iter().all(|t| !t.ended()));
    }

    #[test]
    fn the_socket_deadline_stops_a_silent_peer() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let _peer = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (tcp, _) = l.accept().unwrap();
        let start = Instant::now();
        let mut s = DeadlineSock {
            tcp,
            until: Some(Instant::now() + std::time::Duration::from_millis(200)),
        };
        let mut b = [0u8; 8];
        assert!(s.read(&mut b).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(s.read(&mut b).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
}
