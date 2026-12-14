//! Per-agent derived inbox files (`.estado/inbox/<handle>`), written ONLY by `estado`
//! inside `Store` transactions alongside canonical `.estado/log`.
//!
//! Each inbox file holds a compact list of pending item ids (recalls + undelivered messages)
//! routed to that agent. Because files are only modified when their content changes (and
//! removed when empty), hooks (`PostToolUse`/`Stop`) and `estado wait --agent <handle>` can
//! check a single per-agent file with a sub-millisecond `stat` and zero false wakeups from
//! unrelated log writes. Deleting `.estado/inbox/` is always safe: any subsequent write or
//! `sync_from_board` rebuilds it deterministically from `.estado/log`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::replay::Board;

/// Fallback inbox name used when no agent has joined the project roster yet.
pub const DEFAULT_INBOX: &str = "_default";
const SYNC_LEN_FILE: &str = ".sync_len";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn inbox_dir(root: &Path) -> PathBuf {
    root.join(crate::project::DIR).join("inbox")
}

pub fn inbox_path(root: &Path, handle: &str) -> PathBuf {
    inbox_dir(root).join(handle)
}

/// Fast, lock-free check: does `handle` currently have any pending inbox items?
/// When `handle` is `None`, checks `_default` (legacy single-agent mode).
pub fn has_pending(root: &Path, handle: Option<&str>) -> bool {
    let key = handle.unwrap_or(DEFAULT_INBOX);
    std::fs::metadata(inbox_path(root, key)).is_ok_and(|m| m.len() > 0)
}

/// Whether `.estado/inbox/` appears out of sync with `.estado/log` (e.g., after a crash between
/// appending to `.estado/log` and completing `sync_from_board`, or manual deletion of `.estado/inbox/`).
pub fn needs_resync(root: &Path, log_path: &Path) -> bool {
    let Ok(log_meta) = std::fs::metadata(log_path) else {
        return false;
    };
    let expected = log_meta.len();
    let sync_path = inbox_dir(root).join(SYNC_LEN_FILE);
    match std::fs::read_to_string(sync_path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        Some(recorded) => recorded != expected,
        None => true,
    }
}

/// Stamp `(len, mtime, ino)` of one agent's inbox file for efficient polling in `estado wait`.
pub fn stamp(root: &Path, handle: &str) -> Option<(u64, SystemTime, u64)> {
    let m = std::fs::metadata(inbox_path(root, handle)).ok()?;
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let ino = 0u64;
    Some((m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH), ino))
}

/// Compute the exact pending inbox lines per agent handle from `board`.
pub fn materialize(board: &Board) -> BTreeMap<String, String> {
    let mut per_agent: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // When `board.master` is set, master-routed items go strictly to `master`.
    // When `board.master` is None, route to every active agent (plus `_default` when no active agents)
    // so unaddressed messages and recalls can never be blackholed.
    let master_targets: Vec<String> = match board.master.as_deref() {
        Some(m) => vec![m.to_string()],
        None => {
            let mut active: Vec<String> = board
                .active_agents()
                .into_iter()
                .map(|a| a.handle.clone())
                .collect();
            active.push(DEFAULT_INBOX.to_string());
            active
        }
    };

    for q in board.current().pending_recalls() {
        for dst in &master_targets {
            per_agent
                .entry(dst.clone())
                .or_default()
                .push(format!("RECALL {}", q.q));
        }
    }

    for m in board.pending_messages() {
        if let Some(recipient) = m.to.as_deref() {
            per_agent
                .entry(recipient.to_string())
                .or_default()
                .push(format!("MESSAGE {}", m.m));
        } else {
            for dst in &master_targets {
                per_agent
                    .entry(dst.clone())
                    .or_default()
                    .push(format!("MESSAGE {}", m.m));
            }
        }
    }

    per_agent
        .into_iter()
        .map(|(k, lines)| {
            let mut body = lines.join("\n");
            body.push('\n');
            (k, body)
        })
        .collect()
}

fn atomic_write(dir: &Path, path: &Path, content: &str) -> bool {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".tmp-{}-{seq}", std::process::id()));
    if std::fs::write(&tmp, content).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

/// Synchronize `.estado/inbox/*` to match `board`.
pub fn sync_from_board(root: &Path, board: &Board) {
    let log_len = std::fs::metadata(root.join(crate::project::DIR).join("log"))
        .map(|m| m.len())
        .unwrap_or(0);
    sync_from_board_len(root, board, log_len);
}

/// Synchronize `.estado/inbox/*` to match `board` and record `log_len` in `.sync_len`.
///
/// Only writes files whose contents changed and removes files that became empty so
/// unchanged agents never see spurious mtime/size changes. Best-effort I/O errors are ignored
/// because `.estado/log` is the canonical source of truth.
pub fn sync_from_board_len(root: &Path, board: &Board, log_len: u64) {
    let desired = materialize(board);
    let dir = inbox_dir(root);

    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }

    let mut ok = true;
    let mut keep = BTreeSet::new();
    for (handle, content) in &desired {
        keep.insert(handle.clone());
        let path = dir.join(handle);
        let unchanged = std::fs::read_to_string(&path)
            .ok()
            .is_some_and(|cur| cur == *content);
        if !unchanged && !atomic_write(&dir, &path, content) {
            ok = false;
        }
    }

    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            if !keep.contains(name.as_ref()) && entry.path().is_file() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    if ok {
        let sync_path = dir.join(SYNC_LEN_FILE);
        let _ = atomic_write(&dir, &sync_path, &format!("{log_len}\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::parse_all;
    use crate::replay::replay;

    fn board_from(lines: &[&str]) -> Board {
        let mut s = String::from("# estado log v1\n");
        for l in lines {
            s.push_str("2026-12-10T15:00:00+00:00 ");
            s.push_str(l);
            s.push('\n');
        }
        replay(&parse_all(&s))
    }

    #[test]
    fn sync_routes_unaddressed_to_master_and_targeted_to_peer_without_touching_others() {
        let d = tempfile::tempdir().unwrap();
        let root = crate::project::init(d.path()).unwrap();

        let b1 = board_from(&[
            r#"AGENT_JOIN agy-squirrel antigravity sky push s1 "/tmp/p""#,
            r#"AGENT_JOIN codex-otter codex emerald pull s2 "/tmp/p""#,
            r#"MESSAGE M1 "For master""#,
            r#"MESSAGE M2 @codex-otter "For codex""#,
        ]);
        sync_from_board(&root, &b1);
        assert!(has_pending(&root, Some("agy-squirrel")));
        assert!(has_pending(&root, Some("codex-otter")));
        assert!(!has_pending(&root, Some("claude-fox")));
        assert_eq!(
            std::fs::read_to_string(inbox_path(&root, "agy-squirrel")).unwrap(),
            "MESSAGE M1\n"
        );
        assert_eq!(
            std::fs::read_to_string(inbox_path(&root, "codex-otter")).unwrap(),
            "MESSAGE M2\n"
        );

        // Delivering M2 removes codex-otter's inbox while keeping agy-squirrel's intact.
        let b2 = board_from(&[
            r#"AGENT_JOIN agy-squirrel antigravity sky push s1 "/tmp/p""#,
            r#"AGENT_JOIN codex-otter codex emerald pull s2 "/tmp/p""#,
            r#"MESSAGE M1 "For master""#,
            r#"MESSAGE M2 @codex-otter "For codex""#,
            r#"MESSAGE_DELIVERED M2 @codex-otter"#,
        ]);
        sync_from_board(&root, &b2);
        assert!(has_pending(&root, Some("agy-squirrel")));
        assert!(!has_pending(&root, Some("codex-otter")));
        assert!(!inbox_path(&root, "codex-otter").exists());
    }

    #[test]
    fn leaving_master_auto_promotes_remaining_agent_and_routes_unaddressed_cleanly() {
        let d = tempfile::tempdir().unwrap();
        let root = crate::project::init(d.path()).unwrap();

        let b = board_from(&[
            r#"AGENT_JOIN agy-squirrel antigravity sky push s1 "/tmp/p""#,
            r#"AGENT_JOIN codex-otter codex emerald pull s2 "/tmp/p""#,
            r#"AGENT_LEAVE agy-squirrel "done""#,
            r#"MESSAGE M1 "For remaining agent""#,
        ]);
        assert_eq!(b.master.as_deref(), Some("codex-otter"));
        sync_from_board(&root, &b);
        assert!(has_pending(&root, Some("codex-otter")));
        assert!(!has_pending(&root, Some("agy-squirrel")));
    }
}
