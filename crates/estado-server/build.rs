use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn collect_files(root: &Path, cur: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
            collect_files(root, &path, out);
        } else if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_slash = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                if let Ok(canon) = fs::canonicalize(&path) {
                    out.push((rel_slash, canon));
                }
            }
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let dist_dir = manifest_dir.join("../../clients/app/dist-web");
    println!("cargo:rerun-if-changed={}", dist_dir.display());

    let mut files = Vec::new();
    if dist_dir.is_dir() {
        collect_files(&dist_dir, &dist_dir, &mut files);
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let out_file = out_dir.join("embedded_web_assets.rs");
    let mut f = fs::File::create(&out_file).expect("create embedded_web_assets.rs");
    writeln!(f, "pub static EMBEDDED_WEB_ASSETS: &[(&str, &[u8])] = &[").unwrap();
    for (rel, abs) in &files {
        let rel_lit = format!("{rel:?}");
        let abs_str = abs.to_string_lossy();
        let abs_lit = format!("{abs_str:?}");
        writeln!(f, "    ({rel_lit}, include_bytes!({abs_lit})),").unwrap();
    }
    writeln!(f, "];").unwrap();
}
