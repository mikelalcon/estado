//! Interactive TUI actions & RAM-only RFC 8628 human browser step-up (#140).
//!
//! Security guarantee: human step-up (`est_u_`) tokens live strictly in process RAM
//! inside the TUI engine for the lifetime of the `estado tui` process and are NEVER
//! written to disk.

use super::state::CreatedEntity;
use crate::session::{
    CliError, CliResult, hostname_hint, new_idempotency_key, try_open_browser, url_encode_query,
};
use estado_client::v2::{V2Client, V2ClientError};
use estado_core::domain::{EntityKind, TaskStatus};
use serde_json::json;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Interactive mutation dispatched from the TUI UI to the background engine.
#[derive(Clone, Debug)]
pub enum TuiAction {
    PostThreadMessage {
        thread_id: String,
        body: String,
    },
    PostEntityMessage {
        entity_kind: EntityKind,
        entity_id: String,
        body: String,
    },
    CreateTask {
        title: String,
        priority: u8,
    },
    TransitionTask {
        task_id: String,
        status: TaskStatus,
        reason: Option<String>,
    },
    CompleteTask {
        task_id: String,
        msg: Option<String>,
    },
    AnswerQuestion {
        question_id: String,
        code: String,
        summary: String,
    },
    AckInboxItem {
        item_id: String,
    },
    SetProjectPaused {
        paused: bool,
        reason: Option<String>,
    },
    /// `POST /v1/projects/{pid}/rooms` with `{slug, name}` (web `createRoom`, #164).
    CreateRoom {
        name: String,
        slug: String,
    },
    /// `POST /v1/projects/{pid}/rooms/{room_id}/threads` with `{title}` (#164).
    CreateThread {
        room_id: String,
        title: String,
    },
}

/// What a successful action reports back: a status line, plus the id of anything it created
/// so the UI can select it once the next snapshot has it (#164).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionOutcome {
    pub message: String,
    pub created: Option<CreatedEntity>,
}

impl From<String> for ActionOutcome {
    fn from(message: String) -> Self {
        Self {
            message,
            created: None,
        }
    }
}

impl From<&str> for ActionOutcome {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

/// Identity of an action, echoed on its result events so the UI can match a result to the
/// draft that sent it (#158). Derived from the action's content, so it survives the engine's
/// step-up and 401 replays unchanged; identical sends share it, which is why the UI refuses a
/// second identical send while the first is pending.
pub type ActionId = u64;

impl TuiAction {
    pub fn id(&self) -> ActionId {
        let mut hasher = DefaultHasher::new();
        format!("{self:?}").hash(&mut hasher);
        hasher.finish()
    }

    /// True when the server enforces human-only RBAC (`est_u_` required).
    pub fn requires_human_step_up(&self) -> bool {
        matches!(
            self,
            Self::AnswerQuestion { .. } | Self::SetProjectPaused { .. }
        )
    }

    pub fn human_action_hint(&self) -> String {
        match self {
            Self::AnswerQuestion { code, .. } => format!("answer {code}"),
            Self::SetProjectPaused { paused: true, .. } => "pause project".into(),
            Self::SetProjectPaused { paused: false, .. } => "unpause project".into(),
            Self::PostThreadMessage { .. } | Self::PostEntityMessage { .. } => {
                "chat as human".into()
            }
            Self::CreateTask { .. } => "create task".into(),
            Self::TransitionTask { .. } => "update task".into(),
            Self::CompleteTask { .. } => "complete task".into(),
            Self::AckInboxItem { .. } => "ack inbox item".into(),
            Self::CreateRoom { .. } => "create room".into(),
            Self::CreateThread { .. } => "create thread".into(),
        }
    }
}

/// Execute a TUI mutation over HTTP using the chosen bearer token (preferring RAM-only
/// `est_u_` human session when active, falling back to project/agent token for non-human-only
/// actions where permitted).
pub fn execute_action(
    client: &V2Client,
    project_id: &str,
    token: &str,
    action: &TuiAction,
) -> CliResult<ActionOutcome> {
    let idem = new_idempotency_key();
    match action {
        TuiAction::PostThreadMessage { thread_id, body } => {
            client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/threads/{thread_id}/messages"),
                Some(token),
                Some(&json!({ "body": body })),
                Some(&idem),
            )?;
            Ok("Message sent".into())
        }
        TuiAction::PostEntityMessage {
            entity_kind,
            entity_id,
            body,
        } => {
            let (_, thr) = client.request_json(
                "POST",
                &format!(
                    "/v1/projects/{project_id}/entities/{}/{entity_id}/thread",
                    entity_kind.as_str()
                ),
                Some(token),
                None,
                None,
            )?;
            let tid = thr["id"]
                .as_str()
                .ok_or_else(|| CliError::msg("entity thread response missing id"))?;
            client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/threads/{tid}/messages"),
                Some(token),
                Some(&json!({ "body": body })),
                Some(&idem),
            )?;
            Ok("Reply posted".into())
        }
        TuiAction::CreateTask { title, priority } => {
            let (_, task) = client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/tasks"),
                Some(token),
                Some(&json!({
                    "title": title,
                    "priority": priority,
                    "size": "M",
                    "description": "",
                })),
                Some(&idem),
            )?;
            let code = task["code"].as_str().unwrap_or("?");
            Ok(format!("Created task #{code}").into())
        }
        TuiAction::TransitionTask {
            task_id,
            status,
            reason,
        } => {
            let mut payload = json!({ "status": status.as_str() });
            if let Some(r) = reason {
                payload["reason"] = json!(r);
            }
            let (_, task) = client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/tasks/{task_id}/transition"),
                Some(token),
                Some(&payload),
                Some(&idem),
            )?;
            let code = task["code"].as_str().unwrap_or("?");
            Ok(format!("Task #{code} -> {}", status.as_str()).into())
        }
        TuiAction::CompleteTask { task_id, msg } => {
            let mut payload = json!({ "force": false });
            if let Some(m) = msg {
                payload["msg"] = json!(m);
            }
            let (_, task) = client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/tasks/{task_id}/done"),
                Some(token),
                Some(&payload),
                Some(&idem),
            )?;
            let code = task["code"].as_str().unwrap_or("?");
            Ok(format!("Task #{code} marked DONE").into())
        }
        TuiAction::AnswerQuestion {
            question_id,
            code,
            summary,
        } => {
            client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/questions/{question_id}/answer"),
                Some(token),
                Some(&json!({ "summary": summary })),
                Some(&idem),
            )?;
            Ok(format!("Answered {code}").into())
        }
        TuiAction::AckInboxItem { item_id } => {
            client.request_json(
                "POST",
                &format!("/v1/inbox/{item_id}/ack"),
                Some(token),
                None,
                None,
            )?;
            Ok("Inbox item acked".into())
        }
        TuiAction::SetProjectPaused { paused, reason } => {
            client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/pause"),
                Some(token),
                Some(&json!({ "paused": paused, "reason": reason })),
                Some(&idem),
            )?;
            Ok(if *paused {
                "Project paused".into()
            } else {
                "Project resumed".into()
            })
        }
        // No Idempotency-Key on creates: the server doesn't dedupe these routes, so a client
        // retry after a lost response would create a duplicate room / thread.
        TuiAction::CreateRoom { name, slug } => {
            let (_, room) = client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/rooms"),
                Some(token),
                Some(&json!({ "slug": slug, "name": name })),
                None,
            )?;
            let room_id = room["id"]
                .as_str()
                .ok_or_else(|| CliError::msg("create room response missing id"))?
                .to_string();
            let shown = room["slug"].as_str().unwrap_or(slug);
            Ok(ActionOutcome {
                message: format!("Created room #{shown}"),
                created: Some(CreatedEntity::Room {
                    project_id: project_id.to_string(),
                    room_id,
                }),
            })
        }
        TuiAction::CreateThread { room_id, title } => {
            let (_, thread) = client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/rooms/{room_id}/threads"),
                Some(token),
                Some(&json!({ "title": title })),
                None,
            )?;
            let thread_id = thread["id"]
                .as_str()
                .ok_or_else(|| CliError::msg("create thread response missing id"))?
                .to_string();
            Ok(ActionOutcome {
                message: format!("Started thread \"{title}\": type the first message"),
                created: Some(CreatedEntity::Thread {
                    project_id: project_id.to_string(),
                    room_id: room_id.clone(),
                    thread_id,
                }),
            })
        }
    }
}

/// Started RFC 8628 human step-up session waiting for 1-click browser approval.
pub struct StartedHumanStepUp {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval_secs: u64,
    pub expires_in_secs: u64,
}

/// Start RFC 8628 `human_step_up` device authorization and open the browser (non-blocking).
pub fn begin_human_step_up(client: &V2Client, action_hint: &str) -> CliResult<StartedHumanStepUp> {
    let (_, start) = client.request_json(
        "POST",
        "/v1/auth/device/start",
        None,
        Some(&json!({
            "grant_kind": "human_step_up",
            "client_name": format!("estado-tui@{}", hostname_hint()),
            "action_hint": action_hint,
        })),
        None,
    )?;

    let device_code = start["device_code"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /auth/device/start missing device_code"))?
        .to_string();
    let user_code = start["user_code"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /auth/device/start missing user_code"))?
        .to_string();
    let base_uri = start["verification_uri"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| format!("{}/device", client.canonical_url()));
    let verification_uri = format!("{base_uri}?code={}", url_encode_query(&user_code));
    let interval_secs = start["interval"].as_u64().unwrap_or(2).clamp(1, 15);
    let expires_in_secs = start["expires_in"].as_u64().unwrap_or(600);

    try_open_browser(&verification_uri);

    Ok(StartedHumanStepUp {
        device_code,
        user_code,
        verification_uri,
        interval_secs,
        expires_in_secs,
    })
}

/// Poll RFC 8628 `human_step_up` until approved, denied, expired, or cancelled.
/// Returns `(ephemeral_est_u_token, handle)` strictly in RAM — NEVER written to disk.
pub fn poll_human_step_up_cancellable(
    client: &V2Client,
    started: &StartedHumanStepUp,
    cancel: &Arc<AtomicBool>,
) -> CliResult<(String, String)> {
    let poll_sleep = Duration::from_secs(started.interval_secs.max(1));
    let deadline = Instant::now() + Duration::from_secs(started.expires_in_secs.max(10));

    while !cancel.load(Ordering::Relaxed) {
        if Instant::now() >= deadline {
            return Err(CliError::msg("Human step-up timed out"));
        }
        match client.request_json(
            "POST",
            "/v1/auth/device/poll",
            None,
            Some(&json!({ "device_code": started.device_code })),
            None,
        ) {
            Ok((200, val)) => {
                let token = val["token"]
                    .as_str()
                    .ok_or_else(|| CliError::msg("server /auth/device/poll missing token"))?
                    .to_string();
                let handle = val
                    .pointer("/principal/handle")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or_else(|| {
                        client
                            .request_json("GET", "/v1/auth/me", Some(&token), None, None)
                            .ok()
                            .and_then(|(_, me)| {
                                me.pointer("/principal/handle")
                                    .and_then(|v| v.as_str())
                                    .map(String::from)
                            })
                    })
                    .unwrap_or_else(|| "human".to_string());
                return Ok((token, handle));
            }
            Ok((202, _)) => {
                // Sleep in short slices so Esc cancellation is instant.
                let slice_end = Instant::now() + poll_sleep;
                while Instant::now() < slice_end && !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
            Err(V2ClientError::AuthRejected { status: 403, .. }) => {
                return Err(CliError::msg("Human step-up denied in browser"));
            }
            Err(V2ClientError::HttpStatus { status: 410, .. }) => {
                return Err(CliError::msg("Human step-up code expired"));
            }
            Err(V2ClientError::Transport(_)) => {
                std::thread::sleep(Duration::from_millis(500));
            }
            Err(e) => return Err(e.into()),
            Ok((status, _)) => {
                return Err(CliError::msg(format!(
                    "unexpected poll status HTTP {status}"
                )));
            }
        }
    }
    Err(CliError::msg("Human step-up cancelled"))
}

#[cfg(test)]
mod tests {
    use super::{ActionOutcome, TuiAction, execute_action};
    use crate::tui::state::CreatedEntity;
    use estado_client::v2::V2Client;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    /// Serve one HTTP request on an ephemeral loopback port with a canned JSON reply and hand
    /// back the raw request. Never touches a real Estado server.
    fn serve_once(status: &'static str, body: &'static str) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let body_start = loop {
                let n = sock.read(&mut tmp).expect("read");
                assert!(n > 0, "client closed before sending headers");
                buf.extend_from_slice(&tmp[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..body_start]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while buf.len() < body_start + len {
                let n = sock.read(&mut tmp).expect("read body");
                assert!(n > 0, "client closed mid-body");
                buf.extend_from_slice(&tmp[..n]);
            }
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).expect("write");
            sock.flush().expect("flush");
            String::from_utf8_lossy(&buf).into_owned()
        });
        (url, server)
    }

    fn run(
        action: &TuiAction,
        status: &'static str,
        reply: &'static str,
    ) -> (ActionOutcome, String) {
        let (url, server) = serve_once(status, reply);
        let client = V2Client::new(&url, None, true).expect("client");
        let out = execute_action(&client, "prj_1", "est_e_placeholder", action).expect("action");
        (out, server.join().expect("server thread"))
    }

    /// #164: same endpoint and payload as the web client's `createRoomThread`.
    #[test]
    fn create_thread_posts_the_title_to_the_room_and_returns_the_new_thread() {
        let (out, req) = run(
            &TuiAction::CreateThread {
                room_id: "rm_general".into(),
                title: "Kickoff".into(),
            },
            "201 Created",
            r#"{"id":"thr_new","room_id":"rm_general","title":"Kickoff"}"#,
        );
        assert!(
            req.starts_with("POST /v1/projects/prj_1/rooms/rm_general/threads HTTP/1.1\r\n"),
            "{req}"
        );
        assert!(req.ends_with(r#"{"title":"Kickoff"}"#), "{req}");
        assert_eq!(
            out.created,
            Some(CreatedEntity::Thread {
                project_id: "prj_1".into(),
                room_id: "rm_general".into(),
                thread_id: "thr_new".into(),
            })
        );
        assert!(out.message.contains("Kickoff"), "{}", out.message);
    }

    /// #164: same endpoint and payload as the web client's `createRoom` (slug + name).
    #[test]
    fn create_room_posts_slug_and_name_and_returns_the_new_room() {
        let (out, req) = run(
            &TuiAction::CreateRoom {
                name: "Release Planning".into(),
                slug: "release-planning".into(),
            },
            "201 Created",
            r#"{"id":"rm_new","slug":"release-planning","name":"Release Planning"}"#,
        );
        assert!(
            req.starts_with("POST /v1/projects/prj_1/rooms HTTP/1.1\r\n"),
            "{req}"
        );
        let body: serde_json::Value =
            serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap_or_default()).expect("json");
        assert_eq!(
            body,
            serde_json::json!({ "slug": "release-planning", "name": "Release Planning" })
        );
        assert_eq!(
            out.created,
            Some(CreatedEntity::Room {
                project_id: "prj_1".into(),
                room_id: "rm_new".into(),
            })
        );
        assert!(out.message.contains("#release-planning"), "{}", out.message);
        assert!(
            !TuiAction::CreateRoom {
                name: "x".into(),
                slug: "x".into(),
            }
            .requires_human_step_up()
        );
    }
}
