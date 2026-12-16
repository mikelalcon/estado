//! The Antigravity target: `~/.gemini/config/{skills/estado, rules/estado.md, hooks.json}` and
//! the CLI allowlist `~/.gemini/antigravity-cli/settings.json`.

use super::claude::{array, bad, child, obj, quote_exe, remove_from};
use super::ops::is_estado_hook;
use super::{JsonEdit, MANAGED, Op};
use crate::assets;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const HOOK_NAME: &str = "estado";
const ALLOW: &str = "command(estado)";
const FLAT_EVENTS: [(&str, &str); 3] = [
    ("SessionStart", "session-start"),
    ("PreInvocation", "prompt"),
    ("Stop", "stop"),
];
const TOOL_EVENTS: [(&str, &str, &str); 2] = [
    ("PreToolUse", "run_command|ask_question", "pre-tool-use"),
    ("PostToolUse", "*", "post-tool-use"),
];

fn config(home: &Path) -> PathBuf {
    home.join(".gemini").join("config")
}

fn settings(home: &Path) -> PathBuf {
    home.join(".gemini")
        .join("antigravity-cli")
        .join("settings.json")
}

pub fn install_ops(home: &Path, exe: &Path) -> Vec<Op> {
    let skill = config(home).join("skills").join("estado");
    let mut ops: Vec<Op> = assets::skill_files()
        .iter()
        .map(|(rel, content)| Op::WriteFile {
            path: skill.join(rel),
            content: content.to_string(),
        })
        .collect();
    ops.push(Op::WriteOwned {
        path: config(home).join("rules").join("estado.md"),
        content: format!(
            "---\ntrigger: always_on\n---\n<!-- {MANAGED} -->\n{}\n",
            assets::ALWAYS_ON.trim_end()
        ),
    });
    ops.push(Op::EditJson {
        path: config(home).join("hooks.json"),
        edit: JsonEdit::AntigravityHooksInstall {
            exe: exe.to_path_buf(),
        },
    });
    if settings(home).parent().is_some_and(Path::is_dir) {
        ops.push(Op::EditJson {
            path: settings(home),
            edit: JsonEdit::AntigravityCliAllow,
        });
    }
    ops
}

pub fn uninstall_ops(home: &Path) -> Vec<Op> {
    vec![
        Op::RemovePath {
            path: config(home).join("skills").join("estado"),
        },
        Op::RemoveOwned {
            path: config(home).join("rules").join("estado.md"),
        },
        Op::EditJson {
            path: config(home).join("hooks.json"),
            edit: JsonEdit::AntigravityHooksUninstall,
        },
        Op::EditJson {
            path: settings(home),
            edit: JsonEdit::AntigravityCliUnallow,
        },
    ]
}

pub fn notes(installing: bool) -> Vec<String> {
    if installing {
        vec!["antigravity: the CLI allowlist is set. For the App/IDE, allow the command `estado` once in Settings > General > Global Permissions (or Settings > Projects)".into()]
    } else {
        vec!["antigravity: if you allowed `estado` in the App/IDE Settings, remove it there".into()]
    }
}

fn hook_items(wrapper: &serde_json::Map<String, Value>) -> Result<Vec<&Value>, String> {
    let mut out = Vec::new();
    for (key, list) in wrapper {
        if key == "enabled" {
            continue;
        }
        for e in list.as_array().ok_or_else(|| bad(key))? {
            match e.get("hooks").and_then(Value::as_array) {
                Some(inner) => out.extend(inner),
                None => out.push(e),
            }
        }
    }
    Ok(out)
}

fn is_ours(h: &Value) -> bool {
    h.get("command")
        .and_then(Value::as_str)
        .is_some_and(is_estado_hook)
}

pub(super) fn hooks_install(v: &mut Value, exe: &Path) -> Result<(), String> {
    let root = obj(v, "hooks.json")?;
    let mut ours = serde_json::Map::new();
    if let Some(old) = root.get(HOOK_NAME) {
        let old = old.as_object().ok_or_else(|| bad(HOOK_NAME))?;
        if !hook_items(old)?.into_iter().all(is_ours) {
            return Err(format!(
                "the '{HOOK_NAME}' hook entry holds hooks that are not estado's"
            ));
        }
        if let Some(en) = old.get("enabled") {
            ours.insert("enabled".into(), en.clone());
        }
    }
    let exe = quote_exe(exe);
    for (event, arg) in FLAT_EVENTS {
        ours.insert(
            event.into(),
            json!([{"type": "command", "command": format!("{exe} hook antigravity {arg}")}]),
        );
    }
    for (event, matcher, arg) in TOOL_EVENTS {
        ours.insert(
            event.into(),
            json!([{
                "matcher": matcher,
                "hooks": [{"type": "command", "command": format!("{exe} hook antigravity {arg}")}]
            }]),
        );
    }
    root.insert(HOOK_NAME.into(), Value::Object(ours));
    Ok(())
}

pub(super) fn hooks_uninstall(v: &mut Value) -> Result<(), String> {
    let root = obj(v, "hooks.json")?;
    let Some(wrapper) = root.get_mut(HOOK_NAME) else {
        return Ok(());
    };
    let wrapper = obj(wrapper, HOOK_NAME)?;
    hook_items(wrapper)?;
    for (key, list) in wrapper.iter_mut() {
        if key == "enabled" {
            continue;
        }
        let list = list.as_array_mut().expect("checked above");
        for e in list.iter_mut() {
            if let Some(inner) = e.get_mut("hooks").and_then(Value::as_array_mut) {
                inner.retain(|h| !is_ours(h));
            }
        }
        list.retain(|e| match e.get("hooks").and_then(Value::as_array) {
            Some(inner) => !inner.is_empty(),
            None => !is_ours(e),
        });
    }
    wrapper.retain(|k, l| k == "enabled" || l.as_array().is_some_and(|a| !a.is_empty()));
    if wrapper.keys().all(|k| k == "enabled") {
        root.shift_remove(HOOK_NAME);
    }
    Ok(())
}

pub(super) fn cli_allow(v: &mut Value) -> Result<(), String> {
    let root = obj(v, "settings.json")?;
    let allow = array(child(root, "permissions")?, "allow")?;
    if !allow.iter().any(|x| x == ALLOW) {
        allow.push(json!(ALLOW));
    }
    Ok(())
}

pub(super) fn cli_unallow(v: &mut Value) -> Result<(), String> {
    remove_from(obj(v, "settings.json")?, "permissions", "allow", ALLOW)
}
