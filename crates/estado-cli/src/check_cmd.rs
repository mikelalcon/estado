//! `estado check <code>`: run deterministic harness checks and publish an immutable
//! `verification` Artifact (`A#`) linked to the task (#156).

use crate::install::guardrails::find_and_load_harness;
use crate::session::{
    CliError, CliResult, GlobalOpts, acquire_work_auth, cwd_or_dir, new_idempotency_key,
    resolve_project,
};
use estado_core::harness::{GateKind, detect_stack_commands, parse_harness_yaml};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const TAIL_LINES: usize = 80;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CheckCommandOutcome {
    pub command: String,
    pub exit_code: i32,
    pub passed: bool,
    pub duration_ms: u64,
    pub stdout_tail: String,
    pub stderr_tail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct VerificationReport {
    pub task_code: String,
    pub passed: bool,
    pub total_duration_ms: u64,
    pub commit_sha: Option<String>,
    pub commands: Vec<CheckCommandOutcome>,
    pub artifact_code: Option<String>,
}

fn tail_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines {
        text.trim_end().to_string()
    } else {
        let skipped = lines.len() - max_lines;
        format!(
            "... ({skipped} earlier line(s) omitted)\n{}",
            lines[lines.len() - max_lines..].join("\n")
        )
    }
}

/// Resolve deterministic verification commands in priority order:
/// 1. Explicit `--cmd` overrides
/// 2. `DeterministicCheck` commands in `--file` or `.estado/harness.yaml`
/// 3. Stack auto-detection (`cargo test`, `npm test`, `pytest`, `go test ./...`)
pub(crate) fn resolve_check_commands(
    repo_root: &Path,
    harness_file: Option<&Path>,
    explicit_cmds: &[String],
) -> CliResult<Vec<String>> {
    if !explicit_cmds.is_empty() {
        let cleaned: Vec<String> = explicit_cmds
            .iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        if !cleaned.is_empty() {
            return Ok(cleaned);
        }
    }

    let spec = if let Some(path) = harness_file {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| CliError::msg(format!("failed to read {}: {e}", path.display())))?;
        Some(
            parse_harness_yaml(&raw)
                .map_err(|e| CliError::msg(format!("invalid {}: {e}", path.display())))?,
        )
    } else {
        find_and_load_harness(repo_root)?.map(|(_, s)| s)
    };

    if let Some(spec) = spec {
        let mut cmds = Vec::new();
        for rule in &spec.rules {
            if let GateKind::DeterministicCheck { commands, .. } = &rule.gate {
                for c in commands {
                    let t = c.trim().to_string();
                    if !t.is_empty() && !cmds.contains(&t) {
                        cmds.push(t);
                    }
                }
            }
        }
        if !cmds.is_empty() {
            return Ok(cmds);
        }
    }

    let detected = detect_stack_commands(repo_root);
    if detected.is_empty() {
        return Err(CliError::msg(
            "no verification commands found (add deterministic_check rules to .estado/harness.yaml or pass --cmd)",
        ));
    }
    Ok(detected)
}

fn run_one_command(repo_root: &Path, command: &str) -> CliResult<CheckCommandOutcome> {
    let started = Instant::now();
    #[cfg(unix)]
    let output = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(repo_root)
        .output()
        .map_err(|e| CliError::msg(format!("failed to execute `{command}`: {e}")))?;
    #[cfg(not(unix))]
    let output = Command::new("cmd")
        .args(["/C", command])
        .current_dir(repo_root)
        .output()
        .map_err(|e| CliError::msg(format!("failed to execute `{command}`: {e}")))?;

    let duration_ms = started.elapsed().as_millis() as u64;
    let exit_code = output.status.code().unwrap_or(-1);
    let passed = output.status.success();
    let stdout_tail = tail_lines(&String::from_utf8_lossy(&output.stdout), TAIL_LINES);
    let stderr_tail = tail_lines(&String::from_utf8_lossy(&output.stderr), TAIL_LINES);

    Ok(CheckCommandOutcome {
        command: command.to_string(),
        exit_code,
        passed,
        duration_ms,
        stdout_tail,
        stderr_tail,
    })
}

fn git_head_sha(repo_root: &Path) -> Option<String> {
    Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn render_verification_markdown(report: &VerificationReport) -> String {
    let status = if report.passed { "PASS" } else { "FAIL" };
    let passed_count = report.commands.iter().filter(|c| c.passed).count();
    let mut md = format!(
        "# Verification Report — Task #{} ({status})\n\n- **Result:** `{status}` ({passed_count}/{} commands passed)\n- **Duration:** {}ms\n",
        report.task_code,
        report.commands.len(),
        report.total_duration_ms
    );
    if let Some(ref sha) = report.commit_sha {
        md.push_str(&format!("- **Commit:** `{sha}`\n"));
    }
    md.push_str("\n| Command | Result | Exit | Duration |\n| :--- | :---: | :---: | ---: |\n");
    for c in &report.commands {
        let icon = if c.passed { "PASS" } else { "FAIL" };
        md.push_str(&format!(
            "| `{}` | {} | {} | {}ms |\n",
            c.command.replace('|', "\\|"),
            icon,
            c.exit_code,
            c.duration_ms
        ));
    }
    for c in &report.commands {
        md.push_str(&format!(
            "\n## `{}` (exit {}, {}ms)\n",
            c.command, c.exit_code, c.duration_ms
        ));
        if !c.stdout_tail.is_empty() {
            md.push_str("\n**stdout:**\n```text\n");
            md.push_str(&c.stdout_tail);
            md.push_str("\n```\n");
        }
        if !c.stderr_tail.is_empty() {
            md.push_str("\n**stderr:**\n```text\n");
            md.push_str(&c.stderr_tail);
            md.push_str("\n```\n");
        }
    }
    md
}

pub(crate) fn cmd_check(
    opts: &GlobalOpts,
    code: &str,
    harness_file: Option<PathBuf>,
    explicit_cmds: Vec<String>,
    no_upload: bool,
    json_out: bool,
) -> CliResult<()> {
    let repo_root = cwd_or_dir(opts.dir.as_deref())?;
    let commands = resolve_check_commands(&repo_root, harness_file.as_deref(), &explicit_cmds)?;
    let commit_sha = git_head_sha(&repo_root);

    let mut outcomes = Vec::with_capacity(commands.len());
    let mut total_ms = 0u64;
    for cmd in &commands {
        let outcome = run_one_command(&repo_root, cmd)?;
        total_ms = total_ms.saturating_add(outcome.duration_ms);
        outcomes.push(outcome);
    }

    let passed = outcomes.iter().all(|o| o.passed);
    let mut report = VerificationReport {
        task_code: code.trim().trim_start_matches('#').to_string(),
        passed,
        total_duration_ms: total_ms,
        commit_sha: commit_sha.clone(),
        commands: outcomes,
        artifact_code: None,
    };

    let md = render_verification_markdown(&report);
    let passed_count = report.commands.iter().filter(|c| c.passed).count();
    let total_count = report.commands.len();
    let status_word = if passed { "PASS" } else { "FAIL" };

    if !no_upload
        && let Ok(resolved) = resolve_project(opts)
        && let Ok(auth) = acquire_work_auth(&resolved, opts, &format!("record check for #{code}"))
    {
        let summary = format!(
            "{status_word}: {passed_count}/{total_count} deterministic check(s) in {total_ms}ms"
        );
        let title = format!("Verification #{}: {status_word}", report.task_code);
        let status = if passed { "approved" } else { "draft" };
        if let Ok((_, val)) = resolved.server.client.request_json(
            "POST",
            &format!("/v1/projects/{}/artifacts", resolved.project_id),
            Some(&auth.token),
            Some(&json!({
                "title": title,
                "kind": "verification",
                "status": status,
                "summary": summary,
                "content_md": md,
                "task_code": report.task_code,
                "commit_sha": commit_sha,
            })),
            Some(&new_idempotency_key()),
        ) {
            report.artifact_code = val["code"].as_str().map(String::from);
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| CliError::msg(e.to_string()))?
        );
    } else {
        let art_suffix = report
            .artifact_code
            .as_deref()
            .map(|c| format!(" -> {c}"))
            .unwrap_or_default();
        println!(
            "CHECK #{} {status_word}{art_suffix} ({passed_count}/{total_count} passed, {total_ms}ms)",
            report.task_code
        );
        if !passed {
            for c in report.commands.iter().filter(|c| !c.passed) {
                eprintln!("\nFAILED `{}` (exit {}):", c.command, c.exit_code);
                if !c.stderr_tail.is_empty() {
                    eprintln!("{}", c.stderr_tail);
                }
                if !c.stdout_tail.is_empty() {
                    eprintln!("{}", c.stdout_tail);
                }
            }
        }
    }

    if !passed {
        return Err(CliError::msg(format!(
            "verification failed for task #{} ({passed_count}/{total_count} passed)",
            report.task_code
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolves_commands_from_explicit_harness_or_stack() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname=\"demo\"\n").unwrap();

        // 1. Stack detection fallback
        assert_eq!(
            resolve_check_commands(root, None, &[]).unwrap(),
            vec!["cargo test"]
        );

        // 2. `.estado/harness.yaml` overrides stack detection
        std::fs::create_dir_all(root.join(".estado")).unwrap();
        std::fs::write(
            root.join(".estado/harness.yaml"),
            "version: 1\nrules:\n  - id: checks\n    name: Checks\n    gate:\n      kind: deterministic_check\n      commands:\n        - \"echo ok\"\n",
        )
        .unwrap();
        assert_eq!(
            resolve_check_commands(root, None, &[]).unwrap(),
            vec!["echo ok"]
        );

        // 3. Explicit `--cmd` wins over harness.yaml
        assert_eq!(
            resolve_check_commands(root, None, &["echo custom".into()]).unwrap(),
            vec!["echo custom"]
        );
    }

    #[test]
    fn executes_commands_and_renders_markdown_report() {
        let tmp = TempDir::new().unwrap();
        let ok = run_one_command(tmp.path(), "echo hello-verify").unwrap();
        assert!(ok.passed);
        assert_eq!(ok.exit_code, 0);
        assert!(ok.stdout_tail.contains("hello-verify"));

        let fail = run_one_command(tmp.path(), "echo boom >&2 && exit 2").unwrap();
        assert!(!fail.passed);
        assert_eq!(fail.exit_code, 2);
        assert!(fail.stderr_tail.contains("boom"));

        let report = VerificationReport {
            task_code: "156".into(),
            passed: false,
            total_duration_ms: ok.duration_ms + fail.duration_ms,
            commit_sha: Some("abc1234".into()),
            commands: vec![ok, fail],
            artifact_code: None,
        };
        let md = render_verification_markdown(&report);
        assert!(md.contains("# Verification Report — Task #156 (FAIL)"));
        assert!(md.contains("hello-verify"));
        assert!(md.contains("boom"));
    }
}
