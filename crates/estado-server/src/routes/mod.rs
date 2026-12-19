//! Top-level Axum router and core Phase 2.2 endpoints:
//! `/healthz`, `/v1/auth/me`, `/v1/auth/logout`, `/v1/credentials`,
//! `/v1/credentials/agent-token`, `/v1/credentials/{id}`, and project membership RBAC routes.

pub mod analyst;
pub mod artifacts;
pub mod auth_onboarding;
pub mod collab_inbox;
pub mod harness;
pub mod party;
pub mod sync_identities;
pub mod webhooks_push;
pub mod work;

use crate::auth::{AuthContext, build_clear_session_cookie};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::tokens::mint_agent_token;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use estado_core::clock;
use estado_core::identity::{CredentialKind, CredentialRecord, ProjectRole, ServerRole};
use estado_core::ids::{PrincipalId, ProjectId};
use estado_core::rbac::{Action, sanitize_agent_scopes};
use estado_core::storage::CreateCredentialInput;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Build the full Phase 2 Axum router.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/auth/me", get(auth_me))
        .route("/v1/auth/logout", post(auth_logout))
        .route("/v1/credentials", get(list_credentials))
        .route("/v1/credentials/agent-token", post(mint_agent_pat))
        .route("/v1/credentials/{id}", delete(revoke_credential))
        .route("/v1/projects/{project_id}/members", get(list_members))
        .route(
            "/v1/projects/{project_id}/members/{principal_id}",
            put(upsert_member).delete(remove_member),
        )
        .merge(auth_onboarding::router())
        .merge(party::router())
        .merge(collab_inbox::router())
        .merge(artifacts::router())
        .merge(work::router())
        .merge(harness::router())
        .merge(analyst::router())
        .merge(sync_identities::router())
        .merge(webhooks_push::router())
        .fallback(crate::static_web::serve_web_fallback)
        .layer(axum::middleware::from_fn(
            crate::logging::http_trace_middleware,
        ))
        .with_state(state)
}

async fn healthz() -> Json<serde_json::Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}

#[derive(Serialize)]
struct AuthMeResponse {
    principal: estado_core::domain::Principal,
    server_role: ServerRole,
    credential_id: String,
    credential_kind: CredentialKind,
    scopes: Vec<String>,
    memberships: Vec<estado_core::identity::ProjectMembership>,
}

async fn auth_me(
    State(state): State<AppState>,
    auth: AuthContext,
) -> ApiResult<Json<AuthMeResponse>> {
    let pid = auth.principal.id.clone();
    let memberships = state
        .blocking(move |store| Ok(store.list_principal_memberships(&pid)?))
        .await?;
    Ok(Json(AuthMeResponse {
        principal: auth.principal,
        server_role: auth.server_role,
        credential_id: auth.credential.id,
        credential_kind: auth.credential.kind,
        scopes: auth.credential.scopes,
        memberships,
    }))
}

async fn auth_logout(
    State(state): State<AppState>,
    auth: AuthContext,
) -> ApiResult<impl IntoResponse> {
    let cid = auth.credential.id.clone();
    let pid = auth.principal.id.clone();
    let now_ms = clock::now_ms();
    let revoked_children = state
        .blocking(move |store| {
            store.revoke_credential(&cid, &pid, now_ms)?;
            let children = store.revoke_child_credentials(&cid, &pid, now_ms)?;
            Ok(children)
        })
        .await?;
    state.revocations.revoke_credential(&auth.credential.id);
    for child_id in &revoked_children {
        state.revocations.revoke_credential(child_id);
    }
    tracing::info!(
        actor = %format!("@{}", auth.principal.handle),
        credential_id = %auth.credential.id,
        revoked_children = revoked_children.len(),
        "principal logged out"
    );

    let mut headers = HeaderMap::new();
    let clear = build_clear_session_cookie(state.config.secure_cookies);
    if let Ok(val) = HeaderValue::from_str(&clear) {
        headers.insert(header::SET_COOKIE, val);
    }
    Ok((StatusCode::OK, headers, Json(json!({ "ok": true }))))
}

async fn list_credentials(
    State(state): State<AppState>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<CredentialRecord>>> {
    let pid = auth.principal.id.clone();
    let creds = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), None, Action::ManageOwnCredentials)?;
            Ok(store.list_credentials(&pid)?)
        })
        .await?;
    Ok(Json(creds))
}

#[derive(Deserialize)]
struct MintAgentTokenReq {
    name: String,
    #[serde(default)]
    scopes: Vec<String>,
    project_id: Option<String>,
    #[serde(default)]
    subagent_ro: bool,
    ttl_secs: Option<i64>,
}

#[derive(Serialize)]
struct MintAgentTokenResp {
    credential: CredentialRecord,
    token: String,
}

async fn mint_agent_pat(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<MintAgentTokenReq>,
) -> ApiResult<(StatusCode, Json<MintAgentTokenResp>)> {
    if !auth.is_human() {
        return Err(ApiError::Forbidden(
            "only human principals may mint agent tokens".into(),
        ));
    }
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::BadRequest("credential name is required".into()));
    }
    let project_id = req.project_id.map(ProjectId);
    let kind = if req.subagent_ro {
        CredentialKind::SubagentRo
    } else {
        CredentialKind::AgentPat
    };
    let raw_scopes = if req.scopes.is_empty() {
        if req.subagent_ro {
            vec!["project:read".into(), "agent:observe".into()]
        } else {
            vec!["project:read".into(), "agent:work".into()]
        }
    } else {
        req.scopes
    };
    let sanitized = sanitize_agent_scopes(&raw_scopes);
    let minted = mint_agent_token();
    let now_ms = clock::now_ms();
    let ttl_secs = req
        .ttl_secs
        .unwrap_or(if req.subagent_ro { 3_600 } else { 30 * 86_400 })
        .clamp(60, 180 * 86_400);
    let owner_id = auth.principal.id.clone();
    let actor_handle = auth.principal.handle.clone();

    let credential = state
        .blocking(move |store| {
            let action = if project_id.is_some() {
                Action::JoinOwnByoaAgent
            } else {
                Action::ManageOwnCredentials
            };
            auth.authorize(store.as_ref(), project_id.as_ref(), action)?;
            Ok(store.create_credential(CreateCredentialInput {
                principal_id: owner_id.clone(),
                owner_principal_id: Some(owner_id),
                kind,
                token_prefix: minted.prefix,
                token_hash: minted.hash,
                name,
                scopes: sanitized,
                project_id,
                session_id: None,
                parent_session_id: None,
                parent_credential_id: None,
                policy_json: None,
                sliding_ttl_secs: ttl_secs,
                idle_expires_at_ms: now_ms + ttl_secs * 1000,
                absolute_expires_at_ms: now_ms + ttl_secs * 1000,
            })?)
        })
        .await?;

    tracing::info!(
        actor = %format!("@{actor_handle}"),
        cred_id = %credential.id,
        kind = ?credential.kind,
        project_id = ?credential.project_id.as_ref().map(|p| p.0.as_str()),
        ttl_secs,
        "agent token minted"
    );

    Ok((
        StatusCode::CREATED,
        Json(MintAgentTokenResp {
            credential,
            token: minted.raw,
        }),
    ))
}

async fn revoke_credential(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(cred_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let now_ms = clock::now_ms();
    let cid = cred_id.clone();
    let actor_pid = auth.principal.id.clone();
    let actor_handle = auth.principal.handle.clone();
    let is_admin = auth.is_human() && auth.server_role == ServerRole::Admin;

    let (revoked, revoked_children) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), None, Action::ManageOwnCredentials)?;
            let Some(existing) = store.get_credential(&cid)? else {
                return Err(ApiError::NotFound(format!("credential {cid}")));
            };
            let owns = existing.principal_id == actor_pid
                || existing.owner_principal_id.as_ref() == Some(&actor_pid);
            if !owns && !is_admin {
                return Err(ApiError::Forbidden(
                    "cannot revoke another principal's credential".into(),
                ));
            }
            let r = store.revoke_credential(&cid, &actor_pid, now_ms)?;
            let children = store.revoke_child_credentials(&cid, &actor_pid, now_ms)?;
            Ok((r, children))
        })
        .await?;

    let mut closed_streams = state.revocations.revoke_credential(&cred_id);
    for child_id in &revoked_children {
        closed_streams += state.revocations.revoke_credential(child_id);
    }
    tracing::info!(
        actor = %format!("@{actor_handle}"),
        credential_id = %cred_id,
        revoked_children = revoked_children.len(),
        closed_streams,
        "credential revoked"
    );
    Ok(Json(json!({
        "revoked": revoked.is_some(),
        "closed_streams": closed_streams,
        "revoked_children": revoked_children.len(),
    })))
}

async fn list_members(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<estado_core::identity::ProjectMembership>>> {
    let pid = ProjectId(project_id);
    let members = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_memberships(&pid)?)
        })
        .await?;
    Ok(Json(members))
}

#[derive(Deserialize)]
struct UpsertMemberReq {
    role: ProjectRole,
}

async fn upsert_member(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, principal_id)): Path<(String, String)>,
    Json(req): Json<UpsertMemberReq>,
) -> ApiResult<Json<estado_core::identity::ProjectMembership>> {
    let pid = ProjectId(project_id);
    let target = PrincipalId(principal_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let pid_c = pid.clone();
    let target_c = target.clone();
    let new_role = req.role;

    let (membership, demoted) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid_c), Action::ManageProjectMembers)?;
            let prev = store.get_membership(&pid_c, &target_c)?.map(|m| m.role);
            let m = store.upsert_membership(&actor, &pid_c, &target_c, new_role)?;
            let demoted = prev.is_some_and(|old| new_role.rank() < old.rank());
            Ok((m, demoted))
        })
        .await?;

    if demoted {
        state.revocations.revoke_project_principal(&pid, &target);
    }
    tracing::info!(
        project_id = %pid.0,
        actor = %format!("@{actor_handle}"),
        target_principal_id = %target.0,
        role = ?membership.role,
        demoted,
        "project member upserted"
    );
    Ok(Json(membership))
}

async fn remove_member(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, principal_id)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    let pid = ProjectId(project_id);
    let target = PrincipalId(principal_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let pid_c = pid.clone();
    let target_c = target.clone();

    state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid_c), Action::ManageProjectMembers)?;
            store.remove_membership(&actor, &pid_c, &target_c)?;
            Ok(())
        })
        .await?;

    let closed = state.revocations.revoke_project_principal(&pid, &target);
    tracing::info!(
        project_id = %pid.0,
        actor = %format!("@{actor_handle}"),
        target_principal_id = %target.0,
        closed_streams = closed,
        "project member removed"
    );
    Ok(Json(json!({ "removed": true, "closed_streams": closed })))
}
