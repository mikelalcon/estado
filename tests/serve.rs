//! `estado serve`: pairing, the HTTPS API, live events, replies and messages.

mod common;
use common::*;
use std::path::Path;

fn serve(home: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    estado(home, home).arg("serve").args(args).assert()
}

fn stdout(a: assert_cmd::assert::Assert) -> String {
    String::from_utf8(a.get_output().stdout.clone()).unwrap()
}

#[test]
fn pair_prints_a_qr_and_the_url() {
    let (_d, _root, home) = project();
    let out = stdout(serve(&home, &["pair", "pixel", "--addr", "192.168.1.20"]).success());
    let url = out
        .lines()
        .find(|l| l.starts_with("estado://pair?"))
        .unwrap_or_else(|| panic!("no pair URL in:\n{out}"));
    assert!(url.contains("addr=192.168.1.20:37823"), "{url}");
    let token = url
        .split("token=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    assert_eq!(token.len(), 48);
    let fp = url.split("fp=").nth(1).unwrap().split('&').next().unwrap();
    let local: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".estado/server/local")).unwrap())
            .unwrap();
    assert_eq!(local["fingerprint"], fp);
    assert!(out.contains('█') || out.contains('▀'), "no QR code:\n{out}");
    // Pairing the same name again shows the same token.
    let again = stdout(serve(&home, &["pair", "pixel", "--addr", "192.168.1.20"]).success());
    assert!(again.contains(&format!("token={token}")), "{again}");
}

#[test]
fn clients_lists_and_revoke_removes() {
    let (_d, _root, home) = project();
    serve(&home, &["pair", "pixel", "--addr", "10.0.0.2"]).success();
    serve(&home, &["pair", "laptop", "--addr", "10.0.0.2"]).success();
    let list = stdout(serve(&home, &["clients"]).success());
    assert!(list.contains("pixel") && list.contains("laptop"), "{list}");
    assert_eq!(
        stdout(serve(&home, &["revoke", "pixel"]).success()).trim(),
        "pixel REVOKED"
    );
    let list = stdout(serve(&home, &["clients"]).success());
    assert!(!list.contains("pixel") && list.contains("laptop"), "{list}");
    serve(&home, &["revoke", "pixel"]).code(2);
    serve(&home, &["pair", "local"]).code(2);
    serve(&home, &["pair", "a b"]).code(2);
}

#[test]
fn server_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, _root, home) = project();
    serve(&home, &["pair", "pixel", "--addr", "10.0.0.2"]).success();
    let dir = home.join(".estado/server");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        assert_eq!(mode(&p), 0o600, "{}", p.display());
    }
}

/// A running `estado serve --listen 127.0.0.1:0`, stopped on drop (and when this test
/// process dies: it stops when its stdin closes).
struct Server {
    child: std::process::Child,
    _stdin: std::process::ChildStdin,
    port: u16,
    home: std::path::PathBuf,
}

impl Server {
    fn start(home: &Path) -> Server {
        Server::start_env(home, &[])
    }

    /// With extra environment, e.g. a short request deadline.
    fn start_env(home: &Path, env: &[(&str, &str)]) -> Server {
        Server::start_exe(home, &assert_cmd::cargo::cargo_bin("estado"), env)
    }

    fn start_exe(home: &Path, exe: &Path, env: &[(&str, &str)]) -> Server {
        use std::io::BufRead;
        use std::process::Stdio;
        let mut child = std::process::Command::new(exe)
            .args(["serve", "--listen", "127.0.0.1:0", "--stop-on-eof"])
            .envs(env.iter().copied())
            .env("HOME", home)
            .env("TZ", "UTC")
            .env("ESTADO_NOW", "2026-12-10T15:12:03Z")
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut first = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut first)
            .unwrap();
        let port = first
            .split("https://127.0.0.1:")
            .nth(1)
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("no port in {first:?}"));
        Server {
            child,
            _stdin: stdin,
            port,
            home: home.to_path_buf(),
        }
    }

    fn local(&self) -> estado::server::client::Client {
        estado::server::client::Client::local(&self.home).unwrap()
    }

    fn with_token(&self, token: &str) -> estado::server::client::Client {
        let fp = estado::server::creds::ensure(&self.home)
            .unwrap()
            .fingerprint;
        estado::server::client::Client::new(&format!("127.0.0.1:{}", self.port), &fp, token)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn projects_lists_registered_projects() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "First task"]);
    ok(&root, &home, &["ask", "Keep old saves?"]);
    let s = Server::start(&home);
    let (code, body) = s.local().get("/v1/projects").unwrap();
    assert_eq!(code, 200, "{body}");
    let p = &body["projects"][0];
    assert_eq!(p["name"], "proj");
    assert_eq!(p["path"], root.display().to_string());
    assert_eq!(p["total"], 1);
    assert_eq!(p["open_questions"], 1);
    assert_eq!(p["questions"][0]["text"], "Keep old saves?");
    assert_eq!(p["presence"], "none");
    assert_eq!(p["missing"], false);
    assert_eq!(p["id"].as_str().unwrap().len(), 16);
    assert_eq!(p["id"], estado::server::api::project_id(&root));
}

#[test]
fn no_or_bad_token_is_401_and_a_paired_token_works() {
    let (_d, _root, home) = project();
    let s = Server::start(&home);
    let (code, _) = s.with_token("").get("/v1/projects").unwrap();
    assert_eq!(code, 401);
    let (code, _) = s.with_token(&"a".repeat(48)).get("/v1/projects").unwrap();
    assert_eq!(code, 401);
    serve(&home, &["pair", "pixel", "--addr", "10.0.0.2"]).success();
    let token = estado::server::creds::clients(&home)[0].token.clone();
    let (code, _) = s.with_token(&token).get("/v1/projects").unwrap();
    assert_eq!(code, 200);
    serve(&home, &["revoke", "pixel"]).success();
    let (code, _) = s.with_token(&token).get("/v1/projects").unwrap();
    assert_eq!(code, 401);
}

#[test]
fn a_wrong_fingerprint_is_refused() {
    let (_d, _root, home) = project();
    let s = Server::start(&home);
    let c = estado::server::client::Client::new(
        &format!("127.0.0.1:{}", s.port),
        &"0".repeat(64),
        "whatever",
    );
    let e = c.get("/v1/projects").unwrap_err();
    assert!(e.contains("fingerprint"), "{e}");
}

#[test]
fn unknown_route_is_404_and_wrong_method_405() {
    let (_d, _root, home) = project();
    let s = Server::start(&home);
    assert_eq!(s.local().get("/v1/nope").unwrap().0, 404);
    assert_eq!(
        s.local()
            .get("/v1/projects/0123456789abcdef/view")
            .unwrap()
            .0,
        404
    );
    let (code, body) = s
        .local()
        .post("/v1/projects", &serde_json::json!({}))
        .unwrap();
    assert_eq!(code, 405, "{body}");
}

#[test]
fn the_local_file_has_the_address() {
    let (_d, _root, home) = project();
    let s = Server::start(&home);
    let local: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".estado/server/local")).unwrap())
            .unwrap();
    assert_eq!(local["addr"], format!("127.0.0.1:{}", s.port));
}

fn id(root: &Path) -> String {
    estado::server::api::project_id(root)
}

#[test]
fn log_from_n_returns_the_rest() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "One"]);
    ok(&root, &home, &["add", "Two"]);
    let s = Server::start(&home);
    let all = log(&root);
    let (code, body) = s
        .local()
        .get(&format!("/v1/projects/{}/log", id(&root)))
        .unwrap();
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["from"], 0);
    assert_eq!(body["next"], all.len());
    assert_eq!(body["lines"].as_array().unwrap().len(), all.len());
    let size = std::fs::metadata(root.join(".estado/log")).unwrap().len();
    assert_eq!(body["size"], size);
    let (_, body) = s
        .local()
        .get(&format!(
            "/v1/projects/{}/log?from={}",
            id(&root),
            all.len() - 1
        ))
        .unwrap();
    assert_eq!(body["lines"], serde_json::json!([all.last().unwrap()]));
    let (code, _) = s
        .local()
        .get(&format!("/v1/projects/{}/log?from=x", id(&root)))
        .unwrap();
    assert_eq!(code, 400);
}

#[test]
fn view_of_a_project() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "World saving"]);
    ok(&root, &home, &["start", "1"]);
    ok(&root, &home, &["add", "1", "Chunk format"]);
    ok(
        &root,
        &home,
        &[
            "ask",
            "1",
            "Keep old saves?",
            "--pick",
            "yes",
            "--sure",
            "70",
            "--option",
            "yes",
            "--option",
            "no",
            "--priority",
            "P1",
        ],
    );
    ok(
        &root,
        &home,
        &["decide", "Use zstd", "--alt", "lz4: bigger files"],
    );
    ok(&root, &home, &["message", "Add a dark theme"]);
    let s = Server::start(&home);
    let (code, v) = s
        .local()
        .get(&format!("/v1/projects/{}/view", id(&root)))
        .unwrap();
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["name"], "proj");
    assert_eq!(v["presence"], "none");
    assert_eq!(v["tasks"][0]["id"], "1");
    assert_eq!(v["tasks"][0]["status"], "in_progress");
    assert_eq!(v["tasks"][1]["id"], "1.1");
    assert_eq!(v["tasks"][1]["parent"], "1");
    let q = &v["questions"][0];
    assert_eq!(q["q"], "Q1");
    assert_eq!(q["task"], "1");
    assert_eq!(q["pick"], "yes");
    assert_eq!(q["sure"], 70);
    assert_eq!(q["options"], serde_json::json!(["yes", "no"]));
    assert_eq!(q["priority"], 1);
    assert_eq!(v["decisions"][0]["text"], "Use zstd");
    assert_eq!(v["decisions"][0]["alts"][0], "lz4: bigger files");
    assert_eq!(v["messages"][0]["m"], "M1");
    assert_eq!(v["messages"][0]["delivered"], false);
    let recent = v["recent"].as_array().unwrap();
    assert!(
        recent[0]["text"]
            .as_str()
            .unwrap()
            .contains("Add a dark theme"),
        "{recent:?}"
    );
    assert_eq!(v["log_lines"], log(&root).len());
}

/// The stream's events on a channel, so a test can wait with a deadline.
fn events(
    c: estado::server::client::Client,
) -> std::sync::mpsc::Receiver<(String, serde_json::Value)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ev = c.events().unwrap();
    std::thread::spawn(move || {
        for e in ev {
            if tx.send(e).is_err() {
                break;
            }
        }
    });
    rx
}

fn next_named(
    rx: &std::sync::mpsc::Receiver<(String, serde_json::Value)>,
    name: &str,
) -> serde_json::Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok((n, v)) if n == name => return v,
            Ok(_) => {}
            Err(e) => panic!("no {name} event: {e}"),
        }
    }
}

#[test]
fn events_stream_changes() {
    let (_d, root, home) = project();
    let s = Server::start(&home);
    let rx = events(s.local());
    let hello = next_named(&rx, "hello");
    assert_eq!(hello["projects"][0]["id"], id(&root));
    assert_eq!(hello["projects"][0]["presence"], "none");
    ok(&root, &home, &["add", "Something"]);
    let ch = next_named(&rx, "changed");
    assert_eq!(ch["id"], id(&root));
    let size = std::fs::metadata(root.join(".estado/log")).unwrap().len();
    assert_eq!(ch["size"], size);
    // A newly registered project.
    let other = root.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    ok(&other, &home, &["init"]);
    let p = next_named(&rx, "projects");
    assert!(
        p["ids"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(id(&other))),
        "{p}"
    );
}

#[test]
fn revoke_ends_an_open_stream() {
    let (_d, _root, home) = project();
    let s = Server::start(&home);
    serve(&home, &["pair", "pixel", "--addr", "10.0.0.2"]).success();
    let token = estado::server::creds::clients(&home)[0].token.clone();
    let rx = events(s.with_token(&token));
    next_named(&rx, "hello");
    serve(&home, &["revoke", "pixel"]).success();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(e) => panic!("the stream is still open: {e}"),
        }
    }
    assert!(s.with_token(&token).events().is_err());
}

fn ask_with_pick(root: &Path, home: &Path) {
    ok(
        root,
        home,
        &[
            "ask",
            "Keep old saves?",
            "--pick",
            "yes",
            "--sure",
            "70",
            "--option",
            "yes",
            "--option",
            "no",
        ],
    );
}

#[test]
fn reply_writes_recalled_once() {
    let (_d, root, home) = project();
    ask_with_pick(&root, &home);
    let s = Server::start(&home);
    let path = format!("/v1/projects/{}/questions/Q1/reply", id(&root));
    for _ in 0..2 {
        let (code, body) = s
            .local()
            .post(&path, &serde_json::json!({"how": "accept"}))
            .unwrap();
        assert_eq!(code, 200, "{body}");
        assert_eq!(body["result"], "Q1 RECALLED");
    }
    let n = log(&root)
        .iter()
        .filter(|l| l.contains("QUESTION_RECALLED"))
        .count();
    assert_eq!(n, 1, "{:#?}", log(&root));
    let (code, body) = s
        .local()
        .post(&path, &serde_json::json!({"how": "option", "n": 2}))
        .unwrap();
    assert_eq!(code, 200, "{body}");
    assert!(
        log(&root).last().unwrap().contains("2. no"),
        "{:?}",
        log(&root).last()
    );
}

#[test]
fn reply_to_answered_question_is_409() {
    let (_d, root, home) = project();
    ask_with_pick(&root, &home);
    ok(&root, &home, &["answer", "Q1", "yes"]);
    let s = Server::start(&home);
    let path = format!("/v1/projects/{}/questions/Q1/reply", id(&root));
    let (code, body) = s
        .local()
        .post(&path, &serde_json::json!({"how": "ask"}))
        .unwrap();
    assert_eq!(code, 409, "{body}");
    assert!(body["error"].as_str().unwrap().contains("Q1"), "{body}");
}

#[test]
fn bad_replies_are_400_and_unknown_questions_404() {
    let (_d, root, home) = project();
    ask_with_pick(&root, &home);
    let s = Server::start(&home);
    let path = format!("/v1/projects/{}/questions/Q1/reply", id(&root));
    for body in [
        serde_json::json!({"how": "maybe"}),
        serde_json::json!({}),
        serde_json::json!({"how": "option"}),
        serde_json::json!({"how": "accept", "n": 1}),
        serde_json::json!({"how": "option", "n": 300}),
        serde_json::json!("accept"),
    ] {
        let (code, r) = s.local().post(&path, &body).unwrap();
        assert_eq!(code, 400, "{body} → {r}");
    }
    let q9 = format!("/v1/projects/{}/questions/Q9/reply", id(&root));
    assert_eq!(
        s.local()
            .post(&q9, &serde_json::json!({"how": "ask"}))
            .unwrap()
            .0,
        404
    );
    let bad = format!("/v1/projects/{}/questions/zz/reply", id(&root));
    assert_eq!(
        s.local()
            .post(&bad, &serde_json::json!({"how": "ask"}))
            .unwrap()
            .0,
        404
    );
    assert!(!log(&root).iter().any(|l| l.contains("RECALLED")));
}

#[test]
fn messages_record_the_paired_device_name() {
    let (_d, root, home) = project();
    let s = Server::start(&home);
    serve(&home, &["pair", "pixel", "--addr", "10.0.0.2"]).success();
    let token = estado::server::creds::clients(&home)[0].token.clone();
    let path = format!("/v1/projects/{}/messages", id(&root));
    let (code, body) = s
        .with_token(&token)
        .post(&path, &serde_json::json!({"text": "hi \"there\"\nbye"}))
        .unwrap();
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["m"], "M1");
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} MESSAGE M1 \"hi \\\"there\\\"\\nbye\" \"pixel\"")
    );
    let (code, body) = s
        .local()
        .post(
            &path,
            &serde_json::json!({"text": "from here", "kind": "idea"}),
        )
        .unwrap();
    assert_eq!(
        (code, &body["m"]),
        (200, &serde_json::json!("M2")),
        "{body}"
    );
    assert_eq!(
        log(&root).last().unwrap(),
        &format!("{T} MESSAGE M2 \"from here\"")
    );
}

#[test]
fn bad_messages_are_400() {
    let (_d, root, home) = project();
    let s = Server::start(&home);
    let path = format!("/v1/projects/{}/messages", id(&root));
    for body in [
        serde_json::json!({"text": "  "}),
        serde_json::json!({}),
        serde_json::json!({"text": 5}),
        serde_json::json!({"text": "x".repeat(16 * 1024 + 1)}),
    ] {
        let (code, r) = s.local().post(&path, &body).unwrap();
        assert_eq!(code, 400, "{r}");
    }
    assert!(!log(&root).iter().any(|l| l.contains("MESSAGE")));
}

/// A request deadline of 2 s instead of 15, so the slow-client tests run quickly.
const QUICK: &[(&str, &str)] = &[("ESTADO_SERVE_DEADLINE_MS", "2000")];

fn tcp(s: &Server) -> std::net::TcpStream {
    std::net::TcpStream::connect(("127.0.0.1", s.port)).unwrap()
}

/// True if the server closes `t` within `within`.
fn closed_within(t: &mut std::net::TcpStream, within: std::time::Duration, drip: bool) -> bool {
    use std::io::{Read, Write};
    let start = std::time::Instant::now();
    t.set_read_timeout(Some(std::time::Duration::from_millis(100)))
        .unwrap();
    while start.elapsed() < within {
        if drip {
            let _ = t.write_all(&[0]);
        }
        let mut b = [0u8; 256];
        match t.read(&mut b) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return true,
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    false
}

#[test]
fn a_dripping_client_is_closed_by_the_deadline() {
    use std::io::Write;
    let (_d, _root, home) = project();
    let s = Server::start_env(&home, QUICK);
    let mut t = tcp(&s);
    // A TLS handshake record header announcing 512 bytes, then one byte at a time.
    t.write_all(&[0x16, 0x03, 0x01, 0x02, 0x00]).unwrap();
    let start = std::time::Instant::now();
    assert!(closed_within(
        &mut t,
        std::time::Duration::from_secs(8),
        true
    ));
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn idle_connections_from_one_address_are_capped() {
    let (_d, _root, home) = project();
    let s = Server::start_env(&home, QUICK);
    let idle: Vec<_> = (0..8).map(|_| tcp(&s)).collect();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let mut ninth = tcp(&s);
    assert!(
        closed_within(&mut ninth, std::time::Duration::from_millis(900), false),
        "the 9th idle connection stayed open"
    );
    // Once the idle ones expire, a real request gets through.
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(s.local().get("/v1/projects").unwrap().0, 200);
    drop(idle);
}

#[test]
fn an_unauthenticated_body_is_not_waited_for() {
    let (_d, root, home) = project();
    let s = Server::start(&home);
    let head = format!(
        "POST /v1/projects/{}/messages HTTP/1.1\r\nHost: e\r\nAuthorization: Bearer nope\r\n\
         Content-Length: 100000\r\n\r\n",
        id(&root)
    );
    let start = std::time::Instant::now();
    let raw = s
        .with_token("nope")
        .raw(head.as_bytes(), std::time::Duration::from_secs(5))
        .unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(text.starts_with("HTTP/1.1 401"), "{text}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn a_fifth_stream_closes_the_oldest() {
    let (_d, root, home) = project();
    let s = Server::start(&home);
    let rxs: Vec<_> = (0..5)
        .map(|_| {
            let rx = events(s.local());
            next_named(&rx, "hello");
            rx
        })
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        match rxs[0].recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(e) => panic!("the oldest stream is still open: {e}"),
        }
    }
    ok(&root, &home, &["add", "Something"]);
    for rx in &rxs[1..] {
        assert_eq!(next_named(rx, "changed")["id"], id(&root));
    }
}

#[test]
fn a_repeated_idempotency_key_writes_once() {
    let (_d, root, home) = project();
    ask_with_pick(&root, &home);
    let s = Server::start(&home);
    let path = format!("/v1/projects/{}/messages", id(&root));
    let body = serde_json::json!({"text": "hi"});
    let send = |key: &str| {
        s.local()
            .request_with("POST", &path, Some(&body), &[("Idempotency-Key", key)])
            .unwrap()
    };
    let a = send("k-1");
    let b = send("k-1");
    assert_eq!(a, b);
    assert_eq!((a.0, &a.1["m"]), (200, &serde_json::json!("M1")), "{a:?}");
    let n = log(&root)
        .iter()
        .filter(|l| l.contains(" MESSAGE "))
        .count();
    assert_eq!(n, 1, "{:#?}", log(&root));
    assert_eq!(send("k-2").1["m"], "M2");
    // Without the header nothing changes: each post is a new message.
    assert_eq!(s.local().post(&path, &body).unwrap().1["m"], "M3");
    // A reply retried after the question moved on gets the first answer again.
    let reply = format!("/v1/projects/{}/questions/Q1/reply", id(&root));
    let ask = serde_json::json!({"how": "ask"});
    let post_reply = || {
        s.local()
            .request_with("POST", &reply, Some(&ask), &[("Idempotency-Key", "r-1")])
            .unwrap()
    };
    let first = post_reply();
    assert_eq!(first.0, 200, "{first:?}");
    ok(&root, &home, &["answer", "Q1", "yes"]);
    assert_eq!(post_reply(), first);
    assert_eq!(send(&"x".repeat(201)).0, 400);
}

#[test]
fn a_reset_log_gets_a_new_identity() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "One"]);
    ok(&root, &home, &["add", "Two"]);
    let s = Server::start(&home);
    let path = format!("/v1/projects/{}/log", id(&root));
    let first = s.local().get(&path).unwrap().1;
    let old_id = first["log_id"].as_str().unwrap().to_string();
    assert_eq!(old_id.len(), 12, "{first}");
    let rx = events(s.local());
    assert_eq!(
        next_named(&rx, "hello")["projects"][0]["log_id"],
        old_id.as_str()
    );
    // The log is replaced by hand and grows past its old size.
    let old_size = first["size"].as_u64().unwrap();
    std::fs::remove_dir_all(root.join(".estado")).unwrap();
    ok(&root, &home, &["init"]);
    while std::fs::metadata(root.join(".estado/log")).map_or(0, |m| m.len()) <= old_size {
        ok(&root, &home, &["add", "A fresh start with a longer title"]);
    }
    let now = s.local().get(&path).unwrap().1;
    assert!(now["size"].as_u64().unwrap() > old_size);
    assert_ne!(now["log_id"], old_id.as_str(), "{now}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let ch = next_named(&rx, "changed");
        if ch["log_id"] == now["log_id"] {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no changed event with the new id"
        );
    }
}

#[test]
fn the_server_stops_when_estado_is_updated() {
    let (d, _root, home) = project();
    let bin = d.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("estado");
    std::fs::copy(assert_cmd::cargo::cargo_bin("estado"), &exe).unwrap();
    let mut s = Server::start_exe(&home, &exe, &[]);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(s.child.try_wait().unwrap().is_none(), "the server runs");
    // A reinstall: a new file renamed over the old one.
    let mut bytes = std::fs::read(&exe).unwrap();
    bytes.push(0);
    let tmp = bin.join("estado.new");
    std::fs::write(&tmp, bytes).unwrap();
    std::fs::rename(&tmp, &exe).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(st) = s.child.try_wait().unwrap() {
            break st;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "still running after the update"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(status.success(), "{status:?}");
}

#[test]
fn parallel_pairing_loses_nothing() {
    let (_d, _root, home) = project();
    let children: Vec<_> = (0..10)
        .map(|i| {
            std::process::Command::new(assert_cmd::cargo::cargo_bin("estado"))
                .args(["serve", "pair", &format!("device{i}"), "--addr", "10.0.0.2"])
                .env("HOME", &home)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    let mut names: Vec<_> = estado::server::creds::clients(&home)
        .into_iter()
        .map(|c| c.name)
        .collect();
    names.sort();
    let want: Vec<_> = (0..10).map(|i| format!("device{i}")).collect();
    assert_eq!(names, want);
    // One certificate, its own key, and the fingerprint clients pin.
    let s = Server::start(&home);
    assert_eq!(s.local().get("/v1/projects").unwrap().0, 200);
}

#[test]
fn pair_says_plainly_what_the_code_allows() {
    let (_d, _root, home) = project();
    let out = stdout(serve(&home, &["pair", "pixel", "--addr", "10.0.0.2"]).success());
    for words in [
        "steer the agents on this machine",
        "they run commands",
        "share it only with your own devices",
        "estado serve revoke pixel",
    ] {
        assert!(out.contains(words), "{words:?} missing from:\n{out}");
    }
}

#[test]
fn connect_list_server_status_and_remove() {
    let (_d, root, server_home) = project();
    ok(&root, &server_home, &["add", "Ship remote mode"]);
    ok(&root, &server_home, &["ask", "Deploy now?"]);
    let s = Server::start(&server_home);

    let addr = format!("127.0.0.1:{}", s.port);
    let pair_out = stdout(serve(&server_home, &["pair", "laptop", "--addr", &addr]).success());
    let url = pair_out
        .lines()
        .find(|l| l.starts_with("estado://pair?"))
        .expect("pair URL");

    let client_home = tempfile::tempdir().unwrap();
    let conn_out = stdout(
        estado(client_home.path(), client_home.path())
            .args(["connect", url, "--name", "work"])
            .assert()
            .success(),
    );
    assert!(
        conn_out.contains("connected to work") && conn_out.contains("1 project"),
        "{conn_out}"
    );

    let list_out = stdout(
        estado(client_home.path(), client_home.path())
            .args(["connect", "--list"])
            .assert()
            .success(),
    );
    assert!(
        list_out.contains("work") && list_out.contains(&addr),
        "{list_out}"
    );

    let status_out = stdout(
        estado(client_home.path(), client_home.path())
            .args(["--server", "work"])
            .assert()
            .success(),
    );
    assert!(
        status_out.contains("estado · server work")
            && status_out.contains("proj")
            && status_out.contains("1 open Q"),
        "{status_out}"
    );

    let rm_out = stdout(
        estado(client_home.path(), client_home.path())
            .args(["connect", "--remove", "work"])
            .assert()
            .success(),
    );
    assert_eq!(rm_out.trim(), "work REMOVED");
}

#[test]
fn remote_project_sync_reply_and_message() {
    use estado::cli::RecallHow;
    use estado::ids::QId;
    use estado::presence::Presence;
    use estado::tui::remote::RemoteProject;

    let (_d, root, home) = project();
    ok(&root, &home, &["add", "Remote TUI task"]);
    ok(
        &root,
        &home,
        &[
            "ask",
            "Use incremental log sync?",
            "--pick",
            "yes",
            "--sure",
            "90%",
        ],
    );
    let s = Server::start(&home);
    let client = s.local();
    let projs = client.projects().unwrap();
    let pid = projs["projects"][0]["id"].as_str().unwrap().to_string();

    let mut rp =
        RemoteProject::open("local".into(), client, pid, "proj".into(), Presence::Active).unwrap();
    assert_eq!(rp.display_name(), "local/proj");
    assert_eq!(rp.board().current().counts(), (0, 1));
    assert_eq!(rp.board().current().open_questions().len(), 1);

    // Send a reply and a message over HTTPS, then sync incrementally.
    rp.reply(QId(1), Some(RecallHow::Accept), None).unwrap();
    let mid = rp.send_message("hello from remote tui").unwrap();
    assert_eq!(mid, "M1");

    assert!(rp.sync().unwrap());
    let board = rp.board();
    assert!(board.current().open_questions()[0].recall_pending);
    assert_eq!(board.messages.len(), 1);
    assert_eq!(
        board.messages.values().next().unwrap().text,
        "hello from remote tui"
    );
}

#[test]
fn reply_with_free_text_writes_and_validates() {
    let (_d, root, home) = project();
    ok(&root, &home, &["ask", "Which storage engine?"]);
    let s = Server::start(&home);
    let client = s.local();
    let projs = client.projects().unwrap();
    let pid = projs["projects"][0]["id"].as_str().unwrap();

    // Empty text is rejected with 400.
    let (code, _) = client
        .post(
            &format!("/v1/projects/{pid}/questions/Q1/reply"),
            &serde_json::json!({ "how": "text", "text": "   " }),
        )
        .unwrap();
    assert_eq!(code, 400);

    // Valid free-text answer succeeds and writes QUESTION_RECALLED Q1 text "...".
    let res = client
        .reply_question_text(pid, "Q1", "Use SQLite with WAL mode", Some("k-text-1"))
        .unwrap();
    assert_eq!(res["ok"], true);
    assert!(
        log(&root)
            .iter()
            .any(|l| l.contains("QUESTION_RECALLED Q1 text \"Use SQLite with WAL mode\""))
    );

    // plan_delivery instructs the agent to record it immediately.
    let board = estado::store::Store::new(root).board().unwrap();
    let (_, lines) = estado::recall::plan_delivery(&board, "2026-12-10T15:12:03Z");
    assert!(
        lines[0].contains("Use SQLite with WAL mode")
            && lines[0].contains("Record it right away with estado answer Q1"),
        "{lines:?}"
    );
}

#[test]
fn multi_agent_view_directed_message_and_master_over_https() {
    let (_d, root, home) = project();
    ok(&root, &home, &["add", "Ship API"]);
    ok(
        &root,
        &home,
        &[
            "join",
            "antigravity",
            "--session",
            "sess-a",
            "--handle",
            "agy-fox",
        ],
    );
    ok(
        &root,
        &home,
        &[
            "join",
            "codex",
            "--session",
            "sess-x",
            "--handle",
            "codex-otter",
        ],
    );
    let s = Server::start(&home);
    let client = s.local();
    let pid = id(&root);

    // Send a directed message via Client::send_message_to
    let msg_res = client
        .send_message_to(
            &pid,
            "please handle the schema",
            Some("1"),
            Some("codex-otter"),
            Some("k-msg-to-1"),
        )
        .unwrap();
    assert_eq!(msg_res["ok"], true);
    assert_eq!(msg_res["m"], "M1");

    // Transfer master via Client::set_master
    let master_res = client
        .set_master(&pid, "@codex", Some("taking lead"), Some("k-master-1"))
        .unwrap();
    assert_eq!(master_res["ok"], true);
    assert_eq!(master_res["master"], "codex-otter");

    // Verify /view reflects all multi-agent fields
    let view = client.project_view(&pid).unwrap();
    assert_eq!(view["master"], "codex-otter");
    assert_eq!(view["master_note"]["text"], "taking lead");
    assert_eq!(view["agents"][0]["handle"], "codex-otter");
    assert_eq!(view["agents"][0]["is_master"], true);
    assert_eq!(view["agents"][0]["mode"], "pull");
    assert_eq!(view["agents"][1]["handle"], "agy-fox");
    assert_eq!(view["agents"][1]["is_master"], false);
    assert_eq!(view["messages"][0]["m"], "M1");
    assert_eq!(view["messages"][0]["to"], "codex-otter");
    assert_eq!(view["messages"][0]["target"], "1");
}
