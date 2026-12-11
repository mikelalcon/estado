//! `estado serve`: bind the addresses, then one thread per listener and per connection.

use super::creds::{self, Creds};
use super::{api, http, net, watch};
use crate::store::CmdError;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// Open connections at most; more are closed at once.
pub const MAX_CONNS: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(10);
/// The whole request (TLS handshake, head and body) must arrive within this.
const REQUEST_IN: Duration = Duration::from_secs(15);
/// How often new private addresses (a Wi-Fi that came up) are looked for.
const RESCAN: Duration = Duration::from_secs(5);

pub struct Ctx {
    pub home: PathBuf,
    tls: Arc<ServerConfig>,
    conns: AtomicUsize,
    hub: watch::Hub,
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

/// Serve one connection: one request, one answer (or an event stream).
fn connection(ctx: &Ctx, tcp: TcpStream) {
    let _ = tcp.set_read_timeout(Some(TIMEOUT));
    let _ = tcp.set_write_timeout(Some(TIMEOUT));
    let _ = tcp.set_nodelay(true);
    let Ok(conn) = ServerConnection::new(ctx.tls.clone()) else {
        return;
    };
    let mut s = StreamOwned::new(conn, tcp);
    let until = std::time::Instant::now() + REQUEST_IN;
    let req = match http::read_request(&mut http::Deadline::new(&mut s, until)) {
        Ok(r) => r,
        Err(http::HttpError::Bad(m)) => {
            let _ = http::write_error(&mut s, 400, &m);
            return close(s);
        }
        Err(http::HttpError::TooLarge) => {
            let _ = http::write_error(&mut s, 413, "request too large");
            return close(s);
        }
        Err(http::HttpError::Io(_)) => return,
    };
    match api::handle(&ctx.home, &req) {
        (_, api::Reply::Json(status, body)) => {
            let _ = http::write_json(&mut s, status, &body);
        }
        (_, api::Reply::Events) => {
            // No timeout while the stream waits for changes; writes still time out.
            let _ = s.sock.set_read_timeout(None);
            let token = req.token.clone().unwrap_or_default();
            let home = &ctx.home;
            let _ = http::write_stream_head(&mut s).and_then(|_| {
                watch::stream(&ctx.hub, &mut s, || creds::who(home, &token).is_some())
            });
        }
    }
    close(s)
}

fn close(mut s: StreamOwned<ServerConnection, TcpStream>) {
    s.conn.send_close_notify();
    let _ = s.flush();
}

fn accept_loop(ctx: Arc<Ctx>, l: TcpListener) {
    for tcp in l.incoming().flatten() {
        if ctx.conns.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS {
            ctx.conns.fetch_sub(1, Ordering::SeqCst);
            continue; // dropped: closed at once
        }
        let c = ctx.clone();
        let spawned = std::thread::Builder::new().spawn(move || {
            connection(&c, tcp);
            c.conns.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            ctx.conns.fetch_sub(1, Ordering::SeqCst);
        }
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
        conns: AtomicUsize::new(0),
        hub: watch::Hub::default(),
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
    let n = crate::registry::list(home).len();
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
    loop {
        std::thread::sleep(RESCAN);
        if fixed {
            continue;
        }
        for ip in net::local_addrs() {
            let a = SocketAddr::new(ip.into(), port);
            if !bound.contains(&a) && listen(&ctx, a).is_ok() {
                bound.push(a);
                println!("estado: also serving on https://{a}");
            }
        }
    }
}
