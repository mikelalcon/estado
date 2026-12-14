//! What `/log` and `/view` return: the raw log from a line on, and the board computed
//! from it in the shapes thin clients draw (the same words as the terminal viewer).

use estado_core::event::{Event, Stall};
use estado_core::ids::TaskId;
use estado_core::presence::Presence;
use estado_core::replay::{Board, Plan, Status, Task};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// Lines per `/log` answer, at most; `more` says there are others after `next`.
pub const MAX_LINES: usize = 5000;
/// Events in `recent`.
pub const RECENT: usize = 20;
/// Per-task history entries in `/view`.
const TASK_HISTORY_MAX: usize = 50;

#[derive(Clone)]
pub struct CachedLog {
    pub board: Arc<Board>,
    pub log_lines: usize,
    pub size: usize,
    pub log_id: String,
    mtime: Option<SystemTime>,
}

fn board_cache() -> &'static Mutex<HashMap<PathBuf, CachedLog>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedLog>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Load a project's replayed `Board`, reusing the cached replay whenever `(size, mtime, log_id)`
/// is unchanged so SSE-triggered refreshes don't re-parse untouched logs from byte 0.
pub fn load_cached_board(root: &Path) -> std::io::Result<CachedLog> {
    let path = root.join(estado_core::project::DIR).join("log");
    let meta = std::fs::metadata(&path)?;
    let size = meta.len() as usize;
    let mtime = meta.modified().ok();
    let cur_id = log_id_of(&path);
    {
        let cache = board_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&path)
            && hit.size == size
            && hit.mtime == mtime
            && hit.log_id == cur_id
        {
            return Ok(hit.clone());
        }
    }
    let bytes = std::fs::read(&path)?;
    let log_lines = complete_lines(&bytes).len();
    let board = Arc::new(estado_core::replay::replay(
        &estado_core::format::parse_all(&String::from_utf8_lossy(&bytes)),
    ));
    let entry = CachedLog {
        board,
        log_lines,
        size: bytes.len(),
        log_id: log_id(&bytes),
        mtime,
    };
    let mut cache = board_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(path, entry.clone());
    Ok(entry)
}

/// The complete lines of `bytes` (a last line with no newline is still being written).
fn complete_lines(bytes: &[u8]) -> Vec<String> {
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    String::from_utf8_lossy(&bytes[..end])
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect::<Vec<_>>()
        .split_last()
        .map(|(_, init)| init.to_vec())
        .unwrap_or_default()
}

/// The log's identity when it has no event yet.
pub const EMPTY_ID: &str = "empty";

/// The first complete line that is not the header (or a comment): the log's first event.
fn first_event(r: impl std::io::BufRead) -> Option<Vec<u8>> {
    let mut r = r;
    for _ in 0..16 {
        let mut line = Vec::new();
        r.read_until(b'\n', &mut line).ok()?;
        if line.last() != Some(&b'\n') {
            return None;
        }
        if !line.starts_with(b"#") && !line.trim_ascii().is_empty() {
            return Some(line);
        }
    }
    None
}

fn id_of(first: Option<Vec<u8>>) -> String {
    first.map_or_else(
        || EMPTY_ID.to_string(),
        |l| super::creds::fingerprint(&l)[..12].to_string(),
    )
}

/// Which log this is: a short hash of its first event (the first line after the header,
/// which carries its time), or `empty`. A log replaced by hand gets a new one, even when
/// it grew past the old size; a log that only grew keeps it.
pub fn log_id(bytes: &[u8]) -> String {
    id_of(first_event(bytes))
}

/// `log_id` of the file at `path`, reading only its first lines.
pub fn log_id_of(path: &std::path::Path) -> String {
    id_of(
        std::fs::File::open(path)
            .ok()
            .and_then(|f| first_event(std::io::BufReader::new(f))),
    )
}

/// `/log?from=N`: lines `from..next` of the log, its size in bytes, its identity, and
/// whether more follow.
pub fn log_from(bytes: &[u8], from: usize, max: usize) -> Value {
    let all = complete_lines(bytes);
    let start = from.min(all.len());
    let end = start.saturating_add(max).min(all.len());
    json!({
        "from": from,
        "next": end,
        "lines": &all[start..end],
        "size": bytes.len(),
        "log_id": log_id(bytes),
        "more": end < all.len(),
    })
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::Defined => "defined",
        Status::InProgress => "in_progress",
        Status::Stalled => "stalled",
        Status::Done => "done",
        Status::Failed => "failed",
        Status::Cancelled => "cancelled",
    }
}

fn ts(t: jiff::Timestamp) -> String {
    t.to_string()
}

fn task_durations(plan: &Plan, id: TaskId, now: jiff::Timestamp) -> (u64, u64) {
    let mut working: i64 = 0;
    let mut waiting: i64 = 0;
    let mut phase: Option<(bool, jiff::Timestamp)> = None;
    let acc =
        |p: Option<(bool, jiff::Timestamp)>, at: jiff::Timestamp, w: &mut i64, wt: &mut i64| {
            if let Some((is_work, since)) = p {
                let dt = (at.as_second() - since.as_second()).max(0);
                if is_work {
                    *w += dt;
                } else {
                    *wt += dt;
                }
            }
        };
    for it in &plan.timeline {
        let (Some(at), Some(ev)) = (it.at, it.event.as_ref()) else {
            continue;
        };
        if estado_core::summary::event_task(ev) != Some(id) {
            continue;
        }
        match ev {
            Event::Start { .. } | Event::Resume { .. } => {
                acc(phase, at, &mut working, &mut waiting);
                phase = Some((true, at));
            }
            Event::Progress { .. } => {
                if !matches!(phase, Some((true, _))) {
                    acc(phase, at, &mut working, &mut waiting);
                    phase = Some((true, at));
                }
            }
            Event::Stall { .. } => {
                acc(phase, at, &mut working, &mut waiting);
                phase = Some((false, at));
            }
            Event::Done { .. } | Event::Fail { .. } | Event::Cancel { .. } => {
                acc(phase, at, &mut working, &mut waiting);
                phase = None;
            }
            _ => {}
        }
    }
    acc(phase, now, &mut working, &mut waiting);
    (working.max(0) as u64, waiting.max(0) as u64)
}

fn task_history(plan: &Plan, id: TaskId) -> Vec<Value> {
    use estado_core::summary::{event_task, phrase};
    plan.timeline
        .iter()
        .rev()
        .filter_map(|it| {
            let ev = it.event.as_ref()?;
            if event_task(ev) != Some(id) {
                return None;
            }
            Some(json!({
                "at": it.at.map(ts),
                "text": phrase(ev)?,
                "reconstructed": it.reconstructed,
            }))
        })
        .take(TASK_HISTORY_MAX)
        .collect()
}

fn task(plan: &Plan, t: &Task, now: jiff::Timestamp) -> Value {
    let stall = t.stall.as_ref().map(|s| match s {
        Stall::Question(q) => json!({ "question": q.to_string() }),
        Stall::Text(r) => json!({ "reason": r }),
    });
    let (working_secs, waiting_secs) = task_durations(plan, t.id, now);
    let context: Vec<Value> = t
        .context
        .iter()
        .rev()
        .map(|(at, text)| json!({ "at": ts(*at), "text": text }))
        .collect();
    json!({
        "id": t.id.to_string(),
        "parent": t.id.parent().map(|p| p.to_string()),
        "title": t.title,
        "status": status_word(t.status),
        "pct": plan.pct(t.id),
        "msg": t.msg,
        "slow": t.slow,
        "stall": stall,
        "ready_to_resume": plan.ready_to_resume(t.id),
        "commits": t.commits,
        "no_commit": t.no_commit,
        "pushed": t.pushed,
        "pr": t.pr,
        "description": t.description,
        "context": context,
        "history": task_history(plan, t.id),
        "expect_secs": t.expect_secs,
        "priority": t.priority,
        "active_since": t.active_since.map(ts),
        "working_secs": working_secs,
        "waiting_secs": waiting_secs,
        "created": ts(t.created),
        "updated": ts(t.updated),
    })
}

pub(crate) fn question_json(q: &estado_core::replay::Question) -> Value {
    use estado_core::replay::QState;
    let (state, resolution) = match &q.state {
        QState::Open => ("open", None),
        QState::Answered(a) => ("answered", Some(a.as_str())),
        QState::Retired(r) => ("retired", Some(r.as_str())),
    };
    let reply_history: Vec<Value> = q
        .reply_history
        .iter()
        .map(|(at, k, t)| json!({ "at": ts(*at), "how": k.word(), "text": t }))
        .collect();
    json!({
        "q": q.q.to_string(),
        "task": q.task.map(|t| t.to_string()),
        "text": q.text,
        "state": state,
        "resolution": resolution,
        "resolved_at": q.resolved_at.map(ts),
        "asked": ts(q.asked),
        "pick": q.pick.as_ref().map(|(_, p)| p),
        "sure": q.pick.as_ref().map(|(s, _)| s),
        "options": q.options,
        "why": q.why,
        "priority": q.priority,
        "recall_pending": q.recall_pending,
        "reply": q.reply.as_ref().map(|(k, t)| json!({ "how": k.word(), "text": t })),
        "reply_history": reply_history,
    })
}

fn sessions_json(plan: &Plan, home: Option<&Path>) -> Vec<Value> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in plan.sessions.iter().rev() {
        if seen.insert(s.agent.as_str()) {
            out.push(json!({
                "agent": s.agent,
                "id": s.id,
                "folder": s.folder,
                "at": ts(s.at),
                "resume": estado_core::status::resume_command(s, home),
            }));
        }
    }
    out
}

/// The plan's latest events in plain words, newest first.
fn recent(plan: &Plan, n: usize) -> Vec<Value> {
    use estado_core::summary::{event_task, phrase};
    plan.timeline
        .iter()
        .rev()
        .filter_map(|it| {
            let ev = it.event.as_ref()?;
            Some(json!({
                "at": it.at.map(ts),
                "task": event_task(ev).map(|t| t.to_string()),
                "text": phrase(ev)?,
                "reconstructed": it.reconstructed,
            }))
        })
        .take(n)
        .collect()
}

/// `/view`: the current plan as thin clients draw it.
pub fn view(
    id: &str,
    name: &str,
    board: &Board,
    presence: Presence,
    log_lines: usize,
    size: usize,
) -> Value {
    view_with_home(
        id,
        name,
        board,
        presence,
        log_lines,
        size,
        estado_core::registry::home().as_deref(),
        estado_core::clock::now().timestamp(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn view_with_home(
    id: &str,
    name: &str,
    board: &Board,
    presence: Presence,
    log_lines: usize,
    size: usize,
    home: Option<&Path>,
    now: jiff::Timestamp,
) -> Value {
    let name = board.name.as_deref().unwrap_or(name);
    let plan = board.current();
    let (done, total) = plan.counts();
    let tasks: Vec<Value> = plan
        .visible_tasks()
        .iter()
        .map(|t| task(plan, t, now))
        .collect();
    let questions: Vec<Value> = plan
        .open_questions()
        .iter()
        .map(|q| question_json(q))
        .collect();
    let resolved_questions: Vec<Value> = plan
        .resolved_questions()
        .iter()
        .map(|q| question_json(q))
        .collect();
    let decisions: Vec<Value> = plan
        .decisions
        .iter()
        .map(|d| {
            json!({
                "d": d.d.to_string(),
                "q": d.q.map(|q| q.to_string()),
                "task": d.task.map(|t| t.to_string()),
                "text": d.text,
                "body": d.body,
                "at": ts(d.at),
                "alts": d.alts,
            })
        })
        .collect();
    let messages: Vec<Value> = board
        .messages
        .values()
        .map(|m| {
            json!({
                "m": m.m.to_string(),
                "target": m.target.map(|t| t.to_string()),
                "text": m.text,
                "from": m.from,
                "at": ts(m.at),
                "delivered": m.delivered,
                "replies": m.replies.iter().map(|(at, t)| json!({ "at": ts(*at), "text": t })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "id": id,
        "name": name,
        "about": board.about,
        "presence": super::api::presence_word(presence),
        "plan": { "number": plan.number, "started": plan.started.map(ts) },
        "log_lines": log_lines,
        "size": size,
        "counts": { "done": done, "total": total },
        "tasks": tasks,
        "questions": questions,
        "resolved_questions": resolved_questions,
        "decisions": decisions,
        "messages": messages,
        "recent": recent(plan, RECENT),
        "sessions": sessions_json(plan, home),
    })
}

/// `/view` for a project root: uses the cached board replay when the log is unchanged.
pub fn view_of(root: &std::path::Path, id: &str) -> std::io::Result<Value> {
    view_of_with_home(root, id, estado_core::registry::home().as_deref())
}

pub fn view_of_with_home(
    root: &std::path::Path,
    id: &str,
    home: Option<&Path>,
) -> std::io::Result<Value> {
    let cached = load_cached_board(root)?;
    let presence = estado_core::presence::of(root, std::time::SystemTime::now());
    let mut v = view_with_home(
        id,
        &cached.board.display_name(root),
        &cached.board,
        presence,
        cached.log_lines,
        cached.size,
        home,
        estado_core::clock::now().timestamp(),
    );
    v["log_id"] = cached.log_id.into();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use estado_core::format::parse_all;
    use estado_core::replay::replay;

    #[test]
    fn log_id_follows_the_first_event() {
        let h = "# estado log v1\n";
        assert_eq!(log_id(b""), "empty");
        assert_eq!(log_id(h.as_bytes()), "empty");
        assert_eq!(
            log_id(format!("{h}T NEW_TASK 1").as_bytes()),
            "empty",
            "torn line"
        );
        let a = format!("{h}T NEW_TASK 1 \"a\"\n");
        let grown = format!("{a}T NEW_TASK 2 \"b\"\n");
        let other = format!("{h}T NEW_TASK 1 \"z\"\n");
        assert_eq!(log_id(a.as_bytes()).len(), 12);
        assert_eq!(log_id(a.as_bytes()), log_id(grown.as_bytes()));
        assert_ne!(log_id(a.as_bytes()), log_id(other.as_bytes()));
        assert_eq!(
            log_from(grown.as_bytes(), 0, 9)["log_id"],
            log_id(a.as_bytes())
        );
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("log");
        std::fs::write(&p, &grown).unwrap();
        assert_eq!(log_id_of(&p), log_id(a.as_bytes()));
        assert_eq!(log_id_of(&d.path().join("none")), "empty");
    }

    #[test]
    fn log_from_skips_and_holds_a_torn_line() {
        let b = b"a\nb\nc\npartial";
        let v = log_from(b, 1, 10);
        assert_eq!(v["lines"], json!(["b", "c"]));
        assert_eq!(
            (v["next"].as_u64(), v["more"].as_bool()),
            (Some(3), Some(false))
        );
        assert_eq!(v["size"], b.len());
        let v = log_from(b, 0, 2);
        assert_eq!(v["lines"], json!(["a", "b"]));
        assert_eq!(v["more"], true);
        // Past the end (the log shrank): nothing, and next says where it ends.
        let v = log_from(b, 9, 10);
        assert_eq!(
            (v["lines"].as_array().unwrap().len(), v["next"].as_u64()),
            (0, Some(3))
        );
        assert_eq!(log_from(b"", 0, 5)["lines"], json!([]));
        assert_eq!(log_from(b"x\r\n\n", 0, 5)["lines"], json!(["x", ""]));
    }

    #[test]
    fn view_has_tasks_questions_decisions_messages_recent() {
        let log = "\
2026-12-10T10:00:00+00:00 NEW_TASK 1 \"Saving\"
2026-12-10T10:01:00+00:00 OPEN_QUESTION Q1 1 \"Keep old saves?\"
2026-12-10T10:01:00+00:00 TASK_STALLED 1 Q1
2026-12-10T10:02:00+00:00 MESSAGE M1 \"hi\" \"pixel\"
2026-12-10T10:03:00+00:00 MESSAGE_REPLY M1 \"hello\"
";
        let board = replay(&parse_all(log));
        let v = view("abc", "proj", &board, Presence::Active, 5, log.len());
        assert_eq!(v["presence"], "active");
        assert_eq!(v["tasks"][0]["stall"], json!({ "question": "Q1" }));
        assert_eq!(v["tasks"][0]["status"], "stalled");
        assert_eq!(v["questions"][0]["text"], "Keep old saves?", "{v:#}");
        assert_eq!(v["messages"][0]["from"], "pixel");
        assert_eq!(v["messages"][0]["replies"][0]["text"], "hello");
        assert_eq!(v["recent"][0]["text"], "agent replied to M1: hello");
        assert_eq!(v["counts"], json!({ "done": 0, "total": 1 }));
    }

    #[test]
    fn view_includes_sessions_context_history_expect_and_durations() {
        let log = "\
2026-12-10T10:00:00+00:00 SESSION antigravity abc-123 \"/home/u/proj\"
2026-12-10T10:00:00+00:00 NEW_TASK 1 \"Build cache\"
2026-12-10T10:01:00+00:00 TASK_STARTED 1
2026-12-10T10:01:00+00:00 TASK_EXPECT 1 900s
2026-12-10T10:03:00+00:00 TASK_CONTEXT 1 \"Keyed by size+mtime+log_id\"
2026-12-10T10:04:00+00:00 TASK_STALLED 1 \"waiting on review\"
2026-12-10T10:06:00+00:00 TASK_RESUMED 1 \"approved\"
";
        let board = replay(&parse_all(log));
        let now: jiff::Timestamp = "2026-12-10T10:10:00Z".parse().unwrap();
        let v = view_with_home(
            "abc",
            "proj",
            &board,
            Presence::Active,
            7,
            log.len(),
            Some(Path::new("/home/u")),
            now,
        );
        assert_eq!(v["sessions"][0]["agent"], "antigravity");
        assert_eq!(
            v["sessions"][0]["resume"],
            "cd ~/proj && agy --resume abc-123"
        );
        let t = &v["tasks"][0];
        assert_eq!(t["expect_secs"], 900);
        assert_eq!(t["active_since"], "2026-12-10T10:06:00Z");
        // Worked 10:01..10:04 (180s) + 10:06..10:10 (240s) = 420s; waited 10:04..10:06 = 120s.
        assert_eq!(t["working_secs"], 420);
        assert_eq!(t["waiting_secs"], 120);
        assert_eq!(t["context"][0]["text"], "Keyed by size+mtime+log_id");
        assert!(!t["history"].as_array().unwrap().is_empty());
    }

    #[test]
    fn board_cache_hits_and_invalidates_on_append() {
        let d = tempfile::tempdir().unwrap();
        let estado_dir = d.path().join(".estado");
        std::fs::create_dir_all(&estado_dir).unwrap();
        let log_path = estado_dir.join("log");
        std::fs::write(
            &log_path,
            "# estado log v1\n2026-12-10T10:00:00+00:00 NEW_TASK 1 \"First\"\n",
        )
        .unwrap();
        let first = load_cached_board(d.path()).unwrap();
        let second = load_cached_board(d.path()).unwrap();
        assert!(
            Arc::ptr_eq(&first.board, &second.board),
            "expected cache hit"
        );
        assert_eq!(first.board.current().counts(), (0, 1));

        std::fs::write(
            &log_path,
            "# estado log v1\n2026-12-10T10:00:00+00:00 NEW_TASK 1 \"First\"\n2026-12-10T10:01:00+00:00 TASK_DONE 1\n",
        )
        .unwrap();
        let third = load_cached_board(d.path()).unwrap();
        assert!(
            !Arc::ptr_eq(&first.board, &third.board),
            "expected cache invalidation"
        );
        assert_eq!(third.board.current().counts(), (1, 1));
    }
}
