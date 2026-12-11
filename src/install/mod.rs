//! `estado install` / `uninstall`: edits the user's agent config, always backed up first.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod ops;
pub mod server;

use crate::store::CmdError;
use serde_json::Value;
use similar::TextDiff;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Claude,
    Codex,
    Antigravity,
    /// `estado serve` as a user service (never detected: asked for with `--server`).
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
            // Plain Gemini CLI also uses ~/.gemini: only Antigravity's own folders count.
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
        }
    }
}

/// Follow-up steps the user has to do by hand, printed after a run.
pub fn notes(t: Target, installing: bool, home: &Path) -> Vec<String> {
    match t {
        Target::Claude => Vec::new(),
        Target::Codex if installing => codex::notes(home),
        Target::Codex => Vec::new(),
        Target::Antigravity => antigravity::notes(installing),
        Target::Server => server::notes(installing, home),
    }
}

/// Ops for a target.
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
    /// One line per file, plus diffs on a dry run; printed to stdout.
    pub messages: Vec<String>,
    /// Why a target was skipped; printed to stderr.
    pub errors: Vec<String>,
    /// True when something was skipped (exit 3).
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

fn io(path: &Path, what: &str, e: std::io::Error) -> CmdError {
    CmdError::Io(format!("cannot {what} {}: {e}", path.display()))
}

fn read_opt(path: &Path) -> Result<Option<String>, CmdError> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(path, "read", e)),
    }
}

/// Compute what one op would do. `Ok(Err(msg))`: the file can't be edited safely.
fn plan(op: &Op) -> Result<Result<Plan, String>, CmdError> {
    Ok(Ok(match op {
        Op::WriteFile { path, content } => Plan::Write {
            old: read_opt(path)?,
            path: path.clone(),
            new: content.clone(),
        },
        Op::UpsertBlock { path, block } => {
            let old = read_opt(path)?;
            if !ops::markers_balanced(old.as_deref().unwrap_or("")) {
                return Ok(Err(unbalanced(path)));
            }
            let new = ops::upsert_block(old.as_deref().unwrap_or(""), block);
            Plan::Write {
                path: path.clone(),
                old,
                new,
            }
        }
        Op::RemoveBlock { path } => {
            let Some(old) = read_opt(path)? else {
                return Ok(Ok(Plan::Remove {
                    path: PathBuf::new(),
                }));
            };
            if !ops::markers_balanced(&old) {
                return Ok(Err(unbalanced(path)));
            }
            let new = ops::remove_block(&old);
            Plan::Write {
                path: path.clone(),
                old: Some(old),
                new,
            }
        }
        Op::EditJson { path, edit } => {
            let old = read_opt(path)?;
            let mut v: Value = match old.as_deref() {
                None => Value::Object(Default::default()),
                Some(t) if t.trim().is_empty() => Value::Object(Default::default()),
                Some(t) => match serde_json::from_str(t) {
                    Ok(v) => v,
                    Err(_) => {
                        return Ok(Err(format!(
                            "{} is not valid JSON; left untouched",
                            path.display()
                        )));
                    }
                },
            };
            let uninstalling = edit.is_uninstall();
            if old.is_none() && uninstalling {
                return Ok(Ok(Plan::Remove {
                    path: PathBuf::new(),
                }));
            }
            if let Err(why) = edit.apply(&mut v) {
                return Ok(Err(format!("{}: {why}; left untouched", path.display())));
            }
            let new = match &old {
                Some(text) if serde_json::from_str::<Value>(text).ok().as_ref() == Some(&v) => {
                    text.clone()
                }
                _ => {
                    let mut n = serde_json::to_string_pretty(&v).expect("json serializes");
                    n.push('\n');
                    n
                }
            };
            Plan::Write {
                path: path.clone(),
                old,
                new,
            }
        }
        Op::RemovePath { path } => Plan::Remove { path: path.clone() },
        Op::WriteOwned { path, content } => {
            let old = read_opt(path)?;
            if old.as_deref().is_some_and(|t| !t.contains(MANAGED)) {
                return Ok(Err(format!(
                    "{} exists and isn't managed by estado; left untouched",
                    path.display()
                )));
            }
            Plan::Write {
                path: path.clone(),
                old,
                new: content.clone(),
            }
        }
        Op::RemoveOwned { path } => {
            let ours = read_opt(path)?.is_some_and(|t| t.contains(MANAGED));
            Plan::Remove {
                path: if ours { path.clone() } else { PathBuf::new() },
            }
        }
    }))
}

fn unbalanced(path: &Path) -> String {
    format!(
        "{} has unbalanced estado markers; left untouched",
        path.display()
    )
}

fn files_under(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        if let Ok(rd) = fs::read_dir(path) {
            let mut kids: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            kids.sort();
            for k in kids {
                files_under(&k, out);
            }
        }
    } else if path.is_file() {
        out.push(path.to_path_buf());
    }
}

fn diff(path: &Path, old: &str, new: &str) -> String {
    let (a, b) = (
        format!("a/{}", path.display()),
        format!("b/{}", path.display()),
    );
    TextDiff::from_lines(old, new)
        .unified_diff()
        .header(&a, &b)
        .to_string()
}

/// Copy `path` to `<home>/.estado/backups/<stamp>/<path relative to home>`; never overwrites.
fn backup(path: &Path, home: &Path, stamp: &str) -> Result<PathBuf, CmdError> {
    let rel = path
        .strip_prefix(home)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| PathBuf::from(path.file_name().unwrap_or_default()));
    let base = home.join(".estado").join("backups");
    let mut n = 1;
    loop {
        let dir = if n == 1 {
            stamp.to_string()
        } else {
            format!("{stamp}-{n}")
        };
        let dest = base.join(dir).join(&rel);
        if !dest.exists() {
            fs::create_dir_all(dest.parent().expect("has parent"))
                .map_err(|e| io(&dest, "create folder for", e))?;
            fs::copy(path, &dest).map_err(|e| io(path, "back up", e))?;
            return Ok(base.join(
                dest.strip_prefix(&base)
                    .unwrap()
                    .components()
                    .next()
                    .unwrap(),
            ));
        }
        n += 1;
    }
}

/// Write via a temp file in the folder of the real target (a symlink is followed, not
/// replaced), created with the target's mode, then rename.
fn write_atomic(path: &Path, content: &str) -> Result<(), CmdError> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let real = if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        fs::canonicalize(path).map_err(|e| io(path, "resolve", e))?
    } else {
        path.to_path_buf()
    };
    let parent = real.parent().expect("has parent");
    fs::create_dir_all(parent).map_err(|e| io(parent, "create folder", e))?;
    let tmp = parent.join(format!(
        ".{}.estado-tmp",
        real.file_name().unwrap_or_default().to_string_lossy()
    ));
    let _ = fs::remove_file(&tmp);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(
        fs::metadata(&real)
            .map(|m| m.permissions().mode() & 0o7777)
            .unwrap_or(0o644),
    );
    #[cfg(unix)]
    let mode = fs::metadata(&real).map(|m| m.permissions().mode() & 0o7777);
    let result = opts.open(&tmp).and_then(|mut f| {
        // The creation mode is masked by the umask; set the exact original mode.
        #[cfg(unix)]
        if let Ok(m) = mode {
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
pub fn apply(ops: &[Op], home: &Path, stamp: &str, dry_run: bool) -> Result<Report, CmdError> {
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
        report.errors.push(e.to_string());
        report.failed = true;
    }
    for d in backup_dirs {
        report.messages.push(format!("backup  {}", d.display()));
    }
    Ok(report)
}

/// Do the planned writes. On error the report keeps the lines for what already changed.
fn run_plans(
    plans: Vec<Plan>,
    home: &Path,
    stamp: &str,
    dry_run: bool,
    report: &mut Report,
    backup_dirs: &mut Vec<PathBuf>,
) -> Result<(), CmdError> {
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
                        .push(diff(&path, old.as_deref().unwrap_or(""), &new));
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
                    for f in &files {
                        let old = fs::read_to_string(f).unwrap_or_default();
                        report.messages.push(diff(f, &old, ""));
                    }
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
