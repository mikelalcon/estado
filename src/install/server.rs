//! `estado install --server`: run `estado serve` as a user service, a launchd agent on
//! macOS or a systemd user unit on Linux. The file is estado's own (it carries the
//! `MANAGED` header); loading it is one command the user runs, printed after the install.

use super::{MANAGED, Op};
use std::path::{Path, PathBuf};

pub const LABEL: &str = "dev.estado.serve";
pub const UNIT: &str = "estado-serve.service";

fn mac() -> bool {
    cfg!(target_os = "macos")
}

pub fn unit_path(home: &Path) -> PathBuf {
    if mac() {
        home.join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist"))
    } else {
        home.join(".config/systemd/user").join(UNIT)
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `ExecStart` quoting: double quotes, `\` and `"` escaped, `%` doubled.
fn systemd_quote(s: &str) -> String {
    let inner = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{inner}\"")
}

fn plist(home: &Path, exe: &Path) -> String {
    let log = xml(&home.join(".estado/serve.log").display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- {MANAGED} -->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>serve</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        xml(&exe.display().to_string())
    )
}

fn systemd(exe: &Path) -> String {
    format!(
        "# {MANAGED}\n[Unit]\nDescription=estado server (estado serve)\nAfter=network-online.target\n\n\
         [Service]\nExecStart={} serve\nRestart=on-failure\nRestartSec=10\n\n\
         [Install]\nWantedBy=default.target\n",
        systemd_quote(&exe.display().to_string())
    )
}

pub fn install_ops(home: &Path, exe: &Path) -> Vec<Op> {
    let content = if mac() {
        plist(home, exe)
    } else {
        systemd(exe)
    };
    vec![Op::WriteOwned {
        path: unit_path(home),
        content,
    }]
}

pub fn uninstall_ops(home: &Path) -> Vec<Op> {
    vec![Op::RemoveOwned {
        path: unit_path(home),
    }]
}

/// What to do after the install; the uninstall stops the service itself.
pub fn notes(installing: bool) -> Vec<String> {
    if installing {
        vec!["Start it with: estado serve start (it then also starts at login)".into()]
    } else {
        Vec::new()
    }
}

fn uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { libc::getuid() }
}

fn cmd(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

/// `estado serve start`: load the service (it then also starts at every login).
pub fn start_cmds(home: &Path) -> Vec<Vec<String>> {
    if mac() {
        let plist = unit_path(home).display().to_string();
        vec![cmd(&[
            "launchctl",
            "bootstrap",
            &format!("gui/{}", uid()),
            &plist,
        ])]
    } else {
        vec![
            cmd(&["systemctl", "--user", "daemon-reload"]),
            cmd(&["systemctl", "--user", "enable", "--now", UNIT]),
        ]
    }
}

/// `estado serve stop`: stop it now (it starts again at the next login).
pub fn stop_cmds() -> Vec<Vec<String>> {
    if mac() {
        vec![cmd(&[
            "launchctl",
            "bootout",
            &format!("gui/{}/{LABEL}", uid()),
        ])]
    } else {
        vec![cmd(&["systemctl", "--user", "stop", UNIT])]
    }
}

/// Before the uninstall deletes the file: stop it, and on Linux also drop its
/// start-at-login link (launchd has none: the file is the link).
pub fn remove_cmds() -> Vec<Vec<String>> {
    let mut c = stop_cmds();
    if !mac() {
        c.push(cmd(&["systemctl", "--user", "disable", UNIT]));
    }
    c
}

/// Run the service manager (found on PATH); the first failure stops the rest.
pub fn run_cmds(cmds: &[Vec<String>]) -> Result<(), crate::store::CmdError> {
    use crate::store::CmdError;
    for c in cmds {
        let out = std::process::Command::new(&c[0])
            .args(&c[1..])
            .output()
            .map_err(|e| CmdError::Io(format!("cannot run {}: {e}", c[0])))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            return Err(CmdError::Io(format!(
                "`{}` failed{}{err}",
                c.join(" "),
                if err.is_empty() { "" } else { ": " }
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_quote_odd_paths() {
        let p = plist(Path::new("/h"), Path::new("/a&b/<estado>"));
        assert!(
            p.contains("<string>/a&amp;b/&lt;estado&gt;</string>"),
            "{p}"
        );
        assert!(p.contains("<string>/h/.estado/serve.log</string>"), "{p}");
        let s = systemd(Path::new("/opt/100% \"x\"/estado"));
        assert!(
            s.contains("ExecStart=\"/opt/100%% \\\"x\\\"/estado\" serve"),
            "{s}"
        );
    }
}
