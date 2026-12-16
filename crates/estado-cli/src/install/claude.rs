//! The Claude Code target: `~/.claude/{skills/estado, CLAUDE.md, settings.json}`.

use super::ops::is_estado_hook;
use super::{JsonEdit, Op};
use crate::assets;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const MATCHER: &str = "startup|resume|compact|clear";
const ALLOW: &str = "Bash(estado:*)";
const EXCLUDED: &str = "estado";
const EVENTS: [(&str, &str, bool); 5] = [
    ("SessionStart", "session-start", true),
    ("UserPromptSubmit", "prompt", false),
    ("PermissionRequest", "permission-request", false),
    ("PostToolUse", "post-tool-use", false),
    ("Stop", "stop", false),
];

fn dir(home: &Path) -> PathBuf {
    home.join(".claude")
}

pub fn install_ops(home: &Path, exe: &Path) -> Vec<Op> {
    let skill = dir(home).join("skills").join("estado");
    let mut ops: Vec<Op> = assets::skill_files()
        .iter()
        .map(|(rel, content)| Op::WriteFile {
            path: skill.join(rel),
            content: content.to_string(),
        })
        .collect();
    ops.push(Op::UpsertBlock {
        path: dir(home).join("CLAUDE.md"),
        block: assets::ALWAYS_ON.to_string(),
    });
    ops.push(Op::EditJson {
        path: dir(home).join("settings.json"),
        edit: JsonEdit::ClaudeInstall {
            exe: exe.to_path_buf(),
        },
    });
    ops
}

pub fn uninstall_ops(home: &Path) -> Vec<Op> {
    vec![
        Op::RemovePath {
            path: dir(home).join("skills").join("estado"),
        },
        Op::RemoveBlock {
            path: dir(home).join("CLAUDE.md"),
        },
        Op::EditJson {
            path: dir(home).join("settings.json"),
            edit: JsonEdit::ClaudeUninstall,
        },
    ]
}

/// The executable as it goes into a shell command line.
pub fn quote_exe(exe: &Path) -> String {
    let s = exe.display().to_string();
    if s.contains(' ') {
        format!("\"{s}\"")
    } else {
        s
    }
}

pub(super) fn bad(what: &str) -> String {
    format!("{what} has an unexpected shape")
}

pub(super) fn obj<'a>(v: &'a mut Value, what: &str) -> Result<&'a mut Map<String, Value>, String> {
    v.as_object_mut().ok_or_else(|| bad(what))
}

/// The object under `key`, created if missing.
pub(super) fn child<'a>(
    m: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    obj(m.entry(key).or_insert_with(|| json!({})), key)
}

pub(super) fn array<'a>(
    m: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Vec<Value>, String> {
    m.entry(key)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| bad(key))
}

fn entry_commands(e: &Value) -> Vec<&str> {
    e.get("hooks")
        .and_then(Value::as_array)
        .map(|hs| {
            hs.iter()
                .filter_map(|h| h.get("command").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

/// Drop estado hook commands from `entries`; entries left without hooks go too.
/// Returns the index of the first entry that held only estado hooks.
pub(super) fn strip_estado(entries: &mut Vec<Value>) -> Option<usize> {
    let mut first_pure = None;
    let mut keep = Vec::new();
    for mut e in std::mem::take(entries) {
        let cmds = entry_commands(&e);
        let has = cmds.iter().any(|c| is_estado_hook(c));
        if !has {
            keep.push(e);
            continue;
        }
        let pure = e.get("hooks").and_then(Value::as_array).is_some_and(|hs| {
            hs.iter().all(|h| {
                h.get("type").and_then(Value::as_str) == Some("command")
                    && h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(is_estado_hook)
            })
        });
        if pure {
            first_pure.get_or_insert(keep.len());
            continue;
        }
        if let Some(hs) = e.get_mut("hooks").and_then(Value::as_array_mut) {
            hs.retain(|h| {
                !h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(is_estado_hook)
            });
        }
        keep.push(e);
    }
    *entries = keep;
    first_pure
}

pub(super) fn install(v: &mut Value, exe: &Path) -> Result<(), String> {
    let root = obj(v, "settings.json")?;
    let exe = quote_exe(exe);
    let hooks = child(root, "hooks")?;
    for (event, arg, matcher) in EVENTS {
        let entries = array(hooks, event)?;
        let at = strip_estado(entries);
        let mut new = json!({ "hooks": [{
            "type": "command",
            "command": format!("{exe} hook claude {arg}"),
        }]});
        if matcher {
            new["matcher"] = json!(MATCHER);
        }
        entries.insert(at.unwrap_or(entries.len()), new);
    }
    let allow = array(child(root, "permissions")?, "allow")?;
    if !allow.iter().any(|x| x == ALLOW) {
        allow.push(json!(ALLOW));
    }
    let excluded = array(child(root, "sandbox")?, "excludedCommands")?;
    if !excluded.iter().any(|x| x == EXCLUDED) {
        excluded.push(json!(EXCLUDED));
    }
    Ok(())
}

pub(super) fn uninstall(v: &mut Value) -> Result<(), String> {
    let root = obj(v, "settings.json")?;
    strip_hooks(root)?;
    remove_from(root, "permissions", "allow", ALLOW)?;
    remove_from(root, "sandbox", "excludedCommands", EXCLUDED)?;
    Ok(())
}

/// Remove every estado hook from `root["hooks"]`, dropping what that leaves empty.
pub(super) fn strip_hooks(root: &mut Map<String, Value>) -> Result<(), String> {
    if let Some(hooks) = root.get_mut("hooks") {
        let hooks = obj(hooks, "hooks")?;
        let mut emptied = Vec::new();
        for (name, list) in hooks.iter_mut() {
            let entries = list.as_array_mut().ok_or_else(|| bad(name))?;
            let before = entries.clone();
            strip_estado(entries);
            if entries.is_empty() && !before.is_empty() {
                emptied.push(name.clone());
            }
        }
        let any = !emptied.is_empty();
        for name in emptied {
            hooks.shift_remove(&name);
        }
        if any && hooks.is_empty() {
            root.shift_remove("hooks");
        }
    }
    Ok(())
}

/// Remove `item` from `root[outer][inner]`, dropping whatever that leaves empty.
pub(super) fn remove_from(
    root: &mut Map<String, Value>,
    outer: &str,
    inner: &str,
    item: &str,
) -> Result<(), String> {
    let Some(o) = root.get_mut(outer) else {
        return Ok(());
    };
    let o = obj(o, outer)?;
    if let Some(list) = o.get_mut(inner) {
        let list = list.as_array_mut().ok_or_else(|| bad(inner))?;
        let before = list.len();
        list.retain(|x| x != item);
        if list.len() != before {
            if list.is_empty() {
                o.shift_remove(inner);
            }
            if o.is_empty() {
                root.shift_remove(outer);
            }
        }
    }
    Ok(())
}
