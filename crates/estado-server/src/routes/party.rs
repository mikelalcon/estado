//! BYOA Party, Hybrid Dispatch, Telemetry, Coordinator Handoff, and Patrol routes (Phase 2.5–2.8).

use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};
use crate::patrol_worker::run_patrol_for_project_with_thresholds;
use crate::state::AppState;
use crate::tokens::mint_agent_token;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use estado_core::clock;
use estado_core::dispatch::{
    DispatchCandidate, ScoredCandidate, compute_area_collision_penalty, is_eligible_for_pull,
    score_candidate, score_candidates,
};
use estado_core::domain::{PrincipalKind, Task, TaskLease, TaskStatus};
use estado_core::identity::{
    AgentRoleProfile, AgentTelemetry, CredentialKind, DeliveryMode, InboxTier, PoolMode,
    PresenceState, ProjectAgent, QuotaState, SpawnerPolicy, format_byoa_handle,
};
use estado_core::ids::{EpicId, PrincipalId, ProjectId, TaskId};
use estado_core::patrol::{PatrolDigest, PatrolThresholds};
use estado_core::rbac::{Action, sanitize_agent_scopes};
use estado_core::storage::{
    ClaimOutcome, ClaimRequest, CoordinatorTransferResult, CreateCredentialInput,
    EnqueueInboxInput, EnsurePrincipalInput, TaskFilter, TaskTransition, UpsertProjectAgentInput,
    UpsertTelemetryInput,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/projects/{project_id}/agents/join", post(join_agent))
        .route("/v1/projects/{project_id}/agents", get(list_agents))
        .route(
            "/v1/projects/{project_id}/agents/{principal_id}/pool",
            patch(update_agent_pool),
        )
        .route(
            "/v1/projects/{project_id}/agents/{principal_id}/role",
            patch(update_agent_role),
        )
        .route(
            "/v1/projects/{project_id}/agents/{principal_id}/leave",
            post(leave_agent),
        )
        .route(
            "/v1/projects/{project_id}/dispatch/recommend",
            post(recommend_dispatch),
        )
        .route("/v1/projects/{project_id}/tasks/next", post(pull_next_task))
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/claim",
            post(claim_task),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/lease/renew",
            post(renew_task_lease),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/handoff",
            post(handoff_task),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/release",
            post(release_task),
        )
        .route(
            "/v1/projects/{project_id}/agents/me/telemetry",
            put(upsert_my_telemetry),
        )
        .route("/v1/projects/{project_id}/telemetry", get(list_telemetry))
        .route(
            "/v1/projects/{project_id}/coordinator",
            get(get_coordinator).post(reassign_coordinator),
        )
        .route("/v1/projects/{project_id}/patrol/run", post(run_patrol_now))
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

// ---------------------------------------------------------------------------
// 1. BYOA Agent Join & Roster (76.5)
// ---------------------------------------------------------------------------

const AUTO_AGENT_ANIMALS: &[&str] = &[
    "owl", "fox", "hare", "newt", "lynx", "wolf", "hawk", "bear", "deer", "crow", "wren", "seal",
    "otter", "badger", "falcon", "marten", "osprey", "ferret", "heron", "finch",
];

fn sanitize_tool_prefix(raw: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(t) = raw {
        for ch in t.trim().chars() {
            let c = ch.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                out.push(c);
            } else if (c == '-' || c == '_') && !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() || !trimmed.as_bytes()[0].is_ascii_lowercase() {
        "agent".to_string()
    } else {
        let max_len = trimmed.len().min(16);
        trimmed[..max_len].trim_end_matches('-').to_string()
    }
}

const RECLAIM_OTHER_WORKTREE_MIN_OFFLINE_MS: i64 = 10 * 60 * 1_000;

fn deterministic_animal_offset(owner_handle: &str, prefix: &str, seed_scope: &str) -> usize {
    // Stable FNV-1a 64-bit hash so the same (owner, tool, worktree/project) always starts
    // at the same deterministic animal slot.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [
        owner_handle.trim().to_ascii_lowercase().as_str(),
        "\0",
        prefix,
        "\0",
        seed_scope.trim(),
    ] {
        for b in part.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    (h as usize) % AUTO_AGENT_ANIMALS.len()
}

fn extract_agent_slug(handle: &str) -> &str {
    handle.split_once('/').map(|(_, s)| s).unwrap_or(handle)
}

fn normalize_worktree_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/'))
}

#[allow(clippy::too_many_arguments)]
fn resolve_auto_agent_slug(
    store: &dyn estado_core::storage::Storage,
    revocations: &crate::revocation::RevocationRegistry,
    project_id: &ProjectId,
    owner_id: &PrincipalId,
    owner_handle: &str,
    tool: Option<&str>,
    role_profile: AgentRoleProfile,
    session_id: Option<&str>,
    worktree_path: Option<&str>,
    now_ms: i64,
) -> ApiResult<(String, Option<PrincipalId>)> {
    let prefix = sanitize_tool_prefix(tool);
    let prefix_dash = format!("{prefix}-");
    let norm_wt = normalize_worktree_opt(worktree_path);

    // 143.1: Exact `session_id` match for the same owner + project -> reuse exact handle.
    if let Some(sid) = session_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "default")
        && let Some(existing) = store.find_project_agent_by_session(project_id, owner_id, sid)?
    {
        let slug = extract_agent_slug(&existing.handle).to_string();
        let tool_matches = existing
            .tool
            .as_deref()
            .map(|t| sanitize_tool_prefix(Some(t)) == prefix)
            .unwrap_or_else(|| slug.starts_with(&prefix_dash));
        if tool_matches && !slug.is_empty() {
            return Ok((slug, Some(existing.principal_id)));
        }
    }

    let project_agents = store.list_project_agents(project_id, true)?;
    let telemetry_map: HashMap<PrincipalId, AgentTelemetry> = store
        .list_telemetry(project_id)?
        .into_iter()
        .map(|t| (t.principal_id.clone(), t))
        .collect();

    // 143.2: Reclaim an OFFLINE agent slot owned by the same owner + matching tool prefix
    // (preferring exact worktree_path match first so we never steal a briefly-offline agent
    // from another folder).
    let mut offline_candidates: Vec<(u8, i64, String, PrincipalId)> = Vec::new();
    for ag in &project_agents {
        if ag.owner_principal_id.as_ref() != Some(owner_id) {
            continue;
        }
        let slug = extract_agent_slug(&ag.handle);
        if !slug.starts_with(&prefix_dash) {
            continue;
        }
        if revocations.has_active_stream(&ag.principal_id, Some(project_id)) {
            continue;
        }
        let tel = telemetry_map.get(&ag.principal_id);
        let is_offline = match tel {
            None => true,
            Some(t) => t.presence_state == PresenceState::Offline,
        };
        if !is_offline {
            continue;
        }
        let offline_since = tel.map(|t| t.updated_at_ms).unwrap_or(ag.joined_at_ms);
        let ag_wt = normalize_worktree_opt(ag.worktree_path.as_deref());
        let same_wt = norm_wt.is_some() && ag_wt == norm_wt;
        let eligible_fallback = ag_wt.is_none()
            || norm_wt.is_none()
            || now_ms.saturating_sub(offline_since) >= RECLAIM_OTHER_WORKTREE_MIN_OFFLINE_MS;
        if !same_wt && !eligible_fallback {
            continue;
        }
        // Lower rank wins: exact worktree + same role (0), exact worktree (1),
        // fallback same role (2), fallback any role (3).
        let rank = match (same_wt, ag.role_profile == role_profile) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 3,
        };
        offline_candidates.push((
            rank,
            ag.joined_at_ms,
            slug.to_string(),
            ag.principal_id.clone(),
        ));
    }
    offline_candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    if let Some((_, _, slug, pid)) = offline_candidates.into_iter().next() {
        return Ok((slug, Some(pid)));
    }

    // 143.3: Allocate a fresh collision-free handle seeded deterministically by
    // hash(owner_handle, tool_prefix, worktree_path_or_project_id).
    let mut active_handles: HashSet<String> = project_agents
        .into_iter()
        .map(|a| a.handle.to_ascii_lowercase())
        .collect();
    for h in store.list_all_active_agent_handles()? {
        active_handles.insert(h.to_ascii_lowercase());
    }

    let seed_scope = norm_wt.unwrap_or(project_id.0.as_str());
    let start_idx = deterministic_animal_offset(owner_handle, &prefix, seed_scope);
    for offset in 0..AUTO_AGENT_ANIMALS.len() {
        let animal = AUTO_AGENT_ANIMALS[(start_idx + offset) % AUTO_AGENT_ANIMALS.len()];
        let slug = format!("{prefix}-{animal}");
        if let Ok(canonical) = format_byoa_handle(owner_handle, &slug)
            && !active_handles.contains(&canonical)
        {
            return Ok((slug, None));
        }
    }
    for n in 2..=999 {
        for offset in 0..AUTO_AGENT_ANIMALS.len() {
            let animal = AUTO_AGENT_ANIMALS[(start_idx + offset) % AUTO_AGENT_ANIMALS.len()];
            let slug = format!("{prefix}-{animal}-{n}");
            if let Ok(canonical) = format_byoa_handle(owner_handle, &slug)
                && !active_handles.contains(&canonical)
            {
                return Ok((slug, None));
            }
        }
    }
    Err(ApiError::Conflict(
        "unable to allocate a unique agent slug".into(),
    ))
}

#[derive(Deserialize)]
struct JoinAgentReq {
    #[serde(default)]
    slug: Option<String>,
    display_name: Option<String>,
    tool: Option<String>,
    role_profile: Option<AgentRoleProfile>,
    pool_mode: Option<PoolMode>,
    max_concurrent_tasks: Option<u32>,
    min_quota_pct: Option<u8>,
    #[serde(default)]
    capabilities: Vec<String>,
    delivery_mode: Option<DeliveryMode>,
    session_id: Option<String>,
    worktree_path: Option<String>,
    #[serde(default)]
    subagent_ro: bool,
    #[serde(default)]
    claim_coordinator: bool,
    parent_session_id: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    ttl_secs: Option<i64>,
}

async fn join_agent(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<JoinAgentReq>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let is_spawner = auth.credential.kind.is_spawner_token();
    if !auth.is_human() && !(auth.principal.kind == PrincipalKind::Human && is_spawner) {
        return Err(ApiError::Forbidden(
            "only human principals or machine enrollment tokens may join BYOA agents".into(),
        ));
    }
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let owner_id = auth.principal.id.clone();
    let owner_handle = auth.principal.handle.clone();
    let actor = auth.actor_context();
    let minted = mint_agent_token();
    let now_ms = clock::now_ms();

    let revocations = std::sync::Arc::clone(&state.revocations);
    let (body, superseded_creds) = state
        .blocking(move |store| {
            let required_action = if is_spawner {
                Action::EnrollAgent
            } else {
                Action::JoinOwnByoaAgent
            };
            auth.authorize(store.as_ref(), Some(&pid), required_action)?;
            // Ensure the target project exists.
            let _ = store.get_project(&pid)?;

            let role_profile = req.role_profile.unwrap_or(AgentRoleProfile::Worker);
            // Q56 locked default: OwnerPool.
            let pool_mode = req.pool_mode.unwrap_or(PoolMode::OwnerPool);

            let (parent_credential_id, spawner_max_ttl) = if is_spawner {
                let policy: SpawnerPolicy = auth
                    .credential
                    .policy_json
                    .as_ref()
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                if !req.subagent_ro {
                    if !policy.allowed_roles.contains(&role_profile) {
                        return Err(ApiError::Forbidden(format!(
                            "spawner policy does not allow role {}",
                            role_profile.as_str()
                        )));
                    }
                    if !policy.allowed_pools.contains(&pool_mode) {
                        return Err(ApiError::Forbidden(format!(
                            "spawner policy does not allow pool_mode {}",
                            pool_mode.as_str()
                        )));
                    }
                }
                let active_children =
                    store.count_active_child_credentials(&auth.credential.id, now_ms)?;
                if active_children >= policy.max_active_sessions {
                    return Err(ApiError::Forbidden(format!(
                        "spawner max_active_sessions limit reached ({}/{})",
                        active_children, policy.max_active_sessions
                    )));
                }
                (
                    Some(auth.credential.id.clone()),
                    Some(policy.max_session_ttl_secs.clamp(60, 180 * 86_400)),
                )
            } else {
                (None, None)
            };

            let (slug, reclaimed_pid) =
                match req.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(s) => (s.to_string(), None),
                    None if req.subagent_ro => {
                        let (s, _) = resolve_auto_agent_slug(
                            store.as_ref(),
                            &revocations,
                            &pid,
                            &owner_id,
                            &auth.principal.handle,
                            req.tool.as_deref(),
                            role_profile,
                            None,
                            req.worktree_path.as_deref(),
                            now_ms,
                        )?;
                        (s, None)
                    }
                    None => resolve_auto_agent_slug(
                        store.as_ref(),
                        &revocations,
                        &pid,
                        &owner_id,
                        &auth.principal.handle,
                        req.tool.as_deref(),
                        role_profile,
                        req.session_id.as_deref(),
                        req.worktree_path.as_deref(),
                        now_ms,
                    )?,
                };

            // Strictly enforce `@<owner_handle>/<slug>` namespace (rejects '/' or invalid slugs).
            let canonical_handle = format_byoa_handle(&auth.principal.handle, &slug)?;
            let display_name = req
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| canonical_handle.clone());

            let principal = store.ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Agent,
                handle: canonical_handle.clone(),
                display_name,
                owner_principal_id: Some(owner_id.clone()),
                color: None,
            })?;

            if req.subagent_ro {
                let max_ttl = spawner_max_ttl.unwrap_or(86_400).min(86_400);
                let ttl_secs = req
                    .ttl_secs
                    .unwrap_or(3_600.min(max_ttl))
                    .clamp(60, max_ttl);
                let cred = store.create_credential(CreateCredentialInput {
                    principal_id: principal.id.clone(),
                    owner_principal_id: Some(owner_id),
                    kind: CredentialKind::SubagentRo,
                    token_prefix: minted.prefix,
                    token_hash: minted.hash,
                    name: format!("subagent_ro:{canonical_handle}"),
                    scopes: vec!["project:read".into(), "agent:observe".into()],
                    project_id: Some(pid),
                    session_id: req.session_id,
                    parent_session_id: req.parent_session_id,
                    parent_credential_id,
                    policy_json: None,
                    sliding_ttl_secs: ttl_secs,
                    idle_expires_at_ms: now_ms + ttl_secs * 1_000,
                    absolute_expires_at_ms: now_ms + ttl_secs * 1_000,
                })?;

                return Ok((
                    json!({
                        "principal": principal,
                        "credential": cred,
                        "token": minted.raw,
                        "subagent_ro": true,
                    }),
                    Vec::new(),
                ));
            }

            // Revoke superseded credentials when reconnecting / reclaiming an existing agent slot
            // so stale tokens never accumulate.
            let superseded_creds = if let Some(ref old_pid) = reclaimed_pid {
                store.revoke_project_agent_credentials(
                    &pid,
                    old_pid,
                    &actor.actor_principal_id,
                    now_ms,
                )?
            } else {
                Vec::new()
            };

            let max_concurrent_tasks = req.max_concurrent_tasks.unwrap_or(1);
            let delivery_mode = req.delivery_mode.unwrap_or(DeliveryMode::Push);

            let mut agent = store.upsert_project_agent(
                &actor,
                UpsertProjectAgentInput {
                    project_id: pid.clone(),
                    principal_id: principal.id.clone(),
                    owner_principal_id: Some(owner_id.clone()),
                    tool: req.tool,
                    role_profile,
                    pool_mode,
                    max_concurrent_tasks,
                    min_quota_pct: req.min_quota_pct,
                    capabilities: req.capabilities,
                    delivery_mode,
                    session_id: req.session_id.clone(),
                    worktree_path: req.worktree_path,
                },
            )?;
            if req.claim_coordinator && role_profile == AgentRoleProfile::Coordinator {
                let _ = store.set_project_coordinator(&actor, &pid, &principal.id, None)?;
                if let Some(promoted) = store.get_project_agent(&pid, &principal.id)? {
                    agent = promoted;
                }
            }

            let raw_scopes = if req.scopes.is_empty() {
                match role_profile {
                    AgentRoleProfile::Analyst => vec![
                        "project:read".into(),
                        "agent:observe".into(),
                        "insight:write".into(),
                    ],
                    _ => vec!["project:read".into(), "agent:work".into()],
                }
            } else {
                req.scopes
            };
            let scopes = sanitize_agent_scopes(&raw_scopes);
            let ttl_secs = if let Some(max_ttl) = spawner_max_ttl {
                req.ttl_secs.unwrap_or(max_ttl).clamp(60, max_ttl)
            } else {
                req.ttl_secs.unwrap_or(14 * 86_400).clamp(60, 180 * 86_400)
            };

            let cred = store.create_credential(CreateCredentialInput {
                principal_id: principal.id.clone(),
                owner_principal_id: Some(owner_id),
                kind: CredentialKind::AgentSession,
                token_prefix: minted.prefix,
                token_hash: minted.hash,
                name: format!("agent_session:{canonical_handle}"),
                scopes,
                project_id: Some(pid.clone()),
                session_id: req.session_id,
                parent_session_id: req.parent_session_id,
                parent_credential_id,
                policy_json: None,
                sliding_ttl_secs: ttl_secs,
                idle_expires_at_ms: now_ms + ttl_secs * 1_000,
                absolute_expires_at_ms: now_ms + ttl_secs * 1_000,
            })?;

            // Immediately record initial online telemetry so newly joined agents appear online.
            let initial_presence = if delivery_mode == DeliveryMode::PullOnly {
                PresenceState::PullOnly
            } else {
                PresenceState::Listening
            };
            let _ = store.upsert_telemetry(UpsertTelemetryInput {
                principal_id: principal.id.clone(),
                project_id: pid,
                presence_state: initial_presence,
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
            })?;

            Ok((
                json!({
                    "agent": agent,
                    "principal": principal,
                    "credential": cred,
                    "token": minted.raw,
                    "subagent_ro": false,
                    "reclaimed": reclaimed_pid.is_some(),
                }),
                superseded_creds,
            ))
        })
        .await?;

    for cid in &superseded_creds {
        state.revocations.revoke_credential(cid);
    }

    let agent_handle = body
        .get("principal")
        .and_then(|p| p.get("handle"))
        .and_then(|h| h.as_str())
        .unwrap_or("unknown");
    let role_str = body
        .get("agent")
        .and_then(|a| a.get("role_profile"))
        .and_then(|r| r.as_str())
        .unwrap_or("subagent_ro");
    let pool_str = body
        .get("agent")
        .and_then(|a| a.get("pool_mode"))
        .and_then(|p| p.as_str())
        .unwrap_or("-");
    let subagent_ro = body
        .get("subagent_ro")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    tracing::info!(
        project_id = %pid_log,
        actor = %format!("@{owner_handle}"),
        agent = %format!("@{agent_handle}"),
        role = role_str,
        pool = pool_str,
        subagent_ro,
        "agent joined project"
    );

    Ok((StatusCode::CREATED, Json(body)))
}

#[derive(Serialize)]
struct AgentRosterEntry {
    #[serde(flatten)]
    agent: ProjectAgent,
    telemetry: Option<AgentTelemetry>,
    active_lease_count: u32,
}

async fn list_agents(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<AgentRosterEntry>>> {
    let pid = ProjectId(project_id);
    let now_ms = clock::now_ms();
    let entries = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let agents = store.list_project_agents(&pid, true)?;
            let telemetry = store.list_telemetry(&pid)?;
            let leases = store.list_active_leases(&pid, now_ms)?;

            let tel_map: HashMap<PrincipalId, AgentTelemetry> = telemetry
                .into_iter()
                .map(|t| (t.principal_id.clone(), t))
                .collect();
            let mut lease_counts: HashMap<PrincipalId, u32> = HashMap::new();
            for l in leases {
                *lease_counts.entry(l.holder_principal_id).or_insert(0) += 1;
            }

            let out = agents
                .into_iter()
                .map(|agent| {
                    let tel = tel_map.get(&agent.principal_id).cloned();
                    let active_lease_count = *lease_counts.get(&agent.principal_id).unwrap_or(&0);
                    AgentRosterEntry {
                        agent,
                        telemetry: tel,
                        active_lease_count,
                    }
                })
                .collect();
            Ok(out)
        })
        .await?;

    Ok(Json(entries))
}

#[derive(Deserialize)]
struct UpdatePoolReq {
    pool_mode: PoolMode,
    max_concurrent_tasks: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    min_quota_pct: Option<Option<u8>>,
}

async fn update_agent_pool(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, principal_id)): Path<(String, String)>,
    Json(req): Json<UpdatePoolReq>,
) -> ApiResult<Json<ProjectAgent>> {
    let pid = ProjectId(project_id);
    let target = PrincipalId(principal_id);
    let actor = auth.actor_context();

    let updated = state
        .blocking(move |store| {
            let Some(existing) = store.get_project_agent(&pid, &target)? else {
                return Err(ApiError::NotFound(format!(
                    "project agent {} not found",
                    target.0
                )));
            };

            let is_admin = auth
                .authorize(store.as_ref(), Some(&pid), Action::ManageProjectMembers)
                .is_ok();
            let is_owner = existing.owner_principal_id.as_ref() == Some(&auth.principal.id)
                && auth
                    .authorize(store.as_ref(), Some(&pid), Action::JoinOwnByoaAgent)
                    .is_ok();

            if !is_admin && !is_owner {
                return Err(ApiError::Forbidden(
                    "only the agent's owner or a project_admin may update pool settings".into(),
                ));
            }

            let agent = store.set_project_agent_pool(
                &actor,
                &pid,
                &target,
                req.pool_mode,
                req.max_concurrent_tasks,
                req.min_quota_pct,
            )?;
            Ok(agent)
        })
        .await?;

    Ok(Json(updated))
}

#[derive(Deserialize)]
struct UpdateRoleReq {
    role_profile: AgentRoleProfile,
}

async fn update_agent_role(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, principal_id)): Path<(String, String)>,
    Json(req): Json<UpdateRoleReq>,
) -> ApiResult<Json<ProjectAgent>> {
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let target = PrincipalId(principal_id);
    let actor = auth.actor_context();
    let changed_by = auth.principal.handle.clone();
    let changed_by_log = changed_by.clone();

    let (updated, notify): (ProjectAgent, Option<(PrincipalId, String)>) = state
        .blocking(move |store| {
            let Some(existing) = store.get_project_agent(&pid, &target)? else {
                return Err(ApiError::NotFound(format!(
                    "project agent {} not found",
                    target.0
                )));
            };

            let is_admin = auth
                .authorize(store.as_ref(), Some(&pid), Action::ManageProjectMembers)
                .is_ok();
            let is_owner = existing.owner_principal_id.as_ref() == Some(&auth.principal.id)
                && auth
                    .authorize(store.as_ref(), Some(&pid), Action::JoinOwnByoaAgent)
                    .is_ok();

            if !is_admin && !is_owner {
                return Err(ApiError::Forbidden(
                    "only the agent's owner or a project_admin may update an agent's role".into(),
                ));
            }

            let old_role = existing.role_profile;
            let agent = store.set_project_agent_role(&actor, &pid, &target, req.role_profile)?;
            let mut notify = None;
            if old_role != agent.role_profile
                && let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                    project_id: pid.clone(),
                    recipient_principal_id: target.clone(),
                    tier: InboxTier::ReadyFyi,
                    kind: "agent.role_changed".into(),
                    entity_kind: None,
                    entity_id: None,
                    thread_id: None,
                    message_id: None,
                    payload: json!({
                        "project_id": pid.0,
                        "agent_principal_id": target.0,
                        "agent_handle": agent.handle,
                        "old_role": old_role.as_str(),
                        "new_role": agent.role_profile.as_str(),
                        "is_coordinator": agent.is_coordinator,
                        "changed_by": changed_by,
                    }),
                    dedupe_key: None,
                })?
            {
                notify = Some((target.clone(), item.id));
            }
            Ok((agent, notify))
        })
        .await?;

    if let Some((recipient, item_id)) = notify {
        state.inbox_notifier.notify(&recipient, item_id);
    }

    tracing::info!(
        project_id = %pid_log,
        actor = %format!("@{changed_by_log}"),
        agent = %format!("@{}", updated.handle),
        role = updated.role_profile.as_str(),
        is_coordinator = updated.is_coordinator,
        "agent role updated"
    );

    Ok(Json(updated))
}

async fn leave_agent(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, principal_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let pid = ProjectId(project_id);
    let target = PrincipalId(principal_id);
    let actor = auth.actor_context();
    let pid_c = pid.clone();
    let target_c = target.clone();
    let now_ms = clock::now_ms();

    let revoked_cred_ids = state
        .blocking(move |store| {
            let Some(existing) = store.get_project_agent(&pid_c, &target_c)? else {
                return Err(ApiError::NotFound(format!(
                    "project agent {} not found",
                    target_c.0
                )));
            };

            let is_self = auth.principal.id == target_c
                && auth.credential.kind != CredentialKind::SubagentRo
                && auth
                    .authorize(store.as_ref(), Some(&pid_c), Action::ReadProject)
                    .is_ok();
            let is_owner = existing.owner_principal_id.as_ref() == Some(&auth.principal.id)
                && auth
                    .authorize(store.as_ref(), Some(&pid_c), Action::JoinOwnByoaAgent)
                    .is_ok();
            let is_admin = auth
                .authorize(store.as_ref(), Some(&pid_c), Action::ManageProjectMembers)
                .is_ok();

            if !is_self && !is_owner && !is_admin {
                return Err(ApiError::Forbidden(
                    "only the agent, its owner, or a project_admin may remove an agent".into(),
                ));
            }

            store.leave_project_agent(&actor, &pid_c, &target_c)?;
            let revoked = store.revoke_project_agent_credentials(
                &pid_c,
                &target_c,
                &actor.actor_principal_id,
                now_ms,
            )?;
            Ok(revoked)
        })
        .await?;

    let mut closed_streams = 0usize;
    for cid in &revoked_cred_ids {
        closed_streams += state.revocations.revoke_credential(cid);
    }
    closed_streams += state.revocations.revoke_project_principal(&pid, &target);
    tracing::info!(
        project_id = %pid.0,
        agent_principal_id = %target.0,
        closed_streams,
        revoked_credentials = revoked_cred_ids.len(),
        "agent left project"
    );
    Ok(Json(json!({
        "left": true,
        "closed_streams": closed_streams,
        "revoked_credentials": revoked_cred_ids.len(),
    })))
}

// ---------------------------------------------------------------------------
// 2. Hybrid Dispatch & Atomic Leases (76.6)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RecommendDispatchReq {
    task_id: String,
}

#[derive(Serialize)]
struct RecommendDispatchResp {
    task_id: TaskId,
    candidates: Vec<ScoredCandidate>,
    ineligible_count: usize,
}

async fn recommend_dispatch(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<RecommendDispatchReq>,
) -> ApiResult<Json<RecommendDispatchResp>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(req.task_id);
    let now_ms = clock::now_ms();

    let resp = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::DispatchTasks)?;
            let task = store.get_task(&tid)?;
            if task.project_id != pid {
                return Err(ApiError::NotFound(format!(
                    "task {} not found in project {}",
                    tid.0, pid.0
                )));
            }

            let agents = store.list_project_agents(&pid, true)?;
            let telemetry = store.list_telemetry(&pid)?;
            let leases = store.list_active_leases(&pid, now_ms)?;
            let all_tasks = store.list_tasks(&pid, &TaskFilter::default())?;

            let tel_map: HashMap<PrincipalId, AgentTelemetry> = telemetry
                .into_iter()
                .map(|t| (t.principal_id.clone(), t))
                .collect();
            let mut task_epics: HashMap<TaskId, EpicId> = HashMap::new();
            let mut task_area_tags: HashMap<TaskId, Vec<String>> = HashMap::new();
            for t in all_tasks {
                if let Some(e) = t.epic_id {
                    task_epics.insert(t.id.clone(), e);
                }
                if !t.area_tags.is_empty() {
                    task_area_tags.insert(t.id, t.area_tags);
                }
            }

            let mut lease_counts: HashMap<PrincipalId, u32> = HashMap::new();
            let mut active_epics_by_holder: HashMap<PrincipalId, HashSet<EpicId>> = HashMap::new();
            let mut active_areas_by_holder: HashMap<PrincipalId, Vec<String>> = HashMap::new();
            for l in leases {
                *lease_counts
                    .entry(l.holder_principal_id.clone())
                    .or_insert(0) += 1;
                if let Some(eid) = task_epics.get(&l.task_id) {
                    active_epics_by_holder
                        .entry(l.holder_principal_id.clone())
                        .or_default()
                        .insert(eid.clone());
                }
                if let Some(tags) = task_area_tags.get(&l.task_id) {
                    active_areas_by_holder
                        .entry(l.holder_principal_id)
                        .or_default()
                        .extend(tags.iter().cloned());
                }
            }

            let total = agents.len();
            let candidates: Vec<DispatchCandidate> = agents
                .into_iter()
                .map(|agent| {
                    let active_lease_count = *lease_counts.get(&agent.principal_id).unwrap_or(&0);
                    let same_epic_bonus = task.epic_id.as_ref().is_some_and(|eid| {
                        active_epics_by_holder
                            .get(&agent.principal_id)
                            .is_some_and(|set| set.contains(eid))
                    });
                    let mut peer_active_area_tags: Vec<String> = Vec::new();
                    let mut seen_peer_tags: HashSet<String> = HashSet::new();
                    for (holder_id, tags) in &active_areas_by_holder {
                        if holder_id != &agent.principal_id {
                            for tag in tags {
                                if seen_peer_tags.insert(tag.clone()) {
                                    peer_active_area_tags.push(tag.clone());
                                }
                            }
                        }
                    }
                    let tel = tel_map.get(&agent.principal_id).cloned();
                    DispatchCandidate {
                        agent,
                        telemetry: tel,
                        active_lease_count,
                        same_epic_bonus,
                        peer_active_area_tags,
                    }
                })
                .collect();

            let scored = score_candidates(&task, &candidates, now_ms);
            let ineligible_count = total.saturating_sub(scored.len());
            Ok(RecommendDispatchResp {
                task_id: tid,
                candidates: scored,
                ineligible_count,
            })
        })
        .await?;

    Ok(Json(resp))
}

#[derive(Default, Deserialize)]
struct NextTaskReq {
    lease_ttl_secs: Option<i64>,
    branch: Option<String>,
    worktree_path: Option<String>,
}

async fn pull_next_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    body: Option<Json<NextTaskReq>>,
) -> ApiResult<Json<Value>> {
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let now_ms = clock::now_ms();
    let ttl_secs = req.lease_ttl_secs.unwrap_or(180);

    let res = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ClaimCodingTask)?;

            let all_tasks = store.list_tasks(&pid, &TaskFilter::default())?;
            let deps = store.list_dependencies(&pid)?;
            let active_leases = store.list_active_leases(&pid, now_ms)?;

            let leased_tasks: HashSet<TaskId> =
                active_leases.iter().map(|l| l.task_id.clone()).collect();
            let done_tasks: HashSet<TaskId> = all_tasks
                .iter()
                .filter(|t| t.deleted_at_ms.is_none() && t.status == TaskStatus::Done)
                .map(|t| t.id.clone())
                .collect();
            let active_task_ids: HashSet<TaskId> = all_tasks
                .iter()
                .filter(|t| t.deleted_at_ms.is_none())
                .map(|t| t.id.clone())
                .collect();

            // Map each task to its unmet dependencies.
            let mut unmet_deps: HashSet<TaskId> = HashSet::new();
            for d in &deps {
                if active_task_ids.contains(&d.depends_on_task_id)
                    && !done_tasks.contains(&d.depends_on_task_id)
                {
                    unmet_deps.insert(d.task_id.clone());
                }
            }

            let (agent_cand_base, max_concurrent) = if auth.principal.kind == PrincipalKind::Agent {
                let Some(agent) = store.get_project_agent(&pid, &auth.principal.id)? else {
                    return Err(ApiError::Forbidden(
                        "agent is not registered in this project".into(),
                    ));
                };
                if !agent.active {
                    return Err(ApiError::Forbidden(
                        "agent is not active in this project".into(),
                    ));
                }
                let telemetry = store
                    .list_telemetry(&pid)?
                    .into_iter()
                    .find(|t| t.principal_id == auth.principal.id);
                let active_lease_count = active_leases
                    .iter()
                    .filter(|l| l.holder_principal_id == auth.principal.id)
                    .count() as u32;
                let max_c = Some(agent.max_concurrent_tasks);
                (Some((agent, telemetry, active_lease_count)), max_c)
            } else {
                (None, None)
            };

            let task_epics: HashMap<TaskId, EpicId> = all_tasks
                .iter()
                .filter_map(|t| t.epic_id.as_ref().map(|e| (t.id.clone(), e.clone())))
                .collect();
            let task_area_tags: HashMap<TaskId, Vec<String>> = all_tasks
                .iter()
                .filter(|t| !t.area_tags.is_empty())
                .map(|t| (t.id.clone(), t.area_tags.clone()))
                .collect();
            let holder_epics: HashSet<EpicId> = active_leases
                .iter()
                .filter(|l| l.holder_principal_id == auth.principal.id)
                .filter_map(|l| task_epics.get(&l.task_id).cloned())
                .collect();
            let mut peer_active_area_tags: Vec<String> = Vec::new();
            let mut seen_peer_tags: HashSet<String> = HashSet::new();
            for lease in &active_leases {
                if lease.holder_principal_id != auth.principal.id
                    && let Some(tags) = task_area_tags.get(&lease.task_id)
                {
                    for tag in tags {
                        if seen_peer_tags.insert(tag.clone()) {
                            peer_active_area_tags.push(tag.clone());
                        }
                    }
                }
            }

            let mut eligible: Vec<(Task, i32)> = Vec::new();
            let mut last_reject_reason: Option<&'static str> = None;

            for task in &all_tasks {
                if task.deleted_at_ms.is_some()
                    || task.status != TaskStatus::Defined
                    || leased_tasks.contains(&task.id)
                    || unmet_deps.contains(&task.id)
                {
                    continue;
                }

                if let Some((agent, tel, active_lease_count)) = &agent_cand_base {
                    let cand = DispatchCandidate {
                        agent: agent.clone(),
                        telemetry: tel.clone(),
                        active_lease_count: *active_lease_count,
                        same_epic_bonus: task
                            .epic_id
                            .as_ref()
                            .is_some_and(|e| holder_epics.contains(e)),
                        peer_active_area_tags: peer_active_area_tags.clone(),
                    };
                    match is_eligible_for_pull(task, &cand, now_ms) {
                        Ok(()) => {
                            let s = score_candidate(task, &cand).score;
                            eligible.push((task.clone(), s));
                        }
                        Err(reason) => {
                            last_reject_reason = Some(reason);
                        }
                    }
                } else {
                    // Human pull: allow unassigned or assigned to self.
                    if task.assignee_principal_id.is_none()
                        || task.assignee_principal_id.as_ref() == Some(&auth.principal.id)
                    {
                        let bonus =
                            if task.assignee_principal_id.as_ref() == Some(&auth.principal.id) {
                                40
                            } else {
                                0
                            };
                        let (collision_delta, _) =
                            compute_area_collision_penalty(&task.area_tags, &peer_active_area_tags);
                        eligible.push((task.clone(), bonus + collision_delta));
                    }
                }
            }

            // Sort by priority ASC (P0 first), then score DESC, then task_num/sub_num ASC.
            eligible.sort_by(|(ta, sa), (tb, sb)| {
                ta.priority
                    .cmp(&tb.priority)
                    .then_with(|| sb.cmp(sa))
                    .then_with(|| ta.task_num.cmp(&tb.task_num))
                    .then_with(|| ta.sub_num.cmp(&tb.sub_num))
            });

            for (task, _score) in eligible {
                let outcome = store.claim_task(
                    &actor,
                    ClaimRequest {
                        project_id: pid.clone(),
                        task_id: task.id.clone(),
                        lease_ttl_secs: ttl_secs,
                        max_concurrent,
                        branch: req.branch.clone(),
                        worktree_path: req.worktree_path.clone(),
                        force: false,
                    },
                )?;
                match outcome {
                    ClaimOutcome::Claimed { task, lease } => {
                        tracing::info!(
                            project_id = %pid_log,
                            task_id = %task.id.0,
                            code = %task.code,
                            actor = %format!("@{actor_handle}"),
                            "task claimed via pull"
                        );
                        return Ok(json!({
                            "claimed": true,
                            "task": task,
                            "lease": lease,
                        }));
                    }
                    ClaimOutcome::ConcurrencyLimit { active, max } => {
                        tracing::debug!(
                            project_id = %pid_log,
                            actor = %format!("@{actor_handle}"),
                            active,
                            max,
                            "pull_next_task hit concurrency limit"
                        );
                        return Ok(json!({
                            "claimed": false,
                            "reason": format!("concurrency_limit ({active}/{max})"),
                        }));
                    }
                    ClaimOutcome::AlreadyClaimed { .. }
                    | ClaimOutcome::DependenciesUnmet { .. } => {
                        // Try next candidate in case of concurrent claim race.
                        continue;
                    }
                }
            }

            let reason = last_reject_reason.unwrap_or("no_eligible_tasks");
            tracing::debug!(
                project_id = %pid_log,
                actor = %format!("@{actor_handle}"),
                reason,
                "pull_next_task found no eligible task"
            );
            Ok(json!({
                "claimed": false,
                "reason": reason,
            }))
        })
        .await?;

    Ok(Json(res))
}

#[derive(Default, Deserialize)]
struct ClaimTaskReq {
    lease_ttl_secs: Option<i64>,
    branch: Option<String>,
    worktree_path: Option<String>,
    #[serde(default)]
    force: bool,
}

async fn claim_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
    body: Option<Json<ClaimTaskReq>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let tid = TaskId(task_id);
    let tid_log = tid.0.clone();
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let force = req.force;
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();

    let (status, payload) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ClaimCodingTask)?;
            let max_concurrent = if auth.principal.kind == PrincipalKind::Agent {
                store
                    .get_project_agent(&pid, &auth.principal.id)?
                    .map(|a| a.max_concurrent_tasks)
            } else {
                None
            };

            let outcome = store.claim_task(
                &actor,
                ClaimRequest {
                    project_id: pid,
                    task_id: tid,
                    lease_ttl_secs: req.lease_ttl_secs.unwrap_or(180),
                    max_concurrent,
                    branch: req.branch,
                    worktree_path: req.worktree_path,
                    force: req.force,
                },
            )?;

            let pair = match outcome {
                ClaimOutcome::Claimed { task, lease } => {
                    tracing::info!(
                        project_id = %pid_log,
                        task_id = %task.id.0,
                        code = %task.code,
                        force,
                        actor = %format!("@{actor_handle}"),
                        "task claimed"
                    );
                    (
                        StatusCode::OK,
                        json!({
                            "claimed": true,
                            "task": task,
                            "lease": lease,
                        }),
                    )
                }
                ClaimOutcome::AlreadyClaimed {
                    holder,
                    expires_at_ms,
                } => {
                    tracing::debug!(
                        project_id = %pid_log,
                        task_id = %tid_log,
                        actor = %format!("@{actor_handle}"),
                        outcome = "already_claimed",
                        "task claim conflict"
                    );
                    (
                        StatusCode::CONFLICT,
                        json!({
                            "claimed": false,
                            "outcome": "already_claimed",
                            "holder": holder,
                            "expires_at_ms": expires_at_ms,
                        }),
                    )
                }
                ClaimOutcome::DependenciesUnmet { blocking_ids } => {
                    tracing::debug!(
                        project_id = %pid_log,
                        task_id = %tid_log,
                        actor = %format!("@{actor_handle}"),
                        outcome = "dependencies_unmet",
                        blocking_count = blocking_ids.len(),
                        "task claim conflict"
                    );
                    (
                        StatusCode::CONFLICT,
                        json!({
                            "claimed": false,
                            "outcome": "dependencies_unmet",
                            "blocking_ids": blocking_ids,
                        }),
                    )
                }
                ClaimOutcome::ConcurrencyLimit { active, max } => {
                    tracing::debug!(
                        project_id = %pid_log,
                        task_id = %tid_log,
                        actor = %format!("@{actor_handle}"),
                        outcome = "concurrency_limit",
                        active,
                        max,
                        "task claim conflict"
                    );
                    (
                        StatusCode::CONFLICT,
                        json!({
                            "claimed": false,
                            "outcome": "concurrency_limit",
                            "active": active,
                            "max": max,
                        }),
                    )
                }
            };
            Ok(pair)
        })
        .await?;

    Ok((status, Json(payload)))
}

#[derive(Deserialize)]
struct RenewLeaseReq {
    lease_token: String,
    ttl_secs: Option<i64>,
}

async fn renew_task_lease(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(req): Json<RenewLeaseReq>,
) -> ApiResult<Json<TaskLease>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let actor = auth.actor_context();
    let ttl_secs = req.ttl_secs.unwrap_or(180);

    let lease = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ClaimCodingTask)?;
            let task = store.get_task(&tid)?;
            if task.project_id != pid {
                return Err(ApiError::NotFound(format!(
                    "task {} not found in project {}",
                    tid.0, pid.0
                )));
            }
            Ok(store.renew_lease(&actor, &tid, &req.lease_token, ttl_secs)?)
        })
        .await?;

    Ok(Json(lease))
}

#[derive(Deserialize)]
struct HandoffTaskReq {
    lease_token: String,
    target_status: Option<TaskStatus>,
    note: Option<String>,
}

async fn handoff_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(req): Json<HandoffTaskReq>,
) -> ApiResult<Json<Task>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let target_status = req.target_status.unwrap_or(TaskStatus::Defined);

    let task = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let existing = store.get_task(&tid)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!(
                    "task {} not found in project {}",
                    tid.0, pid.0
                )));
            }
            Ok(store.release_lease(&actor, &tid, &req.lease_token, target_status, req.note)?)
        })
        .await?;

    tracing::info!(
        project_id = %task.project_id.0,
        task_id = %task.id.0,
        code = %task.code,
        status = task.status.as_str(),
        actor = %format!("@{actor_handle}"),
        "task handed off"
    );

    Ok(Json(task))
}

#[derive(Default, Deserialize)]
struct ReleaseTaskReq {
    target_status: Option<TaskStatus>,
    note: Option<String>,
}

async fn release_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
    body: Option<Json<ReleaseTaskReq>>,
) -> ApiResult<Json<Task>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let target_status = req.target_status.unwrap_or(TaskStatus::Defined);
    if !matches!(target_status, TaskStatus::Defined | TaskStatus::Stalled) {
        return Err(ApiError::BadRequest(
            "target_status must be defined or stalled".into(),
        ));
    }
    let now_ms = clock::now_ms();

    let task = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let existing = store.get_task(&tid)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!(
                    "task {} not found in project {}",
                    tid.0, pid.0
                )));
            }

            let active_lease = store
                .list_active_leases(&pid, now_ms)?
                .into_iter()
                .find(|l| l.task_id == tid);

            if let Some(lease) = active_lease {
                if lease.holder_principal_id != auth.principal.id {
                    return Err(ApiError::Conflict(format!(
                        "task {} is leased by another principal ({})",
                        existing.code, lease.holder_principal_id.0
                    )));
                }
                return Ok(store.release_lease(
                    &actor,
                    &tid,
                    &lease.lease_token,
                    target_status,
                    req.note,
                )?);
            }

            // No active lease: gracefully transition an active/stalled task back to target_status.
            if matches!(
                existing.status,
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed
            ) {
                return Err(ApiError::BadRequest(format!(
                    "cannot release task {} in terminal status {}",
                    existing.code,
                    existing.status.as_str()
                )));
            }
            if existing.status == target_status {
                return Ok(existing);
            }
            let transition = match target_status {
                TaskStatus::Defined => TaskTransition::Reopen,
                TaskStatus::Stalled => TaskTransition::Stall {
                    reason: req.note.unwrap_or_else(|| "released".into()),
                    question_id: None,
                    stall_kind: Some("released".into()),
                },
                _ => unreachable!(),
            };
            Ok(store.transition_task(&actor, &tid, transition, None)?)
        })
        .await?;

    tracing::info!(
        project_id = %task.project_id.0,
        task_id = %task.id.0,
        code = %task.code,
        status = task.status.as_str(),
        actor = %format!("@{actor_handle}"),
        "task released"
    );

    Ok(Json(task))
}

// ---------------------------------------------------------------------------
// 3. Ephemeral Telemetry (76.7 — NEVER touches `events`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct UpsertTelemetryReq {
    presence_state: PresenceState,
    delivery_mode: Option<DeliveryMode>,
    short_term_pct: Option<u8>,
    short_term_resets_at_ms: Option<i64>,
    long_term_pct: Option<u8>,
    long_term_resets_at_ms: Option<i64>,
    current_task_id: Option<String>,
    approval_summary: Option<String>,
    approval_since_ms: Option<i64>,
    approval_source: Option<String>,
}

async fn upsert_my_telemetry(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<UpsertTelemetryReq>,
) -> ApiResult<Json<AgentTelemetry>> {
    if auth.principal.kind != PrincipalKind::Agent
        || auth.credential.kind == CredentialKind::SubagentRo
    {
        return Err(ApiError::Forbidden(
            "only active project agents may publish telemetry".into(),
        ));
    }

    let pid = ProjectId(project_id);
    let quota_state = QuotaState::derive(req.short_term_pct, req.long_term_pct);
    let now_ms = clock::now_ms();

    let (telemetry, notify_owner) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let Some(agent) = store.get_project_agent(&pid, &auth.principal.id)? else {
                return Err(ApiError::Forbidden(
                    "agent is not registered in this project".into(),
                ));
            };
            if !agent.active {
                return Err(ApiError::Forbidden(
                    "agent is not active in this project".into(),
                ));
            }
            let delivery_mode = req.delivery_mode.unwrap_or(agent.delivery_mode);
            let tel = store.upsert_telemetry(UpsertTelemetryInput {
                principal_id: auth.principal.id.clone(),
                project_id: pid.clone(),
                presence_state: req.presence_state,
                delivery_mode,
                short_term_pct: req.short_term_pct,
                short_term_resets_at_ms: req.short_term_resets_at_ms,
                long_term_pct: req.long_term_pct,
                long_term_resets_at_ms: req.long_term_resets_at_ms,
                quota_state,
                current_task_id: req.current_task_id.map(TaskId),
                approval_summary: req.approval_summary,
                approval_since_ms: req.approval_since_ms,
                approval_source: req.approval_source,
            })?;

            // 77.7: Auto-enqueue owner-only Tier 1 Blocking alert on `awaiting_approval`,
            // and auto-cancel it via dedupe_key as soon as the agent resumes.
            let mut notify_owner = None;
            if let Some(owner_id) = agent.owner_principal_id.clone() {
                let dedupe_key = format!("approval:{}", auth.principal.id.0);
                if req.presence_state == PresenceState::AwaitingApproval {
                    if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                        project_id: pid,
                        recipient_principal_id: owner_id.clone(),
                        tier: InboxTier::Blocking,
                        kind: "agent.awaiting_approval".into(),
                        entity_kind: None,
                        entity_id: None,
                        thread_id: None,
                        message_id: None,
                        payload: json!({
                            "agent_principal_id": auth.principal.id.0,
                            "agent_handle": auth.principal.handle,
                            "summary": tel.approval_summary,
                            "since_ms": tel.approval_since_ms,
                            "source": tel.approval_source,
                            "current_task_id": tel.current_task_id.as_ref().map(|t| t.0.as_str()),
                        }),
                        dedupe_key: Some(dedupe_key),
                    })? {
                        notify_owner = Some((owner_id, item.id));
                    }
                } else {
                    let cancelled = store.cancel_inbox_by_dedupe(&owner_id, &dedupe_key, now_ms)?;
                    if cancelled > 0 {
                        notify_owner = Some((owner_id, format!("cleared:{dedupe_key}")));
                    }
                }
            }

            Ok((tel, notify_owner))
        })
        .await?;

    if let Some((owner_id, item_id)) = notify_owner {
        state.inbox_notifier.notify(&owner_id, item_id);
    }

    Ok(Json(telemetry))
}

async fn list_telemetry(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<AgentTelemetry>>> {
    let pid = ProjectId(project_id);
    let list = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_telemetry(&pid)?)
        })
        .await?;
    Ok(Json(list))
}

// ---------------------------------------------------------------------------
// 4. Coordinator Assignment, Clean Handoff & On-Demand Patrol (76.8)
// ---------------------------------------------------------------------------

async fn get_coordinator(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Option<ProjectAgent>>> {
    let pid = ProjectId(project_id);
    let coord = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.get_project_coordinator(&pid)?)
        })
        .await?;
    Ok(Json(coord))
}

#[derive(Deserialize)]
struct ReassignCoordinatorReq {
    agent_principal_id: String,
    handoff_note: Option<String>,
}

async fn reassign_coordinator(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<ReassignCoordinatorReq>,
) -> ApiResult<Json<CoordinatorTransferResult>> {
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let new_coord_id = PrincipalId(req.agent_principal_id);
    let actor = auth.actor_context();
    let changed_by = auth.principal.handle.clone();
    let changed_by_log = changed_by.clone();
    let handoff_note = req.handoff_note.clone();

    let (transfer, notifications): (CoordinatorTransferResult, Vec<(PrincipalId, String)>) = state
        .blocking(move |store| {
            // Strictly human-only (`Action::ReassignCoordinator` rejects all agents with 403).
            auth.authorize(store.as_ref(), Some(&pid), Action::ReassignCoordinator)?;

            let transfer =
                store.set_project_coordinator(&actor, &pid, &new_coord_id, handoff_note.clone())?;

            let mut to_notify = Vec::new();
            if let Some(prev_id) = &transfer.previous_coordinator
                && prev_id != &transfer.new_coordinator.principal_id
                && let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                    project_id: pid.clone(),
                    recipient_principal_id: prev_id.clone(),
                    tier: InboxTier::ReadyFyi,
                    kind: "coordinator.step_down".into(),
                    entity_kind: None,
                    entity_id: None,
                    thread_id: None,
                    message_id: None,
                    payload: json!({
                        "project_id": pid.0,
                        "previous_coordinator": prev_id.0,
                        "new_coordinator": transfer.new_coordinator.principal_id.0,
                        "new_coordinator_handle": transfer.new_coordinator.handle,
                        "changed_by": changed_by,
                        "handoff_note": handoff_note,
                    }),
                    dedupe_key: None,
                })?
            {
                to_notify.push((prev_id.clone(), item.id));
            }

            if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                project_id: pid.clone(),
                recipient_principal_id: transfer.new_coordinator.principal_id.clone(),
                tier: InboxTier::ReadyFyi,
                kind: "coordinator.takeover".into(),
                entity_kind: None,
                entity_id: None,
                thread_id: None,
                message_id: None,
                payload: json!({
                    "project_id": pid.0,
                    "previous_coordinator": transfer.previous_coordinator.as_ref().map(|p| &p.0),
                    "new_coordinator": transfer.new_coordinator.principal_id.0,
                    "new_role": transfer.new_coordinator.role_profile.as_str(),
                    "changed_by": changed_by,
                    "handoff_note": handoff_note,
                }),
                dedupe_key: None,
            })? {
                to_notify.push((transfer.new_coordinator.principal_id.clone(), item.id));
            }

            Ok((transfer, to_notify))
        })
        .await?;

    for (recipient, item_id) in notifications {
        state.inbox_notifier.notify(&recipient, item_id);
    }

    tracing::info!(
        project_id = %pid_log,
        actor = %format!("@{changed_by_log}"),
        new_coordinator = %format!("@{}", transfer.new_coordinator.handle),
        previous_coordinator = ?transfer.previous_coordinator.as_ref().map(|p| p.0.as_str()),
        "project coordinator reassigned"
    );

    Ok(Json(transfer))
}

#[derive(Default, Deserialize)]
struct PatrolRunReq {
    stale_lease_warn_secs: Option<i64>,
    stalled_task_warn_secs: Option<i64>,
    unanswered_blocking_q_warn_secs: Option<i64>,
    low_quota_pct: Option<u8>,
}

#[derive(Serialize)]
struct PatrolRunResp {
    skipped: bool,
    digest: Option<PatrolDigest>,
}

async fn run_patrol_now(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    body: Option<Json<PatrolRunReq>>,
) -> ApiResult<Json<PatrolRunResp>> {
    let pid = ProjectId(project_id);
    let pid_check = pid.clone();
    state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid_check), Action::DispatchTasks)
                .or_else(|_| {
                    auth.authorize(
                        store.as_ref(),
                        Some(&pid_check),
                        Action::ReassignCoordinator,
                    )
                })
        })
        .await?;

    let mut thresholds = PatrolThresholds::default();
    if let Some(Json(req)) = body {
        if let Some(v) = req.stale_lease_warn_secs {
            thresholds.stale_lease_warn_secs = v;
        }
        if let Some(v) = req.stalled_task_warn_secs {
            thresholds.stalled_task_warn_secs = v;
        }
        if let Some(v) = req.unanswered_blocking_q_warn_secs {
            thresholds.unanswered_blocking_q_warn_secs = v;
        }
        if let Some(v) = req.low_quota_pct {
            thresholds.low_quota_pct = v;
        }
    }

    let digest = run_patrol_for_project_with_thresholds(&state, &pid, thresholds).await?;
    Ok(Json(PatrolRunResp {
        skipped: digest.is_none(),
        digest,
    }))
}
