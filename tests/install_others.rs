mod common;
use common::estado;
use estado::assets;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn run(home: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    estado(home, home).args(args).assert()
}

fn read(home: &Path, rel: &str) -> String {
    fs::read_to_string(home.join(rel)).unwrap()
}

fn json_of(home: &Path, rel: &str) -> Value {
    serde_json::from_str(&read(home, rel)).unwrap()
}

fn stdout(a: assert_cmd::assert::Assert) -> String {
    String::from_utf8(a.get_output().stdout.clone()).unwrap()
}

fn fake_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".codex")).unwrap();
    fs::create_dir_all(home.path().join(".gemini/antigravity-cli")).unwrap();
    home
}

fn codex_cmds(v: &Value, event: &str) -> Vec<String> {
    v["hooks"][event]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["hooks"].as_array().unwrap())
        .map(|h| h["command"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn codex_install() {
    let home = fake_home();
    let h = home.path();
    let out = stdout(run(h, &["install", "--codex"]).code(0));
    assert_eq!(read(h, ".agents/skills/estado/SKILL.md"), assets::SKILL_MD);
    assert_eq!(
        read(h, ".agents/skills/estado/references/format.md"),
        assets::FORMAT_MD
    );
    let agents = read(h, ".codex/AGENTS.md");
    assert!(agents.contains("<!-- estado:begin -->") && agents.contains(assets::ALWAYS_ON.trim()));
    let v = json_of(h, ".codex/hooks.json");
    let start = &v["hooks"]["SessionStart"][0];
    assert_eq!(start["matcher"], "startup|resume");
    assert!(
        start["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook codex session-start")
    );
    assert!(codex_cmds(&v, "UserPromptSubmit")[0].ends_with(" hook codex prompt"));
    assert!(codex_cmds(&v, "PostToolUse")[0].ends_with(" hook codex post-tool-use"));
    assert!(codex_cmds(&v, "Stop")[0].ends_with(" hook codex stop"));
    assert_eq!(
        read(h, ".codex/rules/estado.rules"),
        "# managed by estado install\nprefix_rule(pattern=[\"estado\"], decision=\"allow\")\n"
    );
    assert!(out.contains("/hooks"));
}

#[test]
fn antigravity_install() {
    let home = fake_home();
    let h = home.path();
    let out = stdout(run(h, &["install", "--antigravity"]).code(0));
    assert_eq!(
        read(h, ".gemini/config/skills/estado/SKILL.md"),
        assets::SKILL_MD
    );
    let rule = read(h, ".gemini/config/rules/estado.md");
    assert!(rule.starts_with("---\ntrigger: always_on\n---\n"));
    assert!(rule.starts_with("---\ntrigger: always_on\n---\n<!-- managed by estado install -->\n"));
    assert!(rule.contains(assets::ALWAYS_ON.trim()));
    let v = json_of(h, ".gemini/config/hooks.json");
    for (ev, arg) in [
        ("SessionStart", "session-start"),
        ("PreInvocation", "prompt"),
        ("Stop", "stop"),
    ] {
        let c = v["estado"][ev][0]["command"].as_str().unwrap();
        assert!(c.ends_with(&format!(" hook antigravity {arg}")), "{c}");
        assert_eq!(v["estado"][ev][0]["type"], "command");
    }
    let s = json_of(h, ".gemini/antigravity-cli/settings.json");
    assert!(
        s["permissions"]["allow"]
            .as_array()
            .unwrap()
            .contains(&json!("command(estado)"))
    );
    assert!(out.contains("Global Permissions") && out.contains("estado"));
}

#[test]
fn others_idempotent_and_uninstall_clean() {
    // Pre-existing user content must survive; created files must disappear.
    let home = fake_home();
    let h = home.path();
    fs::write(h.join(".codex/AGENTS.md"), "# mine\n").unwrap();
    let hooks = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"say done"}]}]}}"#;
    fs::write(h.join(".codex/hooks.json"), hooks).unwrap();
    let settings = r#"{"permissions":{"allow":["command(ls)"]}}"#;
    fs::write(h.join(".gemini/antigravity-cli/settings.json"), settings).unwrap();
    fs::create_dir_all(h.join(".gemini/config")).unwrap();
    let ag = r#"{"mine":{"Stop":[{"type":"command","command":"say hi"}]}}"#;
    fs::write(h.join(".gemini/config/hooks.json"), ag).unwrap();

    run(h, &["install", "--codex", "--antigravity"]).code(0);
    let snap = |p: &str| read(h, p);
    let first = (
        snap(".codex/AGENTS.md"),
        snap(".codex/hooks.json"),
        snap(".gemini/config/hooks.json"),
        snap(".gemini/antigravity-cli/settings.json"),
    );
    run(h, &["install", "--codex", "--antigravity"]).code(0);
    let second = (
        snap(".codex/AGENTS.md"),
        snap(".codex/hooks.json"),
        snap(".gemini/config/hooks.json"),
        snap(".gemini/antigravity-cli/settings.json"),
    );
    assert_eq!(first, second);
    assert_eq!(first.0.matches("estado:begin").count(), 1);
    let v = json_of(h, ".codex/hooks.json");
    assert_eq!(codex_cmds(&v, "Stop").len(), 2);
    assert_eq!(
        json_of(h, ".gemini/antigravity-cli/settings.json")["permissions"]["allow"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    run(h, &["uninstall", "--codex", "--antigravity"]).code(0);
    assert_eq!(read(h, ".codex/AGENTS.md"), "# mine\n");
    assert_eq!(
        json_of(h, ".codex/hooks.json"),
        serde_json::from_str::<Value>(hooks).unwrap()
    );
    assert_eq!(
        json_of(h, ".gemini/config/hooks.json"),
        serde_json::from_str::<Value>(ag).unwrap()
    );
    assert_eq!(
        json_of(h, ".gemini/antigravity-cli/settings.json"),
        serde_json::from_str::<Value>(settings).unwrap()
    );
    for gone in [
        ".agents/skills/estado",
        ".codex/rules/estado.rules",
        ".gemini/config/skills/estado",
        ".gemini/config/rules/estado.md",
    ] {
        assert!(!h.join(gone).exists(), "{gone}");
    }
}

#[test]
fn uninstall_keeps_shared_files_and_removes_owned_ones() {
    let home = fake_home();
    let h = home.path();
    run(h, &["install", "--codex", "--antigravity"]).code(0);
    run(h, &["uninstall", "--codex", "--antigravity"]).code(0);
    for kept in [
        ".codex/AGENTS.md",
        ".codex/hooks.json",
        ".gemini/config/hooks.json",
        ".gemini/antigravity-cli/settings.json",
    ] {
        assert!(h.join(kept).is_file(), "{kept}");
    }
    for gone in [
        ".codex/rules/estado.rules",
        ".gemini/config/rules/estado.md",
    ] {
        assert!(!h.join(gone).exists(), "{gone}");
    }
}

#[test]
fn uninstall_without_install_leaves_files_byte_identical() {
    let home = fake_home();
    let h = home.path();
    fs::create_dir_all(h.join(".claude")).unwrap();
    fs::create_dir_all(h.join(".gemini/config")).unwrap();
    let files = [
        (".claude/settings.json", "{}"),
        (".claude/CLAUDE.md", ""),
        (".codex/AGENTS.md", "\n"),
        (".codex/hooks.json", "{}"),
        (".gemini/config/hooks.json", "{}"),
        (".gemini/antigravity-cli/settings.json", "{}"),
    ];
    for (f, c) in files {
        fs::write(h.join(f), c).unwrap();
    }
    let out = stdout(run(h, &["uninstall", "--claude", "--codex", "--antigravity"]).code(0));
    for (f, c) in files {
        assert_eq!(read(h, f), c, "{f}");
    }
    assert!(!out.contains("removed"), "{out}");
}

#[cfg(unix)]
#[test]
fn symlinked_agents_md_stays_a_link_and_target_loses_block() {
    let home = fake_home();
    let h = home.path();
    let target = h.join("dotfiles-agents.md");
    fs::write(&target, "").unwrap();
    std::os::unix::fs::symlink(&target, h.join(".codex/AGENTS.md")).unwrap();
    run(h, &["install", "--codex"]).code(0);
    assert!(
        fs::read_to_string(&target)
            .unwrap()
            .contains("estado:begin")
    );
    run(h, &["uninstall", "--codex"]).code(0);
    assert!(
        fs::symlink_metadata(h.join(".codex/AGENTS.md"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!fs::read_to_string(&target).unwrap().contains("estado"));
}

#[test]
fn foreign_owned_files_are_left_alone() {
    let home = fake_home();
    let h = home.path();
    fs::create_dir_all(h.join(".codex/rules")).unwrap();
    fs::create_dir_all(h.join(".gemini/config/rules")).unwrap();
    let mine = "# my own rules\n";
    fs::write(h.join(".codex/rules/estado.rules"), mine).unwrap();
    fs::write(h.join(".gemini/config/rules/estado.md"), mine).unwrap();
    run(h, &["install", "--codex"]).code(3);
    run(h, &["install", "--antigravity"]).code(3);
    assert_eq!(read(h, ".codex/rules/estado.rules"), mine);
    assert_eq!(read(h, ".gemini/config/rules/estado.md"), mine);
    assert!(!h.join(".codex/hooks.json").exists());
    assert!(!h.join(".gemini/config/hooks.json").exists());
    run(h, &["uninstall", "--codex", "--antigravity"]).code(0);
    assert_eq!(read(h, ".codex/rules/estado.rules"), mine);
    assert_eq!(read(h, ".gemini/config/rules/estado.md"), mine);
}

#[test]
fn foreign_antigravity_wrapper_blocks_install() {
    let home = fake_home();
    let h = home.path();
    fs::create_dir_all(h.join(".gemini/config")).unwrap();
    let mine = r#"{"estado":{"enabled":false,"Stop":[{"type":"command","command":"say mine"}]}}"#;
    fs::write(h.join(".gemini/config/hooks.json"), mine).unwrap();
    run(h, &["install", "--antigravity"]).code(3);
    assert_eq!(read(h, ".gemini/config/hooks.json"), mine);
    assert!(!h.join(".gemini/config/skills/estado").exists());
}

#[test]
fn antigravity_enabled_kept_and_non_command_items_survive_uninstall() {
    let home = fake_home();
    let h = home.path();
    fs::create_dir_all(h.join(".gemini/config")).unwrap();
    fs::write(
        h.join(".gemini/config/hooks.json"),
        r#"{"estado":{"enabled":false}}"#,
    )
    .unwrap();
    run(h, &["install", "--antigravity"]).code(0);
    let v = json_of(h, ".gemini/config/hooks.json");
    assert_eq!(v["estado"]["enabled"], false);
    assert!(v["estado"]["Stop"][0]["command"].is_string());
    // A user's non-command item added to the same wrapper must survive uninstall.
    let mut v = v;
    v["estado"]["Stop"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type": "http", "url": "http://x"}));
    fs::write(h.join(".gemini/config/hooks.json"), v.to_string()).unwrap();
    run(h, &["uninstall", "--antigravity"]).code(0);
    let v = json_of(h, ".gemini/config/hooks.json");
    assert_eq!(
        v["estado"]["Stop"],
        json!([{"type": "http", "url": "http://x"}])
    );
    assert!(v["estado"].get("SessionStart").is_none());
    assert_eq!(v["estado"]["enabled"], false);
}

#[test]
fn gemini_cli_only_home_is_not_touched() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join(".gemini")).unwrap();
    fs::write(h.join(".gemini/settings.json"), "{}").unwrap();
    run(h, &["install"]).code(2);
    assert_eq!(fs::read_dir(h.join(".gemini")).unwrap().count(), 1);
}

#[test]
fn antigravity_cli_settings_only_when_cli_folder_exists() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join(".gemini/config")).unwrap();
    run(h, &["install"]).code(0);
    assert!(h.join(".gemini/config/hooks.json").exists());
    assert!(!h.join(".gemini/antigravity-cli").exists());
}

#[test]
fn codex_notes_agents_override() {
    let home = fake_home();
    let h = home.path();
    fs::write(h.join(".codex/AGENTS.override.md"), "x").unwrap();
    let out = stdout(run(h, &["install", "--codex"]).code(0));
    assert!(out.contains("AGENTS.override.md"));
}

#[test]
fn invalid_json_skips_target_with_exit_3() {
    let home = fake_home();
    let h = home.path();
    fs::write(h.join(".codex/hooks.json"), "{nope").unwrap();
    run(h, &["install", "--codex"]).code(3);
    assert_eq!(read(h, ".codex/hooks.json"), "{nope");
    assert!(!h.join(".agents/skills/estado").exists());
}

#[cfg(unix)]
#[test]
fn write_keeps_exact_mode_despite_umask() {
    use std::os::unix::fs::PermissionsExt;
    let home = fake_home();
    let h = home.path();
    let p = h.join(".codex/AGENTS.md");
    fs::write(&p, "# mine\n").unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o664)).unwrap();
    // Force umask 022 in the child so the test is meaningful whatever the parent's is.
    let bin = assert_cmd::cargo::cargo_bin("estado");
    let ok = std::process::Command::new("sh")
        .args(["-c", "umask 022; exec \"$0\" install --codex"])
        .arg(bin)
        .current_dir(h)
        .env("HOME", h)
        .status()
        .unwrap();
    assert!(ok.success());
    assert_eq!(
        fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o664
    );
}
