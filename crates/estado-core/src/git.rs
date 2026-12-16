//! Local git helpers. Every function runs `git -C dir ...` and returns
//! `None`/`false` on any failure. No network.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn run_git(
    bin: &str,
    dir: &Path,
    args: &[&str],
    capture_err: bool,
) -> Option<std::process::Output> {
    Command::new(bin)
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0") // never take .git/index.lock
        .stdin(Stdio::null())
        .stderr(if capture_err {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .output()
        .ok()
}

fn run_raw(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let capture_err = cfg!(target_os = "macos");
    let out = run_git("git", dir, args, capture_err)?;
    if out.status.success() {
        return Some(out.stdout);
    }
    // On macOS, `/usr/bin/git` is an `xcrun` shim that fails inside terminal
    // sandboxes blocking `/var/db/xcode_select_link`. Fall back to the real
    // Command Line Tools binary only when stderr reports an xcode-select error.
    #[cfg(target_os = "macos")]
    if out.stderr.windows(12).any(|w| w == b"xcode-select") {
        let clt = "/Library/Developer/CommandLineTools/usr/bin/git";
        if let Some(retry) = run_git(clt, dir, args, false)
            && retry.status.success()
        {
            return Some(retry.stdout);
        }
    }
    None
}

fn run(dir: &Path, args: &[&str]) -> Option<String> {
    let out = run_raw(dir, args)?;
    Some(String::from_utf8_lossy(&out).trim().to_string())
}

pub fn is_repo(dir: &Path) -> bool {
    run(dir, &["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true")
}

pub fn head_short(dir: &Path) -> Option<String> {
    run(dir, &["rev-parse", "--short", "HEAD"]).filter(|s| !s.is_empty())
}

/// Current local branch name (returns `None` on detached HEAD or non-git directories).
pub fn current_branch(dir: &Path) -> Option<String> {
    run(dir, &["symbolic-ref", "--short", "HEAD"])
        .or_else(|| {
            run(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).filter(|b| b != "HEAD")
        })
        .filter(|s| !s.is_empty())
}

/// Configured URL for the `origin` git remote, if any.
pub fn origin_url(dir: &Path) -> Option<String> {
    run(dir, &["remote", "get-url", "origin"]).filter(|s| !s.is_empty())
}

/// `REMOTE/BRANCH` the current branch tracks.
pub fn upstream(dir: &Path) -> Option<String> {
    run(
        dir,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .filter(|s| !s.is_empty())
}

/// Paths listed by `status --porcelain=v1 -z`. A rename/copy entry (`R`/`C` in
/// either column) is followed by one raw field holding the origin path; that
/// field is skipped, whatever its length.
fn status_paths(raw: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut fields = raw.split(|b| *b == 0);
    while let Some(e) = fields.next() {
        if e.len() < 3 {
            continue;
        }
        if e[..2].contains(&b'R') || e[..2].contains(&b'C') {
            fields.next();
        }
        out.push(&e[3..]);
    }
    out
}

/// One whitespace-free token `{short head|nohead}-{16 hex}`. The hex is a
/// stable FNV-1a hash of the raw `status --porcelain=v1 -z --untracked-files=all`
/// output (without `.estado/`) plus, for every path it lists, the file's size and mtime (nanoseconds)
/// or "missing". Repeat edits change mtime/size, so they change the token;
/// cost scales with the number of changed files only.
pub fn turn_fingerprint(dir: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    if !is_repo(dir) {
        return None;
    }
    let status = run_raw(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            // estado's own folder (log, lock, turn files) must not count as
            // work, or a project that commits its log nudges every turn.
            "--",
            ":(top,exclude).estado",
        ],
    )?;
    let top = PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"])?);
    let mut buf = status.clone();
    for path in status_paths(&status) {
        let full = top.join(std::ffi::OsStr::from_bytes(path));
        buf.push(0);
        buf.extend_from_slice(path);
        match std::fs::metadata(&full) {
            Ok(m) => {
                let nanos = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                buf.extend_from_slice(format!(" {} {nanos}", m.len()).as_bytes());
            }
            Err(_) => buf.extend_from_slice(b" missing"),
        }
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for b in &buf {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let head = head_short(dir).unwrap_or_else(|| "nohead".into());
    Some(format!("{head}-{h:016x}"))
}

/// Does any remote-tracking branch contain the commit?
pub fn remote_contains(dir: &Path, sha: &str) -> bool {
    run(dir, &["branch", "-r", "--contains", sha]).is_some_and(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn g(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn have_git() -> bool {
        Command::new("git").arg("--version").output().is_ok()
    }

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        assert!(g(d.path(), &["init", "-q"]));
        fs::write(d.path().join("a"), "1\n").unwrap();
        assert!(g(d.path(), &["add", "a"]));
        assert!(g(d.path(), &["commit", "-q", "-m", "i"]));
        d
    }

    #[test]
    fn fingerprint_changes_on_repeat_edit() {
        if !have_git() {
            return;
        }
        let d = repo();
        fs::write(d.path().join("a"), "2\n").unwrap();
        set_mtime(&d.path().join("a"), 1_000_000_000);
        let f1 = turn_fingerprint(d.path()).unwrap();
        fs::write(d.path().join("a"), "3\n").unwrap();
        set_mtime(&d.path().join("a"), 1_000_000_001);
        let f2 = turn_fingerprint(d.path()).unwrap();
        assert_ne!(f1, f2);
        for f in [&f1, &f2] {
            assert!(!f.chars().any(char::is_whitespace), "{f:?}");
        }
    }

    #[test]
    fn fingerprint_stable_without_changes() {
        if !have_git() {
            return;
        }
        let d = repo();
        fs::write(d.path().join("a"), "2\n").unwrap();
        assert_eq!(turn_fingerprint(d.path()), turn_fingerprint(d.path()));
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(turn_fingerprint(plain.path()), None);
    }

    #[test]
    fn remote_contains_detects_pushed_commit() {
        if !have_git() {
            return;
        }
        let d = repo();
        let bare = tempfile::tempdir().unwrap();
        assert!(g(bare.path(), &["init", "-q", "--bare"]));
        let url = bare.path().to_str().unwrap();
        assert!(g(d.path(), &["remote", "add", "origin", url]));
        let sha = head_short(d.path()).unwrap();
        assert!(!remote_contains(d.path(), &sha));
        assert!(g(d.path(), &["push", "-q", "-u", "origin", "main"]));
        assert!(remote_contains(d.path(), &sha));
    }

    #[test]
    fn upstream_reports_tracking_branch() {
        if !have_git() {
            return;
        }
        let d = repo();
        assert_eq!(upstream(d.path()), None);
        let bare = tempfile::tempdir().unwrap();
        assert!(g(bare.path(), &["init", "-q", "--bare"]));
        let url = bare.path().to_str().unwrap();
        assert!(g(d.path(), &["remote", "add", "origin", url]));
        assert!(g(d.path(), &["push", "-q", "-u", "origin", "main"]));
        assert_eq!(upstream(d.path()).as_deref(), Some("origin/main"));
    }

    #[test]
    fn current_branch_reports_local_branch_name() {
        if !have_git() {
            return;
        }
        let d = repo();
        assert_eq!(current_branch(d.path()).as_deref(), Some("main"));
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(current_branch(plain.path()), None);
    }

    fn set_mtime(p: &Path, secs: u64) {
        let f = fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn fingerprint_unborn_repo_repeat_edit() {
        if !have_git() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        assert!(g(d.path(), &["init", "-q"]));
        let a = d.path().join("a");
        fs::write(&a, "1").unwrap();
        assert!(g(d.path(), &["add", "a"]));
        fs::write(&a, "22").unwrap();
        let f1 = turn_fingerprint(d.path()).unwrap();
        assert!(f1.starts_with("nohead-"));
        fs::write(&a, "33").unwrap(); // same size: only mtime differs
        set_mtime(&a, 1_000_000_000);
        let f2 = turn_fingerprint(d.path()).unwrap();
        assert_ne!(f1, f2);
    }

    #[test]
    fn fingerprint_untracked_repeat_edit() {
        if !have_git() {
            return;
        }
        let d = repo();
        let n = d.path().join("n");
        fs::write(&n, "x").unwrap();
        let f1 = turn_fingerprint(d.path()).unwrap();
        fs::write(&n, "y").unwrap(); // same size
        set_mtime(&n, 1_000_000_000);
        let f2 = turn_fingerprint(d.path()).unwrap();
        assert_ne!(f1, f2);
    }

    #[test]
    fn status_paths_handles_renames_and_short_origins() {
        let p = |raw: &'static [u8]| status_paths(raw);
        let (n, b) = (&b"n.txt"[..], &b"b.txt"[..]);
        assert_eq!(p(b"R  n.txt\0a\0?? b.txt\0"), [n, b]);
        assert_eq!(p(b"C  n.txt\0a\0 M b.txt\0"), [n, b]);
        assert_eq!(p(b" M b.txt\0"), [b]);
        assert_eq!(p(b""), Vec::<&[u8]>::new());
    }

    #[test]
    fn fingerprint_sees_file_after_short_rename() {
        if !have_git() {
            return;
        }
        let d = repo();
        assert!(g(d.path(), &["mv", "a", "n.txt"]));
        let b = d.path().join("b.txt");
        fs::write(&b, "x").unwrap();
        set_mtime(&b, 1_000_000_000);
        let f1 = turn_fingerprint(d.path()).unwrap();
        fs::write(&b, "y").unwrap();
        set_mtime(&b, 1_000_000_001);
        let f2 = turn_fingerprint(d.path()).unwrap();
        assert_ne!(f1, f2);
    }
}
