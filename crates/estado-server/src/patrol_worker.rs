//! Background 15s lease expiry sweeper & 30s scheduled Coordinator Patrol worker (Phase 2.6 & 2.8).

use crate::error::ApiResult;
use crate::state::AppState;
use estado_core::clock;
use estado_core::domain::{ActorContext, PrincipalKind, QuestionState};
use estado_core::identity::InboxTier;
use estado_core::ids::{PrincipalId, ProjectId, TaskId};
use estado_core::patrol::{PatrolDigest, PatrolThresholds, evaluate_patrol};
use estado_core::storage::{EnqueueInboxInput, EnsurePrincipalInput, TaskFilter};
use std::time::Duration;
use tokio::time::MissedTickBehavior;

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
                }
            }
        }
    })
}
