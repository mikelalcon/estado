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
use estado_core::domain::{ApprovalVerdict, EntityKind, TaskStatus};
use estado_core::storage::TaskTransition;
use serde_json::json;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Interactive mutation dispatched from the TUI UI to the background engine.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// `POST /tasks` with the web's `createTask` fields (#162): body and epic or milestone.
    CreateTask {
        title: String,
        priority: u8,
        description: String,
        epic_id: Option<String>,
        milestone_id: Option<String>,
    },
    /// `PATCH /tasks/{id}`: title and body, plus priority when it changed (#162).
    UpdateTask {
        task_id: String,
        code: String,
        title: String,
        description: String,
        priority: Option<u8>,
    },
    /// `POST /tasks/{parent}/subtasks` (web `createSubtask`, #162).
    CreateSubtask {
        parent_id: String,
        title: String,
        priority: u8,
        description: String,
    },
    /// `DELETE /tasks/{id}`: soft delete (#162).
    DeleteTask {
        task_id: String,
        code: String,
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
    /// `DELETE /rooms/{id}` archives the room (web `archiveRoom`, #162).
    ArchiveRoom {
        room_id: String,
        slug: String,
    },
    /// `DELETE /threads/{id}` deletes the thread and its messages (web `deleteThread`, #162).
    DeleteThread {
        thread_id: String,
        title: String,
    },
    /// `PUT /threads/{id}/subscription` `{state: muted | subscribed}` for the caller (#162).
    SetThreadSubscription {
        thread_id: String,
        muted: bool,
    },
    /// Ack every listed inbox item, one request each, like the web's Ack All (#162).
    AckInboxItems {
        item_ids: Vec<String>,
        /// Category the items came from, for the status line.
        label: String,
    },
    /// `POST /questions/{id}/retire` `{reason}` (#162).
    RetireQuestion {
        question_id: String,
        code: String,
        reason: String,
    },
    /// Human sign-off on an approval gate (web `handleApproval`, #162): record the verdict on
    /// the entity, then ack the gate's inbox item.
    RecordApproval {
        entity_kind: EntityKind,
        entity_id: String,
        label: String,
        verdict: ApprovalVerdict,
        inbox_item_id: Option<String>,
    },
    /// `POST /decisions` (accepted), then supersede the old one when given (web
    /// `handleRecordDecision`, #162).
    CreateDecision {
        title: String,
        body: String,
        /// Id of the decision the new one replaces.
        supersedes: Option<String>,
    },
    /// `POST /agents/{principal}/leave` (web `leaveAgent`, #162). Human-only in the TUI.
    RemoveAgent {
        principal_id: String,
        handle: String,
    },
    /// `POST /artifacts/{id}/approve` (`#155`). Human-only sign-off (`est_u_` required).
    ApproveArtifact {
        artifact_id: String,
        code: String,
        verdict: ApprovalVerdict,
        note: Option<String>,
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

    /// True when the server enforces human-only RBAC (`est_u_` required). Approval sign-off is
    /// human-only on the server; removing an agent is kept human-only by the TUI (#162).
    pub fn requires_human_step_up(&self) -> bool {
        matches!(
            self,
            Self::AnswerQuestion { .. }
                | Self::SetProjectPaused { .. }
                | Self::RecordApproval { .. }
                | Self::RemoveAgent { .. }
                | Self::ApproveArtifact { .. }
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
            Self::UpdateTask { code, .. } => format!("edit task #{code}"),
            Self::CreateSubtask { .. } => "create subtask".into(),
            Self::DeleteTask { code, .. } => format!("delete task #{code}"),
            Self::TransitionTask { .. } => "update task".into(),
            Self::CompleteTask { .. } => "complete task".into(),
            Self::AckInboxItem { .. } | Self::AckInboxItems { .. } => "ack inbox items".into(),
            Self::CreateRoom { .. } => "create room".into(),
            Self::CreateThread { .. } => "create thread".into(),
            Self::ArchiveRoom { slug, .. } => format!("archive room #{slug}"),
            Self::DeleteThread { .. } => "delete thread".into(),
            Self::SetThreadSubscription { muted: true, .. } => "mute thread".into(),
            Self::SetThreadSubscription { muted: false, .. } => "unmute thread".into(),
            Self::RetireQuestion { code, .. } => format!("retire {code}"),
            Self::RecordApproval { verdict, label, .. } => {
                format!("{} {label}", verdict_verb(*verdict))
            }
            Self::CreateDecision { .. } => "record decision".into(),
            Self::RemoveAgent { handle, .. } => format!("remove @{handle}"),
            Self::ApproveArtifact { code, verdict, .. } => {
                format!("{} {code}", verdict_verb(*verdict))
            }
        }
    }
}

/// How a verdict reads in prompts and status lines.
pub fn verdict_verb(verdict: ApprovalVerdict) -> &'static str {
    match verdict {
        ApprovalVerdict::Approved => "approve",
        ApprovalVerdict::ChangesRequested => "request changes on",
        ApprovalVerdict::Rejected => "reject",
        ApprovalVerdict::Pending => "mark pending",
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
        TuiAction::CreateTask {
            title,
            priority,
            description,
            epic_id,
            milestone_id,
        } => {
            let mut payload = json!({
                "title": title,
                "priority": priority,
                "size": "M",
                "description": description,
            });
            if let Some(epic) = epic_id {
                payload["epic_id"] = json!(epic);
            }
            if let Some(ms) = milestone_id {
                payload["milestone_id"] = json!(ms);
            }
            let (_, task) = client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/tasks"),
                Some(token),
                Some(&payload),
                Some(&idem),
            )?;
            let code = task["code"].as_str().unwrap_or("?");
            Ok(format!("Created task #{code}").into())
        }
        TuiAction::UpdateTask {
            task_id,
            code,
            title,
            description,
            priority,
        } => {
            let mut payload = json!({ "title": title, "description": description });
            if let Some(p) = priority {
                payload["priority"] = json!(p);
            }
            client.request_json(
                "PATCH",
                &format!("/v1/projects/{project_id}/tasks/{task_id}"),
                Some(token),
                Some(&payload),
                Some(&idem),
            )?;
            Ok(format!("Saved task #{code}").into())
        }
        // Size S like the web's subtask form.
        TuiAction::CreateSubtask {
            parent_id,
            title,
            priority,
            description,
        } => {
            let (_, task) = client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/tasks/{parent_id}/subtasks"),
                Some(token),
                Some(&json!({
                    "title": title,
                    "priority": priority,
                    "size": "S",
                    "description": description,
                })),
                Some(&idem),
            )?;
            let code = task["code"].as_str().unwrap_or("?");
            Ok(format!("Created subtask #{code}").into())
        }
        TuiAction::DeleteTask { task_id, code } => {
            client.request_json(
                "DELETE",
                &format!("/v1/projects/{project_id}/tasks/{task_id}"),
                Some(token),
                None,
                Some(&idem),
            )?;
            Ok(format!("Deleted task #{code}").into())
        }
        TuiAction::TransitionTask {
            task_id,
            status,
            reason,
        } => {
            let payload = json!({ "transition": task_transition(*status, reason.clone())? });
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
                &format!("/v1/projects/{project_id}/tasks/{task_id}/complete"),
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
        TuiAction::ArchiveRoom { room_id, slug } => {
            client.request_json(
                "DELETE",
                &format!("/v1/projects/{project_id}/rooms/{room_id}"),
                Some(token),
                None,
                Some(&idem),
            )?;
            Ok(format!("Archived room #{slug}").into())
        }
        TuiAction::DeleteThread { thread_id, title } => {
            client.request_json(
                "DELETE",
                &format!("/v1/projects/{project_id}/threads/{thread_id}"),
                Some(token),
                None,
                Some(&idem),
            )?;
            Ok(format!("Deleted thread \"{title}\"").into())
        }
        TuiAction::SetThreadSubscription { thread_id, muted } => {
            let state = if *muted { "muted" } else { "subscribed" };
            client.request_json(
                "PUT",
                &format!("/v1/projects/{project_id}/threads/{thread_id}/subscription"),
                Some(token),
                Some(&json!({ "state": state })),
                Some(&idem),
            )?;
            Ok(if *muted {
                "Thread muted: no more notifications from it"
            } else {
                "Thread unmuted"
            }
            .into())
        }
        TuiAction::AckInboxItems { item_ids, label } => {
            for item_id in item_ids {
                client.request_json(
                    "POST",
                    &format!("/v1/inbox/{item_id}/ack"),
                    Some(token),
                    None,
                    None,
                )?;
            }
            Ok(format!("Acknowledged {} {label} item(s)", item_ids.len()).into())
        }
        TuiAction::RetireQuestion {
            question_id,
            code,
            reason,
        } => {
            client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/questions/{question_id}/retire"),
                Some(token),
                Some(&json!({ "reason": reason })),
                Some(&idem),
            )?;
            Ok(format!("Retired {code}").into())
        }
        TuiAction::RecordApproval {
            entity_kind,
            entity_id,
            label,
            verdict,
            inbox_item_id,
        } => {
            client.request_json(
                "POST",
                &format!(
                    "/v1/projects/{project_id}/entities/{}/{entity_id}/approvals",
                    entity_kind.as_str()
                ),
                Some(token),
                Some(&json!({ "verdict": verdict.as_str() })),
                Some(&idem),
            )?;
            if let Some(item_id) = inbox_item_id {
                client.request_json(
                    "POST",
                    &format!("/v1/inbox/{item_id}/ack"),
                    Some(token),
                    None,
                    None,
                )?;
            }
            let done = match verdict {
                ApprovalVerdict::Approved => "Approved",
                ApprovalVerdict::ChangesRequested => "Requested changes on",
                ApprovalVerdict::Rejected => "Rejected",
                ApprovalVerdict::Pending => "Marked pending",
            };
            Ok(format!("{done} {label}").into())
        }
        // No Idempotency-Key: like room creation, the server doesn't dedupe decision creates.
        TuiAction::CreateDecision {
            title,
            body,
            supersedes,
        } => {
            let (_, created) = client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/decisions"),
                Some(token),
                Some(&json!({ "title": title, "body": body, "status": "accepted" })),
                None,
            )?;
            let new_id = created["id"]
                .as_str()
                .ok_or_else(|| CliError::msg("create decision response missing id"))?;
            let code = created["num"]
                .as_u64()
                .map_or_else(|| "decision".to_string(), |n| format!("D{n}"));
            if let Some(old) = supersedes {
                client.request_json(
                    "POST",
                    &format!("/v1/projects/{project_id}/decisions/{old}/supersede"),
                    Some(token),
                    Some(&json!({ "new_decision_id": new_id })),
                    Some(&idem),
                )?;
                return Ok(format!("Recorded {code}; the old decision is superseded").into());
            }
            Ok(format!("Recorded {code}").into())
        }
        TuiAction::RemoveAgent {
            principal_id,
            handle,
        } => {
            client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/agents/{principal_id}/leave"),
                Some(token),
                None,
                Some(&idem),
            )?;
            Ok(format!("Removed @{handle} from the project").into())
        }
        TuiAction::ApproveArtifact {
            artifact_id,
            code,
            verdict,
            note,
        } => {
            client.request_json(
                "POST",
                &format!("/v1/projects/{project_id}/artifacts/{artifact_id}/approve"),
                Some(token),
                Some(&json!({
                    "verdict": verdict.as_str(),
                    "note": note,
                })),
                Some(&idem),
            )?;
            let done = match verdict {
                ApprovalVerdict::Approved => "Approved",
                ApprovalVerdict::ChangesRequested => "Requested changes on",
                ApprovalVerdict::Rejected => "Rejected",
                ApprovalVerdict::Pending => "Marked pending",
            };
            Ok(format!("{done} {code}").into())
        }
    }
}

/// The server's `/transition` body for moving a task to `status` (#162): it takes a
/// [`TaskTransition`], as the CLI sends it. Done has its own `/complete` route.
fn task_transition(status: TaskStatus, reason: Option<String>) -> CliResult<TaskTransition> {
    let reason_or = |fallback: &str| reason.clone().unwrap_or_else(|| fallback.to_string());
    Ok(match status {
        TaskStatus::InProgress => TaskTransition::Start,
        TaskStatus::Stalled => TaskTransition::Stall {
            reason: reason_or("stalled"),
            question_id: None,
            stall_kind: None,
        },
        TaskStatus::Cancelled => TaskTransition::Cancel {
            reason: reason_or("cancelled"),
        },
        TaskStatus::Failed => TaskTransition::Fail {
            reason: reason_or("failed"),
        },
        TaskStatus::InReview => TaskTransition::EnterReview { msg: reason },
        TaskStatus::Defined => TaskTransition::Reopen,
        TaskStatus::Done => {
            return Err(CliError::msg("use CompleteTask to mark a task done"));
        }
    })
}

/// Started RFC 8628 human step-up session waiting for 1-click browser approval.
pub struct StartedHumanStepUp {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval_secs: u64,
    pub expires_in_secs: u64,
}

/// Start RFC 8628 `human_tui_session` (8h sliding / 24h max, RAM-only) device authorization
/// and open the browser (non-blocking). Falls back to legacy `human_step_up` (5m) on older servers.
pub fn begin_human_step_up(client: &V2Client, action_hint: &str) -> CliResult<StartedHumanStepUp> {
    let started = start_human_step_up_request(client, action_hint)?;
    try_open_browser(&started.verification_uri);
    Ok(started)
}

fn start_human_step_up_request(
    client: &V2Client,
    action_hint: &str,
) -> CliResult<StartedHumanStepUp> {
    let client_name = format!("estado-tui@{}", hostname_hint());
    let start = match client.request_json(
        "POST",
        "/v1/auth/device/start",
        None,
        Some(&json!({
            "grant_kind": "human_tui_session",
            "client_name": client_name,
            "action_hint": action_hint,
        })),
        None,
    ) {
        Ok((_, start)) => start,
        Err(estado_client::v2::V2ClientError::HttpStatus {
            status: 400,
            message,
            ..
        }) if message.contains("grant_kind") => {
            let (_, start) = client.request_json(
                "POST",
                "/v1/auth/device/start",
                None,
                Some(&json!({
                    "grant_kind": "human_step_up",
                    "client_name": client_name,
                    "action_hint": action_hint,
                })),
                None,
            )?;
            start
        }
        Err(err) => return Err(err.into()),
    };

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
    use estado_core::domain::{ApprovalVerdict, EntityKind, TaskStatus};
    use serde_json::json;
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

    /// Serve `replies.len()` requests in order (each on its own connection, as the client
    /// closes after every reply) and hand back the raw requests.
    fn serve_seq(replies: Vec<(&'static str, &'static str)>) -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let server = thread::spawn(move || {
            replies
                .into_iter()
                .map(|(status, body)| {
                    let (mut sock, _) = listener.accept().expect("accept");
                    let req = read_request(&mut sock);
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    sock.write_all(resp.as_bytes()).expect("write");
                    sock.flush().expect("flush");
                    req
                })
                .collect()
        });
        (url, server)
    }

    fn read_request(sock: &mut std::net::TcpStream) -> String {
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
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn run_seq(
        action: &TuiAction,
        replies: Vec<(&'static str, &'static str)>,
    ) -> (ActionOutcome, Vec<String>) {
        let (url, server) = serve_seq(replies);
        let client = V2Client::new(&url, None, true).expect("client");
        let out = execute_action(&client, "prj_1", "est_e_placeholder", action).expect("action");
        (out, server.join().expect("server thread"))
    }

    fn request_line(req: &str) -> &str {
        req.lines().next().unwrap_or_default()
    }

    fn body_json(req: &str) -> serde_json::Value {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        if body.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(body).expect("json body")
        }
    }

    const TASK_REPLY: &str = r#"{"id":"tsk_9","code":"9"}"#;

    /// #162: the server completes tasks at `/complete` (the web's `completeTask`); `/done`
    /// doesn't exist, so `d` used to fail.
    #[test]
    fn complete_task_posts_to_the_complete_route() {
        let (out, reqs) = run_seq(
            &TuiAction::CompleteTask {
                task_id: "tsk_9".into(),
                msg: None,
            },
            vec![("200 OK", TASK_REPLY)],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "POST /v1/projects/prj_1/tasks/tsk_9/complete HTTP/1.1"
        );
        assert_eq!(body_json(&reqs[0]), json!({ "force": false }));
        assert!(out.message.contains("#9"), "{}", out.message);
    }

    /// #162: `/transition` takes `{"transition": TaskTransition}` (as the CLI sends it), not a
    /// bare status.
    #[test]
    fn transition_task_sends_the_servers_transition_shape() {
        let cases = [
            (
                TaskStatus::InProgress,
                None,
                json!({ "transition": "Start" }),
            ),
            (
                TaskStatus::Stalled,
                Some("waiting on Q71"),
                json!({ "transition": { "Stall": {
                    "reason": "waiting on Q71", "question_id": null, "stall_kind": null
                } } }),
            ),
            (
                TaskStatus::Cancelled,
                Some("duplicate of #8"),
                json!({ "transition": { "Cancel": { "reason": "duplicate of #8" } } }),
            ),
        ];
        for (status, reason, want) in cases {
            let (_, reqs) = run_seq(
                &TuiAction::TransitionTask {
                    task_id: "tsk_9".into(),
                    status,
                    reason: reason.map(String::from),
                },
                vec![("200 OK", TASK_REPLY)],
            );
            assert_eq!(
                request_line(&reqs[0]),
                "POST /v1/projects/prj_1/tasks/tsk_9/transition HTTP/1.1"
            );
            assert_eq!(body_json(&reqs[0]), want, "{status:?}");
        }
    }

    /// #162: web `archiveRoom` / `deleteThread`: plain DELETEs answered with 204.
    #[test]
    fn archive_room_and_delete_thread_send_deletes() {
        let (out, reqs) = run_seq(
            &TuiAction::ArchiveRoom {
                room_id: "rm_random".into(),
                slug: "random".into(),
            },
            vec![("204 No Content", "")],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "DELETE /v1/projects/prj_1/rooms/rm_random HTTP/1.1"
        );
        assert!(out.message.contains("#random"), "{}", out.message);

        let (out, reqs) = run_seq(
            &TuiAction::DeleteThread {
                thread_id: "thr_old".into(),
                title: "old chatter".into(),
            },
            vec![("204 No Content", "")],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "DELETE /v1/projects/prj_1/threads/thr_old HTTP/1.1"
        );
        assert!(out.message.contains("old chatter"), "{}", out.message);
    }

    /// #162: web `updateThreadSubscription`: PUT `{state: "muted" | "subscribed"}`.
    #[test]
    fn thread_subscription_puts_muted_or_subscribed() {
        for (muted, state) in [(true, "muted"), (false, "subscribed")] {
            let (_, reqs) = run_seq(
                &TuiAction::SetThreadSubscription {
                    thread_id: "thr_planning".into(),
                    muted,
                },
                vec![("200 OK", r#"{"state":"muted"}"#)],
            );
            assert_eq!(
                request_line(&reqs[0]),
                "PUT /v1/projects/prj_1/threads/thr_planning/subscription HTTP/1.1"
            );
            assert_eq!(body_json(&reqs[0]), json!({ "state": state }));
        }
    }

    /// #162: Ack All acks each listed item, like the web (a tier-wide ack would also clear
    /// mentions filed in that tier).
    #[test]
    fn ack_inbox_items_acks_each_listed_item() {
        let ack = r#"{"acked":true}"#;
        let (out, reqs) = run_seq(
            &TuiAction::AckInboxItems {
                item_ids: vec!["ibx_1".into(), "ibx_2".into()],
                label: "Mentions".into(),
            },
            vec![("200 OK", ack), ("200 OK", ack)],
        );
        let lines: Vec<&str> = reqs.iter().map(|r| request_line(r)).collect();
        assert_eq!(
            lines,
            vec![
                "POST /v1/inbox/ibx_1/ack HTTP/1.1",
                "POST /v1/inbox/ibx_2/ack HTTP/1.1"
            ]
        );
        assert!(out.message.contains("2"), "{}", out.message);
    }

    #[test]
    fn retire_question_posts_the_reason() {
        let (out, reqs) = run_seq(
            &TuiAction::RetireQuestion {
                question_id: "qst_71".into(),
                code: "Q71".into(),
                reason: "superseded by Q72".into(),
            },
            vec![("200 OK", r#"{"id":"qst_71","state":"retired"}"#)],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "POST /v1/projects/prj_1/questions/qst_71/retire HTTP/1.1"
        );
        assert_eq!(
            body_json(&reqs[0]),
            json!({ "reason": "superseded by Q72" })
        );
        assert!(out.message.contains("Q71"), "{}", out.message);
    }

    /// #162: web `handleApproval`: record the verdict on the entity, then ack the gate item.
    /// Sign-off is human-only, so it always goes through step-up.
    #[test]
    fn record_approval_posts_the_verdict_then_acks_the_gate_item() {
        let action = TuiAction::RecordApproval {
            entity_kind: EntityKind::Task,
            entity_id: "tsk_9".into(),
            label: "#9".into(),
            verdict: ApprovalVerdict::Approved,
            inbox_item_id: Some("ibx_gate".into()),
        };
        assert!(action.requires_human_step_up());
        let (out, reqs) = run_seq(
            &action,
            vec![
                ("201 Created", r#"{"id":"apr_1"}"#),
                ("200 OK", r#"{"acked":true}"#),
            ],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "POST /v1/projects/prj_1/entities/task/tsk_9/approvals HTTP/1.1"
        );
        assert_eq!(body_json(&reqs[0]), json!({ "verdict": "approved" }));
        assert_eq!(
            request_line(&reqs[1]),
            "POST /v1/inbox/ibx_gate/ack HTTP/1.1"
        );
        assert!(out.message.contains("#9"), "{}", out.message);
    }

    /// #162: web `createTask` fields: body, epic or milestone.
    #[test]
    fn create_task_sends_body_and_epic() {
        let (out, reqs) = run_seq(
            &TuiAction::CreateTask {
                title: "Ship it".into(),
                priority: 1,
                description: "All of it".into(),
                epic_id: Some("epc_8".into()),
                milestone_id: None,
            },
            vec![("201 Created", TASK_REPLY)],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "POST /v1/projects/prj_1/tasks HTTP/1.1"
        );
        assert_eq!(
            body_json(&reqs[0]),
            json!({
                "title": "Ship it", "priority": 1, "size": "M",
                "description": "All of it", "epic_id": "epc_8"
            })
        );
        assert!(out.message.contains("#9"), "{}", out.message);
    }

    /// #162: web `updateTask` (PATCH title / description) and `createSubtask`.
    #[test]
    fn update_task_patches_and_create_subtask_posts_to_the_parent() {
        let (_, reqs) = run_seq(
            &TuiAction::UpdateTask {
                task_id: "tsk_9".into(),
                code: "9".into(),
                title: "Better title".into(),
                description: "New body".into(),
                priority: Some(0),
            },
            vec![("200 OK", TASK_REPLY)],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "PATCH /v1/projects/prj_1/tasks/tsk_9 HTTP/1.1"
        );
        assert_eq!(
            body_json(&reqs[0]),
            json!({ "title": "Better title", "description": "New body", "priority": 0 })
        );

        let (out, reqs) = run_seq(
            &TuiAction::CreateSubtask {
                parent_id: "tsk_9".into(),
                title: "Sub step".into(),
                priority: 2,
                description: String::new(),
            },
            vec![("201 Created", r#"{"id":"tsk_9.1","code":"9.1"}"#)],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "POST /v1/projects/prj_1/tasks/tsk_9/subtasks HTTP/1.1"
        );
        assert_eq!(
            body_json(&reqs[0]),
            json!({ "title": "Sub step", "priority": 2, "size": "S", "description": "" })
        );
        assert!(out.message.contains("#9.1"), "{}", out.message);
    }

    #[test]
    fn delete_task_soft_deletes_it() {
        let (out, reqs) = run_seq(
            &TuiAction::DeleteTask {
                task_id: "tsk_9".into(),
                code: "9".into(),
            },
            vec![("200 OK", r#"{"deleted":true}"#)],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "DELETE /v1/projects/prj_1/tasks/tsk_9 HTTP/1.1"
        );
        assert!(out.message.contains("#9"), "{}", out.message);
    }

    /// #162: web `handleRecordDecision`: create the new decision, then supersede the old one.
    #[test]
    fn create_decision_then_supersede_the_old_one() {
        let (out, reqs) = run_seq(
            &TuiAction::CreateDecision {
                title: "Use SSE".into(),
                body: "Simpler".into(),
                supersedes: Some("dec_44".into()),
            },
            vec![
                ("201 Created", r#"{"id":"dec_45","num":45}"#),
                ("200 OK", r#"{"id":"dec_44","num":44}"#),
            ],
        );
        assert_eq!(
            request_line(&reqs[0]),
            "POST /v1/projects/prj_1/decisions HTTP/1.1"
        );
        assert_eq!(
            body_json(&reqs[0]),
            json!({ "title": "Use SSE", "body": "Simpler", "status": "accepted" })
        );
        assert_eq!(
            request_line(&reqs[1]),
            "POST /v1/projects/prj_1/decisions/dec_44/supersede HTTP/1.1"
        );
        assert_eq!(body_json(&reqs[1]), json!({ "new_decision_id": "dec_45" }));
        assert!(out.message.contains("D45"), "{}", out.message);
    }

    /// #162: web `leaveAgent` removes an agent: human-only here, behind a confirm.
    #[test]
    fn remove_agent_posts_leave_and_needs_a_human() {
        let action = TuiAction::RemoveAgent {
            principal_id: "prn_agy".into(),
            handle: "maya/agy-owl".into(),
        };
        assert!(action.requires_human_step_up());
        let (out, reqs) = run_seq(&action, vec![("200 OK", r#"{"left":true}"#)]);
        assert_eq!(
            request_line(&reqs[0]),
            "POST /v1/projects/prj_1/agents/prn_agy/leave HTTP/1.1"
        );
        assert!(out.message.contains("@maya/agy-owl"), "{}", out.message);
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

    #[test]
    fn tui_step_up_requests_human_tui_session_grant() {
        let (url, server) = serve_once(
            "200 OK",
            r#"{"device_code":"dc_1","user_code":"ABCD-1234","verification_uri":"http://127.0.0.1:7421/device","interval":2,"expires_in":600,"grant_kind":"human_tui_session"}"#,
        );
        let client = V2Client::new(&url, None, true).expect("client");
        let started =
            super::start_human_step_up_request(&client, "Reply in room").expect("started");
        let req = server.join().expect("server");
        let body: serde_json::Value =
            serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap_or_default()).expect("json");
        assert_eq!(body["grant_kind"], "human_tui_session");
        assert_eq!(body["action_hint"], "Reply in room");
        assert_eq!(started.device_code, "dc_1");
        assert_eq!(started.user_code, "ABCD-1234");
    }

    #[test]
    fn tui_step_up_falls_back_to_human_step_up_on_older_server() {
        let (url, server) = serve_seq(vec![
            (
                "400 Bad Request",
                r#"{"error":{"code":"bad_request","message":"invalid grant_kind \"human_tui_session\"; expected agent_spawner, human_step_up, or user_device"}}"#,
            ),
            (
                "200 OK",
                r#"{"device_code":"dc_2","user_code":"WXYZ-5678","verification_uri":"http://127.0.0.1:7421/device","interval":2,"expires_in":600,"grant_kind":"human_step_up"}"#,
            ),
        ]);
        let client = V2Client::new(&url, None, true).expect("client");
        let started = super::start_human_step_up_request(&client, "Answer Q77").expect("fallback");
        let reqs = server.join().expect("server");
        assert_eq!(reqs.len(), 2);
        let first: serde_json::Value =
            serde_json::from_str(reqs[0].split("\r\n\r\n").nth(1).unwrap_or_default())
                .expect("json 1");
        let second: serde_json::Value =
            serde_json::from_str(reqs[1].split("\r\n\r\n").nth(1).unwrap_or_default())
                .expect("json 2");
        assert_eq!(first["grant_kind"], "human_tui_session");
        assert_eq!(second["grant_kind"], "human_step_up");
        assert_eq!(started.device_code, "dc_2");
    }
}
