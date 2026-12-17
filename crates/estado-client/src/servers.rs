//! Pair-URL parsing and `~/.estado/servers` storage for remote `estado serve` hosts.
//! Shared by the Desktop app and future TUI remote mode.

use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Parsed fields of an `estado://pair?addr=...&token=...&fp=...[&name=...]` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairConfig {
    pub addrs: Vec<String>,
    pub token: String,
    pub fingerprint: String,
    pub name: Option<String>,
}

/// One configured remote server stored in `~/.estado/servers`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedServer {
    pub name: String,
    pub addrs: Vec<String>,
    pub fingerprint: String,
    pub token: String,
}

pub fn servers_file(home: &Path) -> PathBuf {
    home.join(".estado").join("servers")
}

fn servers_lock_file(home: &Path) -> PathBuf {
    home.join(".estado").join("servers.lock")
}

fn servers_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct ServersLock {
    // Field order matters: `_file` drops first (releasing the flock) before `_guard` releases the mutex.
    _file: File,
    _guard: MutexGuard<'static, ()>,
}

fn lock_servers(home: &Path) -> Result<ServersLock, String> {
    let guard = servers_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let p = servers_lock_file(home);
    if let Some(dir) = p.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let io = |e: std::io::Error| format!("cannot lock {}: {e}", p.display());
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&p)
            .map_err(io)?
    };
    #[cfg(not(unix))]
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&p)
        .map_err(io)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => {
                return Ok(ServersLock {
                    _file: file,
                    _guard: guard,
                });
            }
            Err(TryLockError::WouldBlock) => {
                if start.elapsed() >= Duration::from_secs(5) {
                    return Err(format!("{} is locked", p.display()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::Error(e)) => return Err(io(e)),
        }
    }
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

/// Parse an `estado://pair?addr=...&token=...&fp=...[&name=...]` URL produced by `estado serve pair`.
pub fn parse_pair_url(raw: &str) -> Result<PairConfig, String> {
    let trimmed = raw.trim();
    let query = trimmed
        .strip_prefix("estado://pair?")
        .ok_or_else(|| "pair URL must start with estado://pair?".to_string())?;
    let mut addrs = Vec::new();
    let mut token = None;
    let mut fingerprint = None;
    let mut name = None;
    for part in query.split('&').filter(|p| !p.is_empty()) {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let val = pct_decode(v)?;
        match k {
            "addr" if !val.is_empty() => addrs.push(val),
            "token" if !val.is_empty() => token = Some(val),
            "fp" if !val.is_empty() => fingerprint = Some(val.to_ascii_lowercase()),
            "name" if !val.is_empty() => name = Some(val),
            _ => {}
        }
    }
    if addrs.is_empty() {
        return Err("pair URL has no addr parameter".into());
    }
    let token = token.ok_or_else(|| "pair URL has no token parameter".to_string())?;
    if !token.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(
            "pair URL token must be printable ASCII without whitespace or control characters"
                .into(),
        );
    }
    let fingerprint =
        fingerprint.ok_or_else(|| "pair URL has no fp (fingerprint) parameter".to_string())?;
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("pair URL fingerprint must be 64 hex characters (SHA-256)".into());
    }
    Ok(PairConfig {
        addrs,
        token,
        fingerprint,
        name,
    })
}

/// Validate a server display name (`local` is reserved for this machine's server).
pub fn check_server_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 48 {
        return Err("server name must be 1 to 48 characters".into());
    }
    if name.eq_ignore_ascii_case("local") {
        return Err("'local' is reserved for this machine's server".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("server name may use letters, digits, '-', '_' and '.' only".into());
    }
    Ok(name.to_string())
}

/// Read all saved remote servers from `~/.estado/servers`.
/// Missing file returns `Ok(Vec::new())`; unreadable or invalid JSON returns `Err` so
/// write paths never silently wipe a corrupted file.
pub fn load_servers_checked(home: &Path) -> Result<Vec<SavedServer>, String> {
    let path = servers_file(home);
    match fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Vec<SavedServer>>(&text) {
            Ok(servers) => {
                tracing::debug!(
                    path = %path.display(),
                    count = servers.len(),
                    "loaded servers config"
                );
                Ok(servers)
            }
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "corrupted servers config JSON"
                );
                Err(format!("invalid JSON in {}: {e}", path.display()))
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::debug!(path = %path.display(), "servers config file not found");
            Ok(Vec::new())
        }
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to read servers config"
            );
            Err(format!("cannot read {}: {e}", path.display()))
        }
    }
}

/// Read all saved remote servers from `~/.estado/servers`. Missing file means empty list.
pub fn load_servers(home: &Path) -> Vec<SavedServer> {
    match load_servers_checked(home) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("estado: {e}");
            Vec::new()
        }
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?
    };
    #[cfg(not(unix))]
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(bytes) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {e}", tmp.display()));
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

/// Save or replace a remote server entry by name in `~/.estado/servers` (mode 0600).
pub fn save_server(home: &Path, mut entry: SavedServer) -> Result<Vec<SavedServer>, String> {
    entry.name = check_server_name(&entry.name)?;
    entry.fingerprint = entry.fingerprint.to_ascii_lowercase();
    let _lock = lock_servers(home)?;
    let mut all = load_servers_checked(home)?;
    let server_name = entry.name.clone();
    if let Some(existing) = all.iter_mut().find(|s| s.name == entry.name) {
        *existing = entry;
    } else {
        all.push(entry);
    }
    let json = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    let path = servers_file(home);
    write_private_file(&path, format!("{json}\n").as_bytes())?;
    tracing::debug!(
        path = %path.display(),
        server = %server_name,
        count = all.len(),
        "saved server config"
    );
    Ok(all)
}

/// Move or prepend `addr` at the front of a saved server's address list (keeping up to 8
/// addresses so Tailscale + newly discovered LAN IPs both remain available).
pub fn prepend_server_addr(home: &Path, name: &str, addr: &str) -> Result<bool, String> {
    let _lock = lock_servers(home)?;
    let mut all = load_servers_checked(home)?;
    let Some(entry) = all.iter_mut().find(|s| s.name == name) else {
        return Ok(false);
    };
    if entry.addrs.first().map(String::as_str) == Some(addr) {
        return Ok(false);
    }
    entry.addrs.retain(|a| a != addr);
    entry.addrs.insert(0, addr.to_string());
    entry.addrs.truncate(8);
    let json = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    let path = servers_file(home);
    write_private_file(&path, format!("{json}\n").as_bytes())?;
    tracing::debug!(
        path = %path.display(),
        server = %name,
        addr = %addr,
        "updated server address priority"
    );
    Ok(true)
}

/// Remove a saved remote server by name. Returns true if it existed.
pub fn remove_server(home: &Path, name: &str) -> Result<bool, String> {
    let _lock = lock_servers(home)?;
    let mut all = load_servers_checked(home)?;
    let before = all.len();
    all.retain(|s| s.name != name);
    if all.len() == before {
        return Ok(false);
    }
    let json = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    let path = servers_file(home);
    write_private_file(&path, format!("{json}\n").as_bytes())?;
    tracing::debug!(
        path = %path.display(),
        server = %name,
        remaining = all.len(),
        "removed server config"
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_addr_pair_url_and_percent_encoding() {
        let fp = "a".repeat(64);
        let url = format!(
            "estado://pair?addr=192.168.1.5:37823&addr=100.64.0.2:37823&token=tok123&fp={}&name=work%20mac",
            fp.to_uppercase()
        );
        let p = parse_pair_url(&url).unwrap();
        assert_eq!(p.addrs, vec!["192.168.1.5:37823", "100.64.0.2:37823"]);
        assert_eq!(p.token, "tok123");
        assert_eq!(p.fingerprint, fp);
        assert_eq!(p.name.as_deref(), Some("work mac"));
    }

    #[test]
    fn rejects_invalid_pair_urls() {
        let fp = "a".repeat(64);
        assert!(parse_pair_url("https://example.com").is_err());
        assert!(parse_pair_url("estado://pair?token=t&fp=abc").is_err());
        assert!(parse_pair_url("estado://pair?addr=10.0.0.1:37823&token=t&fp=short").is_err());
        // Reject tokens with CR/LF, spaces, or control bytes (HTTP header injection).
        assert!(
            parse_pair_url(&format!(
                "estado://pair?addr=10.0.0.1:37823&token=bad%0d%0aX-Injected:1&fp={fp}"
            ))
            .is_err()
        );
        assert!(
            parse_pair_url(&format!(
                "estado://pair?addr=10.0.0.1:37823&token=has%20space&fp={fp}"
            ))
            .is_err()
        );
        assert!(
            parse_pair_url(&format!(
                "estado://pair?addr=10.0.0.1:37823&token=nul%00byte&fp={fp}"
            ))
            .is_err()
        );
    }

    #[test]
    fn corrupted_servers_file_is_not_overwritten_and_parallel_saves_lose_nothing() {
        let d = tempfile::tempdir().unwrap();
        let fp = "c".repeat(64);
        let p = servers_file(d.path());
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "{not valid json").unwrap();
        assert!(load_servers_checked(d.path()).is_err());
        assert!(
            save_server(
                d.path(),
                SavedServer {
                    name: "s1".into(),
                    addrs: vec!["10.0.0.1:37823".into()],
                    fingerprint: fp.clone(),
                    token: "t1".into(),
                },
            )
            .is_err()
        );
        assert!(remove_server(d.path(), "s1").is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), "{not valid json");

        // Parallel saves on a fresh file lose nothing.
        let d2 = tempfile::tempdir().unwrap();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let home = d2.path().to_path_buf();
                let fp = fp.clone();
                std::thread::spawn(move || {
                    save_server(
                        &home,
                        SavedServer {
                            name: format!("srv-{i}"),
                            addrs: vec![format!("10.0.0.{}:37823", i + 1)],
                            fingerprint: fp,
                            token: format!("tok-{i}"),
                        },
                    )
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(load_servers_checked(d2.path()).unwrap().len(), 8);
    }

    #[test]
    fn saves_overwrites_and_removes_servers_owner_only() {
        let d = tempfile::tempdir().unwrap();
        let fp = "b".repeat(64);
        assert!(load_servers(d.path()).is_empty());
        let saved = save_server(
            d.path(),
            SavedServer {
                name: "studio".into(),
                addrs: vec!["100.64.0.9:37823".into()],
                fingerprint: fp.clone(),
                token: "t1".into(),
            },
        )
        .unwrap();
        assert_eq!(saved.len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(servers_file(d.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let saved = save_server(
            d.path(),
            SavedServer {
                name: "studio".into(),
                addrs: vec!["100.64.0.10:37823".into()],
                fingerprint: fp,
                token: "t2".into(),
            },
        )
        .unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].token, "t2");
        assert!(prepend_server_addr(d.path(), "studio", "192.168.1.44:37823").unwrap());
        assert!(!prepend_server_addr(d.path(), "studio", "192.168.1.44:37823").unwrap());
        let after = load_servers(d.path());
        assert_eq!(
            after[0].addrs,
            vec!["192.168.1.44:37823", "100.64.0.10:37823"]
        );
        assert!(remove_server(d.path(), "studio").unwrap());
        assert!(!remove_server(d.path(), "studio").unwrap());
        assert!(load_servers(d.path()).is_empty());
    }
}
