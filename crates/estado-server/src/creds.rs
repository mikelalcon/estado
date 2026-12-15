//! The server's own files in `~/.estado/server/`, all owner-only: its self-signed
//! certificate (`cert.pem`, `key.pem`), the local credentials same-machine clients use
//! (`local`: address, certificate fingerprint, token) and the paired clients' tokens
//! (`clients`: one `NAME TOKEN CREATED` line each).

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CmdError {
    #[error("{0}")]
    Usage(String),
    #[error("{0}")]
    Io(String),
}
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The certificate, its key, its fingerprint and the local token.
pub struct Creds {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    /// SHA-256 of the certificate DER, lowercase hex: what clients pin.
    pub fingerprint: String,
    pub local_token: String,
}

/// A paired device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client {
    pub name: String,
    pub token: String,
    /// When it was paired (RFC 3339).
    pub created: String,
}

/// Who a request comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    /// The local token: a client on this machine, run by this user.
    Local,
    /// A paired device, by name.
    Client(String),
}

impl Who {
    /// The name limits are kept under: the device's name, or `local`.
    pub fn key(&self) -> &str {
        match self {
            Who::Local => "local",
            Who::Client(n) => n,
        }
    }
}

/// Names a device cannot take.
const RESERVED: &[&str] = &["local"];

pub fn dir(home: &Path) -> PathBuf {
    estado_client::server_dir(home)
}

fn io_err(what: &Path) -> impl Fn(io::Error) -> CmdError + '_ {
    move |e| CmdError::Io(format!("{}: {e}", what.display()))
}

/// The folder, made or fixed to 0700.
fn open_dir(home: &Path) -> Result<PathBuf, CmdError> {
    let d = dir(home);
    fs::create_dir_all(&d).map_err(io_err(&d))?;
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).map_err(io_err(&d))?;
    Ok(d)
}

/// Every file in the folder to 0600 (call under the lock).
fn fix_modes(d: &Path) -> Result<(), CmdError> {
    for e in fs::read_dir(d).map_err(io_err(d))?.flatten() {
        let p = e.path();
        if p.is_file() {
            match fs::set_permissions(&p, fs::Permissions::from_mode(0o600)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_err(&p)(e)),
                _ => {}
            }
        }
    }
    Ok(())
}

/// An exclusive lock on `~/.estado/server/lock`, held until the file is dropped, so two
/// `pair` runs (or a `pair` and a starting server) cannot lose each other's writes.
fn lock(home: &Path) -> Result<fs::File, CmdError> {
    lock_with_timeout(home, LOCK_TIMEOUT)
}

fn lock_with_timeout(home: &Path, timeout: Duration) -> Result<fs::File, CmdError> {
    let p = open_dir(home)?.join("lock");
    let f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&p)
        .map_err(io_err(&p))?;
    let start = Instant::now();
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(fs::TryLockError::WouldBlock) => {
                if start.elapsed() >= timeout {
                    return Err(CmdError::Io(format!("{}: lock busy", p.display())));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(fs::TryLockError::Error(e)) => return Err(io_err(&p)(e)),
        }
    }
}

/// Write a whole file, 0600 from the start, through a unique temporary file and a rename so
/// readers never see half of it.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), CmdError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| "file".into());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.tmp-{}-{seq}", std::process::id()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io_err(&tmp))?;
    if let Err(e) = f.write_all(bytes) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(io_err(&tmp)(e));
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(path)(e));
    }
    Ok(())
}

/// `n` random bytes as lowercase hex.
pub fn random_hex(n: usize) -> Result<String, CmdError> {
    let mut b = vec![0u8; n];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| CmdError::Io(format!("/dev/urandom: {e}")))?;
    Ok(hex(&b))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub use estado_client::{fingerprint, same};

fn read_local(d: &Path) -> serde_json::Value {
    fs::read_to_string(d.join("local"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::Value::Null)
}

/// The certificate and local token, made on first use; fixes the files' modes.
pub fn ensure(home: &Path) -> Result<Creds, CmdError> {
    let _lock = lock(home)?;
    let d = dir(home);
    fix_modes(&d)?;
    let (cert_p, key_p) = (d.join("cert.pem"), d.join("key.pem"));
    let loaded = match (fs::read(&cert_p), fs::read(&key_p)) {
        (Ok(c), Ok(k)) => {
            let cert = CertificateDer::from_pem_slice(&c)
                .map_err(|e| CmdError::Io(format!("{}: {e}", cert_p.display())))?;
            let key = PrivateKeyDer::from_pem_slice(&k)
                .map_err(|e| CmdError::Io(format!("{}: {e}", key_p.display())))?;
            Some((cert.to_vec(), key.secret_der().to_vec()))
        }
        _ => None,
    };
    let (cert_der, key_der) = match loaded {
        Some(x) => x,
        None => {
            let ck = rcgen::generate_simple_self_signed(vec![
                "localhost".to_string(),
                "127.0.0.1".to_string(),
            ])
            .map_err(|e| CmdError::Io(format!("cannot make a certificate: {e}")))?;
            write_private(&key_p, ck.signing_key.serialize_pem().as_bytes())?;
            write_private(&cert_p, ck.cert.pem().as_bytes())?;
            (ck.cert.der().to_vec(), ck.signing_key.serialize_der())
        }
    };
    let fp = fingerprint(&cert_der);
    let mut local = read_local(&d);
    let token = match local["token"].as_str() {
        Some(t) if t.len() == 48 => t.to_string(),
        _ => random_hex(24)?,
    };
    if local["token"] != token.as_str() || local["fingerprint"] != fp.as_str() {
        if !local.is_object() {
            local = serde_json::json!({ "addr": null });
        }
        local["fingerprint"] = fp.clone().into();
        local["token"] = token.clone().into();
        write_private(&d.join("local"), format!("{local:#}\n").as_bytes())?;
    }
    Ok(Creds {
        cert_der,
        key_der,
        fingerprint: fp,
        local_token: token,
    })
}

/// Record the address the running server answers on in `local`.
pub fn set_local_addr(home: &Path, addr: &str) -> Result<(), CmdError> {
    let _lock = lock(home)?;
    let d = dir(home);
    let mut local = read_local(&d);
    if !local.is_object() {
        return Err(CmdError::Io(format!(
            "{}: unreadable",
            d.join("local").display()
        )));
    }
    local["addr"] = addr.into();
    write_private(&d.join("local"), format!("{local:#}\n").as_bytes())
}

/// The port a running (or last run) server used, from `local`.
pub fn local_port(home: &Path) -> Option<u16> {
    let local = read_local(&dir(home));
    let addr = local["addr"].as_str()?;
    addr.rsplit_once(':')?.1.parse().ok()
}

pub fn clients(home: &Path) -> Vec<Client> {
    fs::read_to_string(dir(home).join("clients"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some(Client {
                name: w.next()?.to_string(),
                token: w.next()?.to_string(),
                created: w.next().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// Call under the lock.
fn save_clients(home: &Path, all: &[Client]) -> Result<(), CmdError> {
    let d = dir(home);
    let text: String = all
        .iter()
        .map(|c| format!("{} {} {}\n", c.name, c.token, c.created))
        .collect();
    write_private(&d.join("clients"), text.as_bytes())
}

/// One word of letters, digits, `.`, `_` or `-`, up to 32 characters; not `local`.
pub fn check_name(name: &str) -> Result<(), CmdError> {
    let ok = (1..=32).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !ok {
        return Err(CmdError::Usage(format!(
            "a device name is one word of letters, digits, '.', '_' or '-' (up to 32), got {name:?}"
        )));
    }
    if RESERVED.contains(&name) {
        return Err(CmdError::Usage(format!(
            "{name:?} is reserved; pick another name"
        )));
    }
    Ok(())
}

/// Pair a device, or find it if already paired (same token: tokens are reusable).
/// Returns the client and whether it is new.
pub fn pair(home: &Path, name: &str, now: &str) -> Result<(Client, bool), CmdError> {
    check_name(name)?;
    let _lock = lock(home)?;
    let mut all = clients(home);
    if let Some(c) = all.iter().find(|c| c.name == name) {
        return Ok((c.clone(), false));
    }
    let c = Client {
        name: name.to_string(),
        token: random_hex(24)?,
        created: now.to_string(),
    };
    all.push(c.clone());
    save_clients(home, &all)?;
    Ok((c, true))
}

/// Forget a device's token. False if there was no such device.
pub fn revoke(home: &Path, name: &str) -> Result<bool, CmdError> {
    let _lock = lock(home)?;
    let mut all = clients(home);
    let n = all.len();
    all.retain(|c| c.name != name);
    if all.len() == n {
        return Ok(false);
    }
    save_clients(home, &all)?;
    Ok(true)
}

/// Who holds `token`: read from the files each time, so a revoke counts at once.
pub fn who(home: &Path, token: &str) -> Option<Who> {
    if token.is_empty() {
        return None;
    }
    let local = read_local(&dir(home));
    let mut found = None;
    if local["token"].as_str().is_some_and(|t| same(t, token)) {
        found = Some(Who::Local);
    }
    for c in clients(home) {
        if same(&c.token, token) && found.is_none() {
            found = Some(Who::Client(c.name));
        }
    }
    found
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b':' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `estado://pair?addr=A[&addr=B…]&token=T&fp=F[&name=N]`: everything a device needs.
pub fn pair_url(addrs: &[String], token: &str, fp: &str, name: Option<&str>) -> String {
    let mut s = String::from("estado://pair?");
    for a in addrs {
        s.push_str(&format!("addr={}&", pct(a)));
    }
    s.push_str(&format!("token={token}&fp={fp}"));
    if let Some(n) = name {
        s.push_str(&format!("&name={}", pct(n)));
    }
    s
}

/// `text` as a QR code drawn with block characters, light on dark (for dark terminals).
pub fn qr(text: &str) -> Result<String, CmdError> {
    use qrcode::render::unicode::Dense1x2;
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M)
        .map_err(|e| CmdError::Io(format!("cannot draw the QR code: {e}")))?;
    Ok(code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

/// `text` as a crisp self-contained SVG QR code (dark modules on a white quiet zone).
pub fn qr_svg(text: &str) -> Result<String, CmdError> {
    use qrcode::Color;
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M)
        .map_err(|e| CmdError::Io(format!("cannot draw the QR code: {e}")))?;
    let w = code.width();
    let quiet = 3usize;
    let dim = w + quiet * 2;
    let colors = code.to_colors();
    let mut path = String::with_capacity(colors.len() * 6);
    for y in 0..w {
        for x in 0..w {
            if colors[y * w + x] == Color::Dark {
                use std::fmt::Write as _;
                let _ = write!(path, "M{},{}h1v1h-1z", x + quiet, y + quiet);
            }
        }
    }
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {dim} {dim}" shape-rendering="crispEdges"><rect width="100%" height="100%" fill="#ffffff"/><path fill="#09090b" d="{path}"/></svg>"##
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn ensure_makes_owner_only_files_once() {
        let h = tempfile::tempdir().unwrap();
        let d = dir(h.path());
        fs::create_dir_all(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        let a = ensure(h.path()).unwrap();
        assert_eq!(mode(&d), 0o700);
        for f in ["cert.pem", "key.pem", "local"] {
            assert_eq!(mode(&d.join(f)), 0o600, "{f}");
        }
        assert_eq!(a.fingerprint.len(), 64);
        assert_eq!(a.fingerprint, fingerprint(&a.cert_der));
        fs::set_permissions(d.join("key.pem"), fs::Permissions::from_mode(0o644)).unwrap();
        let b = ensure(h.path()).unwrap();
        assert_eq!(mode(&d.join("key.pem")), 0o600);
        assert_eq!(
            (a.fingerprint, a.local_token),
            (b.fingerprint, b.local_token)
        );
    }

    #[test]
    fn pair_is_reusable_and_revoke_forgets() {
        let h = tempfile::tempdir().unwrap();
        let (a, new) = pair(h.path(), "pixel", "2026-12-11T10:00:00Z").unwrap();
        assert!(new);
        assert_eq!(a.token.len(), 48);
        let (b, new) = pair(h.path(), "pixel", "later").unwrap();
        assert!(!new);
        assert_eq!(a, b);
        assert_eq!(clients(h.path()), vec![a]);
        assert!(revoke(h.path(), "pixel").unwrap());
        assert!(!revoke(h.path(), "pixel").unwrap());
        assert!(clients(h.path()).is_empty());
    }

    #[test]
    fn names_are_checked() {
        for bad in ["local", "a b", "", &"x".repeat(33), "pi\"xel", "ñ"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        for good in ["pixel", "work-laptop", "a.b_c", &"x".repeat(32)] {
            assert!(check_name(good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn who_matches_tokens() {
        let h = tempfile::tempdir().unwrap();
        let c = ensure(h.path()).unwrap();
        let (p, _) = pair(h.path(), "pixel", "t").unwrap();
        assert_eq!(who(h.path(), &c.local_token), Some(Who::Local));
        assert_eq!(who(h.path(), &p.token), Some(Who::Client("pixel".into())));
        assert_eq!(who(h.path(), ""), None);
        assert_eq!(who(h.path(), &"0".repeat(48)), None);
        assert_eq!(who(h.path(), &p.token[..47]), None);
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
    }

    #[test]
    fn pair_url_shape() {
        let u = pair_url(
            &["192.168.1.2:37823".into(), "100.64.0.9:37823".into()],
            "tok",
            "ff",
            Some("my mac"),
        );
        assert_eq!(
            u,
            "estado://pair?addr=192.168.1.2:37823&addr=100.64.0.9:37823&token=tok&fp=ff&name=my%20mac"
        );
        let q = qr(&u).unwrap();
        assert!(q.lines().count() > 20, "{q}");
        let svg = qr_svg(&u).unwrap();
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"), "{svg}");
        assert!(svg.contains("<path fill=\"#09090b\""), "{svg}");
    }

    #[test]
    fn local_addr_round_trips() {
        let h = tempfile::tempdir().unwrap();
        ensure(h.path()).unwrap();
        assert_eq!(local_port(h.path()), None);
        set_local_addr(h.path(), "127.0.0.1:4000").unwrap();
        assert_eq!(local_port(h.path()), Some(4000));
        // ensure keeps the address
        ensure(h.path()).unwrap();
        assert_eq!(local_port(h.path()), Some(4000));
    }

    #[test]
    fn lock_times_out_when_held_and_write_private_uses_unique_temps() {
        let h = tempfile::tempdir().unwrap();
        let held = lock_with_timeout(h.path(), Duration::from_millis(100)).unwrap();
        let err = lock_with_timeout(h.path(), Duration::from_millis(60)).unwrap_err();
        assert!(err.to_string().contains("lock busy"), "{err}");
        drop(held);

        let target = dir(h.path()).join("concurrent.txt");
        std::thread::scope(|scope| {
            for i in 0..8 {
                let p = target.clone();
                scope.spawn(move || {
                    write_private(&p, format!("val-{i}\n").as_bytes()).unwrap();
                });
            }
        });
        assert_eq!(mode(&target), 0o600);
        let content = fs::read_to_string(&target).unwrap();
        assert!(content.starts_with("val-"), "{content:?}");
    }
}
