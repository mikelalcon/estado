//! The `/v1` API: routes, the token check, and the JSON each endpoint returns.

use super::creds::{self, Who};
use super::http::Request;
use estado_core::presence::Presence;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// What to send back.
#[derive(Debug)]
pub enum Reply {
    Json(u16, Value),
    /// Switch the connection to the event stream.
    Events,
}

fn error(status: u16, msg: impl Into<String>) -> Reply {
    Reply::Json(status, json!({ "error": msg.into() }))
}

/// A project's id: the first 16 hex characters of the SHA-256 of its root path. A moved
/// project gets a new id.
pub fn project_id(root: &Path) -> String {
    creds::fingerprint(root.as_os_str().as_bytes())[..16].to_string()
}

pub fn presence_word(p: Presence) -> &'static str {
    match p {
        Presence::Listening => "listening",
        Presence::Active => "active",
        Presence::Absent => "none",
    }
}

/// The registered project with this id.
pub fn find(home: &Path, id: &str) -> Option<PathBuf> {
    estado_core::registry::list(home)
        .into_iter()
        .find(|r| project_id(r) == id)
}

/// The method a path shape takes, or `None` for an unknown path.
fn method_for(parts: &[&str]) -> Option<&'static str> {
    match parts {
        ["v1", "projects"] | ["v1", "events"] => Some("GET"),
        ["v1", "projects", _, "log" | "view"] => Some("GET"),
        ["v1", "projects", _, "messages"] => Some("POST"),
        ["v1", "projects", _, "master"] => Some("POST"),
        ["v1", "projects", _, "name"] => Some("POST"),
        ["v1", "projects", _, "tasks", _, "priority"] => Some("POST"),
        ["v1", "projects", _, "questions", _, "reply"] => Some("POST"),
        ["v1", "projects", _, "forget"] => Some("POST"),
        _ => None,
    }
}

/// How long a POST's answer is kept for a repeat with the same `Idempotency-Key`.
pub const REPLAY_FOR: Duration = Duration::from_secs(600);
/// Answers kept at most; past that, the oldest entry is evicted.
const REPLAYS_MAX: usize = 10_000;

/// A kept answer: when, its status and its body.
type Kept = (Instant, u16, Value);
type ReplayKey = (String, String, String);

enum InFlightState {
    Pending,
    Done(Kept),
    Aborted,
}

type InFlightCell = Arc<(Mutex<InFlightState>, Condvar)>;

enum ReplaySlot {
    InFlight(InFlightCell),
    Done(Kept),
}

/// Answers to POSTs that carried an `Idempotency-Key`, by (client, path, key), in memory.
pub struct Replays {
    m: Mutex<HashMap<ReplayKey, ReplaySlot>>,
    max: usize,
}

impl Default for Replays {
    fn default() -> Self {
        Self {
            m: Mutex::new(HashMap::new()),
            max: REPLAYS_MAX,
        }
    }
}

impl Replays {
    #[cfg(test)]
    fn with_max(max: usize) -> Self {
        Self {
            m: Mutex::new(HashMap::new()),
            max,
        }
    }

    fn is_cacheable(status: u16) -> bool {
        status < 500 && status != 404 && status != 409
    }

    /// The answer kept for `(client, path, key)`, or `f`'s, kept unless it is a server
    /// error, 404, or 409 (a retry should run again then). The map lock is released before
    /// executing `f`, while concurrent requests for the exact same key wait on a per-key
    /// condvar and reuse the result.
    pub fn run(&self, client: &str, path: &str, key: &str, f: impl FnOnce() -> Reply) -> Reply {
        let k = (client.to_string(), path.to_string(), key.to_string());
        loop {
            let slot = {
                let mut m = self.m.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                m.retain(|_, slot| match slot {
                    ReplaySlot::Done((at, ..)) => now.duration_since(*at) < REPLAY_FOR,
                    ReplaySlot::InFlight(_) => true,
                });
                match m.get(&k) {
                    Some(ReplaySlot::Done((_, status, body))) => {
                        return Reply::Json(*status, body.clone());
                    }
                    Some(ReplaySlot::InFlight(cell)) => Err(Arc::clone(cell)),
                    None => {
                        let cell = Arc::new((Mutex::new(InFlightState::Pending), Condvar::new()));
                        m.insert(k.clone(), ReplaySlot::InFlight(Arc::clone(&cell)));
                        Ok(cell)
                    }
                }
            };

            match slot {
                Err(wait_cell) => {
                    let (lock, cv) = &*wait_cell;
                    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while matches!(*state, InFlightState::Pending) {
                        state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
                    }
                    match &*state {
                        InFlightState::Done((_, status, body)) => {
                            return Reply::Json(*status, body.clone());
                        }
                        InFlightState::Aborted => {
                            // Leader panicked or returned an uncached status; retry cleanly.
                            continue;
                        }
                        InFlightState::Pending => unreachable!(),
                    }
                }
                Ok(leader_cell) => {
                    struct InFlightGuard<'a> {
                        map: &'a Mutex<HashMap<ReplayKey, ReplaySlot>>,
                        key: ReplayKey,
                        cell: InFlightCell,
                        finished: bool,
                    }

                    impl Drop for InFlightGuard<'_> {
                        fn drop(&mut self) {
                            if !self.finished {
                                {
                                    let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
                                    if matches!(
                                        m.get(&self.key),
                                        Some(ReplaySlot::InFlight(c)) if Arc::ptr_eq(c, &self.cell)
                                    ) {
                                        m.remove(&self.key);
                                    }
                                }
                                let (lock, cv) = &*self.cell;
                                *lock.lock().unwrap_or_else(|e| e.into_inner()) =
                                    InFlightState::Aborted;
                                cv.notify_all();
                            }
                        }
                    }

                    let mut guard = InFlightGuard {
                        map: &self.m,
                        key: k,
                        cell: leader_cell,
                        finished: false,
                    };

                    let r = f();
                    if let Reply::Json(status, body) = &r
                        && Self::is_cacheable(*status)
                    {
                        let kept = (Instant::now(), *status, body.clone());
                        {
                            let mut m = self.m.lock().unwrap_or_else(|e| e.into_inner());
                            let now = kept.0;
                            m.retain(|_, slot| match slot {
                                ReplaySlot::Done((at, ..)) => now.duration_since(*at) < REPLAY_FOR,
                                ReplaySlot::InFlight(_) => true,
                            });
                            let done_count = m
                                .values()
                                .filter(|slot| matches!(slot, ReplaySlot::Done(_)))
                                .count();
                            if done_count >= self.max
                                && let Some(oldest) = m
                                    .iter()
                                    .filter_map(|(ek, slot)| match slot {
                                        ReplaySlot::Done((at, ..)) => Some((ek.clone(), *at)),
                                        ReplaySlot::InFlight(_) => None,
                                    })
                                    .min_by_key(|(_, at)| *at)
                                    .map(|(ek, _)| ek)
                            {
                                m.remove(&oldest);
                            }
                            if self.max > 0 {
                                m.insert(guard.key.clone(), ReplaySlot::Done(kept.clone()));
                            } else if matches!(
                                m.get(&guard.key),
                                Some(ReplaySlot::InFlight(c)) if Arc::ptr_eq(c, &guard.cell)
                            ) {
                                m.remove(&guard.key);
                            }
                        }
                        let (lock, cv) = &*guard.cell;
                        *lock.lock().unwrap_or_else(|e| e.into_inner()) = InFlightState::Done(kept);
                        cv.notify_all();
                        guard.finished = true;
                    } else {
                        {
                            let mut m = self.m.lock().unwrap_or_else(|e| e.into_inner());
                            if matches!(
                                m.get(&guard.key),
                                Some(ReplaySlot::InFlight(c)) if Arc::ptr_eq(c, &guard.cell)
                            ) {
                                m.remove(&guard.key);
                            }
                        }
                        let (lock, cv) = &*guard.cell;
                        *lock.lock().unwrap_or_else(|e| e.into_inner()) = InFlightState::Aborted;
                        cv.notify_all();
                        guard.finished = true;
                    }
                    return r;
                }
            }
        }
    }
}

/// Answer a request from `who` (already authenticated).
pub fn route(home: &Path, req: &Request, who: &Who, replays: &Replays) -> Reply {
    let parts: Vec<&str> = req.path.split('/').filter(|p| !p.is_empty()).collect();
    match method_for(&parts) {
        None => return error(404, format!("no such endpoint: {}", req.path)),
        Some(m) if m != req.method => return error(405, format!("{} takes {m}", req.path)),
        Some(_) => {}
    }
    match parts.as_slice() {
        ["v1", "projects"] => Reply::Json(200, projects(home)),
        ["v1", "events"] => Reply::Events,
        ["v1", "projects", id, rest @ ..] => {
            let go = || match find(home, id) {
                None => error(404, format!("no such project: {id}")),
                Some(root) => project_route(home, &root, id, rest, req, who),
            };
            match (req.method.as_str(), req.idempotency_key.as_deref()) {
                ("POST", Some(k)) if !(1..=200).contains(&k.len()) => {
                    error(400, "Idempotency-Key must be 1 to 200 characters")
                }
                ("POST", Some(k)) => replays.run(who.key(), &req.path, k, go),
                _ => go(),
            }
        }
        _ => error(404, format!("no such endpoint: {}", req.path)),
    }
}

fn missing(root: &Path, e: std::io::Error) -> Reply {
    error(
        404,
        format!(
            "cannot read {}'s log: {e}",
            estado_core::project::name(root)
        ),
    )
}

fn project_route(
    home: &Path,
    root: &Path,
    id: &str,
    rest: &[&str],
    req: &Request,
    who: &Who,
) -> Reply {
    let log = || std::fs::read(root.join(estado_core::project::DIR).join("log"));
    match rest {
        ["log"] => {
            let from = match req.param("from").map(str::parse::<usize>) {
                None => 0,
                Some(Ok(n)) => n,
                Some(Err(_)) => return error(400, "from must be a line number"),
            };
            let limit = match req.param("limit").map(str::parse::<usize>) {
                None => super::view::MAX_LINES,
                Some(Ok(n)) => n.clamp(1, super::view::MAX_LINES),
                Some(Err(_)) => return error(400, "limit must be a positive number"),
            };
            match log() {
                Ok(b) => Reply::Json(200, super::view::log_from(&b, from, limit)),
                Err(e) => missing(root, e),
            }
        }
        ["view"] => match super::view::view_of_with_home(root, id, Some(home)) {
            Ok(v) => Reply::Json(200, v),
            Err(e) => missing(root, e),
        },
        ["questions", q, "reply"] => reply(root, q, &req.body),
        ["tasks", id, "priority"] => task_priority(root, id, &req.body),
        ["messages"] => message(root, &req.body, who),
        ["master"] => master(root, &req.body, who),
        ["name"] => rename(root, &req.body),
        ["forget"] => forget(home, root),
        _ => error(404, format!("no such endpoint: {}", req.path)),
    }
}

/// Map a core write error to an HTTP reply.
fn write_reply(
    res: Result<estado_core::write::Outcome, estado_core::store::CmdError>,
    refused: u16,
) -> Result<String, Reply> {
    write_reply_with(res, |_| refused)
}

fn write_reply_with(
    res: Result<estado_core::write::Outcome, estado_core::store::CmdError>,
    usage_status: impl FnOnce(&str) -> u16,
) -> Result<String, Reply> {
    use estado_core::store::CmdError;
    match res {
        Ok(out) => Ok(out.stdout),
        Err(CmdError::Usage(m)) => Err(error(usage_status(&m), m)),
        Err(CmdError::Io(m)) => Err(error(500, m)),
    }
}

/// Distinguish question-reply state conflicts (409) from client validation errors (400).
fn reply_usage_status(msg: &str) -> u16 {
    if msg.contains("unknown question") {
        404
    } else if msg.contains("is not open") || msg.contains("already") {
        409
    } else {
        400
    }
}

fn body_object(body: &[u8]) -> Result<serde_json::Map<String, Value>, Reply> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(error(400, "the body must be a JSON object")),
    }
}

/// `POST /v1/projects/{id}/questions/{q}/reply`
/// `{how: ask|accept|reject|option|text, n?, text?}`:
/// `estado recall`. The same reply twice writes once; 409 when the question moved on.
fn reply(root: &Path, q: &str, body: &[u8]) -> Reply {
    use estado_core::store::Store;
    use estado_core::write::{RecallAction, write_recall, write_recall_text};
    let Ok(q) = q.parse::<estado_core::ids::QId>() else {
        return error(404, format!("no such question: {q}"));
    };
    let o = match body_object(body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let how_raw = o.get("how").and_then(Value::as_str);
    if how_raw == Some("text") {
        let Some(text) = o.get("text").and_then(Value::as_str) else {
            return error(400, "how: text requires a text string");
        };
        if text.trim().is_empty() {
            return error(400, "text must not be empty");
        }
        let store = Store::new(root.to_path_buf());
        let known = store
            .board()
            .is_ok_and(|b| b.current().questions.contains_key(&q));
        if !known {
            return error(404, format!("no such question: {q}"));
        }
        return match write_reply_with(write_recall_text(&store, q, text), reply_usage_status) {
            Ok(out) => Reply::Json(200, json!({ "ok": true, "result": out })),
            Err(r) => r,
        };
    }
    let how = match how_raw {
        Some("ask") => None,
        Some("accept") => Some(RecallAction::Accept),
        Some("reject") => Some(RecallAction::Reject),
        Some("option") => Some(RecallAction::Option),
        _ => return error(400, "how must be ask, accept, reject, option or text"),
    };
    let n = match (how, o.get("n")) {
        (Some(RecallAction::Option), Some(n)) => {
            match n.as_u64().and_then(|n| u8::try_from(n).ok()) {
                Some(n) => Some(n),
                None => return error(400, "n must be an option number"),
            }
        }
        (Some(RecallAction::Option), None) => {
            return error(400, "option needs n, the option number");
        }
        (_, Some(_)) => return error(400, "n goes only with how: option"),
        (_, None) => None,
    };
    let store = Store::new(root.to_path_buf());
    let known = store
        .board()
        .is_ok_and(|b| b.current().questions.contains_key(&q));
    if !known {
        return error(404, format!("no such question: {q}"));
    }
    match write_reply_with(write_recall(&store, q, how, n), reply_usage_status) {
        Ok(out) => Reply::Json(200, json!({ "ok": true, "result": out })),
        Err(r) => r,
    }
}

/// `POST /v1/projects/{id}/forget`: unregister a project from `~/.estado/projects`
/// without touching any files on disk.
fn forget(home: &Path, root: &Path) -> Reply {
    match estado_core::registry::forget(home, root) {
        Ok(()) => {
            super::view::prune_board_cache(root);
            Reply::Json(200, json!({ "ok": true }))
        }
        Err(e) => error(500, format!("cannot update project registry: {e}")),
    }
}

/// `POST /v1/projects/{id}/tasks/{task_id}/priority` `{priority: 0..3 | "P0".."P3"}`.
fn task_priority(root: &Path, id: &str, body: &[u8]) -> Reply {
    use estado_core::event::parse_priority;
    use estado_core::ids::TaskId;
    use estado_core::store::Store;
    use estado_core::write::write_task_priority;
    let Ok(task_id) = id.parse::<TaskId>() else {
        return error(404, format!("no such task: {id}"));
    };
    let o = match body_object(body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let p = match o.get("priority") {
        Some(Value::Number(n)) => n.as_u64().filter(|&v| v <= 3).map(|v| v as u8),
        Some(Value::String(s)) => parse_priority(s),
        _ => None,
    };
    let Some(p) = p else {
        return error(400, "priority must be 0..3 or P0..P3");
    };
    let store = Store::new(root.to_path_buf());
    match write_reply(write_task_priority(&store, task_id, p), 400) {
        Ok(_) => Reply::Json(
            200,
            json!({ "ok": true, "id": task_id.to_string(), "priority": p }),
        ),
        Err(r) => r,
    }
}

/// `POST /v1/projects/{id}/name` `{name}`: `estado name`.
fn rename(root: &Path, body: &[u8]) -> Reply {
    use estado_core::store::Store;
    use estado_core::write::write_name;
    let o = match body_object(body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(name) = o.get("name").and_then(Value::as_str) else {
        return error(400, "name must be a string");
    };
    let store = Store::new(root.to_path_buf());
    match write_reply(write_name(&store, name), 400) {
        Ok(_) => Reply::Json(200, json!({ "ok": true, "name": name.trim() })),
        Err(r) => r,
    }
}

/// `POST /v1/projects/{id}/messages` `{text, target?, to?}`: `estado message`, from the paired
/// device's name (none for the local token). A `kind` field from older clients is ignored.
fn message(root: &Path, body: &[u8], who: &Who) -> Reply {
    use estado_core::ids::EntityId;
    use estado_core::store::Store;
    use estado_core::write::write_message_full;
    let o = match body_object(body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(text) = o.get("text").and_then(Value::as_str) else {
        return error(400, "text must be a string");
    };
    let target = match o.get("target") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.parse::<EntityId>() {
            Ok(id) => Some(id),
            Err(_) => {
                return error(
                    400,
                    format!("target must be a task, question, or decision id, got {s:?}"),
                );
            }
        },
        Some(_) => return error(400, "target must be a string"),
    };
    let to = match o.get("to") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        Some(_) => return error(400, "to must be a string"),
    };
    let from = match who {
        Who::Local => None,
        Who::Client(name) => Some(name.as_str()),
    };
    let store = Store::new(root.to_path_buf());
    match write_reply(
        write_message_full(&store, text, from, target, to, None),
        400,
    ) {
        Ok(out) => {
            let m = out.split_whitespace().next().unwrap_or("");
            Reply::Json(200, json!({ "ok": true, "m": m }))
        }
        Err(r) => r,
    }
}

/// `POST /v1/projects/{id}/master` `{handle, note?}`: transfer or assign the project master role.
fn master(root: &Path, body: &[u8], who: &Who) -> Reply {
    use estado_core::store::Store;
    use estado_core::write::write_master;
    let o = match body_object(body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(handle) = o
        .get("handle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return error(400, "handle must be a non-empty string");
    };
    let note = match o.get("note") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        Some(_) => return error(400, "note must be a string"),
    };
    let from = match who {
        Who::Local => None,
        Who::Client(name) => Some(name.as_str()),
    };
    let store = Store::new(root.to_path_buf());
    match write_reply(write_master(&store, handle, note, None, from), 400) {
        Ok(out) => {
            let resolved = out
                .strip_prefix("MASTER @")
                .and_then(|s| s.split_whitespace().next())
                .unwrap_or(handle);
            Reply::Json(200, json!({ "ok": true, "master": resolved }))
        }
        Err(r) => r,
    }
}

/// What a request with no or a wrong token is told.
pub const UNAUTHORIZED: &str =
    "no or unknown token: pair this device with `estado serve pair NAME`";

/// Who holds `token`, asking from `peer`. Tokens are read from disk each time: a revoke
/// counts at once. The local token is for this machine only: from any other address it is
/// refused like an unknown one.
pub fn authorize(home: &Path, token: Option<&str>, peer: std::net::IpAddr) -> Option<Who> {
    match token.and_then(|t| creds::who(home, t))? {
        Who::Local if !peer.to_canonical().is_loopback() => None,
        who => Some(who),
    }
}

/// `GET /v1/projects`: every registered project, open questions first (as the all-projects
/// screen sorts them). Uses the cached board replay so untouched logs are not re-parsed.
pub fn projects(home: &Path) -> Value {
    use estado_core::replay::Status;
    use estado_core::summary::ProjectSummary;

    let mut rows: Vec<(ProjectSummary, Vec<Value>)> = estado_core::registry::list(home)
        .into_iter()
        .map(|root| match super::view::load_cached_board(&root) {
            Ok(cached) => {
                let board = &cached.board;
                let name = board.display_name(&root);
                let plan = board.current();
                let open_qs = plan.open_questions();
                let (done, total) = plan.counts();
                let (mut active, mut stalled) = (0usize, 0usize);
                for t in plan.visible_tasks() {
                    match t.status {
                        Status::InProgress => active += 1,
                        Status::Stalled => stalled += 1,
                        _ => {}
                    }
                }
                let q_json: Vec<Value> = open_qs
                    .iter()
                    .map(|q| super::view::question_json(q))
                    .collect();
                let s = ProjectSummary {
                    root: root.clone(),
                    name,
                    open_q: open_qs.len(),
                    done,
                    total,
                    active,
                    stalled,
                    last: board.last_at,
                    missing: false,
                    about: board.about.clone(),
                    presence: Some(estado_core::presence::of_board(
                        &root,
                        board,
                        std::time::SystemTime::now(),
                    )),
                };
                (s, q_json)
            }
            Err(_) => {
                let name = estado_core::project::name(&root);
                (
                    ProjectSummary {
                        root,
                        name,
                        open_q: 0,
                        done: 0,
                        total: 0,
                        active: 0,
                        stalled: 0,
                        last: None,
                        missing: true,
                        about: None,
                        presence: None,
                    },
                    Vec::new(),
                )
            }
        })
        .collect();

    rows.sort_by(|(a, _), (b, _)| {
        use std::cmp::Reverse;
        (a.missing, Reverse(a.open_q), Reverse(a.last)).cmp(&(
            b.missing,
            Reverse(b.open_q),
            Reverse(b.last),
        ))
    });

    let list: Vec<Value> = rows
        .into_iter()
        .map(|(s, questions)| {
            json!({
                "id": project_id(&s.root),
                "name": s.name,
                "path": s.root.display().to_string(),
                "about": s.about,
                "done": s.done,
                "total": s.total,
                "active": s.active,
                "stalled": s.stalled,
                "open_questions": s.open_q,
                "questions": questions,
                "presence": s.presence.map(presence_word),
                "last": s.last.map(|t| t.to_string()),
                "missing": s.missing,
            })
        })
        .collect();
    json!({ "projects": list })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_local_token_works_only_from_this_machine() {
        let h = tempfile::tempdir().unwrap();
        let c = creds::ensure(h.path()).unwrap();
        let (pixel, _) = creds::pair(h.path(), "pixel", "t").unwrap();
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        let local = Some(c.local_token.as_str());
        assert_eq!(
            authorize(h.path(), local, ip("127.0.0.1")),
            Some(Who::Local)
        );
        assert_eq!(authorize(h.path(), local, ip("::1")), Some(Who::Local));
        assert_eq!(
            authorize(h.path(), local, ip("::ffff:127.0.0.1")),
            Some(Who::Local)
        );
        assert_eq!(authorize(h.path(), local, ip("192.168.1.20")), None);
        assert_eq!(authorize(h.path(), local, ip("100.64.0.9")), None);
        let paired = Some(pixel.token.as_str());
        assert_eq!(
            authorize(h.path(), paired, ip("192.168.1.20")),
            Some(Who::Client("pixel".into()))
        );
        assert_eq!(authorize(h.path(), None, ip("127.0.0.1")), None);
    }

    #[test]
    fn forget_endpoint_unregisters_project_without_deleting_files() {
        let h = tempfile::tempdir().unwrap();
        let proj = h.path().join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = estado_core::project::init(&proj).unwrap();
        estado_core::registry::add(h.path(), &proj).unwrap();
        let pid = project_id(&proj);
        assert!(find(h.path(), &pid).is_some());

        let req = Request {
            method: "POST".into(),
            path: format!("/v1/projects/{pid}/forget"),
            query: Vec::new(),
            token: None,
            idempotency_key: None,
            len: 2,
            body: b"{}".to_vec(),
        };
        let replays = Replays::default();
        let Reply::Json(status, body) = route(h.path(), &req, &Who::Local, &replays) else {
            panic!("expected json reply");
        };
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert!(find(h.path(), &pid).is_none());
        // Project log on disk must remain untouched.
        assert!(proj.join(".estado/log").exists());
    }

    #[test]
    fn projects_and_view_use_display_name_while_keeping_path_identity() {
        let h = tempfile::tempdir().unwrap();
        let proj = h.path().join("pf-rewrite-scratchpad");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = estado_core::project::init(&proj).unwrap();
        estado_core::registry::add(h.path(), &proj).unwrap();
        let pid = project_id(&proj);

        // Before setting a display name, both endpoints return the folder name.
        let list = projects(h.path());
        assert_eq!(list["projects"][0]["id"], pid);
        assert_eq!(list["projects"][0]["name"], "pf-rewrite-scratchpad");
        assert_eq!(list["projects"][0]["path"], proj.display().to_string());
        let v = crate::view::view_of_with_home(&proj, &pid, Some(h.path())).unwrap();
        assert_eq!(v["name"], "pf-rewrite-scratchpad");

        // After appending PROJECT_NAME, both endpoints return the display name,
        // while id and path remain unchanged.
        std::fs::write(
            proj.join(".estado/log"),
            "# estado log v1\n2026-12-10T15:12:03+00:00 PROJECT_NAME \"PF rewrite\"\n",
        )
        .unwrap();
        let list = projects(h.path());
        assert_eq!(list["projects"][0]["id"], pid);
        assert_eq!(list["projects"][0]["name"], "PF rewrite");
        assert_eq!(list["projects"][0]["path"], proj.display().to_string());
        let v = crate::view::view_of_with_home(&proj, &pid, Some(h.path())).unwrap();
        assert_eq!(v["name"], "PF rewrite");
    }

    #[test]
    fn rename_endpoint_updates_project_name_and_validates() {
        let h = tempfile::tempdir().unwrap();
        let proj = h.path().join("pf-scratch");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = estado_core::project::init(&proj).unwrap();
        estado_core::registry::add(h.path(), &proj).unwrap();
        let pid = project_id(&proj);
        let replays = Replays::default();

        let post = |body: &str| {
            let req = Request {
                method: "POST".into(),
                path: format!("/v1/projects/{pid}/name"),
                query: Vec::new(),
                token: None,
                idempotency_key: None,
                len: body.len(),
                body: body.as_bytes().to_vec(),
            };
            route(h.path(), &req, &Who::Local, &replays)
        };

        let Reply::Json(status, body) = post(r#"{"name":"PF rewrite"}"#) else {
            panic!("expected json");
        };
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(body["name"], "PF rewrite");

        let v = crate::view::view_of_with_home(&proj, &pid, Some(h.path())).unwrap();
        assert_eq!(v["name"], "PF rewrite");

        let Reply::Json(bad_status, _) = post(r#"{"name":"   "}"#) else {
            panic!("expected json");
        };
        assert_eq!(bad_status, 400);
    }

    #[test]
    fn threaded_messages_and_resolved_questions_appear_in_view() {
        let h = tempfile::tempdir().unwrap();
        let proj = h.path().join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = estado_core::project::init(&proj).unwrap();
        estado_core::registry::add(h.path(), &proj).unwrap();
        let pid = project_id(&proj);
        std::fs::write(
            proj.join(".estado/log"),
            "# estado log v1\n\
2026-12-10T10:00:00+00:00 NEW_TASK 1 \"Build cache\"\n\
2026-12-10T10:01:00+00:00 OPEN_QUESTION Q1 1 \"zstd or lz4?\"\n\
2026-12-10T10:02:00+00:00 QUESTION_RECALLED Q1 accept \"zstd\"\n\
2026-12-10T10:03:00+00:00 QUESTION_ANSWERED Q1 \"zstd\"\n\
2026-12-10T10:04:00+00:00 OPEN_QUESTION Q2 1 \"TTL?\"\n\
2026-12-10T10:05:00+00:00 DECISION D1 Q1 1 \"use zstd\"\n",
        )
        .unwrap();

        let replays = Replays::default();
        let body = r#"{"text":"Can we tune level?","target":"Q1"}"#;
        let req = Request {
            method: "POST".into(),
            path: format!("/v1/projects/{pid}/messages"),
            query: Vec::new(),
            token: None,
            idempotency_key: None,
            len: body.len(),
            body: body.as_bytes().to_vec(),
        };
        let Reply::Json(status, res) =
            route(h.path(), &req, &Who::Client("phone".into()), &replays)
        else {
            panic!("expected json");
        };
        assert_eq!(status, 200);
        assert_eq!(res["m"], "M1");

        let v = crate::view::view_of_with_home(&proj, &pid, Some(h.path())).unwrap();
        // Open questions stay in `questions`; answered/retired go in `resolved_questions`.
        assert_eq!(v["questions"].as_array().unwrap().len(), 1);
        assert_eq!(v["questions"][0]["q"], "Q2");
        assert_eq!(v["questions"][0]["state"], "open");

        let resolved = v["resolved_questions"].as_array().unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0]["q"], "Q1");
        assert_eq!(resolved[0]["state"], "answered");
        assert_eq!(resolved[0]["resolution"], "zstd");
        assert_eq!(resolved[0]["reply_history"][0]["how"], "accept");
        assert_eq!(resolved[0]["reply_history"][0]["text"], "zstd");

        // Threaded message carries its entity target.
        assert_eq!(v["messages"][0]["m"], "M1");
        assert_eq!(v["messages"][0]["target"], "Q1");
        assert_eq!(v["messages"][0]["text"], "Can we tune level?");
    }

    #[test]
    fn task_priority_endpoint_sets_priority_and_exposes_in_view() {
        let h = tempfile::tempdir().unwrap();
        let proj = h.path().join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = estado_core::project::init(&proj).unwrap();
        estado_core::registry::add(h.path(), &proj).unwrap();
        let pid = project_id(&proj);
        std::fs::write(
            proj.join(".estado/log"),
            "# estado log v1\n2026-12-10T10:00:00+00:00 NEW_TASK 1 \"Build cache\"\n",
        )
        .unwrap();

        let replays = Replays::default();
        let body = r#"{"priority":0}"#;
        let req = Request {
            method: "POST".into(),
            path: format!("/v1/projects/{pid}/tasks/1/priority"),
            query: Vec::new(),
            token: None,
            idempotency_key: None,
            len: body.len(),
            body: body.as_bytes().to_vec(),
        };
        let Reply::Json(status, res) = route(h.path(), &req, &Who::Local, &replays) else {
            panic!("expected json");
        };
        assert_eq!(status, 200);
        assert_eq!(res["priority"], 0);

        let v = crate::view::view_of_with_home(&proj, &pid, Some(h.path())).unwrap();
        assert_eq!(v["tasks"][0]["priority"], 0);
    }

    #[test]
    fn directed_messages_and_master_endpoints_update_view() {
        let h = tempfile::tempdir().unwrap();
        let proj = h.path().join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = estado_core::project::init(&proj).unwrap();
        estado_core::registry::add(h.path(), &proj).unwrap();
        let pid = project_id(&proj);
        std::fs::write(
            proj.join(".estado/log"),
            "# estado log v1\n\
2026-12-10T10:00:00+00:00 AGENT_JOIN agy-fox antigravity sky push sess-a \"/proj\"\n\
2026-12-10T10:01:00+00:00 AGENT_JOIN codex-otter codex amber pull sess-x \"/proj\"\n\
2026-12-10T10:02:00+00:00 NEW_TASK 1 \"Ship multi-agent API\"\n",
        )
        .unwrap();

        let replays = Replays::default();
        let post = |path: String, body: &str, who: &Who| {
            let req = Request {
                method: "POST".into(),
                path,
                query: Vec::new(),
                token: None,
                idempotency_key: None,
                len: body.len(),
                body: body.as_bytes().to_vec(),
            };
            route(h.path(), &req, who, &replays)
        };

        // Directed message with shorthand `@codex` and entity target `1`
        let Reply::Json(status, res) = post(
            format!("/v1/projects/{pid}/messages"),
            r#"{"text":"please review","target":"1","to":"@codex"}"#,
            &Who::Client("phone".into()),
        ) else {
            panic!("expected json");
        };
        assert_eq!(status, 200, "{res}");
        assert_eq!(res["ok"], true);
        assert_eq!(res["m"], "M1");

        // Invalid `to` type or unknown agent returns 400
        let Reply::Json(bad_type, _) = post(
            format!("/v1/projects/{pid}/messages"),
            r#"{"text":"hi","to":123}"#,
            &Who::Local,
        ) else {
            panic!("expected json");
        };
        assert_eq!(bad_type, 400);

        let Reply::Json(unknown_to, _) = post(
            format!("/v1/projects/{pid}/messages"),
            r#"{"text":"hi","to":"nobody"}"#,
            &Who::Local,
        ) else {
            panic!("expected json");
        };
        assert_eq!(unknown_to, 400);

        // Transfer master via shorthand with handoff note
        let Reply::Json(m_status, m_res) = post(
            format!("/v1/projects/{pid}/master"),
            r#"{"handle":"@codex","note":"codex leads backend"}"#,
            &Who::Client("phone".into()),
        ) else {
            panic!("expected json");
        };
        assert_eq!(m_status, 200, "{m_res}");
        assert_eq!(m_res["ok"], true);
        assert_eq!(m_res["master"], "codex-otter");

        // Invalid master requests return 400
        for bad in [
            r#"{}"#,
            r#"{"handle":"  "}"#,
            r#"{"handle":"unknown-agent"}"#,
            r#"{"handle":"codex-otter","note":42}"#,
        ] {
            let Reply::Json(code, _) = post(format!("/v1/projects/{pid}/master"), bad, &Who::Local)
            else {
                panic!("expected json");
            };
            assert_eq!(code, 400, "expected 400 for {bad}");
        }

        // Verify updated view JSON
        let v = crate::view::view_of_with_home(&proj, &pid, Some(h.path())).unwrap();
        assert_eq!(v["master"], "codex-otter");
        assert_eq!(v["master_note"]["text"], "codex leads backend");
        assert_eq!(v["agents"][0]["handle"], "codex-otter");
        assert_eq!(v["agents"][0]["is_master"], true);

        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["m"], "M1");
        assert_eq!(msgs[0]["to"], "codex-otter");
        assert_eq!(msgs[0]["target"], "1");
        assert_eq!(msgs[0]["from"], "phone");
        // Master transfer also writes demotion/promotion inbox notices
        assert!(msgs.len() >= 3, "{msgs:?}");
    }

    #[test]
    fn replays_runs_distinct_keys_concurrently_evicts_oldest_and_skips_uncacheable_statuses() {
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Distinct keys must NOT block on each other's IO.
        let replays = Arc::new(Replays::with_max(2));
        let barrier = Arc::new(Barrier::new(2));
        let r1 = Arc::clone(&replays);
        let b1 = Arc::clone(&barrier);
        let t1 = std::thread::spawn(move || {
            r1.run("c1", "/p1", "k1", || {
                b1.wait();
                Reply::Json(200, json!({"k": 1}))
            })
        });
        let r2 = Arc::clone(&replays);
        let b2 = Arc::clone(&barrier);
        let t2 = std::thread::spawn(move || {
            r2.run("c1", "/p2", "k1", || {
                b2.wait();
                Reply::Json(200, json!({"k": 2}))
            })
        });
        let Reply::Json(s1, v1) = t1.join().unwrap() else {
            panic!("json");
        };
        let Reply::Json(s2, v2) = t2.join().unwrap() else {
            panic!("json");
        };
        assert_eq!((s1, v1["k"].as_i64()), (200, Some(1)));
        assert_eq!((s2, v2["k"].as_i64()), (200, Some(2)));

        // 2. Evicts oldest entry when exceeding max (max == 2, inserting k3 evicts one older key).
        let _ = replays.run("c1", "/p3", "k3", || Reply::Json(200, json!({"k": 3})));
        let calls = AtomicUsize::new(0);
        // k3 is still cached.
        let _ = replays.run("c1", "/p3", "k3", || {
            calls.fetch_add(1, Ordering::SeqCst);
            Reply::Json(200, json!({"k": 99}))
        });
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 3. 5xx, 404, and 409 are never cached so retries execute again.
        for code in [404u16, 409, 500] {
            let n = AtomicUsize::new(0);
            let k = format!("err-{code}");
            for _ in 0..2 {
                let _ = replays.run("c1", "/err", &k, || {
                    n.fetch_add(1, Ordering::SeqCst);
                    Reply::Json(code, json!({"error": "retry"}))
                });
            }
            assert_eq!(n.load(Ordering::SeqCst), 2, "status {code} must not cache");
        }
    }

    #[test]
    fn log_endpoint_honors_and_clamps_limit_query_param() {
        let h = tempfile::tempdir().unwrap();
        let proj = h.path().join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = estado_core::project::init(&proj).unwrap();
        estado_core::registry::add(h.path(), &proj).unwrap();
        let pid = project_id(&proj);
        std::fs::write(
            proj.join(".estado/log"),
            "# estado log v1\n\
2026-12-10T10:00:00Z NEW_TASK 1 \"A\"\n\
2026-12-10T10:01:00Z NEW_TASK 2 \"B\"\n\
2026-12-10T10:02:00Z NEW_TASK 3 \"C\"\n",
        )
        .unwrap();

        let replays = Replays::default();
        let get = |query: Vec<(String, String)>| {
            let req = Request {
                method: "GET".into(),
                path: format!("/v1/projects/{pid}/log"),
                query,
                token: None,
                idempotency_key: None,
                len: 0,
                body: Vec::new(),
            };
            route(h.path(), &req, &Who::Local, &replays)
        };

        let Reply::Json(status, body) = get(vec![
            ("from".into(), "1".into()),
            ("limit".into(), "2".into()),
        ]) else {
            panic!("json");
        };
        assert_eq!(status, 200);
        assert_eq!(body["lines"].as_array().unwrap().len(), 2);
        assert_eq!(body["next"], 3);
        assert_eq!(body["more"], true);

        // limit=0 clamps to 1.
        let Reply::Json(status, body) = get(vec![("limit".into(), "0".into())]) else {
            panic!("json");
        };
        assert_eq!(status, 200);
        assert_eq!(body["lines"].as_array().unwrap().len(), 1);
        assert_eq!(body["more"], true);

        // Invalid limit returns 400.
        let Reply::Json(bad_status, _) = get(vec![("limit".into(), "abc".into())]) else {
            panic!("json");
        };
        assert_eq!(bad_status, 400);
    }

    #[test]
    fn question_reply_returns_400_for_validation_errors_and_409_for_state_conflicts() {
        let h = tempfile::tempdir().unwrap();
        let proj = h.path().join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = estado_core::project::init(&proj).unwrap();
        estado_core::registry::add(h.path(), &proj).unwrap();
        let pid = project_id(&proj);
        std::fs::write(
            proj.join(".estado/log"),
            "# estado log v1\n\
2026-12-10T10:00:00Z OPEN_QUESTION Q1 \"no pick or options?\"\n\
2026-12-10T10:01:00Z OPEN_QUESTION Q2 \"pick an option?\"\n\
2026-12-10T10:01:01Z QUESTION_OPTION Q2 \"one\"\n\
2026-12-10T10:02:00Z OPEN_QUESTION Q3 \"done?\"\n\
2026-12-10T10:02:01Z QUESTION_ANSWERED Q3 \"yes\"\n",
        )
        .unwrap();

        let replays = Replays::default();
        let post = |q: &str, body: Value| {
            let raw = body.to_string().into_bytes();
            let req = Request {
                method: "POST".into(),
                path: format!("/v1/projects/{pid}/questions/{q}/reply"),
                query: Vec::new(),
                token: None,
                idempotency_key: None,
                len: raw.len(),
                body: raw,
            };
            route(h.path(), &req, &Who::Local, &replays)
        };

        // Validation errors -> 400.
        for (q, body) in [
            ("Q1", json!({"how": "accept"})),
            ("Q1", json!({"how": "option", "n": 1})),
            ("Q2", json!({"how": "option", "n": 5})),
            ("Q1", json!({"how": "text", "text": "x".repeat(17 * 1024)})),
        ] {
            let Reply::Json(code, res) = post(q, body) else {
                panic!("json");
            };
            assert_eq!(code, 400, "{q}: {res}");
        }

        // State conflict (already answered) -> 409.
        let Reply::Json(code, res) = post("Q3", json!({"how": "ask"})) else {
            panic!("json");
        };
        assert_eq!(code, 409, "{res}");
    }
}
