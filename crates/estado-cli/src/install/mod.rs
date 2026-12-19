//! `estado install` / `uninstall`: installs embedded skill, rules, hooks, and allowlists
//! for Antigravity, Claude Code, Codex, and optional `--server` service — always backed up first.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod guardrails;
pub mod ops;
pub mod server;

use crate::session::{CliError, CliResult};
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Claude,
    Codex,
    Antigravity,
    /// `estado serve` as a user service (never auto-detected; opt-in via `--server`).
    Server,
}

impl Target {
    pub fn name(self) -> &'static str {
        match self {
            Target::Claude => "claude",
            Target::Codex => "codex",
            Target::Antigravity => "antigravity",
            Target::Server => "server",
        }
    }
}

/// Agents whose config folder exists under `home`.
pub fn detect(home: &Path) -> Vec<Target> {
    [(Target::Claude, ".claude"), (Target::Codex, ".codex")]
        .into_iter()
        .filter(|(_, d)| home.join(d).is_dir())
        .map(|(t, _)| t)
        .chain(
            ["antigravity", "antigravity-cli", "config"]
                .iter()
                .any(|d| home.join(".gemini").join(d).is_dir())
                .then_some(Target::Antigravity),
        )
        .collect()
}

#[derive(Clone, Debug)]
pub enum JsonEdit {
    ClaudeInstall { exe: PathBuf },
    ClaudeUninstall,
    CodexInstall { exe: PathBuf },
    CodexUninstall,
    AntigravityHooksInstall { exe: PathBuf },
    AntigravityHooksUninstall,
    AntigravityCliAllow,
    AntigravityCliUnallow,
    ClaudeProjectGuardrails { deny_entries: Vec<String> },
}

#[derive(Clone, Debug)]
pub enum Op {
    WriteFile {
        path: PathBuf,
        content: String,
    },
    UpsertBlock {
        path: PathBuf,
        block: String,
    },
    RemoveBlock {
        path: PathBuf,
    },
    EditJson {
        path: PathBuf,
        edit: JsonEdit,
    },
    RemovePath {
        path: PathBuf,
    },
    /// A file estado owns: written only if absent or carrying the `MANAGED` header.
    WriteOwned {
        path: PathBuf,
        content: String,
    },
    /// Removes an owned file, only if it carries the header.
    RemoveOwned {
        path: PathBuf,
    },
}

/// Header text that marks a file as estado's own.
pub const MANAGED: &str = "managed by estado install";

impl JsonEdit {
    fn is_uninstall(&self) -> bool {
        matches!(
            self,
            JsonEdit::ClaudeUninstall
                | JsonEdit::CodexUninstall
                | JsonEdit::AntigravityHooksUninstall
                | JsonEdit::AntigravityCliUnallow
        )
    }

    fn apply(&self, v: &mut Value) -> Result<(), String> {
        match self {
            JsonEdit::ClaudeInstall { exe } => claude::install(v, exe),
            JsonEdit::ClaudeUninstall => claude::uninstall(v),
            JsonEdit::CodexInstall { exe } => codex::install(v, exe),
            JsonEdit::CodexUninstall => codex::uninstall(v),
            JsonEdit::AntigravityHooksInstall { exe } => antigravity::hooks_install(v, exe),
            JsonEdit::AntigravityHooksUninstall => antigravity::hooks_uninstall(v),
            JsonEdit::AntigravityCliAllow => antigravity::cli_allow(v),
            JsonEdit::AntigravityCliUnallow => antigravity::cli_unallow(v),
            JsonEdit::ClaudeProjectGuardrails { deny_entries } => {
                guardrails::apply_claude_deny_rules(v, deny_entries)
            }
        }
    }
}

pub fn notes(t: Target, installing: bool, home: &Path) -> Vec<String> {
    match t {
        Target::Claude => Vec::new(),
        Target::Codex if installing => codex::notes(home),
        Target::Codex => Vec::new(),
        Target::Antigravity => antigravity::notes(installing),
        Target::Server => server::notes(installing),
    }
}

pub fn install_ops(t: Target, home: &Path, exe: &Path) -> Vec<Op> {
    match t {
        Target::Claude => claude::install_ops(home, exe),
        Target::Codex => codex::install_ops(home, exe),
        Target::Antigravity => antigravity::install_ops(home, exe),
        Target::Server => server::install_ops(home, exe),
    }
}

pub fn uninstall_ops(t: Target, home: &Path) -> Vec<Op> {
    match t {
        Target::Claude => claude::uninstall_ops(home),
        Target::Codex => codex::uninstall_ops(home),
        Target::Antigravity => antigravity::uninstall_ops(home),
        Target::Server => server::uninstall_ops(home),
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub messages: Vec<String>,
    pub errors: Vec<String>,
    pub failed: bool,
}

enum Plan {
    Write {
        path: PathBuf,
        old: Option<String>,
        new: String,
    },
    Remove {
        path: PathBuf,
    },
}

fn io(path: &Path, what: &str, e: std::io::Error) -> CliError {
    CliError::msg(format!("cannot {what} {}: {e}", path.display()))
}

fn read_opt(path: &Path) -> CliResult<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(path, "read", e)),
    }
}

fn is_managed(content: &str) -> bool {
    content.lines().take(6).any(|l| l.contains(MANAGED))
}

fn plan(op: &Op) -> CliResult<Result<Plan, String>> {
    match op {
        Op::WriteFile { path, content } => {
            let old = read_opt(path)?;
            Ok(Ok(Plan::Write {
                path: path.clone(),
                old,
                new: content.clone(),
            }))
        }
        Op::WriteOwned { path, content } => {
            let old = read_opt(path)?;
            if let Some(ref text) = old
                && !is_managed(text)
            {
                return Ok(Err(format!(
                    "{} exists and is not managed by estado; leaving it untouched",
                    path.display()
                )));
            }
            Ok(Ok(Plan::Write {
                path: path.clone(),
                old,
                new: content.clone(),
            }))
        }
        Op::RemoveOwned { path } => {
            let Some(text) = read_opt(path)? else {
                return Ok(Ok(Plan::Remove {
                    path: PathBuf::new(),
                }));
            };
            if !is_managed(&text) {
                return Ok(Err(format!(
                    "{} is not managed by estado; leaving it untouched",
                    path.display()
                )));
            }
            Ok(Ok(Plan::Remove { path: path.clone() }))
        }
        Op::RemovePath { path } => Ok(Ok(Plan::Remove { path: path.clone() })),
        Op::UpsertBlock { path, block } => {
            let old = read_opt(path)?;
            let existing = old.as_deref().unwrap_or("");
            if !ops::markers_balanced(existing) {
                return Ok(Err(format!(
                    "{} has stray estado markers; fix it by hand",
                    path.display()
                )));
            }
            let new = ops::upsert_block(existing, block);
            Ok(Ok(Plan::Write {
                path: path.clone(),
                old,
                new,
            }))
        }
        Op::RemoveBlock { path } => {
            let Some(old) = read_opt(path)? else {
                return Ok(Ok(Plan::Remove {
                    path: PathBuf::new(),
                }));
            };
            if !ops::markers_balanced(&old) {
                return Ok(Err(format!(
                    "{} has stray estado markers; fix it by hand",
                    path.display()
                )));
            }
            let new = ops::remove_block(&old);
            if new.trim().is_empty() && !old.trim().is_empty() {
                Ok(Ok(Plan::Remove { path: path.clone() }))
            } else {
                Ok(Ok(Plan::Write {
                    path: path.clone(),
                    old: Some(old),
                    new,
                }))
            }
        }
        Op::EditJson { path, edit } => {
            let old = read_opt(path)?;
            if old.is_none() && edit.is_uninstall() {
                return Ok(Ok(Plan::Remove {
                    path: PathBuf::new(),
                }));
            }
            let mut value: Value = match &old {
                Some(text) if !text.trim().is_empty() => match serde_json::from_str(text) {
                    Ok(v) => v,
                    Err(e) => {
                        return Ok(Err(format!("{} is not valid JSON: {e}", path.display())));
                    }
                },
                _ => serde_json::json!({}),
            };
            if let Err(msg) = edit.apply(&mut value) {
                return Ok(Err(format!("{}: {msg}", path.display())));
            }
            let mut new = serde_json::to_string_pretty(&value)
                .map_err(|e| CliError::msg(format!("serialize JSON: {e}")))?;
            new.push('\n');
            Ok(Ok(Plan::Write {
                path: path.clone(),
                old,
                new,
            }))
        }
    }
}

fn simple_diff(path: &Path, old: &str, new: &str) -> String {
    let mut out = format!("--- {}\n+++ {}\n", path.display(), path.display());
    for line in old.lines() {
        out.push('-');
        out.push_str(line);
        out.push('\n');
    }
    for line in new.lines() {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn files_under(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        out.push(path.to_path_buf());
    } else if path.is_dir()
        && let Ok(rd) = fs::read_dir(path)
    {
        for entry in rd.flatten() {
            files_under(&entry.path(), out);
        }
    }
}

fn backup(path: &Path, home: &Path, stamp: &str) -> CliResult<PathBuf> {
    let backup_root = home.join(".estado").join("backups").join(stamp);
    let rel = path.strip_prefix(home).unwrap_or(path);
    let rel = rel.strip_prefix("/").unwrap_or(rel);
    let dst = backup_root.join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| io(parent, "create backup folder", e))?;
    }
    fs::copy(path, &dst).map_err(|e| io(&dst, "write backup", e))?;
    Ok(backup_root)
}

fn write_atomic(path: &Path, content: &str) -> CliResult<()> {
    let real = if path.is_symlink() {
        fs::canonicalize(path).map_err(|e| io(path, "resolve", e))?
    } else {
        path.to_path_buf()
    };
    let parent = real
        .parent()
        .ok_or_else(|| CliError::msg(format!("path has no parent: {}", real.display())))?;
    fs::create_dir_all(parent).map_err(|e| io(parent, "create folder", e))?;
    let tmp = parent.join(format!(
        ".{}.estado-tmp",
        real.file_name().unwrap_or_default().to_string_lossy()
    ));
    let _ = fs::remove_file(&tmp);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(&real).map(|m| m.permissions().mode() & 0o7777)
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode.as_ref().copied().unwrap_or(0o644));
    }
    let result = opts.open(&tmp).and_then(|mut f| {
        #[cfg(unix)]
        if let Ok(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(m))?;
        }
        f.write_all(content.as_bytes()).and_then(|_| f.sync_all())
    });
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(io(&tmp, "write", e));
    }
    fs::rename(&tmp, &real).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        io(&real, "replace", e)
    })
}

/// Apply the ops of one target. Nothing is written unless every op can be planned first.
pub fn apply(ops: &[Op], home: &Path, stamp: &str, dry_run: bool) -> CliResult<Report> {
    let mut report = Report::default();
    let mut plans = Vec::new();
    for op in ops {
        match plan(op)? {
            Ok(p) => plans.push(p),
            Err(msg) => {
                report.errors.push(msg);
                report.failed = true;
            }
        }
    }
    if report.failed {
        return Ok(report);
    }
    let mut backup_dirs: Vec<PathBuf> = Vec::new();
    if let Err(e) = run_plans(plans, home, stamp, dry_run, &mut report, &mut backup_dirs) {
        report.errors.push(e.message);
        report.failed = true;
    }
    for d in backup_dirs {
        report.messages.push(format!("backup  {}", d.display()));
    }
    Ok(report)
}

fn run_plans(
    plans: Vec<Plan>,
    home: &Path,
    stamp: &str,
    dry_run: bool,
    report: &mut Report,
    backup_dirs: &mut Vec<PathBuf>,
) -> CliResult<()> {
    let note_backup = |d: PathBuf, dirs: &mut Vec<PathBuf>| {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    };
    for p in plans {
        match p {
            Plan::Write { path, old, new } => {
                if old.as_deref() == Some(new.as_str()) {
                    report
                        .messages
                        .push(format!("unchanged  {}", path.display()));
                    continue;
                }
                let verb = if old.is_some() { "updated" } else { "created" };
                if dry_run {
                    report
                        .messages
                        .push(format!("would be {verb}  {}", path.display()));
                    report
                        .messages
                        .push(simple_diff(&path, old.as_deref().unwrap_or(""), &new));
                    continue;
                }
                if old.is_some() {
                    let d = backup(&path, home, stamp)?;
                    note_backup(d, backup_dirs);
                }
                write_atomic(&path, &new)?;
                report.messages.push(format!("{verb}  {}", path.display()));
            }
            Plan::Remove { path } => {
                if path.as_os_str().is_empty() || !path.exists() {
                    continue;
                }
                let mut files = Vec::new();
                files_under(&path, &mut files);
                if dry_run {
                    report
                        .messages
                        .push(format!("would be removed  {}", path.display()));
                    continue;
                }
                for f in &files {
                    let d = backup(f, home, stamp)?;
                    note_backup(d, backup_dirs);
                }
                if path.is_dir() {
                    fs::remove_dir_all(&path).map_err(|e| io(&path, "remove", e))?;
                } else {
                    fs::remove_file(&path).map_err(|e| io(&path, "remove", e))?;
                }
                report.messages.push(format!("removed  {}", path.display()));
            }
        }
    }
    Ok(())
}

pub fn run_install(
    installing: bool,
    claude_flag: bool,
    codex_flag: bool,
    antigravity_flag: bool,
    server_flag: bool,
    dry_run: bool,
) -> CliResult<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| CliError::msg("HOME is not set"))?;
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("estado"));

    let mut targets = Vec::new();
    if claude_flag {
        targets.push(Target::Claude);
    }
    if codex_flag {
        targets.push(Target::Codex);
    }
    if antigravity_flag {
        targets.push(Target::Antigravity);
    }
    if server_flag {
        targets.push(Target::Server);
    }
    if targets.is_empty() {
        targets = detect(&home);
        if targets.is_empty() {
            return Err(CliError::msg(
                "no supported AI tool folders (~/.claude, ~/.codex, ~/.gemini) detected; pass --claude, --codex, --antigravity, or --service explicitly",
            ));
        }
    }

    let stamp = format!("v2-{}", estado_core::clock::now_ms());
    let mut any_failed = false;

    for target in &targets {
        let target = *target;
        println!("[{}]", target.name());
        let ops = if installing {
            install_ops(target, &home, &exe)
        } else {
            uninstall_ops(target, &home)
        };
        let report = apply(&ops, &home, &stamp, dry_run)?;
        for msg in &report.messages {
            println!("  {msg}");
        }
        for err in &report.errors {
            eprintln!("  error: {err}");
        }
        if report.failed {
            any_failed = true;
        } else if !dry_run {
            for note in notes(target, installing, &home) {
                println!("  note: {note}");
            }
        }
    }

    // If installing inside a repo with `.estado/harness.yaml`, compile `deny_rules` & `sandbox` (#156).
    if installing
        && let Ok(cwd) = std::env::current_dir()
        && let Some((repo_root, spec)) = guardrails::find_and_load_harness(&cwd)?
    {
        let g_ops = guardrails::guardrail_ops(&repo_root, &home, &targets, &spec);
        if !g_ops.is_empty() {
            println!("[harness guardrails]");
            let report = apply(&g_ops, &home, &stamp, dry_run)?;
            for msg in &report.messages {
                println!("  {msg}");
            }
            for err in &report.errors {
                eprintln!("  error: {err}");
            }
            if report.failed {
                any_failed = true;
            }
        }
    }

    if any_failed {
        return Err(CliError::msg(
            "one or more targets had errors; see messages above",
        ));
    }

    if installing && !dry_run {
        println!();
        println!(
            "Next: run `estado login [server-url]` once to pair this machine, then open an agent in any tracked repo."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn install_and_uninstall_all_three_agent_targets_cleanly() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
        fs::create_dir_all(home.join(".gemini/config")).unwrap();

        let detected = detect(home);
        assert_eq!(
            detected,
            vec![Target::Claude, Target::Codex, Target::Antigravity]
        );

        let exe = Path::new("/usr/local/bin/estado");
        for target in detected {
            let ops = install_ops(target, home, exe);
            let rep = apply(&ops, home, "t1", false).unwrap();
            assert!(!rep.failed, "install {:?} failed: {:?}", target, rep.errors);

            // Idempotent second run.
            let rep2 = apply(&ops, home, "t2", false).unwrap();
            assert!(!rep2.failed);
            assert!(
                rep2.messages.iter().all(|m| m.starts_with("unchanged")),
                "expected unchanged on 2nd install for {:?}, got {:?}",
                target,
                rep2.messages
            );

            // Uninstall cleanly.
            let uops = uninstall_ops(target, home);
            let urep = apply(&uops, home, "t3", false).unwrap();
            assert!(
                !urep.failed,
                "uninstall {:?} failed: {:?}",
                target, urep.errors
            );
        }

        assert!(!home.join(".claude/skills/estado").exists());
        assert!(!home.join(".agents/skills/estado").exists());
        assert!(!home.join(".gemini/config/skills/estado").exists());
        assert!(!home.join(".gemini/config/rules/estado.md").exists());
    }
}
