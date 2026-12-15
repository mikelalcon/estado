//! Context Capsule zero-history prompt injector (Phase 2b / 77.3).

use crate::native_wake::{normalize_single_line, truncate_chars};
use estado_core::domain::{ContextCapsule, Task};
use estado_core::identity::InboxItem;
use std::fmt::Write as _;

/// Default maximum prompt budget (8 KiB chars) so injected Context Capsules
/// stay crisp and never blow provider context windows.
pub const DEFAULT_MAX_CAPSULE_CHARS: usize = 8192;

/// Render a structured, zero-history prompt seeded from a [`Task`], optional
/// [`ContextCapsule`], optional triggering [`InboxItem`], and optional extra instructions.
///
/// Bounded cleanly to [`DEFAULT_MAX_CAPSULE_CHARS`].
pub fn render_capsule_prompt(
    task: &Task,
    capsule: Option<&ContextCapsule>,
    inbox_item: Option<&InboxItem>,
    extra_instructions: Option<&str>,
) -> String {
    render_capsule_prompt_bounded(
        task,
        capsule,
        inbox_item,
        extra_instructions,
        DEFAULT_MAX_CAPSULE_CHARS,
    )
}

/// Render a Context Capsule prompt with an explicit maximum character bound.
pub fn render_capsule_prompt_bounded(
    task: &Task,
    capsule: Option<&ContextCapsule>,
    inbox_item: Option<&InboxItem>,
    extra_instructions: Option<&str>,
    max_chars: usize,
) -> String {
    if max_chars == 0 {
        return String::new();
    }

    let mut buf = String::new();

    // Header
    let _ = writeln!(buf, "# Task {}: {}", task.code, task.title.trim());
    let _ = writeln!(
        buf,
        "- Task ID: `{}` | Status: `{}` | Priority: `P{}` | Size: `{}` | Progress: `{}%`",
        task.id,
        task.status.as_str(),
        task.priority,
        task.size.as_str(),
        task.effective_pct()
    );
    if !task.area_tags.is_empty() {
        let _ = writeln!(buf, "- Area tags: {}", task.area_tags.join(", "));
    }

    // Goal
    let goal = capsule
        .map(|c| c.goal.trim())
        .filter(|g| !g.is_empty())
        .or_else(|| {
            let desc = task.description.trim();
            if desc.is_empty() { None } else { Some(desc) }
        })
        .unwrap_or_else(|| task.title.trim());
    let _ = writeln!(buf, "\n## Goal\n{goal}");

    // Acceptance criteria
    if let Some(ac) = capsule
        .map(|c| c.acceptance_criteria.trim())
        .filter(|s| !s.is_empty())
    {
        let _ = writeln!(buf, "\n## Acceptance Criteria\n{ac}");
    }

    // Plan
    if let Some(plan) = capsule
        .map(|c| c.plan_md.trim())
        .filter(|s| !s.is_empty())
    {
        let _ = writeln!(buf, "\n## Plan\n{plan}");
    }

    // Linked decisions / questions
    let linked_decisions: Vec<&str> = capsule
        .map(|c| c.linked_decisions.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let mut linked_questions: Vec<String> = capsule
        .map(|c| c.linked_questions.clone())
        .unwrap_or_default();
    if let Some(sq) = &task.stall_question_id {
        let sq_s = sq.as_str().to_string();
        if !linked_questions.contains(&sq_s) {
            linked_questions.push(sq_s);
        }
    }
    if !linked_decisions.is_empty() || !linked_questions.is_empty() {
        buf.push_str("\n## Linked Decisions & Questions\n");
        if !linked_decisions.is_empty() {
            let _ = writeln!(buf, "- Decisions: {}", linked_decisions.join(", "));
        }
        if !linked_questions.is_empty() {
            let _ = writeln!(buf, "- Questions: {}", linked_questions.join(", "));
        }
    }

    // Git / PR state
    let branch = capsule
        .and_then(|c| c.branch.as_deref())
        .or(task.branch.as_deref());
    let commit_sha = capsule
        .and_then(|c| c.commit_sha.as_deref())
        .or(task.commit_sha.as_deref());
    let pr_url = capsule
        .and_then(|c| c.pr_url.as_deref())
        .or(task.pr_url.as_deref());
    if branch.is_some() || commit_sha.is_some() || pr_url.is_some() {
        buf.push_str("\n## Branch & Code State\n");
        if let Some(b) = branch {
            let _ = writeln!(buf, "- Branch: `{b}`");
        }
        if let Some(sha) = commit_sha {
            let _ = writeln!(buf, "- Commit: `{sha}`");
        }
        if let Some(pr) = pr_url {
            let _ = writeln!(buf, "- PR: {pr}");
        }
    }

    // Files touched
    if let Some(c) = capsule
        && !c.files_touched.is_empty()
    {
        buf.push_str("\n## Files Touched\n");
        for file in &c.files_touched {
            let _ = writeln!(buf, "- `{file}`");
        }
    }

    // Test status
    if let Some(c) = capsule {
        let has_summary = c
            .test_summary
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if c.test_status != estado_core::domain::TestStatus::Unknown || has_summary {
            buf.push_str("\n## Test Status\n");
            let _ = write!(buf, "- Status: `{}`", c.test_status.as_str());
            if let Some(summary) = c.test_summary.as_deref().filter(|s| !s.trim().is_empty()) {
                let _ = writeln!(buf, " — {}", normalize_single_line(summary));
            } else {
                buf.push('\n');
            }
        }
    }

    // Remaining steps
    if let Some(c) = capsule
        && !c.remaining_steps.is_empty()
    {
        buf.push_str("\n## Remaining Steps\n");
        for (i, step) in c.remaining_steps.iter().enumerate() {
            let _ = writeln!(buf, "{}. {}", i + 1, step.trim());
        }
    }

    // Pitfalls
    if let Some(c) = capsule
        && !c.pitfalls.is_empty()
    {
        buf.push_str("\n## Pitfalls\n");
        for pitfall in &c.pitfalls {
            let _ = writeln!(buf, "- {}", pitfall.trim());
        }
    }

    // Latest checkpoint note / status msg
    let checkpoint_note = capsule
        .and_then(|c| c.checkpoint_note.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let status_msg = task
        .status_msg
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if checkpoint_note.is_some() || status_msg.is_some() {
        buf.push_str("\n## Latest Checkpoint\n");
        if let Some(note) = checkpoint_note {
            let _ = writeln!(buf, "{note}");
        }
        if let Some(msg) = status_msg
            && Some(msg) != checkpoint_note
        {
            let _ = writeln!(buf, "Status note: {msg}");
        }
    }

    // Triggering inbox item
    if let Some(item) = inbox_item {
        buf.push_str("\n## Triggering Inbox Item\n");
        let _ = writeln!(
            buf,
            "- Kind: `{}` | Tier: `{}` | ID: `{}`",
            item.kind,
            item.tier.as_str(),
            item.id
        );
        let payload_str = if let Some(text) = item
            .payload
            .get("text")
            .or_else(|| item.payload.get("summary"))
            .or_else(|| item.payload.get("message"))
            .and_then(serde_json::Value::as_str)
        {
            text.trim().to_string()
        } else if !item.payload.is_null() {
            item.payload.to_string()
        } else {
            String::new()
        };
        if !payload_str.is_empty() {
            let _ = writeln!(buf, "- Message: {}", truncate_chars(&payload_str, 600));
        }
    }

    // Extra instructions
    if let Some(extra) = extra_instructions.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = writeln!(buf, "\n## Instructions\n{extra}");
    }

    let trimmed = buf.trim_end();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }

    const SUFFIX: &str = "\n... [capsule truncated]";
    if max_chars <= SUFFIX.chars().count() {
        return truncate_chars(trimmed, max_chars);
    }
    let keep = max_chars - SUFFIX.chars().count();
    let prefix: String = trimmed.chars().take(keep).collect();
    format!("{}{SUFFIX}", prefix.trim_end())
}
