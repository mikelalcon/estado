//! `estado doctor --prompt-audit`: audit repo AI instruction files (`CLAUDE.md`, `AGENTS.md`,
//! `GEMINI.md`, rules) for bloat, stale prose bans that belong in `.estado/harness.yaml`
//! `deny_rules`, and static directory trees (#156).

use crate::install::guardrails::find_and_load_harness;
use crate::session::{CliError, CliResult, GlobalOpts, cwd_or_dir};
use estado_core::harness::detect_stack_commands;
use serde::Serialize;
use std::path::{Path, PathBuf};

const MAX_RECOMMENDED_LINES: usize = 200;
const PROSE_BAN_WARN_THRESHOLD: usize = 4;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "venv",
    ".venv",
    "dist",
    "dist-web",
    "build",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FindingSeverity {
    Warn,
    Info,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct PromptAuditFinding {
    pub severity: FindingSeverity,
    pub code: String,
    pub message: String,
    pub suggestion: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct AuditedInstructionFile {
    pub path: String,
    pub line_count: usize,
    pub prose_ban_lines: usize,
    pub tree_lines: usize,
    pub findings: Vec<PromptAuditFinding>,
    pub suggested_deny_commands: Vec<String>,
    pub suggested_deny_globs: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PromptAuditReport {
    pub root: String,
    pub files: Vec<AuditedInstructionFile>,
    pub total_warnings: usize,
}

/// Discover instruction files (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, `.claude/**/*.md`,
/// `.gemini/rules/**/*.md`, `.cursor/rules/**/*.mdc`, `.github/copilot-instructions.md`).
pub(crate) fn discover_instruction_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for top in [
        "CLAUDE.md",
        "CLAUDE.local.md",
        "AGENTS.md",
        "AGENTS.override.md",
        "GEMINI.md",
        ".github/copilot-instructions.md",
    ] {
        let p = root.join(top);
        if p.is_file() {
            found.push(p);
        }
    }
    for sub in [".claude", ".gemini/rules", ".cursor/rules"] {
        let dir = root.join(sub);
        if dir.is_dir() {
            collect_md_files(&dir, &mut found);
        }
    }
    found.sort();
    found.dedup();
    found
}

fn collect_md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if path.is_dir() {
            if !SKIP_DIRS.contains(&name_s.as_ref()) {
                collect_md_files(&path, out);
            }
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("md" | "mdc")
        ) {
            out.push(path);
        }
    }
}

pub(crate) fn audit_instruction_text(rel_path: &str, content: &str) -> AuditedInstructionFile {
    let lines: Vec<&str> = content.lines().collect();
    let line_count = lines.len();
    let mut prose_ban_lines = 0usize;
    let mut tree_lines = 0usize;
    let mut suggested_deny_commands: Vec<String> = Vec::new();
    let mut suggested_deny_globs: Vec<String> = Vec::new();

    let push_uniq = |vec: &mut Vec<String>, val: &str| {
        if !vec.iter().any(|x| x == val) {
            vec.push(val.to_string());
        }
    };

    for line in &lines {
        let upper = line.to_ascii_uppercase();
        let lower = line.to_ascii_lowercase();
        let is_ban = upper.contains("NEVER ")
            || upper.contains("DO NOT ")
            || upper.contains("MUST NOT ")
            || upper.contains("FORBIDDEN")
            || upper.contains("IMPORTANT!")
            || upper.contains("CRITICAL:");
        if is_ban {
            prose_ban_lines += 1;
            for (needle, cmd) in [
                ("rm -rf", "rm -rf"),
                ("force push", "git push --force"),
                ("git push -f", "git push -f"),
                ("git push --force", "git push --force"),
                ("git reset --hard", "git reset --hard"),
                ("sudo ", "sudo"),
                ("curl | sh", "curl | sh"),
            ] {
                if lower.contains(needle) {
                    push_uniq(&mut suggested_deny_commands, cmd);
                }
            }
            for (needle, glob) in [
                (".env", ".env*"),
                (".ssh", "**/.ssh/**"),
                ("secrets", "**/secrets/**"),
                ("credentials", "**/*credentials*"),
            ] {
                if lower.contains(needle) {
                    push_uniq(&mut suggested_deny_globs, glob);
                }
            }
        }
        if line.contains("├──") || line.contains("└──") || line.contains("│   ") {
            tree_lines += 1;
        }
    }

    let mut findings = Vec::new();
    if line_count > MAX_RECOMMENDED_LINES {
        findings.push(PromptAuditFinding {
            severity: FindingSeverity::Warn,
            code: "oversized_instructions".into(),
            message: format!(
                "{line_count} lines exceeds the {MAX_RECOMMENDED_LINES}-line prompt budget"
            ),
            suggestion:
                "Move reference docs and workflows into on-demand skills; keep only non-discoverable constraints."
                    .into(),
        });
    }
    if prose_ban_lines >= PROSE_BAN_WARN_THRESHOLD
        || !suggested_deny_commands.is_empty()
        || !suggested_deny_globs.is_empty()
    {
        let sev = if !suggested_deny_commands.is_empty() || !suggested_deny_globs.is_empty() {
            FindingSeverity::Warn
        } else {
            FindingSeverity::Info
        };
        findings.push(PromptAuditFinding {
            severity: sev,
            code: "prose_bans".into(),
            message: format!(
                "{prose_ban_lines} line(s) use prose bans (NEVER/DO NOT/IMPORTANT!) instead of deterministic guardrails"
            ),
            suggestion:
                "Enforce irreversible command/file boundaries via `.estado/harness.yaml` `deny_rules` + `estado install`."
                    .into(),
        });
    }
    if tree_lines >= 3 {
        findings.push(PromptAuditFinding {
            severity: FindingSeverity::Warn,
            code: "static_directory_tree".into(),
            message: format!("{tree_lines} line(s) look like an embedded static directory tree"),
            suggestion:
                "Remove discoverable folder listings; modern coding agents navigate repos directly and static trees go stale."
                    .into(),
        });
    }

    AuditedInstructionFile {
        path: rel_path.to_string(),
        line_count,
        prose_ban_lines,
        tree_lines,
        findings,
        suggested_deny_commands,
        suggested_deny_globs,
    }
}

pub(crate) fn run_prompt_audit(root: &Path) -> PromptAuditReport {
    let files: Vec<AuditedInstructionFile> = discover_instruction_files(root)
        .into_iter()
        .filter_map(|abs| {
            let content = std::fs::read_to_string(&abs).ok()?;
            let rel = abs.strip_prefix(root).unwrap_or(&abs).display().to_string();
            Some(audit_instruction_text(&rel, &content))
        })
        .collect();
    let total_warnings = files
        .iter()
        .flat_map(|f| &f.findings)
        .filter(|f| f.severity == FindingSeverity::Warn)
        .count();
    PromptAuditReport {
        root: root.display().to_string(),
        files,
        total_warnings,
    }
}

pub(crate) fn cmd_doctor(opts: &GlobalOpts, prompt_audit: bool, json_out: bool) -> CliResult<()> {
    let root = cwd_or_dir(opts.dir.as_deref())?;
    let audit = run_prompt_audit(&root);

    if prompt_audit {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&audit).map_err(|e| CliError::msg(e.to_string()))?
            );
            return Ok(());
        }
        println!("Prompt audit for {}:", audit.root);
        if audit.files.is_empty() {
            println!("  (no CLAUDE.md / AGENTS.md / GEMINI.md / rules files found)");
            return Ok(());
        }
        let mut all_cmds = Vec::new();
        let mut all_globs = Vec::new();
        for f in &audit.files {
            let status = if f.findings.is_empty() { "OK" } else { "AUDIT" };
            println!("  [{status}] {} ({} lines)", f.path, f.line_count);
            for finding in &f.findings {
                let tag = match finding.severity {
                    FindingSeverity::Warn => "WARN",
                    FindingSeverity::Info => "INFO",
                };
                println!("    - {tag} [{}]: {}", finding.code, finding.message);
                println!("      hint: {}", finding.suggestion);
            }
            for c in &f.suggested_deny_commands {
                if !all_cmds.contains(c) {
                    all_cmds.push(c.clone());
                }
            }
            for g in &f.suggested_deny_globs {
                if !all_globs.contains(g) {
                    all_globs.push(g.clone());
                }
            }
        }
        if !all_cmds.is_empty() || !all_globs.is_empty() {
            println!("\nSuggested `.estado/harness.yaml` `deny_rules` snippet:");
            println!("deny_rules:");
            if !all_cmds.is_empty() {
                println!("  commands:");
                for c in &all_cmds {
                    println!("    - \"{c}\"");
                }
            }
            if !all_globs.is_empty() {
                println!("  file_globs:");
                for g in &all_globs {
                    println!("    - \"{g}\"");
                }
            }
            println!("Then run `estado install` to compile into Claude, Codex, and Antigravity.");
        }
        return Ok(());
    }

    // Standard `estado doctor` summary.
    let harness = find_and_load_harness(&root)?;
    let detected = detect_stack_commands(&root);
    let binding_exists = root.join(".estado/project.json").is_file();
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "root": root.display().to_string(),
                "project_binding": binding_exists,
                "harness_yaml": harness.is_some(),
                "detected_commands": detected,
                "prompt_audit_warnings": audit.total_warnings,
            }))
            .map_err(|e| CliError::msg(e.to_string()))?
        );
        return Ok(());
    }
    println!("Estado Doctor — {}", root.display());
    println!(
        "  project binding: {}",
        if binding_exists {
            "ok (.estado/project.json)"
        } else {
            "not bound"
        }
    );
    match harness {
        Some((p, spec)) => println!(
            "  harness.yaml:    ok ({}, {} rule(s), {} deny command(s), {} deny glob(s))",
            p.join(".estado/harness.yaml").display(),
            spec.rules.len(),
            spec.deny_rules.commands.len(),
            spec.deny_rules.file_globs.len()
        ),
        None => println!("  harness.yaml:    none (using stack auto-detection)"),
    }
    println!(
        "  stack checks:    {}",
        if detected.is_empty() {
            "(none detected)".to_string()
        } else {
            detected.join(", ")
        }
    );
    println!(
        "  prompt audit:    {} file(s), {} warning(s) (run `estado doctor --prompt-audit` for details)",
        audit.files.len(),
        audit.total_warnings
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn flags_oversized_prose_bans_and_directory_trees() {
        let mut bloated = String::from(
            "# Instructions\nNEVER run rm -rf on prod!\nDO NOT force push to main!\nMUST NOT read .env files!\nIMPORTANT! Check .ssh keys!\n",
        );
        bloated.push_str("├── src/\n├── tests/\n└── Cargo.toml\n");
        for i in 0..205 {
            bloated.push_str(&format!("Rule line {i}\n"));
        }
        let res = audit_instruction_text("CLAUDE.md", &bloated);
        let codes: Vec<&str> = res.findings.iter().map(|f| f.code.as_str()).collect();
        assert!(codes.contains(&"oversized_instructions"), "{codes:?}");
        assert!(codes.contains(&"prose_bans"), "{codes:?}");
        assert!(codes.contains(&"static_directory_tree"), "{codes:?}");
        assert!(res.suggested_deny_commands.contains(&"rm -rf".to_string()));
        assert!(
            res.suggested_deny_commands
                .contains(&"git push --force".to_string())
        );
        assert!(res.suggested_deny_globs.contains(&".env*".to_string()));
        assert!(res.suggested_deny_globs.contains(&"**/.ssh/**".to_string()));
    }

    #[test]
    fn clean_concise_instruction_file_has_zero_warnings() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("CLAUDE.md"),
            "# Project\n\nRun `cargo test` before pushing.\n",
        )
        .unwrap();
        let report = run_prompt_audit(tmp.path());
        assert_eq!(report.files.len(), 1);
        assert_eq!(report.total_warnings, 0);
    }
}
