//! `estado serve`: every registered project over HTTPS for the user's own devices.

pub mod api;
pub use estado_client as client;
pub mod creds;
pub mod http;
pub mod limits;
pub mod mdns;
pub mod net;
pub mod run;
pub mod view;
pub mod watch;

use estado_core::store::CmdError;
use std::path::Path;

/// This machine's short host name, for the pair URL (`mac` from `mac.local`).
pub fn host_name() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most buf.len() bytes into buf.
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if r != 0 {
        return None;
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]);
    let short = name.split('.').next().unwrap_or("").trim().to_string();
    (!short.is_empty()).then_some(short)
}

/// The addresses a device is told to try: `--addr` values (the server's port added when
/// missing), or this machine's LAN and Tailscale addresses.
fn pair_addrs(home: &Path, given: &[String]) -> Result<Vec<String>, CmdError> {
    let port = creds::local_port(home).unwrap_or(net::DEFAULT_PORT);
    if !given.is_empty() {
        return Ok(given
            .iter()
            .map(|a| {
                let bare = a.parse::<std::net::SocketAddr>().is_err()
                    && a.rsplit_once(':')
                        .is_none_or(|(_, p)| p.parse::<u16>().is_err());
                if bare {
                    format!("{a}:{port}")
                } else {
                    a.clone()
                }
            })
            .collect());
    }
    let addrs: Vec<String> = net::local_addrs()
        .into_iter()
        .filter(|ip| !ip.is_loopback())
        .map(|ip| format!("{ip}:{port}"))
        .collect();
    if addrs.is_empty() {
        return Err(CmdError::Usage(
            "this machine has no LAN or Tailscale address; pass one with --addr".into(),
        ));
    }
    Ok(addrs)
}

/// Structured output of pairing a device against this machine's `estado serve`.
#[derive(Clone, Debug)]
pub struct PairPayload {
    pub name: String,
    pub is_new: bool,
    pub url: String,
    pub addrs: Vec<String>,
    pub qr_svg: String,
}

/// Pair (or look up) a device and return its pair URL, addresses, and SVG QR code.
pub fn pair_device(
    home: &Path,
    name: &str,
    addr: &[String],
    now: &str,
) -> Result<PairPayload, CmdError> {
    creds::check_name(name)?;
    let addrs = pair_addrs(home, addr)?;
    let c = creds::ensure(home)?;
    let (client, is_new) = creds::pair(home, name, now)?;
    let url = creds::pair_url(
        &addrs,
        &client.token,
        &c.fingerprint,
        host_name().as_deref(),
    );
    let qr_svg = creds::qr_svg(&url)?;
    Ok(PairPayload {
        name: client.name,
        is_new,
        url,
        addrs,
        qr_svg,
    })
}

/// `estado serve pair NAME`: the QR code, the pair URL and what to do with them.
pub fn pair_cmd(home: &Path, name: &str, addr: &[String], now: &str) -> Result<String, CmdError> {
    creds::check_name(name)?;
    let addrs = pair_addrs(home, addr)?;
    let c = creds::ensure(home)?;
    let (client, new) = creds::pair(home, name, now)?;
    let url = creds::pair_url(
        &addrs,
        &client.token,
        &c.fingerprint,
        host_name().as_deref(),
    );
    let mut out = String::new();
    out.push_str(
        "Scan this with the estado app, or give the line under it to `estado connect`:\n\n",
    );
    out.push_str(&creds::qr(&url)?);
    out.push_str(&format!("\n{url}\n\n"));
    if new {
        out.push_str(&format!("{name} is paired. "));
    } else {
        out.push_str(&format!(
            "{name} was already paired; this is its code again (to make a new one, revoke it and pair again). "
        ));
    }
    out.push_str(&format!(
        "Anyone with this code can read your projects and steer the agents on this machine \
         (they run commands), so share it only with your own devices. \
         Revoke it with `estado serve revoke {name}`.\n"
    ));
    Ok(out)
}

/// `estado serve clients`.
pub fn clients_cmd(home: &Path) -> String {
    let all = creds::clients(home);
    if all.is_empty() {
        return "no paired devices (pair one with `estado serve pair NAME`)\n".into();
    }
    let w = all.iter().map(|c| c.name.len()).max().unwrap_or(0);
    all.iter()
        .map(|c| format!("{:w$}  paired {}\n", c.name, c.created))
        .collect()
}
