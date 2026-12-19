//! Compile `.estado/harness.yaml` `deny_rules` and `sandbox` policies into native
//! Claude Code, Codex, and Antigravity guardrails via `estado install` (#156).

use super::claude::{array, child, obj};
use super::{JsonEdit, MANAGED, Op, Target};
use crate::session::{CliError, CliResult};
use estado_core::harness::{
    DenyRulesSpec, HarnessPolicySpec, SandboxPolicySpec, parse_harness_yaml,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Locate and parse `.estado/harness.yaml` in `repo_root` (or any ancestor directory).
pub fn find_and_load_harness(start_dir: &Path) -> CliResult<Option<(PathBuf, HarnessPolicySpec)>> {
    let mut cur = Some(start_dir);
    while let Some(dir) = cur {
        let candidate = dir.join(".estado").join("harness.yaml");
        if candidate.is_file() {
            let raw = std::fs::read_to_string(&candidate).map_err(|e| {
                CliError::msg(format!("failed to read {}: {e}", candidate.display()))
            })?;
            let spec = parse_harness_yaml(&raw)
                .map_err(|e| CliError::msg(format!("invalid {}: {e}", candidate.display())))?;
            return Ok(Some((dir.to_path_buf(), spec)));
        }
        cur = dir.parent();
    }
    Ok(None)
}

/// Convert `deny_rules` into Claude Code `permissions.deny` rules:
/// - command `"rm -rf"` -> `"Bash(rm -rf:*)"`
/// - file_glob `".env*"` -> `"Read(.env*)"`, `"Edit(.env*)"`, `"Write(.env*)"`
pub fn compile_claude_deny_entries(deny: &DenyRulesSpec) -> Vec<String> {
    let mut out = Vec::new();
    for cmd in &deny.commands {
        let c = cmd.trim();
        if !c.is_empty() {
            let rule = format!("Bash({c}:*)");
            if !out.contains(&rule) {
                out.push(rule);
            }
        }
    }
    for glob in &deny.file_globs {
        let g = glob.trim();
        if !g.is_empty() {
            for tool in ["Read", "Edit", "Write"] {
                let rule = format!("{tool}({g})");
                if !out.contains(&rule) {
                    out.push(rule);
                }
            }
        }
    }
    out
}

/// Merge compiled deny rules into `<repo>/.claude/settings.json` (`permissions.deny`).
pub fn apply_claude_deny_rules(v: &mut Value, entries: &[String]) -> Result<(), String> {
    let root = obj(v, ".claude/settings.json")?;
    let deny = array(child(root, "permissions")?, "deny")?;
    for entry in entries {
        if !deny.iter().any(|x| x.as_str() == Some(entry.as_str())) {
            deny.push(json!(entry));
        }
    }
    Ok(())
}

/// Compile `deny_rules.commands` into a Codex `.rules` file with `decision="forbidden"`.
pub fn compile_codex_rules(deny: &DenyRulesSpec) -> String {
    let mut lines = vec![
        format!("# {MANAGED} (harness deny_rules)"),
        "prefix_rule(pattern=[\"estado\"], decision=\"allow\")".to_string(),
    ];
    for cmd in &deny.commands {
        let tokens: Vec<String> = cmd
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .map(|t| format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        if !tokens.is_empty() {
            lines.push(format!(
                "prefix_rule(pattern=[{}], decision=\"forbidden\")",
                tokens.join(", ")
            ));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Compile `deny_rules` + `sandbox` into an Antigravity repo rule file.
pub fn compile_antigravity_rules_md(deny: &DenyRulesSpec, sandbox: &SandboxPolicySpec) -> String {
    let mut lines = vec![
        "---".to_string(),
        "trigger: always_on".to_string(),
        "---".to_string(),
        format!("<!-- {MANAGED} (harness deny_rules) -->"),
        "## Harness Guardrails (compiled from `.estado/harness.yaml`)".to_string(),
    ];
    if !deny.commands.is_empty() {
        lines.push(String::new());
        lines.push("Blocked commands (enforced by harness):".to_string());
        for cmd in &deny.commands {
            lines.push(format!("- `{}`", cmd.trim()));
        }
    }
    if !deny.file_globs.is_empty() {
        lines.push(String::new());
        lines.push("Protected file globs (do not read or modify):".to_string());
        for g in &deny.file_globs {
            lines.push(format!("- `{}`", g.trim()));
        }
    }
    if !sandbox.is_default() {
        lines.push(String::new());
        lines.push("Sandbox policy:".to_string());
        if sandbox.worktree_only {
            lines.push("- `worktree_only: true`".to_string());
        }
        if sandbox.strip_host_env {
            lines.push("- `strip_host_env: true`".to_string());
        }
        if let Some(ref net) = sandbox.network {
            lines.push(format!("- `network: {net}`"));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Build `install::Op`s to compile a repo's `.estado/harness.yaml` guardrails into the selected
/// targets (`Claude`, `Codex`, `Antigravity`).
pub fn guardrail_ops(
    repo_root: &Path,
    home: &Path,
    targets: &[Target],
    spec: &HarnessPolicySpec,
) -> Vec<Op> {
    if spec.deny_rules.is_empty() && spec.sandbox.is_default() {
        return Vec::new();
    }
    let mut ops = Vec::new();
    if targets.contains(&Target::Claude) {
        let entries = compile_claude_deny_entries(&spec.deny_rules);
        if !entries.is_empty() {
            ops.push(Op::EditJson {
                path: repo_root.join(".claude").join("settings.json"),
                edit: JsonEdit::ClaudeProjectGuardrails {
                    deny_entries: entries,
                },
            });
        }
    }
    if targets.contains(&Target::Codex) && !spec.deny_rules.commands.is_empty() {
        ops.push(Op::WriteOwned {
            path: home.join(".codex").join("rules").join("estado.rules"),
            content: compile_codex_rules(&spec.deny_rules),
        });
    }
    if targets.contains(&Target::Antigravity) {
        ops.push(Op::WriteOwned {
            path: repo_root
                .join(".gemini")
                .join("rules")
                .join("estado-guardrails.md"),
            content: compile_antigravity_rules_md(&spec.deny_rules, &spec.sandbox),
        });
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn compiles_deny_rules_for_claude_codex_and_antigravity() {
        let spec = parse_harness_yaml(
            r#"
version: 1
deny_rules:
  commands:
    - "rm -rf"
    - "git push --force"
  file_globs:
    - ".env*"
    - "**/.ssh/**"
sandbox:
  worktree_only: true
  network: disabled
rules: []
"#,
        )
        .expect("parse");

        let claude_entries = compile_claude_deny_entries(&spec.deny_rules);
        assert!(claude_entries.contains(&"Bash(rm -rf:*)".to_string()));
        assert!(claude_entries.contains(&"Bash(git push --force:*)".to_string()));
        assert!(claude_entries.contains(&"Read(.env*)".to_string()));
        assert!(claude_entries.contains(&"Edit(**/.ssh/**)".to_string()));
        assert!(claude_entries.contains(&"Write(.env*)".to_string()));

        let codex = compile_codex_rules(&spec.deny_rules);
        assert!(codex.contains("prefix_rule(pattern=[\"estado\"], decision=\"allow\")"));
        assert!(codex.contains("prefix_rule(pattern=[\"rm\", \"-rf\"], decision=\"forbidden\")"));
        assert!(codex.contains(
            "prefix_rule(pattern=[\"git\", \"push\", \"--force\"], decision=\"forbidden\")"
        ));

        let agy = compile_antigravity_rules_md(&spec.deny_rules, &spec.sandbox);
        assert!(agy.contains("managed by estado install"));
        assert!(agy.contains("`rm -rf`"));
        assert!(agy.contains("`.env*`"));
        assert!(agy.contains("`worktree_only: true`"));

        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(repo.join(".estado")).unwrap();
        std::fs::create_dir_all(home.join(".codex/rules")).unwrap();
        let ops = guardrail_ops(
            &repo,
            &home,
            &[Target::Claude, Target::Codex, Target::Antigravity],
            &spec,
        );
        let report = crate::install::apply(&ops, &home, "test", false).unwrap();
        assert!(!report.failed, "errors: {:?}", report.errors);
        let settings: Value = serde_json::from_str(
            &std::fs::read_to_string(repo.join(".claude/settings.json")).unwrap(),
        )
        .unwrap();
        assert!(
            settings["permissions"]["deny"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "Bash(rm -rf:*)")
        );
        assert!(repo.join(".gemini/rules/estado-guardrails.md").is_file());
    }
}
