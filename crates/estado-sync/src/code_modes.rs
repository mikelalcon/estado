//! Code Modes (`local_git` & `github`), deterministic task branch naming, `checkpoint`, and zero-history `resume`.

use crate::connector::ExternalPullRequest;
use crate::engine::format_task_managed_block;
use crate::error::{SyncError, SyncResult};
use crate::managed_block::{DEFAULT_MANAGED_MAX_BYTES, format_managed_block};
use estado_core::domain::{
    ActorContext, CapsuleEntityKind, CodeMode, ContextCapsule, Decision, Project, Question, Task,
    TestStatus,
};
use estado_core::ids::TaskId;
use estado_core::storage::{CheckpointInput, Storage, UpdateTaskPatch};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::Path;
use std::process::{Command, Stdio};

/// Build a canonical deterministic git branch name: `estado/t-<code_slug>-<title_slug>`.
pub fn task_branch_name(task_code: &str, title: &str) -> String {
    let code_slug = slugify(task_code, 16);
    let title_slug = slugify(title, 40);
    let prefix = if code_slug.is_empty() {
        "estado/t-task".to_string()
    } else {
        format!("estado/t-{code_slug}")
    };
    if title_slug.is_empty() {
        prefix
    } else {
        format!("{prefix}-{title_slug}")
    }
}

fn slugify(raw: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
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

/// Execute `git -C repo_root <args>` with `GIT_OPTIONAL_LOCKS=0` and macOS CLT sandbox fallback.
fn run_git_cmd(repo_root: &Path, args: &[&str]) -> SyncResult<std::process::Output> {
    let run_with = |bin: &str| {
        Command::new(bin)
            .arg("-C")
            .arg(repo_root)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
    };

    let out = run_with("git").map_err(|e| SyncError::Git(format!("failed to invoke git: {e}")))?;
    if out.status.success() {
        return Ok(out);
    }

    #[cfg(target_os = "macos")]
    if out.stderr.windows(12).any(|w| w == b"xcode-select") {
        let clt = "/Library/Developer/CommandLineTools/usr/bin/git";
        if let Ok(retry) = run_with(clt) {
            return Ok(retry);
        }
    }

    Ok(out)
}

fn git_stdout(repo_root: &Path, args: &[&str]) -> SyncResult<String> {
    let out = run_git_cmd(repo_root, args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(SyncError::Git(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckpointOptions {
    pub commit_message: Option<String>,
    pub note: String,
    pub test_status: TestStatus,
    pub test_summary: Option<String>,
    pub remaining_steps: Vec<String>,
    pub pitfalls: Vec<String>,
    pub push_remote: bool,
    pub remote_name: String,
    pub create_draft_pr: bool,
    pub stage_all: bool,
}

impl Default for CheckpointOptions {
    fn default() -> Self {
        Self {
            commit_message: None,
            note: "Checkpoint".into(),
            test_status: TestStatus::Unknown,
            test_summary: None,
            remaining_steps: vec![],
            pitfalls: vec![],
            push_remote: false,
            remote_name: "origin".into(),
            create_draft_pr: false,
            stage_all: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointPlan {
    pub branch: String,
    pub code_mode: CodeMode,
    pub will_push: bool,
    pub will_create_draft_pr: bool,
}

impl CheckpointPlan {
    pub fn from_context(project: &Project, task: &Task, opts: &CheckpointOptions) -> Self {
        let branch = task
            .branch
            .clone()
            .unwrap_or_else(|| task_branch_name(&task.code, &task.title));
        let (will_push, will_create_draft_pr) = match project.code_mode {
            CodeMode::LocalGit => (opts.push_remote, false),
            CodeMode::Github => (true, opts.create_draft_pr && task.pr_url.is_none()),
        };
        Self {
            branch,
            code_mode: project.code_mode,
            will_push,
            will_create_draft_pr,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckpointOutcome {
    pub plan: CheckpointPlan,
    pub branch: String,
    pub commit_sha: Option<String>,
    pub pushed: bool,
    pub pr_url: Option<String>,
    pub files_touched: Vec<String>,
    pub capsule: ContextCapsule,
    /// Fenced managed Markdown block (`<= 8 KiB`) ready for [`crate::engine::SyncEngine::push_task`].
    pub managed_block: String,
}

/// Convenience helper for calling [`run_checkpoint`] without a Draft PR creator (e.g., in `local_git` mode).
pub type NoDraftPrFn =
    fn(String, String, String) -> std::future::Ready<SyncResult<ExternalPullRequest>>;

pub fn no_draft_pr_creator() -> Option<NoDraftPrFn> {
    None
}

/// Execute a task checkpoint enforcing `project.code_mode` (`local_git` or `github`),
/// committing local changes on `estado/t-<code_slug>-<title_slug>`, optionally pushing &
/// creating a Draft PR, recording a canonical `ContextCapsule`, and producing a `<= 8 KiB`
/// managed block for external sync.
pub async fn run_checkpoint<F, Fut>(
    storage: &dyn Storage,
    actor: &ActorContext,
    repo_root: &Path,
    project: &Project,
    task: &Task,
    opts: CheckpointOptions,
    draft_pr_creator: Option<F>,
) -> SyncResult<CheckpointOutcome>
where
    F: FnOnce(String, String, String) -> Fut,
    Fut: Future<Output = SyncResult<ExternalPullRequest>>,
{
    let plan = CheckpointPlan::from_context(project, task, &opts);
    let branch = plan.branch.clone();

    // Ensure repo_root is a git worktree
    let is_wt = git_stdout(repo_root, &["rev-parse", "--is-inside-work-tree"])?;
    if is_wt != "true" {
        return Err(SyncError::Git(format!(
            "{} is not inside a git worktree",
            repo_root.display()
        )));
    }

    // Checkout or create the task branch
    let current_branch =
        git_stdout(repo_root, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    if current_branch != branch {
        let branch_exists = run_git_cmd(
            repo_root,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )?
        .status
        .success();
        if branch_exists {
            git_stdout(repo_root, &["checkout", &branch])?;
        } else {
            git_stdout(repo_root, &["checkout", "-b", &branch])?;
        }
    }

    // Collect touched files before committing
    let status_out = git_stdout(repo_root, &["status", "--porcelain"])?;
    let mut files_touched: Vec<String> = status_out
        .lines()
        .filter(|l| l.len() >= 4)
        .map(|l| l[3..].trim().to_string())
        .collect();

    if opts.stage_all && !files_touched.is_empty() {
        git_stdout(repo_root, &["add", "-A"])?;
    }

    // Commit if there are staged changes
    let has_staged = !run_git_cmd(repo_root, &["diff", "--cached", "--quiet"])?
        .status
        .success();
    if has_staged {
        let msg = opts
            .commit_message
            .clone()
            .unwrap_or_else(|| format!("checkpoint(T{}): {}", task.code, opts.note));
        git_stdout(repo_root, &["commit", "-m", &msg])?;
    }

    let commit_sha = git_stdout(repo_root, &["rev-parse", "HEAD"]).ok();

    // Also include files from HEAD commit if working tree was already clean
    if files_touched.is_empty()
        && let Ok(diff_tree) = git_stdout(
            repo_root,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
        )
    {
        files_touched = diff_tree
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect();
    }

    // Enforce CodeMode push behavior
    let mut pushed = false;
    if plan.will_push {
        let has_remote = run_git_cmd(repo_root, &["remote", "get-url", &opts.remote_name])?
            .status
            .success();
        if has_remote {
            git_stdout(repo_root, &["push", "-u", &opts.remote_name, &branch])?;
            pushed = true;
        } else if project.code_mode == CodeMode::Github && opts.push_remote {
            return Err(SyncError::Git(format!(
                "code_mode=github requires git remote {:?} to push branch {branch}",
                opts.remote_name
            )));
        }
    }

    // Enforce CodeMode Draft PR creation (only in `CodeMode::Github`)
    let mut pr_url = task.pr_url.clone();
    if plan.will_create_draft_pr
        && let Some(creator) = draft_pr_creator
    {
        let pr_title = format!("[T{}] {}", task.code, task.title);
        let pr_body = format!("{}\n\nCheckpoint: {}", task.description, opts.note);
        let pr = creator(pr_title, pr_body, branch.clone()).await?;
        pr_url = Some(pr.url);
    }

    // Persist git/PR coordinates on Task
    let updated_task = storage.update_task(
        actor,
        &task.id,
        UpdateTaskPatch {
            branch: Some(Some(branch.clone())),
            commit_sha: Some(commit_sha.clone()),
            pr_url: Some(pr_url.clone()),
            ..UpdateTaskPatch::default()
        },
        task.version,
    )?;

    // Record Context Capsule checkpoint
    let capsule = storage.record_checkpoint(
        actor,
        CheckpointInput {
            project_id: project.id.clone(),
            entity_kind: CapsuleEntityKind::Task,
            entity_id: updated_task.id.as_str().to_string(),
            branch: Some(branch.clone()),
            commit_sha: commit_sha.clone(),
            pr_url: pr_url.clone(),
            files_touched: files_touched.clone(),
            test_status: opts.test_status,
            test_summary: opts.test_summary,
            remaining_steps: opts.remaining_steps,
            pitfalls: opts.pitfalls,
            note: opts.note,
        },
    )?;

    let managed_md = format_task_managed_block(&updated_task, Some(&capsule));
    let managed_block = format_managed_block(&managed_md, DEFAULT_MANAGED_MAX_BYTES);

    Ok(CheckpointOutcome {
        plan,
        branch,
        commit_sha,
        pushed,
        pr_url,
        files_touched,
        capsule,
        managed_block,
    })
}

/// Self-contained zero-history resume brief for starting a fresh agent session on a task.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResumeBrief {
    pub task: Task,
    pub capsule: Option<ContextCapsule>,
    pub linked_decisions: Vec<Decision>,
    pub linked_questions: Vec<Question>,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub pr_url: Option<String>,
    pub prompt_markdown: String,
}

/// Load a task, its Context Capsule, and all linked Decisions & Questions, rendering a
/// complete zero-history resume prompt so a fresh agent session can pick up seamlessly.
pub fn build_resume_brief(storage: &dyn Storage, task_id: &TaskId) -> SyncResult<ResumeBrief> {
    let task = storage.get_task(task_id)?;
    let capsule = storage.get_capsule(CapsuleEntityKind::Task, task.id.as_str())?;

    let all_decisions = storage.list_decisions(&task.project_id)?;
    let linked_dec_codes: Vec<String> = capsule
        .as_ref()
        .map(|c| c.linked_decisions.clone())
        .unwrap_or_default();
    let linked_decisions: Vec<Decision> = all_decisions
        .into_iter()
        .filter(|d| {
            d.task_id.as_ref() == Some(&task.id)
                || linked_dec_codes
                    .iter()
                    .any(|code| code == &d.code() || code == d.id.as_str())
        })
        .collect();

    let all_questions = storage.list_questions(&task.project_id, None)?;
    let linked_q_codes: Vec<String> = capsule
        .as_ref()
        .map(|c| c.linked_questions.clone())
        .unwrap_or_default();
    let linked_questions: Vec<Question> = all_questions
        .into_iter()
        .filter(|q| {
            q.task_id.as_ref() == Some(&task.id)
                || linked_q_codes
                    .iter()
                    .any(|code| code == &q.code() || code == q.id.as_str())
        })
        .collect();

    let branch = task
        .branch
        .clone()
        .or_else(|| capsule.as_ref().and_then(|c| c.branch.clone()));
    let commit_sha = task
        .commit_sha
        .clone()
        .or_else(|| capsule.as_ref().and_then(|c| c.commit_sha.clone()));
    let pr_url = task
        .pr_url
        .clone()
        .or_else(|| capsule.as_ref().and_then(|c| c.pr_url.clone()));

    let mut md = Vec::new();
    md.push(format!(
        "# Resume Brief — Task T{}: {}",
        task.code, task.title
    ));
    md.push(String::new());
    md.push(format!(
        "- **Status:** `{}` ({}%) · **Priority:** `P{}` · **Size:** `{}`",
        task.status.as_str(),
        task.effective_pct(),
        task.priority,
        task.size.as_str()
    ));
    if let Some(b) = &branch {
        md.push(format!("- **Git Branch:** `{b}`"));
    }
    if let Some(sha) = &commit_sha {
        md.push(format!("- **Last Commit:** `{sha}`"));
    }
    if let Some(pr) = &pr_url {
        md.push(format!("- **Pull Request:** {pr}"));
    }

    if !task.description.trim().is_empty() {
        md.push(String::new());
        md.push("## Description".into());
        md.push(task.description.trim().to_string());
    }

    if let Some(cap) = &capsule {
        if !cap.goal.trim().is_empty() {
            md.push(String::new());
            md.push("## Goal".into());
            md.push(cap.goal.trim().to_string());
        }
        if !cap.acceptance_criteria.trim().is_empty() {
            md.push(String::new());
            md.push("## Acceptance Criteria".into());
            md.push(cap.acceptance_criteria.trim().to_string());
        }
        if !cap.plan_md.trim().is_empty() {
            md.push(String::new());
            md.push("## Plan".into());
            md.push(cap.plan_md.trim().to_string());
        }
        md.push(String::new());
        md.push("## Last Checkpoint".into());
        md.push(format!(
            "- **Test Status:** `{}`{}",
            cap.test_status.as_str(),
            cap.test_summary
                .as_deref()
                .map(|s| format!(" ({s})"))
                .unwrap_or_default()
        ));
        if let Some(note) = &cap.checkpoint_note {
            md.push(format!("- **Note:** {note}"));
        }
        if !cap.files_touched.is_empty() {
            md.push(format!(
                "- **Files Touched:** {}",
                cap.files_touched
                    .iter()
                    .map(|f| format!("`{f}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !cap.remaining_steps.is_empty() {
            md.push(String::new());
            md.push("## Remaining Steps".into());
            for step in &cap.remaining_steps {
                md.push(format!("- [ ] {step}"));
            }
        }
        if !cap.pitfalls.is_empty() {
            md.push(String::new());
            md.push("## Pitfalls & Gotchas".into());
            for p in &cap.pitfalls {
                md.push(format!("- {p}"));
            }
        }
    }

    if !linked_decisions.is_empty() {
        md.push(String::new());
        md.push("## Linked Decisions".into());
        for d in &linked_decisions {
            md.push(format!(
                "- **{}** (`{}`): {} — {}",
                d.code(),
                d.status.as_str(),
                d.title,
                d.body.trim()
            ));
        }
    }

    if !linked_questions.is_empty() {
        md.push(String::new());
        md.push("## Linked Questions".into());
        for q in &linked_questions {
            let answer = q
                .answer_summary
                .as_deref()
                .map(|a| format!(" (Answer: {a})"))
                .unwrap_or_default();
            md.push(format!(
                "- **{}** (`{}`): {}{}",
                q.code(),
                q.state.as_str(),
                q.title,
                answer
            ));
        }
    }

    Ok(ResumeBrief {
        task,
        capsule,
        linked_decisions,
        linked_questions,
        branch,
        commit_sha,
        pr_url,
        prompt_markdown: md.join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_branch_name_formats_deterministically() {
        assert_eq!(
            task_branch_name("80.6", "Code Modes: local_git & github!"),
            "estado/t-80-6-code-modes-local-git-github"
        );
        assert_eq!(task_branch_name("12", "Fix Bug"), "estado/t-12-fix-bug");
    }
}
