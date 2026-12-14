//! Shared UI-agnostic project summaries and plain-word event phrasing used by
//! both the TUI and `estado-server`.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};

use crate::event::Event;
use crate::format::parse_all;
use crate::ids::{EntityId, QId, TaskId};
use crate::presence::Presence;
use crate::replay::{Status, replay};

#[derive(Clone, Debug)]
pub struct ProjectSummary {
    pub root: PathBuf,
    pub name: String,
    pub open_q: usize,
    pub done: usize,
    pub total: usize,
    pub active: usize,
    pub stalled: usize,
    pub last: Option<jiff::Timestamp>,
    pub missing: bool,
    /// The project's one-line description, if an agent wrote one.
    pub about: Option<String>,
    /// Whether an agent is there to read replies and messages (none when missing).
    pub presence: Option<Presence>,
}

/// `missing` when `.estado/log` can't be read.
pub fn summarize(root: &Path) -> ProjectSummary {
    let mut s = ProjectSummary {
        root: root.to_path_buf(),
        name: crate::project::name(root),
        open_q: 0,
        done: 0,
        total: 0,
        active: 0,
        stalled: 0,
        last: None,
        missing: true,
        about: None,
        presence: None,
    };
    let path = root.join(crate::project::DIR).join("log");
    let Ok(bytes) = std::fs::read(path) else {
        return s;
    };
    let board = replay(&parse_all(&String::from_utf8_lossy(&bytes)));
    let plan = board.current();
    s.missing = false;
    s.open_q = plan.open_questions().len();
    (s.done, s.total) = plan.counts();
    for t in plan.visible_tasks() {
        match t.status {
            Status::InProgress => s.active += 1,
            Status::Stalled => s.stalled += 1,
            _ => {}
        }
    }
    s.last = board.last_at;
    s.name = board.display_name(root);
    s.about = board.about.clone();
    s.presence = Some(crate::presence::of(root, std::time::SystemTime::now()));
    s
}

/// Open questions descending, then most recent activity, missing last.
pub fn sort(rows: &mut [ProjectSummary]) {
    rows.sort_by(|a, b| {
        (a.missing, Reverse(a.open_q), Reverse(a.last)).cmp(&(
            b.missing,
            Reverse(b.open_q),
            Reverse(b.last),
        ))
    });
}

/// Most recent activity descending, then open questions descending, missing last.
pub fn sort_by_activity(rows: &mut [ProjectSummary]) {
    rows.sort_by(|a, b| {
        (a.missing, Reverse(a.last), Reverse(a.open_q), &a.name).cmp(&(
            b.missing,
            Reverse(b.last),
            Reverse(b.open_q),
            &b.name,
        ))
    });
}

/// The task an event is about directly.
pub fn event_task(ev: &Event) -> Option<TaskId> {
    use Event::*;
    match ev {
        NewTask { id, .. }
        | Rename { id, .. }
        | Start { id }
        | Progress { id, .. }
        | Stall { id, .. }
        | Resume { id, .. }
        | Done { id, .. }
        | Fail { id, .. }
        | Cancel { id, .. }
        | Delete { id, .. }
        | Committed { id, .. }
        | NoCommit { id, .. }
        | Pushed { id, .. }
        | Pr { id, .. }
        | Described { id, .. }
        | Context { id, .. }
        | Expect { id, .. }
        | TaskPriority { id, .. }
        | TaskClaim { id, .. }
        | TaskRelease { id, .. }
        | TaskOffer { id, .. } => Some(*id),
        Ask { task, .. } | Decide { task, .. } => *task,
        Message {
            target: Some(EntityId::Task(id)),
            ..
        } => Some(*id),
        _ => None,
    }
}

pub fn event_question(ev: &Event) -> Option<QId> {
    match ev {
        Event::Ask { q, .. }
        | Event::Answer { q, .. }
        | Event::Retire { q, .. }
        | Event::Recalled { q, .. }
        | Event::Delivered { q } => Some(*q),
        Event::Message {
            target: Some(EntityId::Question(q)),
            ..
        } => Some(*q),
        _ => None,
    }
}

fn opt(prefix: &str, s: &Option<String>) -> String {
    s.as_ref().map_or(String::new(), |s| format!("{prefix}{s}"))
}

/// One history entry in plain words, never an event name.
pub fn phrase(e: &Event) -> Option<String> {
    use Event::*;
    Some(match e {
        NewTask { .. } => "created".into(),
        Rename { title, .. } => format!("renamed to \"{title}\""),
        Start { .. } => "started".into(),
        Progress { pct, msg, slow, .. } => {
            format!("progress {pct}%: {msg}{}", opt(" — slow: ", slow))
        }
        Stall {
            on: crate::event::Stall::Question(q),
            ..
        } => format!("stalled, waiting on {q}"),
        Stall {
            on: crate::event::Stall::Text(t),
            ..
        } => format!("stalled: {t}"),
        Resume { msg, .. } => format!("resumed{}", opt(": ", msg)),
        Done { msg, .. } => format!("done{}", opt(": ", msg)),
        Fail { reason, .. } => format!("failed: {reason}"),
        Cancel { reason, .. } => format!("cancelled: {reason}"),
        Delete { reason, .. } => format!("deleted{}", opt(": ", reason)),
        Committed { sha, .. } => format!("committed {sha}"),
        NoCommit { reason, .. } => format!("no commit needed{}", opt(": ", reason)),
        Pushed { target, .. } => format!("pushed to {target}"),
        Pr { pr, .. } => format!("PR #{}", pr.trim_start_matches('#')),
        Ask { q, text, .. } => format!("asked {q}: {text}"),
        Answer { q, summary } => format!("{q} answered: {summary}"),
        Retire { q, why } => format!("{q} retired: {why}"),
        Recalled { q, reply: None } => format!("{q} recalled from the viewer"),
        Recalled {
            q,
            reply: Some((k, t)),
        } => format!("{q} answered in the viewer: {} {t}", k.word()),
        Delivered { q } => format!("{q} shown to the agent"),
        Decide { d, text, .. } => format!("decided {d}: {text}"),
        Described { .. } => "described".into(),
        Context { .. } => "context added".into(),
        Expect { secs, .. } => format!(
            "expected duration ~{}",
            crate::event::format_duration(*secs)
        ),
        TaskPriority { p, .. } => format!("priority P{p}"),
        TaskClaim { handle, .. } => format!("claimed by @{handle}"),
        TaskRelease { handle, .. } => format!("released by @{handle}"),
        TaskOffer { from, to, note, .. } => {
            format!("@{from} offered to @{to}{}", opt(": ", note))
        }
        ResourceLock {
            resource,
            handle,
            reason,
        } => format!("@{handle} locked {resource}{}", opt(": ", reason)),
        ResourceUnlock { resource, handle } => format!("@{handle} unlocked {resource}"),
        AgentJoin {
            handle, tool, mode, ..
        } => format!("@{handle} joined ({tool}, {})", mode.word()),
        AgentLeave { handle, reason } => format!("@{handle} left{}", opt(": ", reason)),
        AgentMaster { handle, note } => format!("@{handle} is master{}", opt(": ", note)),
        Message {
            target: Some(t),
            by: Some(by),
            to,
            text,
            ..
        } => {
            let dst = to.as_deref().map_or(String::new(), |h| format!(" -> @{h}"));
            format!("@{by}{dst} ({t}): {text}")
        }
        Message {
            target: None,
            by: Some(by),
            to,
            text,
            ..
        } => {
            let dst = to.as_deref().map_or(String::new(), |h| format!(" -> @{h}"));
            format!("@{by}{dst}: {text}")
        }
        Message {
            target: Some(t),
            by: None,
            to,
            text,
            ..
        } => {
            let dst = to.as_deref().map_or(String::new(), |h| format!(" -> @{h}"));
            format!("you{dst} ({t}): {text}")
        }
        Message {
            target: None,
            by: None,
            to,
            text,
            ..
        } => {
            let dst = to.as_deref().map_or(String::new(), |h| format!(" -> @{h}"));
            format!("you{dst}: {text}")
        }
        MessageDelivered { m, by: Some(h) } => format!("{m} reached @{h}"),
        MessageDelivered { m, by: None } => format!("{m} reached the agent"),
        MessageReply {
            m,
            by: Some(h),
            text,
        } => format!("@{h} replied to {m}: {text}"),
        MessageReply { m, by: None, text } => format!("agent replied to {m}: {text}"),
        DetailOn { .. } => "detail mode on".into(),
        DetailOff { .. } => "detail mode off".into(),
        About { text } => format!("project description: {text}"),
        ProjectName { text } => format!("project name: {text}"),
        _ => return None,
    })
}
