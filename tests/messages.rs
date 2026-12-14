mod common;
use common::*;

fn run(root: &std::path::Path, home: &std::path::Path, a: &[&str]) -> assert_cmd::assert::Assert {
    estado(root, home).args(a).assert()
}

fn hook(root: &std::path::Path, home: &std::path::Path, event: &str, session: &str) -> String {
    let stdin = format!(r#"{{"session_id":"{session}","cwd":"{}"}}"#, root.display());
    let o = estado(root, home)
        .args(["hook", "claude", event])
        .write_stdin(stdin)
        .output()
        .unwrap();
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn message_writes_the_line_and_prints_its_id() {
    let (_d, root, home) = project();
    assert_eq!(
        ok(&root, &home, &["message", "Add a dark theme"]),
        "M1 SENT"
    );
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} MESSAGE M1 \"Add a dark theme\"")
    );
    let m2 = ok(
        &root,
        &home,
        &["message", "--from", "pixel", "--", "-x first"],
    );
    assert_eq!(m2, "M2 SENT");
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} MESSAGE M2 \"-x first\" \"pixel\"")
    );
}

#[test]
fn bad_messages_exit_2_and_write_nothing() {
    let (_d, root, home) = project();
    let n = log(&root).len();
    run(&root, &home, &["message", "  "]).code(2);
    run(&root, &home, &["message", &"x".repeat(16 * 1024 + 1)]).code(2);
    run(&root, &home, &["message", "hi", "--from", "two words"]).code(2);
    assert_eq!(log(&root).len(), n);
}

#[test]
fn status_lists_waiting_messages_until_delivered() {
    let (_d, root, home) = project();
    ok(&root, &home, &["message", "Add a dark theme"]);
    let s = ok(&root, &home, &["status"]);
    assert!(s.contains("MESSAGE M1 \"Add a dark theme\" WAITING"), "{s}");
    hook(&root, &home, "prompt", "s1");
    let s = ok(&root, &home, &["status"]);
    assert!(!s.contains("WAITING"), "{s}");
}

#[test]
fn the_prompt_hook_delivers_once_with_the_right_words() {
    let (_d, root, home) = project();
    ok(&root, &home, &["message", "Add a dark theme"]);
    let out = hook(&root, &home, "prompt", "s1");
    assert!(
        out.contains(
            "The user sent you a message from the estado viewer: \\\"Add a dark theme\\\""
        ) && out.contains("finish what you are doing")
            && out.contains("estado reply M1"),
        "{out}"
    );
    assert!(log(&root).last().unwrap().ends_with("MESSAGE_DELIVERED M1"));
    let again = hook(&root, &home, "prompt", "s1");
    assert!(!again.contains("Add a dark theme"), "{again}");
    ok(
        &root,
        &home,
        &["message", "Fix the build first", "--from", "pixel"],
    );
    let out = hook(&root, &home, "prompt", "s1");
    assert!(
        out.contains("\\\"Fix the build first\\\" (from pixel)"),
        "{out}"
    );
}

#[test]
fn a_message_survives_clean_and_reaches_the_next_session() {
    let (_d, root, home) = project();
    ok(&root, &home, &["message", "Add a dark theme"]);
    ok(&root, &home, &["clean", "fresh start"]);
    let out = hook(&root, &home, "session-start", "s2");
    assert!(out.contains("Add a dark theme"), "{out}");
}

#[test]
fn import_accepts_messages_and_rejects_unknown_deliveries() {
    let (_d, root, home) = project();
    std::fs::write(
        root.join(".estado/b.txt"),
        "# estado log v1\n2026-12-01T09:00:00+00:00 MESSAGE M1 \"x\"\n",
    )
    .unwrap();
    run(&root, &home, &["import", ".estado/b.txt"]).success();
    std::fs::write(root.join(".estado/c.txt"), "MESSAGE_DELIVERED M9\n").unwrap();
    run(&root, &home, &["import", ".estado/c.txt"]).code(2);
}

#[test]
fn old_labelled_lines_still_parse() {
    let (_d, root, home) = project();
    let log_path = root.join(".estado/log");
    let mut text = std::fs::read_to_string(&log_path).unwrap();
    text.push_str(&format!("{T} MESSAGE M1 idea \"from before\"\n"));
    text.push_str(&format!("{T} MESSAGE M2 focus \"also\" \"pixel\"\n"));
    std::fs::write(&log_path, text).unwrap();
    let s = ok(&root, &home, &["status"]);
    assert!(s.contains("MESSAGE M1 \"from before\" WAITING"), "{s}");
    assert!(s.contains("MESSAGE M2 \"also\" from pixel WAITING"), "{s}");
}

#[test]
fn reply_adds_to_the_message() {
    let (_d, root, home) = project();
    ok(&root, &home, &["message", "Is the build green?"]);
    assert_eq!(
        ok(&root, &home, &["reply", "M1", "Yes, all 14 suites pass"]),
        "M1 REPLIED"
    );
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} MESSAGE_REPLY M1 \"Yes, all 14 suites pass\"")
    );
    let b = estado::store::Store::new(root.clone()).board().unwrap();
    let m = &b.messages[&"M1".parse().unwrap()];
    assert_eq!(m.replies.len(), 1);
}

#[test]
fn reply_to_unknown_message_or_blank_exits_2() {
    let (_d, root, home) = project();
    run(&root, &home, &["reply", "M9", "hi"]).code(2);
    ok(&root, &home, &["message", "x"]);
    run(&root, &home, &["reply", "M1", " "]).code(2);
}

#[test]
fn threaded_messages_anchor_to_task_question_and_decision() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "Chunk format"]);
    ok(&root, &home, &["ask", "1", "zstd or lz4?"]);
    ok(&root, &home, &["decide", "Q1", "1", "use zstd"]);

    // Task thread
    assert_eq!(
        ok(&root, &home, &["message", "--on", "1", "Check header size"]),
        "M1 SENT"
    );
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} MESSAGE M1 1 \"Check header size\"")
    );
    let s = ok(&root, &home, &["status"]);
    assert!(
        s.contains("MESSAGE M1 on 1 \"Check header size\" WAITING"),
        "{s}"
    );
    let out = hook(&root, &home, "prompt", "s1");
    assert!(
        out.contains("On task 1 (\\\"Chunk format\\\"), the user wrote (M1)")
            && out.contains("estado reply M1"),
        "{out}"
    );

    // Open question thread
    assert_eq!(
        ok(&root, &home, &["message", "--on", "Q1", "How big is lz4?"]),
        "M2 SENT"
    );
    let out = hook(&root, &home, "prompt", "s1");
    assert!(
        out.contains("On open question Q1 (\\\"zstd or lz4?\\\"), the user wrote (M2)")
            && out.contains("estado answer Q1"),
        "{out}"
    );

    // Answer Q1, then continue the thread on answered Q1!
    ok(&root, &home, &["answer", "Q1", "zstd"]);
    assert_eq!(
        ok(
            &root,
            &home,
            &["message", "--on", "Q1", "Make level configurable?"]
        ),
        "M3 SENT"
    );
    let out = hook(&root, &home, "prompt", "s1");
    assert!(
        out.contains("On question Q1 (\\\"zstd or lz4?\\\", answered \\\"zstd\\\"), the user followed up (M3)")
            && out.contains("estado reply M3"),
        "{out}"
    );

    // Decision thread
    assert_eq!(
        ok(
            &root,
            &home,
            &["message", "--on", "D1", "Any migration impact?"]
        ),
        "M4 SENT"
    );
    let out = hook(&root, &home, "prompt", "s1");
    assert!(
        out.contains("On decision D1 (\\\"use zstd\\\"), the user wrote (M4)")
            && out.contains("estado reply M4"),
        "{out}"
    );

    // Unknown entity target exits 2 and writes nothing.
    let n = log(&root).len();
    run(&root, &home, &["message", "--on", "99", "hi"]).code(2);
    run(&root, &home, &["message", "--on", "Q9", "hi"]).code(2);
    run(&root, &home, &["message", "--on", "D9", "hi"]).code(2);
    assert_eq!(log(&root).len(), n);
}
