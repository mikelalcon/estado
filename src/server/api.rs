//! The `/v1` API: routes, the token check, and the JSON each endpoint returns.

use super::creds::{self, Who};
use super::http::Request;
use crate::presence::Presence;
use serde_json::{Value, json};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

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
    crate::registry::list(home)
        .into_iter()
        .find(|r| project_id(r) == id)
}

/// The method a path shape takes, or `None` for an unknown path.
fn method_for(parts: &[&str]) -> Option<&'static str> {
    match parts {
        ["v1", "projects"] | ["v1", "events"] => Some("GET"),
        ["v1", "projects", _, "log" | "view"] => Some("GET"),
        ["v1", "projects", _, "messages"] => Some("POST"),
        ["v1", "projects", _, "questions", _, "reply"] => Some("POST"),
        _ => None,
    }
}

/// Answer a request from `who` (already authenticated).
pub fn route(home: &Path, req: &Request, who: &Who) -> Reply {
    let _ = who;
    let parts: Vec<&str> = req.path.split('/').filter(|p| !p.is_empty()).collect();
    match method_for(&parts) {
        None => return error(404, format!("no such endpoint: {}", req.path)),
        Some(m) if m != req.method => return error(405, format!("{} takes {m}", req.path)),
        Some(_) => {}
    }
    match parts.as_slice() {
        ["v1", "projects"] => Reply::Json(200, projects(home)),
        ["v1", "events"] => Reply::Events,
        ["v1", "projects", id, rest @ ..] => match find(home, id) {
            None => error(404, format!("no such project: {id}")),
            Some(root) => project_route(&root, id, rest, req, who),
        },
        _ => error(404, format!("no such endpoint: {}", req.path)),
    }
}

fn missing(root: &Path, e: std::io::Error) -> Reply {
    error(
        404,
        format!("cannot read {}'s log: {e}", crate::project::name(root)),
    )
}

fn project_route(root: &Path, id: &str, rest: &[&str], req: &Request, who: &Who) -> Reply {
    let _ = who;
    let log = || std::fs::read(root.join(crate::project::DIR).join("log"));
    match rest {
        ["log"] => {
            let from = match req.param("from").map(str::parse::<usize>) {
                None => 0,
                Some(Ok(n)) => n,
                Some(Err(_)) => return error(400, "from must be a line number"),
            };
            match log() {
                Ok(b) => Reply::Json(200, super::view::log_from(&b, from, super::view::MAX_LINES)),
                Err(e) => missing(root, e),
            }
        }
        ["view"] => match super::view::view_of(root, id) {
            Ok(v) => Reply::Json(200, v),
            Err(e) => missing(root, e),
        },
        _ => error(404, format!("no such endpoint: {}", req.path)),
    }
}

/// Check the token, then route. Tokens are read from disk each time: a revoke counts at once.
pub fn handle(home: &Path, req: &Request) -> (Option<Who>, Reply) {
    let Some(who) = req.token.as_deref().and_then(|t| creds::who(home, t)) else {
        return (
            None,
            error(
                401,
                "no or unknown token: pair this device with `estado serve pair NAME`",
            ),
        );
    };
    let r = route(home, req, &who);
    (Some(who), r)
}

/// `GET /v1/projects`: every registered project, open questions first (as the all-projects
/// screen sorts them).
pub fn projects(home: &Path) -> Value {
    let mut rows: Vec<_> = crate::registry::list(home)
        .iter()
        .map(|r| crate::tui::all::summarize(r))
        .collect();
    crate::tui::all::sort(&mut rows);
    let list: Vec<Value> = rows
        .iter()
        .map(|s| {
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
                "presence": s.presence.map(presence_word),
                "last": s.last.map(|t| t.to_string()),
                "missing": s.missing,
            })
        })
        .collect();
    json!({ "projects": list })
}
