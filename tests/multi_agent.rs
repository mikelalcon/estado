//! End-to-end multi-agent collaboration tests:
//! - `<tool>-<animal>` identity & distinct color allocation
//! - Zero-ceremony solo mode + automatic multi-agent activation
//! - Atomic task claims on `start`, hard-fail (exit 2) on conflict, `--force` takeover + inbox notice
//! - Resource lock conflicts (exit 2), `--force` takeover + inbox notice, and unlock
//! - Task delegation (`offer` / `accept`) with per-agent inbox routing
//! - Single master role: graceful transfer + quota-recovery `--take` with demotion notice
//! - Per-agent `estado wait --agent <handle> --timeout` watching `.estado/inbox/<handle>`

mod common;

use common::{estado, ok};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn run(root: &Path, home: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    estado(root, home).args(args).assert()
}

fn project() -> (TempDir, PathBuf, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let root = base.join("proj");
    let home = base.join("home");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    ok(&root, &home, &["init"]);
    (d, root, home)
}

#[test]
fn multi_agent_claims_locks_offers_master_and_per_agent_inbox() {
    let (_d, root, home) = project();

    // 1. First agent joins -> auto-assigned <tool>-<animal> handle, color, and master role.
    let j1 = ok(
        &root,
        &home,
        &["join", "antigravity", "--session", "s-agy-1"],
    );
    let agy = j1.split_whitespace().next().unwrap().to_string();
    assert!(agy.starts_with("agy-"), "{j1}");
    assert!(j1.contains("master"), "{j1}");

    // Solo mode: `estado start` auto-claims with zero extra flags.
    ok(&root, &home, &["add", "Build multi-agent"]);
    ok(&root, &home, &["add", "1", "Core events"]);
    ok(&root, &home, &["add", "1", "Codex hooks"]);
    let st = ok(&root, &home, &["start", "1.1"]);
    assert!(st.contains("1.1 IN_PROGRESS"), "{st}");
    let board = estado::store::Store::new(root.clone()).board().unwrap();
    assert_eq!(
        board
            .current()
            .task("1.1".parse().unwrap())
            .unwrap()
            .owner
            .as_deref(),
        Some(agy.as_str())
    );
    assert!(!board.is_multi_agent());

    // 2. Second agent (Codex, pull mode) joins -> distinct animal handle & color, worker role.
    let j2 = ok(&root, &home, &["join", "codex", "--session", "s-codex-1"]);
    let codex = j2.split_whitespace().next().unwrap().to_string();
    assert!(codex.starts_with("codex-"), "{j2}");
    assert!(j2.contains("worker"), "{j2}");
    assert_ne!(agy, codex);

    let board = estado::store::Store::new(root.clone()).board().unwrap();
    assert!(board.is_multi_agent());
    assert_ne!(board.agents[&agy].color, board.agents[&codex].color);
    assert_eq!(
        board.agents[&codex].mode,
        estado::agents::DeliveryMode::Pull
    );

    // 3. Conflict: codex tries to start 1.1 (claimed by agy) -> hard fail exit 2 with self-guiding hint.
    run(&root, &home, &["--as", &codex, "start", "1.1"])
        .code(2)
        .stderr(predicates::str::contains(format!("claimed by @{agy}")))
        .stderr(predicates::str::contains("--force"));

    // `--force` reassigns ownership (never kills processes) and drops notice in agy's inbox.
    let forced = ok(&root, &home, &["--as", &codex, "start", "1.1", "--force"]);
    assert!(forced.contains(&format!("@{codex}")), "{forced}");
    assert!(estado::inbox::has_pending(&root, Some(&agy)));
    assert!(!estado::inbox::has_pending(&root, Some(&codex)));

    let agy_inbox = ok(&root, &home, &["--as", &agy, "inbox"]);
    assert!(
        agy_inbox.contains("Took over claim on task 1.1"),
        "{agy_inbox}"
    );
    assert!(!estado::inbox::has_pending(&root, Some(&agy)));

    // 4. Resource locks: lock conflict hard-fails (exit 2), --force notifies previous holder.
    ok(
        &root,
        &home,
        &["--as", &codex, "lock", "cargo-build", "running tests"],
    );
    run(&root, &home, &["--as", &agy, "lock", "cargo-build"])
        .code(2)
        .stderr(predicates::str::contains(format!("locked by @{codex}")));
    ok(
        &root,
        &home,
        &["--as", &agy, "lock", "cargo-build", "--force"],
    );
    let codex_inbox = ok(&root, &home, &["--as", &codex, "inbox"]);
    assert!(
        codex_inbox.contains("Took over lock on \"cargo-build\""),
        "{codex_inbox}"
    );
    ok(&root, &home, &["--as", &agy, "unlock", "cargo-build"]);

    // 5. Delegation: agy offers 1.2 to @codex shorthand -> pull-agent hint + codex inbox wake -> accept notifies agy.
    let offer_out = ok(
        &root,
        &home,
        &["--as", &agy, "offer", "1.2", "@codex", "wire PostToolUse"],
    );
    assert!(
        offer_out.contains(&format!("1.2 OFFERED -> @{codex}")),
        "{offer_out}"
    );
    assert!(offer_out.contains("pull agent"), "{offer_out}");
    assert!(estado::inbox::has_pending(&root, Some(&codex)));

    let codex_inbox = ok(&root, &home, &["--as", &codex, "inbox"]);
    assert!(codex_inbox.contains("Offered task 1.2"), "{codex_inbox}");
    assert!(codex_inbox.contains("OFFER task 1.2"), "{codex_inbox}");

    let acc = ok(&root, &home, &["--as", &codex, "accept", "1.2"]);
    assert!(acc.contains(&format!("1.2 ACCEPTED by @{codex}")), "{acc}");
    let agy_inbox = ok(&root, &home, &["--as", &agy, "inbox"]);
    assert!(agy_inbox.contains("Accepted task 1.2"), "{agy_inbox}");

    // 6. Directed messages: general message routes to master (agy), `@codex` routes to codex.
    ok(
        &root,
        &home,
        &["message", "General note for master", "--from", "phone"],
    );
    ok(
        &root,
        &home,
        &["msg", "@codex", "Check edge cases", "--from", "phone"],
    );
    assert!(estado::inbox::has_pending(&root, Some(&agy)));
    assert!(estado::inbox::has_pending(&root, Some(&codex)));

    // Per-agent `estado wait --agent <codex> --timeout 2` delivers ONLY codex's message and exits immediately.
    let wait_out = ok(&root, &home, &["wait", "--agent", &codex, "--timeout", "2"]);
    assert!(wait_out.contains("Check edge cases"), "{wait_out}");
    assert!(!wait_out.contains("General note for master"), "{wait_out}");
    assert!(!estado::inbox::has_pending(&root, Some(&codex)));
    assert!(estado::inbox::has_pending(&root, Some(&agy)));

    // Timeout when nothing is pending in codex's inbox returns TIMEOUT cleanly.
    let timeout_out = ok(&root, &home, &["wait", "--agent", &codex, "--timeout", "1"]);
    assert_eq!(timeout_out, "TIMEOUT");

    // 7. Master transfer & quota-recovery `--take`:
    // Codex unilaterally takes master (e.g. agy hit quota) -> agy gets demotion notice in its inbox.
    let take_out = ok(
        &root,
        &home,
        &[
            "--as",
            &codex,
            "master",
            "--take",
            "--note",
            "agy hit quota, taking lead",
        ],
    );
    assert!(
        take_out.contains(&format!("MASTER @{codex} (was @{agy})")),
        "{take_out}"
    );
    let agy_inbox = ok(&root, &home, &["--as", &agy, "inbox"]);
    assert!(
        agy_inbox.contains(&format!("Master role transferred to @{codex}")),
        "{agy_inbox}"
    );

    // `agents`, `status`, and `handoff` all surface roster, master, and task claims.
    let agents_out = ok(&root, &home, &["agents"]);
    assert!(
        agents_out.contains(&format!("@{codex} [master]")),
        "{agents_out}"
    );
    assert!(
        agents_out.contains(&format!("@{agy} [worker]")),
        "{agents_out}"
    );

    let status_out = ok(&root, &home, &["status"]);
    assert!(status_out.contains("AGENTS"), "{status_out}");
    assert!(status_out.contains(&format!("@{codex}*")), "{status_out}");

    let handoff_out = ok(&root, &home, &["handoff"]);
    assert!(handoff_out.contains("## Agents & Locks"), "{handoff_out}");
    assert!(
        handoff_out.contains("agy hit quota, taking lead"),
        "{handoff_out}"
    );

    // Leaving releases claims cleanly and auto-promotes the remaining active agent to master.
    let leave_out = ok(&root, &home, &["--as", &codex, "leave", "--reason", "done"]);
    assert!(leave_out.contains(&format!("@{codex} LEFT")), "{leave_out}");
    let board = estado::store::Store::new(root.clone()).board().unwrap();
    assert!(
        board
            .current()
            .task("1.1".parse().unwrap())
            .unwrap()
            .owner
            .is_none()
    );
    assert_eq!(board.master.as_deref(), Some(agy.as_str()));

    // Once the last active agent leaves, master clears to None.
    ok(&root, &home, &["--as", &agy, "leave", "--reason", "done"]);
    let board = estado::store::Store::new(root.clone()).board().unwrap();
    assert!(board.master.is_none());
}

#[test]
fn owner_guards_msg_attribution_and_scoped_delivery() {
    let (_d, root, home) = project();
    let agy = ok(
        &root,
        &home,
        &[
            "join",
            "antigravity",
            "--handle",
            "agy-fox",
            "--mode",
            "push",
        ],
    );
    assert!(agy.contains("agy-fox"), "{agy}");
    let codex = ok(
        &root,
        &home,
        &["join", "codex", "--handle", "codex-owl", "--mode", "pull"],
    );
    assert!(codex.contains("codex-owl"), "{codex}");

    // Duplicate active handle is rejected.
    estado(&root, &home)
        .args(["join", "claude", "--handle", "agy-fox"])
        .assert()
        .code(2);

    ok(&root, &home, &["add", "Shared task"]);
    ok(&root, &home, &["--as", "agy-fox", "start", "1"]);

    // Non-owner cannot mutate progress, done, or offer without --force.
    estado(&root, &home)
        .args(["--as", "codex-owl", "progress", "1", "50", "hijack"])
        .assert()
        .code(2);
    estado(&root, &home)
        .args(["--as", "codex-owl", "done", "1", "hijack"])
        .assert()
        .code(2);
    estado(&root, &home)
        .args(["--as", "codex-owl", "offer", "1", "@agy-fox"])
        .assert()
        .code(2);

    // With --force, non-owner can override (and emits M1 takeover notice to previous owner).
    ok(
        &root,
        &home,
        &[
            "--as",
            "codex-owl",
            "progress",
            "1",
            "50",
            "override",
            "--force",
        ],
    );

    // Human message (no --as) has by=None; agent message (--as) has by=Some(handle).
    ok(&root, &home, &["msg", "@codex-owl", "human note"]);
    ok(
        &root,
        &home,
        &["--as", "agy-fox", "msg", "@codex-owl", "peer note"],
    );
    let board = estado::store::Store::new(root.clone()).board().unwrap();
    let m1 = board.messages.get(&estado::ids::MId(1)).unwrap();
    let m2 = board.messages.get(&estado::ids::MId(2)).unwrap();
    let m3 = board.messages.get(&estado::ids::MId(3)).unwrap();
    assert_eq!(m1.to.as_deref(), Some("agy-fox"));
    assert_eq!(m1.by.as_deref(), Some("codex-owl"));
    assert_eq!(m2.by, None);
    assert_eq!(m2.to.as_deref(), Some("codex-owl"));
    assert_eq!(m3.by.as_deref(), Some("agy-fox"));
    assert_eq!(m3.to.as_deref(), Some("codex-owl"));

    // Unscoped deliver_for(None) must NOT steal explicit @codex-owl messages.
    let store = estado::store::Store::new(root.clone());
    let delivered = estado::recall::deliver_for(&store, None, &estado::clock::now()).unwrap();
    assert!(
        delivered.is_empty(),
        "unscoped delivery stole peer msg: {delivered:?}"
    );
    let codex_inbox = ok(&root, &home, &["--as", "codex-owl", "inbox"]);
    assert!(codex_inbox.contains("human note"), "{codex_inbox}");
    assert!(codex_inbox.contains("peer note"), "{codex_inbox}");
}

#[test]
fn solo_wait_and_unscoped_waiter_report_master_listening_after_idle() {
    use estado::presence::{Presence, listening_for, listening_for_agent, of_board};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, SystemTime};

    // Case 1: Unscoped waiter started BEFORE agent joined still counts as Listening for push master.
    let (_d1, root1, home1) = project();
    let mut w1 = Command::new(assert_cmd::cargo::cargo_bin("estado"))
        .args(["-C", root1.to_str().unwrap(), "wait"])
        .env("HOME", &home1)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !estado::presence::has_unscoped_waiter(&root1) {
        assert!(
            Instant::now() < deadline,
            "unscoped waiter did not register"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    ok(
        &root1,
        &home1,
        &[
            "join",
            "antigravity",
            "--handle",
            "agy-fox",
            "--mode",
            "push",
        ],
    );
    let board1 = estado::store::Store::new(root1.clone()).board().unwrap();
    let future = SystemTime::now() + Duration::from_secs(20 * 60);
    assert_eq!(of_board(&root1, &board1, future), Presence::Listening);
    assert!(listening_for_agent(
        &root1,
        &board1,
        &board1.agents["agy-fox"]
    ));

    // If master transfers to a pull agent, the unscoped push waiter must NOT falsely make pull master Listening.
    ok(
        &root1,
        &home1,
        &["join", "codex", "--handle", "codex-owl", "--mode", "pull"],
    );
    ok(&root1, &home1, &["master", "codex-owl"]);
    let board1_pull = estado::store::Store::new(root1.clone()).board().unwrap();
    assert_eq!(of_board(&root1, &board1_pull, future), Presence::Absent);
    assert!(!listening_for_agent(
        &root1,
        &board1_pull,
        &board1_pull.agents["codex-owl"]
    ));
    let _ = w1.kill();
    let _ = w1.wait();

    // Case 2: Explicit `--agent agy-fox` tags `<pid>-<handle>` directly and sets `listening_for`.
    let (_d2, root2, home2) = project();
    ok(
        &root2,
        &home2,
        &[
            "join",
            "antigravity",
            "--handle",
            "agy-fox",
            "--mode",
            "push",
        ],
    );
    let mut w2 = Command::new(assert_cmd::cargo::cargo_bin("estado"))
        .args(["-C", root2.to_str().unwrap(), "wait", "--agent", "agy-fox"])
        .env("HOME", &home2)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !listening_for(&root2, "agy-fox") {
        assert!(
            Instant::now() < deadline,
            "scoped waiter did not tag agy-fox"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let board2 = estado::store::Store::new(root2.clone()).board().unwrap();
    assert_eq!(of_board(&root2, &board2, future), Presence::Listening);
    let _ = w2.kill();
    let _ = w2.wait();
}
