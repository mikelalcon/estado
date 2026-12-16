//! The Codex target: `~/.agents/skills/estado`, `~/.codex/{AGENTS.md, hooks.json, rules/estado.rules}`.

use super::claude::{array, child, obj, quote_exe, strip_estado, strip_hooks};
use super::{JsonEdit, Op};
use crate::assets;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const RULE: &str =
    "# managed by estado install\nprefix_rule(pattern=[\"estado\"], decision=\"allow\")\n";
const EVENTS: [(&str, &str, bool); 5] = [
    ("SessionStart", "session-start", true),
    ("UserPromptSubmit", "prompt", false),
    ("PermissionRequest", "permission-request", false),
    ("PostToolUse", "post-tool-use", false),
    ("Stop", "stop", false),
];

fn dir(home: &Path) -> PathBuf {
    home.join(".codex")
}

fn skill_dir(home: &Path) -> PathBuf {
    home.join(".agents").join("skills").join("estado")
}

pub fn install_ops(home: &Path, exe: &Path) -> Vec<Op> {
    let mut ops: Vec<Op> = assets::skill_files()
        .iter()
        .map(|(rel, content)| Op::WriteFile {
            path: skill_dir(home).join(rel),
            content: content.to_string(),
        })
        .collect();
    ops.push(Op::UpsertBlock {
        path: dir(home).join("AGENTS.md"),
        block: assets::ALWAYS_ON.to_string(),
    });
    ops.push(Op::EditJson {
        path: dir(home).join("hooks.json"),
        edit: JsonEdit::CodexInstall {
            exe: exe.to_path_buf(),
        },
    });
    ops.push(Op::WriteOwned {
        path: dir(home).join("rules").join("estado.rules"),
        content: RULE.to_string(),
    });
    ops
}

pub fn uninstall_ops(home: &Path) -> Vec<Op> {
    vec![
        Op::RemovePath {
            path: skill_dir(home),
        },
        Op::RemoveBlock {
            path: dir(home).join("AGENTS.md"),
        },
        Op::EditJson {
            path: dir(home).join("hooks.json"),
            edit: JsonEdit::CodexUninstall,
        },
        Op::RemoveOwned {
            path: dir(home).join("rules").join("estado.rules"),
        },
    ]
}

pub fn notes(home: &Path) -> Vec<String> {
    let mut n = Vec::new();
    if dir(home).join("AGENTS.override.md").exists() {
        n.push("codex: Codex reads AGENTS.override.md instead of AGENTS.md; add the estado block there yourself".to_string());
    }
    n.push("codex: open /hooks once in the Codex CLI and trust the estado hooks (needed again after any edit to them)".into());
    n
}

pub(super) fn install(v: &mut Value, exe: &Path) -> Result<(), String> {
    let root = obj(v, "hooks.json")?;
    let exe = quote_exe(exe);
    let hooks = child(root, "hooks")?;
    for (event, arg, matcher) in EVENTS {
        let entries = array(hooks, event)?;
        let at = strip_estado(entries);
        let mut new = json!({ "hooks": [{
            "type": "command",
            "command": format!("{exe} hook codex {arg}"),
        }]});
        if matcher {
            new["matcher"] = json!("startup|resume");
        }
        entries.insert(at.unwrap_or(entries.len()), new);
    }
    Ok(())
}

pub(super) fn uninstall(v: &mut Value) -> Result<(), String> {
    strip_hooks(obj(v, "hooks.json")?)
}
