mod common;
use common::*;

fn run(root: &std::path::Path, home: &std::path::Path, a: &[&str]) -> assert_cmd::assert::Assert {
    estado(root, home).args(a).assert()
}

#[test]
fn add_with_priority_and_change_with_priority_command() {
    let (_d, root, home) = project();
    assert_eq!(
        ok(&root, &home, &["add", "Build cache", "--priority", "P1"]),
        "1"
    );
    assert_eq!(
        ok(
            &root,
            &home,
            &["add", "1", "Key schema", "--priority", "p0"]
        ),
        "1.1"
    );
    assert_eq!(
        ok(&root, &home, &["priority", "1.1", "P2"]),
        "1.1 PRIORITY P2"
    );
    // Same priority again writes nothing.
    assert_eq!(
        ok(&root, &home, &["priority", "1.1", "P2"]),
        "1.1 PRIORITY P2"
    );

    assert_eq!(
        log(&root)[1..],
        [
            format!("{T} NEW_TASK 1 \"Build cache\""),
            format!("{T} TASK_PRIORITY 1 P1"),
            format!("{T} NEW_SUBTASK 1.1 \"Key schema\""),
            format!("{T} SUBTASK_PRIORITY 1.1 P0"),
            format!("{T} SUBTASK_PRIORITY 1.1 P2"),
        ]
    );
}

#[test]
fn bad_priority_or_unknown_task_exits_2() {
    let (_d, root, home) = project();
    let n = log(&root).len();
    run(&root, &home, &["add", "t", "--priority", "P9"]).code(2);
    run(&root, &home, &["priority", "99", "P0"]).code(2);
    assert_eq!(log(&root).len(), n);
}

#[test]
fn status_and_handoff_show_priority_and_next_sorts_by_priority() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "Low task", "--priority", "P3"]);
    ok(&root, &home, &["add", "Urgent task", "--priority", "P0"]);
    ok(&root, &home, &["add", "High active", "--priority", "P1"]);
    ok(&root, &home, &["start", "3"]);

    let s = ok(&root, &home, &["status"]);
    assert!(s.contains("IN_PROGRESS 3 P1 \"High active\""), "{s}");
    // NEXT should put P0 task 2 ahead of P3 task 1.
    let next = s
        .lines()
        .find(|l| l.starts_with("NEXT "))
        .expect("NEXT line");
    let p0_pos = next.find("2 P0 \"Urgent task\"").expect("task 2 P0");
    let p3_pos = next.find("1 P3 \"Low task\"").expect("task 1 P3");
    assert!(p0_pos < p3_pos, "P0 must precede P3 in NEXT: {next}");

    let h = ok(&root, &home, &["handoff"]);
    assert!(h.contains("### 2 \"Urgent task\" [P0] - DEFINED"), "{h}");
    assert!(
        h.contains("### 3 \"High active\" [P1] - IN_PROGRESS"),
        "{h}"
    );
}

#[test]
fn import_accepts_and_checks_task_priority() {
    let (_d, root, home) = project();
    std::fs::write(
        root.join(".estado/b.txt"),
        "# estado log v1\n\
2026-12-01T09:00:00+00:00 NEW_TASK 1 \"alpha\"\n\
2026-12-01T09:01:00+00:00 TASK_PRIORITY 1 P0\n",
    )
    .unwrap();
    run(&root, &home, &["import", ".estado/b.txt"]).success();
    let b = estado::store::Store::new(root.clone()).board().unwrap();
    assert_eq!(
        b.current().task("1".parse().unwrap()).unwrap().priority,
        Some(0)
    );

    std::fs::write(
        root.join(".estado/c.txt"),
        "2026-12-01T09:02:00+00:00 TASK_PRIORITY 99 P1\n",
    )
    .unwrap();
    run(&root, &home, &["import", ".estado/c.txt"]).code(2);
}
