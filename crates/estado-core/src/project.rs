use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const DIR: &str = ".estado";

/// If `path` is inside a linked git worktree, map it to the same relative
/// path in the main worktree. Pure filesystem; anything odd returns `path`.
pub fn main_worktree_path(path: &Path) -> PathBuf {
    let path = absolutize(path);
    map_worktree(&path).unwrap_or(path)
}

fn absolutize(path: &Path) -> PathBuf {
    match std::env::current_dir() {
        Ok(cwd) => absolutize_in(path, &cwd),
        Err(_) => path.to_path_buf(),
    }
}

fn absolutize_in(path: &Path, cwd: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn map_worktree(path: &Path) -> Option<PathBuf> {
    let top = path.ancestors().find(|a| a.join(".git").exists())?;
    let dotgit = top.join(".git");
    if !dotgit.is_file() {
        return None;
    }
    let text = fs::read_to_string(&dotgit).ok()?;
    let gd = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    let gitdir = top.join(gd); // absolute `gd` replaces `top`
    let common = fs::read_to_string(gitdir.join("commondir")).ok()?;
    let main_git = fs::canonicalize(gitdir.join(common.trim())).ok()?;
    // A bare repo has no main worktree: its parent folder is just wherever the
    // repo lives, so leave the linked worktree unmapped (it is its own root).
    if main_git.file_name()? != ".git" {
        return None;
    }
    let main_root = main_git.parent()?;
    let rel = path.strip_prefix(top).ok()?;
    Some(main_root.join(rel))
}

/// Nearest ancestor (of the main-worktree mapping of `start`) holding `.estado/`.
pub fn find_root(start: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let start = absolutize(start);
    let start = fs::canonicalize(&start).unwrap_or(start);
    let mapped = main_worktree_path(&start);
    // Stop at `home` in either spelling (as given, or canonical).
    let homes: Vec<PathBuf> = home
        .into_iter()
        .flat_map(|h| [Some(h.to_path_buf()), fs::canonicalize(h).ok()])
        .flatten()
        .collect();
    for dir in mapped.ancestors() {
        if homes.iter().any(|h| h == dir) {
            return None;
        }
        if dir.join(DIR).is_dir() {
            return Some(dir.to_path_buf());
        }
    }
    None
}

/// Create `.estado/` layout (idempotent); returns the canonical root.
pub fn init(path: &Path) -> io::Result<PathBuf> {
    let mapped = main_worktree_path(path);
    let root = fs::canonicalize(&mapped).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound && mapped != absolutize(path) {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "this folder exists only in a linked git worktree, and estado keeps the log \
                     in the main worktree ({} does not exist); run `estado init` in a folder \
                     that exists there",
                    mapped.display()
                ),
            )
        } else {
            e
        }
    })?;
    let e = root.join(DIR);
    fs::create_dir_all(e.join("turn"))?;
    create_if_missing(&e.join(".gitignore"), "*\n")?;
    create_if_missing(&e.join("log"), &format!("{}\n", crate::format::HEADER))?;
    Ok(root)
}

fn create_if_missing(p: &Path, content: &str) -> io::Result<()> {
    use std::io::Write;
    match fs::OpenOptions::new().write(true).create_new(true).open(p) {
        Ok(mut f) => f.write_all(content.as_bytes()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Project name: the root folder's name.
pub fn name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn init_creates_layout_idempotently() {
        let d = tempfile::tempdir().unwrap();
        let root = init(d.path()).unwrap();
        assert_eq!(root, d.path().canonicalize().unwrap());
        let e = root.join(DIR);
        assert_eq!(
            fs::read_to_string(e.join("log")).unwrap(),
            "# estado log v1\n"
        );
        assert_eq!(fs::read_to_string(e.join(".gitignore")).unwrap(), "*\n");
        assert!(e.join("turn").is_dir());
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(e.join("log"))
            .unwrap();
        std::io::Write::write_all(&mut f, b"x\n").unwrap();
        init(d.path()).unwrap();
        assert!(fs::read_to_string(e.join("log")).unwrap().ends_with("x\n"));
    }

    #[test]
    fn find_root_walks_up_and_stops_at_home() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let p = home.join("dev/p");
        fs::create_dir_all(p.join("src/deep")).unwrap();
        fs::create_dir_all(home.join("dev/other")).unwrap();
        let p = init(&p).unwrap();
        assert_eq!(
            find_root(&p.join("src/deep"), Some(&home.canonicalize().unwrap())),
            Some(p)
        );
        fs::create_dir_all(home.join(".estado")).unwrap();
        let home = home.canonicalize().unwrap();
        assert_eq!(find_root(&home.join("dev/other"), Some(&home)), None);
    }

    #[test]
    fn linked_worktree_maps_to_main() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let main = base.join("main");
        fs::create_dir_all(main.join("sub")).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let st = Command::new("git")
                .current_dir(dir)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                st.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&st.stderr)
            );
        };
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "i"]);
        git(&main, &["worktree", "add", "-q", "../wt", "-b", "wt"]);
        let wt = base.join("wt");
        fs::create_dir_all(wt.join("sub")).unwrap();
        assert_eq!(init(&main).unwrap(), main);
        assert_eq!(main_worktree_path(&wt.join("sub")), main.join("sub"));
        assert_eq!(find_root(&wt.join("sub"), None), Some(main.clone()));
        assert_eq!(init(&wt).unwrap(), main);
    }

    #[test]
    fn bare_repo_worktree_is_its_own_root() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        fs::create_dir_all(base.join("other")).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let st = Command::new("git")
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
                .unwrap();
            assert!(
                st.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&st.stderr)
            );
        };
        git(&base, &["init", "-q", "seed"]);
        git(
            &base.join("seed"),
            &["commit", "-q", "--allow-empty", "-m", "i"],
        );
        git(&base, &["clone", "-q", "--bare", "seed", "proj.git"]);
        git(
            &base.join("proj.git"),
            &["worktree", "add", "-q", "../proj-main", "HEAD"],
        );
        let wt = base.join("proj-main");
        assert_eq!(init(&wt).unwrap(), wt);
        assert!(!base.join(DIR).exists());
        assert_eq!(find_root(&base.join("other"), None), None);
        assert_eq!(find_root(&wt, None), Some(wt.clone()));
    }

    #[test]
    fn init_in_worktree_only_folder_explains() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let main = base.join("main");
        fs::create_dir_all(&main).unwrap();
        let git = |args: &[&str]| {
            let st = Command::new("git")
                .current_dir(&main)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(st.status.success());
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "i"]);
        git(&["worktree", "add", "-q", "../wt", "-b", "wt"]);
        fs::create_dir_all(base.join("wt/only_here")).unwrap();
        let e = init(&base.join("wt/only_here")).unwrap_err();
        assert!(e.to_string().contains("linked git worktree"), "{e}");
    }

    #[test]
    fn find_root_stops_at_symlinked_home() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let real = base.join("real");
        fs::create_dir_all(real.join("dev/plain")).unwrap();
        fs::create_dir_all(real.join("dev/p/src")).unwrap();
        fs::create_dir_all(real.join(".estado")).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let p = init(&real.join("dev/p")).unwrap();
        for h in [&link, &real] {
            assert_eq!(find_root(&link.join("dev/plain"), Some(h)), None);
            assert_eq!(find_root(&real.join("dev/plain"), Some(h)), None);
            assert_eq!(find_root(&link.join("dev/p/src"), Some(h)), Some(p.clone()));
        }
    }

    #[test]
    fn relative_paths_are_absolutized_against_cwd() {
        let cwd = Path::new("/a/b");
        assert_eq!(absolutize_in(Path::new("."), cwd), Path::new("/a/b/."));
        assert_eq!(absolutize_in(Path::new("x/y"), cwd), Path::new("/a/b/x/y"));
        assert_eq!(absolutize_in(Path::new("/z"), cwd), Path::new("/z"));
    }
}
