//! What `/log` and `/view` return: the raw log from a line on, and the board computed
//! from it in the shapes thin clients draw (the same words as the terminal viewer).

use estado_core::event::Stall;
use estado_core::presence::Presence;
use estado_core::replay::{Board, Plan, Status, Task};
use serde_json::{Value, json};

/// Lines per `/log` answer, at most; `more` says there are others after `next`.
pub const MAX_LINES: usize = 5000;
/// Events in `recent`.
pub const RECENT: usize = 20;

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

fn task(plan: &Plan, t: &Task) -> Value {
    let stall = t.stall.as_ref().map(|s| match s {
        Stall::Question(q) => json!({ "question": q.to_string() }),
        Stall::Text(r) => json!({ "reason": r }),
    });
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
        "created": ts(t.created),
        "updated": ts(t.updated),
    })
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
    let plan = board.current();
    let (done, total) = plan.counts();
    let tasks: Vec<Value> = plan.visible_tasks().iter().map(|t| task(plan, t)).collect();
    let questions: Vec<Value> = plan
        .open_questions()
        .iter()
        .map(|q| {
            json!({
                "q": q.q.to_string(),
                "task": q.task.map(|t| t.to_string()),
                "text": q.text,
                "asked": ts(q.asked),
                "pick": q.pick.as_ref().map(|(_, p)| p),
                "sure": q.pick.as_ref().map(|(s, _)| s),
                "options": q.options,
                "why": q.why,
                "priority": q.priority,
                "recall_pending": q.recall_pending,
                "reply": q.reply.as_ref().map(|(k, t)| json!({ "how": k.word(), "text": t })),
            })
        })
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
        "decisions": decisions,
        "messages": messages,
        "recent": recent(plan, RECENT),
    })
}

/// `/view` for a project root: read the log once, replay it.
pub fn view_of(root: &std::path::Path, id: &str) -> std::io::Result<Value> {
    let bytes = std::fs::read(root.join(estado_core::project::DIR).join("log"))?;
    let lines = complete_lines(&bytes).len();
    let board = estado_core::replay::replay(&estado_core::format::parse_all(
        &String::from_utf8_lossy(&bytes),
    ));
    let presence = estado_core::presence::of(root, std::time::SystemTime::now());
    let mut v = view(
        id,
        &estado_core::project::name(root),
        &board,
        presence,
        lines,
        bytes.len(),
    );
    v["log_id"] = log_id(&bytes).into();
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
}
