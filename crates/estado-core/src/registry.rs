use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn dir(home: &Path) -> PathBuf {
    home.join(".estado")
}

fn file(home: &Path) -> PathBuf {
    dir(home).join("projects")
}

fn lock_file(home: &Path) -> io::Result<File> {
    fs::create_dir_all(dir(home))?;
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir(home).join("projects.lock"))?;
    let start = Instant::now();
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(TryLockError::WouldBlock) => {
                if start.elapsed() >= Duration::from_secs(5) {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "projects registry is locked",
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

fn write_atomic(home: &Path, content: &str) -> io::Result<()> {
    let d = dir(home);
    fs::create_dir_all(&d)?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = d.join(format!(".projects.tmp-{}-{seq}", std::process::id()));
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    if let Err(e) = f.write_all(content.as_bytes()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, file(home)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub fn list(home: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for l in fs::read_to_string(file(home)).unwrap_or_default().lines() {
        let p = PathBuf::from(l);
        if !l.trim().is_empty() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Returns true if the project was newly registered.
pub fn add(home: &Path, root: &Path) -> io::Result<bool> {
    let _lock = lock_file(home)?;
    let mut all = list(home);
    if all.iter().any(|p| p == root) {
        return Ok(false);
    }
    all.push(root.to_path_buf());
    let mut out = String::new();
    for p in all {
        out.push_str(&format!("{}\n", p.display()));
    }
    write_atomic(home, &out)?;
    Ok(true)
}

pub fn forget(home: &Path, root: &Path) -> io::Result<()> {
    let _lock = lock_file(home)?;
    let all = list(home);
    if !all.iter().any(|p| p == root) {
        return Ok(());
    }
    let mut out = String::new();
    for p in all.iter().filter(|p| *p != root) {
        out.push_str(&format!("{}\n", p.display()));
    }
    write_atomic(home, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_add_dedupes_and_forgets() {
        let d = tempfile::tempdir().unwrap();
        let h = d.path();
        let p = PathBuf::from("/some/proj");
        assert!(add(h, &p).unwrap());
        assert!(!add(h, &p).unwrap());
        assert_eq!(list(h), vec![p.clone()]);
        fs::write(file(h), "/some/proj\n/other\n/some/proj\n").unwrap();
        assert_eq!(list(h), vec![p.clone(), PathBuf::from("/other")]);
        forget(h, &p).unwrap();
        assert_eq!(list(h), vec![PathBuf::from("/other")]);
        forget(h, Path::new("/other")).unwrap();
        assert!(list(h).is_empty());
    }
}
