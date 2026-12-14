//! Pair-URL parsing and `~/.estado/servers` storage for remote `estado serve` hosts.
//! Shared by the Desktop app and future TUI remote mode.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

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

/// Read all saved remote servers from `~/.estado/servers`. Missing file means empty list.
pub fn load_servers(home: &Path) -> Vec<SavedServer> {
    let path = servers_file(home);
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?
    };
    #[cfg(not(unix))]
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(bytes)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    drop(f);
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Save or replace a remote server entry by name in `~/.estado/servers` (mode 0600).
pub fn save_server(home: &Path, mut entry: SavedServer) -> Result<Vec<SavedServer>, String> {
    entry.name = check_server_name(&entry.name)?;
    entry.fingerprint = entry.fingerprint.to_ascii_lowercase();
    let mut all = load_servers(home);
    if let Some(existing) = all.iter_mut().find(|s| s.name == entry.name) {
        *existing = entry;
    } else {
        all.push(entry);
    }
    let json = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    write_private_file(&servers_file(home), format!("{json}\n").as_bytes())?;
    Ok(all)
}

/// Move or prepend `addr` at the front of a saved server's address list (keeping up to 8
/// addresses so Tailscale + newly discovered LAN IPs both remain available).
pub fn prepend_server_addr(home: &Path, name: &str, addr: &str) -> Result<bool, String> {
    let mut all = load_servers(home);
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
    write_private_file(&servers_file(home), format!("{json}\n").as_bytes())?;
    Ok(true)
}

/// Remove a saved remote server by name. Returns true if it existed.
pub fn remove_server(home: &Path, name: &str) -> Result<bool, String> {
    let mut all = load_servers(home);
    let before = all.len();
    all.retain(|s| s.name != name);
    if all.len() == before {
        return Ok(false);
    }
    let json = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    write_private_file(&servers_file(home), format!("{json}\n").as_bytes())?;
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
        assert!(parse_pair_url("https://example.com").is_err());
        assert!(parse_pair_url("estado://pair?token=t&fp=abc").is_err());
        assert!(parse_pair_url("estado://pair?addr=10.0.0.1:37823&token=t&fp=short").is_err());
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
