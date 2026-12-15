//! Local `.estado/` folder resolution (with linked git worktree mapping) and clean v2 layout.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const DIR: &str = ".estado";
pub const DB_FILE: &str = "estado.db";
pub const LEGACY_LOG_FILE: &str = "log";

/// `.estado/.gitignore` content: ignore SQLite/WAL/temp files while allowing checked-in `harness.yaml`.
pub const GITIGNORE_CONTENT: &str = "*\n!.gitignore\n!harness.yaml\n";

/// If `path` is inside a linked git worktree, map it to the same relative path
/// in the main worktree. Pure filesystem; anything odd returns `path`.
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
    let gitdir = top.join(gd);
    let common = fs::read_to_string(gitdir.join("commondir")).ok()?;
    let main_git = fs::canonicalize(gitdir.join(common.trim())).ok()?;
    if main_git.file_name()? != ".git" {
        return None;
    }
    let main_root = main_git.parent()?;
    let rel = path.strip_prefix(top).ok()?;
    Some(main_root.join(rel))
}

/// Nearest ancestor (of the main-worktree mapping of `start`) holding `.estado/estado.db`.
pub fn find_root(start: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let start = absolutize(start);
    let start = fs::canonicalize(&start).unwrap_or(start);
    let mapped = main_worktree_path(&start);
    let homes: Vec<PathBuf> = home
        .into_iter()
        .flat_map(|h| [Some(h.to_path_buf()), fs::canonicalize(h).ok()])
        .flatten()
        .collect();
    for dir in mapped.ancestors() {
        if homes.iter().any(|h| h == dir) {
            return None;
        }
        if dir.join(DIR).join(DB_FILE).is_file() {
            return Some(dir.to_path_buf());
        }
    }
    None
}

/// Canonical `.estado/estado.db` path inside `root`.
pub fn db_path(root: &Path) -> PathBuf {
    root.join(DIR).join(DB_FILE)
}

/// True if `root/.estado/log` exists without `root/.estado/estado.db`.
pub fn has_legacy_v1_log(root: &Path) -> bool {
    let e = root.join(DIR);
    e.join(LEGACY_LOG_FILE).is_file() && !e.join(DB_FILE).is_file()
}

/// Prepare `.estado/` directory and `.estado/.gitignore` (idempotent); returns canonical main-worktree root.
/// Refuses to overwrite a legacy v1 `.estado/log` project unless `fresh` is true.
pub fn prepare_dir(path: &Path, fresh: bool) -> io::Result<PathBuf> {
    let mapped = main_worktree_path(path);
    let root = fs::canonicalize(&mapped).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound && mapped != absolutize(path) {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "this folder exists only in a linked git worktree, and estado keeps its DB \
                     in the main worktree ({} does not exist); run `estado init` in a folder \
                     that exists there",
                    mapped.display()
                ),
            )
        } else {
            e
        }
    })?;
    if has_legacy_v1_log(&root) && !fresh {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "found legacy v1 `.estado/log` in {}; Estado v2 uses clean SQLite onboarding \
                 (pass `--fresh` to initialize `.estado/estado.db` alongside it)",
                root.display()
            ),
        ));
    }
    let e = root.join(DIR);
    fs::create_dir_all(&e)?;
    create_if_missing(&e.join(".gitignore"), GITIGNORE_CONTENT)?;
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

/// Project display name from the root folder's basename.
pub fn name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string())
}

/// Normalize a folder name into a URL/SQL-friendly slug.
pub fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-').to_string();
    if trimmed.is_empty() {
        "project".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_dir_refuses_legacy_v1_without_fresh() {
        let d = tempfile::tempdir().unwrap();
        let e = d.path().join(DIR);
        fs::create_dir_all(&e).unwrap();
        fs::write(e.join(LEGACY_LOG_FILE), "ESTADO 1\n").unwrap();
        let err = prepare_dir(d.path(), false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        let root = prepare_dir(d.path(), true).unwrap();
        assert!(root.join(DIR).join(".gitignore").is_file());
    }

    #[test]
    fn slugify_normalizes_cleanly() {
        assert_eq!(slugify("My Voxel_Game!"), "my-voxel-game");
        assert_eq!(slugify("___"), "project");
    }
}
