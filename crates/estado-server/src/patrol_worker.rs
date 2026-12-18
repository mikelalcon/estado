//! Background 15s lease expiry sweeper & 30s scheduled Coordinator Patrol worker (Phase 2.6 & 2.8).

use crate::error::ApiResult;
use crate::state::AppState;
use estado_core::clock;
use estado_core::domain::{ActorContext, PrincipalKind, QuestionState};
use estado_core::identity::{InboxTier, PresenceState};
use estado_core::ids::{PrincipalId, ProjectId, TaskId};
use estado_core::patrol::{PatrolDigest, PatrolThresholds, evaluate_patrol};
use estado_core::storage::{EnqueueInboxInput, EnsurePrincipalInput, TaskFilter};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::MissedTickBehavior;

/// Default age after which an offline, non-coordinator agent with no active SSE stream
/// or task leases is deactivated as a ghost (`24 hours`).
pub const DEFAULT_GHOST_AGENT_OFFLINE_MS: i64 = 24 * 60 * 60 * 1_000;

/// Deactivate stale offline non-coordinator ghost agents (`active=0`) and revoke their
/// credentials once they have been offline for at least `max_offline_ms`.
pub async fn reap_stale_offline_agents_at(
    state: &AppState,
    now_ms: i64,
    max_offline_ms: i64,
) -> Vec<(ProjectId, Vec<PrincipalId>)> {
    let revocations = Arc::clone(&state.revocations);
    let results = state
        .blocking(move |store| {
            let projects = store.list_projects()?;
            if projects.is_empty() {
                return Ok(Vec::new());
            }
            let sweeper = store.ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Agent,
                handle: "bot/sweeper".into(),
                display_name: "Lease Sweeper".into(),
                owner_principal_id: None,
                color: None,
            })?;
            let actor = ActorContext {
                actor_principal_id: sweeper.id,
                owner_principal_id: None,
                credential_id: None,
            };

            let mut out: Vec<(ProjectId, Vec<PrincipalId>, Vec<String>)> = Vec::new();
            for proj in projects {
                let Ok(agents) = store.list_project_agents(&proj.id, true) else {
                    continue;
                };
                let tel_map: HashMap<PrincipalId, _> = store
                    .list_telemetry(&proj.id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|t| (t.principal_id.clone(), t))
                    .collect();
                let lease_holders: HashSet<PrincipalId> = store
                    .list_active_leases(&proj.id, now_ms)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|l| l.holder_principal_id)
                    .collect();

                let mut reaped_pids = Vec::new();
                let mut revoked_creds = Vec::new();
                for ag in agents {
                    if ag.is_coordinator
                        || lease_holders.contains(&ag.principal_id)
                        || revocations.has_active_stream(&ag.principal_id, Some(&proj.id))
                    {
                        continue;
                    }
                    let stale_offline = match tel_map.get(&ag.principal_id) {
                        Some(t) => {
                            t.presence_state == PresenceState::Offline
                                && now_ms.saturating_sub(t.updated_at_ms) >= max_offline_ms
                        }
                        None => now_ms.saturating_sub(ag.joined_at_ms) >= max_offline_ms,
                    };
                    if stale_offline
                        && store
                            .leave_project_agent(&actor, &proj.id, &ag.principal_id)
                            .is_ok()
                    {
                        if let Ok(cids) = store.revoke_project_agent_credentials(
                            &proj.id,
                            &ag.principal_id,
                            &actor.actor_principal_id,
                            now_ms,
                        ) {
                            revoked_creds.extend(cids);
                        }
                        reaped_pids.push(ag.principal_id);
                    }
                }
                if !reaped_pids.is_empty() {
                    tracing::info!(
                        project_id = %proj.id.0,
                        reaped_count = reaped_pids.len(),
                        "reaped stale offline ghost agents"
                    );
                    out.push((proj.id, reaped_pids, revoked_creds));
                }
            }
            Ok(out)
        })
        .await
        .unwrap_or_default();

    let mut summary = Vec::with_capacity(results.len());
    for (pid, pids, cids) in results {
        for cid in cids {
            state.revocations.revoke_credential(&cid);
        }
        summary.push((pid, pids));
    }
    summary
}

/// Reap all expired task leases across every project as of `now_ms`.
pub async fn run_lease_sweep_at(state: &AppState, now_ms: i64) -> Vec<(ProjectId, Vec<TaskId>)> {
    state
        .blocking(move |store| {
            let projects = store.list_projects()?;
            if projects.is_empty() {
                return Ok(Vec::new());
            }
            let sweeper = store.ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Agent,
                handle: "bot/sweeper".into(),
                display_name: "Lease Sweeper".into(),
                owner_principal_id: None,
                color: None,
            })?;
            let actor = ActorContext {
                actor_principal_id: sweeper.id,
                owner_principal_id: None,
                credential_id: None,
            };

            let mut results = Vec::new();
            for proj in projects {
                if let Ok(reaped) = store.reap_expired_leases(&actor, &proj.id, now_ms)
                    && !reaped.is_empty()
                {
                    tracing::warn!(
                        project_id = %proj.id.0,
                        reaped_count = reaped.len(),
                        "reaped expired task leases"
                    );
                    results.push((proj.id, reaped));
                }
            }
            Ok(results)
        })
        .await
        .unwrap_or_default()
}

/// Reap all expired task leases across every project once using the current clock.
pub async fn run_lease_sweep_once(state: &AppState) -> Vec<(ProjectId, Vec<TaskId>)> {
    run_lease_sweep_at(state, clock::now_ms()).await
}

/// Evaluate Coordinator Patrol for a single project at `now_ms` with explicit thresholds,
/// delivering a `patrol_digest` inbox item to the active coordinator when anomalies exist.
pub async fn run_patrol_for_project_at(
    state: &AppState,
    project_id: &ProjectId,
    now_ms: i64,
    thresholds: PatrolThresholds,
) -> ApiResult<Option<PatrolDigest>> {
    let pid = project_id.clone();

    let (maybe_digest, maybe_notify): (Option<PatrolDigest>, Option<(PrincipalId, String)>) = state
        .blocking(move |store| {
            let project = store.get_project(&pid)?;
            if project.paused {
                return Ok((None, None));
            }

            let current_seq = store.latest_seq(&pid)?;
            let (last_patrol_seq, _last_patrol_at) = store.get_project_patrol_state(&pid)?;
            let tasks = store.list_tasks(&pid, &TaskFilter::default())?;
            // Pass 0 so both already-expired (unreaped) and near-expiry leases are visible to patrol.
            let leases = store.list_active_leases(&pid, 0)?;
            let agents = store.list_project_agents(&pid, true)?;
            let telemetry = store.list_telemetry(&pid)?;
            let open_questions = store.list_questions(&pid, Some(QuestionState::Open))?;

            let Some(digest) = evaluate_patrol(
                &project,
                current_seq,
                last_patrol_seq,
                &tasks,
                &leases,
                &agents,
                &telemetry,
                &open_questions,
                now_ms,
                &thresholds,
            ) else {
                // Zero-token quiet skip: write ZERO inbox items and ZERO events.
                return Ok((None, None));
            };

            store.record_project_patrol(&pid, current_seq, now_ms)?;

            let notify = if let Some(coord) = store.get_project_coordinator(&pid)? {
                let has_high = digest.findings.iter().any(|f| f.severity == "high");
                let tier = if has_high {
                    InboxTier::ReadyFyi
                } else {
                    InboxTier::Background
                };
                let payload = serde_json::to_value(&digest).unwrap_or_default();
                let dedupe_key = format!("patrol:{}:{}", pid.0, current_seq);
                if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                    project_id: pid.clone(),
                    recipient_principal_id: coord.principal_id.clone(),
                    tier,
                    kind: "patrol_digest".into(),
                    entity_kind: None,
                    entity_id: None,
                    thread_id: None,
                    message_id: None,
                    payload,
                    dedupe_key: Some(dedupe_key),
                })? {
                    Some((coord.principal_id, item.id))
                } else {
                    None
                }
            } else {
                None
            };

            Ok((Some(digest), notify))
        })
        .await?;

    if let Some(ref digest) = maybe_digest {
        tracing::info!(
            project_id = %project_id.0,
            findings = digest.findings.len(),
            "patrol digest emitted"
        );
    }

    if let Some((coord_id, item_id)) = maybe_notify {
        state.inbox_notifier.notify(&coord_id, item_id);
    }

    Ok(maybe_digest)
}

/// Evaluate Coordinator Patrol for a single project with explicit thresholds using the current clock.
pub async fn run_patrol_for_project_with_thresholds(
    state: &AppState,
    project_id: &ProjectId,
    thresholds: PatrolThresholds,
) -> ApiResult<Option<PatrolDigest>> {
    run_patrol_for_project_at(state, project_id, clock::now_ms(), thresholds).await
}

/// Evaluate Coordinator Patrol for a single project using [`PatrolThresholds::default`].
pub async fn run_patrol_for_project(
    state: &AppState,
    project_id: &ProjectId,
) -> ApiResult<Option<PatrolDigest>> {
    run_patrol_for_project_with_thresholds(state, project_id, PatrolThresholds::default()).await
}

/// Run Coordinator Patrol once across all non-paused projects.
pub async fn run_patrol_sweep_once(state: &AppState) -> Vec<PatrolDigest> {
    let projects = state
        .blocking(|store| Ok(store.list_projects()?))
        .await
        .unwrap_or_default();

    let mut digests = Vec::new();
    for proj in projects {
        if proj.paused {
            continue;
        }
        if let Ok(Some(digest)) = run_patrol_for_project(state, &proj.id).await {
            digests.push(digest);
        }
    }
    digests
}

/// Spawn the background 15s lease expiry sweeper and scheduled Coordinator Patrol loop.
pub fn spawn_background_workers(state: AppState) -> tokio::task::JoinHandle<()> {
    let patrol_secs = state.config.patrol_sweep_secs.max(5);
    tokio::spawn(async move {
        let mut lease_interval = tokio::time::interval(Duration::from_secs(15));
        lease_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut patrol_interval = tokio::time::interval(Duration::from_secs(patrol_secs));
        patrol_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        // Consume the immediate startup ticks so workers run on cadence.
        lease_interval.tick().await;
        patrol_interval.tick().await;

        loop {
            tokio::select! {
                _ = lease_interval.tick() => {
                    let _ = run_lease_sweep_once(&state).await;
                }
                _ = patrol_interval.tick() => {
                    let _ = run_patrol_sweep_once(&state).await;
                    let _ = reap_stale_offline_agents_at(
                        &state,
                        clock::now_ms(),
                        DEFAULT_GHOST_AGENT_OFFLINE_MS,
                    )
                    .await;
                }
            }
        }
    })
}
