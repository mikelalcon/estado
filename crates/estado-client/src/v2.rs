//! Unified Estado v2 HTTP/1.1 + SSE transport (`LoopbackHttp`, `WebPkiHttps`, `PinnedTls`)
//! and atomic `~/.estado/v2/servers.json` configuration store.

use crate::Pinned;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
/// Longer than the server's 15s SSE keep-alive pings so dead sockets are detected cleanly.
pub const DEFAULT_SSE_READ_TIMEOUT: Duration = Duration::from_secs(40);
/// Upper bound on a single JSON HTTP response body (16 MiB).
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
/// Upper bound on SSE response headers (64 KiB).
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Strip any `?query` (or `#fragment`) suffix from an HTTP request path before logging.
fn sanitize_log_path(path: &str) -> &str {
    path.split(['?', '#']).next().unwrap_or(path)
}

// ---------------------------------------------------------------------------
// Typed Errors
// ---------------------------------------------------------------------------

/// Typed error returned by [`V2Client`] requests and SSE streams.
#[derive(Clone, Debug, PartialEq)]
pub enum V2ClientError {
    /// Invalid URL, disallowed plaintext non-loopback HTTP, or TLS configuration failure.
    Config(String),
    /// Network, DNS, socket timeout, TLS handshake, or wire-framing error (retryable).
    Transport(String),
    /// Server explicitly rejected credentials (`401 Unauthorized` or `403 Forbidden`; non-retryable).
    AuthRejected {
        status: u16,
        code: Option<String>,
        message: String,
    },
    /// Non-2xx, non-auth HTTP response status.
    HttpStatus {
        status: u16,
        code: Option<String>,
        message: String,
        body: Value,
    },
}

impl V2ClientError {
    pub fn is_auth_rejected(&self) -> bool {
        matches!(self, Self::AuthRejected { .. })
    }

    pub fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::AuthRejected { status, .. } | Self::HttpStatus { status, .. } => Some(*status),
            Self::Config(_) | Self::Transport(_) => None,
        }
    }
}

impl fmt::Display for V2ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "client configuration error: {msg}"),
            Self::Transport(msg) => write!(f, "transport error: {msg}"),
            Self::AuthRejected {
                status,
                code,
                message,
            } => {
                if let Some(c) = code {
                    write!(f, "HTTP {status} ({c}): {message}")
                } else {
                    write!(f, "HTTP {status}: {message}")
                }
            }
            Self::HttpStatus {
                status,
                code,
                message,
                ..
            } => {
                if let Some(c) = code {
                    write!(f, "HTTP {status} ({c}): {message}")
                } else {
                    write!(f, "HTTP {status}: {message}")
                }
            }
        }
    }
}

impl std::error::Error for V2ClientError {}

// ---------------------------------------------------------------------------
// URL Parsing & Transport Mode
// ---------------------------------------------------------------------------

/// Transport mode selected for a [`V2Client`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum V2Transport {
    /// Plain HTTP over TCP (strictly loopback unless `allow_insecure_http == true`).
    LoopbackHttp,
    /// HTTPS pinned to a specific lowercase SHA-256 leaf certificate fingerprint.
    PinnedTls { fingerprint: String },
    /// Standard HTTPS verified against system WebPKI root certificates.
    WebPkiHttps,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub base_path: String,
}

impl ParsedUrl {
    /// Host header value (`host`, `[ipv6]`, or `host:port` when non-default).
    pub fn host_header(&self) -> String {
        let host_part = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        if self.port == default_port {
            host_part
        } else {
            format!("{host_part}:{}", self.port)
        }
    }

    /// Canonical normalized server URL without trailing slash.
    pub fn canonical_url(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host_header(), self.base_path)
    }

    fn full_path(&self, path: &str) -> String {
        if self.base_path.is_empty() {
            path.to_string()
        } else {
            format!("{}{}", self.base_path, path)
        }
    }
}

/// True iff `host` refers to a loopback address (`127.0.0.1`, `::1`, or `localhost`).
pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Parse a `estado://pair?addr=...&fp=...[&name=...]` LAN self-signed URL into
/// `(https_url, fingerprint, optional_name)`.
pub fn parse_pair_login_url(
    raw: &str,
) -> Result<Option<(String, String, Option<String>)>, V2ClientError> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("estado://pair?") else {
        return Ok(None);
    };
    let mut addr: Option<String> = None;
    let mut fp: Option<String> = None;
    let mut name: Option<String> = None;
    for pair in rest.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let val = pct_decode(v).map_err(V2ClientError::Config)?;
        match k {
            "addr" if addr.is_none() => addr = Some(val),
            "fp" => fp = Some(val.to_ascii_lowercase()),
            "name" => name = Some(val),
            _ => {}
        }
    }
    let addr = addr
        .filter(|s| !s.is_empty())
        .ok_or_else(|| V2ClientError::Config("pair URL missing `addr` parameter".into()))?;
    let fp = fp
        .filter(|s| !s.is_empty())
        .ok_or_else(|| V2ClientError::Config("pair URL missing `fp` parameter".into()))?;
    if fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(V2ClientError::Config(
            "pair URL `fp` must be a 64-char SHA-256 hex fingerprint".into(),
        ));
    }
    Ok(Some((format!("https://{addr}"), fp, name)))
}

fn pct_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(format!("incomplete percent-escape in {s:?}"));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| format!("invalid percent-escape in {s:?}"))?;
            let val = u8::from_str_radix(hex, 16)
                .map_err(|_| format!("invalid hex escape %{hex} in {s:?}"))?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("non-UTF-8 value in {s:?}"))
}

/// Parse and validate a server URL and choose its [`V2Transport`].
pub fn parse_server_url(
    raw: &str,
    tls_fingerprint: Option<&str>,
    allow_insecure_http: bool,
) -> Result<(ParsedUrl, V2Transport), V2ClientError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(V2ClientError::Config("server URL is empty".into()));
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(V2ClientError::Config(
            "server URL contains whitespace or control characters".into(),
        ));
    }

    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        ("http".to_string(), r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        ("https".to_string(), r)
    } else {
        return Err(V2ClientError::Config(format!(
            "unsupported URL scheme in {trimmed:?} (expected http:// or https://)"
        )));
    };

    if rest.contains('?') || rest.contains('#') {
        return Err(V2ClientError::Config(
            "server base URL must not contain query parameters or fragments".into(),
        ));
    }

    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(V2ClientError::Config(format!(
            "invalid server authority in {trimmed:?}"
        )));
    }

    let default_port: u16 = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err(V2ClientError::Config(format!(
                "unclosed IPv6 literal in {trimmed:?}"
            )));
        };
        if ipv6.is_empty() {
            return Err(V2ClientError::Config(format!(
                "empty IPv6 literal in {trimmed:?}"
            )));
        }
        let port = if tail.is_empty() {
            default_port
        } else if let Some(p_str) = tail.strip_prefix(':') {
            p_str.parse::<u16>().map_err(|_| {
                V2ClientError::Config(format!("invalid port {p_str:?} in {trimmed:?}"))
            })?
        } else {
            return Err(V2ClientError::Config(format!(
                "unexpected characters after IPv6 literal in {trimmed:?}"
            )));
        };
        (ipv6.to_string(), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err(V2ClientError::Config(format!(
                "IPv6 address must be bracketed in {trimmed:?}"
            )));
        }
        let port = p_str
            .parse::<u16>()
            .map_err(|_| V2ClientError::Config(format!("invalid port {p_str:?} in {trimmed:?}")))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };

    if host.is_empty() {
        return Err(V2ClientError::Config(format!(
            "missing host in {trimmed:?}"
        )));
    }

    let base_path = raw_path.trim_end_matches('/').to_string();
    let fp_clean = tls_fingerprint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let transport = match scheme.as_str() {
        "http" => {
            if fp_clean.is_some() {
                return Err(V2ClientError::Config(
                    "tls_fingerprint cannot be combined with plaintext http://".into(),
                ));
            }
            if !is_loopback_host(&host) && !allow_insecure_http {
                return Err(V2ClientError::Config(format!(
                    "refusing plaintext http:// to non-loopback host {host:?}; use https:// or pass --allow-insecure-http"
                )));
            }
            V2Transport::LoopbackHttp
        }
        "https" => {
            if let Some(fp) = fp_clean {
                if fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(V2ClientError::Config(
                        "tls_fingerprint must be a 64-char SHA-256 hex string".into(),
                    ));
                }
                V2Transport::PinnedTls { fingerprint: fp }
            } else {
                V2Transport::WebPkiHttps
            }
        }
        _ => unreachable!(),
    };

    Ok((
        ParsedUrl {
            scheme,
            host,
            port,
            base_path,
        },
        transport,
    ))
}

// ---------------------------------------------------------------------------
// Unified V2Client
// ---------------------------------------------------------------------------

/// Unified HTTP/1.1 + SSE client for Estado v2 servers (local & remote).
#[derive(Clone, Debug)]
pub struct V2Client {
    url: ParsedUrl,
    transport: V2Transport,
    connect_timeout: Duration,
    read_timeout: Duration,
}

enum V2Stream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for V2Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for V2Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

fn load_system_root_store() -> Result<RootCertStore, V2ClientError> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(env_file) = std::env::var("SSL_CERT_FILE")
        && !env_file.trim().is_empty()
    {
        candidates.push(PathBuf::from(env_file.trim()));
    }
    candidates.extend([
        PathBuf::from("/etc/ssl/cert.pem"),
        PathBuf::from("/etc/ssl/certs/ca-certificates.crt"),
        PathBuf::from("/etc/pki/tls/certs/ca-bundle.crt"),
        PathBuf::from("/etc/ssl/ca-bundle.pem"),
    ]);

    let mut roots = RootCertStore::empty();
    let mut loaded = 0usize;
    let mut last_err: Option<String> = None;

    for path in candidates {
        if !path.is_file() {
            continue;
        }
        match CertificateDer::pem_file_iter(&path) {
            Ok(iter) => {
                for item in iter {
                    if let Ok(cert) = item
                        && roots.add(cert).is_ok()
                    {
                        loaded += 1;
                    }
                }
                if loaded > 0 {
                    return Ok(roots);
                }
            }
            Err(e) => {
                last_err = Some(format!("{}: {e}", path.display()));
            }
        }
    }

    Err(V2ClientError::Config(format!(
        "could not load system TLS root certificates (checked $SSL_CERT_FILE and standard OS CA bundles){}",
        last_err.map(|e| format!(": {e}")).unwrap_or_default()
    )))
}

fn build_webpki_tls_config() -> Result<Arc<ClientConfig>, V2ClientError> {
    let roots = load_system_root_store()?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| V2ClientError::Config(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

fn build_pinned_tls_config(fingerprint: &str) -> Result<Arc<ClientConfig>, V2ClientError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| V2ClientError::Config(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned {
            fingerprint: fingerprint.to_ascii_lowercase(),
            provider,
        }))
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

impl V2Client {
    /// Construct a `V2Client` from a server URL, optional pinned SHA-256 certificate fingerprint,
    /// and explicit opt-in flag for non-loopback plaintext HTTP.
    pub fn new(
        server_url: &str,
        tls_fingerprint: Option<&str>,
        allow_insecure_http: bool,
    ) -> Result<Self, V2ClientError> {
        let (url, transport) = parse_server_url(server_url, tls_fingerprint, allow_insecure_http)?;
        Ok(Self {
            url,
            transport,
            connect_timeout: CONNECT_TIMEOUT,
            read_timeout: READ_TIMEOUT,
        })
    }

    /// Construct a `V2Client` directly from a saved [`V2ServerEntry`].
    pub fn from_entry(entry: &V2ServerEntry) -> Result<Self, V2ClientError> {
        Self::new(
            &entry.server_url,
            entry.tls_fingerprint.as_deref(),
            entry.allow_insecure_http,
        )
    }

    pub fn canonical_url(&self) -> String {
        self.url.canonical_url()
    }

    pub fn transport(&self) -> &V2Transport {
        &self.transport
    }

    pub fn with_timeouts(mut self, connect: Duration, read: Duration) -> Self {
        self.connect_timeout = connect;
        self.read_timeout = read;
        self
    }

    fn connect(&self, read_timeout: Duration) -> Result<V2Stream, V2ClientError> {
        let addr_tuple = (self.url.host.as_str(), self.url.port);
        let addrs: Vec<_> = addr_tuple
            .to_socket_addrs()
            .map_err(|e| {
                V2ClientError::Transport(format!(
                    "resolve {}:{}: {e}",
                    self.url.host, self.url.port
                ))
            })?
            .collect();
        if addrs.is_empty() {
            return Err(V2ClientError::Transport(format!(
                "no addresses resolved for {}:{}",
                self.url.host, self.url.port
            )));
        }

        let mut last_err = None;
        let mut connected = None;
        for sa in addrs {
            match TcpStream::connect_timeout(&sa, self.connect_timeout) {
                Ok(tcp) => {
                    connected = Some(tcp);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp = connected.ok_or_else(|| {
            V2ClientError::Transport(format!(
                "connect {}:{}: {}",
                self.url.host,
                self.url.port,
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "connection failed".into())
            ))
        })?;
        tcp.set_read_timeout(Some(read_timeout))
            .map_err(|e| V2ClientError::Transport(format!("set_read_timeout: {e}")))?;
        tcp.set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(|e| V2ClientError::Transport(format!("set_write_timeout: {e}")))?;

        match &self.transport {
            V2Transport::LoopbackHttp => Ok(V2Stream::Plain(tcp)),
            V2Transport::PinnedTls { fingerprint } => {
                let cfg = build_pinned_tls_config(fingerprint)?;
                let server_name = ServerName::try_from(self.url.host.clone())
                    .or_else(|_| ServerName::try_from("estado"))
                    .map_err(|e| V2ClientError::Config(e.to_string()))?;
                let conn = ClientConnection::new(cfg, server_name)
                    .map_err(|e| V2ClientError::Config(e.to_string()))?;
                let mut tls = StreamOwned::new(conn, tcp);
                while tls.conn.is_handshaking() {
                    tls.conn.complete_io(&mut tls.sock).map_err(|e| {
                        V2ClientError::Transport(format!("TLS handshake failed: {e}"))
                    })?;
                }
                Ok(V2Stream::Tls(Box::new(tls)))
            }
            V2Transport::WebPkiHttps => {
                let cfg = build_webpki_tls_config()?;
                let server_name = ServerName::try_from(self.url.host.clone()).map_err(|e| {
                    V2ClientError::Config(format!("invalid TLS host {:?}: {e}", self.url.host))
                })?;
                let conn = ClientConnection::new(cfg, server_name)
                    .map_err(|e| V2ClientError::Config(e.to_string()))?;
                let mut tls = StreamOwned::new(conn, tcp);
                while tls.conn.is_handshaking() {
                    tls.conn.complete_io(&mut tls.sock).map_err(|e| {
                        V2ClientError::Transport(format!("TLS handshake failed: {e}"))
                    })?;
                }
                Ok(V2Stream::Tls(Box::new(tls)))
            }
        }
    }

    /// Execute an HTTP/1.1 JSON request.
    ///
    /// Returns `Ok((status, json))` for 2xx responses, `Err(V2ClientError::AuthRejected)` for
    /// 401/403, `Err(V2ClientError::HttpStatus)` for other non-2xx statuses, and
    /// `Err(V2ClientError::Transport)` for retryable network/framing errors.
    ///
    /// Automatically retries once on transient transport failure for `GET`/`HEAD` or when an
    /// `Idempotency-Key` is provided. Never retries `AuthRejected` or `HttpStatus`.
    pub fn request_json(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
        idempotency_key: Option<&str>,
    ) -> Result<(u16, Value), V2ClientError> {
        let can_retry = matches!(method, "GET" | "HEAD") || idempotency_key.is_some();
        match self.request_json_once(method, path, token, body, idempotency_key) {
            Ok(res) => Ok(res),
            Err(err) if can_retry && err.is_transport() => {
                let full_path = self.url.full_path(path);
                tracing::warn!(
                    method,
                    path = sanitize_log_path(&full_path),
                    host = %self.url.host,
                    error = %err,
                    "retrying HTTP request after transient transport failure"
                );
                std::thread::sleep(Duration::from_millis(120));
                self.request_json_once(method, path, token, body, idempotency_key)
            }
            Err(err) => Err(err),
        }
    }

    fn request_json_once(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
        idempotency_key: Option<&str>,
    ) -> Result<(u16, Value), V2ClientError> {
        let started = Instant::now();
        let full_path = self.url.full_path(path);
        let safe_path = sanitize_log_path(&full_path);
        let result = self.request_json_once_inner(method, &full_path, token, body, idempotency_key);
        let latency_ms = started.elapsed().as_millis() as u64;
        match &result {
            Ok((status, _)) => {
                tracing::debug!(
                    method,
                    path = safe_path,
                    host = %self.url.host,
                    scheme = %self.url.scheme,
                    status = *status,
                    latency_ms,
                    "http request"
                );
            }
            Err(err) => {
                tracing::warn!(
                    method,
                    path = safe_path,
                    host = %self.url.host,
                    scheme = %self.url.scheme,
                    status = err.status(),
                    latency_ms,
                    error = %err,
                    "http request failed"
                );
            }
        }
        result
    }

    fn request_json_once_inner(
        &self,
        method: &str,
        full_path: &str,
        token: Option<&str>,
        body: Option<&Value>,
        idempotency_key: Option<&str>,
    ) -> Result<(u16, Value), V2ClientError> {
        validate_v2_request(method, full_path, token, idempotency_key)?;

        let mut stream = self.connect(self.read_timeout)?;
        let payload = body.map(|b| b.to_string());
        let mut head = format!(
            "{method} {full_path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\n",
            self.url.host_header()
        );
        if let Some(tok) = token {
            head.push_str("Authorization: Bearer ");
            head.push_str(tok);
            head.push_str("\r\n");
        }
        if let Some(key) = idempotency_key {
            head.push_str("Idempotency-Key: ");
            head.push_str(key);
            head.push_str("\r\n");
        }
        if let Some(ref p) = payload {
            head.push_str("Content-Type: application/json\r\nContent-Length: ");
            head.push_str(&p.len().to_string());
            head.push_str("\r\n");
        } else if matches!(method, "POST" | "PUT" | "PATCH") {
            head.push_str("Content-Length: 0\r\n");
        }
        head.push_str("Connection: close\r\n\r\n");

        let mut req_buf = Vec::with_capacity(head.len() + payload.as_ref().map_or(0, String::len));
        req_buf.extend_from_slice(head.as_bytes());
        if let Some(ref p) = payload {
            req_buf.extend_from_slice(p.as_bytes());
        }

        stream
            .write_all(&req_buf)
            .and_then(|_| stream.flush())
            .map_err(|e| V2ClientError::Transport(format!("write HTTP request: {e}")))?;

        let mut raw = Vec::new();
        let mut saw_unexpected_eof = false;
        match (&mut stream)
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut raw)
        {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && !raw.is_empty() => {
                saw_unexpected_eof = true;
            }
            Err(e) => {
                return Err(V2ClientError::Transport(format!("read HTTP response: {e}")));
            }
        }
        if raw.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(V2ClientError::Transport(format!(
                "HTTP response exceeded {MAX_RESPONSE_BYTES} bytes"
            )));
        }

        let (status, val) = parse_v2_http_response(&raw, saw_unexpected_eof)?;
        classify_status(status, val)
    }

    /// Open a streaming Server-Sent Events (`text/event-stream`) connection with default 40s read timeout.
    pub fn stream_sse(
        &self,
        path: &str,
        token: Option<&str>,
        last_event_id: Option<&str>,
    ) -> Result<SseStream, V2ClientError> {
        self.stream_sse_with_timeout(path, token, last_event_id, DEFAULT_SSE_READ_TIMEOUT)
    }

    /// Open a streaming Server-Sent Events connection with an explicit socket read timeout.
    pub fn stream_sse_with_timeout(
        &self,
        path: &str,
        token: Option<&str>,
        last_event_id: Option<&str>,
        read_timeout: Duration,
    ) -> Result<SseStream, V2ClientError> {
        let started = Instant::now();
        let full_path = self.url.full_path(path);
        let safe_path = sanitize_log_path(&full_path);
        let result = self.stream_sse_with_timeout_inner(
            &full_path,
            safe_path,
            token,
            last_event_id,
            read_timeout,
        );
        let latency_ms = started.elapsed().as_millis() as u64;
        match &result {
            Ok(_) => {
                tracing::debug!(
                    path = safe_path,
                    host = %self.url.host,
                    scheme = %self.url.scheme,
                    has_last_event_id = last_event_id.is_some(),
                    latency_ms,
                    "sse stream connected"
                );
            }
            Err(err) => {
                tracing::warn!(
                    path = safe_path,
                    host = %self.url.host,
                    scheme = %self.url.scheme,
                    status = err.status(),
                    latency_ms,
                    error = %err,
                    "sse stream open failed"
                );
            }
        }
        result
    }

    fn stream_sse_with_timeout_inner(
        &self,
        full_path: &str,
        safe_path: &str,
        token: Option<&str>,
        last_event_id: Option<&str>,
        read_timeout: Duration,
    ) -> Result<SseStream, V2ClientError> {
        validate_v2_request("GET", full_path, token, None)?;
        if let Some(id) = last_event_id
            && id.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
        {
            return Err(V2ClientError::Config("invalid Last-Event-ID header".into()));
        }

        let mut stream = self.connect(read_timeout)?;
        let mut head = format!(
            "GET {full_path} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\n",
            self.url.host_header()
        );
        if let Some(tok) = token {
            head.push_str("Authorization: Bearer ");
            head.push_str(tok);
            head.push_str("\r\n");
        }
        if let Some(id) = last_event_id
            && !id.is_empty()
        {
            head.push_str("Last-Event-ID: ");
            head.push_str(id);
            head.push_str("\r\n");
        }
        head.push_str("Connection: close\r\n\r\n");

        stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| V2ClientError::Transport(format!("write SSE request: {e}")))?;

        let mut reader = BufReader::new(stream);
        let mut header_bytes = Vec::with_capacity(512);
        loop {
            let mut line = Vec::new();
            let n = reader
                .read_until(b'\n', &mut line)
                .map_err(|e| V2ClientError::Transport(format!("read SSE response headers: {e}")))?;
            if n == 0 {
                return Err(V2ClientError::Transport(
                    "server closed connection before SSE headers completed".into(),
                ));
            }
            header_bytes.extend_from_slice(&line);
            if header_bytes.len() > MAX_HEADER_BYTES {
                return Err(V2ClientError::Transport(
                    "SSE response headers exceeded limit".into(),
                ));
            }
            if line == b"\r\n" || line == b"\n" {
                break;
            }
        }

        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut resp = httparse::Response::new(&mut headers);
        match resp.parse(&header_bytes) {
            Ok(httparse::Status::Complete(_)) => {}
            _ => {
                return Err(V2ClientError::Transport(
                    "malformed HTTP response on SSE endpoint".into(),
                ));
            }
        }
        let status = resp.code.unwrap_or(0);
        let mut is_chunked = false;
        for h in resp.headers.iter() {
            if h.name.eq_ignore_ascii_case("transfer-encoding")
                && let Ok(v) = std::str::from_utf8(h.value)
                && v.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }

        if status != 200 {
            let mut body_raw = Vec::new();
            let _ = (&mut reader).take(64 * 1024).read_to_end(&mut body_raw);
            let decoded = if is_chunked {
                decode_chunked(&body_raw).unwrap_or(body_raw)
            } else {
                body_raw
            };
            let val = parse_json_or_raw(&decoded);
            return Err(match classify_status(status, val) {
                Err(e) => e,
                Ok(_) => V2ClientError::HttpStatus {
                    status,
                    code: None,
                    message: format!("unexpected HTTP {status} on SSE stream"),
                    body: Value::Null,
                },
            });
        }

        let body_reader = if is_chunked {
            SseBodyReader::Chunked(Box::new(BufReader::new(ChunkedReader::new(reader))))
        } else {
            SseBodyReader::Plain(Box::new(reader))
        };

        Ok(SseStream {
            reader: body_reader,
            path: safe_path.to_string(),
            last_event_id: last_event_id.map(String::from),
            pending_event: None,
            pending_id: None,
            pending_data: Vec::new(),
        })
    }
}

fn validate_v2_request(
    method: &str,
    path: &str,
    token: Option<&str>,
    idempotency_key: Option<&str>,
) -> Result<(), V2ClientError> {
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(V2ClientError::Config(format!(
            "invalid HTTP method {method:?}"
        )));
    }
    if !path.starts_with('/') || !path.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(V2ClientError::Config(format!(
            "invalid HTTP request path {path:?}"
        )));
    }
    if let Some(tok) = token
        && (tok.is_empty() || !tok.bytes().all(|b| (0x21..=0x7e).contains(&b)))
    {
        return Err(V2ClientError::Config(
            "invalid Authorization Bearer token".into(),
        ));
    }
    if let Some(key) = idempotency_key
        && (key.is_empty()
            || key
                .bytes()
                .any(|b| b == b'\r' || b == b'\n' || b == 0 || b < 0x20 || b == 0x7f))
    {
        return Err(V2ClientError::Config(
            "invalid Idempotency-Key header".into(),
        ));
    }
    Ok(())
}

fn parse_json_or_raw(body: &[u8]) -> Value {
    if body.is_empty() {
        return Value::Null;
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(v) => v,
        Err(_) => json!({ "raw": String::from_utf8_lossy(body).trim() }),
    }
}

fn extract_error_fields(status: u16, body: &Value) -> (Option<String>, String) {
    if let Some(err_obj) = body.get("error").and_then(Value::as_object) {
        let code = err_obj
            .get("code")
            .and_then(Value::as_str)
            .map(String::from);
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("server returned HTTP {status}"));
        return (code, msg);
    }
    if let Some(msg) = body.get("error").and_then(Value::as_str) {
        return (None, msg.to_string());
    }
    if let Some(msg) = body.get("message").and_then(Value::as_str) {
        return (None, msg.to_string());
    }
    if let Some(raw) = body.get("raw").and_then(Value::as_str)
        && !raw.is_empty()
    {
        return (None, raw.to_string());
    }
    (None, format!("server returned HTTP {status}"))
}

fn classify_status(status: u16, body: Value) -> Result<(u16, Value), V2ClientError> {
    if (200..300).contains(&status) {
        return Ok((status, body));
    }
    let (code, message) = extract_error_fields(status, &body);
    if matches!(status, 401 | 403) {
        Err(V2ClientError::AuthRejected {
            status,
            code,
            message,
        })
    } else {
        Err(V2ClientError::HttpStatus {
            status,
            code,
            message,
            body,
        })
    }
}

/// Decode a complete HTTP/1.1 `Transfer-Encoding: chunked` body.
pub fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = find_crlf(input) else {
            return Err("incomplete chunk size line in chunked HTTP response".into());
        };
        let size_line = std::str::from_utf8(&input[..crlf])
            .map_err(|_| "non-UTF-8 chunk size line".to_string())?;
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len =
            usize::from_str_radix(hex, 16).map_err(|_| format!("invalid chunk size {hex:?}"))?;
        input = &input[crlf + 2..];
        if chunk_len == 0 {
            return Ok(out);
        }
        if input.len() < chunk_len + 2 {
            return Err("truncated chunk payload in chunked HTTP response".into());
        }
        out.extend_from_slice(&input[..chunk_len]);
        if &input[chunk_len..chunk_len + 2] != b"\r\n" {
            return Err("missing CRLF terminator after chunk payload".into());
        }
        input = &input[chunk_len + 2..];
    }
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

/// Parse a complete HTTP/1.1 response supporting both `Content-Length` and `Transfer-Encoding: chunked`.
pub fn parse_v2_http_response(
    raw: &[u8],
    saw_unexpected_eof: bool,
) -> Result<(u16, Value), V2ClientError> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut resp = httparse::Response::new(&mut headers);
    let body_offset = match resp.parse(raw) {
        Ok(httparse::Status::Complete(n)) => n,
        _ => {
            return Err(V2ClientError::Transport(
                "response was not valid HTTP/1.1".into(),
            ));
        }
    };
    let status = resp.code.unwrap_or(0);
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;

    for h in resp.headers.iter() {
        if h.name.eq_ignore_ascii_case("content-length") {
            let s = std::str::from_utf8(h.value)
                .map_err(|_| V2ClientError::Transport("invalid Content-Length header".into()))?
                .trim();
            let len = s.parse::<usize>().map_err(|_| {
                V2ClientError::Transport(format!("invalid Content-Length header: {s:?}"))
            })?;
            if let Some(prev) = content_length
                && prev != len
            {
                return Err(V2ClientError::Transport(
                    "conflicting Content-Length headers".into(),
                ));
            }
            content_length = Some(len);
        } else if h.name.eq_ignore_ascii_case("transfer-encoding")
            && let Ok(v) = std::str::from_utf8(h.value)
            && v.to_ascii_lowercase().contains("chunked")
        {
            is_chunked = true;
        }
    }

    let raw_body = &raw[body_offset..];
    let decoded_owned: Vec<u8>;
    let body_slice: &[u8] = if is_chunked {
        decoded_owned = decode_chunked(raw_body).map_err(V2ClientError::Transport)?;
        &decoded_owned
    } else if let Some(cl) = content_length {
        if raw_body.len() < cl {
            return Err(V2ClientError::Transport(format!(
                "truncated HTTP response (got {} of {cl} bytes)",
                raw_body.len()
            )));
        }
        &raw_body[..cl]
    } else {
        if saw_unexpected_eof && raw_body.is_empty() && status != 204 {
            return Err(V2ClientError::Transport(
                "unexpected EOF in HTTP response".into(),
            ));
        }
        raw_body
    };

    if body_slice.is_empty() {
        return Ok((status, Value::Null));
    }

    match serde_json::from_slice::<Value>(body_slice) {
        Ok(v) => Ok((status, v)),
        Err(e) => {
            if (200..300).contains(&status) {
                Err(V2ClientError::Transport(format!(
                    "invalid JSON in HTTP {status} response: {e}"
                )))
            } else {
                Ok((status, parse_json_or_raw(body_slice)))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming Chunked Reader + SSE Frame Parser
// ---------------------------------------------------------------------------

/// Streaming HTTP/1.1 chunked transfer-encoding decoder that yields bytes immediately
/// as each chunk arrives (crucial for real-time SSE streams!).
pub struct ChunkedReader<R: BufRead> {
    inner: R,
    remaining: usize,
    need_crlf: bool,
    eof: bool,
}

impl<R: BufRead> ChunkedReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            remaining: 0,
            need_crlf: false,
            eof: false,
        }
    }

    fn consume_crlf(&mut self) -> io::Result<()> {
        let mut line = String::new();
        let n = self.inner.read_line(&mut line)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while expecting chunk trailing CRLF",
            ));
        }
        if line != "\r\n" && line != "\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected trailing bytes after chunk: {line:?}"),
            ));
        }
        Ok(())
    }

    fn read_next_chunk_size(&mut self) -> io::Result<usize> {
        let mut line = String::new();
        let n = self.inner.read_line(&mut line)?;
        if n == 0 {
            self.eof = true;
            return Ok(0);
        }
        let hex = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid chunk size line: {line:?}"),
            )
        })?;
        if size == 0 {
            self.eof = true;
            // Drain optional trailer headers until empty line.
            loop {
                let mut trailer = String::new();
                let tn = self.inner.read_line(&mut trailer)?;
                if tn == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
        }
        Ok(size)
    }
}

impl<R: BufRead> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.eof || buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            if self.need_crlf {
                self.consume_crlf()?;
                self.need_crlf = false;
            }
            let next = self.read_next_chunk_size()?;
            if next == 0 {
                return Ok(0);
            }
            self.remaining = next;
        }
        let to_read = buf.len().min(self.remaining);
        let n = self.inner.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF inside HTTP chunk",
            ));
        }
        self.remaining -= n;
        if self.remaining == 0 {
            self.need_crlf = true;
        }
        Ok(n)
    }
}

/// One parsed Server-Sent Events frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseFrame {
    pub id: Option<String>,
    pub event: String,
    pub data: String,
}

/// Granular item returned by [`SseStream::next_item`] (lets callers observe keep-alive pings
/// and socket read timeouts to enforce wall-clock deadlines).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SseItem {
    Frame(SseFrame),
    Comment(String),
    Timeout,
    Eof,
}

enum SseBodyReader {
    Plain(Box<BufReader<V2Stream>>),
    Chunked(Box<BufReader<ChunkedReader<BufReader<V2Stream>>>>),
}

impl SseBodyReader {
    fn read_line(&mut self, buf: &mut String) -> io::Result<usize> {
        match self {
            Self::Plain(r) => r.read_line(buf),
            Self::Chunked(r) => r.read_line(buf),
        }
    }
}

/// Live streaming SSE reader returned by [`V2Client::stream_sse`].
pub struct SseStream {
    reader: SseBodyReader,
    path: String,
    last_event_id: Option<String>,
    pending_event: Option<String>,
    pending_id: Option<String>,
    pending_data: Vec<String>,
}

impl SseStream {
    pub fn last_event_id(&self) -> Option<&str> {
        self.last_event_id.as_deref()
    }

    /// Read the next SSE frame, comment (`: ping`), read timeout, or clean EOF.
    pub fn next_item(&mut self) -> Result<SseItem, V2ClientError> {
        loop {
            let mut line = String::new();
            match self.reader.read_line(&mut line) {
                Ok(0) => {
                    if let Some(frame) = self.flush_pending() {
                        tracing::debug!(
                            path = %self.path,
                            event = %frame.event,
                            id = frame.id.as_deref(),
                            data_bytes = frame.data.len(),
                            "sse frame"
                        );
                        return Ok(SseItem::Frame(frame));
                    }
                    tracing::debug!(path = %self.path, "sse stream closed");
                    return Ok(SseItem::Eof);
                }
                Ok(_) => {
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        if let Some(frame) = self.flush_pending() {
                            tracing::debug!(
                                path = %self.path,
                                event = %frame.event,
                                id = frame.id.as_deref(),
                                data_bytes = frame.data.len(),
                                "sse frame"
                            );
                            return Ok(SseItem::Frame(frame));
                        }
                        continue;
                    }
                    if let Some(comment) = trimmed.strip_prefix(':') {
                        return Ok(SseItem::Comment(
                            comment.strip_prefix(' ').unwrap_or(comment).to_string(),
                        ));
                    }
                    let (field, value) = match trimmed.split_once(':') {
                        Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                        None => (trimmed, ""),
                    };
                    match field {
                        "event" => {
                            self.pending_event = Some(value.to_string());
                        }
                        "id" => {
                            if !value.contains('\0') {
                                self.pending_id = Some(value.to_string());
                                self.last_event_id = Some(value.to_string());
                            }
                        }
                        "data" => {
                            self.pending_data.push(value.to_string());
                        }
                        _ => {}
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    tracing::debug!(path = %self.path, "sse stream read timed out");
                    return Ok(SseItem::Timeout);
                }
                Err(e) => {
                    tracing::warn!(path = %self.path, error = %e, "sse stream read error");
                    return Err(V2ClientError::Transport(format!("SSE read error: {e}")));
                }
            }
        }
    }

    /// Read the next [`SseFrame`], skipping keep-alive comments. Returns `Ok(None)` on clean EOF.
    pub fn next_frame(&mut self) -> Result<Option<SseFrame>, V2ClientError> {
        loop {
            match self.next_item()? {
                SseItem::Frame(frame) => return Ok(Some(frame)),
                SseItem::Comment(_) => continue,
                SseItem::Timeout => {
                    return Err(V2ClientError::Transport("SSE stream read timed out".into()));
                }
                SseItem::Eof => return Ok(None),
            }
        }
    }

    fn flush_pending(&mut self) -> Option<SseFrame> {
        if self.pending_data.is_empty() && self.pending_event.is_none() {
            self.pending_id = None;
            return None;
        }
        let event = self
            .pending_event
            .take()
            .unwrap_or_else(|| "message".to_string());
        let id = self.pending_id.take();
        let data = std::mem::take(&mut self.pending_data).join("\n");
        Some(SseFrame { id, event, data })
    }
}

/// Pure SSE frame parser over any [`BufRead`] (useful for unit testing and offline replays).
pub fn parse_sse_frames<R: BufRead>(mut reader: R) -> io::Result<Vec<SseFrame>> {
    let mut frames = Vec::new();
    let mut pending_event: Option<String> = None;
    let mut pending_id: Option<String> = None;
    let mut pending_data: Vec<String> = Vec::new();

    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            if !pending_data.is_empty() || pending_event.is_some() {
                frames.push(SseFrame {
                    id: pending_id.take(),
                    event: pending_event.take().unwrap_or_else(|| "message".into()),
                    data: std::mem::take(&mut pending_data).join("\n"),
                });
            }
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if !pending_data.is_empty() || pending_event.is_some() {
                frames.push(SseFrame {
                    id: pending_id.take(),
                    event: pending_event.take().unwrap_or_else(|| "message".into()),
                    data: std::mem::take(&mut pending_data).join("\n"),
                });
            } else {
                pending_id = None;
            }
            continue;
        }
        if trimmed.starts_with(':') {
            continue;
        }
        let (field, value) = match trimmed.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (trimmed, ""),
        };
        match field {
            "event" => pending_event = Some(value.to_string()),
            "id" if !value.contains('\0') => pending_id = Some(value.to_string()),
            "data" => pending_data.push(value.to_string()),
            _ => {}
        }
    }
    Ok(frames)
}

// ---------------------------------------------------------------------------
// Atomic `~/.estado/v2/servers.json` Store
// ---------------------------------------------------------------------------

/// One authenticated Estado v2 server entry holding a machine enrollment token (`est_e_`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct V2ServerEntry {
    pub name: String,
    pub server_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(default)]
    pub allow_insecure_http: bool,
    pub owner_handle: String,
    pub enroll_token: String,
    pub credential_id: String,
}

/// Top-level `~/.estado/v2/servers.json` document.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServersConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_server: Option<String>,
    #[serde(default)]
    pub servers: BTreeMap<String, V2ServerEntry>,
}

impl ServersConfig {
    /// Return the default server entry (or the sole entry if `default_server` is unset).
    pub fn default_entry(&self) -> Option<&V2ServerEntry> {
        if let Some(ref alias) = self.default_server
            && let Some(entry) = self.servers.get(alias)
        {
            return Some(entry);
        }
        if self.servers.len() == 1 {
            return self.servers.values().next();
        }
        None
    }

    /// Look up a server entry by alias or normalized `server_url`.
    pub fn get_by_alias_or_url(&self, spec: &str) -> Option<&V2ServerEntry> {
        let trimmed = spec.trim();
        if let Some(entry) = self.servers.get(trimmed) {
            return Some(entry);
        }
        let norm = trimmed.trim_end_matches('/');
        self.servers
            .values()
            .find(|e| e.server_url.trim_end_matches('/') == norm)
    }

    /// Insert or replace a server entry; optionally set it as the default server.
    pub fn upsert(&mut self, entry: V2ServerEntry, make_default: bool) {
        let name = entry.name.clone();
        self.servers.insert(name.clone(), entry);
        if make_default || self.default_server.is_none() {
            self.default_server = Some(name);
        }
    }

    /// Remove a server entry by alias or URL, updating `default_server` if it was removed.
    pub fn remove(&mut self, alias_or_url: &str) -> Option<V2ServerEntry> {
        let key = if self.servers.contains_key(alias_or_url.trim()) {
            Some(alias_or_url.trim().to_string())
        } else {
            let norm = alias_or_url.trim().trim_end_matches('/');
            self.servers
                .iter()
                .find(|(_, e)| e.server_url.trim_end_matches('/') == norm)
                .map(|(k, _)| k.clone())
        }?;
        let removed = self.servers.remove(&key)?;
        if self.default_server.as_deref() == Some(key.as_str()) {
            self.default_server = self.servers.keys().next().cloned();
        }
        Some(removed)
    }
}

/// Atomic, file-locked store for `~/.estado/v2/servers.json` (`0600` on Unix).
#[derive(Clone, Debug)]
pub struct ServerConfigStore {
    path: PathBuf,
}

fn v2_servers_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct StoreLock {
    _file: File,
    _guard: MutexGuard<'static, ()>,
}

impl ServerConfigStore {
    /// Resolve the default v2 home directory (`$ESTADO_V2_HOME` or `$HOME/.estado/v2`).
    pub fn default_v2_home() -> Result<PathBuf, String> {
        if let Ok(override_home) = std::env::var("ESTADO_V2_HOME")
            && !override_home.trim().is_empty()
        {
            return Ok(PathBuf::from(override_home.trim()));
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| "could not determine HOME directory for ~/.estado/v2".to_string())?;
        Ok(home.join(".estado").join("v2"))
    }

    /// Open the default `~/.estado/v2/servers.json` store (respecting `$ESTADO_V2_HOME`).
    pub fn default_location() -> Result<Self, String> {
        Ok(Self {
            path: Self::default_v2_home()?.join("servers.json"),
        })
    }

    /// Open a store at an explicit path (ideal for tests).
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> Result<StoreLock, String> {
        let guard = v2_servers_mutex().lock().unwrap_or_else(|e| e.into_inner());
        let dir = self
            .path
            .parent()
            .ok_or_else(|| format!("invalid store path: {}", self.path.display()))?;
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let lock_path = self.path.with_extension("json.lock");
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&lock_path)
                .map_err(|e| format!("lock {}: {e}", lock_path.display()))?
        };
        #[cfg(not(unix))]
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("lock {}: {e}", lock_path.display()))?;

        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(StoreLock {
                        _file: file,
                        _guard: guard,
                    });
                }
                Err(TryLockError::WouldBlock) => {
                    if start.elapsed() >= Duration::from_secs(5) {
                        return Err(format!("timed out waiting for {}", lock_path.display()));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(TryLockError::Error(e)) => {
                    return Err(format!("lock {}: {e}", lock_path.display()));
                }
            }
        }
    }

    /// Load `servers.json`, returning an empty [`ServersConfig`] if the file does not exist yet.
    pub fn load(&self) -> Result<ServersConfig, String> {
        match fs::read_to_string(&self.path) {
            Ok(raw) => {
                if raw.trim().is_empty() {
                    tracing::debug!(path = %self.path.display(), count = 0, "loaded empty v2 servers config");
                    return Ok(ServersConfig::default());
                }
                match serde_json::from_str::<ServersConfig>(&raw) {
                    Ok(cfg) => {
                        tracing::debug!(
                            path = %self.path.display(),
                            count = cfg.servers.len(),
                            "loaded v2 servers config"
                        );
                        Ok(cfg)
                    }
                    Err(e) => {
                        tracing::warn!(
                            path = %self.path.display(),
                            error = %e,
                            "corrupted v2 servers config"
                        );
                        Err(format!("parse {}: {e}", self.path.display()))
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                tracing::debug!(path = %self.path.display(), "v2 servers config not found");
                Ok(ServersConfig::default())
            }
            Err(e) => {
                tracing::warn!(
                    path = %self.path.display(),
                    error = %e,
                    "failed to read v2 servers config"
                );
                Err(format!("read {}: {e}", self.path.display()))
            }
        }
    }

    /// Atomically write `servers.json` via temp-file + `0600` permissions + rename.
    pub fn save(&self, cfg: &ServersConfig) -> Result<(), String> {
        let _lock = self.lock()?;
        self.write_atomic_unlocked(cfg)
    }

    /// Read-modify-write under the exclusive store lock.
    pub fn update<F, T>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&mut ServersConfig) -> T,
    {
        let _lock = self.lock()?;
        let mut cfg = self.load()?;
        let out = f(&mut cfg);
        self.write_atomic_unlocked(&cfg)?;
        Ok(out)
    }

    fn write_atomic_unlocked(&self, cfg: &ServersConfig) -> Result<(), String> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| format!("invalid store path: {}", self.path.display()))?;
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }

        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".servers.{}.{seq}.tmp", std::process::id());
        let tmp_path = dir.join(tmp_name);
        let json = serde_json::to_string_pretty(cfg)
            .map_err(|e| format!("serialize servers.json: {e}"))?;

        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)
                .map_err(|e| format!("create {}: {e}", tmp_path.display()))?
        };
        #[cfg(not(unix))]
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("create {}: {e}", tmp_path.display()))?;

        if let Err(e) = file
            .write_all(json.as_bytes())
            .and_then(|_| file.write_all(b"\n"))
            .and_then(|_| file.sync_all())
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("write {}: {e}", tmp_path.display()));
        }
        drop(file);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
        }

        if let Err(e) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "rename {} -> {}: {e}",
                tmp_path.display(),
                self.path.display()
            ));
        }
        tracing::debug!(
            path = %self.path.display(),
            count = cfg.servers.len(),
            "saved v2 servers config"
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn url_parsing_and_loopback_policy() {
        let (u, t) = parse_server_url("http://127.0.0.1:7421/", None, false).unwrap();
        assert_eq!(u.canonical_url(), "http://127.0.0.1:7421");
        assert_eq!(t, V2Transport::LoopbackHttp);

        let (u, t) = parse_server_url("http://localhost:7421", None, false).unwrap();
        assert_eq!(u.host, "localhost");
        assert_eq!(t, V2Transport::LoopbackHttp);

        let (u, t) = parse_server_url("http://[::1]:7421", None, false).unwrap();
        assert_eq!(u.host, "::1");
        assert_eq!(u.host_header(), "[::1]:7421");
        assert_eq!(u.canonical_url(), "http://[::1]:7421");
        assert_eq!(t, V2Transport::LoopbackHttp);

        // Non-loopback plaintext HTTP is rejected by default
        let err = parse_server_url("http://estado.example.com:7421", None, false).unwrap_err();
        assert!(matches!(err, V2ClientError::Config(_)));
        assert!(err.to_string().contains("non-loopback"));

        let err_lan = parse_server_url("http://192.168.1.50:7421", None, false).unwrap_err();
        assert!(matches!(err_lan, V2ClientError::Config(_)));

        // Explicit opt-in allows non-loopback HTTP
        let (_, t_opt) = parse_server_url("http://192.168.1.50:7421", None, true).unwrap();
        assert_eq!(t_opt, V2Transport::LoopbackHttp);

        // HTTPS defaults to WebPKI
        let (u, t) = parse_server_url("https://estado.team.com/api/", None, false).unwrap();
        assert_eq!(u.canonical_url(), "https://estado.team.com/api");
        assert_eq!(u.port, 443);
        assert_eq!(t, V2Transport::WebPkiHttps);

        // HTTPS with pinned SHA-256 fingerprint uses PinnedTls
        let fp = "a".repeat(64);
        let (_, t_pin) = parse_server_url("https://10.0.0.5:7421", Some(&fp), false).unwrap();
        assert_eq!(t_pin, V2Transport::PinnedTls { fingerprint: fp });

        // Pair URL parser
        let pair_fp = "0123456789abcdef".repeat(4);
        let parsed = parse_pair_login_url(&format!(
            "estado://pair?addr=10.0.0.5%3A7421&fp={pair_fp}&name=office"
        ))
        .unwrap()
        .unwrap();
        assert_eq!(parsed.0, "https://10.0.0.5:7421");
        assert_eq!(parsed.1, pair_fp);
        assert_eq!(parsed.2.as_deref(), Some("office"));
    }

    #[test]
    fn chunked_http_and_status_classification() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\n\r\n\
            a\r\n{\"ok\":true\r\n\
            1\r\n}\r\n\
            0\r\n\r\n";
        let (status, val) = parse_v2_http_response(raw, false).unwrap();
        assert_eq!(status, 200);
        assert_eq!(val, json!({ "ok": true }));

        let auth_raw = b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 55\r\n\r\n\
            {\"error\":{\"code\":\"unauthorized\",\"message\":\"bad token\"}}";
        let (s, v) = parse_v2_http_response(auth_raw, false).unwrap();
        let err = classify_status(s, v).unwrap_err();
        assert!(err.is_auth_rejected());
        assert_eq!(err.status(), Some(401));
        assert!(err.to_string().contains("bad token"));
    }

    #[test]
    fn sse_frame_parsing_handles_chunked_comments_and_multiline_data() {
        let wire = b"11\r\n: connected\n\n: pi\r\n\
            4\r\nng\n\n\r\n\
            3f\r\nevent: inbox_item\nid: item_1\ndata: {\"line\":1}\ndata: {\"line\":2}\r\n\
            2\r\n\n\n\r\n\
            2f\r\nevent: server_shutdown\ndata: {\"reason\":\"bye\"}\n\r\n\
            1\r\n\n\r\n\
            0\r\n\r\n";
        let chunked = ChunkedReader::new(Cursor::new(&wire[..]));
        let frames = parse_sse_frames(BufReader::new(chunked)).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(
            frames[0],
            SseFrame {
                id: Some("item_1".into()),
                event: "inbox_item".into(),
                data: "{\"line\":1}\n{\"line\":2}".into(),
            }
        );
        assert_eq!(
            frames[1],
            SseFrame {
                id: None,
                event: "server_shutdown".into(),
                data: "{\"reason\":\"bye\"}".into(),
            }
        );
    }

    #[test]
    fn live_loopback_request_and_chunked_sse_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            // 1. JSON chunked request
            let (mut sock, _) = listener.accept().unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 2048];
            while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut tmp).unwrap();
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&tmp[..n]);
            }
            let req = String::from_utf8_lossy(&req_buf);
            assert!(req.contains("POST /v1/echo HTTP/1.1"));
            assert!(req.contains("Authorization: Bearer est_e_secret"));
            assert!(req.contains("Idempotency-Key: idem-123"));
            let body = r#"{"echo":42}"#;
            let resp = format!(
                "HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).unwrap();
            sock.flush().unwrap();
            let _ = sock.shutdown(std::net::Shutdown::Write);
            drop(sock);

            // 2. Chunked SSE stream
            let (mut sock, _) = listener.accept().unwrap();
            let mut req_buf = Vec::new();
            while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut tmp).unwrap();
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&tmp[..n]);
            }
            let req = String::from_utf8_lossy(&req_buf);
            assert!(req.contains("GET /v1/stream HTTP/1.1"));
            assert!(req.contains("Accept: text/event-stream"));
            assert!(req.contains("Last-Event-ID: ev-0"));
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .unwrap();
            let c1 = b": connected\n\n";
            sock.write_all(format!("{:x}\r\n", c1.len()).as_bytes())
                .unwrap();
            sock.write_all(c1).unwrap();
            sock.write_all(b"\r\n").unwrap();
            let c2 = b"id: ev-1\nevent: inbox_item\ndata: {\"id\":\"ev-1\"}\n\n";
            sock.write_all(format!("{:x}\r\n", c2.len()).as_bytes())
                .unwrap();
            sock.write_all(c2).unwrap();
            sock.write_all(b"\r\n0\r\n\r\n").unwrap();
            sock.flush().unwrap();
        });

        let client = V2Client::new(&format!("http://{addr}"), None, false).unwrap();
        let (status, val) = client
            .request_json(
                "POST",
                "/v1/echo",
                Some("est_e_secret"),
                Some(&json!({"hello": "world"})),
                Some("idem-123"),
            )
            .unwrap();
        assert_eq!(status, 201);
        assert_eq!(val["echo"], 42);

        let mut sse = client
            .stream_sse("/v1/stream", Some("est_a_tok"), Some("ev-0"))
            .unwrap();
        let frame = sse.next_frame().unwrap().unwrap();
        assert_eq!(frame.id.as_deref(), Some("ev-1"));
        assert_eq!(frame.event, "inbox_item");
        assert_eq!(frame.data, r#"{"id":"ev-1"}"#);
        assert_eq!(sse.last_event_id(), Some("ev-1"));
        assert!(sse.next_frame().unwrap().is_none());

        server.join().unwrap();
    }

    #[test]
    fn servers_json_atomic_save_load_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let store = ServerConfigStore::at(dir.path().join("servers.json"));
        assert!(store.load().unwrap().servers.is_empty());

        let mut cfg = ServersConfig::default();
        cfg.upsert(
            V2ServerEntry {
                name: "local".into(),
                server_url: "http://127.0.0.1:7421".into(),
                tls_fingerprint: None,
                allow_insecure_http: false,
                owner_handle: "maya".into(),
                enroll_token: "est_e_testtoken".into(),
                credential_id: "cred_1".into(),
            },
            true,
        );
        store.save(&cfg).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = store.load().unwrap();
        assert_eq!(loaded, cfg);
        assert_eq!(loaded.default_entry().unwrap().name, "local");
        assert_eq!(
            loaded
                .get_by_alias_or_url("http://127.0.0.1:7421/")
                .unwrap()
                .owner_handle,
            "maya"
        );

        let removed = store.update(|c| c.remove("local")).unwrap().unwrap();
        assert_eq!(removed.credential_id, "cred_1");
        assert!(store.load().unwrap().default_server.is_none());
    }
}
