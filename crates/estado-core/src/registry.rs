use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn file(home: &Path) -> PathBuf {
    home.join(".estado").join("projects")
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
    use std::io::Write;
    if list(home).iter().any(|p| p == root) {
        return Ok(false);
    }
    fs::create_dir_all(home.join(".estado"))?;
    let mut f = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file(home))?;
    f.write_all(format!("{}\n", root.display()).as_bytes())?;
    Ok(true)
}

pub fn forget(home: &Path, root: &Path) -> io::Result<()> {
    let all = list(home);
    if !all.iter().any(|p| p == root) {
        return Ok(());
    }
    let mut out = String::new();
    for p in all.iter().filter(|p| *p != root) {
        out.push_str(&format!("{}\n", p.display()));
    }
    fs::write(file(home), out)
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
