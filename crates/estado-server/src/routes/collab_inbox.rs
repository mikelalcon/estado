//! Phase 2.9: Thread-Scoped Agent Inboxes, Rooms/Threads/Messages, Multi-Party Questions &
//! Approvals, Calm 3-Tier Human Inbox, and Principal-Scoped SSE Streams wired to
//! `RevocationRegistry`.

use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};
use crate::revocation::StreamCloseReason;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use estado_core::clock;
use estado_core::domain::{
    Approval, ApprovalVerdict, DecisionStatus, EntityKind, Message, PickHistoryEntry,
    PrincipalKind, Question, QuestionState, Room, SubscriptionState, Thread, ThreadSubscription,
    is_blocking_question_priority,
};
use estado_core::error::StorageError;
use estado_core::identity::{
    CredentialKind, DeliveryMode, InboxItem, InboxTier, PresenceState, QuotaState,
    resolve_handle_shorthand,
};
use estado_core::ids::{
    EpicId, MessageId, PrincipalId, ProjectId, QuestionCode, QuestionId, RoomId, TaskId, ThreadId,
};
use estado_core::rbac::Action;
use estado_core::storage::{
    AskQuestionInput, CreateRoomInput, EnqueueInboxInput, PostMessageInput, PromoteMessageResult,
    RecordApprovalInput, UpsertTelemetryInput,
};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

pub fn router() -> Router<AppState> {
    Router::new()
        // 1. Rooms, Threads, Messages & Subscriptions
        .route(
            "/v1/projects/{project_id}/rooms",
            post(create_room).get(list_rooms),
        )
        .route(
            "/v1/projects/{project_id}/rooms/{room_id}",
            delete(archive_room),
        )
        .route(
            "/v1/projects/{project_id}/rooms/{room_id}/threads",
            post(create_room_thread),
        )
        .route(
            "/v1/projects/{project_id}/entities/{entity_kind}/{entity_id}/thread",
            post(ensure_entity_thread),
        )
        .route("/v1/projects/{project_id}/threads", get(list_threads))
        .route(
            "/v1/projects/{project_id}/threads/{thread_id}",
            delete(delete_thread),
        )
        .route(
            "/v1/projects/{project_id}/threads/{thread_id}/messages",
            get(list_messages).post(post_message),
        )
        .route(
            "/v1/projects/{project_id}/threads/{thread_id}/subscription",
            put(update_thread_subscription),
        )
        .route(
            "/v1/projects/{project_id}/threads/{thread_id}/subscriptions",
            get(list_thread_subscriptions),
        )
        .route(
            "/v1/projects/{project_id}/messages/{message_id}/promote",
            post(promote_message),
        )
        // 2. Multi-Party Questions, Pick Re-evaluation & Approvals
        .route(
            "/v1/projects/{project_id}/questions",
            post(ask_question).get(list_questions),
        )
        .route(
            "/v1/projects/{project_id}/questions/{question_id}",
            get(get_question_detail),
        )
        .route(
            "/v1/projects/{project_id}/questions/{question_id}/pick",
            post(propose_pick),
        )
        .route(
            "/v1/projects/{project_id}/questions/{question_id}/answer",
            post(answer_question),
        )
        .route(
            "/v1/projects/{project_id}/questions/{question_id}/retire",
            post(retire_question),
        )
        .route(
            "/v1/projects/{project_id}/questions/{question_id}/picks",
            get(list_pick_history),
        )
        .route(
            "/v1/projects/{project_id}/entities/{entity_kind}/{entity_id}/approvals",
            post(record_approval).get(list_approvals),
        )
        // 3. Calm 3-Tier Human & Agent Inbox
        .route("/v1/inbox", get(get_inbox))
        .route("/v1/inbox/ack-all", post(ack_all_inbox))
        .route("/v1/inbox/{item_id}/ack", post(ack_inbox_item))
        // 4. Principal-Scoped SSE Streams (wired to RevocationRegistry)
        .route("/v1/events/stream", get(events_stream))
        .route(
            "/v1/projects/{project_id}/agents/me/stream",
            get(agent_me_stream),
        )
}

// ===========================================================================
// 1. Rooms, Threads, Messages & Strict Thread-Scoped Agent Delivery
// ===========================================================================

#[derive(Deserialize)]
struct CreateRoomReq {
    slug: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    coordinator_watch: bool,
}

async fn create_room(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<CreateRoomReq>,
) -> ApiResult<(StatusCode, Json<Room>)> {
    let slug = req.slug.trim().to_string();
    let name = req.name.trim().to_string();
    if slug.is_empty() || name.is_empty() {
        return Err(ApiError::BadRequest(
            "room slug and name are required".into(),
        ));
    }
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let room = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.create_room(
                &actor,
                CreateRoomInput {
                    project_id: pid,
                    slug,
                    name,
                    description: req.description,
                    coordinator_watch: req.coordinator_watch,
                },
            )?)
        })
        .await?;
    tracing::info!(
        project_id = %room.project_id.0,
        room_id = %room.id.0,
        slug = %room.slug,
        coordinator_watch = room.coordinator_watch,
        actor = %format!("@{actor_handle}"),
        "room created"
    );
    Ok((StatusCode::CREATED, Json(room)))
}

async fn list_rooms(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<Room>>> {
    let pid = ProjectId(project_id);
    let rooms = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_rooms(&pid)?)
        })
        .await?;
    Ok(Json(rooms))
}

async fn archive_room(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, room_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let rid = RoomId(room_id);
    let rid_log = rid.0.clone();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            store.archive_room(&actor, &pid, &rid)?;
            Ok(())
        })
        .await?;
    tracing::info!(
        project_id = %pid_log,
        room_id = %rid_log,
        actor = %format!("@{actor_handle}"),
        "room archived"
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_thread(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, thread_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let tid = ThreadId(thread_id);
    let tid_log = tid.0.clone();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            store.delete_thread(&actor, &pid, &tid)?;
            Ok(())
        })
        .await?;
    tracing::info!(
        project_id = %pid_log,
        thread_id = %tid_log,
        actor = %format!("@{actor_handle}"),
        "thread deleted"
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct CreateRoomThreadReq {
    title: String,
}

async fn create_room_thread(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, room_id)): Path<(String, String)>,
    Json(req): Json<CreateRoomThreadReq>,
) -> ApiResult<(StatusCode, Json<Thread>)> {
    let title = req.title.trim().to_string();
    if title.is_empty() {
        return Err(ApiError::BadRequest("thread title is required".into()));
    }
    let pid = ProjectId(project_id);
    let rid = RoomId(room_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();

    let thread = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let room = store
                .list_rooms(&pid)?
                .into_iter()
                .find(|r| r.id == rid)
                .ok_or_else(|| ApiError::NotFound(format!("room {}", rid.0)))?;

            let thread = store.create_room_thread(&actor, &pid, &rid, title)?;
            store.set_thread_subscription(
                &thread.id,
                &actor.actor_principal_id,
                SubscriptionState::Subscribed,
                "authored".into(),
            )?;

            if room.coordinator_watch
                && let Some(coord) = store.get_project_coordinator(&pid)?
                && coord.active
                && coord.principal_id != actor.actor_principal_id
            {
                store.set_thread_subscription(
                    &thread.id,
                    &coord.principal_id,
                    SubscriptionState::Subscribed,
                    "coordinator_watch".into(),
                )?;
            }

            Ok(thread)
        })
        .await?;

    tracing::info!(
        project_id = %thread.project_id.0,
        room_id = ?thread.room_id.as_ref().map(|r| r.0.as_str()),
        thread_id = %thread.id.0,
        actor = %format!("@{actor_handle}"),
        "thread created"
    );

    Ok((StatusCode::CREATED, Json(thread)))
}

const RECENT_THREAD_CONTEXT_LIMIT: usize = 10;
const RECENT_MSG_BODY_MAX_CHARS: usize = 600;

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn build_recent_messages_json(
    store: &dyn estado_core::storage::Storage,
    thread_id: &ThreadId,
    exclude_message_id: Option<&MessageId>,
    pid_to_handle: &mut HashMap<PrincipalId, String>,
) -> Vec<serde_json::Value> {
    let Ok(all_msgs) = store.list_messages(thread_id) else {
        return Vec::new();
    };
    let filtered: Vec<&Message> = all_msgs
        .iter()
        .filter(|m| m.deleted_at_ms.is_none() && exclude_message_id != Some(&m.id))
        .collect();
    let start = filtered.len().saturating_sub(RECENT_THREAD_CONTEXT_LIMIT);
    filtered[start..]
        .iter()
        .map(|m| {
            let author_handle = m.author_principal_id.as_ref().map(|pid| {
                if let Some(h) = pid_to_handle.get(pid) {
                    return h.clone();
                }
                let resolved = store
                    .get_principal(pid)
                    .map(|p| p.handle)
                    .unwrap_or_else(|_| pid.0.clone());
                pid_to_handle.insert(pid.clone(), resolved.clone());
                resolved
            });
            json!({
                "message_id": m.id.0,
                "seq_in_thread": m.seq_in_thread,
                "author_handle": author_handle,
                "body": truncate_chars(&m.body, RECENT_MSG_BODY_MAX_CHARS),
                "created_at_ms": m.created_at_ms,
            })
        })
        .collect()
}

fn build_entity_context_json(
    store: &dyn estado_core::storage::Storage,
    project_id: &ProjectId,
    entity_kind: Option<EntityKind>,
    entity_id: Option<&str>,
) -> Option<serde_json::Value> {
    let (kind, id) = (entity_kind?, entity_id?);
    match kind {
        EntityKind::Question => store
            .get_question(&QuestionId(id.to_string()))
            .ok()
            .map(|q| {
                json!({
                    "kind": "question",
                    "code": q.code(),
                    "title": q.title,
                    "why": truncate_chars(&q.why, 300),
                    "state": q.state.as_str(),
                    "current_pick": q.current_pick,
                    "current_pick_sure": q.current_pick_sure,
                    "answer_summary": q.answer_summary,
                })
            }),
        EntityKind::Task => store.get_task(&TaskId(id.to_string())).ok().map(|t| {
            json!({
                "kind": "task",
                "code": t.code,
                "title": t.title,
                "status": t.status.as_str(),
                "status_msg": t.status_msg,
            })
        }),
        EntityKind::Decision => store
            .list_decisions(project_id)
            .ok()
            .and_then(|ds| ds.into_iter().find(|d| d.id.0 == id))
            .map(|d| {
                json!({
                    "kind": "decision",
                    "code": d.code(),
                    "title": d.title,
                    "status": d.status.as_str(),
                })
            }),
        EntityKind::Artifact => store
            .get_artifact(&estado_core::ids::ArtifactId(id.to_string()))
            .ok()
            .map(|a| {
                json!({
                    "kind": "artifact",
                    "artifact_kind": a.kind.as_str(),
                    "code": a.code(),
                    "title": a.title,
                    "status": a.status.as_str(),
                    "summary": truncate_chars(&a.summary, 240),
                })
            }),
        _ => None,
    }
}

async fn ensure_entity_thread(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, entity_kind, entity_id)): Path<(String, String, String)>,
) -> ApiResult<Json<Thread>> {
    let kind = EntityKind::from_str(&entity_kind).map_err(ApiError::BadRequest)?;
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();

    let thread = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let thread = store.ensure_entity_thread(&actor, &pid, kind, &entity_id)?;
            store.set_thread_subscription(
                &thread.id,
                &actor.actor_principal_id,
                SubscriptionState::Subscribed,
                "authored".into(),
            )?;
            let existing_subs: HashMap<PrincipalId, SubscriptionState> = store
                .list_thread_subscriptions(&thread.id)?
                .into_iter()
                .map(|s| (s.principal_id, s.state))
                .collect();

            match kind {
                EntityKind::Question => {
                    if let Ok(q) = store.get_question(&QuestionId(entity_id.clone()))
                        && let Some(asked_by) = q.asked_by
                        && asked_by != actor.actor_principal_id
                        && !existing_subs.contains_key(&asked_by)
                    {
                        let _ = store.set_thread_subscription(
                            &thread.id,
                            &asked_by,
                            SubscriptionState::Subscribed,
                            "question_author".into(),
                        );
                    }
                    if let Some(coord) = store.get_project_coordinator(&pid)?
                        && coord.active
                        && coord.principal_id != actor.actor_principal_id
                        && !existing_subs.contains_key(&coord.principal_id)
                    {
                        let _ = store.set_thread_subscription(
                            &thread.id,
                            &coord.principal_id,
                            SubscriptionState::Subscribed,
                            "coordinator_watch".into(),
                        );
                    }
                }
                EntityKind::Task => {
                    if let Ok(task) = store.get_task(&TaskId(entity_id.clone()))
                        && let Some(assignee) = task.assignee_principal_id
                        && assignee != actor.actor_principal_id
                        && !existing_subs.contains_key(&assignee)
                    {
                        let _ = store.set_thread_subscription(
                            &thread.id,
                            &assignee,
                            SubscriptionState::Subscribed,
                            "task_assignee".into(),
                        );
                    }
                }
                EntityKind::Artifact => {
                    if let Ok(art) =
                        store.get_artifact(&estado_core::ids::ArtifactId(entity_id.clone()))
                        && let Some(author) = art.created_by
                        && author != actor.actor_principal_id
                        && !existing_subs.contains_key(&author)
                    {
                        let _ = store.set_thread_subscription(
                            &thread.id,
                            &author,
                            SubscriptionState::Subscribed,
                            "authored".into(),
                        );
                    }
                }
                _ => {}
            }
            Ok(thread)
        })
        .await?;

    Ok(Json(thread))
}

#[derive(Deserialize)]
struct ListThreadsQuery {
    room_id: Option<String>,
}

async fn list_threads(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Query(query): Query<ListThreadsQuery>,
) -> ApiResult<Json<Vec<Thread>>> {
    let pid = ProjectId(project_id);
    let rid = query.room_id.map(RoomId);
    let threads = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_threads(&pid, rid.as_ref())?)
        })
        .await?;
    Ok(Json(threads))
}

async fn list_messages(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, thread_id)): Path<(String, String)>,
) -> ApiResult<Json<Vec<Message>>> {
    let pid = ProjectId(project_id);
    let tid = ThreadId(thread_id);
    let messages = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let thread = store.get_thread(&tid)?;
            if thread.project_id != pid {
                return Err(ApiError::NotFound(format!("thread {}", tid.0)));
            }
            Ok(store.list_messages(&tid)?)
        })
        .await?;
    Ok(Json(messages))
}

#[derive(Deserialize)]
struct PostMessageReq {
    body: String,
    #[serde(default)]
    mentions: Vec<String>,
    reply_to_message_id: Option<String>,
    on_behalf_of_principal_id: Option<String>,
}

/// Extract `@mention` tokens from free-form text while ignoring email addresses like `a@b.com`.
fn extract_mention_tokens(body: &str) -> Vec<String> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let preceded_by_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'-'
                    || bytes[i - 1] == b'.');
            if !preceded_by_ident {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'_'
                        || bytes[end] == b'-'
                        || bytes[end] == b'/')
                {
                    end += 1;
                }
                let token = body[start..end].trim_end_matches('/').to_ascii_lowercase();
                if !token.is_empty() {
                    out.push(token);
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

async fn post_message(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, thread_id)): Path<(String, String)>,
    Json(req): Json<PostMessageReq>,
) -> ApiResult<(StatusCode, Json<Message>)> {
    if req.body.trim().is_empty() {
        return Err(ApiError::BadRequest("message body is required".into()));
    }
    let pid = ProjectId(project_id);
    let tid = ThreadId(thread_id);
    let actor = auth.actor_context();
    let author_handle = auth.principal.handle.clone();
    let author_handle_log = author_handle.clone();

    let (msg, notifications) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let thread = store.get_thread(&tid)?;
            if thread.project_id != pid {
                return Err(ApiError::NotFound(format!("thread {}", tid.0)));
            }

            // Build project roster (active human members + active project agents).
            let memberships = store.list_memberships(&pid)?;
            let active_agents = store.list_project_agents(&pid, true)?;
            let coordinator = store.get_project_coordinator(&pid)?;

            let mut human_member_ids: Vec<PrincipalId> = Vec::new();
            let mut active_agent_ids: HashSet<PrincipalId> = HashSet::new();
            let mut handle_to_pid: HashMap<String, PrincipalId> = HashMap::new();
            let mut pid_to_handle: HashMap<PrincipalId, String> = HashMap::new();
            let mut known_pids: HashMap<PrincipalId, PrincipalKind> = HashMap::new();
            let mut candidates: Vec<String> = Vec::new();

            for m in &memberships {
                if let Ok(p) = store.get_principal(&m.principal_id)
                    && p.active
                {
                    let h = p.handle.to_ascii_lowercase();
                    if p.kind == PrincipalKind::Human {
                        human_member_ids.push(p.id.clone());
                    }
                    pid_to_handle.insert(p.id.clone(), p.handle.clone());
                    if handle_to_pid.insert(h.clone(), p.id.clone()).is_none() {
                        candidates.push(h);
                    }
                    known_pids.insert(p.id, p.kind);
                }
            }
            for ag in &active_agents {
                let h = ag.handle.to_ascii_lowercase();
                active_agent_ids.insert(ag.principal_id.clone());
                pid_to_handle.insert(ag.principal_id.clone(), ag.handle.clone());
                if handle_to_pid
                    .insert(h.clone(), ag.principal_id.clone())
                    .is_none()
                {
                    candidates.push(h);
                }
                known_pids.insert(ag.principal_id.clone(), PrincipalKind::Agent);
            }

            // Resolve mentions from body text AND explicit request mentions.
            let mut mention_ids: Vec<PrincipalId> = Vec::new();
            let mut mention_seen: HashSet<PrincipalId> = HashSet::new();
            let mut push_mention = |id: PrincipalId| {
                if mention_seen.insert(id.clone()) {
                    mention_ids.push(id);
                }
            };

            let mut resolve_token = |raw: &str| {
                let tok = raw.trim().trim_start_matches('@').to_ascii_lowercase();
                if tok.is_empty() {
                    return;
                }
                if tok == "coordinator" {
                    if let Some(coord) = &coordinator
                        && coord.active
                    {
                        push_mention(coord.principal_id.clone());
                    }
                    return;
                }
                if tok == "all" || tok == "humans" {
                    // `@all` resolves strictly to human project members — NEVER agents (zero agent firehose).
                    for hid in &human_member_ids {
                        push_mention(hid.clone());
                    }
                    return;
                }
                // Allow explicit PrincipalId matches in `req.mentions`.
                let direct_pid = PrincipalId(raw.trim().to_string());
                if known_pids.contains_key(&direct_pid) {
                    push_mention(direct_pid);
                    return;
                }
                if let Ok(canonical) = resolve_handle_shorthand(&tok, &candidates)
                    && let Some(target_pid) = handle_to_pid.get(&canonical)
                {
                    push_mention(target_pid.clone());
                }
            };

            for tok in extract_mention_tokens(&req.body) {
                resolve_token(&tok);
            }
            for explicit in &req.mentions {
                resolve_token(explicit);
            }

            let msg = store.post_message(
                &actor,
                PostMessageInput {
                    project_id: pid.clone(),
                    thread_id: tid.clone(),
                    body: req.body,
                    mentions: mention_ids.clone(),
                    reply_to_message_id: req.reply_to_message_id.map(MessageId),
                    on_behalf_of_principal_id: req.on_behalf_of_principal_id.map(PrincipalId),
                },
            )?;

            // Ensure author is subscribed as authored; direct @mentions are already subscribed by post_message.
            store.set_thread_subscription(
                &tid,
                &actor.actor_principal_id,
                SubscriptionState::Subscribed,
                "authored".into(),
            )?;

            // Thread-scoped inbox fanout:
            // - Agents ONLY receive an inbox item if explicitly @mentioned, actively Subscribed
            //   to THIS exact thread_id, or the owner/coordinator of a Question/Task/coordinator_watch
            //   thread (and not Muted, and not the author). Zero unsubscribed room firehose!
            // - Humans receive Blocking if directly @mentioned, or ReadyFyi if Subscribed to this thread.
            let subs = store.list_thread_subscriptions(&tid)?;
            let sub_map: HashMap<PrincipalId, SubscriptionState> = subs
                .iter()
                .map(|s| (s.principal_id.clone(), s.state))
                .collect();
            let is_muted =
                |pid: &PrincipalId| matches!(sub_map.get(pid), Some(SubscriptionState::Muted));

            let mut recipients: Vec<PrincipalId> = Vec::new();
            let mut recipient_seen: HashSet<PrincipalId> = HashSet::new();

            for mid in &mention_ids {
                if mid != &actor.actor_principal_id && recipient_seen.insert(mid.clone()) {
                    recipients.push(mid.clone());
                }
            }
            for sub in &subs {
                if sub.state == SubscriptionState::Subscribed
                    && sub.principal_id != actor.actor_principal_id
                    && recipient_seen.insert(sub.principal_id.clone())
                {
                    recipients.push(sub.principal_id.clone());
                }
            }

            let room = thread.room_id.as_ref().and_then(|room_id| {
                store
                    .list_rooms(&pid)
                    .ok()
                    .and_then(|rs| rs.into_iter().find(|r| &r.id == room_id))
            });
            let room_slug = room.as_ref().map(|r| r.slug.clone());

            // Auto-route Question thread replies to the question author AND active coordinator
            // (unless explicitly muted), Task threads to their assignee, and coordinator_watch
            // rooms to the current active coordinator (even if they joined/changed after creation).
            let mut auto_include = |target: &PrincipalId, reason: &str| {
                if target == &actor.actor_principal_id || is_muted(target) {
                    return;
                }
                if !sub_map.contains_key(target) {
                    let _ = store.set_thread_subscription(
                        &tid,
                        target,
                        SubscriptionState::Subscribed,
                        reason.into(),
                    );
                }
                if recipient_seen.insert(target.clone()) {
                    recipients.push(target.clone());
                }
            };

            match (thread.entity_kind, thread.entity_id.as_deref()) {
                (Some(EntityKind::Question), Some(eid)) => {
                    if let Ok(q) = store.get_question(&QuestionId(eid.to_string()))
                        && let Some(asked_by) = &q.asked_by
                    {
                        auto_include(asked_by, "question_author");
                    }
                    if let Some(coord) = &coordinator
                        && coord.active
                    {
                        auto_include(&coord.principal_id, "coordinator_watch");
                    }
                }
                (Some(EntityKind::Task), Some(eid)) => {
                    if let Ok(task) = store.get_task(&TaskId(eid.to_string()))
                        && let Some(assignee) = &task.assignee_principal_id
                    {
                        auto_include(assignee, "task_assignee");
                    }
                }
                _ => {}
            }
            if room.as_ref().is_some_and(|r| r.coordinator_watch)
                && let Some(coord) = &coordinator
                && coord.active
            {
                auto_include(&coord.principal_id, "coordinator_watch");
            }

            let recent_messages =
                build_recent_messages_json(store.as_ref(), &tid, Some(&msg.id), &mut pid_to_handle);
            let entity_context = build_entity_context_json(
                store.as_ref(),
                &pid,
                thread.entity_kind,
                thread.entity_id.as_deref(),
            );

            let active_coordinator_id: Option<PrincipalId> = coordinator
                .as_ref()
                .filter(|c| c.active)
                .map(|c| c.principal_id.clone());
            let is_coordinator_watched_room = room.as_ref().is_some_and(|r| r.coordinator_watch);

            let mut notifications: Vec<(PrincipalId, String)> = Vec::new();
            for rid in recipients {
                let kind = match known_pids.get(&rid).copied() {
                    Some(k) => k,
                    None => match store.get_principal(&rid) {
                        Ok(p) if p.active => p.kind,
                        _ => continue,
                    },
                };
                if kind == PrincipalKind::Agent && !active_agent_ids.contains(&rid) {
                    continue;
                }

                let is_mentioned = mention_seen.contains(&rid);

                // Coordinator-speaks-first invariant (#170): in coordinator-watched rooms
                // (e.g. #general), when a project has an active coordinator, unmentioned
                // messages only wake the coordinator (not every subscribed worker who
                // previously posted there). Workers still wake immediately on direct
                // @mention, @all, in non-coordinator rooms they were pulled into, or on
                // their own assigned entity threads (Tasks/Questions/Decisions).
                if kind == PrincipalKind::Agent
                    && is_coordinator_watched_room
                    && !is_mentioned
                    && let Some(ref coord_id) = active_coordinator_id
                    && rid != *coord_id
                {
                    continue;
                }
                // Calm Inbox invariant: Tier 1 Blocking for humans is strictly reserved for actual
                // blockers (blocking Q#, approval gates, agent awaiting_approval). Regular chat
                // @mentions of humans route to Ready & FYI; direct @mentions of agents remain
                // Blocking so agents prioritize direct human/peer pings.
                let (tier, event_kind) = if is_mentioned {
                    let t = if kind == PrincipalKind::Human {
                        InboxTier::ReadyFyi
                    } else {
                        InboxTier::Blocking
                    };
                    (t, "message.mention")
                } else {
                    (InboxTier::ReadyFyi, "thread.reply")
                };

                let payload = json!({
                    "thread_id": tid.0,
                    "thread_title": thread.title,
                    "room_id": thread.room_id.as_ref().map(|r| r.0.as_str()),
                    "room_slug": room_slug,
                    "message_id": msg.id.0,
                    "seq_in_thread": msg.seq_in_thread,
                    "author_principal_id": actor.actor_principal_id.0,
                    "author_handle": author_handle,
                    "body": msg.body,
                    "mentioned": is_mentioned,
                    "recent_messages": recent_messages,
                    "entity_context": entity_context,
                });

                if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                    project_id: pid.clone(),
                    recipient_principal_id: rid.clone(),
                    tier,
                    kind: event_kind.into(),
                    entity_kind: thread.entity_kind,
                    entity_id: thread.entity_id.clone(),
                    thread_id: Some(tid.clone()),
                    message_id: Some(msg.id.clone()),
                    payload,
                    dedupe_key: Some(format!("msg:{}", msg.id.0)),
                })? {
                    notifications.push((rid, item.id));
                }
            }

            Ok((msg, notifications))
        })
        .await?;

    let inbox_enqueued = notifications.len();
    for (rid, item_id) in notifications {
        state.inbox_notifier.notify(&rid, item_id);
    }

    tracing::info!(
        project_id = %msg.project_id.0,
        thread_id = %msg.thread_id.0,
        message_id = %msg.id.0,
        actor = %format!("@{author_handle_log}"),
        mentions_count = msg.mentions.len(),
        inbox_enqueued,
        "message posted"
    );

    Ok((StatusCode::CREATED, Json(msg)))
}

#[derive(Deserialize)]
struct UpdateSubscriptionReq {
    state: String,
}

async fn update_thread_subscription(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, thread_id)): Path<(String, String)>,
    Json(req): Json<UpdateSubscriptionReq>,
) -> ApiResult<Json<ThreadSubscription>> {
    let (sub_state, reason) = match req.state.trim().to_ascii_lowercase().as_str() {
        "subscribed" => (SubscriptionState::Subscribed, "added".to_string()),
        "muted" | "left" => (SubscriptionState::Muted, "added".to_string()),
        other => {
            return Err(ApiError::BadRequest(format!(
                "invalid subscription state {other:?}; expected subscribed, muted, or left"
            )));
        }
    };
    let pid = ProjectId(project_id);
    let tid = ThreadId(thread_id);
    let principal_id = auth.principal.id.clone();

    let sub = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let thread = store.get_thread(&tid)?;
            if thread.project_id != pid {
                return Err(ApiError::NotFound(format!("thread {}", tid.0)));
            }
            Ok(store.set_thread_subscription(&tid, &principal_id, sub_state, reason)?)
        })
        .await?;

    Ok(Json(sub))
}

async fn list_thread_subscriptions(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, thread_id)): Path<(String, String)>,
) -> ApiResult<Json<Vec<ThreadSubscription>>> {
    let pid = ProjectId(project_id);
    let tid = ThreadId(thread_id);
    let subs = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let thread = store.get_thread(&tid)?;
            if thread.project_id != pid {
                return Err(ApiError::NotFound(format!("thread {}", tid.0)));
            }
            Ok(store.list_thread_subscriptions(&tid)?)
        })
        .await?;
    Ok(Json(subs))
}

#[derive(Deserialize)]
struct PromoteMessageReq {
    target_kind: EntityKind,
    title: String,
}

async fn promote_message(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, message_id)): Path<(String, String)>,
    Json(req): Json<PromoteMessageReq>,
) -> ApiResult<(StatusCode, Json<PromoteMessageResult>)> {
    let title = req.title.trim().to_string();
    if title.is_empty() {
        return Err(ApiError::BadRequest("title is required".into()));
    }
    let pid = ProjectId(project_id);
    let mid = MessageId(message_id);
    let actor = auth.actor_context();

    let result = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.promote_message_to_entity(&actor, &mid, req.target_kind, title)?)
        })
        .await?;

    Ok((StatusCode::CREATED, Json(result)))
}

// ===========================================================================
// 2. Multi-Party Questions, Pick Re-evaluation & Approvals
// ===========================================================================

/// Priority for a question asked with neither `priority` nor `blocking`.
const DEFAULT_QUESTION_PRIORITY: u8 = 1;

/// D47: urgency comes from priority alone. An explicit `priority` always wins;
/// the legacy `blocking: true` flag without one means P0.
fn resolve_question_priority(priority: Option<u8>, blocking: bool) -> u8 {
    match priority {
        Some(p) => p,
        None if blocking => 0,
        None => DEFAULT_QUESTION_PRIORITY,
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PickInput {
    Tuple(String, u8),
    Object { text: String, sure_pct: u8 },
    Text(String),
}

#[derive(Deserialize)]
struct AskQuestionReq {
    task_id: Option<String>,
    epic_id: Option<String>,
    title: String,
    #[serde(default)]
    why: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    priority: Option<u8>,
    /// Deprecated alias for `priority: 0` (D47); ignored when `priority` is given.
    #[serde(default)]
    blocking: bool,
    pick: Option<PickInput>,
    pick_sure: Option<u8>,
}

async fn ask_question(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<AskQuestionReq>,
) -> ApiResult<(StatusCode, Json<Question>)> {
    let title = req.title.trim().to_string();
    if title.is_empty() {
        return Err(ApiError::BadRequest("question title is required".into()));
    }
    let pick = match req.pick {
        Some(PickInput::Tuple(t, s)) => Some((t, s)),
        Some(PickInput::Object { text, sure_pct }) => Some((text, sure_pct)),
        Some(PickInput::Text(t)) => Some((t, req.pick_sure.unwrap_or(50))),
        None => None,
    };
    let priority = resolve_question_priority(req.priority, req.blocking);
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let asked_by_handle = auth.principal.handle.clone();
    let asked_by_log = asked_by_handle.clone();

    let (q, notifications) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let q = store.ask_question(
                &actor,
                AskQuestionInput {
                    project_id: pid.clone(),
                    task_id: req.task_id.map(TaskId),
                    epic_id: req.epic_id.map(EpicId),
                    title,
                    why: req.why,
                    body: req.body,
                    options: req.options,
                    priority,
                    blocking: is_blocking_question_priority(priority),
                    pick,
                },
            )?;

            let tier = if q.is_blocking() {
                InboxTier::Blocking
            } else {
                InboxTier::ReadyFyi
            };
            let dedupe_key = format!("q:{}", q.id.0);
            let memberships = store.list_memberships(&pid)?;
            let mut notifications = Vec::new();

            for m in memberships {
                if m.principal_id == actor.actor_principal_id {
                    continue;
                }
                let Ok(p) = store.get_principal(&m.principal_id) else {
                    continue;
                };
                if !p.active || p.kind != PrincipalKind::Human {
                    continue;
                }
                let payload = json!({
                    "question_id": q.id.0,
                    "code": q.code(),
                    "num": q.num,
                    "title": q.title,
                    "why": q.why,
                    "priority": q.priority,
                    "blocking": q.blocking,
                    "current_pick": q.current_pick,
                    "current_pick_sure": q.current_pick_sure,
                    "asked_by": actor.actor_principal_id.0,
                    "asked_by_handle": asked_by_handle,
                });
                if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                    project_id: pid.clone(),
                    recipient_principal_id: p.id.clone(),
                    tier,
                    kind: "question.asked".into(),
                    entity_kind: Some(EntityKind::Question),
                    entity_id: Some(q.id.0.clone()),
                    thread_id: None,
                    message_id: None,
                    payload,
                    dedupe_key: Some(dedupe_key.clone()),
                })? {
                    notifications.push((p.id, item.id));
                }
            }

            Ok((q, notifications))
        })
        .await?;

    let inbox_enqueued = notifications.len();
    for (rid, item_id) in notifications {
        state.inbox_notifier.notify(&rid, item_id);
    }

    tracing::info!(
        project_id = %q.project_id.0,
        question_id = %q.id.0,
        code = %q.code(),
        blocking = q.blocking,
        priority = q.priority,
        inbox_enqueued,
        actor = %format!("@{asked_by_log}"),
        "question asked"
    );

    Ok((StatusCode::CREATED, Json(q)))
}

#[derive(Deserialize)]
struct ListQuestionsQuery {
    state: Option<String>,
}

async fn list_questions(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Query(query): Query<ListQuestionsQuery>,
) -> ApiResult<Json<Vec<Question>>> {
    let q_state = match query.state {
        Some(s) => Some(QuestionState::from_str(&s).map_err(ApiError::BadRequest)?),
        None => None,
    };
    let pid = ProjectId(project_id);
    let questions = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_questions(&pid, q_state)?)
        })
        .await?;
    Ok(Json(questions))
}

/// A decision recorded against a question (`estado decide --question Q#`).
#[derive(Serialize)]
struct LinkedDecision {
    id: String,
    code: String,
    num: u32,
    title: String,
    status: DecisionStatus,
}

/// One question plus what an agent needs to act on it: resolved handles and linked decisions.
#[derive(Serialize)]
struct QuestionDetail {
    #[serde(flatten)]
    question: Question,
    code: String,
    asked_by_handle: Option<String>,
    answered_by_handle: Option<String>,
    current_pick_by_handle: Option<String>,
    decisions: Vec<LinkedDecision>,
}

/// Resolve a question reference within `pid`: `Q74`, `q74`, `74`, or a `qst_` ID.
/// Anything outside the project is reported as not found.
fn resolve_question_ref(
    store: &dyn estado_core::storage::Storage,
    pid: &ProjectId,
    raw: &str,
) -> ApiResult<Question> {
    let num = raw
        .parse::<QuestionCode>()
        .map(|c| c.0)
        .ok()
        .or_else(|| raw.parse::<u32>().ok().filter(|n| *n > 0));
    let found = match num {
        Some(n) => store
            .list_questions(pid, None)?
            .into_iter()
            .find(|q| q.num == n),
        None => match store.get_question(&QuestionId(raw.to_string())) {
            Ok(q) => Some(q).filter(|q| &q.project_id == pid),
            Err(StorageError::NotFound(_)) => None,
            Err(e) => return Err(e.into()),
        },
    };
    found.ok_or_else(|| ApiError::NotFound(format!("question {raw}")))
}

async fn get_question_detail(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, question_ref)): Path<(String, String)>,
) -> ApiResult<Json<QuestionDetail>> {
    let pid = ProjectId(project_id);
    let raw = question_ref.trim().to_string();
    let detail = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let question = resolve_question_ref(store.as_ref(), &pid, &raw)?;
            let handle_of = |id: &Option<PrincipalId>| {
                id.as_ref()
                    .and_then(|p| store.get_principal(p).ok())
                    .map(|p| p.handle)
            };
            let decisions = store
                .list_decisions(&pid)?
                .into_iter()
                .filter(|d| d.question_id.as_ref() == Some(&question.id))
                .map(|d| LinkedDecision {
                    code: d.code(),
                    id: d.id.0,
                    num: d.num,
                    title: d.title,
                    status: d.status,
                })
                .collect();
            Ok(QuestionDetail {
                code: question.code(),
                asked_by_handle: handle_of(&question.asked_by),
                answered_by_handle: handle_of(&question.answered_by),
                current_pick_by_handle: handle_of(&question.current_pick_by),
                decisions,
                question,
            })
        })
        .await?;
    Ok(Json(detail))
}

#[derive(Deserialize)]
struct ProposePickReq {
    #[serde(alias = "pick")]
    pick_text: String,
    #[serde(alias = "sure")]
    sure_pct: u8,
    rationale: Option<String>,
}

#[derive(Serialize)]
struct ProposePickResp {
    question: Question,
    pick_history: Vec<PickHistoryEntry>,
}

async fn propose_pick(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, question_id)): Path<(String, String)>,
    Json(req): Json<ProposePickReq>,
) -> ApiResult<Json<ProposePickResp>> {
    let pick_text = req.pick_text.trim().to_string();
    if pick_text.is_empty() {
        return Err(ApiError::BadRequest("pick_text is required".into()));
    }
    let pid = ProjectId(project_id);
    let qid = QuestionId(question_id);
    let actor = auth.actor_context();

    let (question, pick_history) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let existing = store.get_question(&qid)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!("question {}", qid.0)));
            }
            let question =
                store.propose_pick(&actor, &qid, pick_text, req.sure_pct, req.rationale)?;
            let pick_history = store.list_pick_history(&qid)?;
            Ok((question, pick_history))
        })
        .await?;

    Ok(Json(ProposePickResp {
        question,
        pick_history,
    }))
}

#[derive(Deserialize)]
struct AnswerQuestionReq {
    #[serde(alias = "answer")]
    summary: String,
}

async fn answer_question(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, question_id)): Path<(String, String)>,
    Json(req): Json<AnswerQuestionReq>,
) -> ApiResult<Json<Question>> {
    let summary = req.summary.trim().to_string();
    if summary.is_empty() {
        return Err(ApiError::BadRequest("answer summary is required".into()));
    }
    let pid = ProjectId(project_id);
    let qid = QuestionId(question_id);
    let actor = auth.actor_context();
    let answered_by_handle = auth.principal.handle.clone();
    let answered_by_log = answered_by_handle.clone();
    let now_ms = clock::now_ms();

    let (answered, notification) = state
        .blocking(move |store| {
            // Strictly human-only sign-off!
            auth.authorize(store.as_ref(), Some(&pid), Action::HumanApprovalSignOff)?;
            let existing = store.get_question(&qid)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!("question {}", qid.0)));
            }

            let answered = store.answer_question(&actor, &qid, summary)?;

            // Auto-clear open q:{question_id} inbox items for all project humans.
            let dedupe_key = format!("q:{}", answered.id.0);
            let memberships = store.list_memberships(&pid)?;
            let mut notifications: Vec<(PrincipalId, String)> = Vec::new();
            for m in memberships {
                if store.cancel_inbox_by_dedupe(&m.principal_id, &dedupe_key, now_ms)? > 0 {
                    notifications.push((m.principal_id, format!("cleared:{dedupe_key}")));
                }
            }

            // Notify BOTH the asking principal and the active project coordinator (deduped)
            // that the question was answered, along with any existing question thread history.
            let mut answer_recipients: Vec<PrincipalId> = Vec::new();
            let mut answer_seen: HashSet<PrincipalId> = HashSet::new();
            if let Some(asked_by) = &answered.asked_by
                && asked_by != &actor.actor_principal_id
                && answer_seen.insert(asked_by.clone())
            {
                answer_recipients.push(asked_by.clone());
            }
            if let Some(coord) = store.get_project_coordinator(&pid)?
                && coord.active
                && coord.principal_id != actor.actor_principal_id
                && answer_seen.insert(coord.principal_id.clone())
            {
                answer_recipients.push(coord.principal_id);
            }

            if !answer_recipients.is_empty() {
                let q_thread = store.list_threads(&pid, None).ok().and_then(|ts| {
                    ts.into_iter().find(|t| {
                        t.entity_kind == Some(EntityKind::Question)
                            && t.entity_id.as_deref() == Some(answered.id.0.as_str())
                    })
                });
                let mut pid_to_handle: HashMap<PrincipalId, String> = HashMap::new();
                let recent_messages = q_thread
                    .as_ref()
                    .map(|t| {
                        build_recent_messages_json(store.as_ref(), &t.id, None, &mut pid_to_handle)
                    })
                    .unwrap_or_default();
                let q_thread_id = q_thread.as_ref().map(|t| t.id.clone());

                for recipient in answer_recipients {
                    let payload = json!({
                        "question_id": answered.id.0,
                        "code": answered.code(),
                        "num": answered.num,
                        "title": answered.title,
                        "why": truncate_chars(&answered.why, 300),
                        "answer_summary": answered.answer_summary,
                        "answered_by": actor.actor_principal_id.0,
                        "answered_by_handle": answered_by_handle,
                        "thread_id": q_thread_id.as_ref().map(|t| t.0.as_str()),
                        "recent_messages": recent_messages,
                    });
                    if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                        project_id: pid.clone(),
                        recipient_principal_id: recipient.clone(),
                        tier: InboxTier::ReadyFyi,
                        kind: "question.answered".into(),
                        entity_kind: Some(EntityKind::Question),
                        entity_id: Some(answered.id.0.clone()),
                        thread_id: q_thread_id.clone(),
                        message_id: None,
                        payload,
                        dedupe_key: Some(format!("q_answered:{}", answered.id.0)),
                    })? {
                        notifications.push((recipient, item.id));
                    }
                }
            }

            Ok((answered, notifications))
        })
        .await?;

    for (rid, item_id) in notification {
        state.inbox_notifier.notify(&rid, item_id);
    }

    tracing::info!(
        project_id = %answered.project_id.0,
        question_id = %answered.id.0,
        code = %answered.code(),
        actor = %format!("@{answered_by_log}"),
        "question answered"
    );

    Ok(Json(answered))
}

#[derive(Deserialize, Default)]
struct RetireQuestionReq {
    #[serde(default)]
    reason: Option<String>,
}

async fn retire_question(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, question_id)): Path<(String, String)>,
    body: Option<Json<RetireQuestionReq>>,
) -> ApiResult<Json<Question>> {
    let reason = body
        .and_then(|Json(r)| r.reason)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "retired".to_string());
    let pid = ProjectId(project_id);
    let qid = QuestionId(question_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let now_ms = clock::now_ms();

    let (retired, cleared_notifs) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let existing = store.get_question(&qid)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!("question {}", qid.0)));
            }
            let retired = store.retire_question(&actor, &qid, reason)?;

            // Auto-clear open q:{question_id} inbox items for all project members.
            let dedupe_key = format!("q:{}", retired.id.0);
            let memberships = store.list_memberships(&pid)?;
            let mut cleared_notifs: Vec<(PrincipalId, String)> = Vec::new();
            for m in memberships {
                if store.cancel_inbox_by_dedupe(&m.principal_id, &dedupe_key, now_ms)? > 0 {
                    cleared_notifs.push((m.principal_id, format!("cleared:{dedupe_key}")));
                }
            }

            Ok((retired, cleared_notifs))
        })
        .await?;

    for (rid, key) in cleared_notifs {
        state.inbox_notifier.notify(&rid, key);
    }

    tracing::info!(
        project_id = %retired.project_id.0,
        question_id = %retired.id.0,
        code = %retired.code(),
        actor = %format!("@{actor_handle}"),
        "question retired"
    );

    Ok(Json(retired))
}

async fn list_pick_history(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, question_id)): Path<(String, String)>,
) -> ApiResult<Json<Vec<PickHistoryEntry>>> {
    let pid = ProjectId(project_id);
    let qid = QuestionId(question_id);
    let history = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let existing = store.get_question(&qid)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!("question {}", qid.0)));
            }
            Ok(store.list_pick_history(&qid)?)
        })
        .await?;
    Ok(Json(history))
}

#[derive(Deserialize)]
struct RecordApprovalReq {
    verdict: ApprovalVerdict,
    note: Option<String>,
    commit_sha: Option<String>,
}

async fn record_approval(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, entity_kind, entity_id)): Path<(String, String, String)>,
    Json(req): Json<RecordApprovalReq>,
) -> ApiResult<(StatusCode, Json<Approval>)> {
    let kind = EntityKind::from_str(&entity_kind).map_err(ApiError::BadRequest)?;
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let action = if auth.is_human() && req.verdict == ApprovalVerdict::Approved {
        Action::HumanApprovalSignOff
    } else {
        Action::SubmitReviewVerdict
    };

    let approval = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), action)?;
            Ok(store.record_approval(
                &actor,
                RecordApprovalInput {
                    project_id: pid,
                    entity_kind: kind,
                    entity_id,
                    verdict: req.verdict,
                    note: req.note,
                    commit_sha: req.commit_sha,
                },
            )?)
        })
        .await?;

    Ok((StatusCode::CREATED, Json(approval)))
}

async fn list_approvals(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, entity_kind, entity_id)): Path<(String, String, String)>,
) -> ApiResult<Json<Vec<Approval>>> {
    let kind = EntityKind::from_str(&entity_kind).map_err(ApiError::BadRequest)?;
    let pid = ProjectId(project_id);
    let approvals = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_approvals(&pid, kind, &entity_id)?)
        })
        .await?;
    Ok(Json(approvals))
}

// ===========================================================================
// 3. Calm 3-Tier Human & Agent Inbox Endpoints
// ===========================================================================

#[derive(Deserialize)]
struct InboxQuery {
    project_id: Option<String>,
    tier: Option<String>,
    #[serde(default)]
    include_acked: bool,
    limit: Option<usize>,
}

#[derive(Serialize)]
struct InboxCounts {
    blocking: usize,
    ready_fyi: usize,
    background: usize,
    total: usize,
}

#[derive(Serialize)]
struct CalmInboxResp {
    blocking: Vec<InboxItem>,
    ready_fyi: Vec<InboxItem>,
    background: Vec<InboxItem>,
    counts: InboxCounts,
}

async fn get_inbox(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<InboxQuery>,
) -> ApiResult<Json<CalmInboxResp>> {
    let tier = match query.tier {
        Some(t) => Some(InboxTier::from_str(&t).map_err(ApiError::BadRequest)?),
        None => None,
    };
    let project_id = resolve_scoped_project(&auth, query.project_id.map(ProjectId))?;
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let principal_id = auth.principal.id.clone();

    let items = state
        .blocking(move |store| {
            Ok(store.list_inbox_items(
                &principal_id,
                project_id.as_ref(),
                tier,
                query.include_acked,
                limit,
            )?)
        })
        .await?;

    let mut blocking = Vec::new();
    let mut ready_fyi = Vec::new();
    let mut background = Vec::new();
    for item in items {
        match item.tier {
            InboxTier::Blocking => blocking.push(item),
            InboxTier::ReadyFyi => ready_fyi.push(item),
            InboxTier::Background => background.push(item),
        }
    }
    let counts = InboxCounts {
        blocking: blocking.len(),
        ready_fyi: ready_fyi.len(),
        background: background.len(),
        total: blocking.len() + ready_fyi.len() + background.len(),
    };

    Ok(Json(CalmInboxResp {
        blocking,
        ready_fyi,
        background,
        counts,
    }))
}

async fn ack_inbox_item(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(item_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let pid = auth.principal.id.clone();
    let iid = item_id.clone();
    let now_ms = clock::now_ms();
    let acked = state
        .blocking(move |store| Ok(store.ack_inbox_item(&pid, &iid, now_ms)?))
        .await?;
    Ok(Json(json!({ "acked": acked, "item_id": item_id })))
}

#[derive(Deserialize, Default)]
struct AckAllInboxReq {
    project_id: Option<String>,
    tier: Option<InboxTier>,
}

async fn ack_all_inbox(
    State(state): State<AppState>,
    auth: AuthContext,
    body: Option<Json<AckAllInboxReq>>,
) -> ApiResult<Json<serde_json::Value>> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let project_id = resolve_scoped_project(&auth, req.project_id.map(ProjectId))?;
    let pid = auth.principal.id.clone();
    let tier = req.tier;
    let now_ms = clock::now_ms();

    let acked = state
        .blocking(move |store| Ok(store.ack_all_inbox(&pid, project_id.as_ref(), tier, now_ms)?))
        .await?;
    Ok(Json(json!({ "acked": acked })))
}

fn resolve_scoped_project(
    auth: &AuthContext,
    requested: Option<ProjectId>,
) -> ApiResult<Option<ProjectId>> {
    if let Some(pinned) = &auth.credential.project_id {
        if let Some(req) = &requested
            && req != pinned
        {
            return Err(ApiError::Forbidden(format!(
                "credential is pinned to project {}",
                pinned.0
            )));
        }
        return Ok(Some(pinned.clone()));
    }
    Ok(requested)
}

// ===========================================================================
// 4. Principal-Scoped SSE Streams Wired to `RevocationRegistry`
// ===========================================================================

struct SseChannelStream {
    rx: mpsc::Receiver<Result<Event, Infallible>>,
}

impl Stream for SseChannelStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

#[derive(Default, Deserialize)]
struct EventsStreamQuery {
    project_id: Option<String>,
    #[serde(default)]
    undelivered_only: bool,
}

#[derive(Default, Deserialize)]
struct AgentStreamQuery {
    #[serde(default)]
    undelivered_only: bool,
}

async fn events_stream(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<EventsStreamQuery>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let project_id = resolve_scoped_project(&auth, query.project_id.map(ProjectId))?;
    if let Some(pid) = project_id.clone() {
        let auth_c = auth.clone();
        state
            .blocking(move |store| {
                auth_c.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
                Ok(())
            })
            .await?;
    }

    Ok(spawn_inbox_sse_stream(
        state,
        auth,
        project_id,
        true,
        query.undelivered_only,
        false,
    ))
}

async fn agent_me_stream(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Query(query): Query<AgentStreamQuery>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    if auth.principal.kind != PrincipalKind::Agent {
        return Err(ApiError::Forbidden(
            "agent principal required for /agents/me/stream".into(),
        ));
    }
    if auth.credential.kind == CredentialKind::SubagentRo {
        return Err(ApiError::Forbidden(
            "read-only subagents do not have a personal agent inbox stream".into(),
        ));
    }
    let pid = ProjectId(project_id);
    let pid_c = pid.clone();
    let auth_c = auth.clone();
    state
        .blocking(move |store| {
            auth_c.authorize(store.as_ref(), Some(&pid_c), Action::ReadProject)?;
            Ok(())
        })
        .await?;

    Ok(spawn_inbox_sse_stream(
        state,
        auth,
        Some(pid),
        true,
        query.undelivered_only,
        true,
    ))
}

async fn refresh_agent_listening_telemetry(
    state: &AppState,
    principal_id: &PrincipalId,
    project_id: &ProjectId,
) {
    let pid = principal_id.clone();
    let proj = project_id.clone();
    let store = Arc::clone(&state.storage);
    let res = tokio::task::spawn_blocking(move || {
        let existing = match store.list_telemetry(&proj) {
            Ok(list) => list.into_iter().find(|t| t.principal_id == pid),
            Err(err) => {
                tracing::warn!(
                    principal_id = %pid.0,
                    project_id = %proj.0,
                    error = %err,
                    "failed to read telemetry during SSE listening refresh"
                );
                None
            }
        };
        let delivery_mode = match store.get_project_agent(&proj, &pid) {
            Ok(opt) => opt
                .map(|a| a.delivery_mode)
                .or_else(|| existing.as_ref().map(|t| t.delivery_mode))
                .unwrap_or(DeliveryMode::Push),
            Err(err) => {
                tracing::warn!(
                    principal_id = %pid.0,
                    project_id = %proj.0,
                    error = %err,
                    "failed to look up project agent during SSE listening refresh"
                );
                existing
                    .as_ref()
                    .map(|t| t.delivery_mode)
                    .unwrap_or(DeliveryMode::Push)
            }
        };
        let pid_log = pid.0.clone();
        let proj_log = proj.0.clone();
        let input = match existing {
            Some(prev) => {
                // Preserve `AwaitingApproval` so the 30s SSE keepalive doesn't clobber an active
                // permission wait while `estado wait` is running in the background.
                let is_awaiting = prev.presence_state == PresenceState::AwaitingApproval;
                UpsertTelemetryInput {
                    principal_id: pid,
                    project_id: proj,
                    presence_state: if is_awaiting {
                        PresenceState::AwaitingApproval
                    } else {
                        PresenceState::Listening
                    },
                    delivery_mode,
                    short_term_pct: prev.short_term_pct,
                    short_term_resets_at_ms: prev.short_term_resets_at_ms,
                    long_term_pct: prev.long_term_pct,
                    long_term_resets_at_ms: prev.long_term_resets_at_ms,
                    quota_state: prev.quota_state,
                    current_task_id: prev.current_task_id,
                    approval_summary: if is_awaiting {
                        prev.approval_summary
                    } else {
                        None
                    },
                    approval_since_ms: if is_awaiting {
                        prev.approval_since_ms
                    } else {
                        None
                    },
                    approval_source: if is_awaiting {
                        prev.approval_source
                    } else {
                        None
                    },
                }
            }
            None => UpsertTelemetryInput {
                principal_id: pid,
                project_id: proj,
                presence_state: PresenceState::Listening,
                delivery_mode,
                short_term_pct: None,
                short_term_resets_at_ms: None,
                long_term_pct: None,
                long_term_resets_at_ms: None,
                quota_state: QuotaState::Unknown,
                current_task_id: None,
                approval_summary: None,
                approval_since_ms: None,
                approval_source: None,
            },
        };
        if let Err(err) = store.upsert_telemetry(input) {
            tracing::warn!(
                principal_id = %pid_log,
                project_id = %proj_log,
                error = %err,
                "failed to persist agent listening telemetry"
            );
        }
    })
    .await;
    if let Err(err) = res {
        tracing::warn!(
            principal_id = %principal_id.0,
            project_id = %project_id.0,
            error = %err,
            "agent listening telemetry task failed"
        );
    }
}

async fn mark_agent_offline_on_disconnect(
    state: &AppState,
    principal_id: &PrincipalId,
    project_id: &ProjectId,
    force_offline: bool,
) {
    if state
        .revocations
        .has_active_stream(principal_id, Some(project_id))
    {
        return;
    }
    let pid = principal_id.clone();
    let proj = project_id.clone();
    let store = Arc::clone(&state.storage);
    let res = tokio::task::spawn_blocking(move || {
        let list = match store.list_telemetry(&proj) {
            Ok(list) => list,
            Err(err) => {
                tracing::warn!(
                    principal_id = %pid.0,
                    project_id = %proj.0,
                    error = %err,
                    "failed to read telemetry on agent SSE disconnect"
                );
                return;
            }
        };
        let Some(prev) = list.into_iter().find(|t| t.principal_id == pid) else {
            return;
        };
        if prev.presence_state == PresenceState::Offline {
            return;
        }
        // On normal TCP disconnect, mark `Listening` agents immediately offline (while leaving
        // explicit `Active`/`AwaitingApproval` heartbeats to TTL expiry). On explicit revocation
        // or server shutdown, mark offline unconditionally.
        if !force_offline && prev.presence_state != PresenceState::Listening {
            return;
        }
        let pid_log = pid.0.clone();
        let proj_log = proj.0.clone();
        if let Err(err) = store.upsert_telemetry(UpsertTelemetryInput {
            principal_id: pid,
            project_id: proj,
            presence_state: PresenceState::Offline,
            delivery_mode: prev.delivery_mode,
            short_term_pct: prev.short_term_pct,
            short_term_resets_at_ms: prev.short_term_resets_at_ms,
            long_term_pct: prev.long_term_pct,
            long_term_resets_at_ms: prev.long_term_resets_at_ms,
            quota_state: prev.quota_state,
            current_task_id: prev.current_task_id,
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
        }) {
            tracing::warn!(
                principal_id = %pid_log,
                project_id = %proj_log,
                error = %err,
                "failed to persist offline telemetry on agent disconnect"
            );
        }
    })
    .await;
    if let Err(err) = res {
        tracing::warn!(
            principal_id = %principal_id.0,
            project_id = %project_id.0,
            error = %err,
            "agent offline telemetry task failed"
        );
    }
}

/// Build a principal-scoped, backfill-then-tail SSE stream wired to `RevocationRegistry`.
///
/// Guarantees:
/// 1. Subscribes to `inbox_notifier` BEFORE initial backfill query (zero missed events).
/// 2. Deduplicates emitted items by `item.id` across backfill + live wakeups (and supports
///    `undelivered_only` across reconnects).
/// 3. Terminates cleanly in `<50ms` with distinct `revoked` vs `server_shutdown` events.
/// 4. Refreshes `PresenceState::Listening` telemetry on connect and every 30s for agent streams.
fn spawn_inbox_sse_stream(
    state: AppState,
    auth: AuthContext,
    project_id: Option<ProjectId>,
    mark_delivered: bool,
    undelivered_only: bool,
    refresh_agent_presence: bool,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx_out) = mpsc::channel::<Result<Event, Infallible>>(64);

    // Register with RevocationRegistry & InboxNotifier BEFORE spawning / querying DB.
    let mut guard = state.revocations.register(
        auth.credential.id.clone(),
        auth.principal.id.clone(),
        project_id.clone(),
    );
    let mut notif_rx = state.inbox_notifier.subscribe(&auth.principal.id);
    let principal_id = auth.principal.id;
    let actor_handle = auth.principal.handle;

    tokio::spawn(async move {
        let started_at = tokio::time::Instant::now();
        tracing::info!(
            actor = %format!("@{actor_handle}"),
            project_id = ?project_id.as_ref().map(|p| p.0.as_str()),
            agent_stream = refresh_agent_presence,
            "sse stream connected"
        );

        // Immediately mark agent Listening on stream connect.
        if refresh_agent_presence && let Some(ref pid) = project_id {
            refresh_agent_listening_telemetry(&state, &principal_id, pid).await;
        }

        let mut close_reason = StreamCloseReason::Open;

        // Send an initial SSE comment so HTTP clients see headers flushed immediately.
        let mut connected = tx
            .send(Ok(Event::default().comment("connected")))
            .await
            .is_ok();

        let mut seen_ids: HashSet<String> = HashSet::new();

        // Initial backfill of pending inbox items.
        if connected {
            connected = flush_pending_inbox(
                &state,
                &principal_id,
                project_id.as_ref(),
                mark_delivered,
                undelivered_only,
                &mut seen_ids,
                &tx,
            )
            .await;
        }

        let mut presence_interval = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(30),
            Duration::from_secs(30),
        );
        presence_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        if connected {
            loop {
                tokio::select! {
                    biased;

                    reason = guard.wait_closed() => {
                        close_reason = reason;
                        let ev = match reason {
                            StreamCloseReason::ServerShutdown => Event::default()
                                .event("server_shutdown")
                                .data(r#"{"reason":"server_shutdown"}"#),
                            StreamCloseReason::Revoked | StreamCloseReason::Open => Event::default()
                                .event("revoked")
                                .data(r#"{"reason":"revoked"}"#),
                        };
                        let _ = tx.try_send(Ok(ev));
                        break;
                    }

                    _ = tx.closed() => {
                        break;
                    }

                    _ = presence_interval.tick(), if refresh_agent_presence => {
                        if let Some(ref pid) = project_id {
                            refresh_agent_listening_telemetry(&state, &principal_id, pid).await;
                        }
                    }

                    recv = notif_rx.recv() => {
                        match recv {
                            Ok(_) => {
                                if !flush_pending_inbox(
                                    &state,
                                    &principal_id,
                                    project_id.as_ref(),
                                    mark_delivered,
                                    undelivered_only,
                                    &mut seen_ids,
                                    &tx,
                                ).await {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    actor = %format!("@{actor_handle}"),
                                    project_id = ?project_id.as_ref().map(|p| p.0.as_str()),
                                    skipped,
                                    "sse inbox broadcast lagged; backfilling from storage"
                                );
                                if !flush_pending_inbox(
                                    &state,
                                    &principal_id,
                                    project_id.as_ref(),
                                    mark_delivered,
                                    undelivered_only,
                                    &mut seen_ids,
                                    &tx,
                                ).await {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        }
        // Dropping `guard` here immediately unregisters this stream from `RevocationRegistry`.
        drop(guard);
        let reason_str = match close_reason {
            StreamCloseReason::Open => "client_closed",
            StreamCloseReason::Revoked => "revoked",
            StreamCloseReason::ServerShutdown => "server_shutdown",
        };
        tracing::info!(
            actor = %format!("@{actor_handle}"),
            project_id = ?project_id.as_ref().map(|p| p.0.as_str()),
            agent_stream = refresh_agent_presence,
            reason = reason_str,
            duration_secs = started_at.elapsed().as_secs(),
            "sse stream disconnected"
        );
        if refresh_agent_presence && let Some(ref pid) = project_id {
            let force_offline = close_reason != StreamCloseReason::Open;
            mark_agent_offline_on_disconnect(&state, &principal_id, pid, force_offline).await;
        }
    });

    Sse::new(SseChannelStream { rx: rx_out }).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}

async fn flush_pending_inbox(
    state: &AppState,
    principal_id: &PrincipalId,
    project_id: Option<&ProjectId>,
    mark_delivered: bool,
    undelivered_only: bool,
    seen_ids: &mut HashSet<String>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> bool {
    let pid = principal_id.clone();
    let proj = project_id.cloned();
    let store = Arc::clone(&state.storage);
    let fetched = tokio::task::spawn_blocking(move || {
        store.list_inbox_items(&pid, proj.as_ref(), None, false, 200)
    })
    .await;

    let mut items = match fetched {
        Ok(Ok(items)) => items,
        Ok(Err(err)) => {
            tracing::warn!(
                principal_id = %principal_id.0,
                project_id = ?project_id.map(|p| p.0.as_str()),
                error = %err,
                "sse inbox backfill query failed"
            );
            return true;
        }
        Err(err) => {
            tracing::warn!(
                principal_id = %principal_id.0,
                project_id = ?project_id.map(|p| p.0.as_str()),
                error = %err,
                "sse inbox backfill blocking task failed"
            );
            return true;
        }
    };

    // Emit in chronological order and skip anything already streamed (or already delivered when requested).
    items.sort_by_key(|i| i.created_at_ms);
    let current_ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
    let cleared_ids: Vec<String> = seen_ids
        .iter()
        .filter(|id| !current_ids.contains(*id))
        .cloned()
        .collect();
    if !cleared_ids.is_empty() {
        for id in &cleared_ids {
            seen_ids.remove(id);
        }
        let ev = Event::default()
            .event("inbox_cleared")
            .data(json!({ "ids": cleared_ids }).to_string());
        if tx.send(Ok(ev)).await.is_err() {
            return false;
        }
    }

    let mut newly_delivered: Vec<String> = Vec::new();

    for item in items {
        if undelivered_only && item.delivered_at_ms.is_some() {
            seen_ids.insert(item.id);
            continue;
        }
        if !seen_ids.insert(item.id.clone()) {
            continue;
        }
        let Ok(data) = serde_json::to_string(&item) else {
            continue;
        };
        let ev = Event::default()
            .event("inbox_item")
            .id(item.id.clone())
            .data(data);
        if tx.send(Ok(ev)).await.is_err() {
            return false;
        }
        newly_delivered.push(item.id);
    }

    if !newly_delivered.is_empty() {
        // Signal the end of this backfill/burst so one-shot CLI listeners (`estado wait`)
        // drain every queued item in the burst instead of exiting after only the first frame.
        if tx
            .send(Ok(Event::default().comment("batch_end")))
            .await
            .is_err()
        {
            return false;
        }
        if mark_delivered {
            let store = Arc::clone(&state.storage);
            let now_ms = clock::now_ms();
            let pid_log = principal_id.0.clone();
            let count = newly_delivered.len();
            let res = tokio::task::spawn_blocking(move || {
                store.mark_inbox_delivered(&newly_delivered, now_ms)
            })
            .await;
            match res {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    tracing::warn!(
                        principal_id = %pid_log,
                        count,
                        error = %err,
                        "failed to mark SSE inbox items delivered"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        principal_id = %pid_log,
                        count,
                        error = %err,
                        "mark_inbox_delivered blocking task failed"
                    );
                }
            }
        }
    }

    true
}
