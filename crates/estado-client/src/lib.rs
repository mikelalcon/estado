//! A small HTTPS client for `estado serve` that trusts exactly one certificate: the one
//! whose SHA-256 fingerprint it was paired with (or read from `~/.estado/server/local`).

pub mod discover;
pub mod servers;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Folder holding the server's certificate, local credentials and paired clients.
pub fn server_dir(home: &Path) -> PathBuf {
    home.join(".estado").join("server")
}

/// SHA-256 of `der`, lowercase hex: what clients pin.
pub fn fingerprint(der: &[u8]) -> String {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, der)
        .as_ref()
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// Constant-time string comparison.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

const CONNECT: Duration = Duration::from_secs(5);
/// Shorter connect timeout for LAN probes when fallback addresses (e.g. Tailscale) exist.
const LAN_CONNECT: Duration = Duration::from_secs(2);
const READ: Duration = Duration::from_secs(15);
/// Longer than the server's 15 s keep-alive pings.
const EVENTS_READ: Duration = Duration::from_secs(40);
/// Upper bound on a single HTTP response body (16 MiB).
const MAX_RESPONSE: u64 = 16 * 1024 * 1024;

/// Accepts the server's certificate only if its fingerprint is the pinned one; names and
/// dates are not checked (the certificate is self-signed and pinned).
#[derive(Debug)]
struct Pinned {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if same(&fingerprint(end_entity), &self.fingerprint) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the server's certificate does not match the pinned fingerprint".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// One server: where it is, the certificate it must have, the token to show it.
#[derive(Clone, Debug)]
pub struct Client {
    pub addr: String,
    pub fingerprint: String,
    token: String,
}

type Tls = StreamOwned<ClientConnection, TcpStream>;

impl Client {
    pub fn new(addr: &str, fingerprint: &str, token: &str) -> Client {
        Client {
            addr: addr.to_string(),
            fingerprint: fingerprint.to_ascii_lowercase(),
            token: token.to_string(),
        }
    }

    /// The server on this machine, from `~/.estado/server/local` (no pairing needed).
    pub fn local(home: &Path) -> Result<Client, String> {
        let p = server_dir(home).join("local");
        let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
        let field = |k: &str| {
            v[k].as_str()
                .map(String::from)
                .ok_or_else(|| format!("{}: no {k} (is `estado serve` running?)", p.display()))
        };
        Ok(Client::new(
            &field("addr")?,
            &field("fingerprint")?,
            &field("token")?,
        ))
    }

    fn connect(&self, read: Duration) -> Result<Tls, String> {
        self.connect_with_timeout(CONNECT, read)
    }

    fn connect_with_timeout(
        &self,
        connect_timeout: Duration,
        read: Duration,
    ) -> Result<Tls, String> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                fingerprint: self.fingerprint.clone(),
                provider,
            }))
            .with_no_client_auth();
        let sa = self
            .addr
            .to_socket_addrs()
            .map_err(|e| format!("{}: {e}", self.addr))?
            .next()
            .ok_or_else(|| format!("{}: no address", self.addr))?;
        let tcp =
            TcpStream::connect_timeout(&sa, connect_timeout).map_err(|e| format!("{sa}: {e}"))?;
        tcp.set_read_timeout(Some(read))
            .map_err(|e| e.to_string())?;
        tcp.set_write_timeout(Some(READ))
            .map_err(|e| e.to_string())?;
        let name = ServerName::try_from("estado").map_err(|e| e.to_string())?;
        let conn = ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
        let mut tls = StreamOwned::new(conn, tcp);
        // Handshake now, so a wrong certificate fails before the token is sent.
        while tls.conn.is_handshaking() {
            tls.conn
                .complete_io(&mut tls.sock)
                .map_err(|e| format!("{}: {e}", self.addr))?;
        }
        Ok(tls)
    }

    fn send(
        &self,
        tls: &mut Tls,
        method: &str,
        path: &str,
        body: Option<&Value>,
        headers: &[(&str, &str)],
    ) -> Result<(), String> {
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let extra: String = headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}\r\n"))
            .collect();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: estado\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
            self.token,
            body.len()
        );
        tls.write_all(head.as_bytes())
            .and_then(|_| tls.write_all(body.as_bytes()))
            .and_then(|_| tls.flush())
            .map_err(|e| format!("{}: {e}", self.addr))
    }

    /// One request; the status and the JSON body (`null` when the body is not JSON).
    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), String> {
        self.request_with(method, path, body, &[])
    }

    /// `request` with extra headers, such as `Idempotency-Key`.
    pub fn request_with(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        headers: &[(&str, &str)],
    ) -> Result<(u16, Value), String> {
        self.request_with_timeout(method, path, body, headers, CONNECT)
    }

    fn request_with_timeout(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        headers: &[(&str, &str)],
        connect_timeout: Duration,
    ) -> Result<(u16, Value), String> {
        let mut tls = self.connect_with_timeout(connect_timeout, READ)?;
        self.send(&mut tls, method, path, body, headers)?;
        let mut raw = Vec::new();
        match (&mut tls).take(MAX_RESPONSE + 1).read_to_end(&mut raw) {
            Ok(_) => {}
            // Some servers close without close_notify; what arrived is still the answer.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => {}
            Err(e) => return Err(format!("{}: {e}", self.addr)),
        }
        if raw.len() as u64 > MAX_RESPONSE {
            return Err(format!(
                "{}: response exceeded {MAX_RESPONSE} bytes",
                self.addr
            ));
        }
        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut resp = httparse::Response::new(&mut headers);
        let n = match resp.parse(&raw) {
            Ok(httparse::Status::Complete(n)) => n,
            _ => return Err(format!("{}: not an HTTP answer", self.addr)),
        };
        let code = resp.code.unwrap_or(0);
        let v = serde_json::from_slice(&raw[n..]).unwrap_or(Value::Null);
        Ok((code, v))
    }

    /// Send `request` as is (after the handshake) and return whatever comes back before
    /// the server closes or `timeout` passes without data. For tests of odd requests.
    pub fn raw(&self, request: &[u8], timeout: Duration) -> Result<Vec<u8>, String> {
        let mut tls = self.connect(timeout)?;
        tls.write_all(request)
            .and_then(|_| tls.flush())
            .map_err(|e| format!("{}: {e}", self.addr))?;
        let mut raw = Vec::new();
        match tls.read_to_end(&mut raw) {
            Ok(_) => Ok(raw),
            Err(_) if !raw.is_empty() => Ok(raw),
            Err(e) => Err(format!("{}: {e}", self.addr)),
        }
    }

    pub fn get(&self, path: &str) -> Result<(u16, Value), String> {
        self.request("GET", path, None)
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<(u16, Value), String> {
        self.request("POST", path, Some(body))
    }

    fn try_projects(&self, connect_timeout: Duration) -> Result<Value, ConnectErr> {
        match self.request_with_timeout("GET", "/v1/projects", None, &[], connect_timeout) {
            Ok((200, v)) => Ok(v),
            Ok((code @ (401 | 403), v)) => Err(ConnectErr::Fatal(format!(
                "{}: {}",
                self.addr,
                api_error(code, &v)
            ))),
            Ok((code, v)) => Err(ConnectErr::Transport(format!(
                "{}: {}",
                self.addr,
                api_error(code, &v)
            ))),
            Err(e) if e.contains("does not match the pinned fingerprint") => {
                Err(ConnectErr::Fatal(e))
            }
            Err(e) => Err(ConnectErr::Transport(e)),
        }
    }

    fn try_addrs(
        addrs: &[String],
        fingerprint: &str,
        token: &str,
        connect_timeout: Duration,
        errors: &mut Vec<String>,
    ) -> Result<Option<(Client, Value)>, String> {
        for addr in addrs {
            let client = Client::new(addr, fingerprint, token);
            match client.try_projects(connect_timeout) {
                Ok(v) => return Ok(Some((client, v))),
                Err(ConnectErr::Fatal(e)) => return Err(e),
                Err(ConnectErr::Transport(e)) => errors.push(e),
            }
        }
        Ok(None)
    }

    /// Try each address, always preferring loopback/RFC1918 LAN addresses ahead of
    /// Tailscale/remote fallbacks, until one responds to `GET /v1/projects`. Stops
    /// immediately on auth or certificate-pin errors; otherwise reports every address error.
    pub fn connect_any(
        addrs: &[String],
        fingerprint: &str,
        token: &str,
    ) -> Result<(Client, Value), String> {
        if addrs.is_empty() {
            return Err("no server address configured".into());
        }
        let (lan, other) = partition_lan_first(addrs);
        let mut errors = Vec::new();
        let lan_timeout = if other.is_empty() {
            CONNECT
        } else {
            LAN_CONNECT
        };
        if let Some(hit) = Self::try_addrs(&lan, fingerprint, token, lan_timeout, &mut errors)? {
            return Ok(hit);
        }
        if let Some(hit) = Self::try_addrs(&other, fingerprint, token, CONNECT, &mut errors)? {
            return Ok(hit);
        }
        Err(errors.join("; "))
    }

    /// Prefer local/LAN addresses first:
    /// 1. Try saved loopback / RFC 1918 LAN addresses (short connect timeout when fallbacks exist).
    /// 2. If none connect, browse LAN mDNS (`_estado._tcp.local.`) for a server advertising the
    ///    same certificate fingerprint prefix and verify the full 64-char SHA-256 pin before
    ///    sending the Bearer token.
    /// 3. Finally fall back to saved Tailscale (`100.64/10`) or other remote addresses.
    ///
    /// Returns the newly discovered `IP:PORT` in the third tuple element when mDNS rescued
    /// the connection.
    pub fn connect_or_discover(
        addrs: &[String],
        fingerprint: &str,
        token: &str,
    ) -> Result<(Client, Value, Option<String>), String> {
        let (lan, other) = partition_lan_first(addrs);
        let mut errors = Vec::new();
        let lan_timeout = if other.is_empty() {
            CONNECT
        } else {
            LAN_CONNECT
        };
        if let Some((client, v)) =
            Self::try_addrs(&lan, fingerprint, token, lan_timeout, &mut errors)?
        {
            return Ok((client, v, None));
        }

        let mdns_timeout = if other.is_empty() {
            Duration::from_secs(2)
        } else {
            Duration::from_millis(800)
        };
        let found: Vec<String> = discover::discover_by_fingerprint(fingerprint, mdns_timeout)
            .into_iter()
            .filter(|a| !lan.contains(a))
            .collect();
        if let Some((client, v)) =
            Self::try_addrs(&found, fingerprint, token, LAN_CONNECT, &mut errors)?
        {
            let discovered = client.addr.clone();
            return Ok((client, v, Some(discovered)));
        }

        if let Some((client, v)) =
            Self::try_addrs(&other, fingerprint, token, CONNECT, &mut errors)?
        {
            return Ok((client, v, None));
        }

        if errors.is_empty() {
            Err("no server address configured".into())
        } else {
            Err(errors.join("; "))
        }
    }

    /// `GET /v1/projects`: returns the JSON response on HTTP 200.
    pub fn projects(&self) -> Result<Value, String> {
        let (code, v) = self.get("/v1/projects")?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// `GET /v1/projects/{id}/view`: returns the computed board JSON on HTTP 200.
    pub fn project_view(&self, id: &str) -> Result<Value, String> {
        let (code, v) = self.get(&format!("/v1/projects/{id}/view"))?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// `GET /v1/projects/{id}/log?from={from}&limit={limit}`: raw log lines for replay.
    pub fn project_log(&self, id: &str, from: usize, limit: usize) -> Result<Value, String> {
        let (code, v) = self.get(&format!("/v1/projects/{id}/log?from={from}&limit={limit}"))?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// `POST /v1/projects/{id}/questions/{q}/reply`.
    pub fn reply_question(
        &self,
        id: &str,
        q: &str,
        how: &str,
        n: Option<u8>,
        idempotency_key: Option<&str>,
    ) -> Result<Value, String> {
        let body = match n {
            Some(n) => serde_json::json!({ "how": how, "n": n }),
            None => serde_json::json!({ "how": how }),
        };
        let mut headers = Vec::new();
        if let Some(k) = idempotency_key {
            headers.push(("Idempotency-Key", k));
        }
        let (code, v) = self.request_with(
            "POST",
            &format!("/v1/projects/{id}/questions/{q}/reply"),
            Some(&body),
            &headers,
        )?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// `POST /v1/projects/{id}/questions/{q}/reply` with free-text answer (`how: "text"`).
    pub fn reply_question_text(
        &self,
        id: &str,
        q: &str,
        text: &str,
        idempotency_key: Option<&str>,
    ) -> Result<Value, String> {
        let body = serde_json::json!({ "how": "text", "text": text });
        let mut headers = Vec::new();
        if let Some(k) = idempotency_key {
            headers.push(("Idempotency-Key", k));
        }
        let (code, v) = self.request_with(
            "POST",
            &format!("/v1/projects/{id}/questions/{q}/reply"),
            Some(&body),
            &headers,
        )?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// `POST /v1/projects/{id}/messages`.
    pub fn send_message(
        &self,
        id: &str,
        text: &str,
        idempotency_key: Option<&str>,
    ) -> Result<Value, String> {
        self.send_message_on(id, text, None, idempotency_key)
    }

    /// `POST /v1/projects/{id}/messages` with an optional entity target (`9.1`, `Q3`, `D2`).
    pub fn send_message_on(
        &self,
        id: &str,
        text: &str,
        target: Option<&str>,
        idempotency_key: Option<&str>,
    ) -> Result<Value, String> {
        let body = match target {
            Some(t) => serde_json::json!({ "text": text, "target": t }),
            None => serde_json::json!({ "text": text }),
        };
        let mut headers = Vec::new();
        if let Some(k) = idempotency_key {
            headers.push(("Idempotency-Key", k));
        }
        let (code, v) = self.request_with(
            "POST",
            &format!("/v1/projects/{id}/messages"),
            Some(&body),
            &headers,
        )?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// `POST /v1/projects/{id}/tasks/{task_id}/priority`: set a task's priority (0..=3).
    pub fn set_task_priority(
        &self,
        id: &str,
        task_id: &str,
        priority: u8,
        idempotency_key: Option<&str>,
    ) -> Result<Value, String> {
        let body = serde_json::json!({ "priority": priority });
        let mut headers = Vec::new();
        if let Some(k) = idempotency_key {
            headers.push(("Idempotency-Key", k));
        }
        let (code, v) = self.request_with(
            "POST",
            &format!("/v1/projects/{id}/tasks/{task_id}/priority"),
            Some(&body),
            &headers,
        )?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// `POST /v1/projects/{id}/name`: set a project's display name.
    pub fn rename_project(
        &self,
        id: &str,
        name: &str,
        idempotency_key: Option<&str>,
    ) -> Result<Value, String> {
        let body = serde_json::json!({ "name": name });
        let mut headers = Vec::new();
        if let Some(k) = idempotency_key {
            headers.push(("Idempotency-Key", k));
        }
        let (code, v) = self.request_with(
            "POST",
            &format!("/v1/projects/{id}/name"),
            Some(&body),
            &headers,
        )?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// `POST /v1/projects/{id}/forget`: remove a project from the server's registry
    /// (does not delete any files on disk).
    pub fn forget_project(&self, id: &str) -> Result<Value, String> {
        let body = serde_json::json!({});
        let (code, v) = self.request("POST", &format!("/v1/projects/{id}/forget"), Some(&body))?;
        if code == 200 {
            Ok(v)
        } else {
            Err(api_error(code, &v))
        }
    }

    /// Open `/v1/events`: an iterator of `(event name, data)`. Fails with the status and
    /// error when the server refuses.
    pub fn events(&self) -> Result<Events, String> {
        let mut tls = self.connect(EVENTS_READ)?;
        self.send(&mut tls, "GET", "/v1/events", None, &[])?;
        let mut r = BufReader::new(tls);
        let mut status = String::new();
        r.read_line(&mut status).map_err(|e| e.to_string())?;
        loop {
            let mut l = String::new();
            if r.read_line(&mut l).map_err(|e| e.to_string())? == 0 || l.trim().is_empty() {
                break;
            }
        }
        if !status.starts_with("HTTP/1.1 200") {
            let mut rest = String::new();
            let _ = r.read_to_string(&mut rest);
            return Err(format!("{} {}", status.trim(), rest.trim()));
        }
        Ok(Events { r })
    }
}

enum ConnectErr {
    /// Auth (`401`/`403`) or certificate-pin mismatch: retrying other IPs would only mask it.
    Fatal(String),
    /// Network / timeout / transient error: keep trying fallback addresses.
    Transport(String),
}

/// Split addresses into `(lan_or_loopback, other)` while deduplicating and preserving order.
pub fn partition_lan_first(addrs: &[String]) -> (Vec<String>, Vec<String>) {
    let mut lan = Vec::new();
    let mut other = Vec::new();
    for a in addrs {
        if discover::is_lan_or_loopback_addr(a) {
            if !lan.contains(a) {
                lan.push(a.clone());
            }
        } else if !other.contains(a) {
            other.push(a.clone());
        }
    }
    (lan, other)
}

fn api_error(code: u16, v: &Value) -> String {
    v["error"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| format!("server returned HTTP {code}"))
}

/// Server-sent events, one `(name, data)` per item; ends when the stream closes.
pub struct Events {
    r: BufReader<Tls>,
}

impl Iterator for Events {
    type Item = (String, Value);

    fn next(&mut self) -> Option<(String, Value)> {
        let (mut name, mut data) = (String::new(), String::new());
        loop {
            let mut l = String::new();
            match self.r.read_line(&mut l) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {}
            }
            let l = l.trim_end_matches(['\r', '\n']);
            if l.is_empty() {
                if !name.is_empty() || !data.is_empty() {
                    let v = serde_json::from_str(&data).unwrap_or(Value::Null);
                    return Some((name, v));
                }
            } else if let Some(n) = l.strip_prefix("event:") {
                name = n.trim().to_string();
            } else if let Some(d) = l.strip_prefix("data:") {
                data.push_str(d.trim_start());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_lan_first_prefers_lan_and_dedups() {
        let addrs: Vec<String> = [
            "100.64.0.9:37823",
            "192.168.1.20:37823",
            "100.64.0.9:37823",
            "10.0.0.5:37823",
            "127.0.0.1:37823",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let (lan, other) = partition_lan_first(&addrs);
        assert_eq!(
            lan,
            vec!["192.168.1.20:37823", "10.0.0.5:37823", "127.0.0.1:37823",]
        );
        assert_eq!(other, vec!["100.64.0.9:37823"]);
    }
}
