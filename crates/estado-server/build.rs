use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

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

fn watch_tree_and_newest_mtime(path: &Path, newest: &mut Option<SystemTime>) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    println!("cargo:rerun-if-changed={}", path.display());
    if meta.is_file() {
        if let Ok(modified) = meta.modified()
            && newest.is_none_or(|cur| modified > cur)
        {
            *newest = Some(modified);
        }
        return;
    }
    if meta.is_dir()
        && let Ok(rd) = fs::read_dir(path)
    {
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            watch_tree_and_newest_mtime(&entry.path(), newest);
        }
    }
}

fn is_truthy_env(key: &str) -> bool {
    env::var(key)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn find_npm() -> Option<(PathBuf, Option<PathBuf>)> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(if cfg!(windows) { "npm.cmd" } else { "npm" });
            if candidate.is_file() {
                return Some((candidate, Some(dir)));
            }
        }
    }
    if let Ok(home) = env::var("HOME") {
        for rel in [".local/node/bin", ".nvm/current/bin", ".volta/bin"] {
            let dir = PathBuf::from(&home).join(rel);
            let candidate = dir.join("npm");
            if candidate.is_file() {
                return Some((candidate, Some(dir)));
            }
        }
    }
    for sys_dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        let dir = PathBuf::from(sys_dir);
        let candidate = dir.join("npm");
        if candidate.is_file() {
            return Some((candidate, Some(dir)));
        }
    }
    None
}

fn run_npm(app_dir: &Path, npm_bin: &Path, bin_dir: Option<&Path>, args: &[&str]) {
    let mut cmd = Command::new(npm_bin);
    cmd.current_dir(app_dir).args(args);
    if let Some(dir) = bin_dir {
        let mut paths = vec![dir.to_path_buf()];
        if let Some(existing) = env::var_os("PATH") {
            paths.extend(env::split_paths(&existing));
        }
        if let Ok(joined) = env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    let status = cmd.status().unwrap_or_else(|e| {
        panic!(
            "failed to invoke `{} {}` in {}: {e}\nInstall Node.js/npm or set ESTADO_NO_WEB=1 for a headless server build.",
            npm_bin.display(),
            args.join(" "),
            app_dir.display()
        )
    });
    assert!(
        status.success(),
        "`npm {}` failed with status {status} in {}.\nFix the frontend build or set ESTADO_NO_WEB=1 for a headless server build.",
        args.join(" "),
        app_dir.display()
    );
}

fn main() {
    println!("cargo:rerun-if-env-changed=ESTADO_NO_WEB");
    println!("cargo:rerun-if-env-changed=ESTADO_BUILD_WEB");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let app_dir = manifest_dir.join("../../clients/app");
    let dist_dir = app_dir.join("dist-web");
    let dist_index = dist_dir.join("index.html");
    println!("cargo:rerun-if-changed={}", dist_dir.display());

    let skip_web = is_truthy_env("ESTADO_NO_WEB");
    let force_web = is_truthy_env("ESTADO_BUILD_WEB");
    let is_release = env::var("PROFILE").ok().as_deref() == Some("release");

    // Track frontend source inputs so `cargo build --release` rebuilds stale dist-web automatically.
    let mut newest_src: Option<SystemTime> = None;
    if app_dir.is_dir() && !skip_web {
        for rel in [
            "src",
            "public",
            "index.html",
            "package.json",
            "package-lock.json",
            "vite.config.ts",
            "tsconfig.json",
        ] {
            watch_tree_and_newest_mtime(&app_dir.join(rel), &mut newest_src);
        }
    }

    if !skip_web && (is_release || force_web) && app_dir.is_dir() {
        let dist_mtime = fs::metadata(&dist_index)
            .ok()
            .and_then(|m| m.modified().ok());
        let needs_build = match (dist_mtime, newest_src) {
            (None, _) => true,
            (Some(dm), Some(sm)) => sm > dm,
            (Some(_), None) => false,
        };
        if needs_build {
            let (npm_bin, bin_dir) = find_npm().unwrap_or_else(|| {
                panic!(
                    "Embedded Web UI bundle ({}) is missing or out of date, and `npm` was not found in PATH.\n\
                     Install Node.js/npm so Cargo can build the Web UI automatically, build clients/app/dist-web manually, \
                     or set ESTADO_NO_WEB=1 for a headless server build.",
                    dist_dir.display()
                )
            });
            if !app_dir.join("node_modules").is_dir() {
                run_npm(&app_dir, &npm_bin, bin_dir.as_deref(), &["ci"]);
            }
            run_npm(
                &app_dir,
                &npm_bin,
                bin_dir.as_deref(),
                &["run", "build:web"],
            );
        }
        assert!(
            dist_index.is_file(),
            "Embedded Web UI bundle is still missing at {} after build.\n\
             Run `npm --prefix clients/app run build:web` or set ESTADO_NO_WEB=1 for a headless build.",
            dist_index.display()
        );
    } else if !skip_web && !dist_index.is_file() {
        println!(
            "cargo:warning=clients/app/dist-web is missing (dev build will have no embedded Web UI; release builds auto-build it or pass ESTADO_BUILD_WEB=1)."
        );
    }

    let mut files = Vec::new();
    if !skip_web && dist_dir.is_dir() {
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
