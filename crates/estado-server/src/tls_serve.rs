//! HTTPS/TLS server transport, LAN/Tailscale URL discovery, mDNS `_estado._tcp.local.`
//! advertisement, and QR pairing URI generation for `estado serve`.

use crate::creds;
use crate::mdns;
use crate::net;
use axum::Router;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection};
use std::fs;
use std::future::poll_fn;
use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tower::ServiceExt as _;

const CERT_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Errors produced while preparing or running the HTTPS/TLS server.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TlsServeError {
    #[error("I/O error: {0}")]
    Io(String),
    #[error("TLS configuration error: {0}")]
    Tls(String),
    #[error("certificate error: {0}")]
    Cert(String),
    #[error("QR code error: {0}")]
    Qr(String),
}

/// Summary of a prepared HTTPS/TLS + LAN discovery configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanTlsSetup {
    /// Resolved local socket address the TCP listener is bound to.
    pub bind_addr: SocketAddr,
    /// Lowercase 64-char SHA-256 hex fingerprint of the server's self-signed TLS certificate.
    pub fingerprint: String,
    /// Reachable `https://host:port` URLs (LAN, Tailscale, and loopback when bound to an
    /// unspecified address; otherwise the specific bound address).
    pub urls: Vec<String>,
    /// Pairing URI (`estado://pair?addr=...&fp=...[&name=...]`) compatible with
    /// `estado_client::v2::parse_pair_login_url`.
    pub pair_url: String,
    /// Terminal-friendly QR code rendered for `pair_url` using dense Unicode blocks.
    pub qr_ascii: String,
}

impl LanTlsSetup {
    /// Build a unified 1-scan pairing URI
    /// (`estado://pair?addr=...&fp=<fingerprint>&code=<code>[&name=...]`)
    /// preferring non-loopback LAN/Tailscale URLs when present, or falling back to loopback
    /// URLs / `bind_addr` when bound to loopback only.
    pub fn pair_url_with_code(&self, code: &str) -> String {
        let mut non_loopback = Vec::new();
        let mut loopback = Vec::new();
        for raw in &self.urls {
            let trimmed = raw
                .trim()
                .strip_prefix("https://")
                .or_else(|| raw.trim().strip_prefix("http://"))
                .unwrap_or(raw.trim())
                .trim_end_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            let host = if let Some(rest) = trimmed.strip_prefix('[') {
                rest.split_once(']').map(|(h, _)| h).unwrap_or(trimmed)
            } else if let Some((h, _)) = trimmed.rsplit_once(':') {
                h
            } else {
                trimmed
            };
            let entry = trimmed.to_string();
            if estado_client::v2::is_loopback_host(host) {
                if !loopback.contains(&entry) {
                    loopback.push(entry);
                }
            } else if !non_loopback.contains(&entry) {
                non_loopback.push(entry);
            }
        }

        let addrs = if !non_loopback.is_empty() {
            non_loopback
        } else if !loopback.is_empty() {
            loopback
        } else {
            vec![self.bind_addr.to_string()]
        };

        let server_name = estado_client::v2::parse_pair_login_url(&self.pair_url)
            .ok()
            .flatten()
            .and_then(|(_, _, name)| name);

        build_pair_url_with_code(&addrs, &self.fingerprint, code, server_name.as_deref())
    }
}

/// Configuration for preparing and running an HTTPS/TLS (+ optional mDNS) server.
#[derive(Clone, Debug)]
pub struct TlsServeOptions {
    /// Socket address to bind (e.g. `127.0.0.1:7420`, `0.0.0.0:7420`, or `127.0.0.1:0`).
    pub bind_addr: SocketAddr,
    /// Base data directory; self-signed cert and key are persisted under `<data_dir>/tls/`.
    pub data_dir: PathBuf,
    /// Whether to advertise `_estado._tcp.local.` over LAN mDNS when bound to LAN interfaces.
    pub enable_mdns: bool,
    /// Optional human-friendly server name embedded in `pair_url` (`&name=...`).
    /// Defaults to the local machine hostname when `None`.
    pub server_name: Option<String>,
    /// Maximum time to wait for active HTTPS connections to drain after shutdown is signaled.
    pub drain_timeout: Duration,
}

impl TlsServeOptions {
    /// Create options with sensible defaults: mDNS enabled iff `bind_addr` is not loopback,
    /// default 2-second graceful drain cap, and auto-detected hostname for `pair_url`.
    pub fn new(bind_addr: SocketAddr, data_dir: PathBuf) -> Self {
        Self {
            bind_addr,
            data_dir,
            enable_mdns: !bind_addr.ip().is_loopback(),
            server_name: None,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
        }
    }

    pub fn with_mdns(mut self, enable_mdns: bool) -> Self {
        self.enable_mdns = enable_mdns;
        self
    }

    pub fn with_server_name(mut self, name: impl Into<String>) -> Self {
        self.server_name = Some(name.into());
        self
    }

    pub fn with_drain_timeout(mut self, drain_timeout: Duration) -> Self {
        self.drain_timeout = drain_timeout;
        self
    }
}

/// Drop guard that keeps the LAN mDNS `_estado._tcp.local.` advertisement alive and
/// unregisters it cleanly when dropped.
pub struct MdnsGuard {
    _advertiser: mdns::Advertiser,
}

/// Start advertising `_estado._tcp.local.` for the LAN IPv4 addresses reachable via `bind_addr`.
/// Loopback-only binds are a safe no-op.
pub fn start_mdns(fingerprint: &str, bind_addr: SocketAddr) -> MdnsGuard {
    let advertised = mdns_bound_addrs(bind_addr);
    MdnsGuard {
        _advertiser: mdns::Advertiser::start(fingerprint, bind_addr.port(), &advertised),
    }
}

/// Loaded or generated self-signed TLS certificate material.
pub struct TlsMaterial {
    pub cert_der: Vec<u8>,
    pub key_der: PrivateKeyDer<'static>,
    /// Lowercase 64-char SHA-256 hex digest of `cert_der`.
    pub fingerprint: String,
}

/// Bound HTTPS listener and precomputed [`LanTlsSetup`] ready to serve an Axum [`Router`].
///
/// Separating [`PreparedTlsServer::bind`] from [`PreparedTlsServer::serve`] lets `Cmd::Serve`
/// inspect `setup().urls`, `setup().fingerprint`, `setup().pair_url`, and `setup().qr_ascii`
/// before constructing `ServerConfig` / `AppState` / `Router` and printing the startup banner.
pub struct PreparedTlsServer {
    listener: TcpListener,
    tls_config: Arc<ServerConfig>,
    setup: LanTlsSetup,
    enable_mdns: bool,
    drain_timeout: Duration,
}

impl PreparedTlsServer {
    /// Load or generate the self-signed certificate under `<data_dir>/tls/`, bind the TCP
    /// listener, and compute [`LanTlsSetup`] (resolved bind address, URLs, pair URI, QR code).
    pub async fn bind(opts: TlsServeOptions) -> Result<Self, TlsServeError> {
        let material = ensure_tls_cert(&opts.data_dir, opts.bind_addr)?;
        let tls_config = build_server_config(&material)?;
        let listener = TcpListener::bind(opts.bind_addr)
            .await
            .map_err(|e| TlsServeError::Io(format!("bind {}: {e}", opts.bind_addr)))?;
        let bind_addr = listener
            .local_addr()
            .map_err(|e| TlsServeError::Io(format!("local_addr: {e}")))?;

        let (urls, pair_addrs) = discover_endpoints(bind_addr);
        let server_name = opts.server_name.or_else(local_hostname);
        let pair_url = build_pair_url(&pair_addrs, &material.fingerprint, server_name.as_deref());
        let qr_ascii = creds::qr(&pair_url).map_err(|e| TlsServeError::Qr(e.to_string()))?;

        let setup = LanTlsSetup {
            bind_addr,
            fingerprint: material.fingerprint,
            urls,
            pair_url,
            qr_ascii,
        };

        tracing::info!(
            bind_addr = %setup.bind_addr,
            fingerprint = %setup.fingerprint,
            urls_count = setup.urls.len(),
            mdns = opts.enable_mdns,
            "bound HTTPS/TLS listener"
        );

        Ok(Self {
            listener,
            tls_config,
            setup,
            enable_mdns: opts.enable_mdns,
            drain_timeout: opts.drain_timeout,
        })
    }

    /// Inspect the resolved bind address, certificate fingerprint, URLs, pair URI, and QR code.
    pub fn setup(&self) -> &LanTlsSetup {
        &self.setup
    }

    /// Access the underlying `rustls::ServerConfig`.
    pub fn tls_config(&self) -> Arc<ServerConfig> {
        Arc::clone(&self.tls_config)
    }

    /// Serve `router` over HTTPS until `shutdown_rx` becomes `true` (or its sender drops),
    /// then gracefully drain active connections up to `drain_timeout` and unregister mDNS.
    pub async fn serve(
        self,
        router: Router,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> Result<(), TlsServeError> {
        let _mdns_guard = self
            .enable_mdns
            .then(|| start_mdns(&self.setup.fingerprint, self.setup.bind_addr));

        let Self {
            listener,
            tls_config,
            setup,
            drain_timeout,
            ..
        } = self;

        tracing::info!(
            bind_addr = %setup.bind_addr,
            "HTTPS/TLS server loop started"
        );

        let mut connections: JoinSet<()> = JoinSet::new();

        loop {
            tokio::select! {
                biased;
                _ = wait_shutdown(&mut shutdown_rx) => {
                    break;
                }
                accepted = listener.accept() => {
                    while connections.try_join_next().is_some() {}
                    match accepted {
                        Ok((tcp, peer)) => {
                            let _ = tcp.set_nodelay(true);
                            let cfg = Arc::clone(&tls_config);
                            let app = router.clone();
                            let mut conn_shutdown = shutdown_rx.clone();
                            connections.spawn(async move {
                                serve_connection(tcp, peer, cfg, app, &mut conn_shutdown).await;
                            });
                        }
                        Err(err) if is_transient_accept_error(&err) => {
                            tracing::warn!(
                                bind_addr = %setup.bind_addr,
                                error = %err,
                                "transient TCP accept error on TLS listener"
                            );
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                        Err(err) => {
                            tracing::error!(
                                bind_addr = %setup.bind_addr,
                                error = %err,
                                "fatal TCP accept error on TLS listener"
                            );
                            return Err(TlsServeError::Io(format!(
                                "accept {}: {err}",
                                setup.bind_addr
                            )));
                        }
                    }
                }
            }
        }

        // Stop accepting new TCP connections immediately while draining active ones.
        drop(listener);
        tracing::info!(
            bind_addr = %setup.bind_addr,
            active_connections = connections.len(),
            "HTTPS/TLS listener shutting down"
        );

        let drained = tokio::time::timeout(drain_timeout, async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() && !connections.is_empty() {
            tracing::warn!(
                bind_addr = %setup.bind_addr,
                remaining_connections = connections.len(),
                "TLS connection drain timed out; aborting remaining connections"
            );
        }
        connections.abort_all();

        Ok(())
    }
}

/// Convenience one-shot entry point that binds TLS, optionally notifies `ready_tx` with the
/// resolved [`LanTlsSetup`] as soon as the socket is listening, serves `router` over HTTPS
/// with mDNS + graceful shutdown, and returns [`LanTlsSetup`] on clean exit.
pub async fn serve_https(
    opts: TlsServeOptions,
    router: Router,
    shutdown_rx: watch::Receiver<bool>,
    ready_tx: Option<oneshot::Sender<LanTlsSetup>>,
) -> Result<LanTlsSetup, TlsServeError> {
    let prepared = PreparedTlsServer::bind(opts).await?;
    let setup = prepared.setup().clone();
    if let Some(tx) = ready_tx {
        let _ = tx.send(setup.clone());
    }
    prepared.serve(router, shutdown_rx).await?;
    Ok(setup)
}

/// Serve `router` concurrently on a primary plaintext HTTP listener (typically `127.0.0.1:7421`)
/// and a secondary pinned-TLS HTTPS + mDNS LAN listener (typically `0.0.0.0:7422`), sharing the
/// exact same `AppState`, `Router`, and graceful `shutdown_rx`.
pub async fn serve_dual(
    http_listener: TcpListener,
    tls_server: PreparedTlsServer,
    router: Router,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(), TlsServeError> {
    let drain_timeout = tls_server.drain_timeout;
    let http_addr = http_listener.local_addr().ok();
    let tls_addr = tls_server.setup().bind_addr;
    tracing::info!(
        http_addr = ?http_addr,
        tls_addr = %tls_addr,
        "dual HTTP+HTTPS listeners starting"
    );
    let http_router = router.clone();
    let mut http_shutdown = shutdown_rx.clone();
    let mut http_drain_shutdown = shutdown_rx.clone();

    let http_fut = async move {
        let mut serve_fut = std::pin::pin!(async {
            axum::serve(http_listener, http_router)
                .with_graceful_shutdown(async move {
                    wait_shutdown(&mut http_shutdown).await;
                })
                .await
        });

        tokio::select! {
            res = &mut serve_fut => res.map_err(|e| TlsServeError::Io(format!("http serve: {e}"))),
            _ = async {
                wait_shutdown(&mut http_drain_shutdown).await;
                tokio::time::sleep(drain_timeout).await;
            } => Ok(()),
        }
    };

    let tls_fut = tls_server.serve(router, shutdown_rx);
    tokio::try_join!(http_fut, tls_fut)?;
    tracing::info!(
        http_addr = ?http_addr,
        tls_addr = %tls_addr,
        "dual HTTP+HTTPS listeners stopped"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Certificate Persistence & rustls ServerConfig
// ---------------------------------------------------------------------------

/// Load an existing self-signed cert+key from `<data_dir>/tls/` or generate and persist a new
/// one with SANs covering loopback, RFC 1918 LAN, Tailscale/CGNAT IPs, `bind_addr`, and hostname.
pub fn ensure_tls_cert(
    data_dir: &Path,
    bind_addr: SocketAddr,
) -> Result<TlsMaterial, TlsServeError> {
    let tls_dir = data_dir.join("tls");
    fs::create_dir_all(&tls_dir)
        .map_err(|e| TlsServeError::Io(format!("{}: {e}", tls_dir.display())))?;
    set_dir_owner_only(&tls_dir)?;

    let _lock = lock_tls_dir(&tls_dir)?;
    fix_file_modes(&tls_dir)?;

    let cert_path = tls_dir.join("cert.pem");
    let key_path = tls_dir.join("key.pem");

    let (cert_der, key_der, generated, sans_count) =
        match (fs::read(&cert_path), fs::read(&key_path)) {
            (Ok(cert_pem), Ok(key_pem)) => {
                let cert = CertificateDer::from_pem_slice(&cert_pem)
                    .map_err(|e| TlsServeError::Cert(format!("{}: {e}", cert_path.display())))?;
                let key = PrivateKeyDer::from_pem_slice(&key_pem)
                    .map_err(|e| TlsServeError::Cert(format!("{}: {e}", key_path.display())))?;
                (cert.to_vec(), key, false, 0usize)
            }
            _ => {
                let sans = collect_cert_sans(bind_addr);
                let sans_count = sans.len();
                let certified = rcgen::generate_simple_self_signed(sans)
                    .map_err(|e| TlsServeError::Cert(format!("generate self-signed cert: {e}")))?;
                creds::write_private(&key_path, certified.signing_key.serialize_pem().as_bytes())
                    .map_err(|e| TlsServeError::Io(e.to_string()))?;
                creds::write_private(&cert_path, certified.cert.pem().as_bytes())
                    .map_err(|e| TlsServeError::Io(e.to_string()))?;
                let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                    certified.signing_key.serialize_der(),
                ));
                (certified.cert.der().to_vec(), key_der, true, sans_count)
            }
        };

    let fingerprint = creds::fingerprint(&cert_der);
    if generated {
        tracing::info!(
            fingerprint = %fingerprint,
            cert_path = %cert_path.display(),
            sans_count,
            "generated new self-signed TLS certificate"
        );
    } else {
        tracing::info!(
            fingerprint = %fingerprint,
            cert_path = %cert_path.display(),
            "loaded existing self-signed TLS certificate"
        );
    }
    Ok(TlsMaterial {
        cert_der,
        key_der,
        fingerprint,
    })
}

/// Build a `rustls::ServerConfig` backed by `aws-lc-rs` for HTTP/1.1 TLS serving.
pub fn build_server_config(material: &TlsMaterial) -> Result<Arc<ServerConfig>, TlsServeError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| TlsServeError::Tls(format!("protocol versions: {e}")))?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(material.cert_der.clone())],
            material.key_der.clone_key(),
        )
        .map_err(|e| TlsServeError::Tls(format!("certificate/key: {e}")))?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

fn collect_cert_sans(bind_addr: SocketAddr) -> Vec<String> {
    let mut sans: Vec<String> = vec!["localhost".into(), "127.0.0.1".into(), "::1".into()];
    for ip in net::local_addrs() {
        let s = ip.to_string();
        if !sans.contains(&s) {
            sans.push(s);
        }
    }
    if !bind_addr.ip().is_unspecified() {
        let s = bind_addr.ip().to_string();
        if !sans.contains(&s) {
            sans.push(s);
        }
    }
    if let Some(host) = local_hostname() {
        if is_valid_dns_san(&host) && !sans.iter().any(|x| x.eq_ignore_ascii_case(&host)) {
            sans.push(host.clone());
        }
        if !host.to_ascii_lowercase().ends_with(".local") {
            let mdns_host = format!("{host}.local");
            if is_valid_dns_san(&mdns_host)
                && !sans.iter().any(|x| x.eq_ignore_ascii_case(&mdns_host))
            {
                sans.push(mdns_host);
            }
        }
    }
    sans
}

fn is_valid_dns_san(name: &str) -> bool {
    if name.is_empty() || name.len() > 253 || name.starts_with('.') || name.ends_with('.') {
        return false;
    }
    let labels: Vec<&str> = name.split('.').collect();
    let all_labels_ok = labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if !all_labels_ok {
        return false;
    }
    // Reject all-numeric final labels (not valid DNS TLDs and could confuse IP parsing).
    !labels
        .last()
        .is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
}

fn local_hostname() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `gethostname` writes a NUL-terminated string up to `buf.len()` bytes.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
        if rc == 0 {
            let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(raw) = std::str::from_utf8(&buf[..len]) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn set_dir_owner_only(dir: &Path) -> Result<(), TlsServeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| TlsServeError::Io(format!("{}: {e}", dir.display())))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn fix_file_modes(dir: &Path) -> Result<(), TlsServeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for entry in fs::read_dir(dir)
            .map_err(|e| TlsServeError::Io(format!("{}: {e}", dir.display())))?
            .flatten()
        {
            let path = entry.path();
            if path.is_file() {
                match fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        return Err(TlsServeError::Io(format!("{}: {e}", path.display())));
                    }
                    _ => {}
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn lock_tls_dir(tls_dir: &Path) -> Result<fs::File, TlsServeError> {
    let lock_path = tls_dir.join("lock");
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| TlsServeError::Io(format!("{}: {e}", lock_path.display())))?
    };
    #[cfg(not(unix))]
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| TlsServeError::Io(format!("{}: {e}", lock_path.display())))?;

    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                if start.elapsed() >= CERT_LOCK_TIMEOUT {
                    return Err(TlsServeError::Io(format!(
                        "{}: lock busy",
                        lock_path.display()
                    )));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(TlsServeError::Io(format!("{}: {e}", lock_path.display())));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Endpoint Discovery & Pairing URL Formatting
// ---------------------------------------------------------------------------

/// Compute `(https_urls, pair_host_ports)` from the bound socket address.
///
/// - When bound to an unspecified address (`0.0.0.0` or `::`), discovers RFC 1918 LAN,
///   Tailscale/CGNAT, and loopback addresses via [`net::local_addrs`], ordering LAN first,
///   then Tailscale, then loopback. `pair_host_ports` prefers non-loopback addresses when any
///   are present so phones/laptops on the LAN/Tailscale connect directly.
/// - When bound to a specific IP (e.g. `127.0.0.1:port` or `192.168.1.20:port`), returns
///   that exact address so URLs and `pair_url` always point to a reachable interface.
fn discover_endpoints(bind_addr: SocketAddr) -> (Vec<String>, Vec<String>) {
    let port = bind_addr.port();
    if !bind_addr.ip().is_unspecified() {
        let host_port = bind_addr.to_string();
        let url = format!("https://{host_port}");
        return (vec![url], vec![host_port]);
    }

    let addrs = net::local_addrs();
    let mut non_loopback = Vec::new();
    let mut loopback = Vec::new();
    for ip in addrs {
        let hp = SocketAddr::new(IpAddr::V4(ip), port).to_string();
        if ip.is_loopback() {
            loopback.push(hp);
        } else {
            non_loopback.push(hp);
        }
    }

    let mut all_host_ports = non_loopback.clone();
    all_host_ports.extend(loopback.iter().cloned());
    if all_host_ports.is_empty() {
        all_host_ports.push(format!("127.0.0.1:{port}"));
    }

    let urls = all_host_ports
        .iter()
        .map(|hp| format!("https://{hp}"))
        .collect();
    let pair_addrs = if non_loopback.is_empty() {
        all_host_ports
    } else {
        non_loopback
    };
    (urls, pair_addrs)
}

fn mdns_bound_addrs(bind_addr: SocketAddr) -> Vec<SocketAddr> {
    if !bind_addr.ip().is_unspecified() {
        return vec![bind_addr];
    }
    let port = bind_addr.port();
    net::local_addrs()
        .into_iter()
        .filter(|ip| !ip.is_loopback())
        .map(|ip| SocketAddr::new(IpAddr::V4(ip), port))
        .collect()
}

fn pct_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b':' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Build an `estado://pair?addr=...&fp=...[&name=...]` URI compatible with
/// `estado_client::v2::parse_pair_login_url`.
pub fn build_pair_url(addrs: &[String], fingerprint: &str, name: Option<&str>) -> String {
    let mut out = String::from("estado://pair?");
    for addr in addrs {
        out.push_str("addr=");
        out.push_str(&pct_encode(addr));
        out.push('&');
    }
    out.push_str("fp=");
    out.push_str(&fingerprint.to_ascii_lowercase());
    if let Some(n) = name.map(str::trim).filter(|n| !n.is_empty()) {
        out.push_str("&name=");
        out.push_str(&pct_encode(n));
    }
    out
}

/// Build a 1-scan `estado://pair?addr=...&fp=...&code=...[&name=...]` URI compatible with both
/// `estado_client::v2::parse_pair_login_url` and the mobile/web `parsePairInput` parser.
pub fn build_pair_url_with_code(
    addrs: &[String],
    fingerprint: &str,
    code: &str,
    name: Option<&str>,
) -> String {
    let mut out = String::from("estado://pair?");
    for addr in addrs {
        out.push_str("addr=");
        out.push_str(&pct_encode(addr));
        out.push('&');
    }
    out.push_str("fp=");
    out.push_str(&fingerprint.to_ascii_lowercase());
    out.push_str("&code=");
    out.push_str(&pct_encode(code));
    if let Some(n) = name.map(str::trim).filter(|n| !n.is_empty()) {
        out.push_str("&name=");
        out.push_str(&pct_encode(n));
    }
    out
}

// ---------------------------------------------------------------------------
// Connection Handling & Async rustls Stream
// ---------------------------------------------------------------------------

async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

fn is_transient_accept_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
    ) || matches!(err.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
}

async fn serve_connection(
    tcp: TcpStream,
    peer: SocketAddr,
    tls_config: Arc<ServerConfig>,
    router: Router,
    shutdown_rx: &mut watch::Receiver<bool>,
) {
    let tls_stream = tokio::select! {
        biased;
        _ = wait_shutdown(shutdown_rx) => return,
        res = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, accept_tls(tcp, tls_config)) => {
            match res {
                Ok(Ok(stream)) => stream,
                Ok(Err(err)) => {
                    if matches!(
                        err.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::BrokenPipe
                    ) {
                        tracing::debug!(%peer, error = %err, "TLS handshake closed before completion");
                    } else {
                        tracing::warn!(%peer, error = %err, "TLS handshake failed");
                    }
                    return;
                }
                Err(_) => {
                    tracing::warn!(
                        %peer,
                        timeout_secs = TLS_HANDSHAKE_TIMEOUT.as_secs(),
                        "TLS handshake timed out"
                    );
                    return;
                }
            }
        }
    };

    let io = TokioIo::new(tls_stream);
    let service = service_fn(move |req: hyper::Request<Incoming>| {
        let svc = router.clone();
        async move {
            let req = req.map(axum::body::Body::new);
            svc.oneshot(req).await
        }
    });

    let mut conn = std::pin::pin!(
        http1::Builder::new()
            .keep_alive(true)
            .serve_connection(io, service)
    );

    tokio::select! {
        res = &mut conn => {
            if let Err(err) = res {
                tracing::debug!(%peer, error = %err, "HTTPS connection ended with error");
            }
        }
        _ = wait_shutdown(shutdown_rx) => {
            conn.as_mut().graceful_shutdown();
            let _ = conn.await;
        }
    }
}

struct SyncReadAdapter<'a, 'b, S> {
    io: &'a mut S,
    cx: &'a mut Context<'b>,
}

impl<S: AsyncRead + Unpin> io::Read for SyncReadAdapter<'_, '_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut read_buf = ReadBuf::new(buf);
        match Pin::new(&mut *self.io).poll_read(self.cx, &mut read_buf) {
            Poll::Ready(Ok(())) => Ok(read_buf.filled().len()),
            Poll::Ready(Err(e)) => Err(e),
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }
}

struct SyncWriteAdapter<'a, 'b, S> {
    io: &'a mut S,
    cx: &'a mut Context<'b>,
}

impl<S: AsyncWrite + Unpin> io::Write for SyncWriteAdapter<'_, '_, S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match Pin::new(&mut *self.io).poll_write(self.cx, buf) {
            Poll::Ready(Ok(n)) => Ok(n),
            Poll::Ready(Err(e)) => Err(e),
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match Pin::new(&mut *self.io).poll_flush(self.cx) {
            Poll::Ready(Ok(())) => Ok(()),
            Poll::Ready(Err(e)) => Err(e),
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }
}

/// Async TLS server stream bridging `rustls::ServerConnection` onto a Tokio `AsyncRead + AsyncWrite`.
struct AsyncTlsStream<S> {
    io: S,
    session: ServerConnection,
    eof: bool,
    close_notify_sent: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncTlsStream<S> {
    fn poll_drain_write(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.session.wants_write() {
            let mut writer = SyncWriteAdapter {
                io: &mut self.io,
                cx,
            };
            match self.session.write_tls(&mut writer) {
                Ok(0) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "underlying stream returned 0 while writing TLS record",
                    )));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
        Poll::Ready(Ok(()))
    }

    fn poll_handshake(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            if self.session.wants_write() {
                ready!(self.poll_drain_write(cx))?;
            }
            if !self.session.is_handshaking() {
                ready!(Pin::new(&mut self.io).poll_flush(cx))?;
                return Poll::Ready(Ok(()));
            }
            if !self.session.wants_read() {
                continue;
            }
            let mut reader = SyncReadAdapter {
                io: &mut self.io,
                cx,
            };
            match self.session.read_tls(&mut reader) {
                Ok(0) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "EOF during TLS handshake",
                    )));
                }
                Ok(_) => {
                    if let Err(tls_err) = self.session.process_new_packets() {
                        // Best-effort flush of any TLS alert generated for the peer.
                        let _ = self.poll_drain_write(cx);
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            tls_err,
                        )));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

async fn accept_tls<S: AsyncRead + AsyncWrite + Unpin>(
    io: S,
    config: Arc<ServerConfig>,
) -> io::Result<AsyncTlsStream<S>> {
    let session = ServerConnection::new(config)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let mut stream = AsyncTlsStream {
        io,
        session,
        eof: false,
        close_notify_sent: false,
    };
    poll_fn(|cx| stream.poll_handshake(cx)).await?;
    Ok(stream)
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for AsyncTlsStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if buf.remaining() == 0 || this.eof {
            return Poll::Ready(Ok(()));
        }

        loop {
            match this.session.reader().read(buf.initialize_unfilled()) {
                Ok(0) => {
                    this.eof = true;
                    return Poll::Ready(Ok(()));
                }
                Ok(n) => {
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Poll::Ready(Err(e)),
            }

            if this.session.wants_write() {
                match this.poll_drain_write(cx) {
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                    Poll::Pending if !this.session.wants_read() => return Poll::Pending,
                    Poll::Pending | Poll::Ready(Ok(())) => {}
                }
            }

            let mut reader = SyncReadAdapter {
                io: &mut this.io,
                cx,
            };
            match this.session.read_tls(&mut reader) {
                Ok(0) => {
                    this.eof = true;
                    return Poll::Ready(Ok(()));
                }
                Ok(_) => {
                    if let Err(tls_err) = this.session.process_new_packets() {
                        let _ = this.poll_drain_write(cx);
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            tls_err,
                        )));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for AsyncTlsStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        // Apply backpressure: flush any buffered ciphertext before accepting more plaintext.
        ready!(this.poll_drain_write(cx))?;
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let n = this.session.writer().write(buf)?;
        match this.poll_drain_write(cx) {
            Poll::Ready(Ok(())) | Poll::Pending => Poll::Ready(Ok(n)),
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_drain_write(cx))?;
        Pin::new(&mut this.io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.close_notify_sent {
            this.session.send_close_notify();
            this.close_notify_sent = true;
        }
        ready!(this.poll_drain_write(cx))?;
        Pin::new(&mut this.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_url_round_trips_through_v2_parser() {
        let fp = "a1".repeat(32);
        let url = build_pair_url(
            &["192.168.1.42:7420".into(), "100.64.0.9:7420".into()],
            &fp.to_uppercase(),
            Some("studio mac"),
        );
        assert_eq!(
            url,
            format!(
                "estado://pair?addr=192.168.1.42:7420&addr=100.64.0.9:7420&fp={fp}&name=studio%20mac"
            )
        );
        let parsed = estado_client::v2::parse_pair_login_url(&url)
            .unwrap()
            .expect("should parse as pair URL");
        assert_eq!(parsed.0, "https://192.168.1.42:7420");
        assert_eq!(parsed.1, fp);
        assert_eq!(parsed.2.as_deref(), Some("studio mac"));

        // IPv6 bracketed address also round-trips cleanly.
        let v6_url = build_pair_url(&["[::1]:8443".into()], &fp, None);
        let parsed_v6 = estado_client::v2::parse_pair_login_url(&v6_url)
            .unwrap()
            .expect("should parse IPv6 pair URL");
        assert_eq!(parsed_v6.0, "https://[::1]:8443");
        assert_eq!(parsed_v6.1, fp);
        assert_eq!(parsed_v6.2, None);
    }

    #[test]
    fn valid_dns_san_filters_invalid_hostnames() {
        assert!(is_valid_dns_san("macbook-pro"));
        assert!(is_valid_dns_san("macbook.local"));
        assert!(is_valid_dns_san("host-1.corp.example"));
        assert!(!is_valid_dns_san(""));
        assert!(!is_valid_dns_san("-bad"));
        assert!(!is_valid_dns_san("bad-"));
        assert!(!is_valid_dns_san("has space"));
        assert!(!is_valid_dns_san("127.0.0.1"));
        assert!(!is_valid_dns_san(".leading.dot"));
    }

    #[test]
    fn ensure_tls_cert_persists_owner_only_files_under_data_dir_tls() {
        let tmp = tempfile::tempdir().unwrap();
        let bind: SocketAddr = "127.0.0.1:7420".parse().unwrap();

        let first = ensure_tls_cert(tmp.path(), bind).unwrap();
        assert_eq!(first.fingerprint.len(), 64);
        assert_eq!(first.fingerprint, creds::fingerprint(&first.cert_der));
        let _cfg = build_server_config(&first).unwrap();

        let tls_dir = tmp.path().join("tls");
        assert!(tls_dir.join("cert.pem").is_file());
        assert!(tls_dir.join("key.pem").is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&tls_dir).unwrap().permissions().mode() & 0o777;
            let key_mode = fs::metadata(tls_dir.join("key.pem"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let cert_mode = fs::metadata(tls_dir.join("cert.pem"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(key_mode, 0o600);
            assert_eq!(cert_mode, 0o600);
        }

        // Second call reloads the exact same cert & fingerprint.
        let second = ensure_tls_cert(tmp.path(), bind).unwrap();
        assert_eq!(first.fingerprint, second.fingerprint);
        assert_eq!(first.cert_der, second.cert_der);
    }

    #[test]
    fn discover_endpoints_handles_loopback_specific_and_unspecified() {
        let (urls, pair) = discover_endpoints("127.0.0.1:8443".parse().unwrap());
        assert_eq!(urls, vec!["https://127.0.0.1:8443"]);
        assert_eq!(pair, vec!["127.0.0.1:8443"]);

        let (lan_urls, lan_pair) = discover_endpoints("192.168.1.15:8443".parse().unwrap());
        assert_eq!(lan_urls, vec!["https://192.168.1.15:8443"]);
        assert_eq!(lan_pair, vec!["192.168.1.15:8443"]);

        let (all_urls, all_pair) = discover_endpoints("0.0.0.0:8443".parse().unwrap());
        assert!(!all_urls.is_empty());
        assert!(
            all_urls
                .iter()
                .all(|u| u.starts_with("https://") && u.ends_with(":8443"))
        );
        assert!(!all_pair.is_empty());
        assert!(all_pair.iter().all(|a| a.ends_with(":8443")));
    }
}
