//! `estado install --server`: run `estado serve` as a user service (launchd on macOS,
//! systemd user unit on Linux).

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

fn systemd_quote(s: &str) -> String {
    let inner = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{inner}\"")
}

fn plist(home: &Path, exe: &Path) -> String {
    let log = xml(&home.join(".estado/v2/serve.log").display().to_string());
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
         [Service]\nExecStart={} serve\nRestart=always\nRestartSec=10\n\n\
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

pub fn notes(installing: bool) -> Vec<String> {
    if installing {
        if mac() {
            vec![format!(
                "server: load it with `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/{LABEL}.plist` (logs: ~/.estado/v2/serve.log)"
            )]
        } else {
            vec![format!(
                "server: enable it with `systemctl --user daemon-reload && systemctl --user enable --now {UNIT}` (logs: journalctl --user -u {UNIT} -f)"
            )]
        }
    } else {
        Vec::new()
    }
}
