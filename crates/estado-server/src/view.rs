//! What `/log` and `/view` return: the raw log from a line on, and the board computed
//! from it in the shapes thin clients draw (the same words as the terminal viewer).

use estado_core::event::{Event, Stall};
use estado_core::ids::TaskId;
use estado_core::presence::Presence;
use estado_core::replay::{Board, Plan, Status, Task};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// Lines per `/log` answer, at most; `more` says there are others after `next`.
pub const MAX_LINES: usize = 5000;
/// Events in `recent`.
pub const RECENT: usize = 20;
/// Per-task history entries in `/view`.
const TASK_HISTORY_MAX: usize = 50;
/// Maximum inactive historical agents included in `/view` (all active agents are always kept).
const MAX_INACTIVE_AGENTS: usize = 20;
/// Maximum delivered messages included in `/view` (all undelivered messages are always kept).
const MAX_DELIVERED_MESSAGES: usize = 200;
/// Maximum resolved questions included in `/view`.
const MAX_RESOLVED_QUESTIONS: usize = 100;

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

/// Remove a project (passed as either its project root or its `.estado/log` path) from the
/// in-memory board replay cache so forgotten projects do not stay resident forever.
pub fn prune_board_cache(path: &Path) {
    let mut cache = board_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.remove(path);
    cache.remove(&path.join(estado_core::project::DIR).join("log"));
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
    let mut file = std::fs::File::open(&path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    // Capture post-read metadata from the same file descriptor so a concurrent append
    // during read doesn't get paired with a stale pre-read mtime/size.
    let post_mtime = file
        .metadata()
        .ok()
        .and_then(|m| m.modified().ok())
        .or(mtime);
    // Drop any trailing torn line lacking `\n` before parsing.
    let complete_end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let complete = &bytes[..complete_end];
    let log_lines = complete_lines(complete).len();
    let board = Arc::new(estado_core::replay::replay(
        &estado_core::format::parse_all(&String::from_utf8_lossy(complete)),
    ));
    let entry = CachedLog {
        board,
        log_lines,
        size: bytes.len(),
        log_id: log_id(complete),
        mtime: post_mtime,
    };
    let mut cache = board_cache().lock().unwrap_or_else(|e| e.into_inner());
    let should_insert = match cache.get(&path) {
        None => true,
        Some(prev) => prev.log_id != entry.log_id || entry.size >= prev.size,
    };
    if should_insert {
        cache.insert(path, entry.clone());
    }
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

#[derive(Default)]
struct TaskTimelineIndex {
    working: i64,
    waiting: i64,
    phase: Option<(bool, jiff::Timestamp)>,
    /// Up to `TASK_HISTORY_MAX` most recent entries (newest at the back, reversed on read).
    history: VecDeque<Value>,
}

impl TaskTimelineIndex {
    fn acc(&mut self, at: jiff::Timestamp) {
        if let Some((is_work, since)) = self.phase {
            let dt = (at.as_second() - since.as_second()).max(0);
            if is_work {
                self.working += dt;
            } else {
                self.waiting += dt;
            }
        }
    }

    fn durations(&self, now: jiff::Timestamp) -> (u64, u64) {
        let mut working = self.working;
        let mut waiting = self.waiting;
        if let Some((is_work, since)) = self.phase {
            let dt = (now.as_second() - since.as_second()).max(0);
            if is_work {
                working += dt;
            } else {
                waiting += dt;
            }
        }
        (working.max(0) as u64, waiting.max(0) as u64)
    }

    fn history_newest_first(&self) -> Vec<Value> {
        self.history.iter().rev().cloned().collect()
    }
}

/// Pre-compute per-task durations and bounded history in a single O(E) pass over `plan.timeline`.
fn build_task_timeline_index(plan: &Plan) -> HashMap<TaskId, TaskTimelineIndex> {
    use estado_core::summary::{event_task, phrase};
    let mut index: HashMap<TaskId, TaskTimelineIndex> = HashMap::new();
    for it in &plan.timeline {
        let Some(ev) = it.event.as_ref() else {
            continue;
        };
        let Some(id) = event_task(ev) else {
            continue;
        };
        let entry = index.entry(id).or_default();
        if let Some(at) = it.at {
            match ev {
                Event::Start { .. } | Event::Resume { .. } => {
                    entry.acc(at);
                    entry.phase = Some((true, at));
                }
                Event::Progress { .. } => {
                    if !matches!(entry.phase, Some((true, _))) {
                        entry.acc(at);
                        entry.phase = Some((true, at));
                    }
                }
                Event::Stall { .. } => {
                    entry.acc(at);
                    entry.phase = Some((false, at));
                }
                Event::Done { .. } | Event::Fail { .. } | Event::Cancel { .. } => {
                    entry.acc(at);
                    entry.phase = None;
                }
                _ => {}
            }
        }
        if let Some(text) = phrase(ev) {
            if entry.history.len() == TASK_HISTORY_MAX {
                entry.history.pop_front();
            }
            entry.history.push_back(json!({
                "at": it.at.map(ts),
                "text": text,
                "reconstructed": it.reconstructed,
            }));
        }
    }
    index
}

fn task(plan: &Plan, t: &Task, now: jiff::Timestamp, stats: Option<&TaskTimelineIndex>) -> Value {
    let stall = t.stall.as_ref().map(|s| match s {
        Stall::Question(q) => json!({ "question": q.to_string() }),
        Stall::Text(r) => json!({ "reason": r }),
    });
    let (working_secs, waiting_secs) = stats.map_or((0, 0), |s| s.durations(now));
    let history = stats.map_or_else(Vec::new, TaskTimelineIndex::history_newest_first);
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
        "history": history,
        "expect_secs": t.expect_secs,
        "priority": t.priority,
        "owner": t.owner,
        "offered_to": t.offered_to.as_ref().map(|o| json!({
            "from": o.from,
            "to": o.to,
            "note": o.note,
            "at": ts(o.at),
        })),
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
    let pick_history: Vec<Value> = q
        .pick_history
        .iter()
        .map(|(at, sure, text)| json!({ "at": ts(*at), "sure": sure, "text": text }))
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
        "pick_history": pick_history,
        "options": q.options,
        "why": q.why,
        "priority": q.priority,
        "recall_pending": q.recall_pending,
        "reply": q.reply.as_ref().map(|(k, t)| json!({ "how": k.word(), "text": t })),
        "reply_history": reply_history,
    })
}

fn sessions_json(board: &Board, home: Option<&Path>) -> Vec<Value> {
    estado_core::status::recent_sessions(board)
        .into_iter()
        .map(|s| {
            json!({
                "agent": s.agent,
                "id": s.id,
                "folder": s.folder,
                "at": ts(s.at),
                "resume": estado_core::status::resume_command(&s, home),
            })
        })
        .collect()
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
    view_inner(id, name, board, presence, log_lines, size, home, now, None)
}

#[allow(clippy::too_many_arguments)]
fn view_inner(
    id: &str,
    name: &str,
    board: &Board,
    presence: Presence,
    log_lines: usize,
    size: usize,
    home: Option<&Path>,
    now: jiff::Timestamp,
    root: Option<&Path>,
) -> Value {
    let name = board.name.as_deref().unwrap_or(name);
    let plan = board.current();
    let (done, total) = plan.counts();
    let task_index = build_task_timeline_index(plan);
    let tasks: Vec<Value> = plan
        .visible_tasks()
        .iter()
        .map(|t| task(plan, t, now, task_index.get(&t.id)))
        .collect();
    let questions: Vec<Value> = plan
        .open_questions()
        .iter()
        .map(|q| question_json(q))
        .collect();
    let resolved_questions: Vec<Value> = plan
        .resolved_questions()
        .into_iter()
        .take(MAX_RESOLVED_QUESTIONS)
        .map(question_json)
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
    // Single-pass O(M) pending inbox counts + bounded delivered message history (always keep all undelivered).
    let mut direct_pending: HashMap<&str, usize> = HashMap::new();
    let mut unaddressed_pending: usize = 0;
    let mut delivered_total: usize = 0;
    for m in board.messages.values() {
        if m.delivered {
            delivered_total += 1;
        } else {
            match m.to.as_deref() {
                Some(to) => *direct_pending.entry(to).or_insert(0) += 1,
                None => unaddressed_pending += 1,
            }
        }
    }
    let skip_delivered = delivered_total.saturating_sub(MAX_DELIVERED_MESSAGES);
    let mut delivered_seen: usize = 0;
    let messages: Vec<Value> = board
        .messages
        .values()
        .filter(|m| {
            if !m.delivered {
                true
            } else {
                let keep = delivered_seen >= skip_delivered;
                delivered_seen += 1;
                keep
            }
        })
        .map(|m| {
            json!({
                "m": m.m.to_string(),
                "target": m.target.map(|t| t.to_string()),
                "to": m.to,
                "by": m.by,
                "text": m.text,
                "from": m.from,
                "at": ts(m.at),
                "delivered": m.delivered,
                "delivered_by": m.delivered_by,
                "replies": m.replies.iter().map(|r| json!({ "at": ts(r.at), "by": r.by, "text": r.text })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut active_agents: Vec<&estado_core::replay::AgentInfo> =
        board.agents.values().filter(|a| a.active).collect();
    active_agents.sort_by(|a, b| {
        let a_master = board.master.as_deref() == Some(a.handle.as_str());
        let b_master = board.master.as_deref() == Some(b.handle.as_str());
        (!a_master, a.handle.as_str()).cmp(&(!b_master, b.handle.as_str()))
    });
    let mut inactive_agents: Vec<&estado_core::replay::AgentInfo> =
        board.agents.values().filter(|a| !a.active).collect();
    inactive_agents.sort_by(|a, b| {
        std::cmp::Reverse(a.last_seen)
            .cmp(&std::cmp::Reverse(b.last_seen))
            .then_with(|| a.handle.as_str().cmp(b.handle.as_str()))
    });
    inactive_agents.truncate(MAX_INACTIVE_AGENTS);
    let agents: Vec<Value> = active_agents
        .into_iter()
        .chain(inactive_agents)
        .map(|a| {
            let direct = direct_pending.get(a.handle.as_str()).copied().unwrap_or(0);
            let pending_inbox = direct
                + if board.takes_master_items(Some(&a.handle)) {
                    unaddressed_pending
                } else {
                    0
                };
            let listening = a.active
                && root.is_some_and(|r| estado_core::presence::listening_for(r, &a.handle));
            json!({
                "handle": a.handle,
                "tool": a.tool,
                "color": a.color,
                "mode": a.mode.word(),
                "active": a.active,
                "listening": listening,
                "is_master": board.master.as_deref() == Some(a.handle.as_str()),
                "session_id": a.session_id,
                "folder": a.folder,
                "last_seen": ts(a.last_seen),
                "pending_inbox": pending_inbox,
            })
        })
        .collect();
    let locks: Vec<Value> = board
        .locks
        .values()
        .map(|l| {
            json!({
                "resource": l.resource,
                "owner": l.owner,
                "reason": l.reason,
                "at": ts(l.at),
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
        "master": board.master,
        "master_note": board.master_note.as_ref().map(|(at, text)| json!({ "at": ts(*at), "text": text })),
        "agents": agents,
        "locks": locks,
        "recent": recent(plan, RECENT),
        "sessions": sessions_json(board, home),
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
    let presence =
        estado_core::presence::of_board(root, &cached.board, std::time::SystemTime::now());
    let mut v = view_inner(
        id,
        &cached.board.display_name(root),
        &cached.board,
        presence,
        cached.log_lines,
        cached.size,
        home,
        estado_core::clock::now().timestamp(),
        Some(root),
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

    #[test]
    fn view_exposes_multi_agent_state_sorted_and_complete() {
        let log = "\
2026-12-10T10:00:00+00:00 AGENT_JOIN claude-fox claude emerald push sess-c \"/proj\"
2026-12-10T10:01:00+00:00 AGENT_JOIN agy-owl antigravity sky push sess-a \"/proj\"
2026-12-10T10:02:00+00:00 AGENT_JOIN codex-otter codex amber pull sess-x \"/proj\"
2026-12-10T10:03:00+00:00 AGENT_LEAVE agy-owl \"done for now\"
2026-12-10T10:04:00+00:00 AGENT_MASTER codex-otter \"taking over coordination\"
2026-12-10T10:05:00+00:00 NEW_TASK 1 \"Wire API\"
2026-12-10T10:06:00+00:00 TASK_CLAIM 1 claude-fox
2026-12-10T10:07:00+00:00 TASK_OFFER 1 claude-fox codex-otter \"review types\"
2026-12-10T10:08:00+00:00 RESOURCE_LOCK Cargo.toml claude-fox \"updating deps\"
2026-12-10T10:09:00+00:00 MESSAGE M1 @claude-fox from:@codex-otter 1 \"check view.rs\"
2026-12-10T10:10:00+00:00 MESSAGE_DELIVERED M1 @claude-fox
2026-12-10T10:11:00+00:00 MESSAGE_REPLY M1 @claude-fox \"on it\"
2026-12-10T10:12:00+00:00 MESSAGE M2 \"general update\" \"pixel\"
2026-12-10T10:13:00+00:00 MESSAGE M3 @claude-fox \"ping\" \"pixel\"
";
        let board = replay(&parse_all(log));
        let now: jiff::Timestamp = "2026-12-10T10:15:00Z".parse().unwrap();
        let v = view_with_home(
            "abc",
            "proj",
            &board,
            Presence::Active,
            14,
            log.len(),
            None,
            now,
        );

        // Master and master_note
        assert_eq!(v["master"], "codex-otter");
        assert_eq!(
            v["master_note"],
            json!({
                "at": "2026-12-10T10:04:00Z",
                "text": "taking over coordination",
            })
        );

        // Agents sorted: active first, master first, then handle.
        // Active: codex-otter (master), claude-fox (worker). Inactive: agy-owl.
        let agents = v["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 3);
        assert_eq!(agents[0]["handle"], "codex-otter");
        assert_eq!(agents[0]["tool"], "codex");
        assert_eq!(agents[0]["color"], "amber");
        assert_eq!(agents[0]["mode"], "pull");
        assert_eq!(agents[0]["active"], true);
        assert_eq!(agents[0]["is_master"], true);
        assert_eq!(agents[0]["session_id"], "sess-x");
        assert_eq!(agents[0]["folder"], "/proj");
        // Updated by MESSAGE M1 from:@codex-otter at 10:09:00Z
        assert_eq!(agents[0]["last_seen"], "2026-12-10T10:09:00Z");
        // M2 is unaddressed -> routes to master codex-otter
        assert_eq!(agents[0]["pending_inbox"], 1);

        assert_eq!(agents[1]["handle"], "claude-fox");
        assert_eq!(agents[1]["active"], true);
        assert_eq!(agents[1]["is_master"], false);
        // M3 is addressed to claude-fox (M1 was already delivered)
        assert_eq!(agents[1]["pending_inbox"], 1);

        assert_eq!(agents[2]["handle"], "agy-owl");
        assert_eq!(agents[2]["active"], false);
        assert_eq!(agents[2]["is_master"], false);
        assert_eq!(agents[2]["pending_inbox"], 0);

        // Locks
        let locks = v["locks"].as_array().unwrap();
        assert_eq!(locks.len(), 1);
        assert_eq!(
            locks[0],
            json!({
                "resource": "Cargo.toml",
                "owner": "claude-fox",
                "reason": "updating deps",
                "at": "2026-12-10T10:08:00Z",
            })
        );

        // Task owner and offered_to
        let t = &v["tasks"][0];
        assert_eq!(t["owner"], "claude-fox");
        assert_eq!(
            t["offered_to"],
            json!({
                "from": "claude-fox",
                "to": "codex-otter",
                "note": "review types",
                "at": "2026-12-10T10:07:00Z",
            })
        );

        // Message routing & delivery metadata
        let m1 = &v["messages"][0];
        assert_eq!(m1["m"], "M1");
        assert_eq!(m1["to"], "claude-fox");
        assert_eq!(m1["by"], "codex-otter");
        assert_eq!(m1["delivered"], true);
        assert_eq!(m1["delivered_by"], "claude-fox");
        assert_eq!(m1["replies"][0]["by"], "claude-fox");
        assert_eq!(m1["replies"][0]["text"], "on it");

        let m2 = &v["messages"][1];
        assert_eq!(m2["to"], Value::Null);
        assert_eq!(m2["by"], Value::Null);
        assert_eq!(m2["delivered_by"], Value::Null);
    }

    #[test]
    fn view_bounds_historical_agents_messages_and_resolved_questions() {
        let mut log = String::from("# estado log v1\n");
        // 1 active agent + 25 inactive agents -> should return 1 + 20 = 21.
        log.push_str("2026-12-10T10:00:00Z AGENT_JOIN agy-active antigravity sky push s0 \"/p\"\n");
        for i in 1..=25 {
            log.push_str(&format!(
                "2026-12-10T10:{i:02}:00Z AGENT_JOIN codex-old{i} codex amber pull s{i} \"/p\"\n\
                 2026-12-10T10:{i:02}:30Z AGENT_LEAVE codex-old{i}\n"
            ));
        }
        // 205 delivered messages + 2 undelivered (1 early, 1 late) -> should keep 200 delivered + both undelivered = 202.
        log.push_str("2026-12-10T11:00:00Z MESSAGE M1 \"early undelivered\"\n");
        for i in 2..=206 {
            log.push_str(&format!(
                "2026-12-10T11:01:00Z MESSAGE M{i} \"msg {i}\"\n\
                 2026-12-10T11:01:01Z MESSAGE_DELIVERED M{i}\n"
            ));
        }
        log.push_str("2026-12-10T11:02:00Z MESSAGE M207 \"late undelivered\"\n");
        // 110 resolved questions -> should cap at 100.
        for i in 1..=110 {
            log.push_str(&format!(
                "2026-12-10T12:00:00Z OPEN_QUESTION Q{i} \"q {i}?\"\n\
                 2026-12-10T12:01:00Z QUESTION_ANSWERED Q{i} \"yes\"\n"
            ));
        }
        let b = replay(&parse_all(&log));
        let v = view("id", "proj", &b, Presence::Active, 100, log.len());
        assert_eq!(
            v["agents"].as_array().unwrap().len(),
            1 + MAX_INACTIVE_AGENTS
        );
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), MAX_DELIVERED_MESSAGES + 2);
        assert_eq!(msgs[0]["m"], "M1", "early undelivered message must be kept");
        assert_eq!(msgs.last().unwrap()["m"], "M207");
        assert_eq!(
            v["resolved_questions"].as_array().unwrap().len(),
            MAX_RESOLVED_QUESTIONS
        );
    }

    #[test]
    fn load_cached_board_ignores_trailing_torn_line() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".estado")).unwrap();
        let p = d.path().join(".estado/log");
        std::fs::write(
            &p,
            "# estado log v1\n2026-12-10T10:00:00Z NEW_TASK 1 \"Complete\"\n2026-12-10T10:01:00Z NEW_TASK 2 \"Torn",
        )
        .unwrap();
        let cached = load_cached_board(d.path()).unwrap();
        assert_eq!(cached.board.current().tasks.len(), 1);
    }

    #[test]
    fn prune_board_cache_evicts_entry_and_agents_include_listening() {
        let d = tempfile::tempdir().unwrap();
        let estado_dir = d.path().join(".estado");
        std::fs::create_dir_all(&estado_dir).unwrap();
        let log_path = estado_dir.join("log");
        std::fs::write(
            &log_path,
            "# estado log v1\n\
2026-12-10T10:00:00Z AGENT_JOIN codex-otter codex amber pull sess-x \"/proj\"\n\
2026-12-10T10:01:00Z CLEAN_TASKS \"fresh\"\n",
        )
        .unwrap();

        let first = load_cached_board(d.path()).unwrap();
        prune_board_cache(d.path());
        let second = load_cached_board(d.path()).unwrap();
        assert!(
            !Arc::ptr_eq(&first.board, &second.board),
            "expected cache entry to be evicted by prune_board_cache"
        );

        let v = view_of_with_home(d.path(), "pid", None).unwrap();
        assert_eq!(v["agents"][0]["listening"], false);
        // `sessions` falls back to `board.agents` after `CLEAN_TASKS`.
        assert_eq!(v["sessions"][0]["agent"], "codex");
        assert_eq!(v["sessions"][0]["id"], "sess-x");
    }
}
