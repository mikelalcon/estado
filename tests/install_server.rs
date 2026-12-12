//! `estado install --server`: a launchd agent (macOS) or systemd user unit (Linux) that
//! runs `estado serve`; `estado serve start` / `stop` drive the service manager. Every
//! test puts a fake `launchctl` and `systemctl` first on PATH: the real ones never run.

mod common;
use common::*;
use std::path::{Path, PathBuf};

fn unit(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/LaunchAgents/dev.estado.serve.plist")
    } else {
        home.join(".config/systemd/user/estado-serve.service")
    }
}

/// A temp HOME and a folder of fake service managers that log their arguments.
struct Env {
    _d: tempfile::TempDir,
    home: PathBuf,
    bin: PathBuf,
}

impl Env {
    fn new() -> Env {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let (home, bin) = (base.join("home"), base.join("bin"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        for tool in ["launchctl", "systemctl"] {
            let p = bin.join(tool);
            let script = format!(
                "#!/bin/sh\necho \"{tool} $*\" >> \"{}\"\n",
                base.join("calls").display()
            );
            std::fs::write(&p, script).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Env { _d: d, home, bin }
    }

    fn cmd(&self, args: &[&str]) -> assert_cmd::Command {
        let mut c = estado(&self.home, &self.home);
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        c.env("PATH", path).args(args);
        c
    }

    fn run(&self, args: &[&str]) -> String {
        let o = self.cmd(args).assert().success();
        String::from_utf8(o.get_output().stdout.clone()).unwrap()
    }

    /// What the fake service managers were asked, one call per line.
    fn calls(&self) -> String {
        std::fs::read_to_string(self.bin.parent().unwrap().join("calls")).unwrap_or_default()
    }
}

fn uid() -> String {
    let o = std::process::Command::new("id").arg("-u").output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

#[test]
fn install_server_writes_the_unit_and_says_how_to_start_it() {
    let e = Env::new();
    assert!(!e.home.join(".estado").exists());
    let out = e.run(&["install", "--server"]);
    let text = std::fs::read_to_string(unit(&e.home)).unwrap();
    assert!(text.contains("managed by estado install"), "{text}");
    let exe = assert_cmd::cargo::cargo_bin("estado");
    assert!(text.contains(&exe.display().to_string()), "{text}");
    assert!(out.contains("Start it with: estado serve start"), "{out}");
    assert!(e.home.join(".estado").is_dir(), "the log folder exists");
    assert_eq!(e.calls(), "", "install does not start the service");
}

#[test]
fn serve_start_and_stop_drive_the_service_manager() {
    let e = Env::new();
    e.run(&["install", "--server"]);
    e.run(&["serve", "start"]);
    let p = unit(&e.home);
    let started = if cfg!(target_os = "macos") {
        format!("launchctl bootstrap gui/{} {}\n", uid(), p.display())
    } else {
        "systemctl --user daemon-reload\nsystemctl --user enable --now estado-serve.service\n"
            .to_string()
    };
    assert_eq!(e.calls(), started);
    e.run(&["serve", "stop"]);
    let stopped = if cfg!(target_os = "macos") {
        format!("launchctl bootout gui/{}/dev.estado.serve\n", uid())
    } else {
        "systemctl --user stop estado-serve.service\n".to_string()
    };
    assert_eq!(e.calls(), format!("{started}{stopped}"));
}

#[test]
fn serve_start_without_the_service_file_says_so() {
    let e = Env::new();
    let o = e.cmd(&["serve", "start"]).assert().code(2);
    let err = String::from_utf8_lossy(&o.get_output().stderr).to_string();
    assert!(err.contains("estado install --server"), "{err}");
    assert_eq!(e.calls(), "");
}

#[test]
fn plain_uninstall_stops_and_removes_the_server() {
    let e = Env::new();
    e.run(&["install", "--server"]);
    e.run(&["uninstall"]);
    assert!(!unit(&e.home).exists());
    let calls = e.calls();
    let stop = if cfg!(target_os = "macos") {
        "launchctl bootout"
    } else {
        "systemctl --user stop estado-serve.service"
    };
    assert!(calls.contains(stop), "{calls}");
}

#[test]
fn uninstall_without_a_server_calls_no_service_manager() {
    let e = Env::new();
    std::fs::create_dir_all(e.home.join(".claude")).unwrap();
    e.run(&["uninstall"]);
    assert_eq!(e.calls(), "");
}

#[test]
fn install_server_dry_run_writes_nothing_and_leaves_agents_alone() {
    let e = Env::new();
    std::fs::create_dir_all(e.home.join(".claude")).unwrap();
    let out = e.run(&["install", "--server", "--dry-run"]);
    assert!(out.contains("server"), "{out}");
    assert!(!unit(&e.home).exists());
    e.run(&["install", "--server"]);
    assert!(unit(&e.home).exists());
    assert!(
        !e.home.join(".claude/settings.json").exists(),
        "agents were touched"
    );
    e.run(&["uninstall", "--server", "--dry-run"]);
    assert!(unit(&e.home).exists());
    assert_eq!(e.calls(), "", "a dry run starts and stops nothing");
}
