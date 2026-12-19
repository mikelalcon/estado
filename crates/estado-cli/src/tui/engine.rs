//! Multi-server HTTP + live SSE background engine for `estado tui` (#136, #137, #140, #160).
//!
//! Runs completely off the ratatui UI thread, and no kind of work waits behind another (#160):
//! - **Control** thread: owns the server slots (including the RAM-only `est_u_` human step-up
//!   token), the active server / project and the view generation. It only routes messages and
//!   never waits on HTTP.
//! - **Refresh** worker: builds project snapshots, running the ~10 independent GETs of one
//!   snapshot in parallel. Requests that arrive while one is in flight coalesce into exactly
//!   one more run. Each result carries the view generation it was asked under and is dropped
//!   if the user has since switched server or project.
//! - **Interactive** worker: actions, inbox acks and navigation loads (thread, task details,
//!   entity chat) in FIFO order, so a slow refresh never delays them and their results keep
//!   the order the UI asked for them in.
//! - **Search** worker: debounces QuickJump server search by 150 ms; a result is shown only if
//!   no newer query was typed meanwhile.
//! - **SSE** thread per project: streams `/v1/events/stream?project_id=...` with backoff across
//!   server restarts, fires one catch-up refresh after every reconnect, and stops for good
//!   (telling the UI) when the credential is rejected (401/403).
//! - Loads all configured servers from `~/.estado/v2/servers.json` (can launch from any folder).

use super::actions::{
    ActionId, TuiAction, begin_human_step_up, execute_action, poll_human_step_up_cancellable,
};
use super::state::{
    AgentRosterWire, CalmInboxWire, CreatedEntity, ProjectMemberWire, SseStatus, TuiArtifactWire,
    TuiOverviewWire, TuiProjectSummary, TuiServerInfo, TuiSnapshot,
};
use crate::session::{
    CliError, CliResult, GlobalOpts, ResolvedServer, detect_local_project_binding,
    list_configured_servers, url_encode_query,
};
use estado_client::v2::{SseItem, V2Client, V2ClientError};
use estado_core::clock;
use estado_core::domain::{
    ContextCapsule, Decision, EntityKind, EventEnvelope, Message, PickHistoryEntry, Question, Room,
    SearchHit, Thread, ThreadSubscription,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

const EVENTS_LIMIT: usize = 40;
const SSE_BACKOFF_MS: &[u64] = &[250, 500, 1_000, 2_000, 4_000, 8_000];
const SSE_READ_TIMEOUT: Duration = Duration::from_secs(20);
/// A stream that stayed up this long (or delivered an event) was healthy, so the next
/// reconnect starts again from the shortest backoff. One that the server closes right away
/// keeps backing off instead of reconnecting in a tight loop.
const SSE_STABLE_AFTER: Duration = Duration::from_secs(10);
/// QuickJump server search waits for typing to pause this long (#160).
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);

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
    /// A question's pick history (#162).
    LoadPickHistory {
        question_id: String,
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
    PickHistoryLoaded {
        question_id: String,
        entries: Vec<PickHistoryEntry>,
    },
    SearchResults {
        query: String,
        hits: Vec<SearchHit>,
    },
    /// `action_id` is the [`TuiAction::id`] of the action, so the UI can match the result to
    /// the draft that sent it (#158).
    ActionSucceeded {
        message: String,
        action_id: ActionId,
    },
    ActionFailed {
        message: String,
        action_id: ActionId,
    },
    /// A room / thread was created; the UI selects it once a snapshot contains it (#164).
    Created(CreatedEntity),
    HumanStepUpStarted {
        action_hint: String,
        user_code: String,
        verification_uri: String,
        /// The action replayed once approved (`None` for a plain `L` login) (#158).
        action_id: Option<ActionId>,
    },
    HumanStepUpCompleted {
        server_idx: usize,
        handle: String,
    },
    HumanStepUpFailed {
        error: String,
        /// Set when the step-up never started for this action; `None` when polling failed (#158).
        action_id: Option<ActionId>,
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
    /// Reads and SSE use the long-lived machine credential. The RAM human session token
    /// (`est_u_`) expires after 8h idle / 24h max (or 5m on older servers); reading with it made
    /// every snapshot refresh fail after expiry.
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
    /// An SSE frame arrived: something changed on the server.
    SseWakeup,
    /// The SSE stream is back after a drop; events sent meanwhile may be missing (#160).
    SseCatchUp,
    SseStatus(SseStatus),
    /// The SSE stream was refused for auth (401/403) and has stopped retrying (#160).
    SseAuthRejected {
        status: u16,
        message: String,
    },
    /// A write or inbox ack landed: the snapshot is out of date.
    RefreshWanted,
    ProjectsFetched {
        server_seq: u64,
        server_idx: usize,
        preferred_project: Option<String>,
        result: Result<Vec<TuiProjectSummary>, String>,
    },
    /// A write was rejected with 401 while it used the RAM human token: the step-up expired
    /// (#169). The control thread, which owns the token, drops it and replays the action.
    ActionHumanExpired {
        generation: u64,
        server_idx: usize,
        token: String,
        action: TuiAction,
        error: String,
    },
    /// A write without a human token was refused: offer human step-up, then replay.
    ActionNeedsStepUp {
        generation: u64,
        server_idx: usize,
        action: TuiAction,
    },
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
    let slots: Vec<ServerSlot> = configured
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

    Ok(spawn_engine_with(
        slots,
        initial_server_idx,
        preferred_project,
        Duration::from_secs(refresh_secs.max(2)),
    ))
}

fn spawn_engine_with(
    slots: Vec<ServerSlot>,
    initial_server_idx: usize,
    preferred_project: Option<String>,
    poll_interval: Duration,
) -> TuiEngineHandle {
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

    let shared = Shared {
        events: event_tx,
        internal: int_tx,
        view: GenGate::default(),
        threads: Arc::default(),
    };
    let refresh_tx = spawn_refresh_worker(shared.clone(), |ctx: &ReadCtx| {
        fetch_snapshot(&ctx.client, &ctx.token, &ctx.project_id)
    });
    let work_tx = spawn_work_worker(shared.clone());
    let search_tx = spawn_search_worker(SEARCH_DEBOUNCE, shared.events.clone());

    thread::spawn(move || {
        let mut ctl = Control {
            slots,
            active_server_idx: initial_server_idx,
            active_project_id: None,
            server_seq: 0,
            sse_cancel: None,
            step_up_cancel: None,
            shared,
            refresh_tx,
            work_tx,
            search_tx,
            poll_interval,
            next_poll: Instant::now() + poll_interval,
        };
        ctl.shared.emit(EngineEvent::ServersLoaded {
            servers: ctl.slots.iter().map(|s| s.info.clone()).collect(),
            active_idx: initial_server_idx,
        });
        // Initial load of projects + snapshot + live SSE stream.
        ctl.switch_server(initial_server_idx, preferred_project);
        ctl.run(&int_rx);
    });

    TuiEngineHandle { cmd_tx, event_rx }
}

// ---------------------------------------------------------------------------
// Generations & shared handles
// ---------------------------------------------------------------------------

/// Monotonic generation guarding a stream of results (#160). Bumping it invalidates every
/// result issued under an older generation. The check and the delivery happen under one lock,
/// so once `bump` returns nothing from an older generation can still be delivered.
#[derive(Clone, Default)]
struct GenGate(Arc<Mutex<u64>>);

impl GenGate {
    fn lock(&self) -> MutexGuard<'_, u64> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current(&self) -> u64 {
        *self.lock()
    }

    fn bump(&self) -> u64 {
        let mut generation = self.lock();
        *generation += 1;
        *generation
    }

    /// Runs `deliver` only while `generation` is still current; returns whether it ran.
    fn deliver_if_current(&self, generation: u64, deliver: impl FnOnce()) -> bool {
        let current = self.lock();
        if *current != generation {
            return false;
        }
        deliver();
        true
    }
}

/// Threads of the newest delivered snapshot, with the view generation it belongs to.
type KnownThreads = Option<(u64, Arc<Vec<Thread>>)>;

/// Handles the control thread and every worker share.
#[derive(Clone)]
struct Shared {
    events: Sender<EngineEvent>,
    internal: Sender<InternalMsg>,
    /// Bumped whenever the active server or project changes. Reads issued under an older
    /// generation are for something the user has left, and their results are dropped.
    view: GenGate,
    /// Lets entity chats skip `GET /threads` when the snapshot already lists the thread.
    threads: Arc<Mutex<KnownThreads>>,
}

impl Shared {
    fn emit(&self, ev: EngineEvent) {
        let _ = self.events.send(ev);
    }

    fn emit_if_current(&self, generation: u64, ev: EngineEvent) {
        self.view.deliver_if_current(generation, || self.emit(ev));
    }

    fn request_refresh(&self) {
        let _ = self.internal.send(InternalMsg::RefreshWanted);
    }

    fn remember_threads(&self, generation: u64, threads: &[Thread]) {
        *self.threads.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((generation, Arc::new(threads.to_vec())));
    }

    /// The newest snapshot's threads, if that snapshot is of the view `generation` asks about.
    fn known_threads(&self, generation: u64) -> Option<Arc<Vec<Thread>>> {
        match &*self.threads.lock().unwrap_or_else(PoisonError::into_inner) {
            Some((g, threads)) if *g == generation => Some(Arc::clone(threads)),
            _ => None,
        }
    }
}

/// Everything a read needs, captured on the control thread when the UI asked for it.
#[derive(Clone)]
struct ReadCtx {
    generation: u64,
    client: V2Client,
    token: String,
    project_id: String,
}

// ---------------------------------------------------------------------------
// Control thread
// ---------------------------------------------------------------------------

/// Owns all mutable engine state and routes work to the workers. Never waits on HTTP, so
/// commands, switches, SSE status and step-up results are handled the moment they arrive.
struct Control {
    slots: Vec<ServerSlot>,
    active_server_idx: usize,
    active_project_id: Option<String>,
    /// Bumped per server switch: a project list fetched for an older switch is ignored.
    server_seq: u64,
    sse_cancel: Option<Arc<AtomicBool>>,
    step_up_cancel: Option<Arc<AtomicBool>>,
    shared: Shared,
    refresh_tx: Sender<ReadCtx>,
    work_tx: Sender<WorkJob>,
    search_tx: Sender<SearchJob>,
    poll_interval: Duration,
    next_poll: Instant,
}

impl Control {
    fn run(&mut self, int_rx: &Receiver<InternalMsg>) {
        loop {
            let wait = self.next_poll.saturating_duration_since(Instant::now());
            match int_rx.recv_timeout(wait) {
                Ok(InternalMsg::Cmd(EngineCmd::Stop)) | Err(RecvTimeoutError::Disconnected) => {
                    break;
                }
                Ok(msg) => self.handle(msg),
                // Fallback periodic refresh even when SSE is idle.
                Err(RecvTimeoutError::Timeout) => self.request_refresh(),
            }
        }
        for cancel in [self.sse_cancel.take(), self.step_up_cancel.take()]
            .into_iter()
            .flatten()
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    fn handle(&mut self, msg: InternalMsg) {
        match msg {
            InternalMsg::Cmd(cmd) => self.handle_cmd(cmd),
            InternalMsg::SseWakeup | InternalMsg::SseCatchUp | InternalMsg::RefreshWanted => {
                self.request_refresh();
            }
            InternalMsg::SseStatus(st) => self.shared.emit(EngineEvent::SseState(st)),
            InternalMsg::SseAuthRejected { status, message } => {
                self.shared
                    .emit(EngineEvent::SseState(SseStatus::AuthRejected(format!(
                        "HTTP {status}"
                    ))));
                self.shared.emit(EngineEvent::Error(format!(
                    "Live updates stopped: the server rejected this TUI's credential (HTTP {status}: {message}). Relaunch `estado tui`, or run `estado login` to sign in again."
                )));
            }
            InternalMsg::ProjectsFetched {
                server_seq,
                server_idx,
                preferred_project,
                result,
            } => {
                if server_seq == self.server_seq {
                    self.projects_fetched(server_idx, preferred_project.as_deref(), result);
                }
            }
            InternalMsg::ActionHumanExpired {
                generation,
                server_idx,
                token,
                action,
                error,
            } => {
                // The 5-minute RAM human session lapsed (#169). Say so once and replay the
                // action: it runs on the machine credential, or asks for a fresh step-up if it
                // is human-only. No token left, so no loop. A sibling action that failed with
                // the same dead token finds it already gone and is just replayed.
                if let Some(slot) = self.slots.get_mut(server_idx)
                    && slot.human_token.as_deref() == Some(token.as_str())
                {
                    self.shared
                        .emit(EngineEvent::HumanSessionExpired { server_idx });
                    slot.drop_expired_human_token(&error);
                }
                if generation == self.shared.view.current() {
                    let _ = self
                        .shared
                        .internal
                        .send(InternalMsg::Cmd(EngineCmd::ExecuteAction(action)));
                } else {
                    self.shared.emit(EngineEvent::ActionFailed {
                        message: NOT_REPLAYED_AFTER_SWITCH.into(),
                        action_id: action.id(),
                    });
                }
            }
            InternalMsg::ActionNeedsStepUp {
                generation,
                server_idx,
                action,
            } => {
                if generation == self.shared.view.current() {
                    let hint = action.human_action_hint();
                    self.start_step_up(server_idx, hint, Some(action));
                } else {
                    self.shared.emit(EngineEvent::ActionFailed {
                        message: NOT_REPLAYED_AFTER_SWITCH.into(),
                        action_id: action.id(),
                    });
                }
            }
            InternalMsg::HumanStepUpDone {
                server_idx,
                token,
                handle,
                pending_action,
            } => {
                if let Some(slot) = self.slots.get_mut(server_idx) {
                    slot.human_token = Some(token);
                    slot.info.human_handle = Some(handle.clone());
                }
                self.shared
                    .emit(EngineEvent::HumanStepUpCompleted { server_idx, handle });
                if let Some(act) = pending_action {
                    let _ = self
                        .shared
                        .internal
                        .send(InternalMsg::Cmd(EngineCmd::ExecuteAction(act)));
                } else {
                    self.request_refresh();
                }
            }
            InternalMsg::HumanStepUpErr(error) => {
                self.shared.emit(EngineEvent::HumanStepUpFailed {
                    error,
                    action_id: None,
                });
            }
        }
    }

    fn handle_cmd(&mut self, cmd: EngineCmd) {
        match cmd {
            // Handled by `run`.
            EngineCmd::Stop => {}
            EngineCmd::SwitchServer {
                server_idx,
                preferred_project,
            } => {
                if server_idx < self.slots.len() {
                    self.switch_server(server_idx, preferred_project);
                }
            }
            EngineCmd::SwitchProject { project_id } => {
                self.set_target(self.active_server_idx, Some(project_id));
                self.restart_sse();
                self.request_refresh();
            }
            EngineCmd::RefreshNow => self.request_refresh(),
            EngineCmd::LoadTaskDetails { task_id } => {
                if let Some(ctx) = self.read_ctx() {
                    self.work(WorkJob::TaskDetails { ctx, task_id });
                }
            }
            EngineCmd::LoadEntityChat {
                entity_kind,
                entity_id,
            } => {
                if let Some(ctx) = self.read_ctx() {
                    self.work(WorkJob::EntityChat {
                        ctx,
                        kind: entity_kind,
                        entity_id,
                    });
                }
            }
            EngineCmd::LoadThread { thread_id } => {
                if let Some(ctx) = self.read_ctx() {
                    self.work(WorkJob::Thread { ctx, thread_id });
                }
            }
            EngineCmd::LoadPickHistory { question_id } => {
                if let Some(ctx) = self.read_ctx() {
                    self.work(WorkJob::PickHistory { ctx, question_id });
                }
            }
            EngineCmd::AckInboxItems { item_ids } => {
                let slot = &self.slots[self.active_server_idx];
                if !item_ids.is_empty()
                    && let Some(tok) = slot.read_token()
                {
                    let job = WorkJob::AckInbox {
                        client: slot.resolved.client.clone(),
                        token: tok.to_string(),
                        item_ids,
                    };
                    self.work(job);
                }
            }
            EngineCmd::Search { query } => {
                if let Some(ctx) = self.read_ctx() {
                    let _ = self.search_tx.send(SearchJob { ctx, query });
                }
            }
            EngineCmd::ExecuteAction(action) => self.dispatch_action(action),
            EngineCmd::StartHumanStepUp {
                action_hint,
                pending_action,
            } => self.start_step_up(self.active_server_idx, action_hint, pending_action),
            EngineCmd::CancelHumanStepUp => {
                if let Some(c) = self.step_up_cancel.take() {
                    c.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    fn work(&self, job: WorkJob) {
        let _ = self.work_tx.send(job);
    }

    /// Point the engine at a server / project and invalidate every read issued for the old one.
    fn set_target(&mut self, server_idx: usize, project_id: Option<String>) {
        self.active_server_idx = server_idx;
        self.active_project_id = project_id;
        self.shared.view.bump();
    }

    fn read_ctx(&self) -> Option<ReadCtx> {
        let project_id = self.active_project_id.clone()?;
        let slot = &self.slots[self.active_server_idx];
        Some(ReadCtx {
            generation: self.shared.view.current(),
            client: slot.resolved.client.clone(),
            token: slot.read_token()?.to_string(),
            project_id,
        })
    }

    /// Queue a snapshot refresh; the refresh worker coalesces bursts into one fetch.
    fn request_refresh(&mut self) {
        self.next_poll = Instant::now() + self.poll_interval;
        if let Some(ctx) = self.read_ctx() {
            let _ = self.refresh_tx.send(ctx);
        }
    }

    /// Switch server: the project list is fetched off-thread and handled in `projects_fetched`.
    fn switch_server(&mut self, server_idx: usize, preferred_project: Option<String>) {
        self.set_target(server_idx, None);
        self.server_seq += 1;
        if let Some(prev) = self.sse_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        let slot = &self.slots[server_idx];
        let Some(tok) = slot.read_token().map(String::from) else {
            self.shared.emit(EngineEvent::Error(format!(
                "No token configured for server {}",
                slot.info.name
            )));
            return;
        };
        let client = slot.resolved.client.clone();
        let name = slot.info.name.clone();
        let internal = self.shared.internal.clone();
        let server_seq = self.server_seq;
        thread::spawn(move || {
            let result = fetch_project_summaries(&client, &tok)
                .map_err(|err| format!("Failed to load projects from {name}: {}", err.message));
            let _ = internal.send(InternalMsg::ProjectsFetched {
                server_seq,
                server_idx,
                preferred_project,
                result,
            });
        });
    }

    fn projects_fetched(
        &mut self,
        server_idx: usize,
        preferred_project: Option<&str>,
        result: Result<Vec<TuiProjectSummary>, String>,
    ) {
        let projects = match result {
            Ok(list) => list,
            Err(message) => {
                self.shared.emit(EngineEvent::Error(message));
                return;
            }
        };

        let chosen_id = preferred_project
            .and_then(|wanted| {
                projects
                    .iter()
                    .find(|p| {
                        p.project.id.0 == wanted || p.project.slug.eq_ignore_ascii_case(wanted)
                    })
                    .map(|p| p.project.id.0.clone())
            })
            .or_else(|| projects.first().map(|p| p.project.id.0.clone()));

        self.set_target(server_idx, chosen_id.clone());
        self.shared.emit(EngineEvent::ProjectsLoaded {
            server_idx,
            projects,
            active_project_id: chosen_id.clone(),
        });

        if chosen_id.is_some() {
            self.restart_sse();
            self.request_refresh();
        }
    }

    fn restart_sse(&mut self) {
        if let Some(prev) = self.sse_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        let Some(project_id) = self.active_project_id.clone() else {
            return;
        };
        let slot = &self.slots[self.active_server_idx];
        let Some(token) = slot.read_token().map(String::from) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.sse_cancel = Some(Arc::clone(&cancel));
        let client = slot.resolved.client.clone();
        let tx = self.shared.internal.clone();
        thread::spawn(move || run_sse_loop(&client, &token, &project_id, &cancel, &tx));
    }

    /// Resolve the credential on this thread (it owns the RAM human token) and hand the write
    /// to the interactive worker. Same credential rules as before (#140, #169).
    fn dispatch_action(&mut self, action: TuiAction) {
        let Some(pid) = self.active_project_id.clone() else {
            self.shared.emit(EngineEvent::ActionFailed {
                message: "No active project selected".into(),
                action_id: action.id(),
            });
            return;
        };
        let server_idx = self.active_server_idx;
        let slot = &self.slots[server_idx];
        let needs_human = action.requires_human_step_up();
        let Some(tok) = slot.write_token(needs_human).map(String::from) else {
            // Automatically trigger RAM-only human step-up and replay action upon approval!
            let hint = action.human_action_hint();
            self.start_step_up(server_idx, hint, Some(action));
            return;
        };
        let job = ActionJob {
            generation: self.shared.view.current(),
            server_idx,
            client: slot.resolved.client.clone(),
            project_id: pid,
            token: tok,
            used_human: slot.human_token.is_some(),
            action,
        };
        self.work(WorkJob::Action(job));
    }

    fn start_step_up(
        &mut self,
        server_idx: usize,
        action_hint: String,
        pending_action: Option<TuiAction>,
    ) {
        let Some(slot) = self.slots.get(server_idx) else {
            return;
        };
        spawn_human_step_up(
            &slot.resolved.client,
            server_idx,
            action_hint,
            pending_action,
            &mut self.step_up_cancel,
            &self.shared.internal,
            &self.shared.events,
        );
    }
}

/// Shown instead of replaying a write whose server or project the user has since left.
const NOT_REPLAYED_AFTER_SWITCH: &str =
    "Action not retried: you switched server or project before it could be retried.";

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
    let cancel = Arc::new(AtomicBool::new(false));
    *step_up_cancel = Some(Arc::clone(&cancel));
    let client_c = client.clone();
    let int_c = int_tx.clone();
    let event_c = event_tx.clone();
    let action_id = pending_action.as_ref().map(TuiAction::id);
    // Starting the device flow is an HTTP call too, so it runs here rather than on the control
    // thread (#160); events and polling are unchanged.
    thread::spawn(move || {
        let started = match begin_human_step_up(&client_c, &action_hint) {
            Ok(started) => started,
            Err(err) => {
                if !cancel.load(Ordering::Relaxed) {
                    let _ = event_c.send(EngineEvent::HumanStepUpFailed {
                        error: err.message,
                        action_id,
                    });
                }
                return;
            }
        };
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let _ = event_c.send(EngineEvent::HumanStepUpStarted {
            action_hint,
            user_code: started.user_code.clone(),
            verification_uri: started.verification_uri.clone(),
            action_id,
        });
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

// ---------------------------------------------------------------------------
// Refresh worker
// ---------------------------------------------------------------------------

/// Run jobs one at a time on a dedicated thread. Whatever queued up while a job ran collapses
/// into a single follow-up run with the newest request: one more, never N.
fn spawn_coalescing<J: Send + 'static>(mut run: impl FnMut(J) + Send + 'static) -> Sender<J> {
    let (tx, rx) = mpsc::channel::<J>();
    thread::spawn(move || {
        while let Ok(mut job) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                job = newer;
            }
            run(job);
        }
    });
    tx
}

/// Snapshot refreshes on their own thread, so they never delay actions, navigation loads or
/// search (#160). A snapshot (or error) asked for under a view generation the user has since
/// left is dropped instead of replacing what they now look at.
fn spawn_refresh_worker(
    shared: Shared,
    fetch: impl Fn(&ReadCtx) -> CliResult<TuiSnapshot> + Send + 'static,
) -> Sender<ReadCtx> {
    spawn_coalescing(move |ctx: ReadCtx| {
        let result = fetch(&ctx);
        shared
            .view
            .deliver_if_current(ctx.generation, || match result {
                Ok(snap) => {
                    shared.remember_threads(ctx.generation, &snap.threads);
                    shared.emit(EngineEvent::Snapshot(Box::new(snap)));
                }
                Err(err) => shared.emit(EngineEvent::Error(err.message)),
            });
    })
}

// ---------------------------------------------------------------------------
// Interactive worker: actions, inbox acks, navigation loads
// ---------------------------------------------------------------------------

struct ActionJob {
    generation: u64,
    server_idx: usize,
    client: V2Client,
    project_id: String,
    token: String,
    /// The RAM human token was held (and so used: writes prefer it) at dispatch.
    used_human: bool,
    action: TuiAction,
}

enum WorkJob {
    Action(ActionJob),
    TaskDetails {
        ctx: ReadCtx,
        task_id: String,
    },
    EntityChat {
        ctx: ReadCtx,
        kind: EntityKind,
        entity_id: String,
    },
    Thread {
        ctx: ReadCtx,
        thread_id: String,
    },
    PickHistory {
        ctx: ReadCtx,
        question_id: String,
    },
    AckInbox {
        client: V2Client,
        token: String,
        item_ids: Vec<String>,
    },
}

/// One FIFO thread for user-driven work: results keep the order they were asked in (a post's
/// thread reload can't land after a later navigation), and no refresh sits in front of them.
fn spawn_work_worker(shared: Shared) -> Sender<WorkJob> {
    let (tx, rx) = mpsc::channel::<WorkJob>();
    thread::spawn(move || {
        while let Ok(job) = rx.recv() {
            run_work_job(&shared, job);
        }
    });
    tx
}

fn run_work_job(shared: &Shared, job: WorkJob) {
    match job {
        WorkJob::Action(job) => run_action(shared, job),
        WorkJob::TaskDetails { ctx, task_id } => {
            let capsule = fetch_task_capsule(&ctx.client, &ctx.token, &ctx.project_id, &task_id)
                .map(Box::new);
            shared.emit_if_current(
                ctx.generation,
                EngineEvent::TaskCapsule {
                    task_id: task_id.clone(),
                    capsule,
                },
            );
            let known = shared.known_threads(ctx.generation);
            let chat = fetch_entity_chat(
                &ctx.client,
                &ctx.token,
                &ctx.project_id,
                EntityKind::Task,
                &task_id,
                known.as_deref().map(Vec::as_slice),
            );
            send_entity_chat(shared, ctx.generation, format!("task:{task_id}"), chat);
        }
        WorkJob::EntityChat {
            ctx,
            kind,
            entity_id,
        } => {
            let known = shared.known_threads(ctx.generation);
            let chat = fetch_entity_chat(
                &ctx.client,
                &ctx.token,
                &ctx.project_id,
                kind,
                &entity_id,
                known.as_deref().map(Vec::as_slice),
            );
            send_entity_chat(
                shared,
                ctx.generation,
                format!("{}:{entity_id}", kind.as_str()),
                chat,
            );
        }
        WorkJob::Thread { ctx, thread_id } => {
            if let Ok((messages, subscriptions)) =
                fetch_thread_messages(&ctx.client, &ctx.token, &ctx.project_id, &thread_id)
            {
                shared.emit_if_current(
                    ctx.generation,
                    EngineEvent::ThreadLoaded {
                        thread_id,
                        messages,
                        subscriptions,
                    },
                );
            }
        }
        WorkJob::PickHistory { ctx, question_id } => {
            let path = format!(
                "/v1/projects/{}/questions/{question_id}/picks",
                ctx.project_id
            );
            // A failed load just shows no history.
            let entries = ctx
                .client
                .request_json("GET", &path, Some(&ctx.token), None, None)
                .ok()
                .and_then(|(_, v)| serde_json::from_value(v).ok())
                .unwrap_or_default();
            shared.emit_if_current(
                ctx.generation,
                EngineEvent::PickHistoryLoaded {
                    question_id,
                    entries,
                },
            );
        }
        WorkJob::AckInbox {
            client,
            token,
            item_ids,
        } => {
            let mut any_ok = false;
            for id in item_ids {
                if client
                    .request_json(
                        "POST",
                        &format!("/v1/inbox/{id}/ack"),
                        Some(&token),
                        None,
                        None,
                    )
                    .is_ok()
                {
                    any_ok = true;
                }
            }
            if any_ok {
                shared.request_refresh();
            }
        }
    }
}

/// Execute one write exactly as before #160, off the control thread. Outcomes that change the
/// RAM human token or need a step-up go back to the control thread, which owns both (#169).
fn run_action(shared: &Shared, job: ActionJob) {
    let ActionJob {
        generation,
        server_idx,
        client,
        project_id: pid,
        token: tok,
        used_human,
        action,
    } = job;
    match execute_action(&client, &pid, &tok, &action) {
        Ok(outcome) => {
            shared.emit(EngineEvent::ActionSucceeded {
                message: outcome.message,
                action_id: action.id(),
            });
            // Before the refresh below, so the UI selects it from that snapshot.
            if let Some(created) = outcome.created {
                shared.emit(EngineEvent::Created(created));
            }
            shared.request_refresh();
            // A post or a mute toggle changes the open thread's messages / subscriber strip.
            if let TuiAction::PostThreadMessage { ref thread_id, .. }
            | TuiAction::SetThreadSubscription { ref thread_id, .. } = action
                && let Ok((messages, subscriptions)) =
                    fetch_thread_messages(&client, &tok, &pid, thread_id)
            {
                shared.emit_if_current(
                    generation,
                    EngineEvent::ThreadLoaded {
                        thread_id: thread_id.clone(),
                        messages,
                        subscriptions,
                    },
                );
            }
            if let TuiAction::PostEntityMessage {
                entity_kind,
                ref entity_id,
                ..
            } = action
            {
                let known = shared.known_threads(generation);
                let chat = fetch_entity_chat(
                    &client,
                    &tok,
                    &pid,
                    entity_kind,
                    entity_id,
                    known.as_deref().map(Vec::as_slice),
                );
                send_entity_chat(
                    shared,
                    generation,
                    format!("{}:{entity_id}", entity_kind.as_str()),
                    chat,
                );
            }
        }
        Err(err) if used_human && is_unauthorized(&err.message) => {
            let _ = shared.internal.send(InternalMsg::ActionHumanExpired {
                generation,
                server_idx,
                token: tok,
                action,
                error: err.message,
            });
        }
        Err(err) => {
            // If a spawner token was rejected for a write (403), offer automatic human step-up!
            if !used_human
                && (err.message.contains("403")
                    || err.message.contains("forbidden")
                    || err.message.contains("human"))
            {
                let _ = shared.internal.send(InternalMsg::ActionNeedsStepUp {
                    generation,
                    server_idx,
                    action,
                });
            } else {
                shared.emit(EngineEvent::ActionFailed {
                    message: err.message,
                    action_id: action.id(),
                });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Search worker
// ---------------------------------------------------------------------------

struct SearchJob {
    ctx: ReadCtx,
    query: String,
}

/// QuickJump server search (#160). Waits until typing pauses for `debounce`, then sends one
/// request for the newest query on its own thread. Every query takes a new generation and a
/// result is delivered only if no newer query arrived meanwhile, so a slow old search never
/// replaces a newer one.
fn spawn_search_worker(debounce: Duration, events: Sender<EngineEvent>) -> Sender<SearchJob> {
    let (tx, rx) = mpsc::channel::<SearchJob>();
    let gate = GenGate::default();
    thread::spawn(move || {
        while let Ok(mut job) = rx.recv() {
            let mut generation = gate.bump();
            loop {
                match rx.recv_timeout(debounce) {
                    Ok(newer) => {
                        job = newer;
                        generation = gate.bump();
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            let gate = gate.clone();
            let events = events.clone();
            thread::spawn(move || {
                let SearchJob { ctx, query } = job;
                let hits = fetch_search(&ctx.client, &ctx.token, &ctx.project_id, &query)
                    .unwrap_or_default();
                gate.deliver_if_current(generation, || {
                    let _ = events.send(EngineEvent::SearchResults { query, hits });
                });
            });
        }
    });
    tx
}

// ---------------------------------------------------------------------------
// SSE
// ---------------------------------------------------------------------------

/// Stream live events for one project until `cancel` is set (#137, #160).
///
/// Reconnects with jittered backoff. Every reconnect after the first connect fires one
/// [`InternalMsg::SseCatchUp`] so events sent while disconnected still reach the screen. A
/// 401/403 means the credential itself is refused: retrying can't fix that, so the loop sends
/// [`InternalMsg::SseAuthRejected`] and returns.
fn run_sse_loop(
    client: &V2Client,
    token: &str,
    project_id: &str,
    cancel: &AtomicBool,
    tx: &Sender<InternalMsg>,
) {
    let send = |msg: InternalMsg| {
        if !cancel.load(Ordering::Relaxed) {
            let _ = tx.send(msg);
        }
    };
    let path = format!(
        "/v1/events/stream?project_id={}",
        url_encode_query(project_id)
    );
    let mut backoff_idx = 0usize;
    let mut last_event_id: Option<String> = None;
    let mut first_attempt = true;
    let mut was_connected = false;

    while !cancel.load(Ordering::Relaxed) {
        send(InternalMsg::SseStatus(if first_attempt {
            SseStatus::Connecting
        } else {
            SseStatus::Reconnecting("reconnecting…".into())
        }));
        first_attempt = false;

        match client.stream_sse_with_timeout(
            &path,
            Some(token),
            last_event_id.as_deref(),
            SSE_READ_TIMEOUT,
        ) {
            Ok(mut stream) => {
                let opened = Instant::now();
                let mut got_frame = false;
                send(InternalMsg::SseStatus(SseStatus::Connected));
                if was_connected {
                    send(InternalMsg::SseCatchUp);
                }
                was_connected = true;
                while !cancel.load(Ordering::Relaxed) {
                    match stream.next_item() {
                        Ok(SseItem::Frame(frame)) => {
                            got_frame = true;
                            if let Some(id) = frame.id {
                                last_event_id = Some(id);
                            }
                            if frame.event == "server_shutdown" {
                                send(InternalMsg::SseStatus(SseStatus::Reconnecting(
                                    "server restarting…".into(),
                                )));
                                break;
                            }
                            send(InternalMsg::SseWakeup);
                        }
                        Ok(SseItem::Comment(_)) | Ok(SseItem::Timeout) => {}
                        Ok(SseItem::Eof) => break,
                        Err(V2ClientError::AuthRejected {
                            status, message, ..
                        }) => {
                            send(InternalMsg::SseAuthRejected { status, message });
                            return;
                        }
                        Err(_) => break,
                    }
                }
                if got_frame || opened.elapsed() >= SSE_STABLE_AFTER {
                    backoff_idx = 0;
                }
            }
            Err(V2ClientError::AuthRejected {
                status, message, ..
            }) => {
                send(InternalMsg::SseAuthRejected { status, message });
                return;
            }
            Err(err) => {
                send(InternalMsg::SseStatus(SseStatus::Reconnecting(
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
}

// ---------------------------------------------------------------------------
// HTTP fetches
// ---------------------------------------------------------------------------

fn fetch_project_summaries(client: &V2Client, token: &str) -> CliResult<Vec<TuiProjectSummary>> {
    let (_, val) = client.request_json("GET", "/v1/projects", Some(token), None, None)?;
    serde_json::from_value(val).map_err(|e| CliError::msg(format!("parse projects: {e}")))
}

/// GET every path at once, one short-lived scoped thread each, and return the bodies in order.
fn get_all<const N: usize>(
    client: &V2Client,
    token: &str,
    paths: [String; N],
) -> [CliResult<Value>; N] {
    thread::scope(|scope| {
        let handles = paths.map(|path| {
            scope.spawn(move || -> CliResult<Value> {
                let (_, v) = client.request_json("GET", &path, Some(token), None, None)?;
                Ok(v)
            })
        });
        handles.map(|h| {
            h.join()
                .unwrap_or_else(|_| Err(CliError::msg("fetch thread panicked")))
        })
    })
}

/// Optional snapshot part: a failed request or unexpected shape is just empty.
fn parse_or_default<T: DeserializeOwned + Default>(res: CliResult<Value>) -> T {
    res.ok()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

fn fetch_snapshot(client: &V2Client, token: &str, pid: &str) -> CliResult<TuiSnapshot> {
    // The parts are independent: fetch them in parallel (#160).
    let [
        ov,
        questions,
        decisions,
        artifacts,
        agents,
        events,
        inbox,
        rooms,
        threads,
        me,
        members,
    ] = get_all(
        client,
        token,
        [
            format!("/v1/projects/{pid}/overview"),
            format!("/v1/projects/{pid}/questions"),
            format!("/v1/projects/{pid}/decisions"),
            format!("/v1/projects/{pid}/artifacts"),
            format!("/v1/projects/{pid}/agents"),
            format!("/v1/projects/{pid}/events?limit={EVENTS_LIMIT}&order=desc"),
            format!("/v1/inbox?project_id={}", url_encode_query(pid)),
            format!("/v1/projects/{pid}/rooms"),
            format!("/v1/projects/{pid}/threads"),
            "/v1/auth/me".to_string(),
            format!("/v1/projects/{pid}/members"),
        ],
    );
    let overview: TuiOverviewWire =
        serde_json::from_value(ov?).map_err(|e| CliError::msg(format!("parse overview: {e}")))?;
    let questions: Vec<Question> = parse_or_default(questions);
    let decisions: Vec<Decision> = parse_or_default(decisions);
    let artifacts: Vec<TuiArtifactWire> = parse_or_default(artifacts);
    let agents: Vec<AgentRosterWire> = parse_or_default(agents);
    let events: Vec<EventEnvelope> = parse_or_default(events);
    let inbox: CalmInboxWire = parse_or_default(inbox);
    let rooms: Vec<Room> = parse_or_default(rooms);
    let threads: Vec<Thread> = parse_or_default(threads);

    let mut member_handles: HashMap<String, String> = HashMap::new();
    let me_principal_id = me
        .as_ref()
        .ok()
        .and_then(|v| v.pointer("/principal/id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    // Resolve the logged-in principal's own @handle via /v1/auth/me so human handles
    // never show as raw `prn_...` IDs in Rooms `Subscribed:` strips or messages (#149).
    if let Ok(me_val) = me
        && let Some(prn) = me_val.get("principal")
        && let (Some(pid_str), Some(handle)) = (
            prn.get("id").and_then(|v| v.as_str()),
            prn.get("handle").and_then(|v| v.as_str()),
        )
        && !handle.trim().is_empty()
    {
        member_handles.insert(pid_str.to_string(), handle.to_string());
    }
    if let Ok(mv) = members
        && let Ok(members) = serde_json::from_value::<Vec<ProjectMemberWire>>(mv)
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
        artifacts,
        agents,
        events,
        inbox,
        rooms,
        threads,
        member_handles,
        me_principal_id,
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

/// A thread's messages and subscriptions, fetched in parallel.
fn fetch_thread_messages(
    client: &V2Client,
    token: &str,
    pid: &str,
    thread_id: &str,
) -> CliResult<(Vec<Message>, Vec<ThreadSubscription>)> {
    let [messages, subs] = get_all(
        client,
        token,
        [
            format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
            format!("/v1/projects/{pid}/threads/{thread_id}/subscriptions"),
        ],
    );
    let messages: Vec<Message> = serde_json::from_value(messages?).unwrap_or_default();
    Ok((messages, parse_or_default(subs)))
}

/// Just a thread's messages (entity chats show no subscriber strip).
fn fetch_messages(
    client: &V2Client,
    token: &str,
    pid: &str,
    thread_id: &str,
) -> CliResult<Vec<Message>> {
    let (_, mv) = client.request_json(
        "GET",
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        Some(token),
        None,
        None,
    )?;
    Ok(serde_json::from_value(mv).unwrap_or_default())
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
/// `known_threads` is the newest snapshot's thread list: when it already has this entity's
/// thread, the extra `GET /threads` is skipped (#160). Otherwise (no snapshot yet, or the
/// thread is newer than it) the threads are listed.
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
    known_threads: Option<&[Thread]>,
) -> CliResult<(String, Vec<Message>)> {
    let known = known_threads.and_then(|threads| find_entity_thread_id(threads, kind, entity_id));
    let tid = match known {
        Some(tid) => tid,
        None => {
            let (_, tv) = client.request_json(
                "GET",
                &format!("/v1/projects/{pid}/threads"),
                Some(token),
                None,
                None,
            )?;
            let threads: Vec<Thread> = serde_json::from_value(tv)
                .map_err(|e| CliError::msg(format!("parse threads: {e}")))?;
            let Some(tid) = find_entity_thread_id(&threads, kind, entity_id) else {
                return Ok((String::new(), Vec::new()));
            };
            tid
        }
    };
    let msgs = fetch_messages(client, token, pid, &tid)?;
    Ok((tid, msgs))
}

/// Deliver a discussion load result. Failures still resolve the panel (empty) and raise an
/// error banner instead of leaving it on "Loading…". Dropped if the user left the project.
fn send_entity_chat(
    shared: &Shared,
    generation: u64,
    entity_key: String,
    result: CliResult<(String, Vec<Message>)>,
) {
    shared.view.deliver_if_current(generation, || match result {
        Ok((thread_id, messages)) => {
            shared.emit(EngineEvent::EntityChatLoaded {
                entity_key,
                thread_id,
                messages,
            });
        }
        Err(err) => {
            shared.emit(EngineEvent::EntityChatLoaded {
                entity_key,
                thread_id: String::new(),
                messages: Vec::new(),
            });
            shared.emit(EngineEvent::Error(format!(
                "Couldn't load discussion: {}",
                err.message
            )));
        }
    });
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

/// Multi-connection loopback HTTP server for engine tests: routes every request through a
/// closure, can delay replies, and logs `METHOD /path?query` lines. Never touches a real
/// Estado server; tokens in these tests are placeholders.
#[cfg(test)]
mod fake_server {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread;
    use std::time::Duration;

    pub struct Reply {
        pub status: &'static str,
        pub content_type: &'static str,
        pub body: String,
        pub delay: Duration,
    }

    impl Reply {
        pub fn json(body: impl Into<String>) -> Self {
            Self::status("200 OK", body)
        }

        pub fn status(status: &'static str, body: impl Into<String>) -> Self {
            Self {
                status,
                content_type: "application/json",
                body: body.into(),
                delay: Duration::ZERO,
            }
        }

        /// An SSE stream that opens (200 + headers) and is closed by the server right away.
        pub fn sse_then_close() -> Self {
            Self {
                content_type: "text/event-stream",
                ..Self::status("200 OK", "")
            }
        }

        pub fn after(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }
    }

    type Route = dyn Fn(&str, &str) -> Reply + Send + Sync;

    /// `(METHOD /path?query, bearer token or "")` per request, in arrival order.
    type Log = Mutex<Vec<(String, String)>>;

    pub struct FakeServer {
        pub url: String,
        log: Arc<Log>,
    }

    impl FakeServer {
        pub fn start(route: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let url = format!("http://{}", listener.local_addr().expect("addr"));
            let log = Arc::new(Mutex::new(Vec::new()));
            let route: Arc<Route> = Arc::new(route);
            let log_c = Arc::clone(&log);
            thread::spawn(move || {
                for sock in listener.incoming().flatten() {
                    let route = Arc::clone(&route);
                    let log = Arc::clone(&log_c);
                    thread::spawn(move || serve(sock, route.as_ref(), &log));
                }
            });
            Self { url, log }
        }

        pub fn requests(&self) -> Vec<String> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|(req, _)| req.clone())
                .collect()
        }

        /// The bearer credential each matching request carried, in order.
        pub fn bearers_for(&self, request: &str) -> Vec<String> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|(req, _)| req == request)
                .map(|(_, bearer)| bearer.clone())
                .collect()
        }

        pub fn count(&self, request: &str) -> usize {
            self.requests().iter().filter(|r| *r == request).count()
        }

        pub fn count_prefix(&self, prefix: &str) -> usize {
            self.requests()
                .iter()
                .filter(|r| r.starts_with(prefix))
                .count()
        }

        pub fn clear(&self) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
    }

    fn serve(mut sock: TcpStream, route: &Route, log: &Log) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let body_start = loop {
            match sock.read(&mut tmp) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..body_start]).into_owned();
        let len = head
            .to_ascii_lowercase()
            .lines()
            .find_map(|l| l.strip_prefix("content-length:").map(str::to_string))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while buf.len() < body_start + len {
            match sock.read(&mut tmp) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        }
        let mut words = head.lines().next().unwrap_or_default().split(' ');
        let method = words.next().unwrap_or_default().to_string();
        let path = words.next().unwrap_or_default().to_string();
        let bearer = head
            .lines()
            .find_map(|l| {
                let (name, value) = l.split_once(':')?;
                name.eq_ignore_ascii_case("authorization")
                    .then(|| value.trim().trim_start_matches("Bearer ").to_string())
            })
            .unwrap_or_default();
        log.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((format!("{method} {path}"), bearer));
        let reply = route(&method, &path);
        thread::sleep(reply.delay);
        let resp = format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            reply.status,
            reply.content_type,
            reply.body.len(),
            reply.body
        );
        let _ = sock.write_all(resp.as_bytes());
        let _ = sock.flush();
    }
}

/// #160: refreshes never block interactive work, refreshes coalesce, stale results are
/// dropped, search is debounced, entity chats reuse the snapshot's threads, SSE reconnects
/// catch up and auth rejection stops the stream. All against a loopback fake server.
#[cfg(test)]
mod concurrency_tests {
    use super::fake_server::{FakeServer, Reply};
    use super::{
        EngineCmd, EngineEvent, GenGate, InternalMsg, ReadCtx, ServerSlot, Shared, TuiEngineHandle,
        fetch_entity_chat, fetch_snapshot, run_sse_loop, spawn_coalescing, spawn_refresh_worker,
    };
    use crate::session::ResolvedServer;
    use crate::tui::actions::TuiAction;
    use crate::tui::state::TuiServerInfo;
    use crate::tui::views::test_support;
    use estado_client::v2::V2Client;
    use estado_core::domain::EntityKind;
    use estado_core::ids::ProjectId;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    const PID: &str = "prj_estado";
    /// Long enough that no periodic poll fires during a test.
    const NO_POLL: Duration = Duration::from_secs(60);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn project_json(id: &str) -> Value {
        let mut p = serde_json::to_value(test_support::project(false)).expect("project json");
        p["id"] = json!(id);
        p["slug"] = json!(id.trim_start_matches("prj_"));
        p
    }

    fn threads_json() -> String {
        serde_json::to_string(&test_support::snapshot(false).threads).expect("threads json")
    }

    /// Canned answers for one project (`prj_estado`); SSE is refused (404) so it never wakes
    /// a refresh unless a test routes it differently.
    fn default_reply(method: &str, path: &str) -> Reply {
        let bare = path.split('?').next().unwrap_or_default();
        if method == "POST" {
            return Reply::status("201 Created", r#"{"id":"tsk_7","code":"7"}"#);
        }
        if bare == "/v1/projects" {
            return Reply::json(json!([project_json(PID)]).to_string());
        }
        if bare == "/v1/events/stream" {
            return Reply::status("404 Not Found", r#"{"error":"no stream here"}"#);
        }
        if let Some(pid) = bare
            .strip_prefix("/v1/projects/")
            .and_then(|r| r.strip_suffix("/overview"))
        {
            return Reply::json(json!({ "project": project_json(pid) }).to_string());
        }
        if bare.ends_with("/threads") {
            return Reply::json(threads_json());
        }
        if bare == "/v1/inbox" || bare == "/v1/auth/me" {
            return Reply::json("{}");
        }
        Reply::json("[]")
    }

    /// Placeholder machine credential only: never a valid token.
    fn slot_for(url: &str) -> ServerSlot {
        slot_with_human(url, None)
    }

    /// Placeholder credentials only: these strings are never valid tokens.
    fn slot_with_human(url: &str, human: Option<&str>) -> ServerSlot {
        ServerSlot {
            info: TuiServerInfo {
                name: "fake".into(),
                server_url: url.into(),
                owner_handle: "maya".into(),
                is_default: true,
                human_handle: human.map(|_| "maya".into()),
            },
            resolved: ResolvedServer {
                server_url: url.into(),
                enroll_token: Some("est_e_placeholder".into()),
                client: V2Client::new(url, None, true).expect("client"),
                container_agent_token: None,
            },
            human_token: human.map(String::from),
        }
    }

    fn start(server: &FakeServer) -> TuiEngineHandle {
        super::spawn_engine_with(vec![slot_for(&server.url)], 0, None, NO_POLL)
    }

    /// Consume events until `pick` returns `Some`, or give up after `timeout`.
    fn wait_for<T>(
        rx: &Receiver<EngineEvent>,
        timeout: Duration,
        mut pick: impl FnMut(EngineEvent) -> Option<T>,
    ) -> Option<T> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            if let Some(found) = pick(rx.recv_timeout(left).ok()?) {
                return Some(found);
            }
        }
    }

    /// Every event that arrives within `dur`.
    fn collect_for(rx: &Receiver<EngineEvent>, dur: Duration) -> Vec<EngineEvent> {
        let deadline = Instant::now() + dur;
        let mut out = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(ev) => out.push(ev),
                Err(_) => break,
            }
        }
        out
    }

    fn wait_projects_loaded(rx: &Receiver<EngineEvent>) {
        wait_for(rx, Duration::from_secs(5), |ev| {
            matches!(ev, EngineEvent::ProjectsLoaded { .. }).then_some(())
        })
        .expect("projects loaded");
    }

    fn wait_snapshot(rx: &Receiver<EngineEvent>) -> String {
        wait_for(rx, Duration::from_secs(5), |ev| match ev {
            EngineEvent::Snapshot(s) => Some(s.project.id.0.clone()),
            _ => None,
        })
        .expect("snapshot")
    }

    fn overview_gets(server: &FakeServer, pid: &str) -> usize {
        server.count(&format!("GET /v1/projects/{pid}/overview"))
    }

    #[test]
    fn action_is_not_delayed_by_a_slow_refresh() {
        let server = FakeServer::start(|method, path| {
            let reply = default_reply(method, path);
            if path.ends_with("/overview") {
                reply.after(ms(1_500))
            } else {
                reply
            }
        });
        let engine = start(&server);
        wait_projects_loaded(&engine.event_rx);
        thread::sleep(ms(100)); // the first snapshot refresh is now in flight

        let sent = Instant::now();
        engine
            .cmd_tx
            .send(EngineCmd::ExecuteAction(TuiAction::CreateTask {
                title: "Ship it".into(),
                priority: 1,
                description: String::new(),
                epic_id: None,
                milestone_id: None,
            }))
            .expect("send");
        let msg = wait_for(&engine.event_rx, Duration::from_secs(5), |ev| match ev {
            EngineEvent::ActionSucceeded { message, .. } => Some(message),
            _ => None,
        })
        .expect("action result");
        let took = sent.elapsed();
        assert!(msg.contains("#7"), "{msg}");
        assert!(
            took < ms(700),
            "action waited {took:?} behind a 1.5s snapshot refresh"
        );
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    #[test]
    fn refresh_requests_coalesce_while_one_is_in_flight() {
        let server = FakeServer::start(|method, path| {
            let reply = default_reply(method, path);
            if path.ends_with("/overview") {
                reply.after(ms(400))
            } else {
                reply
            }
        });
        let engine = start(&server);
        wait_projects_loaded(&engine.event_rx);
        thread::sleep(ms(50));
        for _ in 0..5 {
            engine.cmd_tx.send(EngineCmd::RefreshNow).expect("send");
        }
        let _ = collect_for(&engine.event_rx, ms(2_600));
        let n = overview_gets(&server, PID);
        assert!(
            (1..=2).contains(&n),
            "5 refresh requests during an in-flight refresh must run at most one more, got {n} fetches"
        );
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    #[test]
    fn stale_snapshot_for_a_project_switched_away_from_is_dropped() {
        let server = FakeServer::start(|method, path| {
            if path == "/v1/projects" {
                return Reply::json(
                    json!([project_json(PID), project_json("prj_voxel")]).to_string(),
                );
            }
            let reply = default_reply(method, path);
            if path == format!("/v1/projects/{PID}/overview") {
                reply.after(ms(700))
            } else {
                reply
            }
        });
        let engine = start(&server);
        wait_projects_loaded(&engine.event_rx);
        engine
            .cmd_tx
            .send(EngineCmd::SwitchProject {
                project_id: "prj_voxel".into(),
            })
            .expect("send");
        let snaps: Vec<String> = collect_for(&engine.event_rx, ms(1_600))
            .into_iter()
            .filter_map(|ev| match ev {
                EngineEvent::Snapshot(s) => Some(s.project.id.0.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            snaps,
            vec!["prj_voxel".to_string()],
            "the slow snapshot of the project switched away from must be dropped"
        );
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    #[test]
    fn quick_jump_search_is_debounced_to_one_request() {
        let server = FakeServer::start(default_reply);
        let engine = start(&server);
        wait_projects_loaded(&engine.event_rx);
        for q in ["ab", "abc", "abcd", "abcde"] {
            engine
                .cmd_tx
                .send(EngineCmd::Search { query: q.into() })
                .expect("send");
            thread::sleep(ms(10)); // typing fast: well under the 150ms debounce
        }
        let results: Vec<String> = collect_for(&engine.event_rx, ms(700))
            .into_iter()
            .filter_map(|ev| match ev {
                EngineEvent::SearchResults { query, .. } => Some(query),
                _ => None,
            })
            .collect();
        let search_prefix = format!("GET /v1/projects/{PID}/search?");
        let searches: Vec<String> = server
            .requests()
            .into_iter()
            .filter(|r| r.starts_with(&search_prefix))
            .collect();
        assert_eq!(searches.len(), 1, "typing fast sent {searches:?}");
        assert!(searches[0].contains("q=abcde"), "{searches:?}");
        assert_eq!(results, vec!["abcde".to_string()]);
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    #[test]
    fn newer_search_wins_over_a_slow_older_one() {
        let server = FakeServer::start(|method, path| {
            let reply = default_reply(method, path);
            if path.contains("/search?") && path.contains("q=slow") {
                reply.after(ms(800))
            } else {
                reply
            }
        });
        let engine = start(&server);
        wait_projects_loaded(&engine.event_rx);
        engine
            .cmd_tx
            .send(EngineCmd::Search {
                query: "slow".into(),
            })
            .expect("send");
        thread::sleep(ms(350)); // debounce elapsed: the slow request is in flight
        engine
            .cmd_tx
            .send(EngineCmd::Search {
                query: "fast".into(),
            })
            .expect("send");
        let results: Vec<String> = collect_for(&engine.event_rx, ms(1_500))
            .into_iter()
            .filter_map(|ev| match ev {
                EngineEvent::SearchResults { query, .. } => Some(query),
                _ => None,
            })
            .collect();
        assert_eq!(results, vec!["fast".to_string()]);
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    #[test]
    fn entity_chat_reuses_snapshot_threads_instead_of_listing_them() {
        let server = FakeServer::start(default_reply);
        let engine = start(&server);
        wait_projects_loaded(&engine.event_rx);
        assert_eq!(wait_snapshot(&engine.event_rx), PID);
        server.clear();

        engine
            .cmd_tx
            .send(EngineCmd::LoadEntityChat {
                entity_kind: EntityKind::Task,
                entity_id: "tsk_138".into(),
            })
            .expect("send");
        let tid = wait_for(&engine.event_rx, Duration::from_secs(3), |ev| match ev {
            EngineEvent::EntityChatLoaded { thread_id, .. } => Some(thread_id),
            _ => None,
        })
        .expect("entity chat");
        assert_eq!(tid, "thr_task138");
        let reqs = server.requests();
        assert!(
            !reqs.contains(&format!("GET /v1/projects/{PID}/threads")),
            "the snapshot already lists the thread: {reqs:?}"
        );
        assert!(
            reqs.contains(&format!(
                "GET /v1/projects/{PID}/threads/thr_task138/messages"
            )),
            "{reqs:?}"
        );
        assert!(
            reqs.iter().all(|r| r.starts_with("GET ")),
            "read-only: {reqs:?}"
        );

        // Not in the snapshot (maybe newer): fall back to listing threads, still read-only.
        server.clear();
        engine
            .cmd_tx
            .send(EngineCmd::LoadEntityChat {
                entity_kind: EntityKind::Decision,
                entity_id: "dec_404".into(),
            })
            .expect("send");
        let tid = wait_for(&engine.event_rx, Duration::from_secs(3), |ev| match ev {
            EngineEvent::EntityChatLoaded { thread_id, .. } => Some(thread_id),
            _ => None,
        })
        .expect("entity chat");
        assert_eq!(tid, "");
        let reqs = server.requests();
        assert_eq!(reqs, vec![format!("GET /v1/projects/{PID}/threads")]);
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    #[test]
    fn sse_reconnect_fires_a_catch_up_refresh() {
        let server = FakeServer::start(|method, path| {
            if path.starts_with("/v1/events/stream") {
                Reply::sse_then_close()
            } else {
                default_reply(method, path)
            }
        });
        let engine = start(&server);
        wait_projects_loaded(&engine.event_rx);
        let _ = collect_for(&engine.event_rx, ms(1_600));
        assert!(
            server.count_prefix("GET /v1/events/stream") >= 2,
            "stream should have reconnected: {:?}",
            server.requests()
        );
        assert!(
            overview_gets(&server, PID) >= 2,
            "a reconnect must refresh the snapshot to catch up: {:?}",
            server.requests()
        );
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    #[test]
    fn sse_auth_rejection_stops_retrying_and_is_surfaced() {
        let server = FakeServer::start(|method, path| {
            if path.starts_with("/v1/events/stream") {
                Reply::status(
                    "401 Unauthorized",
                    r#"{"error":{"code":"unauthorized","message":"invalid, expired, or revoked credential"}}"#,
                )
            } else {
                default_reply(method, path)
            }
        });
        let engine = start(&server);
        let events = collect_for(&engine.event_rx, ms(1_500));
        let statuses: Vec<String> = events
            .iter()
            .filter_map(|ev| match ev {
                EngineEvent::SseState(st) => Some(format!("{st:?}")),
                _ => None,
            })
            .collect();
        assert!(
            statuses.iter().any(|s| s.starts_with("AuthRejected")),
            "UI must be told the stream was rejected: {statuses:?}"
        );
        let hint = events.iter().find_map(|ev| match ev {
            EngineEvent::Error(e) if e.contains("estado login") => Some(e.clone()),
            _ => None,
        });
        assert!(hint.is_some(), "error banner should say how to recover");
        assert_eq!(
            server.count_prefix("GET /v1/events/stream"),
            1,
            "no retries after a 401"
        );
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    #[test]
    fn snapshot_fetches_run_in_parallel() {
        let server = FakeServer::start(|method, path| default_reply(method, path).after(ms(300)));
        let client = V2Client::new(&server.url, None, true).expect("client");
        let started = Instant::now();
        let snap = fetch_snapshot(&client, "est_e_placeholder", PID).expect("snapshot");
        let took = started.elapsed();
        assert_eq!(snap.project.id.0, PID);
        assert_eq!(
            snap.threads.len(),
            test_support::snapshot(false).threads.len()
        );
        assert!(server.count_prefix("GET ") >= 10, "{:?}", server.requests());
        assert!(
            took < ms(1_200),
            "10 GETs at 300ms each took {took:?}: they must run in parallel"
        );
    }

    fn read_ctx(url: &str, project_id: &str, generation: u64) -> ReadCtx {
        ReadCtx {
            generation,
            client: V2Client::new(url, None, true).expect("client"),
            token: "est_e_placeholder".into(),
            project_id: project_id.into(),
        }
    }

    fn shared() -> (Shared, Receiver<EngineEvent>) {
        let (events, events_rx) = mpsc::channel();
        let (internal, _) = mpsc::channel();
        let shared = Shared {
            events,
            internal,
            view: GenGate::default(),
            threads: Arc::default(),
        };
        (shared, events_rx)
    }

    #[test]
    fn gen_gate_delivers_only_the_current_generation() {
        let gate = GenGate::default();
        let first = gate.bump();
        assert!(gate.deliver_if_current(first, || {}));
        let second = gate.bump();
        let mut ran = false;
        assert!(!gate.deliver_if_current(first, || ran = true));
        assert!(!ran, "a result of a left generation is never delivered");
        assert!(gate.deliver_if_current(second, || {}));
    }

    #[test]
    fn coalescing_worker_runs_once_more_with_the_newest_request() {
        let (ran_tx, ran_rx) = mpsc::channel::<u32>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let jobs = spawn_coalescing(move |n: u32| {
            let _ = ran_tx.send(n);
            if n == 1 {
                let _ = release_rx.recv();
            }
        });
        jobs.send(1).expect("send");
        assert_eq!(ran_rx.recv_timeout(Duration::from_secs(2)), Ok(1));
        for n in 2..=6 {
            jobs.send(n).expect("send");
        }
        release_tx.send(()).expect("release");
        assert_eq!(
            ran_rx.recv_timeout(Duration::from_secs(2)),
            Ok(6),
            "the newest request wins"
        );
        assert!(
            ran_rx.recv_timeout(ms(300)).is_err(),
            "5 requests during one run cause one more run, never 5"
        );
    }

    /// Fake fetcher injected into the refresh worker: the old project's snapshot is still in
    /// flight when the user switches; it must not be delivered (or cached).
    #[test]
    fn refresh_worker_drops_a_snapshot_of_a_generation_the_user_left() {
        let (shared, events_rx) = shared();
        let (started_tx, started_rx) = mpsc::channel::<String>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let refresh = spawn_refresh_worker(shared.clone(), move |ctx: &ReadCtx| {
            let _ = started_tx.send(ctx.project_id.clone());
            if ctx.project_id == "prj_old" {
                let _ = release_rx.recv();
            }
            let mut snap = test_support::snapshot(false);
            snap.project.id = ProjectId(ctx.project_id.clone());
            Ok(snap)
        });
        let url = "http://127.0.0.1:9";
        let old = shared.view.bump();
        refresh.send(read_ctx(url, "prj_old", old)).expect("send");
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(2)).as_deref(),
            Ok("prj_old")
        );
        let new = shared.view.bump(); // the user switched project meanwhile
        refresh.send(read_ctx(url, "prj_new", new)).expect("send");
        release_tx.send(()).expect("release");

        let delivered: Vec<String> = std::iter::from_fn(|| events_rx.recv_timeout(ms(500)).ok())
            .filter_map(|ev| match ev {
                EngineEvent::Snapshot(s) => Some(s.project.id.0.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(delivered, vec!["prj_new".to_string()]);
        assert!(shared.known_threads(new).is_some());
        assert!(shared.known_threads(old).is_none());
    }

    #[test]
    fn fetch_entity_chat_skips_get_threads_when_the_snapshot_has_the_thread() {
        let server = FakeServer::start(default_reply);
        let client = V2Client::new(&server.url, None, true).expect("client");
        let threads = test_support::snapshot(false).threads;

        let (tid, _) = fetch_entity_chat(
            &client,
            "est_e_placeholder",
            PID,
            EntityKind::Task,
            "tsk_138",
            Some(&threads),
        )
        .expect("chat");
        assert_eq!(tid, "thr_task138");
        assert_eq!(
            server.requests(),
            vec![format!(
                "GET /v1/projects/{PID}/threads/thr_task138/messages"
            )]
        );

        // No snapshot yet: list threads first (never POST ensure_entity_thread).
        server.clear();
        let (tid, _) = fetch_entity_chat(
            &client,
            "est_e_placeholder",
            PID,
            EntityKind::Task,
            "tsk_138",
            None,
        )
        .expect("chat");
        assert_eq!(tid, "thr_task138");
        assert_eq!(
            server.requests(),
            vec![
                format!("GET /v1/projects/{PID}/threads"),
                format!("GET /v1/projects/{PID}/threads/thr_task138/messages"),
            ]
        );
    }

    fn describe(msg: &InternalMsg) -> String {
        match msg {
            InternalMsg::SseStatus(st) => format!("status {st:?}"),
            InternalMsg::SseCatchUp => "catch-up".into(),
            InternalMsg::SseWakeup => "wakeup".into(),
            InternalMsg::SseAuthRejected { status, .. } => format!("auth-rejected {status}"),
            _ => "other".into(),
        }
    }

    #[test]
    fn sse_loop_catches_up_after_each_reconnect_but_not_the_first_connect() {
        let server = FakeServer::start(|_, _| Reply::sse_then_close());
        let client = V2Client::new(&server.url, None, true).expect("client");
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let stop = Arc::clone(&cancel);
        thread::spawn(move || run_sse_loop(&client, "est_e_placeholder", PID, &stop, &tx));

        let mut seen = Vec::new();
        while let Ok(msg) = rx.recv_timeout(Duration::from_secs(3)) {
            seen.push(describe(&msg));
            if seen.iter().filter(|m| *m == "catch-up").count() == 2 {
                break;
            }
        }
        cancel.store(true, Ordering::Relaxed);
        let reconnect = r#"status Reconnecting("reconnecting…")"#;
        assert_eq!(
            seen,
            vec![
                "status Connecting",
                "status Connected",
                reconnect,
                "status Connected",
                "catch-up",
                reconnect,
                "status Connected",
                "catch-up",
            ]
        );
    }

    #[test]
    fn sse_loop_stops_for_good_on_auth_rejection() {
        let server = FakeServer::start(|_, _| {
            Reply::status(
                "403 Forbidden",
                r#"{"error":{"code":"forbidden","message":"token revoked"}}"#,
            )
        });
        let client = V2Client::new(&server.url, None, true).expect("client");
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            run_sse_loop(&client, "est_e_placeholder", PID, &cancel, &tx);
            let _ = done_tx.send(());
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the loop must return by itself instead of retrying"
        );
        let seen: Vec<String> = rx.try_iter().map(|m| describe(&m)).collect();
        assert_eq!(seen, vec!["status Connecting", "auth-rejected 403"]);
        assert_eq!(server.count_prefix("GET /v1/events/stream"), 1);
    }

    /// #169 unchanged on the new workers: a 401 on the human token says so once, drops the
    /// token and replays the write on the machine credential.
    #[test]
    fn expired_human_token_is_dropped_once_and_the_write_replayed() {
        let posts = Arc::new(AtomicUsize::new(0));
        let posts_c = Arc::clone(&posts);
        let server = FakeServer::start(move |method, path| {
            if method == "POST" && path == format!("/v1/projects/{PID}/tasks") {
                if posts_c.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Reply::status(
                        "401 Unauthorized",
                        r#"{"error":{"code":"unauthorized","message":"invalid, expired, or revoked credential"}}"#,
                    );
                }
                return Reply::status("201 Created", r#"{"id":"tsk_7","code":"7"}"#);
            }
            default_reply(method, path)
        });
        let engine = super::spawn_engine_with(
            vec![slot_with_human(&server.url, Some("est_u_placeholder"))],
            0,
            None,
            NO_POLL,
        );
        wait_projects_loaded(&engine.event_rx);
        engine
            .cmd_tx
            .send(EngineCmd::ExecuteAction(TuiAction::CreateTask {
                title: "Ship it".into(),
                priority: 1,
                description: String::new(),
                epic_id: None,
                milestone_id: None,
            }))
            .expect("send");
        let seen = Mutex::new(Vec::new());
        let ok = wait_for(&engine.event_rx, Duration::from_secs(5), |ev| match ev {
            EngineEvent::ActionSucceeded { message, .. } => Some(message),
            EngineEvent::HumanSessionExpired { server_idx } => {
                seen.lock()
                    .expect("lock")
                    .push(format!("expired {server_idx}"));
                None
            }
            EngineEvent::HumanStepUpStarted { .. } | EngineEvent::ActionFailed { .. } => {
                seen.lock().expect("lock").push("unexpected".into());
                None
            }
            _ => None,
        })
        .expect("replayed action succeeds");
        assert!(ok.contains("#7"), "{ok}");
        assert_eq!(*seen.lock().expect("lock"), vec!["expired 0".to_string()]);
        assert_eq!(
            server.bearers_for(&format!("POST /v1/projects/{PID}/tasks")),
            vec!["est_u_placeholder", "est_e_placeholder"]
        );
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }

    /// #140 unchanged on the new workers: a write refused (403) on the machine credential
    /// starts a human step-up instead of failing.
    #[test]
    fn forbidden_write_without_human_token_offers_step_up() {
        let server = FakeServer::start(|method, path| {
            if method == "POST" && path == format!("/v1/projects/{PID}/tasks") {
                return Reply::status(
                    "403 Forbidden",
                    r#"{"error":{"code":"forbidden","message":"human step-up required"}}"#,
                );
            }
            if path == "/v1/auth/device/start" {
                // Fail the device flow so the test never opens a browser.
                return Reply::status("500 Internal Server Error", r#"{"error":"test"}"#);
            }
            default_reply(method, path)
        });
        let engine = start(&server);
        wait_projects_loaded(&engine.event_rx);
        engine
            .cmd_tx
            .send(EngineCmd::ExecuteAction(TuiAction::CreateTask {
                title: "Ship it".into(),
                priority: 1,
                description: String::new(),
                epic_id: None,
                milestone_id: None,
            }))
            .expect("send");
        let outcome = wait_for(&engine.event_rx, Duration::from_secs(5), |ev| match ev {
            EngineEvent::HumanStepUpFailed { .. } => Some("step-up"),
            EngineEvent::ActionFailed { .. } => Some("failed"),
            _ => None,
        });
        assert_eq!(outcome, Some("step-up"));
        assert_eq!(server.count("POST /v1/auth/device/start"), 1);
        let _ = engine.cmd_tx.send(EngineCmd::Stop);
    }
}
