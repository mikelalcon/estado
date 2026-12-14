//! `estado serve`: bind the addresses, then one thread per listener and per connection.

use super::creds::{self, Creds};
use super::limits::{DeadlineSock, Pending, PerIp, Slot, Streams};
use super::{api, http, mdns, net, watch};
use estado_core::store::CmdError;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

/// Open connections at most; more are closed at once.
pub const MAX_CONNS: usize = 64;
/// Connections per address that have not shown a token yet; more are closed at once.
pub const MAX_PENDING_PER_IP: usize = 8;
/// Event streams per client; a newer one ends the oldest.
pub const MAX_STREAMS: usize = 4;
/// Writes that make no progress for this long fail.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The whole request (TLS handshake, head and body) must arrive within this.
/// `ESTADO_SERVE_DEADLINE_MS` changes it (tests).
const REQUEST_IN: Duration = Duration::from_secs(15);
/// How often new private addresses (a Wi-Fi that came up) are looked for.
const RESCAN: Duration = Duration::from_secs(5);
/// How often the program file is checked for an update.
const EXE_CHECK: Duration = Duration::from_secs(1);

pub struct Ctx {
    pub home: PathBuf,
    tls: Arc<ServerConfig>,
    conns: Arc<AtomicUsize>,
    pending: Arc<PerIp>,
    streams: Arc<Streams>,
    replays: api::Replays,
    hub: watch::Hub,
    deadline: Duration,
}

fn deadline_from_env() -> Duration {
    std::env::var("ESTADO_SERVE_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map_or(REQUEST_IN, Duration::from_millis)
}

fn tls_config(c: &Creds) -> Result<Arc<ServerConfig>, CmdError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(c.key_der.clone()));
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| {
            b.with_no_client_auth()
                .with_single_cert(vec![CertificateDer::from(c.cert_der.clone())], key)
        })
        .map_err(|e| CmdError::Io(format!("TLS setup: {e}")))?;
    Ok(Arc::new(cfg))
}

type Tls = StreamOwned<ServerConnection, DeadlineSock>;

/// Serve one connection: one request, one answer (or an event stream). `pending` counts
/// it against its address until the token checks out.
fn connection(ctx: &Ctx, tcp: TcpStream, peer: IpAddr, pending: Pending) {
    let _ = tcp.set_write_timeout(Some(TIMEOUT));
    let _ = tcp.set_nodelay(true);
    let Ok(conn) = ServerConnection::new(ctx.tls.clone()) else {
        return;
    };
    let sock = DeadlineSock {
        tcp,
        until: Some(Instant::now() + ctx.deadline),
    };
    let mut s = StreamOwned::new(conn, sock);
    let mut req = match http::read_head(&mut s) {
        Ok(r) => r,
        Err(e) => return refuse(s, e),
    };
    let Some(who) = api::authorize(&ctx.home, req.token.as_deref(), peer) else {
        let _ = http::write_error(&mut s, 401, api::UNAUTHORIZED);
        return close(s);
    };
    drop(pending);
    if let Err(e) = http::read_body(&mut s, &mut req) {
        return refuse(s, e);
    }
    s.sock.until = None;
    match api::route(&ctx.home, &req, &who, &ctx.replays) {
        api::Reply::Json(status, body) => {
            let _ = http::write_json(&mut s, status, &body);
        }
        api::Reply::Events => {
            let ticket = ctx.streams.open(who.key(), MAX_STREAMS);
            let token = req.token.clone().unwrap_or_default();
            let home = &ctx.home;
            let _ = http::write_stream_head(&mut s).and_then(|_| {
                watch::stream(&ctx.hub, &mut s, || {
                    !ticket.ended() && api::authorize(home, Some(&token), peer).is_some()
                })
            });
        }
    }
    close(s)
}

/// Answer a request that could not be read (or close, when there is no one to answer).
fn refuse(mut s: Tls, e: http::HttpError) {
    match e {
        http::HttpError::Bad(m) => {
            let _ = http::write_error(&mut s, 400, &m);
        }
        http::HttpError::TooLarge => {
            let _ = http::write_error(&mut s, 413, "request too large");
        }
        http::HttpError::Io(_) => return,
    }
    close(s)
}

fn close(mut s: Tls) {
    s.conn.send_close_notify();
    let _ = s.flush();
}

fn accept_loop(ctx: Arc<Ctx>, l: TcpListener) {
    for tcp in l.incoming().flatten() {
        // Over a cap: dropped, so closed at once.
        let Some(slot) = Slot::take(&ctx.conns, MAX_CONNS) else {
            continue;
        };
        let Ok(peer) = tcp.peer_addr().map(|a| a.ip()) else {
            continue;
        };
        let Some(pending) = ctx.pending.take(peer, MAX_PENDING_PER_IP) else {
            continue;
        };
        let c = ctx.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            let _slot = slot;
            connection(&c, tcp, peer, pending);
        });
    }
}

fn listen(ctx: &Arc<Ctx>, a: SocketAddr) -> std::io::Result<SocketAddr> {
    let l = TcpListener::bind(a)?;
    let got = l.local_addr()?;
    let c = ctx.clone();
    std::thread::spawn(move || accept_loop(c, l));
    Ok(got)
}

/// Run the server until the process is stopped (or, with `stop_on_eof`, stdin closes).
pub fn serve(home: &Path, listen_on: &[String], stop_on_eof: bool) -> Result<(), CmdError> {
    let creds = creds::ensure(home)?;
    let ctx = Arc::new(Ctx {
        home: home.to_path_buf(),
        tls: tls_config(&creds)?,
        conns: Arc::new(AtomicUsize::new(0)),
        pending: Arc::new(PerIp::default()),
        streams: Arc::new(Streams::default()),
        replays: api::Replays::default(),
        hub: watch::Hub::default(),
        deadline: deadline_from_env(),
    });
    ctx.hub.poll(home);
    {
        let c = ctx.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(watch::POLL);
                c.hub.poll(&c.home);
            }
        });
    }
    let fixed = !listen_on.is_empty();
    let wanted: Vec<SocketAddr> = if fixed {
        listen_on
            .iter()
            .map(|s| net::parse_listen(s, net::DEFAULT_PORT).map_err(CmdError::Usage))
            .collect::<Result<_, _>>()?
    } else {
        net::local_addrs()
            .into_iter()
            .map(|ip| SocketAddr::new(ip.into(), net::DEFAULT_PORT))
            .collect()
    };
    let mut bound: Vec<SocketAddr> = Vec::new();
    let mut port = None;
    for (i, a) in wanted.iter().enumerate() {
        if fixed && !net::is_servable(a.ip()) {
            eprintln!(
                "warning: {} is not a private address; anyone who can reach it can try to connect",
                a.ip()
            );
        }
        // Later addresses take the first one's port (it may have been 0: any free port).
        let a = match port {
            Some(p) if a.port() == 0 => SocketAddr::new(a.ip(), p),
            _ => *a,
        };
        match listen(&ctx, a) {
            Ok(got) => {
                port.get_or_insert(got.port());
                bound.push(got);
            }
            Err(e) if i == 0 => {
                return Err(CmdError::Io(format!(
                    "cannot listen on {a}: {e} (is another `estado serve` running?)"
                )));
            }
            Err(e) => eprintln!("warning: cannot listen on {a}: {e}"),
        }
    }
    let local = bound
        .iter()
        .find(|a| a.ip().is_loopback())
        .or(bound.first())
        .ok_or_else(|| CmdError::Usage("no address to listen on".into()))?;
    creds::set_local_addr(home, &local.to_string())?;
    let n = estado_core::registry::list(home).len();
    let urls: Vec<String> = bound.iter().map(|a| format!("https://{a}")).collect();
    {
        let mut out = std::io::stdout();
        let projects = if n == 1 { "project" } else { "projects" };
        let _ = writeln!(out, "estado: serving {n} {projects} on {}", urls.join(", "));
        let _ = writeln!(out, "estado: pair a device with `estado serve pair NAME`");
        let _ = out.flush();
    }
    if stop_on_eof {
        std::thread::spawn(|| {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            std::process::exit(0);
        });
    }
    let port = port.unwrap_or(net::DEFAULT_PORT);
    let mut advertiser = mdns::Advertiser::start(&creds.fingerprint, port, &bound);
    let exe = estado_core::recall::exe_stamp();
    let mut last_scan = Instant::now();
    loop {
        std::thread::sleep(EXE_CHECK);
        // Like `estado wait`: a reinstalled estado stops this one, and the service
        // manager (launchd KeepAlive, systemd Restart=always) starts the new one.
        if exe.is_some() && estado_core::recall::exe_stamp() != exe {
            let mut out = std::io::stdout();
            let _ = writeln!(
                out,
                "estado: estado was updated; stopping so the new version can start"
            );
            let _ = out.flush();
            drop(advertiser);
            std::process::exit(0);
        }
        if fixed || last_scan.elapsed() < RESCAN {
            continue;
        }
        last_scan = Instant::now();
        let mut added = false;
        for ip in net::local_addrs() {
            let a = SocketAddr::new(ip.into(), port);
            if !bound.contains(&a) && listen(&ctx, a).is_ok() {
                bound.push(a);
                added = true;
                let mut out = std::io::stdout();
                let _ = writeln!(out, "estado: also serving on https://{a}");
                let _ = out.flush();
            }
        }
        if added {
            advertiser.update(&bound);
        }
    }
}
