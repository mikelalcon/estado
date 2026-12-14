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
    /// Optional `--timeout` elapsed with nothing pending (standby mode).
    TimedOut,
}

/// Printed after the delivered questions, where the agent acts on them.
pub fn restart_line(root: &std::path::Path) -> String {
    restart_line_for(root, None)
}

/// Printed after delivered items, preserving `--agent` when running per-agent.
pub fn restart_line_for(root: &std::path::Path, agent: Option<&str>) -> String {
    let flag = agent.map_or(String::new(), |h| format!(" --agent {h}"));
    format!(
        "First start `estado -C {} wait{flag}` in the background again, then ask.",
        crate::proc::shell_quote(&root.display().to_string())
    )
}

/// Printed when estado was updated while waiting.
pub fn updated_line(root: &std::path::Path) -> String {
    updated_line_for(root, None)
}

/// Printed when estado was updated while waiting, preserving `--agent`.
pub fn updated_line_for(root: &std::path::Path, agent: Option<&str>) -> String {
    let flag = agent.map_or(String::new(), |h| format!(" --agent {h}"));
    format!(
        "estado was updated. Start `estado -C {} wait{flag}` in the background again.",
        crate::proc::shell_quote(&root.display().to_string())
    )
}

pub const ALREADY_RUNNING: &str =
    "estado wait is already running for this session; leave it running and don't start another.";

/// The log lines and instruction lines for every pending recall and message, in id order.
pub fn plan_delivery(board: &crate::replay::Board, stamp: &str) -> (Vec<String>, Vec<String>) {
    plan_delivery_for(board, stamp, None)
}

/// Like `plan_delivery`, scoped to a specific agent handle when `agent` is `Some`.
/// Unaddressed human messages and question recalls route to the current master (or to any
/// caller when no master is registered yet); explicit `@handle` messages route only to that
/// agent.
pub fn plan_delivery_for(
    board: &crate::replay::Board,
    stamp: &str,
    agent: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let plan = board.current();
    let mut lines = Vec::new();
    let mut out = Vec::new();
    let takes_master_items = board.takes_master_items(agent);
    if takes_master_items {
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
    }
    let pending: Vec<&crate::replay::Message> = match agent {
        Some(h) => board.pending_messages_for(h),
        None => board.pending_messages_unscoped(),
    };
    for m in pending {
        let ev = Event::MessageDelivered {
            m: m.m,
            by: agent.map(String::from),
        };
        lines.push(render_entry(stamp, ev.name(), &ev.args()));
        let from = m
            .from
            .as_ref()
            .map_or(String::new(), |f| format!(" (from {f})"));
        let sender =
            m.by.as_deref()
                .map(|h| format!("peer agent @{h}"))
                .unwrap_or_else(|| "the user".to_string());
        let text = &m.text;
        let mid = m.m;
        let line = match m.target {
            None => {
                if let Some(peer) = m.by.as_deref() {
                    format!(
                        "Peer agent @{peer} sent you a message ({mid}): \"{text}\". Act on it and reply with estado reply {mid} \"...\" (or estado msg @{peer} \"...\")."
                    )
                } else {
                    format!(
                        "The user sent you a message from the estado viewer: \"{text}\"{from}. Read it like a message in your chat: finish what you are doing right now, then act on it (it may correct you, refocus you, ask something or suggest work to plan), and answer with estado reply {mid} \"...\" in a sentence or two."
                    )
                }
            }
            Some(crate::ids::EntityId::Task(id)) => {
                let title = plan
                    .tasks
                    .get(&id)
                    .map(|t| format!(" (\"{}\")", t.title))
                    .unwrap_or_default();
                format!(
                    "On task {id}{title}, {sender} wrote ({mid}{from}): \"{text}\". Finish what you are doing right now, act on it, and reply in this thread with estado reply {mid} \"...\" in a sentence or two."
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
                    "On decision {d}{dtext}, {sender} wrote ({mid}{from}): \"{text}\". Finish what you are doing right now, act on it, and reply in this thread with estado reply {mid} \"...\" in a sentence or two."
                )
            }
            Some(crate::ids::EntityId::Question(q)) => match plan.questions.get(&q) {
                Some(x) if x.state == crate::replay::QState::Open => format!(
                    "On open question {q} (\"{}\"), {sender} wrote ({mid}{from}): \"{text}\". Reply in this thread with estado reply {mid} \"...\" in a sentence or two. If their input changes your confidence or recommendation, update it with estado pick {q} [\"new pick\"] --sure PCT. If this answers {q}, also record it with estado answer {q} \"...\".",
                    x.text
                ),
                Some(x) => {
                    let state = match &x.state {
                        crate::replay::QState::Answered(a) => format!(", answered \"{a}\""),
                        crate::replay::QState::Retired(r) => format!(", retired \"{r}\""),
                        crate::replay::QState::Open => String::new(),
                    };
                    format!(
                        "On question {q} (\"{}\"{state}), {sender} followed up ({mid}{from}): \"{text}\". Finish what you are doing right now, act on it, and reply in this thread with estado reply {mid} \"...\" in a sentence or two.",
                        x.text
                    )
                }
                None => format!(
                    "On question {q}, {sender} wrote ({mid}{from}): \"{text}\". Reply in this thread with estado reply {mid} \"...\" in a sentence or two."
                ),
            },
        };
        out.push(line);
    }
    (lines, out)
}

/// Under the lock, append one `QUESTION_DELIVERED` / `MESSAGE_DELIVERED` per pending item and
/// return one instruction line per item. Nothing pending: nothing written,
/// and the lock is not even taken.
pub fn deliver(store: &Store) -> Result<Vec<String>, CmdError> {
    deliver_for(store, None, &crate::clock::now())
}

pub fn deliver_at(store: &Store, now: &ZonedDateTime) -> Result<Vec<String>, CmdError> {
    deliver_for(store, None, now)
}

/// Per-agent delivery: checks only pending recalls/messages routed to `agent` (or unscoped when `None`).
pub fn deliver_for(
    store: &Store,
    agent: Option<&str>,
    now: &ZonedDateTime,
) -> Result<Vec<String>, CmdError> {
    let board = store.board()?;
    let has_recalls =
        board.takes_master_items(agent) && !board.current().pending_recalls().is_empty();
    let has_msgs = match agent {
        None => !board.pending_messages_unscoped().is_empty(),
        Some(h) => !board.pending_messages_for(h).is_empty(),
    };
    if !has_recalls && !has_msgs {
        return Ok(Vec::new());
    }
    let stamp = crate::clock::stamp(now);
    store.transact_many(|board| Ok(plan_delivery_for(board, &stamp, agent)))
}

pub type Stamp = Option<(u64, SystemTime)>;
type WatchStamp = Option<(u64, SystemTime, u64)>;

fn look(store: &Store) -> WatchStamp {
    let m = std::fs::metadata(store.log_path()).ok()?;
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let ino = 0u64;
    Some((m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH), ino))
}

fn look_for(store: &Store, agent: Option<&str>) -> WatchStamp {
    match agent {
        Some(h) => crate::inbox::stamp(&store.root, h).or_else(|| {
            if crate::inbox::inbox_dir(&store.root).exists() {
                None
            } else {
                look(store)
            }
        }),
        None => look(store),
    }
}

/// `.estado/wait/`: one file per waiter key, holding its waiter's pid and start time.
fn wait_dir(store: &Store) -> std::path::PathBuf {
    store.root.join(crate::project::DIR).join("wait")
}

/// Exclusive lock protecting `.estado/wait/` registration and cleanup against races.
fn wait_lock(dir: &std::path::Path) -> Option<std::fs::File> {
    use std::fs::{OpenOptions, TryLockError};
    std::fs::create_dir_all(dir).ok()?;
    let lock_path = dir.parent().unwrap_or(dir).join("wait.lock");
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .ok()?;
    let start = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(TryLockError::WouldBlock) => {
                if start.elapsed() >= Duration::from_secs(2) {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::Error(_)) => return None,
        }
    }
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
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter(|e| {
            std::fs::read_to_string(e.path())
                .ok()
                .and_then(|t| live_pid(&t))
                .is_some()
        })
        .count()
}

/// True if a live `estado wait` process is currently registered for `handle`.
pub fn has_live_waiter_for(store: &Store, handle: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(wait_dir(store)) else {
        return false;
    };
    let suffix = format!("-{handle}");
    entries.flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        !name.starts_with('.')
            && (name == handle || name.ends_with(&suffix))
            && std::fs::read_to_string(e.path())
                .ok()
                .and_then(|t| live_pid(&t))
                .is_some()
    })
}

fn is_unscoped_waiter_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_digit())
}

/// True if a live unscoped `estado wait` process (registered as `.estado/wait/<pid>` without a
/// `-<handle>` suffix) is currently running for this project.
pub fn has_live_unscoped_waiter(store: &Store) -> bool {
    let Ok(entries) = std::fs::read_dir(wait_dir(store)) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        is_unscoped_waiter_name(&name)
            && std::fs::read_to_string(e.path())
                .ok()
                .and_then(|t| live_pid(&t))
                .is_some()
    })
}

/// Stop any waiter registered specifically for `handle` (without touching sibling sessions).
pub fn stop_waiter_for_handle(store: &Store, handle: &str) {
    let dir = wait_dir(store);
    let _lock = wait_lock(&dir);
    let suffix = format!("-{handle}");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with('.') && (name == handle || name.ends_with(&suffix)) {
            let path = entry.path();
            if let Some(pid) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| live_pid(&t))
            {
                crate::proc::terminate(pid);
            }
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Stop any waiter registered for `agent` PID (the session-start hook does this
/// after `/clear`, so the new conversation starts a fresh one).
pub fn stop_waiter(store: &Store, agent: u32) {
    let dir = wait_dir(store);
    let _lock = wait_lock(&dir);
    let exact = agent.to_string();
    let prefix = format!("{agent}-");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == exact || name.starts_with(&prefix) {
            let path = entry.path();
            if let Some(pid) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| live_pid(&t))
            {
                crate::proc::terminate(pid);
            }
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The registration of the running waiter; removed when it exits.
struct Registration(std::path::PathBuf);

impl Drop for Registration {
    fn drop(&mut self) {
        let _lock = self.0.parent().and_then(wait_lock);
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

fn register(store: &Store, key: &str) -> Registered {
    let dir = wait_dir(store);
    let path = dir.join(key);
    let Some(_lock) = wait_lock(&dir) else {
        // Read-only project: serve without a registration rather than not at all.
        return Registered::Mine(None);
    };
    let me = std::process::id();
    let Some((start, _)) = crate::proc::identity(me) else {
        return Registered::Mine(None);
    };
    if let Ok(text) = std::fs::read_to_string(&path)
        && live_pid(&text).is_some()
    {
        return Registered::Taken;
    }
    let tmp = dir.join(format!(".tmp-{me}"));
    if std::fs::write(&tmp, format!("{me} {start}")).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Registered::Mine(None);
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Registered::Mine(None);
    }
    Registered::Mine(Some(Registration(path)))
}

/// Block until a recall or message is delivered, the agent that started us is gone, or
/// another waiter already serves this agent session.
pub fn wait(store: &Store, poll: Duration) -> Result<Waited, CmdError> {
    wait_for(store, None, poll, None)
}

/// Per-agent waiter watching `.estado/inbox/<handle>` (or `.estado/log` when `agent` is `None`),
/// with an optional `--timeout` for opt-in foreground standby (e.g. Codex).
pub fn wait_for(
    store: &Store,
    agent: Option<&str>,
    poll: Duration,
    timeout: Option<Duration>,
) -> Result<Waited, CmdError> {
    let parent = crate::proc::parent();
    let agent_pid = crate::proc::agent_pid();
    let reg_key = match agent {
        Some(h) => format!("{agent_pid}-{h}"),
        None => agent_pid.to_string(),
    };
    let reg = match register(store, &reg_key) {
        Registered::Taken => return Ok(Waited::AlreadyRunning),
        Registered::Mine(r) => r,
    };
    let orphaned = || {
        parent <= 1
            || crate::proc::parent() != parent
            || !crate::proc::alive(parent)
            || !crate::proc::alive(agent_pid)
    };
    let exe = exe_stamp();
    let updated = || exe.is_some() && exe_stamp() != exe;
    let out = wait_until_for(store, agent, poll, timeout, orphaned, updated)?;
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
    wait_until_for(store, None, poll, None, orphaned, updated)
}

pub fn wait_until_for(
    store: &Store,
    agent: Option<&str>,
    poll: Duration,
    timeout: Option<Duration>,
    orphaned: impl Fn() -> bool,
    updated: impl Fn() -> bool,
) -> Result<Waited, CmdError> {
    let deadline = timeout.map(|d| std::time::Instant::now() + d);
    let timed_out = || deadline.is_some_and(|dl| std::time::Instant::now() >= dl);
    let stop_now = || orphaned() || updated();
    let out = wait_with_deadline(store, agent, poll, &stop_now, &timed_out)?;
    Ok(if !out.is_empty() {
        Waited::Delivered(out)
    } else if updated() {
        Waited::Updated
    } else if timed_out() && !orphaned() {
        Waited::TimedOut
    } else {
        Waited::Orphaned
    })
}

pub fn wait_with(
    store: &Store,
    poll: Duration,
    orphaned: impl Fn() -> bool,
) -> Result<Vec<String>, CmdError> {
    wait_with_deadline(store, None, poll, &orphaned, &|| false)
}

pub fn wait_with_for(
    store: &Store,
    agent: Option<&str>,
    poll: Duration,
    stop: impl Fn() -> bool,
) -> Result<Vec<String>, CmdError> {
    wait_with_deadline(store, agent, poll, &stop, &|| false)
}

fn wait_with_deadline(
    store: &Store,
    agent: Option<&str>,
    poll: Duration,
    stop_now: &impl Fn() -> bool,
    timed_out: &impl Fn() -> bool,
) -> Result<Vec<String>, CmdError> {
    // An already-orphaned waiter must not take a recall nobody will read.
    if stop_now() {
        return Ok(Vec::new());
    }
    if crate::inbox::needs_resync(&store.root, &store.log_path()) {
        let _ = store.resync_inboxes();
    }
    // Deliver anything already pending on entry (even if `--timeout 0`).
    let first = deliver_for(store, agent, &crate::clock::now())?;
    if !first.is_empty() {
        return Ok(first);
    }
    let mut seen = look_for(store, agent);
    let mut ticks: u32 = 0;
    loop {
        if timed_out() {
            return Ok(Vec::new());
        }
        std::thread::sleep(poll);
        if stop_now() {
            return Ok(Vec::new());
        }
        ticks = ticks.wrapping_add(1);
        if ticks.is_multiple_of(15) && crate::inbox::needs_resync(&store.root, &store.log_path()) {
            let _ = store.resync_inboxes();
        }
        let now = look_for(store, agent);
        // For per-agent inbox files, any non-empty inbox file means pending work regardless
        // of coarse mtime/len equality; also run a final check if the deadline just expired.
        let inbox_present =
            agent.is_some() && crate::inbox::inbox_dir(&store.root).exists() && now.is_some();
        if now != seen || inbox_present || timed_out() {
            let lines = deliver_for(store, agent, &crate::clock::now())?;
            if !lines.is_empty() {
                return Ok(lines);
            }
            seen = look_for(store, agent);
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

    #[test]
    fn per_agent_delivery_routes_master_and_peer_independently_and_syncs_inbox() {
        let (_d, store) = setup();
        for ev in [
            Event::AgentJoin {
                handle: "agy-squirrel".into(),
                tool: "antigravity".into(),
                color: "sky".into(),
                mode: crate::agents::DeliveryMode::Push,
                session_id: "s1".into(),
                folder: None,
            },
            Event::AgentJoin {
                handle: "codex-otter".into(),
                tool: "codex".into(),
                color: "emerald".into(),
                mode: crate::agents::DeliveryMode::Pull,
                session_id: "s2".into(),
                folder: None,
            },
            Event::Message {
                m: crate::ids::MId(1),
                target: None,
                to: None,
                by: None,
                text: "General for master".into(),
                from: None,
            },
            Event::Message {
                m: crate::ids::MId(2),
                target: None,
                to: Some("codex-otter".into()),
                by: Some("agy-squirrel".into()),
                text: "Please review".into(),
                from: None,
            },
        ] {
            store.transact(|_| Ok((ev, ()))).unwrap();
        }

        // Inbox files were materialized automatically inside Store transactions.
        assert!(crate::inbox::has_pending(&store.root, Some("agy-squirrel")));
        assert!(crate::inbox::has_pending(&store.root, Some("codex-otter")));

        // Codex only receives M2, never M1.
        let codex_lines = deliver_for(&store, Some("codex-otter"), &crate::clock::now()).unwrap();
        assert_eq!(codex_lines.len(), 1);
        assert!(
            codex_lines[0].contains("Peer agent @agy-squirrel"),
            "{codex_lines:?}"
        );
        assert!(codex_lines[0].contains("Please review"), "{codex_lines:?}");
        assert!(!crate::inbox::has_pending(&store.root, Some("codex-otter")));
        assert!(crate::inbox::has_pending(&store.root, Some("agy-squirrel")));

        // Master receives M1.
        let master_lines = deliver_for(&store, Some("agy-squirrel"), &crate::clock::now()).unwrap();
        assert_eq!(master_lines.len(), 1);
        assert!(
            master_lines[0].contains("General for master"),
            "{master_lines:?}"
        );
        assert!(!crate::inbox::has_pending(
            &store.root,
            Some("agy-squirrel")
        ));

        // Timeout returns Waited::TimedOut cleanly when nothing arrives.
        let out = wait_until_for(
            &store,
            Some("codex-otter"),
            Duration::from_millis(5),
            Some(Duration::from_millis(20)),
            || false,
            || false,
        )
        .unwrap();
        assert_eq!(out, Waited::TimedOut);
    }
}
