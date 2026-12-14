mod common;
use common::*;
use estado::format::{LogLine, parse_all};
use std::fs;

#[test]
fn full_lifecycle_writes_spec_events() {
    let (_d, root, home) = project();
    let r = |a: &[&str]| ok(&root, &home, a);
    assert_eq!(r(&["add", "World saving"]), "1");
    assert_eq!(r(&["add", "1", "Chunk file format"]), "1.1");
    assert_eq!(r(&["start", "1.1"]), "1.1 IN_PROGRESS");
    r(&[
        "progress",
        "1.1",
        "40",
        "Format drafted",
        "cargo build slow",
    ]);
    assert_eq!(r(&["ask", "1.1", "zstd or lz4?"]), "Q1");
    assert_eq!(r(&["stall", "1.1", "Q1"]), "1.1 STALLED");
    assert_eq!(r(&["answer", "Q1", "zstd"]), "Q1 ANSWERED");
    assert_eq!(r(&["decide", "Q1", "1.1", "zstd: 2x faster load"]), "D1");
    assert_eq!(r(&["resume", "1.1"]), "1.1 IN_PROGRESS");
    assert_eq!(r(&["done", "1.1", "4 MB world saves in 80 ms"]), "1.1 DONE");
    assert_eq!(r(&["clean", "fresh"]), "plan 2 STARTED");
    let log = log(&root);
    assert_eq!(log[0], "# estado log v1");
    let t = T;
    assert_eq!(
        &log[1..],
        [
            format!("{t} NEW_TASK 1 \"World saving\""),
            format!("{t} NEW_SUBTASK 1.1 \"Chunk file format\""),
            format!("{t} SUBTASK_STARTED 1.1"),
            format!("{t} SUBTASK_PROGRESS 1.1 40% \"Format drafted\" \"cargo build slow\""),
            format!("{t} OPEN_QUESTION Q1 1.1 \"zstd or lz4?\""),
            format!("{t} SUBTASK_STALLED 1.1 Q1"),
            format!("{t} QUESTION_ANSWERED Q1 \"zstd\""),
            format!("{t} DECISION D1 Q1 1.1 \"zstd: 2x faster load\""),
            format!("{t} SUBTASK_RESUMED 1.1"),
            format!("{t} SUBTASK_DONE 1.1 \"4 MB world saves in 80 ms\""),
            format!("{t} CLEAN_TASKS \"fresh\""),
        ]
    );
}

#[test]
fn other_confirmations() {
    let (_d, root, home) = project();
    let r = |a: &[&str]| ok(&root, &home, a);
    r(&["add", "a"]);
    assert_eq!(r(&["rename", "1", "b"]), "1 RENAMED");
    assert_eq!(r(&["pr", "1", "41"]), "1 PR 41");
    assert_eq!(r(&["pushed", "1", "origin/main"]), "1 PUSHED origin/main");
    assert_eq!(r(&["committed", "1", "a1b2c3d"]), "1 COMMITTED a1b2c3d");
    assert_eq!(r(&["fail", "1", "boom"]), "1 FAILED");
    assert_eq!(r(&["start", "1"]), "1 IN_PROGRESS");
    assert_eq!(r(&["cancel", "1", "nah"]), "1 CANCELLED");
    assert_eq!(r(&["ask", "why?"]), "Q1");
    assert_eq!(r(&["retire", "Q1", "moot"]), "Q1 RETIRED");
    assert_eq!(r(&["decide", "go"]), "D1");
    assert_eq!(r(&["delete", "1"]), "1 DELETED");
}

#[test]
fn errors_exit_2_and_write_nothing() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let home = base.join("home");
    let root = base.join("p");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&root).unwrap();
    estado(&root, &home)
        .args(["add", "x"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("run `estado init` first"));
    ok(&root, &home, &["init"]);
    let fails: &[&[&str]] = &[
        &["done", "7"],
        &["answer", "3", "x"],
        &["answer", "Q3", "x"],
        &["add", "9", "x"],
    ];
    for a in fails {
        estado(&root, &home).args(*a).assert().code(2);
    }
    for a in [["no-commit", "99"], ["no-commit", "Q1"]] {
        estado(&root, &home).args(a).assert().code(2);
    }
    ok(&root, &home, &["add", "t"]);
    ok(&root, &home, &["add", "1", "s"]);
    ok(&root, &home, &["ask", "q?"]);
    ok(&root, &home, &["answer", "Q1", "a"]);
    let before = log(&root);
    let fails: &[&[&str]] = &[
        &["progress", "1", "140", "x"],
        &["progress", "1", "140%", "x"],
        &["progress", "1", "abc", "x"],
        &["add", "1.1", "x"],
        &["stall", "1", "Q1"],
        &["stall", "1", "Q9"],
        &["answer", "Q1", "again"],
        &["retire", "Q1", "again"],
        &["done", "1.5"],
        &["ask", "9", "x"],
        &["decide", "Q9", "x"],
        &["start", "Q1"],
        &["delete", "7"],
    ];
    for a in fails {
        estado(&root, &home).args(*a).assert().code(2);
    }
    assert_eq!(log(&root), before);
    ok(&root, &home, &["delete", "1"]);
    estado(&root, &home).args(["done", "1.1"]).assert().code(2);
    estado(&root, &home)
        .args(["add", "1", "x"])
        .assert()
        .code(2);
}

#[test]
fn write_failure_exits_3() {
    use std::os::unix::fs::PermissionsExt;
    if is_root() {
        return;
    }
    let (_d, root, home) = project();
    let p = root.join(".estado/log");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
    estado(&root, &home)
        .args(["add", "x"])
        .assert()
        .code(3)
        .stderr(predicates::str::contains(p.display().to_string()));
}

#[test]
fn odd_transition_warns_but_writes() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "a"]);
    ok(&root, &home, &["done", "1"]);
    estado(&root, &home)
        .args(["progress", "1", "30", "again"])
        .assert()
        .success()
        .stderr(predicates::str::contains("warning"));
    assert!(
        log(&root)
            .last()
            .unwrap()
            .ends_with("TASK_PROGRESS 1 30% \"again\"")
    );
}

#[test]
fn hyphen_and_quote_text_args() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "-5% regression \"fix\""]);
    assert!(
        log(&root)
            .last()
            .unwrap()
            .ends_with("\"-5% regression \\\"fix\\\"\"")
    );
    ok(&root, &home, &["done", "1", "-x"]);
    ok(&root, &home, &["add", "1", "-y"]);
}

#[test]
fn parallel_adds_get_unique_ids() {
    let (_d, root, home) = project();
    let handles: Vec<_> = (0..20)
        .map(|i| {
            let (root, home) = (root.clone(), home.clone());
            std::thread::spawn(move || {
                let o = estado_real_time(&root, &home)
                    .args(["add", &format!("t{i}")])
                    .assert()
                    .success();
                String::from_utf8(o.get_output().stdout.clone())
                    .unwrap()
                    .trim()
                    .parse::<u32>()
                    .unwrap()
            })
        })
        .collect();
    let mut ids: Vec<u32> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, (1..=20).collect::<Vec<_>>());
    let text = fs::read_to_string(root.join(".estado/log")).unwrap();
    let entries = parse_all(&text)
        .into_iter()
        .filter(|l| matches!(l, LogLine::Entry(_)))
        .count();
    assert_eq!(entries, 20);
    assert!(
        parse_all(&text)
            .iter()
            .all(|l| !matches!(l, LogLine::Malformed(_)))
    );
}

#[test]
fn committed_defaults_to_head() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = project();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "i"]);
    let head = git(&root, &["rev-parse", "--short", "HEAD"]);
    ok(&root, &home, &["add", "x"]);
    ok(&root, &home, &["committed", "1"]);
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} TASK_COMMITTED 1 {head}")
    );
}

#[test]
fn committed_without_repo_or_sha_is_usage() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "x"]);
    // Outside any repo (temp dirs are not in one), no SHA given.
    estado(&root, &home)
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
        .args(["committed", "1"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("not in a git repository"));
}

#[test]
fn committed_from_worktree_uses_worktree_head() {
    if !have_git() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let home = base.join("home");
    let main = base.join("main");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "i"]);
    git(&main, &["worktree", "add", "-q", "../wt", "-b", "wt"]);
    let wt = base.join("wt");
    git(&wt, &["commit", "-q", "--allow-empty", "-m", "w"]);
    let wt_head = git(&wt, &["rev-parse", "--short", "HEAD"]);
    let main_head = git(&main, &["rev-parse", "--short", "HEAD"]);
    assert_ne!(wt_head, main_head);
    ok(&main, &home, &["init"]);
    ok(&wt, &home, &["add", "x"]);
    ok(&wt, &home, &["committed", "1"]);
    assert_eq!(
        log(&main).last().unwrap(),
        &format!("{T} TASK_COMMITTED 1 {wt_head}")
    );
}

#[test]
fn pushed_needs_upstream_or_target() {
    if !have_git() {
        return;
    }
    let (_d, root, home) = project();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "i"]);
    ok(&root, &home, &["add", "x"]);
    estado(&root, &home)
        .args(["pushed", "1"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("no upstream"));
    ok(&root, &home, &["pushed", "1", "origin/main"]);
    assert!(
        log(&root)
            .last()
            .unwrap()
            .ends_with("TASK_PUSHED 1 origin/main")
    );
}

#[test]
fn dash_c_points_at_project() {
    let (d, root, home) = project();
    let other = d.path().join("other");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir_all(&other).unwrap();
    ok(&other, &home, &["-C", root.to_str().unwrap(), "add", "x"]);
    ok(
        &other,
        &home,
        &["-C", root.join("sub").to_str().unwrap(), "add", "y"],
    );
    let l = log(&root);
    assert!(l[1].ends_with("NEW_TASK 1 \"x\""));
    assert!(l[2].ends_with("NEW_TASK 2 \"y\""));
}

#[test]
fn worktree_writes_to_main_log() {
    if !have_git() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let home = base.join("home");
    let main = base.join("main");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "i"]);
    git(&main, &["worktree", "add", "-q", "../wt", "-b", "wt"]);
    let wt = base.join("wt");
    ok(&main, &home, &["init"]);
    ok(&wt, &home, &["add", "x"]);
    assert!(log(&main).last().unwrap().ends_with("NEW_TASK 1 \"x\""));
    assert!(!wt.join(".estado").exists());
}

#[test]
fn init_registers_project_and_tolerates_readonly_home() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, root, home) = project();
    let reg = fs::read_to_string(home.join(".estado/projects")).unwrap();
    assert_eq!(reg.trim(), root.display().to_string());
    if is_root() {
        return;
    }
    let d2 = tempfile::tempdir().unwrap();
    let base = d2.path().canonicalize().unwrap();
    let home2 = base.join("h");
    let p2 = base.join("p");
    fs::create_dir_all(&home2).unwrap();
    fs::create_dir_all(&p2).unwrap();
    let _guard = RestoreMode(home2.clone(), 0o755);
    fs::set_permissions(&home2, fs::Permissions::from_mode(0o555)).unwrap();
    estado(&p2, &home2)
        .arg("init")
        .assert()
        .success()
        .stderr(predicates::str::contains("could not register"));
    assert!(p2.join(".estado/log").exists());
}

#[test]
fn init_refuses_home_and_install_needs_agent_exit_2() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().canonicalize().unwrap();
    estado(&home, &home)
        .arg("init")
        .assert()
        .code(2)
        .stderr(predicates::str::contains(
            "refusing to init in your home folder",
        ));
    assert!(!home.join(".estado/log").exists());
    estado(&home, &home)
        .arg("all")
        .assert()
        .code(2)
        .stderr(predicates::str::contains("needs a terminal"));
    estado(&home, &home)
        .arg("install")
        .assert()
        .code(2)
        .stderr(predicates::str::contains("no agents found"));
    // No verb, no terminal, no project: the same usage error as `status`.
    estado(&home, &home)
        .assert()
        .code(2)
        .stderr(predicates::str::contains("no estado project"));
}

#[test]
fn no_tty_prints_status() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let home = base.join("home");
    let root = base.join("voxel");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    common::ok(&root, &home, &["init"]);
    let out = common::ok(&root, &home, &[]);
    assert!(out.starts_with("estado · "), "{out}");
}

#[test]
fn relative_project_flag_finds_the_root() {
    let (_d, root, home) = project();
    std::fs::create_dir_all(root.join("s")).unwrap();
    let parent = root.parent().unwrap();
    let out = ok(parent, &home, &["-C", "proj/s", "status"]);
    assert!(out.starts_with("estado · proj"), "{out}");
}

#[test]
fn closed_stdout_does_not_panic() {
    use std::process::Stdio;
    let (_d, root, home) = project();
    let mut c = std::process::Command::new(assert_cmd::cargo::cargo_bin("estado"));
    let mut child = c
        .current_dir(&root)
        .env("HOME", &home)
        .arg("status")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take()); // close the read end before it writes
    let o = child.wait_with_output().unwrap();
    assert_ne!(
        o.status.code(),
        Some(101),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(!String::from_utf8_lossy(&o.stderr).contains("panicked"));
}

#[test]
fn recall_writes_once_and_is_validated() {
    let (_d, root, home) = project();
    let r = |a: &[&str]| ok(&root, &home, a);
    r(&["add", "t"]);
    r(&["ask", "zstd or lz4?"]);
    r(&["ask", "second?"]);
    r(&["answer", "Q2", "x"]);
    for bad in [["recall", "Q9"], ["recall", "Q2"], ["recall", "1"]] {
        estado(&root, &home).args(bad).assert().code(2);
    }
    let before = log(&root);
    assert_eq!(r(&["recall", "Q1"]), "Q1 RECALLED");
    let once = log(&root);
    assert_eq!(once.len(), before.len() + 1);
    assert!(once.last().unwrap().ends_with(" QUESTION_RECALLED Q1"));
    // already pending: nothing written, same answer, exit 0
    assert_eq!(r(&["recall", "Q1"]), "Q1 RECALLED");
    assert_eq!(log(&root), once);
    let status = r(&["status"]);
    assert!(
        status.contains("OPEN_QUESTION Q1 \"zstd or lz4?\" RECALLED"),
        "{status}"
    );
    for g in estado::tui::glyphs::GLYPHS {
        assert!(!status.contains(g), "icon {g} leaked");
    }
    // retired question cannot be recalled
    r(&["retire", "Q1", "moot"]);
    estado(&root, &home).args(["recall", "Q1"]).assert().code(2);
}

#[test]
fn check_rejects_delivery_without_pending_recall() {
    use estado::commands::check;
    use estado::event::Event;
    use estado::format::parse_all;
    use estado::replay::replay;
    let t = "2026-12-10T15:00:00+00:00";
    let base = format!("{t} OPEN_QUESTION Q1 \"q?\"\n");
    let q = "Q1".parse().unwrap();
    let b = replay(&parse_all(&base));
    assert!(check(&b, &Event::Delivered { q }).is_err());
    assert!(check(&b, &Event::Recalled { q, reply: None }).is_ok());
    let b = replay(&parse_all(&format!("{base}{t} QUESTION_RECALLED Q1\n")));
    assert!(check(&b, &Event::Delivered { q }).is_ok());
    assert!(check(&b, &Event::Recalled { q, reply: None }).is_ok());
    let b = replay(&parse_all(&format!(
        "{base}{t} QUESTION_RECALLED Q1\n{t} QUESTION_ANSWERED Q1 \"x\"\n"
    )));
    assert!(check(&b, &Event::Delivered { q }).is_err());
    assert!(check(&b, &Event::Recalled { q, reply: None }).is_err());
}

// ---- estado wait ----

struct Waiter(std::process::Child);

impl Drop for Waiter {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A waiter under its own fake agent, shaped like Claude Code's: the agent
/// (`sh`) runs a wrapper (`sh -c 'estado wait; true'`, which cannot exec the
/// last command) that runs the waiter. `wrapper_pid` receives the wrapper's pid.
/// The Waiter's child is the agent.
fn spawn_session(
    root: &std::path::Path,
    home: &std::path::Path,
    wrapper_pid: &std::path::Path,
) -> Waiter {
    let c = estado(root, home);
    let mut sc = std::process::Command::new("sh");
    sc.current_dir(root)
        .env("HOME", home)
        .env("TZ", "UTC")
        .env("ESTADO_NOW", "2026-12-10T15:12:03Z")
        .env("E", c.get_program())
        .env("P", wrapper_pid)
        .arg("-c")
        .arg(r#"sh -c '"$E" wait; true' & echo $! > "$P"; wait"#)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    Waiter(sc.spawn().unwrap())
}

/// The pid registered in `.estado/wait/<agent>`, once the waiter has started.
fn registered_waiter(root: &std::path::Path, agent: u32) -> u32 {
    let f = root.join(".estado/wait").join(agent.to_string());
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(p) = fs::read_to_string(&f)
            .ok()
            .and_then(|t| t.split_whitespace().next()?.parse().ok())
        {
            return p;
        }
        assert!(std::time::Instant::now() < end, "waiter never registered");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// SIGKILL; a process that is already gone is fine.
fn kill9(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status();
}

fn gone_within(pid: u32, secs: u64) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < end {
        if !estado::proc::alive(pid) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

fn spawn_wait(root: &std::path::Path, home: &std::path::Path) -> Waiter {
    let c = estado(root, home);
    let prog = c.get_program().to_owned();
    let mut sc = std::process::Command::new(prog);
    sc.current_dir(root)
        .env("HOME", home)
        .env("TZ", "UTC")
        .env("ESTADO_NOW", "2026-12-10T15:12:03Z")
        .arg("wait")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    Waiter(sc.spawn().unwrap())
}

/// Wait up to `secs` for the child to exit; Some(stdout) if it did, None if still running.
fn finished(w: &mut Waiter, secs: u64) -> Option<String> {
    use std::io::Read;
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if let Some(st) = w.0.try_wait().unwrap() {
            assert!(st.success());
            let mut s = String::new();
            w.0.stdout.take().unwrap().read_to_string(&mut s).unwrap();
            return Some(s);
        }
        if std::time::Instant::now() >= end {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn wait_project() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let home = base.join("home");
    let root = base.join("p");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&root).unwrap();
    ok(&root, &home, &["init"]);
    ok(&root, &home, &["add", "Region index"]);
    ok(&root, &home, &["ask", "1", "zstd or lz4?"]);
    (d, root, home)
}

#[test]
fn wait_without_project_exits_2() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let home = base.join("home");
    fs::create_dir_all(&home).unwrap();
    estado(&base, &home).arg("wait").assert().code(2);
}

const Q1_LINE: &str = "The user clicked Q1 in the estado viewer. Ask it again now, in plain words, and wait for the answer: Q1: \"zstd or lz4?\" (task 1 \"Region index\")";

#[test]
fn wait_prints_a_recalled_question_and_exits() {
    let (_d, root, home) = wait_project();
    let mut w = spawn_wait(&root, &home);
    assert!(finished(&mut w, 1).is_none(), "wait must block");
    assert_eq!(ok(&root, &home, &["recall", "Q1"]), "Q1 RECALLED");
    let out = finished(&mut w, 5).expect("wait should exit after the recall");
    // The restart instruction is printed here, where the agent acts on it.
    assert_eq!(
        out,
        format!(
            "{Q1_LINE}\nFirst start `estado -C {} wait` in the background again, then ask.\n",
            root.display()
        )
    );
    let delivered = log(&root)
        .iter()
        .filter(|l| l.contains("QUESTION_DELIVERED"))
        .count();
    assert_eq!(delivered, 1);
    for g in estado::tui::glyphs::GLYPHS {
        assert!(!out.contains(g), "icon {g} in wait output");
    }
    // The registration is removed on exit.
    let left = fs::read_dir(root.join(".estado/wait")).map_or(0, |d| d.count());
    assert_eq!(left, 0);
}

#[test]
fn two_waiters_one_recall_exactly_one_delivery() {
    let (_d, root, home) = wait_project();
    // Two agent sessions (a second waiter in the same session is refused).
    let mut a = spawn_session(&root, &home, &root.join("wa.pid"));
    let mut b = spawn_session(&root, &home, &root.join("wb.pid"));
    registered_waiter(&root, a.0.id());
    registered_waiter(&root, b.0.id());
    ok(&root, &home, &["recall", "Q1"]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    let (mut oa, mut ob) = (None, None);
    while std::time::Instant::now() < deadline && oa.is_none() && ob.is_none() {
        oa = finished(&mut a, 0);
        ob = finished(&mut b, 0);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Give a wrongly-running second waiter time to also exit.
    std::thread::sleep(std::time::Duration::from_millis(2500));
    if oa.is_none() {
        oa = finished(&mut a, 0);
    }
    if ob.is_none() {
        ob = finished(&mut b, 0);
    }
    assert!(
        oa.is_some() ^ ob.is_some(),
        "exactly one waiter prints: {oa:?} {ob:?}"
    );
    let delivered = log(&root)
        .iter()
        .filter(|l| l.contains("QUESTION_DELIVERED"))
        .count();
    assert_eq!(delivered, 1);
}

/// The agent a directly spawned waiter sees: its grandparent, our parent.
fn test_agent_pid() -> u32 {
    std::os::unix::process::parent_id()
}

#[test]
fn a_second_waiter_for_the_same_session_is_refused() {
    let (_d, root, home) = wait_project();
    let mut first = spawn_wait(&root, &home);
    registered_waiter(&root, test_agent_pid());
    let mut second = spawn_wait(&root, &home);
    let out = finished(&mut second, 3).expect("the duplicate exits at once");
    assert_eq!(
        out,
        "estado wait is already running for this session; leave it running and don't start another.\n"
    );
    assert!(finished(&mut first, 1).is_none(), "the first keeps waiting");
}

#[test]
fn a_stale_registration_is_replaced() {
    let (_d, root, home) = wait_project();
    let mut dead = std::process::Command::new("true").spawn().unwrap();
    dead.wait().unwrap();
    let dir = root.join(".estado/wait");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(test_agent_pid().to_string()),
        dead.id().to_string(),
    )
    .unwrap();
    let mut w = spawn_wait(&root, &home);
    assert!(finished(&mut w, 1).is_none(), "the waiter must run");
    assert_eq!(registered_waiter(&root, test_agent_pid()), w.0.id());
}

/// A live process that is not estado, killed when dropped.
struct Sleeper(std::process::Child);

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_registration(root: &std::path::Path, text: &str) {
    let dir = root.join(".estado/wait");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(test_agent_pid().to_string()), text).unwrap();
}

#[test]
fn a_registration_pointing_at_another_program_is_stale_and_never_signalled() {
    let (_d, root, home) = wait_project();
    let sleeper = Sleeper(
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap(),
    );
    let pid = sleeper.0.id();
    // Same pid, and even the right start time: it is still not an estado process.
    let (start, _) = estado::proc::identity(pid).unwrap();
    write_registration(&root, &format!("{pid} {start}"));
    clear_hook(&root, &home, "clear");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        estado::proc::alive(pid),
        "the clear hook must not signal it"
    );
    // A new waiter replaces the stale registration and registers itself.
    write_registration(&root, &format!("{pid} {start}"));
    let mut w = spawn_wait(&root, &home);
    assert!(finished(&mut w, 1).is_none(), "the waiter must run");
    assert_eq!(registered_waiter(&root, test_agent_pid()), w.0.id());
    assert!(estado::proc::alive(pid));
}

#[test]
fn a_reused_pid_with_a_different_start_time_is_stale() {
    let (_d, root, home) = wait_project();
    let mut first = spawn_wait(&root, &home);
    let pid = first.0.id();
    registered_waiter(&root, test_agent_pid());
    // The pid is a live estado, but the registration remembers another start time.
    write_registration(&root, &format!("{pid} 1.000000"));
    clear_hook(&root, &home, "clear");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(finished(&mut first, 1).is_none(), "it was not signalled");
}

#[test]
fn registrations_with_unsafe_pids_are_stale_and_nothing_is_signalled() {
    for text in [
        "0",
        "-1",
        "99999999999",
        "1 x",
        "4294967295 1",
        "",
        "garbage",
    ] {
        let (_d, root, home) = wait_project();
        write_registration(&root, text);
        clear_hook(&root, &home, "clear");
        write_registration(&root, text);
        let mut w = spawn_wait(&root, &home);
        assert!(
            finished(&mut w, 1).is_none(),
            "{text:?}: the waiter must run"
        );
        assert_eq!(
            registered_waiter(&root, test_agent_pid()),
            w.0.id(),
            "{text:?}"
        );
    }
}

#[test]
fn two_waiters_started_together_leave_exactly_one_running() {
    let (_d, root, home) = wait_project();
    let mut a = spawn_wait(&root, &home);
    let mut b = spawn_wait(&root, &home);
    let (ra, rb) = (finished(&mut a, 3), finished(&mut b, 3));
    assert!(
        ra.is_some() ^ rb.is_some(),
        "exactly one is refused: {ra:?} {rb:?}"
    );
}

fn clear_hook(root: &std::path::Path, home: &std::path::Path, source: &str) {
    let stdin = format!(
        r#"{{"session_id":"s2","cwd":"{}","source":"{source}"}}"#,
        root.display()
    );
    estado(root, home)
        .args(["hook", "claude", "session-start"])
        .write_stdin(stdin)
        .assert()
        .success();
}

#[test]
fn session_start_clear_stops_the_registered_waiter_but_compact_does_not() {
    let (_d, root, home) = wait_project();
    let mut w = spawn_wait(&root, &home);
    registered_waiter(&root, test_agent_pid());
    clear_hook(&root, &home, "compact");
    assert!(finished(&mut w, 1).is_none(), "compact leaves the waiter");
    clear_hook(&root, &home, "clear");
    assert!(gone_within(w.0.id(), 5), "clear stops the waiter");
    assert!(
        !root
            .join(".estado/wait")
            .join(test_agent_pid().to_string())
            .exists()
    );
}

fn orphan_case(kill_agent: bool) {
    let (_d, root, home) = wait_project();
    let pidfile = root.join("wrapper.pid");
    let agent = spawn_session(&root, &home, &pidfile);
    let waiter = registered_waiter(&root, agent.0.id());
    let wrapper: u32 = fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Claude dies (the wrapper outlives it) or the wrapper dies: either way the
    // waiter must notice within a few polls and must not take a later recall.
    kill9(if kill_agent { agent.0.id() } else { wrapper });
    let gone = gone_within(waiter, 4);
    if !gone {
        kill9(waiter);
        kill9(wrapper);
    }
    assert!(gone, "the orphaned waiter must exit");
    ok(&root, &home, &["recall", "Q1"]);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        !log(&root).iter().any(|l| l.contains("QUESTION_DELIVERED")),
        "an orphan must not swallow the recall"
    );
    kill9(wrapper);
}

#[test]
fn waiter_exits_when_its_parent_wrapper_dies() {
    orphan_case(false);
}

#[test]
fn waiter_exits_when_the_agent_above_the_wrapper_dies() {
    orphan_case(true);
}

#[test]
fn recent_flag_takes_a_count() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "a"]);
    // Off a terminal the viewer prints the status; the flag is accepted either way.
    for n in ["0", "3"] {
        estado(&root, &home)
            .args(["--recent", n])
            .assert()
            .success()
            .stdout(predicates::str::contains("1 \"a\""));
    }
    estado(&root, &home)
        .args(["--recent", "lots"])
        .assert()
        .code(2);
}

#[test]
fn start_and_progress_accept_expect_duration() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "Backtest sweep"]);
    ok(&root, &home, &["start", "1", "--expect", "15m"]);
    assert!(log(&root).iter().any(|l| l.contains("TASK_EXPECT 1 900s")));
    estado(&root, &home)
        .arg("status")
        .assert()
        .success()
        .stdout(predicates::str::contains("~15m"));

    ok(
        &root,
        &home,
        &["progress", "1", "40", "halfway", "--expect", "1h30m"],
    );
    assert!(log(&root).iter().any(|l| l.contains("TASK_EXPECT 1 5400s")));
    estado(&root, &home)
        .arg("status")
        .assert()
        .success()
        .stdout(predicates::str::contains("~1h 30m"));

    estado(&root, &home)
        .args(["start", "1", "--expect", "bogus"])
        .assert()
        .code(2);
}

#[test]
fn body_flag_works_on_add_done_fail_ask_and_decide() {
    let (_d, root, home) = project();
    let id = ok(
        &root,
        &home,
        &[
            "add",
            "Short title",
            "--body",
            "Long newcomer explanation.\nWith two lines.",
        ],
    );
    assert_eq!(id, "1");
    let sub = ok(
        &root,
        &home,
        &["add", "1", "Subtask", "--body", "Subtask background."],
    );
    assert_eq!(sub, "1.1");
    ok(&root, &home, &["start", "1"]);
    ok(&root, &home, &["start", "1.1"]);
    ok(
        &root,
        &home,
        &["done", "1.1", "--body", "Done without short msg."],
    );
    let q = ok(
        &root,
        &home,
        &[
            "ask",
            "1",
            "Short question?",
            "--body",
            "Background for someone unfamiliar with the issue.",
        ],
    );
    assert_eq!(q, "Q1");
    let d = ok(
        &root,
        &home,
        &[
            "decide",
            "Q1",
            "1",
            "Short decision",
            "--body",
            "Full reasoning and tradeoffs.\nLine 2.",
            "--alt",
            "other: slower",
        ],
    );
    assert_eq!(d, "D1");
    ok(
        &root,
        &home,
        &["done", "1", "wrapped up", "--body", "Verified end to end."],
    );

    let lines = log(&root);
    assert!(lines.iter().any(|l| l.contains("TASK_DESCRIBED 1")));
    assert!(lines.iter().any(|l| l.contains("QUESTION_WHY Q1")));
    assert!(lines.iter().any(|l| l.contains("DECISION_BODY D1")));
    assert!(lines.iter().any(|l| l.contains("TASK_CONTEXT 1")));

    // Handoff includes the decision body too.
    estado(&root, &home)
        .arg("handoff")
        .assert()
        .success()
        .stdout(predicates::str::contains("Full reasoning and tradeoffs."));
}
