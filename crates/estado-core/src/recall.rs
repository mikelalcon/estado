//! Delivery of questions the user recalled from the viewer: `estado wait` and the hooks.

use std::time::{Duration, SystemTime};

use jiff::ZonedDateTime;

use crate::event::{Event, ReplyKind};
use crate::format::render_entry;
use crate::store::{CmdError, Store};

/// What `wait` ended with.
#[derive(Debug, PartialEq, Eq)]
pub enum Waited {
    /// A recall was delivered: one instruction line per question.
    Delivered(Vec<String>),
    /// Another live waiter already serves this agent session.
    AlreadyRunning,
    /// The agent that started us is gone; nothing was delivered.
    Orphaned,
    /// estado was reinstalled while waiting: this (old) program may not read what the new
    /// one writes, so it stops and asks to be started again.
    Updated,
}

/// Printed after the delivered questions, where the agent acts on them.
pub fn restart_line(root: &std::path::Path) -> String {
    format!(
        "First start `estado -C {} wait` in the background again, then ask.",
        crate::proc::shell_quote(&root.display().to_string())
    )
}

/// Printed when estado was updated while waiting.
pub fn updated_line(root: &std::path::Path) -> String {
    format!(
        "estado was updated. Start `estado -C {} wait` in the background again.",
        crate::proc::shell_quote(&root.display().to_string())
    )
}

pub const ALREADY_RUNNING: &str =
    "estado wait is already running for this session; leave it running and don't start another.";

/// The log lines and instruction lines for every pending recall, in id order.
pub fn plan_delivery(board: &crate::replay::Board, stamp: &str) -> (Vec<String>, Vec<String>) {
    let plan = board.current();
    let mut lines = Vec::new();
    let mut out = Vec::new();
    for q in plan.pending_recalls() {
        let ev = Event::Delivered { q: q.q };
        lines.push(render_entry(stamp, ev.name(), &ev.args()));
        let (q_id, text) = (q.q, &q.text);
        let mut s = match &q.reply {
            None => format!(
                "The user clicked {q_id} in the estado viewer. Ask it again now, in plain words, and wait for the answer: {q_id}: \"{text}\""
            ),
            Some((ReplyKind::Accept, p)) => format!(
                "In the estado viewer the user accepted your pick for {q_id} (\"{text}\"): \"{p}\". Record it right away with estado answer {q_id}, mention it in one line in chat, and carry on without waiting for confirmation."
            ),
            Some((ReplyKind::Choose, o)) => format!(
                "In the estado viewer the user chose option {o} for {q_id} (\"{text}\"). Record it right away with estado answer {q_id}, mention it in one line in chat, and carry on without waiting for confirmation."
            ),
            Some((ReplyKind::Reject, p)) => format!(
                "In the estado viewer the user rejected your pick for {q_id} (\"{text}\"): \"{p}\". Ask them, in plain words, what they want instead, and wait for the answer."
            ),
            Some((ReplyKind::Text, ans)) => format!(
                "In the estado viewer the user answered {q_id} (\"{text}\"): \"{ans}\". Record it right away with estado answer {q_id}, mention it in one line in chat, and carry on without waiting for confirmation."
            ),
        };
        if let Some(t) = q.task
            && let Some(task) = plan.tasks.get(&t)
        {
            s.push_str(&format!(" (task {t} \"{}\")", task.title));
        }
        out.push(s);
    }
    for m in board.pending_messages() {
        let ev = Event::MessageDelivered { m: m.m };
        lines.push(render_entry(stamp, ev.name(), &ev.args()));
        let from = m
            .from
            .as_ref()
            .map_or(String::new(), |f| format!(" (from {f})"));
        let text = &m.text;
        let mid = m.m;
        let line = match m.target {
            None => format!(
                "The user sent you a message from the estado viewer: \"{text}\"{from}. Read it like a message in your chat: finish what you are doing right now, then act on it (it may correct you, refocus you, ask something or suggest work to plan), and answer with estado reply {mid} \"...\" in a sentence or two."
            ),
            Some(crate::ids::EntityId::Task(id)) => {
                let title = plan
                    .tasks
                    .get(&id)
                    .map(|t| format!(" (\"{}\")", t.title))
                    .unwrap_or_default();
                format!(
                    "On task {id}{title}, the user wrote ({mid}{from}): \"{text}\". Read it like a message in your chat: finish what you are doing right now, act on it, and reply in this thread with estado reply {mid} \"...\" in a sentence or two."
                )
            }
            Some(crate::ids::EntityId::Decision(d)) => {
                let dtext = plan
                    .decisions
                    .iter()
                    .find(|x| x.d == d)
                    .map(|x| format!(" (\"{}\")", x.text))
                    .unwrap_or_default();
                format!(
                    "On decision {d}{dtext}, the user wrote ({mid}{from}): \"{text}\". Read it like a message in your chat: finish what you are doing right now, act on it, and reply in this thread with estado reply {mid} \"...\" in a sentence or two."
                )
            }
            Some(crate::ids::EntityId::Question(q)) => match plan.questions.get(&q) {
                Some(x) if x.state == crate::replay::QState::Open => format!(
                    "On open question {q} (\"{}\"), the user wrote ({mid}{from}): \"{text}\". Reply in this thread with estado reply {mid} \"...\" in a sentence or two. If this answers {q}, also record it with estado answer {q} \"...\".",
                    x.text
                ),
                Some(x) => {
                    let state = match &x.state {
                        crate::replay::QState::Answered(a) => format!(", answered \"{a}\""),
                        crate::replay::QState::Retired(r) => format!(", retired \"{r}\""),
                        crate::replay::QState::Open => String::new(),
                    };
                    format!(
                        "On question {q} (\"{}\"{state}), the user followed up ({mid}{from}): \"{text}\". Read it like a message in your chat: finish what you are doing right now, act on it, and reply in this thread with estado reply {mid} \"...\" in a sentence or two.",
                        x.text
                    )
                }
                None => format!(
                    "On question {q}, the user wrote ({mid}{from}): \"{text}\". Reply in this thread with estado reply {mid} \"...\" in a sentence or two."
                ),
            },
        };
        out.push(line);
    }
    (lines, out)
}

/// Under the lock, append one `QUESTION_DELIVERED` per pending recall and
/// return one instruction line per question. Nothing pending: nothing written,
/// and the lock is not even taken.
pub fn deliver(store: &Store) -> Result<Vec<String>, CmdError> {
    deliver_at(store, &crate::clock::now())
}

pub fn deliver_at(store: &Store, now: &ZonedDateTime) -> Result<Vec<String>, CmdError> {
    // Lock-free look first: the common answer is "nothing to deliver".
    let board = store.board()?;
    if board.current().pending_recalls().is_empty() && board.pending_messages().is_empty() {
        return Ok(Vec::new());
    }
    let stamp = crate::clock::stamp(now);
    store.transact_many(|board| Ok(plan_delivery(board, &stamp)))
}

pub type Stamp = Option<(u64, SystemTime)>;

fn look(store: &Store) -> Stamp {
    std::fs::metadata(store.log_path())
        .ok()
        .map(|m| (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
}

/// `.estado/wait/`: one file per agent process, holding its waiter's pid.
fn wait_dir(store: &Store) -> std::path::PathBuf {
    store.root.join(crate::project::DIR).join("wait")
}

/// What a registration file says: the waiter's pid and its process start time.
fn parse_registration(text: &str) -> Option<(u32, String)> {
    let mut f = text.split_whitespace();
    let pid = crate::proc::valid_pid(f.next()?.parse::<u64>().ok()?)?;
    let start = f.next()?.to_string();
    f.next().is_none().then_some((pid, start))
}

/// The pid in a registration, only if it is still that very `estado` process:
/// alive, same start time, executable `estado`. Anything else is stale (a reused
/// pid, garbage) and must never be signalled.
fn live_pid(text: &str) -> Option<u32> {
    let (pid, start) = parse_registration(text)?;
    let (now_start, comm) = crate::proc::identity(pid)?;
    (pid != std::process::id() && now_start == start && comm == "estado").then_some(pid)
}

/// How many registered waiters are still running for this project.
pub fn live_waiters(store: &Store) -> usize {
    let Ok(entries) = std::fs::read_dir(wait_dir(store)) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            std::fs::read_to_string(e.path())
                .ok()
                .and_then(|t| live_pid(&t))
                .is_some()
        })
        .count()
}

fn live_waiter(dir: &std::path::Path, agent: u32) -> Option<u32> {
    live_pid(&std::fs::read_to_string(dir.join(agent.to_string())).ok()?)
}

/// Stop the waiter registered for `agent` (the session-start hook does this
/// after `/clear`, so the new conversation starts a fresh one).
pub fn stop_waiter(store: &Store, agent: u32) {
    let dir = wait_dir(store);
    if let Some(pid) = live_waiter(&dir, agent) {
        crate::proc::terminate(pid);
    }
    let _ = std::fs::remove_file(dir.join(agent.to_string()));
}

/// The registration of the running waiter; removed when it exits.
struct Registration(std::path::PathBuf);

impl Drop for Registration {
    fn drop(&mut self) {
        let mine = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|t| parse_registration(&t))
            .is_some_and(|(pid, _)| pid == std::process::id());
        if mine {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

enum Registered {
    Mine(Option<Registration>),
    Taken,
}

fn register(store: &Store, agent: u32) -> Registered {
    let dir = wait_dir(store);
    let path = dir.join(agent.to_string());
    if std::fs::create_dir_all(&dir).is_err() {
        // Read-only project: serve without a registration rather than not at all.
        return Registered::Mine(None);
    }
    let me = std::process::id();
    let Some((start, _)) = crate::proc::identity(me) else {
        return Registered::Mine(None);
    };
    // Written whole under a temp name, then linked: the final name never holds
    // a partial file, and linking fails if someone registered first.
    let tmp = dir.join(format!(".tmp-{me}"));
    if std::fs::write(&tmp, format!("{me} {start}")).is_err() {
        return Registered::Mine(None);
    }
    let result = (|| {
        for _ in 0..3 {
            match std::fs::hard_link(&tmp, &path) {
                Ok(()) => return Registered::Mine(Some(Registration(path.clone()))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let Ok(text) = std::fs::read_to_string(&path) else {
                        continue; // vanished meanwhile: try again
                    };
                    if live_pid(&text).is_some() {
                        return Registered::Taken;
                    }
                    // Stale: move it aside (atomic), so only one racer takes it. If what
                    // we moved turns out to be a live registration (another racer won in
                    // between), put it back and yield.
                    let aside = dir.join(format!(".stale-{me}"));
                    if std::fs::rename(&path, &aside).is_err() {
                        continue;
                    }
                    let moved = std::fs::read_to_string(&aside).unwrap_or_default();
                    if live_pid(&moved).is_some() {
                        let _ = std::fs::hard_link(&aside, &path);
                        let _ = std::fs::remove_file(&aside);
                        return Registered::Taken;
                    }
                    let _ = std::fs::remove_file(&aside);
                }
                Err(_) => return Registered::Mine(None),
            }
        }
        Registered::Taken
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Block until a recall is delivered, the agent that started us is gone, or
/// another waiter already serves this agent session.
pub fn wait(store: &Store, poll: Duration) -> Result<Waited, CmdError> {
    let parent = crate::proc::parent();
    let agent = crate::proc::agent_pid();
    let reg = match register(store, agent) {
        Registered::Taken => return Ok(Waited::AlreadyRunning),
        Registered::Mine(r) => r,
    };
    // Orphaned: the parent changed or died, or the agent above it is gone.
    // (Under Claude Code the parent is a shell wrapper that outlives the
    // agent, so the parent pid alone never changes.)
    let orphaned = || {
        parent <= 1
            || crate::proc::parent() != parent
            || !crate::proc::alive(parent)
            || !crate::proc::alive(agent)
    };
    let exe = exe_stamp();
    let updated = || exe.is_some() && exe_stamp() != exe;
    let out = wait_until(store, poll, orphaned, updated)?;
    drop(reg);
    Ok(out)
}

/// The running program file's size and modification time; a reinstall changes it.
pub fn exe_stamp() -> Stamp {
    let path = std::env::current_exe().ok()?;
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
}

/// `wait_with`, ending also when `updated` says this program was replaced.
pub fn wait_until(
    store: &Store,
    poll: Duration,
    orphaned: impl Fn() -> bool,
    updated: impl Fn() -> bool,
) -> Result<Waited, CmdError> {
    let out = wait_with(store, poll, || orphaned() || updated())?;
    Ok(if !out.is_empty() {
        Waited::Delivered(out)
    } else if updated() {
        Waited::Updated
    } else {
        Waited::Orphaned
    })
}

pub fn wait_with(
    store: &Store,
    poll: Duration,
    orphaned: impl Fn() -> bool,
) -> Result<Vec<String>, CmdError> {
    // An already-orphaned waiter must not take a recall nobody will read.
    if orphaned() {
        return Ok(Vec::new());
    }
    // Look before delivering: an append that lands in between is then seen as
    // a change, not swallowed into `seen`.
    let mut seen = look(store);
    let first = deliver(store)?;
    if !first.is_empty() {
        return Ok(first);
    }
    loop {
        std::thread::sleep(poll);
        if orphaned() {
            return Ok(Vec::new());
        }
        let now = look(store);
        if now != seen {
            let lines = deliver(store)?;
            if !lines.is_empty() {
                return Ok(lines);
            }
            seen = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn an_update_ends_the_wait_without_delivering() {
        let (_d, store) = setup();
        let polls = Cell::new(0);
        let out = wait_until(
            &store,
            Duration::from_millis(1),
            || false,
            || {
                polls.set(polls.get() + 1);
                polls.get() > 2
            },
        )
        .unwrap();
        assert_eq!(out, Waited::Updated);
        let out = wait_until(&store, Duration::from_millis(1), || true, || false).unwrap();
        assert_eq!(out, Waited::Orphaned);
    }

    fn setup() -> (tempfile::TempDir, Store) {
        let d = tempfile::tempdir().unwrap();
        let store = Store::new(crate::project::init(d.path()).unwrap());
        for ev in [
            Event::NewTask {
                id: store.board().unwrap().alloc_task(None),
                title: "Region index".into(),
            },
            Event::Ask {
                q: crate::ids::QId(1),
                task: Some("1".parse().unwrap()),
                text: "zstd or lz4?".into(),
            },
            Event::Ask {
                q: crate::ids::QId(2),
                task: None,
                text: "ship it?".into(),
            },
        ] {
            store.transact(|_| Ok((ev, ()))).unwrap();
        }
        (d, store)
    }

    fn recall(store: &Store, n: u32) {
        store
            .transact(|_| {
                Ok((
                    Event::Recalled {
                        q: crate::ids::QId(n),
                        reply: None,
                    },
                    (),
                ))
            })
            .unwrap();
    }

    #[test]
    fn nothing_pending_writes_nothing() {
        let (_d, store) = setup();
        let before = std::fs::read(store.log_path()).unwrap();
        assert!(deliver(&store).unwrap().is_empty());
        assert_eq!(std::fs::read(store.log_path()).unwrap(), before);
    }

    #[test]
    fn two_pending_deliver_once_in_id_order() {
        let (_d, store) = setup();
        recall(&store, 2);
        recall(&store, 1);
        let lines = deliver(&store).unwrap();
        assert_eq!(
            lines,
            vec![
                "The user clicked Q1 in the estado viewer. Ask it again now, in plain words, and wait for the answer: Q1: \"zstd or lz4?\" (task 1 \"Region index\")".to_string(),
                "The user clicked Q2 in the estado viewer. Ask it again now, in plain words, and wait for the answer: Q2: \"ship it?\"".to_string(),
            ]
        );
        let text = std::fs::read_to_string(store.log_path()).unwrap();
        assert_eq!(text.matches("QUESTION_DELIVERED").count(), 2);
        assert!(deliver(&store).unwrap().is_empty());
    }

    #[test]
    fn wait_returns_empty_when_orphaned_without_spinning() {
        let (_d, store) = setup();
        let calls = Cell::new(0);
        let out = wait_with(&store, Duration::from_millis(5), || {
            calls.set(calls.get() + 1);
            calls.get() >= 3
        })
        .unwrap();
        assert!(out.is_empty());
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn a_waiter_that_starts_orphaned_delivers_nothing() {
        let (_d, store) = setup();
        recall(&store, 1);
        let before = std::fs::read(store.log_path()).unwrap();
        let out = wait_with(&store, Duration::from_millis(5), || true).unwrap();
        assert!(out.is_empty());
        assert_eq!(std::fs::read(store.log_path()).unwrap(), before);
    }

    #[test]
    fn wait_delivers_a_recall_that_is_already_pending() {
        let (_d, store) = setup();
        recall(&store, 1);
        let out = wait_with(&store, Duration::from_millis(5), || false).unwrap();
        assert_eq!(out.len(), 1);
    }
}
