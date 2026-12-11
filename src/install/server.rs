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

/// The command that loads (or unloads) the service: the install never runs it.
pub fn notes(installing: bool, home: &Path) -> Vec<String> {
    let p = unit_path(home);
    match (mac(), installing) {
        (true, true) => vec![
            "To start it now and at every login, run:".into(),
            format!("  launchctl bootstrap gui/$(id -u) {}", p.display()),
        ],
        (true, false) => vec![
            "If it is running, stop it with:".into(),
            format!("  launchctl bootout gui/$(id -u)/{LABEL}"),
        ],
        (false, true) => vec![
            "To start it now and at every login, run:".into(),
            format!("  systemctl --user daemon-reload && systemctl --user enable --now {UNIT}"),
        ],
        (false, false) => vec![
            "If it was enabled, stop it and drop its start-at-login link:".into(),
            format!("  systemctl --user stop {UNIT}"),
            format!(
                "  rm -f {} && systemctl --user daemon-reload",
                home.join(".config/systemd/user/default.target.wants")
                    .join(UNIT)
                    .display()
            ),
        ],
    }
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
