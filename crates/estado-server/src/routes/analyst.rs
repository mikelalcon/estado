//! Optional Analyst Role & Performance Insights HTTP routes (Phase 4c / 82).

use crate::analyst_store::{AnalystStore, SaveReportInput};
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::tokens::mint_agent_token;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use estado_core::analyst::{
    ANALYST_DEFAULT_SCOPES, AnalystTriggerReason, DraftRecommendation, PerformanceReport,
    RecommendationKind, generate_deterministic_recommendations, render_deterministic_summary_md,
    should_trigger_analyst,
};
use estado_core::clock;
use estado_core::domain::PrincipalKind;
use estado_core::identity::{
    AgentRoleProfile, CredentialKind, DeliveryMode, InboxTier, PoolMode, format_byoa_handle,
};
use estado_core::ids::{PrincipalId, ProjectId};
use estado_core::rbac::{Action, sanitize_agent_scopes};
use estado_core::storage::{
    CreateCredentialInput, EnqueueInboxInput, EnsurePrincipalInput, UpsertProjectAgentInput,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/projects/{project_id}/analyst/join", post(join_analyst))
        .route("/v1/projects/{project_id}/analyst/run", post(run_analyst))
        .route("/v1/projects/{project_id}/insights", get(list_insights))
        .route(
            "/v1/projects/{project_id}/insights/{report_id}",
            get(get_insight_report),
        )
        .route(
            "/v1/projects/{project_id}/insights/recommendations/{rec_id}/promote",
            post(promote_recommendation),
        )
        .route(
            "/v1/projects/{project_id}/insights/recommendations/{rec_id}/dismiss",
            post(dismiss_recommendation),
        )
}

// ---------------------------------------------------------------------------
// 1. Join Optional `analyst` Agent (82.1)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct JoinAnalystReq {
    slug: Option<String>,
    principal_id: Option<String>,
    display_name: Option<String>,
    tool: Option<String>,
    delivery_mode: Option<DeliveryMode>,
    session_id: Option<String>,
    ttl_secs: Option<i64>,
}

async fn join_analyst(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<JoinAnalystReq>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if !auth.is_human() {
        return Err(ApiError::Forbidden(
            "only human principals may join an analyst agent".into(),
        ));
    }

    let pid = ProjectId(project_id);
    let owner_id = auth.principal.id.clone();
    let actor = auth.actor_context();
    let minted = mint_agent_token();
    let now_ms = clock::now_ms();

    let body = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::JoinOwnByoaAgent)?;
            let _ = store.get_project(&pid)?;

            // Resolve or ensure the target principal (supporting either `slug` or existing `principal_id`).
            let principal = if let Some(raw_pid) = req
                .principal_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let target_pid = PrincipalId(raw_pid.to_string());
                let existing = store.get_principal(&target_pid)?;
                if existing.kind != PrincipalKind::Agent {
                    return Err(ApiError::BadRequest(
                        "analyst target principal must be an agent".into(),
                    ));
                }
                existing
            } else {
                let slug = req
                    .slug
                    .as_deref()
                    .ok_or_else(|| ApiError::BadRequest("slug or principal_id is required".into()))?;
                let canonical_handle = format_byoa_handle(&auth.principal.handle, slug)?;

                // Check coordinator mutual-exclusion BEFORE mutating anything.
                if let Some(existing) = store.get_principal_by_handle(&canonical_handle)? {
                    check_not_coordinator(store.as_ref(), &pid, &existing.id)?;
                    existing
                } else {
                    let display_name = req
                        .display_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| canonical_handle.clone());
                    store.ensure_principal(EnsurePrincipalInput {
                        kind: PrincipalKind::Agent,
                        handle: canonical_handle,
                        display_name,
                        owner_principal_id: Some(owner_id.clone()),
                        color: None,
                    })?
                }
            };

            // Coordinator Mutual-Exclusion Guard (82.1): coordinator cannot also be analyst.
            check_not_coordinator(store.as_ref(), &pid, &principal.id)?;

            let agent = store.upsert_project_agent(
                &actor,
                UpsertProjectAgentInput {
                    project_id: pid.clone(),
                    principal_id: principal.id.clone(),
                    owner_principal_id: Some(owner_id.clone()),
                    tool: req.tool,
                    role_profile: AgentRoleProfile::Analyst,
                    pool_mode: PoolMode::Manual,
                    max_concurrent_tasks: 1,
                    min_quota_pct: None,
                    capabilities: vec!["analyst".into()],
                    delivery_mode: req.delivery_mode.unwrap_or(DeliveryMode::Push),
                    session_id: req.session_id.clone(),
                    worktree_path: None,
                },
            )?;

            // Strictly read-only + insights scopes (never `agent:work` or forbidden scopes).
            let raw_scopes: Vec<String> = ANALYST_DEFAULT_SCOPES
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            let scopes = sanitize_agent_scopes(&raw_scopes);
            let ttl_secs = req.ttl_secs.unwrap_or(14 * 86_400).clamp(60, 180 * 86_400);

            let cred = store.create_credential(CreateCredentialInput {
                principal_id: principal.id.clone(),
                owner_principal_id: Some(owner_id),
                kind: CredentialKind::AgentSession,
                token_prefix: minted.prefix,
                token_hash: minted.hash,
                name: format!("analyst_session:{}", principal.handle),
                scopes,
                project_id: Some(pid),
                session_id: req.session_id,
                parent_session_id: None,
                parent_credential_id: None,
                policy_json: None,
                sliding_ttl_secs: ttl_secs,
                idle_expires_at_ms: now_ms + ttl_secs * 1_000,
                absolute_expires_at_ms: now_ms + ttl_secs * 1_000,
            })?;

            Ok(json!({
                "agent": agent,
                "principal": principal,
                "credential": cred,
                "token": minted.raw,
            }))
        })
        .await?;

    Ok((StatusCode::CREATED, Json(body)))
}

fn check_not_coordinator(
    store: &dyn estado_core::storage::Storage,
    project_id: &ProjectId,
    principal_id: &PrincipalId,
) -> ApiResult<()> {
    if let Some(coord) = store.get_project_coordinator(project_id)?
        && coord.principal_id == *principal_id
    {
        return Err(ApiError::Conflict(
            "coordinator principal cannot simultaneously hold the analyst role".into(),
        ));
    }
    if let Some(pa) = store.get_project_agent(project_id, principal_id)?
        && pa.active
        && (pa.is_coordinator || pa.role_profile == AgentRoleProfile::Coordinator)
    {
        return Err(ApiError::Conflict(
            "coordinator principal cannot simultaneously hold the analyst role".into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Run Analyst Review (0-Token Quiet-Skip + Milestone-Close Hook) (82.2, 82.4)
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct RunAnalystReq {
    trigger: Option<String>,
    milestone_id: Option<String>,
    window_start_ms: Option<i64>,
    window_end_ms: Option<i64>,
    summary_md: Option<String>,
    #[serde(default)]
    extra_recommendations: Vec<DraftRecommendation>,
}

async fn run_analyst(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    body: Option<Json<RunAnalystReq>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let pid = ProjectId(project_id);
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let now_ms = clock::now_ms();

    let trigger_reason = match req
        .trigger
        .as_deref()
        .unwrap_or("scheduled")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "scheduled" => AnalystTriggerReason::Scheduled,
        "milestone_closed" => {
            AnalystTriggerReason::MilestoneClosed(req.milestone_id.clone().unwrap_or_default())
        }
        "manual" => AnalystTriggerReason::Manual,
        other => {
            return Err(ApiError::BadRequest(format!(
                "invalid trigger {other:?}: expected scheduled, milestone_closed, or manual"
            )));
        }
    };

    let created_by = auth.principal.id.0.clone();
    let (status, payload, notify_targets): (StatusCode, Value, Vec<(PrincipalId, String)>) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::PublishInsights)?;
            let _ = store.get_project(&pid)?;

            let analyst_store = AnalystStore::from_storage(store.as_ref())?;
            let last_run = analyst_store.get_last_run(&pid.0)?;
            let last_seq = last_run.map(|(seq, _)| seq).unwrap_or(0);
            let (meaningful_events, latest_seq) =
                analyst_store.count_meaningful_events_since(&pid.0, last_seq)?;

            // 0-token quiet-skip: scheduled run with 0 meaningful events writes nothing.
            if !should_trigger_analyst(&trigger_reason, meaningful_events) {
                return Ok((
                    StatusCode::OK,
                    json!({
                        "skipped": true,
                        "reason": "no_meaningful_events",
                        "meaningful_events": meaningful_events,
                        "report": Value::Null,
                    }),
                    Vec::new(),
                ));
            }

            let window_end_ms = req.window_end_ms.unwrap_or(now_ms);
            let window_start_ms = req
                .window_start_ms
                .unwrap_or_else(|| last_run.map(|(_, ts)| ts).unwrap_or(0));

            let metrics = analyst_store.compute_metrics_snapshot(
                &pid.0,
                window_start_ms,
                window_end_ms,
                now_ms,
            )?;

            let mut drafts = generate_deterministic_recommendations(&metrics);
            drafts.extend(req.extra_recommendations);

            let summary_md = req
                .summary_md
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| render_deterministic_summary_md(&metrics, &drafts));

            let report = analyst_store.save_report(SaveReportInput {
                project_id: pid.0.clone(),
                trigger_kind: trigger_reason.as_trigger_kind(),
                window_start_ms,
                window_end_ms,
                last_event_seq: latest_seq,
                summary_md,
                metrics,
                recommendations: drafts,
                created_by,
                created_at_ms: now_ms,
            })?;

            // Enqueue quiet `ReadyFyi` `"insight.published"` inbox item to project humans.
            let mut notify_targets = Vec::new();
            let memberships = store.list_memberships(&pid)?;
            for m in memberships {
                if let Ok(p) = store.get_principal(&m.principal_id)
                    && p.kind == PrincipalKind::Human
                {
                    let dedupe = format!("insight.published:{}", report.id);
                    if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                        project_id: pid.clone(),
                        recipient_principal_id: p.id.clone(),
                        tier: InboxTier::ReadyFyi,
                        kind: "insight.published".into(),
                        entity_kind: None,
                        entity_id: None,
                        thread_id: None,
                        message_id: None,
                        payload: json!({
                            "report_id": report.id,
                            "trigger_kind": report.trigger_kind,
                            "recommendation_count": report.recommendations.len(),
                        }),
                        dedupe_key: Some(dedupe),
                    })? {
                        notify_targets.push((p.id, item.id));
                    }
                }
            }

            Ok((
                StatusCode::CREATED,
                json!({
                    "skipped": false,
                    "meaningful_events": meaningful_events,
                    "report": report,
                }),
                notify_targets,
            ))
        })
        .await?;

    for (recipient, item_id) in notify_targets {
        state.inbox_notifier.notify(&recipient, item_id);
    }

    Ok((status, Json(payload)))
}

// ---------------------------------------------------------------------------
// 3. Insights Read & 1-Click Recommendation Promotion / Dismissal (82.3, 82.5)
// ---------------------------------------------------------------------------

async fn list_insights(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let pid = ProjectId(project_id);
    let reports = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let _ = store.get_project(&pid)?;
            let analyst_store = AnalystStore::from_storage(store.as_ref())?;
            analyst_store.list_reports(&pid.0)
        })
        .await?;

    Ok(Json(json!({
        "count": reports.len(),
        "reports": reports,
    })))
}

async fn get_insight_report(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, report_id)): Path<(String, String)>,
) -> ApiResult<Json<PerformanceReport>> {
    let pid = ProjectId(project_id);
    let report = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let _ = store.get_project(&pid)?;
            let analyst_store = AnalystStore::from_storage(store.as_ref())?;
            analyst_store
                .get_report(&pid.0, &report_id)?
                .ok_or_else(|| ApiError::NotFound(format!("insight report {report_id} not found")))
        })
        .await?;

    Ok(Json(report))
}

async fn promote_recommendation(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, rec_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();

    let result = state
        .blocking(move |store| {
            let _ = store.get_project(&pid)?;
            let analyst_store = AnalystStore::from_storage(store.as_ref())?;
            let Some(rec) = analyst_store.get_recommendation(&pid.0, &rec_id)? else {
                return Err(ApiError::NotFound(format!(
                    "recommendation {rec_id} not found"
                )));
            };

            let is_project_admin = auth
                .authorize(store.as_ref(), Some(&pid), Action::ManageProjectMembers)
                .is_ok();

            if rec.kind == RecommendationKind::HarnessTweak {
                // Strictly require human `project_admin` for HarnessTweak promotions.
                auth.authorize(store.as_ref(), Some(&pid), Action::ManageProjectMembers)?;
            } else {
                auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            }

            analyst_store.promote_recommendation(
                store.as_ref(),
                &actor,
                is_project_admin,
                &pid.0,
                &rec_id,
            )
        })
        .await?;

    Ok(Json(json!({
        "recommendation": result.recommendation,
        "promoted_entity_kind": result.promoted_entity_kind,
        "promoted_entity_id": result.promoted_entity_id,
    })))
}

async fn dismiss_recommendation(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, rec_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let pid = ProjectId(project_id);
    let updated = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let _ = store.get_project(&pid)?;
            let analyst_store = AnalystStore::from_storage(store.as_ref())?;
            analyst_store.dismiss_recommendation(&pid.0, &rec_id)
        })
        .await?;

    Ok(Json(json!({
        "recommendation": updated,
    })))
}
