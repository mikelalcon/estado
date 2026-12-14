mod common;
use common::*;

fn run(root: &std::path::Path, home: &std::path::Path, a: &[&str]) -> assert_cmd::assert::Assert {
    estado(root, home).args(a).assert()
}

#[test]
fn ask_writes_pick_options_and_why_with_the_question() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "Saves"]);
    let q = ok(
        &root,
        &home,
        &[
            "ask",
            "1",
            "Keep old saves?",
            "--pick",
            "migrate on load",
            "--sure",
            "90%",
            "--option",
            "migrate on load",
            "--option",
            "- drop them",
            "--why",
            "format v2 changes chunk headers",
            "--priority",
            "p1",
        ],
    );
    assert_eq!(q, "Q1");
    assert_eq!(
        log(&root)[2..],
        [
            format!("{T} OPEN_QUESTION Q1 1 \"Keep old saves?\""),
            format!("{T} QUESTION_PICK Q1 90% \"migrate on load\""),
            format!("{T} QUESTION_OPTION Q1 \"migrate on load\""),
            format!("{T} QUESTION_OPTION Q1 \"- drop them\""),
            format!("{T} QUESTION_WHY Q1 \"format v2 changes chunk headers\""),
            format!("{T} QUESTION_PRIORITY Q1 P1"),
        ]
    );
    // A plain ask still works, and text starting with `-` goes after `--`.
    assert_eq!(ok(&root, &home, &["ask", "Anything else?"]), "Q2");
    assert_eq!(
        ok(&root, &home, &["ask", "1", "--why", "w", "--", "-x or -y?"]),
        "Q3"
    );
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} QUESTION_WHY Q3 \"w\"")
    );
    assert!(log(&root).contains(&format!("{T} OPEN_QUESTION Q3 1 \"-x or -y?\"")));
}

#[test]
fn bad_pick_sure_or_options_exit_2_and_write_nothing() {
    let (_d, root, home) = project();
    let n = log(&root).len();
    run(&root, &home, &["ask", "q?", "--pick", "x"]).code(2);
    run(&root, &home, &["ask", "q?", "--sure", "80"]).code(2);
    run(&root, &home, &["ask", "q?", "--pick", "x", "--sure", "101"]).code(2);
    run(
        &root,
        &home,
        &["ask", "q?", "--pick", "x", "--sure", "lots"],
    )
    .code(2);
    run(&root, &home, &["ask", "q?", "--priority", "P4"]).code(2);
    let mut ten = vec!["ask", "q?"];
    for _ in 0..10 {
        ten.extend(["--option", "o"]);
    }
    run(&root, &home, &ten)
        .code(2)
        .stderr(predicates::str::contains("at most 9 options"));
    run(
        &root,
        &home,
        &["ask", "q?", "--pick", &"x".repeat(201), "--sure", "5"],
    )
    .code(2)
    .stderr(predicates::str::contains("200"));
    assert_eq!(log(&root).len(), n);
}

#[test]
fn status_and_handoff_show_the_pick() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "Saves"]);
    ok(
        &root,
        &home,
        &[
            "ask",
            "1",
            "Keep old saves?",
            "--pick",
            "migrate",
            "--sure",
            "90",
            "--option",
            "migrate",
            "--option",
            "drop",
            "--why",
            "v2 headers",
            "--priority",
            "2",
        ],
    );
    ok(&root, &home, &["ask", "Blocker?", "--priority", "P0"]);
    let s = ok(&root, &home, &["status"]);
    assert!(
        s.contains("OPEN_QUESTION Q1 P2 \"Keep old saves?\" task 1 PICK \"migrate\" 90%"),
        "{s}"
    );
    let at = |n: &str| s.find(n).unwrap();
    assert!(at("Q2 P0") < at("Q1 P2"), "most urgent first: {s}");
    let h = ok(&root, &home, &["handoff"]);
    assert!(
        h.contains(
            "- Q1 \"Keep old saves?\" (OPEN, P2, blocks task 1); pick \"migrate\", 90% sure"
        ),
        "{h}"
    );
    assert!(h.contains("options: 1 \"migrate\", 2 \"drop\""), "{h}");
    assert!(h.contains("why: \"v2 headers\""), "{h}");
}

#[test]
fn import_accepts_question_details_for_open_questions_only() {
    let (_d, root, home) = project();
    std::fs::write(
        root.join(".estado/b.txt"),
        "# estado log v1\n2026-12-01T09:00:00+00:00 OPEN_QUESTION Q1 \"q?\"\nQUESTION_PICK Q1 70% \"a\"\nQUESTION_OPTION Q1 \"a\"\nQUESTION_WHY Q1 \"because\"\nQUESTION_PICK Q1 75% \"b\"\n",
    )
    .unwrap();
    run(&root, &home, &["import", ".estado/b.txt"]).success();
    let b = estado::store::Store::new(root.clone()).board().unwrap();
    let q = &b.current().questions[&estado::ids::QId(1)];
    assert_eq!(q.pick, Some((75, "b".to_string())), "the latest pick wins");
    assert_eq!(q.options, ["a"]);
    assert_eq!(q.why.as_deref(), Some("because"));
    std::fs::write(root.join(".estado/c.txt"), "QUESTION_PICK Q9 50% \"x\"\n").unwrap();
    run(&root, &home, &["import", ".estado/c.txt"]).code(2);
}

#[test]
fn recall_passes_the_users_reply_and_the_agent_is_told_to_confirm() {
    let (_d, root, home) = project();
    let a = [
        "ask",
        "Keep old saves?",
        "--pick",
        "migrate",
        "--sure",
        "90",
        "--option",
        "migrate",
        "--option",
        "drop",
    ];
    ok(&root, &home, &a);
    ok(&root, &home, &["ask", "No pick?"]);
    assert_eq!(ok(&root, &home, &["recall", "Q1", "accept"]), "Q1 RECALLED");
    let last = || log(&root).last().unwrap().clone();
    assert_eq!(
        last(),
        format!("{T} QUESTION_RECALLED Q1 accept \"migrate\"")
    );
    // The same reply again writes nothing; a different one replaces it.
    let n = log(&root).len();
    ok(&root, &home, &["recall", "Q1", "accept"]);
    assert_eq!(log(&root).len(), n);
    ok(&root, &home, &["recall", "Q1", "option", "2"]);
    assert_eq!(
        last(),
        format!("{T} QUESTION_RECALLED Q1 option \"2. drop\"")
    );
    let s = ok(&root, &home, &["status"]);
    assert!(s.contains("RECALLED option \"2. drop\""), "{s}");
    run(&root, &home, &["recall", "Q1", "option", "3"]).code(2);
    run(&root, &home, &["recall", "Q2", "accept"])
        .code(2)
        .stderr(predicates::str::contains("no pick"));
    let prompt = || {
        let stdin = format!(r#"{{"session_id":"s1","cwd":"{}"}}"#, root.display());
        let o = estado(&root, &home)
            .args(["hook", "claude", "prompt"])
            .write_stdin(stdin)
            .output()
            .unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    let out = prompt();
    assert!(
        out.contains("the user chose option 2. drop for Q1")
            && out.contains("Record it right away with estado answer Q1"),
        "{out}"
    );
    ok(&root, &home, &["recall", "Q1", "reject"]);
    let out = prompt();
    assert!(
        out.contains("rejected your pick for Q1") && out.contains("what they want instead"),
        "{out}"
    );
}

#[test]
fn the_longest_option_can_still_be_chosen_and_stray_numbers_are_refused() {
    let (_d, root, home) = project();
    let long = "x".repeat(200);
    ok(
        &root,
        &home,
        &[
            "ask", "Which?", "--option", &long, "--pick", "y", "--sure", "50",
        ],
    );
    ok(&root, &home, &["recall", "Q1", "option", "1"]);
    assert!(
        log(&root)
            .last()
            .unwrap()
            .contains(&format!("option \"1. {long}\""))
    );
    run(&root, &home, &["recall", "Q1", "accept", "7"])
        .code(2)
        .stderr(predicates::str::contains("only with option"));
    ok(&root, &home, &["ask", "No options?"]);
    run(&root, &home, &["recall", "Q2", "option", "1"])
        .code(2)
        .stderr(predicates::str::contains("Q2 has no options"));
}

#[test]
fn pick_updates_confidence_and_recommendation_with_history() {
    let (_d, root, home) = project();
    ok(
        &root,
        &home,
        &[
            "ask",
            "Which store?",
            "--pick",
            "sqlite",
            "--sure",
            "70",
            "--option",
            "sqlite",
            "--option",
            "postgres",
        ],
    );
    ok(&root, &home, &["ask", "No initial pick?"]);

    // Updating only --sure preserves the existing pick text.
    assert_eq!(
        ok(&root, &home, &["pick", "Q1", "--sure", "90%"]),
        "Q1 PICK 90%"
    );
    let b = estado::store::Store::new(root.clone()).board().unwrap();
    let q1 = &b.current().questions[&estado::ids::QId(1)];
    assert_eq!(q1.pick, Some((90, "sqlite".to_string())));
    assert_eq!(q1.pick_history.len(), 2);

    // Repeating the same pick and certainty is a no-op (no duplicate log line).
    let before = log(&root).len();
    assert_eq!(
        ok(&root, &home, &["pick", "Q1", "--sure", "90"]),
        "Q1 PICK 90%"
    );
    assert_eq!(log(&root).len(), before);

    // Revising both pick text and confidence (positional form).
    assert_eq!(
        ok(&root, &home, &["pick", "Q1", "postgres", "--sure", "85"]),
        "Q1 PICK 85%"
    );
    // Revising pick text only keeps existing certainty (flag form).
    assert_eq!(
        ok(&root, &home, &["pick", "Q1", "--pick", "postgres + wal"]),
        "Q1 PICK 85%"
    );

    let b = estado::store::Store::new(root.clone()).board().unwrap();
    let q1 = &b.current().questions[&estado::ids::QId(1)];
    assert_eq!(q1.pick, Some((85, "postgres + wal".to_string())));
    assert_eq!(q1.pick_history.len(), 4);
    assert_eq!(q1.pick_history[0].1, 70);
    assert_eq!(q1.pick_history[1].1, 90);
    assert_eq!(q1.pick_history[2].1, 85);
    assert_eq!(q1.pick_history[2].2, "postgres");
    assert_eq!(q1.pick_history[3].2, "postgres + wal");

    // Setting a pick for the first time on Q2 requires both text and --sure.
    run(&root, &home, &["pick", "Q2"])
        .code(2)
        .stderr(predicates::str::contains("provide a new pick"));
    run(&root, &home, &["pick", "Q2", "--sure", "60"])
        .code(2)
        .stderr(predicates::str::contains("no pick yet"));
    run(&root, &home, &["pick", "Q2", "option A"])
        .code(2)
        .stderr(predicates::str::contains("no confidence yet"));
    assert_eq!(
        ok(&root, &home, &["pick", "Q2", "option A", "--sure", "65"]),
        "Q2 PICK 65%"
    );

    // Closed questions cannot have their pick updated.
    ok(&root, &home, &["answer", "Q1", "postgres + wal"]);
    run(&root, &home, &["pick", "Q1", "--sure", "99"])
        .code(2)
        .stderr(predicates::str::contains("ANSWERED"));

    // Messaging an open question tells the agent it can reevaluate with `estado pick`.
    ok(
        &root,
        &home,
        &["message", "--on", "Q2", "Yes, option A fits"],
    );
    let stdin = format!(r#"{{"session_id":"s1","cwd":"{}"}}"#, root.display());
    let o = estado(&root, &home)
        .args(["hook", "claude", "prompt"])
        .write_stdin(stdin)
        .output()
        .unwrap();
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(out.contains("estado pick Q2"), "{out}");
}
