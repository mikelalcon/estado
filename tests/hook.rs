mod common;
use common::*;
use std::path::Path;

/// Run `estado hook` with stdin; returns (exit code, stdout). `now` overrides ESTADO_NOW.
fn hook_at(
    dir: &Path,
    home: &Path,
    agent: &str,
    event: &str,
    stdin: &str,
    now: &str,
    path: Option<&str>,
) -> (i32, String) {
    let mut c = estado(dir, home);
    c.env("ESTADO_NOW", now);
    if let Some(p) = path {
        c.env("PATH", p);
    }
    let o = c
        .args(["hook", agent, event])
        .write_stdin(stdin.to_string())
        .output()
        .unwrap();
    (
        o.status.code().unwrap(),
        String::from_utf8(o.stdout).unwrap(),
    )
}

fn hook(dir: &Path, home: &Path, agent: &str, event: &str, stdin: &str) -> (i32, String) {
    hook_at(dir, home, agent, event, stdin, "2026-12-10T15:12:03Z", None)
}

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("bad json {s:?}: {e}"))
}

fn sessions(root: &Path) -> Vec<String> {
    log(root)
        .into_iter()
        .filter(|l| l.contains(" SESSION "))
        .collect()
}

#[test]
fn silent_without_project() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let home = base.join("home");
    let dir = base.join("plain");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    for stdin in [r#"{"session_id":"s1"}"#, "garbage", ""] {
        for ev in ["session-start", "prompt", "stop"] {
            assert_eq!(hook(&dir, &home, "claude", ev, stdin), (0, String::new()));
            assert_eq!(
                hook_at(
                    &dir,
                    &home,
                    "claude",
                    ev,
                    stdin,
                    "2026-12-10T15:12:03Z",
                    Some("")
                ),
                (0, String::new())
            );
        }
    }
    assert_eq!(
        hook(&dir, &home, "antigravity", "prompt", "{}"),
        (0, String::new())
    );
}

#[test]
fn unknown_agent_or_event_exits_zero_silently() {
    let (_d, root, home) = project();
    assert_eq!(
        hook(&root, &home, "nope", "prompt", "{}"),
        (0, String::new())
    );
    assert_eq!(
        hook(&root, &home, "claude", "nope", "{}"),
        (0, String::new())
    );
}

#[test]
fn claude_session_start_injects_status_and_records_session() {
    let (_d, root, home) = project();
    let stdin = format!(
        r#"{{"session_id":"s1","cwd":"{}","source":"startup"}}"#,
        root.display()
    );
    let (code, out) = hook(&root, &home, "claude", "session-start", &stdin);
    assert_eq!(code, 0);
    let v = json(&out);
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .starts_with("estado · ")
    );
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} SESSION claude s1 \"{}\"", root.display())
    );
    hook(&root, &home, "claude", "session-start", &stdin);
    assert_eq!(sessions(&root).len(), 1);
    let reg = std::fs::read_to_string(home.join(".estado/projects")).unwrap();
    assert!(reg.contains(root.to_str().unwrap()), "{reg}");
}

#[test]
fn codex_and_antigravity_session_start_shapes() {
    let (_d, root, home) = project();
    let stdin = format!(r#"{{"session_id":"c1","cwd":"{}"}}"#, root.display());
    let (_, out) = hook(&root, &home, "codex", "session-start", &stdin);
    let v = json(&out);
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .starts_with("estado · ")
    );
    let (_d2, root, home) = project(); // a second session here would trigger the warning
    let stdin = format!(
        r#"{{"conversationId":"a1","workspace":"{}"}}"#,
        root.display()
    );
    let (_, out) = hook(&root, &home, "antigravity", "session-start", &stdin);
    let v = json(&out);
    assert!(
        v["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap()
            .starts_with("estado · ")
    );
    assert!(
        sessions(&root)
            .iter()
            .any(|l| l.contains("SESSION antigravity a1"))
    );
}

#[test]
fn second_session_warning() {
    let (_d, root, home) = project();
    let s = |id: &str| format!(r#"{{"session_id":"{id}","cwd":"{}"}}"#, root.display());
    let at =
        |id: &str, now: &str| hook_at(&root, &home, "claude", "session-start", &s(id), now, None).1;
    // The init event is stamped 15:12:03; use a fresh project clock via ESTADO_NOW for the first session.
    at("s1", "2026-12-10T15:00:00Z");
    let out = at("s2", "2026-12-10T15:05:00Z");
    let ctx = json(&out)["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ctx.contains("another session (claude s1"), "{ctx}");
    assert!(ctx.starts_with("WARNING another session"), "{ctx}");

    let (_d2, root2, home2) = project();
    let s = |id: &str| format!(r#"{{"session_id":"{id}","cwd":"{}"}}"#, root2.display());
    hook_at(
        &root2,
        &home2,
        "claude",
        "session-start",
        &s("s1"),
        "2026-12-10T15:00:00Z",
        None,
    );
    let out = hook_at(
        &root2,
        &home2,
        "claude",
        "session-start",
        &s("s2"),
        "2026-12-10T15:20:00Z",
        None,
    )
    .1;
    assert!(!out.contains("another session"), "{out}");
}

#[test]
fn prompt_records_session_midway() {
    let (_d, root, home) = project();
    let stdin = format!(r#"{{"session_id":"s9","cwd":"{}"}}"#, root.display());
    assert_eq!(
        hook(&root, &home, "claude", "prompt", &stdin),
        (0, String::new())
    );
    assert!(sessions(&root)[0].contains("SESSION claude s9"));
    assert_eq!(
        hook(&root, &home, "antigravity", "prompt", &stdin),
        (0, "{}".to_string())
    );
}

fn git_project() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (d, root, home) = project();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    git(&root, &["add", "a.txt"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    (d, root, home)
}

fn stdin_for(root: &Path, extra: &str) -> String {
    format!(r#"{{"session_id":"s1","cwd":"{}"{extra}}}"#, root.display())
}

#[test]
fn stop_nudges_once_when_files_changed_without_logging() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    hook(&root, &home, "claude", "prompt", &stdin_for(&root, ""));
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let (code, out) = hook(
        &root,
        &home,
        "claude",
        "stop",
        &stdin_for(&root, r#","stop_hook_active":false"#),
    );
    assert_eq!(code, 0);
    let v = json(&out);
    assert_eq!(v["decision"], "block");
    assert!(
        v["reason"]
            .as_str()
            .unwrap()
            .contains("you changed files this turn but logged nothing")
    );
    let (_, out) = hook(
        &root,
        &home,
        "claude",
        "stop",
        &stdin_for(&root, r#","stop_hook_active":true"#),
    );
    assert_eq!(out, "");
}

#[test]
fn stop_quiet_when_logged_or_unchanged() {
    if !have_git() {
        return;
    }
    // A: logged
    let (_d, root, home) = git_project();
    hook(&root, &home, "claude", "prompt", &stdin_for(&root, ""));
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    ok(&root, &home, &["add", "x"]);
    assert_eq!(
        hook(&root, &home, "claude", "stop", &stdin_for(&root, "")).1,
        ""
    );
    // B: unchanged
    let (_d, root, home) = git_project();
    hook(&root, &home, "claude", "prompt", &stdin_for(&root, ""));
    assert_eq!(
        hook(&root, &home, "claude", "stop", &stdin_for(&root, "")).1,
        ""
    );
    // C: non-git
    let (_d, root, home) = project();
    hook(&root, &home, "claude", "prompt", &stdin_for(&root, ""));
    std::fs::write(root.join("b.txt"), "x").unwrap();
    assert_eq!(
        hook(&root, &home, "claude", "stop", &stdin_for(&root, "")).1,
        ""
    );
    // D: no turn file
    let (_d, root, home) = git_project();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    assert_eq!(
        hook(&root, &home, "claude", "stop", &stdin_for(&root, "")).1,
        ""
    );
}

#[test]
fn antigravity_stop_shape() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    let s = |extra: &str| {
        format!(
            r#"{{"conversationId":"s1","workspace":"{}"{extra}}}"#,
            root.display()
        )
    };
    hook(&root, &home, "antigravity", "prompt", &s(""));
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let (_, out) = hook(&root, &home, "antigravity", "stop", &s(""));
    assert_eq!(json(&out)["decision"], "continue");
    let (_, out) = hook(
        &root,
        &home,
        "antigravity",
        "stop",
        &s(r#","continuationActive":true"#),
    );
    assert_eq!(out, "");
}

#[test]
fn turn_file_name_is_sanitised() {
    let (_d, root, home) = project();
    let s = format!(r#"{{"session_id":"a/b c","cwd":"{}"}}"#, root.display());
    hook(&root, &home, "claude", "prompt", &s);
    assert!(root.join(".estado/turn/a_b_c").is_file());
    hook(
        &root,
        &home,
        "claude",
        "prompt",
        &format!(r#"{{"cwd":"{}"}}"#, root.display()),
    );
    assert!(root.join(".estado/turn/default").is_file());
}

#[test]
fn codex_prompt_and_stop() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    assert_eq!(
        hook(&root, &home, "codex", "prompt", &stdin_for(&root, "")),
        (0, String::new())
    );
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let (_, out) = hook(&root, &home, "codex", "stop", &stdin_for(&root, ""));
    assert_eq!(json(&out)["decision"], "block");
}

#[test]
fn garbage_stdin_in_a_project() {
    let (_d, root, home) = project();
    assert_eq!(hook(&root, &home, "claude", "prompt", "garbage").0, 0);
    let (code, out) = hook(&root, &home, "claude", "session-start", "garbage");
    assert_eq!(code, 0);
    assert!(
        json(&out)["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .starts_with("estado · ")
    );
    assert!(sessions(&root).is_empty());
}

#[test]
fn exits_zero_from_a_deleted_cwd() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let home = base.join("home");
    let gone = base.join("gone");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&gone).unwrap();
    let mut c = std::process::Command::new(assert_cmd::cargo::cargo_bin("estado"));
    use std::os::unix::process::CommandExt;
    let gone2 = gone.clone();
    // Delete the directory between fork and exec's chdir target is not portable;
    // instead chdir into it from the child's pre_exec, then remove it from there.
    unsafe {
        c.pre_exec(move || {
            std::env::set_current_dir(&gone2)?;
            std::fs::remove_dir(&gone2)
        });
    }
    c.args(["hook", "claude", "session-start"])
        .env("HOME", &home)
        .env("TZ", "UTC")
        .stdin(std::process::Stdio::null());
    let Ok(o) = c.output() else { return };
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(o.stdout.is_empty());
}

#[test]
fn stop_nudges_at_most_once_per_turn_without_guard_field() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    hook(&root, &home, "codex", "prompt", &stdin_for(&root, ""));
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let first = hook(&root, &home, "codex", "stop", &stdin_for(&root, "")).1;
    assert_eq!(json(&first)["decision"], "block");
    for _ in 0..2 {
        assert_eq!(
            hook(&root, &home, "codex", "stop", &stdin_for(&root, "")).1,
            ""
        );
    }
    // The next prompt re-arms it.
    hook(&root, &home, "codex", "prompt", &stdin_for(&root, ""));
    std::fs::write(root.join("a.txt"), "three\n").unwrap();
    let again = hook(&root, &home, "codex", "stop", &stdin_for(&root, "")).1;
    assert_eq!(json(&again)["decision"], "block");
}

#[test]
fn committed_log_does_not_trigger_the_stop_nudge() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    std::fs::remove_file(root.join(".estado/.gitignore")).unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "track estado"]);
    hook(&root, &home, "claude", "prompt", &stdin_for(&root, ""));
    // estado's own files change during the turn (session line, turn file, lock).
    std::fs::write(root.join(".estado/log"), "# estado log v1\n# x\n").unwrap();
    assert_eq!(
        hook(&root, &home, "claude", "stop", &stdin_for(&root, "")).1,
        ""
    );
    // Real work still nudges.
    hook(&root, &home, "claude", "prompt", &stdin_for(&root, ""));
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    assert_eq!(
        json(&hook(&root, &home, "claude", "stop", &stdin_for(&root, "")).1)["decision"],
        "block"
    );
}

#[test]
fn session_start_after_clear_or_compact_does_not_warn() {
    let (_d, root, home) = project();
    let s = |id: &str, src: &str| {
        format!(
            r#"{{"session_id":"{id}","cwd":"{}","source":"{src}"}}"#,
            root.display()
        )
    };
    let at = |id: &str, src: &str, now: &str| {
        hook_at(
            &root,
            &home,
            "claude",
            "session-start",
            &s(id, src),
            now,
            None,
        )
        .1
    };
    at("sA", "startup", "2026-12-10T15:00:00Z");
    let out = at("sB", "clear", "2026-12-10T15:01:00Z");
    assert!(!out.contains("another session"), "{out}");
    let out = at("sC", "compact", "2026-12-10T15:02:00Z");
    assert!(!out.contains("another session"), "{out}");
    assert_eq!(sessions(&root).len(), 3);
    let out = at("sD", "startup", "2026-12-10T15:03:00Z");
    assert!(out.contains("another session"), "{out}");
}

#[test]
fn session_id_with_a_space_is_not_recorded() {
    let (_d, root, home) = project();
    let stdin = format!(r#"{{"session_id":"a b","cwd":"{}"}}"#, root.display());
    for _ in 0..2 {
        assert_eq!(
            hook(&root, &home, "claude", "prompt", &stdin),
            (0, String::new())
        );
    }
    let stdin = format!(r#"{{"session_id":"a\"b","cwd":"{}"}}"#, root.display());
    assert_eq!(hook(&root, &home, "claude", "session-start", &stdin).0, 0);
    assert!(sessions(&root).is_empty(), "{:?}", sessions(&root));
}

fn recalled_project() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (d, root, home) = project();
    ok(&root, &home, &["add", "Region index"]);
    ok(&root, &home, &["ask", "1", "zstd or lz4?"]);
    ok(&root, &home, &["recall", "Q1"]);
    (d, root, home)
}

const Q1_LINE: &str = "The user clicked Q1 in the estado viewer. Ask it again now, in plain words, and wait for the answer: Q1: \"zstd or lz4?\" (task 1 \"Region index\")";

fn delivered(root: &Path) -> usize {
    log(root)
        .iter()
        .filter(|l| l.contains("QUESTION_DELIVERED"))
        .count()
}

#[test]
fn prompt_delivers_a_recalled_question_once() {
    for (agent, event) in [
        ("claude", "UserPromptSubmit"),
        ("codex", "UserPromptSubmit"),
    ] {
        let (_d, root, home) = recalled_project();
        let stdin = format!(r#"{{"session_id":"s1","cwd":"{}"}}"#, root.display());
        let (code, out) = hook(&root, &home, agent, "prompt", &stdin);
        assert_eq!(code, 0);
        let v = json(&out);
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], event);
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], Q1_LINE);
        assert_eq!(delivered(&root), 1);
        let (_, again) = hook(&root, &home, agent, "prompt", &stdin);
        assert_eq!(again, "");
        assert_no_icons(&out);
        assert_eq!(delivered(&root), 1);
    }
    let (_d, root, home) = recalled_project();
    let stdin = format!(r#"{{"session_id":"s1","cwd":"{}"}}"#, root.display());
    let (_, out) = hook(&root, &home, "antigravity", "prompt", &stdin);
    assert_eq!(
        json(&out)["injectSteps"][0]["systemMessage"]["systemMessage"],
        Q1_LINE
    );
    assert_eq!(delivered(&root), 1);
    // A second Antigravity prompt has nothing to say, but must still answer.
    assert_eq!(hook(&root, &home, "antigravity", "prompt", &stdin).1, "{}");
}

fn assert_no_icons(text: &str) {
    for g in estado::tui::glyphs::GLYPHS {
        assert!(!text.contains(g), "icon {g} in {text:?}");
    }
}

#[test]
fn session_start_delivers_and_only_supported_agents_mention_wait() {
    for agent in ["claude", "codex", "antigravity"] {
        let (_d, root, home) = recalled_project();
        let stdin = format!(r#"{{"session_id":"s1","cwd":"{}"}}"#, root.display());
        let (code, out) = hook(&root, &home, agent, "session-start", &stdin);
        assert_eq!(code, 0);
        assert!(out.contains("The user clicked Q1"), "{agent}: {out}");
        assert_no_icons(&out);
        // Delivered first, then rendered: the summary does not still say RECALLED.
        assert!(!out.contains("RECALLED"), "{agent}: {out}");
        assert_eq!(delivered(&root), 1);
        let has_claude_wait = out.contains("wait` running") && out.contains("run_in_background");
        let has_agy_wait = out.contains("wait` running") && out.contains("WaitMsBeforeAsync");
        assert_eq!(has_claude_wait, agent == "claude", "{agent}: {out}");
        assert_eq!(has_agy_wait, agent == "antigravity", "{agent}: {out}");
        if agent == "codex" {
            assert!(!out.contains("estado wait"), "{agent}: {out}");
        }
    }
}

fn start_stdin(root: &Path, source: &str) -> String {
    format!(
        r#"{{"session_id":"s1","cwd":"{}","source":"{source}"}}"#,
        root.display()
    )
}

#[test]
fn claude_hint_says_what_to_do_when_wait_fails_or_is_running() {
    let (_d, root, home) = project();
    let (_, out) = hook(
        &root,
        &home,
        "claude",
        "session-start",
        &start_stdin(&root, "startup"),
    );
    let ctx = json(&out)["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        ctx.contains(&format!("`estado -C {} wait`", root.display())),
        "{ctx}"
    );
    assert!(
        ctx.contains("If it fails, tell the user once and don't restart it."),
        "{ctx}"
    );
    assert!(
        ctx.contains("If it says it's already running, leave it."),
        "{ctx}"
    );
    assert!(!ctx.contains("probably still running"), "{ctx}");
    let (_, out) = hook(
        &root,
        &home,
        "claude",
        "session-start",
        &start_stdin(&root, "compact"),
    );
    assert!(out.contains("probably still running"), "{out}");
}

#[test]
fn a_recall_without_a_live_session_does_not_make_the_next_session_warn() {
    let (_d, root, home) = project();
    let at = |id: &str, now: &str| {
        let stdin = format!(r#"{{"session_id":"{id}","cwd":"{}"}}"#, root.display());
        hook_at(&root, &home, "claude", "session-start", &stdin, now, None).1
    };
    for args in [
        vec!["add", "Region index"],
        vec!["ask", "1", "zstd or lz4?"],
    ] {
        estado(&root, &home)
            .env("ESTADO_NOW", "2026-12-10T09:00:00Z")
            .args(args)
            .assert()
            .success();
    }
    at("sA", "2026-12-10T09:00:00Z");
    // A viewer click at 15:12:03 (ok's clock) is not agent activity.
    ok(&root, &home, &["recall", "Q1"]);
    let status = ok(&root, &home, &["status"]);
    let last = status.lines().find(|l| l.starts_with("LAST")).unwrap_or("");
    assert!(!last.contains("RECALLED"), "{last}");
    let out = at("sB", "2026-12-10T15:14:03Z");
    assert!(!out.contains("another session"), "{out}");
}

#[test]
fn recall_lines_mid_turn_do_not_suppress_the_stop_nudge() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    ok(&root, &home, &["add", "Region index"]);
    ok(&root, &home, &["ask", "1", "zstd or lz4?"]);
    hook(&root, &home, "claude", "prompt", &stdin_for(&root, ""));
    ok(&root, &home, &["recall", "Q1"]);
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    assert_eq!(
        json(&hook(&root, &home, "claude", "stop", &stdin_for(&root, "")).1)["decision"],
        "block"
    );
}

#[test]
fn prompt_hook_with_nothing_to_write_does_not_take_the_lock() {
    let (_d, root, home) = project();
    let stdin = stdin_for(&root, "");
    hook(&root, &home, "claude", "prompt", &stdin); // records the session
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".estado/lock"))
        .unwrap();
    lock.lock().unwrap();
    let t = std::time::Instant::now();
    let (code, out) = hook(&root, &home, "claude", "prompt", &stdin);
    assert_eq!((code, out.as_str()), (0, ""));
    assert!(
        t.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn hooks_touch_the_active_file() {
    let (_d, root, home) = project();
    assert!(!root.join(".estado/active").exists());
    let stdin = format!(r#"{{"session_id":"s1","cwd":"{}"}}"#, root.display());
    estado(&root, &home)
        .args(["hook", "claude", "prompt"])
        .write_stdin(stdin)
        .assert()
        .success();
    assert!(root.join(".estado/active").exists());
}

#[test]
fn a_viewer_message_mid_turn_does_not_count_as_logging() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    hook(&root, &home, "claude", "prompt", &stdin_for(&root, ""));
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    // The user writes from the viewer; estado wait delivers it.
    estado(&root, &home)
        .args(["message", "hi"])
        .assert()
        .success();
    estado::recall::deliver(&estado::store::Store::new(root.clone())).unwrap();
    let (_, out) = hook(
        &root,
        &home,
        "claude",
        "stop",
        &stdin_for(&root, r#","stop_hook_active":false"#),
    );
    assert_eq!(json(&out)["decision"], "block", "{out}");
}

#[test]
fn antigravity_multi_invocation_turn_keeps_baseline_and_nudges() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    let s = |extra: &str| {
        format!(
            r#"{{"conversationId":"a1","cwd":"{}"{extra}}}"#,
            root.display()
        )
    };
    // Turn 1: invocation 1 records baseline, edits file, invocation 2 runs in same turn.
    assert_eq!(
        hook(
            &root,
            &home,
            "antigravity",
            "prompt",
            &s(r#","invocationNum":1,"initialNumSteps":10"#)
        ),
        (0, "{}".to_string())
    );
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    assert_eq!(
        hook(
            &root,
            &home,
            "antigravity",
            "prompt",
            &s(r#","invocationNum":2,"initialNumSteps":10"#)
        ),
        (0, "{}".to_string())
    );
    let (_, out) = hook(
        &root,
        &home,
        "antigravity",
        "stop",
        &s(r#","continuationActive":false,"terminationReason":"NO_TOOL_CALL""#),
    );
    assert_eq!(json(&out)["decision"], "continue", "{out}");
    // Continuation invocation + stop ends cleanly and clears the turn file.
    hook(
        &root,
        &home,
        "antigravity",
        "prompt",
        &s(r#","invocationNum":3,"initialNumSteps":10"#),
    );
    assert_eq!(
        hook(
            &root,
            &home,
            "antigravity",
            "stop",
            &s(r#","continuationActive":true,"terminationReason":"NO_TOOL_CALL""#)
        )
        .1,
        ""
    );
    assert!(!root.join(".estado/turn/a1").exists());

    // Turn 2: no file edits -> quiet stop.
    hook(
        &root,
        &home,
        "antigravity",
        "prompt",
        &s(r#","invocationNum":1,"initialNumSteps":14"#),
    );
    assert_eq!(
        hook(
            &root,
            &home,
            "antigravity",
            "stop",
            &s(r#","continuationActive":false,"terminationReason":"NO_TOOL_CALL""#)
        )
        .1,
        ""
    );

    // Turn 3: edits file AND logs across invocations -> quiet stop.
    hook(
        &root,
        &home,
        "antigravity",
        "prompt",
        &s(r#","invocationNum":1,"initialNumSteps":16"#),
    );
    std::fs::write(root.join("a.txt"), "three\n").unwrap();
    ok(&root, &home, &["add", "logged work"]);
    hook(
        &root,
        &home,
        "antigravity",
        "prompt",
        &s(r#","invocationNum":2,"initialNumSteps":16"#),
    );
    assert_eq!(
        hook(
            &root,
            &home,
            "antigravity",
            "stop",
            &s(r#","continuationActive":false,"terminationReason":"NO_TOOL_CALL""#)
        )
        .1,
        ""
    );
}

#[test]
fn antigravity_stop_ignores_cancel_and_resets_after_skipped_stop() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    let s = |extra: &str| {
        format!(
            r#"{{"conversationId":"a1","cwd":"{}"{extra}}}"#,
            root.display()
        )
    };
    hook(
        &root,
        &home,
        "antigravity",
        "prompt",
        &s(r#","initialNumSteps":10"#),
    );
    std::fs::write(root.join("a.txt"), "cancelled edit\n").unwrap();
    assert_eq!(
        hook(
            &root,
            &home,
            "antigravity",
            "stop",
            &s(r#","terminationReason":"USER_CANCELED""#)
        )
        .1,
        ""
    );

    // If Stop is skipped between turns, a new initialNumSteps refreshes the baseline.
    hook(
        &root,
        &home,
        "antigravity",
        "prompt",
        &s(r#","initialNumSteps":20"#),
    );
    std::fs::write(root.join("a.txt"), "prev turn edit\n").unwrap();
    hook(
        &root,
        &home,
        "antigravity",
        "prompt",
        &s(r#","initialNumSteps":25"#),
    );
    assert_eq!(
        hook(
            &root,
            &home,
            "antigravity",
            "stop",
            &s(r#","terminationReason":"NO_TOOL_CALL""#)
        )
        .1,
        ""
    );
}

#[test]
fn antigravity_subagent_hooks_do_not_clobber_session_or_steal_recalls() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = git_project();
    let parent_stdin = format!(
        r#"{{"conversationId":"parent-1","cwd":"{}"}}"#,
        root.display()
    );
    hook(&root, &home, "antigravity", "session-start", &parent_stdin);
    ok(&root, &home, &["add", "Region index"]);
    ok(&root, &home, &["ask", "1", "zstd or lz4?"]);
    ok(&root, &home, &["recall", "Q1"]);

    // Create a linked git worktree matching Antigravity's subagent path layout.
    let wt_parent = home.join(".gemini/antigravity-cli/worktrees/parent-1");
    std::fs::create_dir_all(&wt_parent).unwrap();
    let wt = wt_parent.join("subagent-tester-abc");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "sub-test",
            wt.to_str().unwrap(),
        ],
    );

    let sub_stdin = format!(r#"{{"conversationId":"sub-1","cwd":"{}"}}"#, wt.display());
    assert_eq!(
        hook(&wt, &home, "antigravity", "session-start", &sub_stdin),
        (0, "{}".to_string())
    );
    assert_eq!(
        hook(&wt, &home, "antigravity", "prompt", &sub_stdin),
        (0, "{}".to_string())
    );
    std::fs::write(wt.join("a.txt"), "subagent edit\n").unwrap();
    assert_eq!(
        hook(&wt, &home, "antigravity", "stop", &sub_stdin),
        (0, String::new())
    );

    // Explicit isSubagent flag in the main workspace is also ignored.
    let inherit_sub = format!(
        r#"{{"conversationId":"sub-2","cwd":"{}","isSubagent":true}}"#,
        root.display()
    );
    assert_eq!(
        hook(&root, &home, "antigravity", "session-start", &inherit_sub),
        (0, "{}".to_string())
    );

    // Parent session stays the only SESSION and still gets Q1 on its next prompt.
    let sess = sessions(&root);
    assert_eq!(sess.len(), 1, "{sess:?}");
    assert!(sess[0].contains("SESSION antigravity parent-1"), "{sess:?}");
    assert_eq!(delivered(&root), 0);

    let (_, out) = hook(&root, &home, "antigravity", "prompt", &parent_stdin);
    assert_eq!(
        json(&out)["injectSteps"][0]["systemMessage"]["systemMessage"],
        Q1_LINE
    );
    assert_eq!(delivered(&root), 1);
}
