mod common;
use common::*;

fn run(root: &std::path::Path, home: &std::path::Path, a: &[&str]) -> assert_cmd::assert::Assert {
    estado(root, home).args(a).assert()
}

fn session_start(root: &std::path::Path, home: &std::path::Path, agent: &str) -> String {
    let stdin = format!(r#"{{"session_id":"s-{agent}","cwd":"{}"}}"#, root.display());
    let o = estado(root, home)
        .args(["hook", agent, "session-start"])
        .write_stdin(stdin)
        .output()
        .unwrap();
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn name_shows_folder_by_default_then_set_and_latest_wins() {
    let (_d, root, home) = project();
    assert_eq!(ok(&root, &home, &["name"]), "proj (from folder)");
    assert_eq!(ok(&root, &home, &["name", "- old name"]), "NAME SET");
    assert_eq!(ok(&root, &home, &["name", "PF rewrite"]), "NAME SET");
    // The same text again writes nothing.
    assert_eq!(ok(&root, &home, &["name", "PF rewrite"]), "NAME SET");
    assert_eq!(ok(&root, &home, &["name"]), "PF rewrite (set)");
    assert_eq!(
        log(&root)[1..],
        [
            format!("{T} PROJECT_NAME \"- old name\""),
            format!("{T} PROJECT_NAME \"PF rewrite\""),
        ]
    );
}

#[test]
fn name_over_40_characters_or_blank_or_multiline_exits_2() {
    let (_d, root, home) = project();
    let n = log(&root).len();
    run(&root, &home, &["name", &"é".repeat(41)])
        .code(2)
        .stderr(predicates::str::contains("41 characters, max 40"));
    run(&root, &home, &["name", "  "]).code(2);
    run(&root, &home, &["name", "two\nlines"]).code(2);
    run(&root, &home, &["name", "a\tb"])
        .code(2)
        .stderr(predicates::str::contains("no line breaks or tabs"));
    assert_eq!(log(&root).len(), n);
    // 40 characters, not bytes.
    ok(&root, &home, &["name", &"é".repeat(40)]);
}

#[test]
fn name_trims_spaces_and_deduplicates() {
    let (_d, root, home) = project();
    ok(&root, &home, &["name", "  PF rewrite  "]);
    ok(&root, &home, &["name", "PF rewrite"]);
    assert_eq!(
        log(&root)[1..],
        [format!("{T} PROJECT_NAME \"PF rewrite\"")]
    );
}

#[test]
fn name_survives_clean_and_shows_in_status_handoff_and_hooks() {
    let (_d, root, home) = project();
    assert!(
        ok(&root, &home, &["status"]).starts_with("estado · proj · plan 1"),
        "default status uses folder name"
    );
    assert!(
        ok(&root, &home, &["handoff"]).starts_with("# Handoff: proj\n"),
        "default handoff uses folder name"
    );

    ok(&root, &home, &["name", "PF rewrite"]);
    ok(&root, &home, &["clean", "fresh"]);

    let s = ok(&root, &home, &["status"]);
    assert_eq!(
        s.lines().next(),
        Some("estado · PF rewrite · plan 2 · 0/0 done"),
        "{s}"
    );
    let h = ok(&root, &home, &["handoff"]);
    assert!(h.starts_with("# Handoff: PF rewrite\n"), "{h}");

    for a in ["claude", "codex", "antigravity"] {
        let out = session_start(&root, &home, a);
        assert!(
            out.contains("estado · PF rewrite · plan 2"),
            "{a}: {out}"
        );
    }
}

#[test]
fn registry_and_minus_c_stay_keyed_by_path() {
    let (_d, root, home) = project();
    let other = home.join("somewhere-else");
    std::fs::create_dir_all(&other).unwrap();
    ok(&other, &home, &["-C", root.to_str().unwrap(), "name", "PF rewrite"]);
    assert_eq!(
        ok(&other, &home, &["-C", root.to_str().unwrap(), "name"]),
        "PF rewrite (set)"
    );
    assert_eq!(estado::registry::list(&home), vec![root]);
}

#[test]
fn import_accepts_and_checks_project_name() {
    let (_d, root, home) = project();
    std::fs::write(
        root.join(".estado/b.txt"),
        "# estado log v1\n2026-12-01T09:00:00+00:00 PROJECT_NAME \"PF rewrite\"\n",
    )
    .unwrap();
    run(&root, &home, &["import", ".estado/b.txt"]).success();
    let b = estado::store::Store::new(root.clone()).board().unwrap();
    assert_eq!(b.name.as_deref(), Some("PF rewrite"));

    std::fs::write(
        root.join(".estado/c.txt"),
        format!("PROJECT_NAME \"{}\"\n", "x".repeat(41)),
    )
    .unwrap();
    run(&root, &home, &["import", ".estado/c.txt"]).code(2);
}
