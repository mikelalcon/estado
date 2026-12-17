//! Core `estado runner` daemon loop (Phase 2b / 77.2 & 77.7).
//!
//! Responsibilities:
//! - Enforces ToS guardrails on startup ([`crate::tos::validate_tos_compliance`])
//! - Listens to incoming control/inbox signals + pull-fallback scheduling
//! - Honors Emergency Brake (`paused`) immediately without corrupting in-flight turns
//! - Exits cleanly on token revocation (`revoked`)
//! - Periodically renews active task leases
//! - Delegates session resume vs. fresh Context Capsule injection to [`SessionManager`]
//! - Publishes live telemetry including `PresenceState::AwaitingApproval` and auto-clearing
//!   back to `Active` / `Listening` when approval clears or the turn completes

use crate::adapters::{AdapterEvent, AdapterTurnRequest, AgentAdapter, BoxFuture};
use crate::error::{RunnerError, RunnerResult};
use crate::native_wake::{ApprovalSource, normalize_single_line};
use crate::session::{SessionAction, SessionKey, SessionManager, SessionRoleKind};
use crate::tos::{TosGuardrailConfig, validate_tos_compliance};
use crate::worktree::WorktreeManager;
use estado_core::clock;
use estado_core::domain::{ContextCapsule, Task, TaskLease};
use estado_core::identity::{DeliveryMode, InboxItem, PresenceState};
use estado_core::ids::{PrincipalId, ProjectId, TaskId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Ephemeral telemetry payload published by the runner daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryUpdate {
    pub presence_state: PresenceState,
    pub delivery_mode: DeliveryMode,
    pub current_task_id: Option<TaskId>,
    pub approval_summary: Option<String>,
    pub approval_since_ms: Option<i64>,
    pub approval_source: Option<String>,
    pub short_term_pct: Option<u8>,
    pub long_term_pct: Option<u8>,
}

impl TelemetryUpdate {
    pub fn listening(delivery_mode: DeliveryMode) -> Self {
        Self {
            presence_state: PresenceState::Listening,
            delivery_mode,
            current_task_id: None,
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
            short_term_pct: None,
            long_term_pct: None,
        }
    }

    pub fn active(delivery_mode: DeliveryMode, task_id: TaskId) -> Self {
        Self {
            presence_state: PresenceState::Active,
            delivery_mode,
            current_task_id: Some(task_id),
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
            short_term_pct: None,
            long_term_pct: None,
        }
    }

    pub fn awaiting_approval(
        delivery_mode: DeliveryMode,
        task_id: TaskId,
        summary: String,
        source: ApprovalSource,
        since_ms: i64,
    ) -> Self {
        Self {
            presence_state: PresenceState::AwaitingApproval,
            delivery_mode,
            current_task_id: Some(task_id),
            approval_summary: Some(summary),
            approval_since_ms: Some(since_ms),
            approval_source: Some(source.as_str().to_string()),
            short_term_pct: None,
            long_term_pct: None,
        }
    }

    pub fn offline(delivery_mode: DeliveryMode) -> Self {
        Self {
            presence_state: PresenceState::Offline,
            delivery_mode,
            current_task_id: None,
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
            short_term_pct: None,
            long_term_pct: None,
        }
    }
}

/// Asynchronous control/wake signals streamed from the server (or in-memory test harness).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlSignal {
    Inbox(Box<InboxItem>),
    Paused { reason: Option<String> },
    Resumed,
    Revoked { reason: String },
    Shutdown,
}

impl ControlSignal {
    pub fn inbox(item: InboxItem) -> Self {
        Self::Inbox(Box::new(item))
    }
}

/// One unit of claimed or inbox-triggered work to execute in the runner loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkAssignment {
    pub task: Task,
    pub lease: Option<TaskLease>,
    pub capsule: Option<ContextCapsule>,
    pub role_kind: SessionRoleKind,
    pub inbox_item: Option<InboxItem>,
    pub extra_instructions: Option<String>,
}

/// Pluggable async transport boundary between [`RunnerDaemon`] and an Estado v2 server.
pub trait RunnerTransport: Send + Sync {
    fn is_paused(&self) -> BoxFuture<'_, RunnerResult<bool>>;
    fn is_revoked(&self) -> BoxFuture<'_, RunnerResult<bool>>;
    fn claim_next_work(&self) -> BoxFuture<'_, RunnerResult<Option<WorkAssignment>>>;
    fn resolve_inbox_work(
        &self,
        item: &InboxItem,
    ) -> BoxFuture<'_, RunnerResult<Option<WorkAssignment>>>;
    fn renew_lease(
        &self,
        task_id: &TaskId,
        lease_token: &str,
    ) -> BoxFuture<'_, RunnerResult<TaskLease>>;
    fn publish_telemetry(&self, update: TelemetryUpdate) -> BoxFuture<'_, RunnerResult<()>>;
    fn get_capsule(&self, entity_id: &str) -> BoxFuture<'_, RunnerResult<Option<ContextCapsule>>>;
    fn ack_inbox_item(&self, item_id: &str) -> BoxFuture<'_, RunnerResult<()>>;
    fn subscribe_signals(&self) -> BoxFuture<'_, RunnerResult<mpsc::Receiver<ControlSignal>>>;
}

// ---------------------------------------------------------------------------
// Runner Configuration & Daemon
// ---------------------------------------------------------------------------

/// Configuration for [`RunnerDaemon`].
#[derive(Clone, Debug)]
pub struct RunnerConfig {
    pub project_id: ProjectId,
    pub agent_principal_id: PrincipalId,
    pub agent_handle: String,
    pub workdir: PathBuf,
    pub tos: TosGuardrailConfig,
    pub lease_renew_interval: Duration,
    pub pull_poll_interval: Duration,
    pub heartbeat_interval: Duration,
    pub delivery_mode: DeliveryMode,
}

impl RunnerConfig {
    pub fn new(
        project_id: ProjectId,
        agent_principal_id: PrincipalId,
        agent_handle: impl Into<String>,
        workdir: impl Into<PathBuf>,
        tos: TosGuardrailConfig,
    ) -> Self {
        Self {
            project_id,
            agent_principal_id,
            agent_handle: agent_handle.into(),
            workdir: workdir.into(),
            tos,
            lease_renew_interval: Duration::from_secs(60),
            pull_poll_interval: Duration::from_secs(5),
            heartbeat_interval: Duration::from_secs(30),
            delivery_mode: DeliveryMode::Runner,
        }
    }
}

/// Clean termination reason returned by [`RunnerDaemon::run`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunnerStopReason {
    Shutdown,
    Revoked(String),
    StreamClosed,
}

/// Statistics captured during a [`RunnerDaemon`] run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunnerStats {
    pub turns_completed: u64,
    pub turns_failed: u64,
    pub leases_renewed: u64,
    pub approvals_reported: u64,
}

/// Headless BYOA agent runner daemon.
pub struct RunnerDaemon {
    config: RunnerConfig,
    transport: Arc<dyn RunnerTransport>,
    adapter: Arc<dyn AgentAdapter>,
    sessions: SessionManager,
    worktree_manager: Option<WorktreeManager>,
    stats: RunnerStats,
}

impl RunnerDaemon {
    pub fn new(
        config: RunnerConfig,
        transport: Arc<dyn RunnerTransport>,
        adapter: Arc<dyn AgentAdapter>,
    ) -> Self {
        Self {
            config,
            transport,
            adapter,
            sessions: SessionManager::new(),
            worktree_manager: None,
            stats: RunnerStats::default(),
        }
    }

    pub fn with_worktree_manager(mut self, mgr: WorktreeManager) -> Self {
        self.worktree_manager = Some(mgr);
        self
    }

    pub fn sessions(&self) -> &SessionManager {
        &self.sessions
    }

    pub fn sessions_mut(&mut self) -> &mut SessionManager {
        &mut self.sessions
    }

    pub fn worktree_manager(&self) -> Option<&WorktreeManager> {
        self.worktree_manager.as_ref()
    }

    pub fn stats(&self) -> &RunnerStats {
        &self.stats
    }

    /// Run the daemon using process environment variables for ToS guardrail validation.
    pub async fn run(
        &mut self,
        shutdown_rx: watch::Receiver<bool>,
    ) -> RunnerResult<RunnerStopReason> {
        self.run_with_env(shutdown_rx, |k| std::env::var(k).ok())
            .await
    }

    /// Run the daemon with an injectable environment lookup (for deterministic tests).
    pub async fn run_with_env<F>(
        &mut self,
        mut shutdown_rx: watch::Receiver<bool>,
        env_lookup: F,
    ) -> RunnerResult<RunnerStopReason>
    where
        F: Fn(&str) -> Option<String>,
    {
        // 1. Strict ToS guardrails on startup.
        if let Err(err) = validate_tos_compliance(&self.config.tos, env_lookup) {
            tracing::warn!(
                project_id = %self.config.project_id.0,
                agent_handle = %self.config.agent_handle,
                adapter = self.adapter.name(),
                error = %err,
                "runner daemon startup blocked by ToS guardrails"
            );
            return Err(err);
        }

        // 2. Check revocation before subscribing.
        if self.transport.is_revoked().await? {
            tracing::warn!(
                project_id = %self.config.project_id.0,
                agent_handle = %self.config.agent_handle,
                "runner credential revoked before startup"
            );
            return Ok(RunnerStopReason::Revoked(
                "credential revoked before startup".into(),
            ));
        }

        let mut paused = self.transport.is_paused().await?;
        let mut signal_rx = self.transport.subscribe_signals().await?;
        let mut deferred_inbox: VecDeque<InboxItem> = VecDeque::new();

        tracing::info!(
            project_id = %self.config.project_id.0,
            agent_handle = %self.config.agent_handle,
            adapter = self.adapter.name(),
            delivery_mode = ?self.config.delivery_mode,
            paused,
            "runner daemon started"
        );

        // 3. Advertise initial listening presence.
        if let Err(RunnerError::Revoked(reason)) = self
            .transport
            .publish_telemetry(TelemetryUpdate::listening(self.config.delivery_mode))
            .await
        {
            tracing::warn!(
                project_id = %self.config.project_id.0,
                agent_handle = %self.config.agent_handle,
                reason = %reason,
                "runner daemon revoked during initial telemetry"
            );
            return Ok(RunnerStopReason::Revoked(reason));
        }

        let mut pull_tick = tokio::time::interval(self.config.pull_poll_interval);
        pull_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut hb_tick = tokio::time::interval(self.config.heartbeat_interval);
        hb_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            if *shutdown_rx.borrow() {
                let _ = self
                    .transport
                    .publish_telemetry(TelemetryUpdate::offline(self.config.delivery_mode))
                    .await;
                self.log_stop(&RunnerStopReason::Shutdown);
                return Ok(RunnerStopReason::Shutdown);
            }

            // Drain any deferred inbox items when unpaused.
            if !paused && let Some(item) = deferred_inbox.pop_front() {
                match self
                    .handle_inbox_item(
                        item,
                        &mut paused,
                        &mut signal_rx,
                        &mut shutdown_rx,
                        &mut deferred_inbox,
                    )
                    .await?
                {
                    LoopDirective::Continue => continue,
                    LoopDirective::Stop(reason) => {
                        self.log_stop(&reason);
                        return Ok(reason);
                    }
                }
            }

            tokio::select! {
                biased;

                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        let _ = self
                            .transport
                            .publish_telemetry(TelemetryUpdate::offline(self.config.delivery_mode))
                            .await;
                        self.log_stop(&RunnerStopReason::Shutdown);
                        return Ok(RunnerStopReason::Shutdown);
                    }
                }

                maybe_sig = signal_rx.recv() => {
                    match maybe_sig {
                        Some(ControlSignal::Revoked { reason }) => {
                            let _ = self
                                .transport
                                .publish_telemetry(TelemetryUpdate::offline(self.config.delivery_mode))
                                .await;
                            let stop = RunnerStopReason::Revoked(reason);
                            self.log_stop(&stop);
                            return Ok(stop);
                        }
                        Some(ControlSignal::Shutdown) => {
                            let _ = self
                                .transport
                                .publish_telemetry(TelemetryUpdate::offline(self.config.delivery_mode))
                                .await;
                            self.log_stop(&RunnerStopReason::Shutdown);
                            return Ok(RunnerStopReason::Shutdown);
                        }
                        Some(ControlSignal::Paused { .. }) => {
                            tracing::info!(
                                project_id = %self.config.project_id.0,
                                agent_handle = %self.config.agent_handle,
                                "runner daemon paused by control signal"
                            );
                            paused = true;
                        }
                        Some(ControlSignal::Resumed) => {
                            tracing::info!(
                                project_id = %self.config.project_id.0,
                                agent_handle = %self.config.agent_handle,
                                "runner daemon resumed by control signal"
                            );
                            paused = false;
                        }
                        Some(ControlSignal::Inbox(item)) => {
                            let item = *item;
                            if paused || self.transport.is_paused().await? {
                                paused = true;
                                deferred_inbox.push_back(item);
                            } else {
                                match self
                                    .handle_inbox_item(
                                        item,
                                        &mut paused,
                                        &mut signal_rx,
                                        &mut shutdown_rx,
                                        &mut deferred_inbox,
                                    )
                                    .await?
                                {
                                    LoopDirective::Continue => {}
                                    LoopDirective::Stop(reason) => {
                                        self.log_stop(&reason);
                                        return Ok(reason);
                                    }
                                }
                            }
                        }
                        None => {
                            let _ = self
                                .transport
                                .publish_telemetry(TelemetryUpdate::offline(self.config.delivery_mode))
                                .await;
                            self.log_stop(&RunnerStopReason::StreamClosed);
                            return Ok(RunnerStopReason::StreamClosed);
                        }
                    }
                }

                _ = pull_tick.tick() => {
                    if self.transport.is_revoked().await? {
                        let stop = RunnerStopReason::Revoked("credential revoked".into());
                        self.log_stop(&stop);
                        return Ok(stop);
                    }
                    let remote_paused = self.transport.is_paused().await?;
                    if remote_paused {
                        paused = true;
                        continue;
                    }
                    paused = false;

                    match self.transport.claim_next_work().await {
                        Ok(Some(work)) => {
                            tracing::info!(
                                project_id = %self.config.project_id.0,
                                agent_handle = %self.config.agent_handle,
                                task_id = %work.task.id.0,
                                task_code = %work.task.code,
                                adapter = self.adapter.name(),
                                "runner claimed task"
                            );
                            match self
                                .execute_work(
                                    work,
                                    &mut paused,
                                    &mut signal_rx,
                                    &mut shutdown_rx,
                                    &mut deferred_inbox,
                                )
                                .await?
                            {
                                LoopDirective::Continue => {}
                                LoopDirective::Stop(reason) => {
                                    self.log_stop(&reason);
                                    return Ok(reason);
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(RunnerError::Paused(_)) => {
                            paused = true;
                        }
                        Err(RunnerError::Revoked(reason)) => {
                            let stop = RunnerStopReason::Revoked(reason);
                            self.log_stop(&stop);
                            return Ok(stop);
                        }
                        Err(e) => {
                            tracing::warn!(
                                project_id = %self.config.project_id.0,
                                agent_handle = %self.config.agent_handle,
                                error = %e,
                                "runner failed to claim next task"
                            );
                            return Err(e);
                        }
                    }
                }

                _ = hb_tick.tick() => {
                    if self.transport.is_revoked().await? {
                        let stop = RunnerStopReason::Revoked("credential revoked".into());
                        self.log_stop(&stop);
                        return Ok(stop);
                    }
                    if let Err(RunnerError::Revoked(reason)) = self
                        .transport
                        .publish_telemetry(TelemetryUpdate::listening(self.config.delivery_mode))
                        .await
                    {
                        let stop = RunnerStopReason::Revoked(reason);
                        self.log_stop(&stop);
                        return Ok(stop);
                    }
                }
            }
        }
    }

    fn log_stop(&self, reason: &RunnerStopReason) {
        tracing::info!(
            project_id = %self.config.project_id.0,
            agent_handle = %self.config.agent_handle,
            adapter = self.adapter.name(),
            reason = ?reason,
            turns_completed = self.stats.turns_completed,
            turns_failed = self.stats.turns_failed,
            leases_renewed = self.stats.leases_renewed,
            "runner daemon stopped"
        );
    }

    async fn handle_inbox_item(
        &mut self,
        item: InboxItem,
        paused: &mut bool,
        signal_rx: &mut mpsc::Receiver<ControlSignal>,
        shutdown_rx: &mut watch::Receiver<bool>,
        deferred_inbox: &mut VecDeque<InboxItem>,
    ) -> RunnerResult<LoopDirective> {
        let item_id = item.id.clone();
        match self.transport.resolve_inbox_work(&item).await {
            Ok(Some(mut work)) => {
                if work.inbox_item.is_none() {
                    work.inbox_item = Some(item);
                }
                let directive = self
                    .execute_work(work, paused, signal_rx, shutdown_rx, deferred_inbox)
                    .await?;
                if matches!(directive, LoopDirective::Continue) {
                    let _ = self.transport.ack_inbox_item(&item_id).await;
                }
                Ok(directive)
            }
            Ok(None) => {
                let _ = self.transport.ack_inbox_item(&item_id).await;
                Ok(LoopDirective::Continue)
            }
            Err(RunnerError::Paused(_)) => {
                *paused = true;
                deferred_inbox.push_front(item);
                Ok(LoopDirective::Continue)
            }
            Err(RunnerError::Revoked(reason)) => {
                Ok(LoopDirective::Stop(RunnerStopReason::Revoked(reason)))
            }
            Err(e) => Err(e),
        }
    }

    async fn execute_work(
        &mut self,
        work: WorkAssignment,
        paused: &mut bool,
        signal_rx: &mut mpsc::Receiver<ControlSignal>,
        shutdown_rx: &mut watch::Receiver<bool>,
        deferred_inbox: &mut VecDeque<InboxItem>,
    ) -> RunnerResult<LoopDirective> {
        let key = SessionKey::new(work.task.id.as_str(), work.role_kind);
        let capsule = match work.capsule.clone() {
            Some(c) => Some(c),
            None => self.transport.get_capsule(work.task.id.as_str()).await?,
        };

        let (resume_session_id, prompt) = match self.sessions.plan_turn(
            &key,
            &work.task,
            capsule.as_ref(),
            work.inbox_item.as_ref(),
            work.extra_instructions.as_deref(),
        ) {
            SessionAction::StartFresh { prompt } => (None, prompt),
            SessionAction::Resume {
                provider_session_id,
            } => (Some(provider_session_id), build_followup_prompt(&work)),
        };

        let workdir = work
            .lease
            .as_ref()
            .and_then(|l| l.worktree_path.as_deref())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.config.workdir.clone());

        let started = Instant::now();
        let resumed = resume_session_id.is_some();
        let req = AdapterTurnRequest {
            workdir,
            prompt,
            resume_session_id,
            env_overrides: Vec::new(),
        };

        tracing::info!(
            project_id = %self.config.project_id.0,
            agent_handle = %self.config.agent_handle,
            task_id = %work.task.id.0,
            task_code = %work.task.code,
            adapter = self.adapter.name(),
            role = ?work.role_kind,
            resumed,
            "runner starting task turn"
        );

        // Mark active before launching adapter turn.
        if let Err(RunnerError::Revoked(reason)) = self
            .transport
            .publish_telemetry(TelemetryUpdate::active(
                self.config.delivery_mode,
                work.task.id.clone(),
            ))
            .await
        {
            return Ok(LoopDirective::Stop(RunnerStopReason::Revoked(reason)));
        }

        let (event_tx, mut event_rx) = mpsc::channel::<AdapterEvent>(64);
        let adapter = Arc::clone(&self.adapter);
        let adapter_fut = adapter.run_turn(&req, event_tx);
        tokio::pin!(adapter_fut);

        let mut lease_tick = tokio::time::interval(self.config.lease_renew_interval);
        lease_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Consume the immediate first tick so renewal happens after one interval.
        lease_tick.tick().await;

        let mut in_approval = false;
        let mut stop_directive: Option<LoopDirective> = None;

        let turn_result = loop {
            tokio::select! {
                res = &mut adapter_fut => {
                    break Some(res);
                }

                maybe_ev = event_rx.recv() => {
                    if let Some(ev) = maybe_ev
                        && let Some(dir) = self
                            .handle_adapter_event(ev, &key, &work.task.id, &mut in_approval)
                            .await?
                    {
                        stop_directive = Some(dir);
                        break None;
                    }
                }

                _ = lease_tick.tick(), if work.lease.is_some() => {
                    if let Some(lease) = &work.lease {
                        match self.transport.renew_lease(&work.task.id, &lease.lease_token).await {
                            Ok(_) => {
                                self.stats.leases_renewed += 1;
                                tracing::debug!(
                                    project_id = %self.config.project_id.0,
                                    task_id = %work.task.id.0,
                                    renewals = self.stats.leases_renewed,
                                    "renewed task lease"
                                );
                            }
                            Err(RunnerError::Revoked(reason)) => {
                                tracing::warn!(
                                    project_id = %self.config.project_id.0,
                                    task_id = %work.task.id.0,
                                    reason = %reason,
                                    "task lease renewal rejected: credential revoked"
                                );
                                stop_directive = Some(LoopDirective::Stop(
                                    RunnerStopReason::Revoked(reason),
                                ));
                                break None;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    project_id = %self.config.project_id.0,
                                    task_id = %work.task.id.0,
                                    error = %err,
                                    "task lease renewal failed"
                                );
                            }
                        }
                    }
                }

                maybe_sig = signal_rx.recv() => {
                    match maybe_sig {
                        Some(ControlSignal::Revoked { reason }) => {
                            stop_directive = Some(LoopDirective::Stop(
                                RunnerStopReason::Revoked(reason),
                            ));
                            break None;
                        }
                        Some(ControlSignal::Paused { .. }) => {
                            // Emergency Brake: stop future dispatches immediately, let in-flight
                            // checkpoint/turn settle cleanly.
                            *paused = true;
                        }
                        Some(ControlSignal::Resumed) => {
                            *paused = false;
                        }
                        Some(ControlSignal::Inbox(item)) => {
                            deferred_inbox.push_back(*item);
                        }
                        Some(ControlSignal::Shutdown) => {
                            stop_directive = Some(LoopDirective::Stop(RunnerStopReason::Shutdown));
                            break None;
                        }
                        None => {
                            stop_directive = Some(LoopDirective::Stop(
                                RunnerStopReason::StreamClosed,
                            ));
                            break None;
                        }
                    }
                }

                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        stop_directive = Some(LoopDirective::Stop(RunnerStopReason::Shutdown));
                        break None;
                    }
                }
            }
        };

        // Drain any remaining events emitted right before adapter completion.
        while let Ok(ev) = event_rx.try_recv() {
            if let Some(dir) = self
                .handle_adapter_event(ev, &key, &work.task.id, &mut in_approval)
                .await?
                && stop_directive.is_none()
            {
                stop_directive = Some(dir);
            }
        }

        if let Some(dir) = stop_directive {
            let _ = self
                .transport
                .publish_telemetry(TelemetryUpdate::offline(self.config.delivery_mode))
                .await;
            return Ok(dir);
        }

        let duration_secs = started.elapsed().as_secs_f64();
        match turn_result {
            Some(Ok(res)) => {
                self.stats.turns_completed += 1;
                tracing::info!(
                    project_id = %self.config.project_id.0,
                    agent_handle = %self.config.agent_handle,
                    task_id = %work.task.id.0,
                    adapter = self.adapter.name(),
                    exit_code = res.exit_code,
                    duration_secs,
                    "runner task turn completed"
                );
                if work.role_kind == SessionRoleKind::ReviewGate {
                    // Always reset after a review gate so subsequent gates start fresh.
                    self.sessions.invalidate_key(&key);
                } else if let Some(sid) = res.session_id {
                    self.sessions.record_session(key, sid);
                }
            }
            Some(Err(err)) => {
                self.stats.turns_failed += 1;
                tracing::warn!(
                    project_id = %self.config.project_id.0,
                    agent_handle = %self.config.agent_handle,
                    task_id = %work.task.id.0,
                    adapter = self.adapter.name(),
                    duration_secs,
                    error = %err,
                    "runner task turn failed"
                );
            }
            None => {}
        }

        // Clear active/awaiting_approval state back to Listening.
        if let Err(RunnerError::Revoked(reason)) = self
            .transport
            .publish_telemetry(TelemetryUpdate::listening(self.config.delivery_mode))
            .await
        {
            return Ok(LoopDirective::Stop(RunnerStopReason::Revoked(reason)));
        }

        Ok(LoopDirective::Continue)
    }

    async fn handle_adapter_event(
        &mut self,
        ev: AdapterEvent,
        key: &SessionKey,
        task_id: &TaskId,
        in_approval: &mut bool,
    ) -> RunnerResult<Option<LoopDirective>> {
        match ev {
            AdapterEvent::SessionStarted(sid) => {
                self.sessions.record_session(key.clone(), sid);
            }
            AdapterEvent::ApprovalRequested { summary } => {
                *in_approval = true;
                self.stats.approvals_reported += 1;
                tracing::info!(
                    project_id = %self.config.project_id.0,
                    task_id = %task_id.0,
                    source = self.adapter.approval_source().as_str(),
                    "runner task awaiting owner approval"
                );
                let update = TelemetryUpdate::awaiting_approval(
                    self.config.delivery_mode,
                    task_id.clone(),
                    summary,
                    self.adapter.approval_source(),
                    clock::now_ms(),
                );
                if let Err(RunnerError::Revoked(reason)) =
                    self.transport.publish_telemetry(update).await
                {
                    return Ok(Some(LoopDirective::Stop(RunnerStopReason::Revoked(reason))));
                }
            }
            AdapterEvent::OutputDelta(_) => {
                if *in_approval {
                    *in_approval = false;
                    tracing::debug!(
                        project_id = %self.config.project_id.0,
                        task_id = %task_id.0,
                        "runner task approval cleared"
                    );
                    let update =
                        TelemetryUpdate::active(self.config.delivery_mode, task_id.clone());
                    if let Err(RunnerError::Revoked(reason)) =
                        self.transport.publish_telemetry(update).await
                    {
                        return Ok(Some(LoopDirective::Stop(RunnerStopReason::Revoked(reason))));
                    }
                }
            }
            AdapterEvent::Completed { .. } | AdapterEvent::Failed(_) => {
                *in_approval = false;
            }
        }
        Ok(None)
    }
}

enum LoopDirective {
    Continue,
    Stop(RunnerStopReason),
}

fn build_followup_prompt(work: &WorkAssignment) -> String {
    if let Some(extra) = work
        .extra_instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return extra.to_string();
    }
    if let Some(item) = &work.inbox_item {
        for key in ["text", "summary", "message"] {
            if let Some(s) = item.payload.get(key).and_then(Value::as_str) {
                let clean = normalize_single_line(s);
                if !clean.is_empty() {
                    return format!("Follow-up on task {}: {clean}", work.task.code);
                }
            }
        }
        return format!(
            "Follow-up on task {} (inbox {}: {})",
            work.task.code, item.kind, item.id
        );
    }
    format!(
        "Continue work on task {}: {}",
        work.task.code, work.task.title
    )
}

// ---------------------------------------------------------------------------
// InMemoryRunnerTransport (for unit/integration tests & local simulation)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct InMemoryState {
    paused: bool,
    revoked: Option<String>,
    pull_queue: VecDeque<WorkAssignment>,
    inbox_work: HashMap<String, WorkAssignment>,
    capsules: HashMap<String, ContextCapsule>,
    telemetry_log: Vec<TelemetryUpdate>,
    lease_renewals: Vec<(TaskId, String)>,
    acked_inbox_ids: Vec<String>,
    signal_rx: Option<mpsc::Receiver<ControlSignal>>,
}

/// Thread-safe in-memory [`RunnerTransport`] recording all daemon interactions.
pub struct InMemoryRunnerTransport {
    state: Mutex<InMemoryState>,
    signal_tx: mpsc::Sender<ControlSignal>,
}

impl Default for InMemoryRunnerTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryRunnerTransport {
    pub fn new() -> Self {
        let (signal_tx, signal_rx) = mpsc::channel(64);
        Self {
            state: Mutex::new(InMemoryState {
                signal_rx: Some(signal_rx),
                ..Default::default()
            }),
            signal_tx,
        }
    }

    pub fn signal_sender(&self) -> mpsc::Sender<ControlSignal> {
        self.signal_tx.clone()
    }

    pub async fn send_signal(&self, sig: ControlSignal) -> RunnerResult<()> {
        self.signal_tx
            .send(sig)
            .await
            .map_err(|_| RunnerError::Transport("signal channel closed".into()))
    }

    pub fn set_paused(&self, paused: bool) {
        self.state.lock().unwrap().paused = paused;
    }

    pub fn set_revoked(&self, reason: Option<String>) {
        self.state.lock().unwrap().revoked = reason;
    }

    pub fn enqueue_pull_work(&self, work: WorkAssignment) {
        self.state.lock().unwrap().pull_queue.push_back(work);
    }

    pub fn register_inbox_work(&self, key: impl Into<String>, work: WorkAssignment) {
        self.state
            .lock()
            .unwrap()
            .inbox_work
            .insert(key.into(), work);
    }

    pub fn put_capsule(&self, entity_id: impl Into<String>, capsule: ContextCapsule) {
        self.state
            .lock()
            .unwrap()
            .capsules
            .insert(entity_id.into(), capsule);
    }

    pub fn telemetry_log(&self) -> Vec<TelemetryUpdate> {
        self.state.lock().unwrap().telemetry_log.clone()
    }

    pub fn lease_renewals(&self) -> Vec<(TaskId, String)> {
        self.state.lock().unwrap().lease_renewals.clone()
    }

    pub fn acked_inbox_ids(&self) -> Vec<String> {
        self.state.lock().unwrap().acked_inbox_ids.clone()
    }
}

impl RunnerTransport for InMemoryRunnerTransport {
    fn is_paused(&self) -> BoxFuture<'_, RunnerResult<bool>> {
        let paused = self.state.lock().unwrap().paused;
        Box::pin(async move { Ok(paused) })
    }

    fn is_revoked(&self) -> BoxFuture<'_, RunnerResult<bool>> {
        let revoked = self.state.lock().unwrap().revoked.is_some();
        Box::pin(async move { Ok(revoked) })
    }

    fn claim_next_work(&self) -> BoxFuture<'_, RunnerResult<Option<WorkAssignment>>> {
        let mut st = self.state.lock().unwrap();
        if let Some(reason) = st.revoked.clone() {
            return Box::pin(async move { Err(RunnerError::Revoked(reason)) });
        }
        if st.paused {
            return Box::pin(async move { Err(RunnerError::Paused("project paused".into())) });
        }
        let next = st.pull_queue.pop_front();
        Box::pin(async move { Ok(next) })
    }

    fn resolve_inbox_work(
        &self,
        item: &InboxItem,
    ) -> BoxFuture<'_, RunnerResult<Option<WorkAssignment>>> {
        let mut st = self.state.lock().unwrap();
        if let Some(reason) = st.revoked.clone() {
            return Box::pin(async move { Err(RunnerError::Revoked(reason)) });
        }
        if st.paused {
            return Box::pin(async move { Err(RunnerError::Paused("project paused".into())) });
        }
        let found = st.inbox_work.remove(&item.id).or_else(|| {
            item.entity_id
                .as_ref()
                .and_then(|eid| st.inbox_work.get(eid).cloned())
        });
        Box::pin(async move { Ok(found) })
    }

    fn renew_lease(
        &self,
        task_id: &TaskId,
        lease_token: &str,
    ) -> BoxFuture<'_, RunnerResult<TaskLease>> {
        let mut st = self.state.lock().unwrap();
        if let Some(reason) = st.revoked.clone() {
            return Box::pin(async move { Err(RunnerError::Revoked(reason)) });
        }
        st.lease_renewals
            .push((task_id.clone(), lease_token.to_string()));
        let now = clock::now_ms();
        let lease = TaskLease {
            task_id: task_id.clone(),
            project_id: ProjectId("prj_mem".into()),
            holder_principal_id: PrincipalId("prn_mem".into()),
            credential_id: None,
            lease_token: lease_token.to_string(),
            branch: None,
            worktree_path: None,
            acquired_at_ms: now,
            renewed_at_ms: now,
            expires_at_ms: now + 180_000,
            version: 1,
        };
        Box::pin(async move { Ok(lease) })
    }

    fn publish_telemetry(&self, update: TelemetryUpdate) -> BoxFuture<'_, RunnerResult<()>> {
        let mut st = self.state.lock().unwrap();
        if let Some(reason) = st.revoked.clone() {
            return Box::pin(async move { Err(RunnerError::Revoked(reason)) });
        }
        st.telemetry_log.push(update);
        Box::pin(async move { Ok(()) })
    }

    fn get_capsule(&self, entity_id: &str) -> BoxFuture<'_, RunnerResult<Option<ContextCapsule>>> {
        let cap = self.state.lock().unwrap().capsules.get(entity_id).cloned();
        Box::pin(async move { Ok(cap) })
    }

    fn ack_inbox_item(&self, item_id: &str) -> BoxFuture<'_, RunnerResult<()>> {
        self.state
            .lock()
            .unwrap()
            .acked_inbox_ids
            .push(item_id.to_string());
        Box::pin(async move { Ok(()) })
    }

    fn subscribe_signals(&self) -> BoxFuture<'_, RunnerResult<mpsc::Receiver<ControlSignal>>> {
        let rx = self.state.lock().unwrap().signal_rx.take();
        Box::pin(async move {
            rx.ok_or_else(|| RunnerError::Transport("signal stream already subscribed".into()))
        })
    }
}

// ---------------------------------------------------------------------------
// HttpRunnerTransport (backed by `estado-client::Client`)
// ---------------------------------------------------------------------------

/// HTTPS/SSE transport helper connecting [`RunnerDaemon`] to a live `estado-server`
/// using the pinned-TLS [`estado_client::Client`].
#[derive(Clone, Debug)]
pub struct HttpRunnerTransport {
    client: estado_client::Client,
    project_id: ProjectId,
    principal_id: PrincipalId,
}

impl HttpRunnerTransport {
    pub fn new(
        client: estado_client::Client,
        project_id: ProjectId,
        principal_id: PrincipalId,
    ) -> Self {
        Self {
            client,
            project_id,
            principal_id,
        }
    }

    pub fn client(&self) -> &estado_client::Client {
        &self.client
    }

    pub fn project_id(&self) -> &ProjectId {
        &self.project_id
    }

    pub fn principal_id(&self) -> &PrincipalId {
        &self.principal_id
    }

    fn map_http_status(code: u16, body: &Value) -> RunnerError {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("HTTP {code}"));
        match code {
            401 | 403 => RunnerError::Revoked(msg),
            423 => RunnerError::Paused(msg),
            _ => RunnerError::Transport(format!("HTTP {code}: {msg}")),
        }
    }
}

impl RunnerTransport for HttpRunnerTransport {
    fn is_paused(&self) -> BoxFuture<'_, RunnerResult<bool>> {
        let client = self.client.clone();
        let pid = self.project_id.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let (code, body) = client
                    .get(&format!("/v1/projects/{pid}"))
                    .map_err(RunnerError::Transport)?;
                match code {
                    200 => Ok(body.get("paused").and_then(Value::as_bool).unwrap_or(false)),
                    423 => Ok(true),
                    401 | 403 => Err(Self::map_http_status(code, &body)),
                    _ => Ok(false),
                }
            })
            .await
            .map_err(|e| RunnerError::Transport(e.to_string()))?
        })
    }

    fn is_revoked(&self) -> BoxFuture<'_, RunnerResult<bool>> {
        let client = self.client.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let (code, _) = client.get("/v1/auth/me").map_err(RunnerError::Transport)?;
                Ok(matches!(code, 401 | 403))
            })
            .await
            .map_err(|e| RunnerError::Transport(e.to_string()))?
        })
    }

    fn claim_next_work(&self) -> BoxFuture<'_, RunnerResult<Option<WorkAssignment>>> {
        let client = self.client.clone();
        let pid = self.project_id.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let (code, body) = client
                    .post(&format!("/v1/projects/{pid}/tasks/next"), &json!({}))
                    .map_err(RunnerError::Transport)?;
                match code {
                    200 => {
                        let Some(task_val) = body.get("task").filter(|v| !v.is_null()) else {
                            return Ok(None);
                        };
                        let task: Task = serde_json::from_value(task_val.clone())?;
                        let lease: Option<TaskLease> = body
                            .get("lease")
                            .filter(|v| !v.is_null())
                            .map(|v| serde_json::from_value(v.clone()))
                            .transpose()?;
                        Ok(Some(WorkAssignment {
                            task,
                            lease,
                            capsule: None,
                            role_kind: SessionRoleKind::TaskWork,
                            inbox_item: None,
                            extra_instructions: None,
                        }))
                    }
                    204 => Ok(None),
                    _ => Err(Self::map_http_status(code, &body)),
                }
            })
            .await
            .map_err(|e| RunnerError::Transport(e.to_string()))?
        })
    }

    fn resolve_inbox_work(
        &self,
        item: &InboxItem,
    ) -> BoxFuture<'_, RunnerResult<Option<WorkAssignment>>> {
        let client = self.client.clone();
        let pid = self.project_id.0.clone();
        let item = item.clone();
        Box::pin(async move {
            let Some(entity_id) = item.entity_id.clone() else {
                return Ok(None);
            };
            tokio::task::spawn_blocking(move || {
                let (code, body) = client
                    .get(&format!("/v1/projects/{pid}/tasks/{entity_id}"))
                    .map_err(RunnerError::Transport)?;
                match code {
                    200 => {
                        let task: Task = serde_json::from_value(body)?;
                        let role_kind = if item.kind.contains("review") {
                            SessionRoleKind::ReviewGate
                        } else if item.thread_id.is_some() {
                            SessionRoleKind::ThreadReply
                        } else {
                            SessionRoleKind::TaskWork
                        };
                        Ok(Some(WorkAssignment {
                            task,
                            lease: None,
                            capsule: None,
                            role_kind,
                            inbox_item: Some(item),
                            extra_instructions: None,
                        }))
                    }
                    404 => Ok(None),
                    _ => Err(Self::map_http_status(code, &body)),
                }
            })
            .await
            .map_err(|e| RunnerError::Transport(e.to_string()))?
        })
    }

    fn renew_lease(
        &self,
        task_id: &TaskId,
        lease_token: &str,
    ) -> BoxFuture<'_, RunnerResult<TaskLease>> {
        let client = self.client.clone();
        let pid = self.project_id.0.clone();
        let tid = task_id.0.clone();
        let token = lease_token.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let (code, body) = client
                    .post(
                        &format!("/v1/projects/{pid}/tasks/{tid}/lease/renew"),
                        &json!({ "lease_token": token }),
                    )
                    .map_err(RunnerError::Transport)?;
                if code == 200 {
                    Ok(serde_json::from_value(body)?)
                } else {
                    Err(Self::map_http_status(code, &body))
                }
            })
            .await
            .map_err(|e| RunnerError::Transport(e.to_string()))?
        })
    }

    fn publish_telemetry(&self, update: TelemetryUpdate) -> BoxFuture<'_, RunnerResult<()>> {
        let client = self.client.clone();
        let pid = self.project_id.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let payload = json!({
                    "presence_state": update.presence_state,
                    "delivery_mode": update.delivery_mode,
                    "short_term_pct": update.short_term_pct,
                    "long_term_pct": update.long_term_pct,
                    "current_task_id": update.current_task_id.map(|id| id.0),
                    "approval_summary": update.approval_summary,
                    "approval_since_ms": update.approval_since_ms,
                    "approval_source": update.approval_source,
                });
                let (code, body) = client
                    .request(
                        "PUT",
                        &format!("/v1/projects/{pid}/agents/me/telemetry"),
                        Some(&payload),
                    )
                    .map_err(RunnerError::Transport)?;
                if (200..300).contains(&code) {
                    Ok(())
                } else {
                    Err(Self::map_http_status(code, &body))
                }
            })
            .await
            .map_err(|e| RunnerError::Transport(e.to_string()))?
        })
    }

    fn get_capsule(&self, entity_id: &str) -> BoxFuture<'_, RunnerResult<Option<ContextCapsule>>> {
        let client = self.client.clone();
        let pid = self.project_id.0.clone();
        let eid = entity_id.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let (code, body) = client
                    .get(&format!("/v1/projects/{pid}/capsules/{eid}"))
                    .map_err(RunnerError::Transport)?;
                match code {
                    200 if !body.is_null() => Ok(Some(serde_json::from_value(body)?)),
                    200 | 404 => Ok(None),
                    _ => Err(Self::map_http_status(code, &body)),
                }
            })
            .await
            .map_err(|e| RunnerError::Transport(e.to_string()))?
        })
    }

    fn ack_inbox_item(&self, item_id: &str) -> BoxFuture<'_, RunnerResult<()>> {
        let client = self.client.clone();
        let id = item_id.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let (code, body) = client
                    .post(&format!("/v1/inbox/{id}/ack"), &json!({}))
                    .map_err(RunnerError::Transport)?;
                if (200..300).contains(&code) {
                    Ok(())
                } else {
                    Err(Self::map_http_status(code, &body))
                }
            })
            .await
            .map_err(|e| RunnerError::Transport(e.to_string()))?
        })
    }

    fn subscribe_signals(&self) -> BoxFuture<'_, RunnerResult<mpsc::Receiver<ControlSignal>>> {
        let client = self.client.clone();
        let pid = self.project_id.0.clone();
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(64);
            tokio::task::spawn_blocking(move || {
                let events = match client.events() {
                    Ok(events) => events,
                    Err(err) => {
                        tracing::warn!(
                            project_id = %pid,
                            error = %err,
                            "runner SSE signal stream failed to connect"
                        );
                        return;
                    }
                };
                for (event_name, data) in events {
                    let sig = match event_name.as_str() {
                        "revoked" => {
                            let reason = data
                                .get("reason")
                                .and_then(Value::as_str)
                                .or_else(|| data.as_str())
                                .map(ToOwned::to_owned)
                                .unwrap_or_else(|| data.to_string());
                            Some(ControlSignal::Revoked { reason })
                        }
                        "paused" => {
                            let reason = data
                                .get("reason")
                                .and_then(Value::as_str)
                                .or_else(|| data.as_str())
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned);
                            Some(ControlSignal::Paused { reason })
                        }
                        "resumed" => Some(ControlSignal::Resumed),
                        "inbox" | "inbox_item" => serde_json::from_value::<InboxItem>(data)
                            .ok()
                            .map(ControlSignal::inbox),
                        _ => None,
                    };
                    if let Some(s) = sig
                        && tx.blocking_send(s).is_err()
                    {
                        break;
                    }
                }
            });
            Ok(rx)
        })
    }
}
