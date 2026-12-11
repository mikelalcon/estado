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
