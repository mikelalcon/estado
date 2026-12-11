//! `estado install --server`: a launchd agent (macOS) or systemd user unit (Linux) that
//! runs `estado serve`. The install never loads it; it prints the command that does.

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

fn run(home: &Path, args: &[&str]) -> String {
    let o = estado(home, home).args(args).assert().success();
    String::from_utf8(o.get_output().stdout.clone()).unwrap()
}

#[test]
fn install_server_writes_the_unit_and_uninstall_removes_it() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().canonicalize().unwrap();
    let out = run(&home, &["install", "--server"]);
    let text = std::fs::read_to_string(unit(&home)).unwrap();
    assert!(text.contains("managed by estado install"), "{text}");
    assert!(text.contains("serve"), "{text}");
    let exe = assert_cmd::cargo::cargo_bin("estado");
    assert!(text.contains(&exe.display().to_string()), "{text}");
    let load = if cfg!(target_os = "macos") {
        "launchctl bootstrap"
    } else {
        "systemctl --user"
    };
    assert!(out.contains(load), "{out}");
    let out = run(&home, &["uninstall", "--server"]);
    assert!(!unit(&home).exists());
    let unload = if cfg!(target_os = "macos") {
        "launchctl bootout"
    } else {
        "systemctl --user"
    };
    assert!(out.contains(unload), "{out}");
}

#[test]
fn install_server_dry_run_writes_nothing_and_leaves_agents_alone() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().canonicalize().unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let out = run(&home, &["install", "--server", "--dry-run"]);
    assert!(out.contains("server"), "{out}");
    assert!(!unit(&home).exists());
    run(&home, &["install", "--server"]);
    assert!(unit(&home).exists());
    assert!(
        !home.join(".claude/settings.json").exists(),
        "agents were touched"
    );
}
