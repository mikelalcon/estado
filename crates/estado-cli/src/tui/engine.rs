//! Multi-server HTTP + live SSE background engine for `estado tui` (#136, #137, #140).
//!
//! Runs completely off the ratatui UI thread:
//! - Loads all configured servers from `~/.estado/v2/servers.json` (can launch from any folder).
//! - Streams live SSE events from `/v1/events/stream?project_id=...` with auto-reconnect across
//!   server restarts and instant snapshot refresh.
//! - Fetches project lists, full 7-view snapshots, capsules, entity chats, room threads, and FTS5
//!   search results over HTTP via `V2Client`.
//! - Holds RAM-only `est_u_` human step-up tokens per server (never written to disk).

use super::actions::{
    TuiAction, begin_human_step_up, execute_action, poll_human_step_up_cancellable,
};
use super::state::{
    AgentRosterWire, CalmInboxWire, CreatedEntity, ProjectMemberWire, SseStatus, TuiOverviewWire,
    TuiProjectSummary, TuiServerInfo, TuiSnapshot,
};
use crate::session::{
    CliError, CliResult, GlobalOpts, ResolvedServer, detect_local_project_binding,
    list_configured_servers, url_encode_query,
};
use estado_client::v2::{SseItem, V2Client, V2ClientError};
use estado_core::clock;
use estado_core::domain::{
    ContextCapsule, Decision, EntityKind, EventEnvelope, Message, Question, Room, SearchHit,
    Thread, ThreadSubscription,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

const EVENTS_LIMIT: usize = 40;
const SSE_BACKOFF_MS: &[u64] = &[250, 500, 1_000, 2_000, 4_000, 8_000];

pub enum EngineCmd {
    SwitchServer {
        server_idx: usize,
        preferred_project: Option<String>,
    },
    SwitchProject {
        project_id: String,
    },
    RefreshNow,
    LoadTaskDetails {
        task_id: String,
    },
    LoadEntityChat {
        entity_kind: EntityKind,
        entity_id: String,
    },
    LoadThread {
        thread_id: String,
    },
    AckInboxItems {
        item_ids: Vec<String>,
    },
    Search {
        query: String,
    },
    ExecuteAction(TuiAction),
    StartHumanStepUp {
        action_hint: String,
        pending_action: Option<TuiAction>,
    },
    CancelHumanStepUp,
    Stop,
}

pub enum EngineEvent {
    ServersLoaded {
        servers: Vec<TuiServerInfo>,
        active_idx: usize,
    },
    ProjectsLoaded {
        server_idx: usize,
        projects: Vec<TuiProjectSummary>,
        active_project_id: Option<String>,
    },
    Snapshot(Box<TuiSnapshot>),
    SseState(SseStatus),
    TaskCapsule {
        task_id: String,
        capsule: Option<Box<ContextCapsule>>,
    },
    ThreadLoaded {
        thread_id: String,
        messages: Vec<Message>,
        subscriptions: Vec<ThreadSubscription>,
    },
    EntityChatLoaded {
        entity_key: String,
        thread_id: String,
        messages: Vec<Message>,
    },
    SearchResults {
        query: String,
        hits: Vec<SearchHit>,
    },
    ActionSucceeded {
        message: String,
    },
    ActionFailed {
        message: String,
    },
    /// A room / thread was created; the UI selects it once a snapshot contains it (#164).
    Created(CreatedEntity),
    HumanStepUpStarted {
        action_hint: String,
        user_code: String,
        verification_uri: String,
    },
    HumanStepUpCompleted {
        server_idx: usize,
        handle: String,
    },
    HumanStepUpFailed {
        error: String,
    },
    /// The RAM human step-up token was rejected (expired) and has been dropped (#169).
    HumanSessionExpired {
        server_idx: usize,
    },
    Error(String),
}

struct ServerSlot {
    info: TuiServerInfo,
    resolved: ResolvedServer,
    /// Ephemeral RAM-only human step-up token (`est_u_`), NEVER written to disk.
    human_token: Option<String>,
}

impl ServerSlot {
    /// Reads and SSE use the long-lived machine credential. The RAM human step-up token
    /// (`est_u_`) expires after 5 minutes; reading with it made every snapshot refresh fail
    /// with a repeating 401 once it lapsed (#169). It is a read fallback only when no machine
    /// credential exists.
    fn read_token(&self) -> Option<&str> {
        self.resolved
            .enroll_token
            .as_deref()
            .or(self.resolved.container_agent_token.as_deref())
            .or(self.human_token.as_deref())
    }

    /// If `err` is a 401 while a human token is held, the step-up has expired: forget it so
    /// the next human-only write prompts again instead of replaying a dead token (#169).
    /// Returns `true` when a token was dropped.
    fn drop_expired_human_token(&mut self, err: &str) -> bool {
        if self.human_token.is_none() || !is_unauthorized(err) {
            return false;
        }
        self.human_token = None;
        self.info.human_handle = None;
        true
    }

    fn write_token(&self, requires_human: bool) -> Option<&str> {
        if requires_human {
            self.human_token.as_deref()
        } else {
            self.human_token
                .as_deref()
                .or(self.resolved.container_agent_token.as_deref())
                .or(self.resolved.enroll_token.as_deref())
        }
    }
}

/// Server rejected the credential itself (`HTTP 401 …`), as opposed to a 403 permission gap.
fn is_unauthorized(err: &str) -> bool {
    err.starts_with("HTTP 401")
}

enum InternalMsg {
    Cmd(EngineCmd),
    SseWakeup,
    SseStatus(SseStatus),
    HumanStepUpDone {
        server_idx: usize,
        token: String,
        handle: String,
        pending_action: Option<TuiAction>,
    },
    HumanStepUpErr(String),
}

pub struct TuiEngineHandle {
    pub cmd_tx: Sender<EngineCmd>,
    pub event_rx: Receiver<EngineEvent>,
}

pub fn spawn_engine(opts: GlobalOpts, refresh_secs: u64) -> CliResult<TuiEngineHandle> {
    let configured = list_configured_servers()?;
    if configured.is_empty() {
        return Err(CliError::msg(
            "no Estado servers configured — run `estado login` (local) or `estado login https://...` first",
        ));
    }

    let local_binding = detect_local_project_binding(opts.dir.as_deref());
    let mut slots: Vec<ServerSlot> = configured
        .into_iter()
        .map(|(entry, resolved, is_default)| ServerSlot {
            info: TuiServerInfo {
                name: entry.name,
                server_url: resolved.server_url.clone(),
                owner_handle: entry.owner_handle,
                is_default,
                human_handle: None,
            },
            resolved,
            human_token: None,
        })
        .collect();

    // Pick initial server: --server > ESTADO_SERVER > local .estado/project.json server_url > default > 0.
    let env_server = std::env::var("ESTADO_SERVER")
        .or_else(|_| std::env::var("ESTADO_URL"))
        .ok()
        .filter(|s| !s.trim().is_empty());
    let wanted_server = opts
        .server
        .as_deref()
        .or(env_server.as_deref())
        .or_else(|| local_binding.as_ref().and_then(|(u, _, _)| u.as_deref()));

    let initial_server_idx = wanted_server
        .and_then(|w| {
            let clean = w.trim().trim_end_matches('/');
            slots.iter().position(|s| {
                s.info.name.eq_ignore_ascii_case(clean)
                    || s.info
                        .server_url
                        .trim_end_matches('/')
                        .eq_ignore_ascii_case(clean)
            })
        })
        .or_else(|| slots.iter().position(|s| s.info.is_default))
        .unwrap_or(0);

    let preferred_project = opts
        .project
        .clone()
        .or_else(|| {
            std::env::var("ESTADO_PROJECT")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| local_binding.as_ref().map(|(_, pid, _)| pid.clone()));

    let (cmd_tx, cmd_rx) = mpsc::channel::<EngineCmd>();
    let (event_tx, event_rx) = mpsc::channel::<EngineEvent>();
    let (int_tx, int_rx) = mpsc::channel::<InternalMsg>();

    // Forward external EngineCmd into unified internal channel.
    let fwd_tx = int_tx.clone();
    thread::spawn(move || {
        while let Ok(cmd) = cmd_rx.recv() {
            let is_stop = matches!(cmd, EngineCmd::Stop);
            if fwd_tx.send(InternalMsg::Cmd(cmd)).is_err() || is_stop {
                break;
            }
        }
    });

    let poll_interval = Duration::from_secs(refresh_secs.max(2));
    thread::spawn(move || {
        let mut active_server_idx = initial_server_idx;
        let mut active_project_id: Option<String> = None;
        let mut sse_cancel: Option<Arc<AtomicBool>> = None;
        let mut step_up_cancel: Option<Arc<AtomicBool>> = None;

        let _ = event_tx.send(EngineEvent::ServersLoaded {
            servers: slots.iter().map(|s| s.info.clone()).collect(),
            active_idx: active_server_idx,
        });

        // Initial load of projects + snapshot + live SSE stream.
        load_server_and_project(
            &slots,
            active_server_idx,
            preferred_project.as_deref(),
            &mut active_project_id,
            &mut sse_cancel,
            &int_tx,
            &event_tx,
        );

        loop {
            match int_rx.recv_timeout(poll_interval) {
                Ok(InternalMsg::Cmd(EngineCmd::Stop)) | Err(RecvTimeoutError::Disconnected) => {
                    if let Some(c) = sse_cancel.take() {
                        c.store(true, Ordering::Relaxed);
                    }
                    if let Some(c) = step_up_cancel.take() {
                        c.store(true, Ordering::Relaxed);
                    }
                    break;
                }
                Ok(InternalMsg::Cmd(EngineCmd::SwitchServer {
                    server_idx,
                    preferred_project: pref,
                })) => {
                    if server_idx < slots.len() {
                        active_server_idx = server_idx;
                        load_server_and_project(
                            &slots,
                            active_server_idx,
                            pref.as_deref(),
                            &mut active_project_id,
                            &mut sse_cancel,
                            &int_tx,
                            &event_tx,
                        );
                    }
                }
                Ok(InternalMsg::Cmd(EngineCmd::SwitchProject { project_id })) => {
                    active_project_id = Some(project_id.clone());
                    restart_sse(
                        &slots[active_server_idx],
                        &project_id,
                        &mut sse_cancel,
                        &int_tx,
                    );
                    refresh_active_snapshot(&slots[active_server_idx], &project_id, &event_tx);
                }
                Ok(InternalMsg::Cmd(EngineCmd::RefreshNow)) | Ok(InternalMsg::SseWakeup) => {
                    // Drain any stacked SSE wakeups so bursts coalesce into 1 clean fetch.
                    while let Ok(next) = int_rx.try_recv() {
                        match next {
                            InternalMsg::SseWakeup => continue,
                            InternalMsg::SseStatus(st) => {
                                let _ = event_tx.send(EngineEvent::SseState(st));
                            }
                            other => {
                                // Re-queue non-wakeup messages cleanly.
                                let _ = int_tx.send(other);
                                break;
                            }
                        }
                    }
                    if let Some(ref pid) = active_project_id {
                        refresh_active_snapshot(&slots[active_server_idx], pid, &event_tx);
                    }
                }
                Ok(InternalMsg::SseStatus(st)) => {
                    let _ = event_tx.send(EngineEvent::SseState(st));
                }
                Ok(InternalMsg::Cmd(EngineCmd::LoadTaskDetails { task_id })) => {
                    if let Some(ref pid) = active_project_id
                        && let Some(tok) = slots[active_server_idx].read_token()
                    {
                        let client = &slots[active_server_idx].resolved.client;
                        let capsule = fetch_task_capsule(client, tok, pid, &task_id).map(Box::new);
                        let _ = event_tx.send(EngineEvent::TaskCapsule {
                            task_id: task_id.clone(),
                            capsule,
                        });
                        send_entity_chat(
                            &event_tx,
                            format!("task:{task_id}"),
                            fetch_entity_chat(client, tok, pid, EntityKind::Task, &task_id),
                        );
                    }
                }
                Ok(InternalMsg::Cmd(EngineCmd::LoadEntityChat {
                    entity_kind,
                    entity_id,
                })) => {
                    if let Some(ref pid) = active_project_id
                        && let Some(tok) = slots[active_server_idx].read_token()
                    {
                        let client = &slots[active_server_idx].resolved.client;
                        send_entity_chat(
                            &event_tx,
                            format!("{}:{entity_id}", entity_kind.as_str()),
                            fetch_entity_chat(client, tok, pid, entity_kind, &entity_id),
                        );
                    }
                }
                Ok(InternalMsg::Cmd(EngineCmd::LoadThread { thread_id })) => {
                    if let Some(ref pid) = active_project_id
                        && let Some(tok) = slots[active_server_idx].read_token()
                    {
                        let client = &slots[active_server_idx].resolved.client;
                        if let Ok((messages, subscriptions)) =
                            fetch_thread_messages(client, tok, pid, &thread_id)
                        {
                            let _ = event_tx.send(EngineEvent::ThreadLoaded {
                                thread_id,
                                messages,
                                subscriptions,
                            });
                        }
                    }
                }
                Ok(InternalMsg::Cmd(EngineCmd::AckInboxItems { item_ids })) => {
                    if !item_ids.is_empty()
                        && let Some(tok) = slots[active_server_idx].read_token()
                    {
                        let client = &slots[active_server_idx].resolved.client;
                        let mut any_ok = false;
                        for id in item_ids {
                            if client
                                .request_json(
                                    "POST",
                                    &format!("/v1/inbox/{id}/ack"),
                                    Some(tok),
                                    None,
                                    None,
                                )
                                .is_ok()
                            {
                                any_ok = true;
                            }
                        }
                        if any_ok && let Some(ref pid) = active_project_id {
                            refresh_active_snapshot(&slots[active_server_idx], pid, &event_tx);
                        }
                    }
                }
                Ok(InternalMsg::Cmd(EngineCmd::Search { query })) => {
                    if let Some(ref pid) = active_project_id
                        && let Some(tok) = slots[active_server_idx].read_token()
                    {
                        let hits = fetch_search(
                            &slots[active_server_idx].resolved.client,
                            tok,
                            pid,
                            &query,
                        )
                        .unwrap_or_default();
                        let _ = event_tx.send(EngineEvent::SearchResults { query, hits });
                    }
                }
                Ok(InternalMsg::Cmd(EngineCmd::ExecuteAction(action))) => {
                    let Some(ref pid) = active_project_id else {
                        let _ = event_tx.send(EngineEvent::ActionFailed {
                            message: "No active project selected".into(),
                        });
                        continue;
                    };
                    let slot = &slots[active_server_idx];
                    let needs_human = action.requires_human_step_up();
                    let Some(tok) = slot.write_token(needs_human) else {
                        // Automatically trigger RAM-only human step-up and replay action upon approval!
                        let hint = action.human_action_hint();
                        spawn_human_step_up(
                            &slot.resolved.client,
                            active_server_idx,
                            hint,
                            Some(action),
                            &mut step_up_cancel,
                            &int_tx,
                            &event_tx,
                        );
                        continue;
                    };
                    let mut expired_human: Option<String> = None;
                    match execute_action(&slot.resolved.client, pid, tok, &action) {
                        Ok(outcome) => {
                            let _ = event_tx.send(EngineEvent::ActionSucceeded {
                                message: outcome.message,
                            });
                            // Before the refresh below, so the UI selects it from that snapshot.
                            if let Some(created) = outcome.created {
                                let _ = event_tx.send(EngineEvent::Created(created));
                            }
                            refresh_active_snapshot(slot, pid, &event_tx);
                            if let TuiAction::PostThreadMessage { ref thread_id, .. } = action
                                && let Ok((messages, subscriptions)) = fetch_thread_messages(
                                    &slot.resolved.client,
                                    tok,
                                    pid,
                                    thread_id,
                                )
                            {
                                let _ = event_tx.send(EngineEvent::ThreadLoaded {
                                    thread_id: thread_id.clone(),
                                    messages,
                                    subscriptions,
                                });
                            }
                            if let TuiAction::PostEntityMessage {
                                entity_kind,
                                ref entity_id,
                                ..
                            } = action
                            {
                                send_entity_chat(
                                    &event_tx,
                                    format!("{}:{entity_id}", entity_kind.as_str()),
                                    fetch_entity_chat(
                                        &slot.resolved.client,
                                        tok,
                                        pid,
                                        entity_kind,
                                        entity_id,
                                    ),
                                );
                            }
                        }
                        Err(err) if slot.human_token.is_some() && is_unauthorized(&err.message) => {
                            // The 5-minute RAM human session lapsed (#169). Say so once and
                            // replay the action: it runs on the machine credential, or asks for
                            // a fresh step-up if it is human-only. No token left, so no loop.
                            let _ = event_tx.send(EngineEvent::HumanSessionExpired {
                                server_idx: active_server_idx,
                            });
                            let _ = int_tx.send(InternalMsg::Cmd(EngineCmd::ExecuteAction(action)));
                            expired_human = Some(err.message);
                        }
                        Err(err) => {
                            // If a spawner token was rejected for a write (403), offer automatic human step-up!
                            if slot.human_token.is_none()
                                && (err.message.contains("403")
                                    || err.message.contains("forbidden")
                                    || err.message.contains("human"))
                            {
                                let hint = action.human_action_hint();
                                spawn_human_step_up(
                                    &slot.resolved.client,
                                    active_server_idx,
                                    hint,
                                    Some(action),
                                    &mut step_up_cancel,
                                    &int_tx,
                                    &event_tx,
                                );
                            } else {
                                let _ = event_tx.send(EngineEvent::ActionFailed {
                                    message: err.message,
                                });
                            }
                        }
                    }
                    if let Some(err) = expired_human {
                        slots[active_server_idx].drop_expired_human_token(&err);
                    }
                }
                Ok(InternalMsg::Cmd(EngineCmd::StartHumanStepUp {
                    action_hint,
                    pending_action,
                })) => {
                    spawn_human_step_up(
                        &slots[active_server_idx].resolved.client,
                        active_server_idx,
                        action_hint,
                        pending_action,
                        &mut step_up_cancel,
                        &int_tx,
                        &event_tx,
                    );
                }
                Ok(InternalMsg::Cmd(EngineCmd::CancelHumanStepUp)) => {
                    if let Some(c) = step_up_cancel.take() {
                        c.store(true, Ordering::Relaxed);
                    }
                }
                Ok(InternalMsg::HumanStepUpDone {
                    server_idx,
                    token,
                    handle,
                    pending_action,
                }) => {
                    if let Some(slot) = slots.get_mut(server_idx) {
                        slot.human_token = Some(token);
                        slot.info.human_handle = Some(handle.clone());
                    }
                    let _ = event_tx.send(EngineEvent::HumanStepUpCompleted { server_idx, handle });
                    if let Some(act) = pending_action {
                        let _ = int_tx.send(InternalMsg::Cmd(EngineCmd::ExecuteAction(act)));
                    } else if let Some(ref pid) = active_project_id {
                        refresh_active_snapshot(&slots[active_server_idx], pid, &event_tx);
                    }
                }
                Ok(InternalMsg::HumanStepUpErr(error)) => {
                    let _ = event_tx.send(EngineEvent::HumanStepUpFailed { error });
                }
                Err(RecvTimeoutError::Timeout) => {
                    // Fallback periodic refresh even when SSE is idle.
                    if let Some(ref pid) = active_project_id {
                        refresh_active_snapshot(&slots[active_server_idx], pid, &event_tx);
                    }
                }
            }
        }
    });

    Ok(TuiEngineHandle { cmd_tx, event_rx })
}

fn spawn_human_step_up(
    client: &V2Client,
    server_idx: usize,
    action_hint: String,
    pending_action: Option<TuiAction>,
    step_up_cancel: &mut Option<Arc<AtomicBool>>,
    int_tx: &Sender<InternalMsg>,
    event_tx: &Sender<EngineEvent>,
) {
    if let Some(prev) = step_up_cancel.take() {
        prev.store(true, Ordering::Relaxed);
    }
    match begin_human_step_up(client, &action_hint) {
        Ok(started) => {
            let _ = event_tx.send(EngineEvent::HumanStepUpStarted {
                action_hint,
                user_code: started.user_code.clone(),
                verification_uri: started.verification_uri.clone(),
            });
            let cancel = Arc::new(AtomicBool::new(false));
            *step_up_cancel = Some(Arc::clone(&cancel));
            let client_c = client.clone();
            let int_c = int_tx.clone();
            thread::spawn(move || {
                match poll_human_step_up_cancellable(&client_c, &started, &cancel) {
                    Ok((token, handle)) => {
                        let _ = int_c.send(InternalMsg::HumanStepUpDone {
                            server_idx,
                            token,
                            handle,
                            pending_action,
                        });
                    }
                    Err(err) => {
                        if !cancel.load(Ordering::Relaxed) {
                            let _ = int_c.send(InternalMsg::HumanStepUpErr(err.message));
                        }
                    }
                }
            });
        }
        Err(err) => {
            let _ = event_tx.send(EngineEvent::HumanStepUpFailed { error: err.message });
        }
    }
}

fn load_server_and_project(
    slots: &[ServerSlot],
    server_idx: usize,
    preferred_project: Option<&str>,
    active_project_id: &mut Option<String>,
    sse_cancel: &mut Option<Arc<AtomicBool>>,
    int_tx: &Sender<InternalMsg>,
    event_tx: &Sender<EngineEvent>,
) {
    let slot = &slots[server_idx];
    let Some(tok) = slot.read_token() else {
        let _ = event_tx.send(EngineEvent::Error(format!(
            "No token configured for server {}",
            slot.info.name
        )));
        return;
    };

    let projects = match fetch_project_summaries(&slot.resolved.client, tok) {
        Ok(list) => list,
        Err(err) => {
            let _ = event_tx.send(EngineEvent::Error(format!(
                "Failed to load projects from {}: {}",
                slot.info.name, err.message
            )));
            return;
        }
    };

    let chosen_id = preferred_project
        .and_then(|wanted| {
            projects
                .iter()
                .find(|p| p.project.id.0 == wanted || p.project.slug.eq_ignore_ascii_case(wanted))
                .map(|p| p.project.id.0.clone())
        })
        .or_else(|| projects.first().map(|p| p.project.id.0.clone()));

    *active_project_id = chosen_id.clone();
    let _ = event_tx.send(EngineEvent::ProjectsLoaded {
        server_idx,
        projects,
        active_project_id: chosen_id.clone(),
    });

    if let Some(ref pid) = chosen_id {
        restart_sse(slot, pid, sse_cancel, int_tx);
        refresh_active_snapshot(slot, pid, event_tx);
    }
}

fn restart_sse(
    slot: &ServerSlot,
    project_id: &str,
    sse_cancel: &mut Option<Arc<AtomicBool>>,
    int_tx: &Sender<InternalMsg>,
) {
    if let Some(prev) = sse_cancel.take() {
        prev.store(true, Ordering::Relaxed);
    }
    let Some(token) = slot.read_token().map(String::from) else {
        return;
    };
    let cancel = Arc::new(AtomicBool::new(false));
    *sse_cancel = Some(Arc::clone(&cancel));
    let client = slot.resolved.client.clone();
    let pid = project_id.to_string();
    let tx = int_tx.clone();

    thread::spawn(move || {
        let path = format!("/v1/events/stream?project_id={}", url_encode_query(&pid));
        let mut backoff_idx = 0usize;
        let mut last_event_id: Option<String> = None;

        while !cancel.load(Ordering::Relaxed) {
            let _ = tx.send(InternalMsg::SseStatus(if backoff_idx == 0 {
                SseStatus::Connecting
            } else {
                SseStatus::Reconnecting("reconnecting…".into())
            }));

            match client.stream_sse_with_timeout(
                &path,
                Some(&token),
                last_event_id.as_deref(),
                Duration::from_secs(20),
            ) {
                Ok(mut stream) => {
                    backoff_idx = 0;
                    let _ = tx.send(InternalMsg::SseStatus(SseStatus::Connected));
                    while !cancel.load(Ordering::Relaxed) {
                        match stream.next_item() {
                            Ok(SseItem::Frame(frame)) => {
                                if let Some(id) = frame.id {
                                    last_event_id = Some(id);
                                }
                                if frame.event == "server_shutdown" {
                                    let _ = tx.send(InternalMsg::SseStatus(
                                        SseStatus::Reconnecting("server restarting…".into()),
                                    ));
                                    break;
                                }
                                let _ = tx.send(InternalMsg::SseWakeup);
                            }
                            Ok(SseItem::Comment(_)) | Ok(SseItem::Timeout) => {}
                            Ok(SseItem::Eof) => break,
                            Err(V2ClientError::AuthRejected { status, .. }) => {
                                let _ = tx.send(InternalMsg::SseStatus(SseStatus::Reconnecting(
                                    format!("auth {status}"),
                                )));
                                return;
                            }
                            Err(_) => break,
                        }
                    }
                }
                Err(V2ClientError::AuthRejected { status, .. }) => {
                    let _ = tx.send(InternalMsg::SseStatus(SseStatus::Reconnecting(format!(
                        "auth {status}"
                    ))));
                    return;
                }
                Err(err) => {
                    let _ = tx.send(InternalMsg::SseStatus(SseStatus::Reconnecting(
                        err.to_string(),
                    )));
                }
            }

            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let base = SSE_BACKOFF_MS[backoff_idx.min(SSE_BACKOFF_MS.len() - 1)];
            backoff_idx = (backoff_idx + 1).min(SSE_BACKOFF_MS.len() - 1);
            let jitter = (clock::now_ms().unsigned_abs() % 25) * base / 100;
            let sleep_ms = base + jitter;
            let mut slept = 0u64;
            while slept < sleep_ms && !cancel.load(Ordering::Relaxed) {
                let step = (sleep_ms - slept).min(150);
                thread::sleep(Duration::from_millis(step));
                slept += step;
            }
        }
    });
}

fn refresh_active_snapshot(slot: &ServerSlot, project_id: &str, event_tx: &Sender<EngineEvent>) {
    let Some(tok) = slot.read_token() else {
        return;
    };
    match fetch_snapshot(&slot.resolved.client, tok, project_id) {
        Ok(snap) => {
            let _ = event_tx.send(EngineEvent::Snapshot(Box::new(snap)));
        }
        Err(err) => {
            let _ = event_tx.send(EngineEvent::Error(err.message));
        }
    }
}

fn fetch_project_summaries(client: &V2Client, token: &str) -> CliResult<Vec<TuiProjectSummary>> {
    let (_, val) = client.request_json("GET", "/v1/projects", Some(token), None, None)?;
    serde_json::from_value(val).map_err(|e| CliError::msg(format!("parse projects: {e}")))
}

fn fetch_snapshot(client: &V2Client, token: &str, pid: &str) -> CliResult<TuiSnapshot> {
    let (_, ov_val) = client.request_json(
        "GET",
        &format!("/v1/projects/{pid}/overview"),
        Some(token),
        None,
        None,
    )?;
    let overview: TuiOverviewWire = serde_json::from_value(ov_val)
        .map_err(|e| CliError::msg(format!("parse overview: {e}")))?;

    let questions: Vec<Question> = client
        .request_json(
            "GET",
            &format!("/v1/projects/{pid}/questions"),
            Some(token),
            None,
            None,
        )
        .ok()
        .and_then(|(_, v)| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let decisions: Vec<Decision> = client
        .request_json(
            "GET",
            &format!("/v1/projects/{pid}/decisions"),
            Some(token),
            None,
            None,
        )
        .ok()
        .and_then(|(_, v)| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let agents: Vec<AgentRosterWire> = client
        .request_json(
            "GET",
            &format!("/v1/projects/{pid}/agents"),
            Some(token),
            None,
            None,
        )
        .ok()
        .and_then(|(_, v)| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let events: Vec<EventEnvelope> = client
        .request_json(
            "GET",
            &format!("/v1/projects/{pid}/events?limit={EVENTS_LIMIT}&order=desc"),
            Some(token),
            None,
            None,
        )
        .ok()
        .and_then(|(_, v)| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let inbox: CalmInboxWire = client
        .request_json(
            "GET",
            &format!("/v1/inbox?project_id={}", url_encode_query(pid)),
            Some(token),
            None,
            None,
        )
        .ok()
        .and_then(|(_, v)| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let rooms: Vec<Room> = client
        .request_json(
            "GET",
            &format!("/v1/projects/{pid}/rooms"),
            Some(token),
            None,
            None,
        )
        .ok()
        .and_then(|(_, v)| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let threads: Vec<Thread> = client
        .request_json(
            "GET",
            &format!("/v1/projects/{pid}/threads"),
            Some(token),
            None,
            None,
        )
        .ok()
        .and_then(|(_, v)| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let mut member_handles: HashMap<String, String> = HashMap::new();
    // Resolve the logged-in principal's own @handle via /v1/auth/me so human handles
    // never show as raw `prn_...` IDs in Rooms `Subscribed:` strips or messages (#149).
    if let Ok((_, me_val)) = client.request_json("GET", "/v1/auth/me", Some(token), None, None)
        && let Some(prn) = me_val.get("principal")
        && let (Some(pid_str), Some(handle)) = (
            prn.get("id").and_then(|v| v.as_str()),
            prn.get("handle").and_then(|v| v.as_str()),
        )
        && !handle.trim().is_empty()
    {
        member_handles.insert(pid_str.to_string(), handle.to_string());
    }
    if let Ok((_, mv)) = client.request_json(
        "GET",
        &format!("/v1/projects/{pid}/members"),
        Some(token),
        None,
        None,
    ) && let Ok(members) = serde_json::from_value::<Vec<ProjectMemberWire>>(mv)
    {
        for m in members {
            if let Some(h) = m.handle {
                member_handles.insert(m.principal_id, h);
            }
        }
    }
    // Harvest any additional principal_id -> handle pairs carried in inbox payloads.
    for item in inbox
        .blocking
        .iter()
        .chain(inbox.ready_fyi.iter())
        .chain(inbox.background.iter())
    {
        for (id_key, handle_key) in [
            ("author_principal_id", "author_handle"),
            ("asked_by", "asked_by_handle"),
        ] {
            if let (Some(id), Some(h)) = (
                item.payload.get(id_key).and_then(|v| v.as_str()),
                item.payload.get(handle_key).and_then(|v| v.as_str()),
            ) && !h.trim().is_empty()
            {
                member_handles
                    .entry(id.to_string())
                    .or_insert_with(|| h.trim_start_matches('@').to_string());
            }
        }
    }

    Ok(TuiSnapshot {
        project: overview.project,
        milestones: overview.milestones,
        epics: overview.epics,
        tasks: overview.tasks,
        metrics: overview.metrics,
        questions,
        decisions,
        agents,
        events,
        inbox,
        rooms,
        threads,
        member_handles,
        fetched_at_ms: clock::now_ms(),
    })
}

fn fetch_task_capsule(
    client: &V2Client,
    token: &str,
    pid: &str,
    task_id: &str,
) -> Option<ContextCapsule> {
    let (_, val) = client
        .request_json(
            "GET",
            &format!("/v1/projects/{pid}/capsules/task/{task_id}"),
            Some(token),
            None,
            None,
        )
        .ok()?;
    if val.is_null() {
        return None;
    }
    serde_json::from_value(val).ok()
}

fn fetch_thread_messages(
    client: &V2Client,
    token: &str,
    pid: &str,
    thread_id: &str,
) -> CliResult<(Vec<Message>, Vec<ThreadSubscription>)> {
    let (_, mv) = client.request_json(
        "GET",
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        Some(token),
        None,
        None,
    )?;
    let messages: Vec<Message> = serde_json::from_value(mv).unwrap_or_default();
    let subs: Vec<ThreadSubscription> = client
        .request_json(
            "GET",
            &format!("/v1/projects/{pid}/threads/{thread_id}/subscriptions"),
            Some(token),
            None,
            None,
        )
        .ok()
        .and_then(|(_, v)| serde_json::from_value(v).ok())
        .unwrap_or_default();
    Ok((messages, subs))
}

/// Most recent existing discussion thread for an entity (task / question / decision).
fn find_entity_thread_id(threads: &[Thread], kind: EntityKind, entity_id: &str) -> Option<String> {
    threads
        .iter()
        .filter(|t| t.entity_kind == Some(kind) && t.entity_id.as_deref() == Some(entity_id))
        .max_by_key(|t| t.last_message_at_ms.unwrap_or(t.created_at_ms))
        .map(|t| t.id.0.clone())
}

/// Read-only discussion load: find the entity's existing thread and list its messages.
///
/// Must NOT call `POST .../entities/{kind}/{id}/thread` (ensure_entity_thread): that needs
/// `WriteWorkItems`, which the TUI's default read credential (`est_e_` spawner) lacks, so the
/// load failed and the discussion sat on "Loading…" forever (#148). The thread is created on
/// first post by `TuiAction::PostEntityMessage` (write path with human step-up).
/// Returns an empty thread id when no discussion exists yet.
fn fetch_entity_chat(
    client: &V2Client,
    token: &str,
    pid: &str,
    kind: EntityKind,
    entity_id: &str,
) -> CliResult<(String, Vec<Message>)> {
    let (_, tv) = client.request_json(
        "GET",
        &format!("/v1/projects/{pid}/threads"),
        Some(token),
        None,
        None,
    )?;
    let threads: Vec<Thread> =
        serde_json::from_value(tv).map_err(|e| CliError::msg(format!("parse threads: {e}")))?;
    let Some(tid) = find_entity_thread_id(&threads, kind, entity_id) else {
        return Ok((String::new(), Vec::new()));
    };
    let (msgs, _) = fetch_thread_messages(client, token, pid, &tid)?;
    Ok((tid, msgs))
}

/// Deliver a discussion load result. Failures still resolve the panel (empty) and raise an
/// error banner instead of leaving it on "Loading…".
fn send_entity_chat(
    event_tx: &Sender<EngineEvent>,
    entity_key: String,
    result: CliResult<(String, Vec<Message>)>,
) {
    match result {
        Ok((thread_id, messages)) => {
            let _ = event_tx.send(EngineEvent::EntityChatLoaded {
                entity_key,
                thread_id,
                messages,
            });
        }
        Err(err) => {
            let _ = event_tx.send(EngineEvent::EntityChatLoaded {
                entity_key,
                thread_id: String::new(),
                messages: Vec::new(),
            });
            let _ = event_tx.send(EngineEvent::Error(format!(
                "Couldn't load discussion: {}",
                err.message
            )));
        }
    }
}

fn fetch_search(
    client: &V2Client,
    token: &str,
    pid: &str,
    query: &str,
) -> CliResult<Vec<SearchHit>> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let (_, val) = client.request_json(
        "GET",
        &format!(
            "/v1/projects/{pid}/search?q={}&limit=20",
            url_encode_query(query.trim())
        ),
        Some(token),
        None,
        None,
    )?;
    Ok(serde_json::from_value(val).unwrap_or_default())
}

#[cfg(test)]
mod auth_tests {
    use super::{ServerSlot, is_unauthorized};
    use crate::session::ResolvedServer;
    use crate::tui::state::TuiServerInfo;
    use estado_client::v2::V2Client;

    const EXPIRED_401: &str = "HTTP 401 (unauthorized): invalid, expired, or revoked credential";

    /// Placeholder credentials only: these strings are never valid tokens.
    fn slot(enroll: Option<&str>, human: Option<&str>) -> ServerSlot {
        let url = "http://127.0.0.1:7421";
        ServerSlot {
            info: TuiServerInfo {
                name: "local".into(),
                server_url: url.into(),
                owner_handle: "maya".into(),
                is_default: true,
                human_handle: human.map(|_| "maya".into()),
            },
            resolved: ResolvedServer {
                server_url: url.into(),
                enroll_token: enroll.map(String::from),
                client: V2Client::new(url, None, true).expect("client"),
                container_agent_token: None,
            },
            human_token: human.map(String::from),
        }
    }

    /// #169: the RAM `est_u_` step-up token lives 5 minutes; reads and SSE must keep using the
    /// long-lived machine credential so they never start failing once it expires.
    #[test]
    fn reads_use_machine_credential_even_with_a_human_token() {
        let s = slot(Some("est_e_placeholder"), Some("est_u_placeholder"));
        assert_eq!(s.read_token(), Some("est_e_placeholder"));
        // Writes still prefer the human session while it is alive.
        assert_eq!(s.write_token(false), Some("est_u_placeholder"));
        assert_eq!(s.write_token(true), Some("est_u_placeholder"));
        // With no machine credential at all, the human token is the only way to read.
        assert_eq!(
            slot(None, Some("est_u_placeholder")).read_token(),
            Some("est_u_placeholder")
        );
    }

    /// #169: a 401 while a human token is held means the step-up expired: drop it (once) so
    /// the next write re-prompts instead of replaying the dead token forever.
    #[test]
    fn unauthorized_drops_expired_human_token_once() {
        assert!(is_unauthorized(EXPIRED_401));
        assert!(!is_unauthorized(
            "HTTP 403 (forbidden): human step-up required"
        ));

        let mut s = slot(Some("est_e_placeholder"), Some("est_u_placeholder"));
        assert!(!s.drop_expired_human_token("HTTP 500: boom"));
        assert!(s.human_token.is_some());
        assert!(s.drop_expired_human_token(EXPIRED_401));
        assert!(s.human_token.is_none());
        assert!(s.info.human_handle.is_none());
        assert_eq!(s.write_token(false), Some("est_e_placeholder"));
        assert_eq!(
            s.write_token(true),
            None,
            "human write now needs a fresh step-up"
        );
        // Nothing left to drop: a second 401 is a real auth failure, not an expiry.
        assert!(!s.drop_expired_human_token(EXPIRED_401));
    }
}

#[cfg(test)]
mod tests {
    use super::find_entity_thread_id;
    use estado_core::domain::{EntityKind, Thread, ThreadScopeKind, ThreadStatus};
    use estado_core::ids::{ProjectId, ThreadId};

    fn thread(id: &str, kind: Option<EntityKind>, entity: Option<&str>, last: i64) -> Thread {
        Thread {
            id: ThreadId(id.into()),
            project_id: ProjectId("prj_1".into()),
            scope_kind: if kind.is_some() {
                ThreadScopeKind::Entity
            } else {
                ThreadScopeKind::Room
            },
            room_id: None,
            entity_kind: kind,
            entity_id: entity.map(String::from),
            title: String::new(),
            root_message_id: None,
            promoted_entity_kind: None,
            promoted_entity_id: None,
            status: ThreadStatus::Open,
            next_msg_seq: 1,
            created_by: None,
            created_at_ms: 0,
            updated_at_ms: 0,
            last_message_at_ms: Some(last),
        }
    }

    #[test]
    fn finds_existing_entity_thread_without_creating_one() {
        let threads = vec![
            thread("thr_room", None, None, 50),
            thread("thr_task", Some(EntityKind::Task), Some("qst_74"), 60),
            thread("thr_q_old", Some(EntityKind::Question), Some("qst_74"), 10),
            thread("thr_q_new", Some(EntityKind::Question), Some("qst_74"), 40),
        ];
        assert_eq!(
            find_entity_thread_id(&threads, EntityKind::Question, "qst_74").as_deref(),
            Some("thr_q_new"),
            "matches kind + id, most recent wins"
        );
        assert_eq!(
            find_entity_thread_id(&threads, EntityKind::Decision, "dec_1"),
            None,
            "no thread yet: nothing to load (and nothing is created)"
        );
    }
}
