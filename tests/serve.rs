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
        use std::io::BufRead;
        use std::process::Stdio;
        let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("estado"))
            .args(["serve", "--listen", "127.0.0.1:0", "--stop-on-eof"])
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
