//! Isolated git worktree manager for local_git & github worker/reviewer sessions
//! (Phase 2b / 77.5).
//!
//! Creates worker worktrees at `<base_dir>/<project_id>/<slug>` on `estado/t-<code>-<slug>`
//! branches and unbiased detached-HEAD reviewer worktrees at `<commit_sha>`.
//! Preserves dirty worktrees by default during pruning so crashed work is never lost.

use crate::error::{RunnerError, RunnerResult};
use estado_core::git as core_git;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Maximum length of the sanitized task title slug segment.
const MAX_TITLE_SLUG_LEN: usize = 40;

/// Metadata for a provisioned worker or reviewer worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeHandle {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head_sha: String,
    pub detached: bool,
    pub reused: bool,
}

/// Summary of an existing worktree under `<base_dir>/<project_id>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub slug: String,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head_sha: Option<String>,
    pub dirty: bool,
}

/// Result of [`WorktreeManager::prune_worktrees`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    pub removed: Vec<PathBuf>,
    pub preserved_dirty: Vec<PathBuf>,
    pub skipped_errors: Vec<(PathBuf, String)>,
}

/// Manages isolated git worktrees under `base_dir` (default `~/.estado/worktrees`).
#[derive(Clone, Debug)]
pub struct WorktreeManager {
    pub base_dir: PathBuf,
}

impl WorktreeManager {
    /// Construct a manager rooted at an explicit `base_dir` (e.g., `tempdir` in tests).
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
        }
    }

    /// Construct a manager rooted at `~/.estado/worktrees`.
    pub fn default_home() -> RunnerResult<Self> {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| RunnerError::Worktree("HOME environment variable is not set".into()))?;
        Ok(Self::new(
            PathBuf::from(home).join(".estado").join("worktrees"),
        ))
    }

    /// Ensure an isolated worker worktree exists at `<base_dir>/<project_id>/<slug>`
    /// checked out on branch `estado/t-<code_slug>-<title_slug>`.
    pub fn ensure_worker_worktree(
        &self,
        repo_root: &Path,
        project_id: &str,
        task_code: &str,
        title: &str,
        base_ref: &str,
    ) -> RunnerResult<WorktreeHandle> {
        if !core_git::is_repo(repo_root) {
            return Err(RunnerError::Worktree(format!(
                "{} is not a git repository",
                repo_root.display()
            )));
        }

        let branch = branch_name_for_task(task_code, title);
        let slug = branch
            .strip_prefix("estado/")
            .unwrap_or(&branch)
            .to_string();
        let project_dir = self.project_dir(project_id);
        std::fs::create_dir_all(&project_dir)?;
        let wt_path = project_dir.join(&slug);

        if wt_path.exists() && core_git::is_repo(&wt_path) {
            let head_sha = head_sha(&wt_path)?;
            let current_branch = current_branch(&wt_path);
            tracing::debug!(
                project_id,
                task_code,
                path = %wt_path.display(),
                head_sha = %head_sha,
                "reused worker worktree"
            );
            return Ok(WorktreeHandle {
                path: wt_path,
                branch: current_branch.or(Some(branch)),
                head_sha,
                detached: false,
                reused: true,
            });
        }

        let wt_str = path_to_str(&wt_path)?;
        let branch_ref = format!("refs/heads/{branch}");
        let branch_exists = run_git_checked(
            repo_root,
            &["show-ref", "--verify", "--quiet", &branch_ref],
            true,
        )
        .is_ok();

        if branch_exists {
            run_git_checked(repo_root, &["worktree", "add", wt_str, &branch], false)?;
        } else {
            run_git_checked(
                repo_root,
                &["worktree", "add", "-b", &branch, wt_str, base_ref],
                false,
            )?;
        }

        let head_sha = head_sha(&wt_path)?;
        tracing::info!(
            project_id,
            task_code,
            branch = %branch,
            path = %wt_path.display(),
            head_sha = %head_sha,
            branch_existed = branch_exists,
            "created worker worktree"
        );
        Ok(WorktreeHandle {
            path: wt_path,
            branch: Some(branch),
            head_sha,
            detached: false,
            reused: false,
        })
    }

    /// Ensure an isolated **detached-HEAD** reviewer worktree exists at `commit_sha`
    /// for unbiased read-only review.
    pub fn ensure_reviewer_worktree(
        &self,
        repo_root: &Path,
        project_id: &str,
        task_code: &str,
        commit_sha: &str,
    ) -> RunnerResult<WorktreeHandle> {
        if !core_git::is_repo(repo_root) {
            return Err(RunnerError::Worktree(format!(
                "{} is not a git repository",
                repo_root.display()
            )));
        }

        let resolved_sha = run_git_stdout(
            repo_root,
            &["rev-parse", "--verify", &format!("{commit_sha}^{{commit}}")],
            true,
        )?;
        let short_sha: String = resolved_sha.chars().take(10).collect();
        let code_slug = sanitize_slug(task_code, 16);
        let slug = if code_slug.is_empty() {
            format!("review-{short_sha}")
        } else {
            format!("review-t-{code_slug}-{short_sha}")
        };

        let project_dir = self.project_dir(project_id);
        std::fs::create_dir_all(&project_dir)?;
        let wt_path = project_dir.join(&slug);

        if wt_path.exists() && core_git::is_repo(&wt_path) {
            let current_sha = head_sha(&wt_path)?;
            if current_sha != resolved_sha && !is_dirty(&wt_path)? {
                run_git_checked(&wt_path, &["checkout", "--detach", &resolved_sha], false)?;
            }
            let head_sha = head_sha(&wt_path)?;
            tracing::debug!(
                project_id,
                task_code,
                path = %wt_path.display(),
                head_sha = %head_sha,
                "reused reviewer worktree"
            );
            return Ok(WorktreeHandle {
                path: wt_path,
                branch: None,
                head_sha,
                detached: true,
                reused: true,
            });
        }

        let wt_str = path_to_str(&wt_path)?;
        run_git_checked(
            repo_root,
            &["worktree", "add", "--detach", wt_str, &resolved_sha],
            false,
        )?;

        let head_sha = head_sha(&wt_path)?;
        tracing::info!(
            project_id,
            task_code,
            path = %wt_path.display(),
            head_sha = %head_sha,
            "created detached reviewer worktree"
        );
        Ok(WorktreeHandle {
            path: wt_path,
            branch: None,
            head_sha,
            detached: true,
            reused: false,
        })
    }

    /// Check whether a worktree has uncommitted tracked or untracked changes.
    pub fn is_dirty(&self, worktree_path: &Path) -> RunnerResult<bool> {
        is_dirty(worktree_path)
    }

    /// List managed worktrees under `<base_dir>/<project_id>`.
    pub fn list_worktrees(&self, project_id: &str) -> RunnerResult<Vec<WorktreeInfo>> {
        let project_dir = self.project_dir(project_id);
        if !project_dir.exists() {
            return Ok(Vec::new());
        }

        let mut infos = Vec::new();
        for entry in std::fs::read_dir(&project_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let slug = entry.file_name().to_string_lossy().into_owned();
            let branch = current_branch(&path);
            let head_sha = head_sha(&path).ok().or_else(|| core_git::head_short(&path));
            let dirty = if core_git::is_repo(&path) {
                is_dirty(&path).unwrap_or(true)
            } else {
                true
            };
            infos.push(WorktreeInfo {
                slug,
                path,
                branch,
                head_sha,
                dirty,
            });
        }
        infos.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(infos)
    }

    /// Prune managed worktrees for `project_id`.
    ///
    /// Preserves dirty worktrees when `force_dirty == false` so uncommitted crashed work
    /// is never lost. When `force_dirty == true`, forces removal of dirty worktrees too.
    pub fn prune_worktrees(
        &self,
        repo_root: &Path,
        project_id: &str,
        force_dirty: bool,
    ) -> RunnerResult<PruneReport> {
        let mut report = PruneReport::default();
        let list = self.list_worktrees(project_id)?;

        for info in list {
            if info.dirty && !force_dirty {
                report.preserved_dirty.push(info.path);
                continue;
            }

            let wt_str = match path_to_str(&info.path) {
                Ok(s) => s,
                Err(e) => {
                    report.skipped_errors.push((info.path, e.to_string()));
                    continue;
                }
            };

            let remove_res = if force_dirty {
                run_git_checked(repo_root, &["worktree", "remove", "--force", wt_str], false)
            } else {
                run_git_checked(repo_root, &["worktree", "remove", wt_str], false)
            };

            match remove_res {
                Ok(_) => report.removed.push(info.path),
                Err(err) => {
                    // Fallback if directory was orphaned outside git worktree metadata.
                    if !core_git::is_repo(&info.path) && std::fs::remove_dir_all(&info.path).is_ok()
                    {
                        report.removed.push(info.path);
                    } else {
                        tracing::warn!(
                            project_id,
                            path = %info.path.display(),
                            error = %err,
                            "failed to remove worktree during prune"
                        );
                        report.skipped_errors.push((info.path, err.to_string()));
                    }
                }
            }
        }

        let _ = run_git_checked(repo_root, &["worktree", "prune"], false);
        tracing::info!(
            project_id,
            force_dirty,
            removed = report.removed.len(),
            preserved_dirty = report.preserved_dirty.len(),
            skipped_errors = report.skipped_errors.len(),
            "pruned project worktrees"
        );
        Ok(report)
    }

    fn project_dir(&self, project_id: &str) -> PathBuf {
        let safe_project = sanitize_slug(project_id, 64);
        let dir_name = if safe_project.is_empty() {
            "default".to_string()
        } else {
            safe_project
        };
        self.base_dir.join(dir_name)
    }
}

/// Build the canonical sanitized branch name `estado/t-<code_slug>-<title_slug>`.
pub fn branch_name_for_task(task_code: &str, title: &str) -> String {
    let code_slug = sanitize_slug(task_code, 16);
    let title_slug = sanitize_slug(title, MAX_TITLE_SLUG_LEN);
    match (code_slug.is_empty(), title_slug.is_empty()) {
        (true, true) => "estado/t-work".to_string(),
        (false, true) => format!("estado/t-{code_slug}"),
        (true, false) => format!("estado/t-{title_slug}"),
        (false, false) => format!("estado/t-{code_slug}-{title_slug}"),
    }
}

/// Return `true` when `worktree_path` has uncommitted tracked or untracked changes.
pub fn is_dirty(worktree_path: &Path) -> RunnerResult<bool> {
    if !core_git::is_repo(worktree_path) {
        return Err(RunnerError::Worktree(format!(
            "{} is not a git worktree",
            worktree_path.display()
        )));
    }
    let out = run_git_stdout(
        worktree_path,
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--",
            ":(top,exclude).estado",
        ],
        true,
    )?;
    Ok(!out.trim().is_empty())
}

fn head_sha(dir: &Path) -> RunnerResult<String> {
    run_git_stdout(dir, &["rev-parse", "HEAD"], true)
}

fn current_branch(dir: &Path) -> Option<String> {
    let name = run_git_stdout(dir, &["rev-parse", "--abbrev-ref", "HEAD"], true).ok()?;
    if name.is_empty() || name == "HEAD" {
        None
    } else {
        Some(name)
    }
}

fn sanitize_slug(raw: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

fn path_to_str(path: &Path) -> RunnerResult<&str> {
    path.to_str()
        .ok_or_else(|| RunnerError::Worktree(format!("non-UTF-8 path: {}", path.display())))
}

fn exec_git(bin: &str, dir: &Path, args: &[&str], optional_locks: bool) -> std::io::Result<Output> {
    let mut cmd = Command::new(bin);
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if optional_locks {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    cmd.output()
}

fn run_git_checked(dir: &Path, args: &[&str], optional_locks: bool) -> RunnerResult<Output> {
    let out = exec_git("git", dir, args, optional_locks)
        .map_err(|e| RunnerError::Worktree(format!("failed to launch git: {e}")))?;
    if out.status.success() {
        return Ok(out);
    }

    // Mirror estado-core::git's macOS CLT fallback when `/usr/bin/git` hits an
    // xcode-select sandbox restriction.
    #[cfg(target_os = "macos")]
    if out.stderr.windows(12).any(|w| w == b"xcode-select") {
        let clt = "/Library/Developer/CommandLineTools/usr/bin/git";
        if let Ok(retry) = exec_git(clt, dir, args, optional_locks) {
            if retry.status.success() {
                return Ok(retry);
            }
            let stderr = String::from_utf8_lossy(&retry.stderr).trim().to_string();
            return Err(RunnerError::Worktree(format!(
                "git {} failed: {stderr}",
                args.join(" ")
            )));
        }
    }

    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(RunnerError::Worktree(format!(
        "git {} failed: {stderr}",
        args.join(" ")
    )))
}

fn run_git_stdout(dir: &Path, args: &[&str], optional_locks: bool) -> RunnerResult<String> {
    let out = run_git_checked(dir, args, optional_locks)?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
