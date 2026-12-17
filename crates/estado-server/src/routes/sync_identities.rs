//! Linked External Tracker Identities (GitHub / Linear) & Project Sync Connector / Quarantine routes (Task 94).

use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};
use crate::state::{AppState, ServerMode};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use estado_core::domain::{InboundTrustPolicy, PrincipalKind};
use estado_core::identity::{ExternalIdentity, ServerRole};
use estado_core::ids::{PrincipalId, ProjectId};
use estado_core::rbac::Action;
use estado_core::storage::LinkExternalIdentityInput;
use estado_sync::aead::SecretKey;
use estado_sync::error::SyncError;
use estado_sync::store::{
    CallerAuth, CreateConnectorInput, ProjectConnector, QuarantineItem, QuarantineStatus,
    SyncProvider, SyncStore,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path as FsPath, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;

pub fn router() -> Router<AppState> {
    Router::new()
        // Linked external tracker accounts (decoupled from login method: Local, Google, Passkey, etc.)
        .route("/v1/auth/me/identities", get(list_my_identities))
        .route("/v1/auth/me/identities/link", post(link_my_identity))
        .route(
            "/v1/auth/me/identities/link-gh-cli",
            post(link_github_via_gh_cli),
        )
        .route(
            "/v1/auth/me/identities/{identity_id}",
            delete(unlink_my_identity),
        )
        // Admin mapping for project members (e.g., team members signing in via Google/Passkeys)
        .route(
            "/v1/projects/{project_id}/members/{principal_id}/identities",
            post(admin_link_member_identity),
        )
        // Project Sync Connectors & Human-only Quarantine Air-Gap
        .route(
            "/v1/projects/{project_id}/sync/connectors",
            get(list_connectors).post(create_connector),
        )
        .route(
            "/v1/projects/{project_id}/sync/connectors/{connector_id}",
            patch(update_connector_policy).delete(delete_connector),
        )
        .route(
            "/v1/projects/{project_id}/sync/quarantine",
            get(list_quarantine),
        )
        .route(
            "/v1/projects/{project_id}/sync/quarantine/{item_id}/decide",
            post(decide_quarantine),
        )
}

fn ensure_human(auth: &AuthContext, msg: &str) -> ApiResult<()> {
    if !auth.is_human() {
        return Err(ApiError::Forbidden(msg.into()));
    }
    Ok(())
}

fn require_db_path(state: &AppState) -> ApiResult<PathBuf> {
    state
        .storage
        .db_path()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| ApiError::Internal("storage backend does not expose sqlite db_path".into()))
}

fn map_sync_err(err: SyncError) -> ApiError {
    match err {
        SyncError::NotFound(m) => ApiError::NotFound(m),
        SyncError::Forbidden(m) => ApiError::Forbidden(m),
        SyncError::Validation(m) => ApiError::BadRequest(m),
        other => ApiError::Internal(other.to_string()),
    }
}

fn resolve_sync_secret_key(db_path: &FsPath) -> ApiResult<SecretKey> {
    if let Ok(b64) = std::env::var("ESTADO_SYNC_SECRET_KEY")
        && !b64.trim().is_empty()
    {
        return SecretKey::from_base64(b64.trim()).map_err(map_sync_err);
    }
    let key_path = db_path
        .parent()
        .unwrap_or_else(|| FsPath::new("."))
        .join(".sync_secret.key");
    if key_path.is_file()
        && let Ok(raw) = std::fs::read_to_string(&key_path)
        && let Ok(key) = SecretKey::from_base64(raw.trim())
    {
        return Ok(key);
    }
    let key = SecretKey::generate().map_err(map_sync_err)?;
    if let Some(parent) = key_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&key_path, key.to_base64()).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(key)
}

fn gh_cli_installed() -> bool {
    std::process::Command::new("gh")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn normalize_tracker_provider(raw: &str) -> ApiResult<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "github" => Ok("github"),
        "linear" => Ok("linear"),
        other => Err(ApiError::BadRequest(format!(
            "unsupported tracker provider {other:?}: expected 'github' or 'linear'"
        ))),
    }
}

fn sanitize_token_for_curl(token: &str) -> ApiResult<&str> {
    let t = token.trim();
    if t.is_empty() {
        return Err(ApiError::BadRequest("token cannot be empty".into()));
    }
    if t.contains('\r') || t.contains('\n') || t.contains('"') {
        return Err(ApiError::BadRequest(
            "token contains invalid characters".into(),
        ));
    }
    Ok(t)
}

struct VerifiedRemoteIdentity {
    external_user_id: String,
    external_handle: Option<String>,
    email: Option<String>,
}

async fn verify_github_token(token: &str) -> ApiResult<VerifiedRemoteIdentity> {
    let tok = sanitize_token_for_curl(token)?.to_string();
    let stdout = tokio::task::spawn_blocking(move || -> ApiResult<Vec<u8>> {
        let cfg = format!(
            "header = \"Authorization: Bearer {tok}\"\nheader = \"User-Agent: estado-v2\"\nheader = \"Accept: application/vnd.github+json\"\n"
        );
        let mut child = Command::new("curl")
            .args(["-sS", "--max-time", "10", "-K", "-", "https://api.github.com/user"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                ApiError::Internal(format!("failed to invoke curl for GitHub verification: {e}"))
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(cfg.as_bytes())
                .map_err(|e| ApiError::Internal(format!("write curl config: {e}")))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|e| ApiError::Internal(format!("github verification failed: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(
                provider = "github",
                exit_code = ?output.status.code(),
                "external identity verification request failed"
            );
            return Err(ApiError::BadRequest(format!(
                "GitHub API verification failed: {}",
                stderr.trim()
            )));
        }
        Ok(output.stdout)
    })
    .await
    .map_err(|e| ApiError::Internal(format!("verification task failed: {e}")))??;
    parse_github_user_json(&stdout)
}

fn parse_github_user_json(bytes: &[u8]) -> ApiResult<VerifiedRemoteIdentity> {
    let v: Value = serde_json::from_slice(bytes)
        .map_err(|e| ApiError::BadRequest(format!("invalid JSON from GitHub API: {e}")))?;
    let id = match v.get("id") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            let msg = v
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("missing GitHub user id — check token permissions");
            return Err(ApiError::BadRequest(format!(
                "GitHub verification failed: {msg}"
            )));
        }
    };
    let login = v
        .get("login")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let email = v
        .get("email")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(VerifiedRemoteIdentity {
        external_user_id: id,
        external_handle: login,
        email,
    })
}

async fn verify_linear_token(token: &str) -> ApiResult<VerifiedRemoteIdentity> {
    let tok = sanitize_token_for_curl(token)?.to_string();
    let stdout = tokio::task::spawn_blocking(move || -> ApiResult<Vec<u8>> {
        let cfg = format!(
            "header = \"Authorization: {tok}\"\nheader = \"Content-Type: application/json\"\ndata = \"{{\\\"query\\\":\\\"{{ viewer {{ id name displayName email }} }}\\\"}}\"\n"
        );
        let mut child = Command::new("curl")
            .args([
                "-sS",
                "--max-time",
                "10",
                "-K",
                "-",
                "-X",
                "POST",
                "https://api.linear.app/graphql",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                ApiError::Internal(format!("failed to invoke curl for Linear verification: {e}"))
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(cfg.as_bytes())
                .map_err(|e| ApiError::Internal(format!("write curl config: {e}")))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|e| ApiError::Internal(format!("linear verification failed: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(
                provider = "linear",
                exit_code = ?output.status.code(),
                "external identity verification request failed"
            );
            return Err(ApiError::BadRequest(format!(
                "Linear API verification failed: {}",
                stderr.trim()
            )));
        }
        Ok(output.stdout)
    })
    .await
    .map_err(|e| ApiError::Internal(format!("verification task failed: {e}")))??;
    let v: Value = serde_json::from_slice(&stdout)
        .map_err(|e| ApiError::BadRequest(format!("invalid JSON from Linear API: {e}")))?;
    let Some(viewer) = v.pointer("/data/viewer") else {
        let msg = v
            .pointer("/errors/0/message")
            .and_then(Value::as_str)
            .unwrap_or("Linear token rejected or missing viewer payload");
        return Err(ApiError::BadRequest(format!(
            "Linear verification failed: {msg}"
        )));
    };
    let Some(id) = viewer
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(ApiError::BadRequest(
            "Linear API response missing viewer.id".into(),
        ));
    };
    let handle = viewer
        .get("displayName")
        .or_else(|| viewer.get("name"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let email = viewer
        .get("email")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(VerifiedRemoteIdentity {
        external_user_id: id.to_string(),
        external_handle: handle,
        email,
    })
}

// ===========================================================================
// 1. Linked External Identities
// ===========================================================================

#[derive(Serialize)]
struct ListMyIdentitiesResp {
    identities: Vec<ExternalIdentity>,
    gh_cli_available: bool,
}

async fn list_my_identities(
    State(state): State<AppState>,
    auth: AuthContext,
) -> ApiResult<Json<ListMyIdentitiesResp>> {
    ensure_human(&auth, "only human principals have linked external accounts")?;
    let pid = auth.principal.id.clone();
    let allow_gh_cli =
        state.config.mode == ServerMode::LocalSolo || auth.server_role == ServerRole::Admin;
    let (identities, gh_cli_available) = state
        .blocking(move |store| {
            let list = store.list_external_identities(&pid)?;
            let gh_ok = allow_gh_cli && gh_cli_installed();
            Ok((list, gh_ok))
        })
        .await?;
    Ok(Json(ListMyIdentitiesResp {
        identities,
        gh_cli_available,
    }))
}

#[derive(Deserialize)]
struct LinkIdentityReq {
    provider: String,
    token: Option<String>,
    external_user_id: Option<String>,
    external_handle: Option<String>,
    email: Option<String>,
}

async fn link_my_identity(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<LinkIdentityReq>,
) -> ApiResult<(StatusCode, Json<ExternalIdentity>)> {
    ensure_human(&auth, "only human principals may link external accounts")?;
    let provider = normalize_tracker_provider(&req.provider)?;

    let (external_user_id, external_handle, email, verified) = if let Some(tok) = req
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let verified_id = match provider {
            "github" => verify_github_token(tok).await?,
            "linear" => verify_linear_token(tok).await?,
            _ => unreachable!(),
        };
        (
            verified_id.external_user_id,
            verified_id.external_handle,
            verified_id.email,
            true,
        )
    } else {
        let uid = req
            .external_user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::BadRequest(
                    "provide either an API token to verify or an immutable external_user_id".into(),
                )
            })?
            .to_string();
        let handle = req
            .external_handle
            .as_deref()
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty());
        let email = req
            .email
            .as_deref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (uid, handle, email, false)
    };

    let pid = auth.principal.id.clone();
    let actor_handle = auth.principal.handle.clone();
    let linked = state
        .blocking(move |store| {
            Ok(store.link_external_identity(LinkExternalIdentityInput {
                principal_id: pid,
                provider: provider.to_string(),
                external_user_id,
                external_handle,
                email,
                verified,
            })?)
        })
        .await?;

    tracing::info!(
        actor = %format!("@{actor_handle}"),
        identity_id = %linked.id,
        provider = %linked.provider,
        verified = linked.verified,
        "external identity linked"
    );

    Ok((StatusCode::CREATED, Json(linked)))
}

async fn link_github_via_gh_cli(
    State(state): State<AppState>,
    auth: AuthContext,
) -> ApiResult<(StatusCode, Json<ExternalIdentity>)> {
    ensure_human(&auth, "only human principals may link external accounts")?;
    if state.config.mode != ServerMode::LocalSolo && auth.server_role != ServerRole::Admin {
        return Err(ApiError::Forbidden(
            "gh CLI linking is only available in local solo mode or for server admins".into(),
        ));
    }

    let stdout = tokio::task::spawn_blocking(|| -> ApiResult<Vec<u8>> {
        let output = Command::new("gh")
            .args(["api", "user"])
            .output()
            .map_err(|e| {
                ApiError::BadRequest(format!(
                    "failed to run `gh api user` (is GitHub CLI installed?): {e}"
                ))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ApiError::BadRequest(format!(
                "`gh api user` failed (run `gh auth login` first): {}",
                stderr.trim()
            )));
        }
        Ok(output.stdout)
    })
    .await
    .map_err(|e| ApiError::Internal(format!("gh cli task failed: {e}")))??;

    let remote = parse_github_user_json(&stdout)?;
    let pid = auth.principal.id.clone();
    let actor_handle = auth.principal.handle.clone();
    let linked = state
        .blocking(move |store| {
            Ok(store.link_external_identity(LinkExternalIdentityInput {
                principal_id: pid,
                provider: "github".into(),
                external_user_id: remote.external_user_id,
                external_handle: remote.external_handle,
                email: remote.email,
                verified: true,
            })?)
        })
        .await?;

    tracing::info!(
        actor = %format!("@{actor_handle}"),
        identity_id = %linked.id,
        provider = "github",
        via = "gh_cli",
        "external identity linked"
    );

    Ok((StatusCode::CREATED, Json(linked)))
}

async fn unlink_my_identity(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(identity_id): Path<String>,
) -> ApiResult<Json<Value>> {
    ensure_human(&auth, "only human principals may unlink external accounts")?;
    let pid = auth.principal.id.clone();
    let actor_handle = auth.principal.handle.clone();
    let identity_id_log = identity_id.clone();
    let unlinked = state
        .blocking(move |store| Ok(store.unlink_external_identity(&pid, &identity_id)?))
        .await?;
    tracing::info!(
        actor = %format!("@{actor_handle}"),
        identity_id = %identity_id_log,
        unlinked,
        "external identity unlinked"
    );
    Ok(Json(json!({ "unlinked": unlinked })))
}

#[derive(Deserialize)]
struct AdminLinkMemberIdentityReq {
    provider: String,
    external_user_id: String,
    external_handle: Option<String>,
    email: Option<String>,
}

async fn admin_link_member_identity(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, target_principal_id)): Path<(String, String)>,
    Json(req): Json<AdminLinkMemberIdentityReq>,
) -> ApiResult<(StatusCode, Json<ExternalIdentity>)> {
    ensure_human(
        &auth,
        "only human project admins may link member identities",
    )?;
    let provider = normalize_tracker_provider(&req.provider)?;
    let uid = req.external_user_id.trim().to_string();
    if uid.is_empty() {
        return Err(ApiError::BadRequest("external_user_id is required".into()));
    }
    let handle = req
        .external_handle
        .as_deref()
        .map(|s| s.trim().trim_start_matches('@').to_string())
        .filter(|s| !s.is_empty());
    let email = req
        .email
        .as_deref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let target_pid = PrincipalId(target_principal_id);
    let target_pid_log = target_pid.0.clone();
    let actor_handle = auth.principal.handle.clone();
    let linked = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ManageProjectMembers)?;
            let _ = store.get_project(&pid)?;
            let target = store.get_principal(&target_pid)?;
            if target.kind != PrincipalKind::Human {
                return Err(ApiError::BadRequest(
                    "external tracker identities may only be linked to human principals".into(),
                ));
            }
            Ok(store.link_external_identity(LinkExternalIdentityInput {
                principal_id: target_pid,
                provider: provider.to_string(),
                external_user_id: uid,
                external_handle: handle,
                email,
                verified: false,
            })?)
        })
        .await?;

    tracing::info!(
        project_id = %pid_log,
        actor = %format!("@{actor_handle}"),
        target_principal_id = %target_pid_log,
        identity_id = %linked.id,
        provider = %linked.provider,
        "member external identity linked by admin"
    );

    Ok((StatusCode::CREATED, Json(linked)))
}

// ===========================================================================
// 2. Project Sync Connectors & Human-Only Quarantine Air-Gap
// ===========================================================================

async fn list_connectors(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<ProjectConnector>>> {
    let pid = ProjectId(project_id);
    let db_path = require_db_path(&state)?;
    let connectors = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let _ = store.get_project(&pid)?;
            let sync_store = SyncStore::open(&db_path).map_err(map_sync_err)?;
            sync_store.list_connectors(&pid).map_err(map_sync_err)
        })
        .await?;
    Ok(Json(connectors))
}

#[derive(Deserialize)]
struct CreateConnectorReq {
    provider: String,
    name: String,
    repo: Option<String>,
    team_key: Option<String>,
    inbound_trust_policy: Option<InboundTrustPolicy>,
    enabled: Option<bool>,
    token: Option<String>,
}

async fn create_connector(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<CreateConnectorReq>,
) -> ApiResult<(StatusCode, Json<ProjectConnector>)> {
    ensure_human(
        &auth,
        "only human project admins may configure sync connectors",
    )?;
    let provider = SyncProvider::from_str(req.provider.trim()).map_err(map_sync_err)?;
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::BadRequest("connector name is required".into()));
    }

    let config_json = match provider {
        SyncProvider::Github => {
            let repo = req
                .repo
                .as_deref()
                .map(str::trim)
                .filter(|s| s.contains('/'))
                .ok_or_else(|| {
                    ApiError::BadRequest(
                        "GitHub connector requires `repo` in `owner/repo` format".into(),
                    )
                })?;
            json!({ "repo": repo })
        }
        SyncProvider::Linear => {
            let team_key = req
                .team_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ApiError::BadRequest("Linear connector requires `team_key`".into())
                })?;
            json!({ "team_key": team_key })
        }
    };

    let pid = ProjectId(project_id);
    let db_path = require_db_path(&state)?;
    let actor_handle = auth.principal.handle.clone();
    let secret_plaintext = req
        .token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let connector = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ManageProjectMembers)?;
            let proj = store.get_project(&pid)?;
            let sync_store = SyncStore::open(&db_path).map_err(map_sync_err)?;
            let key = resolve_sync_secret_key(&db_path)?;
            sync_store
                .create_connector(
                    &key,
                    CreateConnectorInput {
                        project_id: pid,
                        provider,
                        name,
                        config_json,
                        secret_plaintext,
                        inbound_trust_policy: req
                            .inbound_trust_policy
                            .unwrap_or(proj.inbound_trust_policy),
                        enabled: req.enabled.unwrap_or(true),
                    },
                )
                .map_err(map_sync_err)
        })
        .await?;

    tracing::info!(
        project_id = %connector.project_id.0,
        connector_id = %connector.id,
        provider = ?connector.provider,
        enabled = connector.enabled,
        trust_policy = ?connector.inbound_trust_policy,
        has_secret = connector.has_secret,
        actor = %format!("@{actor_handle}"),
        "sync connector created"
    );

    Ok((StatusCode::CREATED, Json(connector)))
}

#[derive(Deserialize)]
struct UpdateConnectorPolicyReq {
    inbound_trust_policy: InboundTrustPolicy,
    enabled: bool,
}

async fn update_connector_policy(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, connector_id)): Path<(String, String)>,
    Json(req): Json<UpdateConnectorPolicyReq>,
) -> ApiResult<Json<ProjectConnector>> {
    ensure_human(
        &auth,
        "only human project admins may update sync connectors",
    )?;
    let pid = ProjectId(project_id);
    let db_path = require_db_path(&state)?;
    let actor_handle = auth.principal.handle.clone();
    let updated = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ManageProjectMembers)?;
            let sync_store = SyncStore::open(&db_path).map_err(map_sync_err)?;
            let existing = sync_store
                .get_connector(&connector_id)
                .map_err(map_sync_err)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!("connector {connector_id}")));
            }
            sync_store
                .update_connector_policy(&connector_id, req.inbound_trust_policy, req.enabled)
                .map_err(map_sync_err)
        })
        .await?;
    tracing::info!(
        project_id = %updated.project_id.0,
        connector_id = %updated.id,
        enabled = updated.enabled,
        trust_policy = ?updated.inbound_trust_policy,
        actor = %format!("@{actor_handle}"),
        "sync connector updated"
    );
    Ok(Json(updated))
}

async fn delete_connector(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, connector_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    ensure_human(
        &auth,
        "only human project admins may delete sync connectors",
    )?;
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let cid_log = connector_id.clone();
    let db_path = require_db_path(&state)?;
    let actor_handle = auth.principal.handle.clone();
    let deleted = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ManageProjectMembers)?;
            let sync_store = SyncStore::open(&db_path).map_err(map_sync_err)?;
            sync_store
                .delete_connector(&pid, &connector_id)
                .map_err(map_sync_err)
        })
        .await?;
    tracing::info!(
        project_id = %pid_log,
        connector_id = %cid_log,
        deleted,
        actor = %format!("@{actor_handle}"),
        "sync connector deleted"
    );
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize)]
struct QuarantineQuery {
    status: Option<String>,
}

async fn list_quarantine(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Query(query): Query<QuarantineQuery>,
) -> ApiResult<Json<Vec<QuarantineItem>>> {
    // Strictly human-only air-gap: reject any agent principal or agent credential.
    ensure_human(
        &auth,
        "quarantine is strictly human-only; agents may never read untrusted external content",
    )?;
    let status = match query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(QuarantineStatus::from_str(raw).map_err(map_sync_err)?),
        None => None,
    };
    let pid = ProjectId(project_id);
    let db_path = require_db_path(&state)?;
    let caller = CallerAuth::human(auth.principal.id.clone(), Some(auth.credential.kind));
    let items = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let sync_store = SyncStore::open(&db_path).map_err(map_sync_err)?;
            sync_store
                .list_quarantine(&caller, &pid, status)
                .map_err(map_sync_err)
        })
        .await?;
    Ok(Json(items))
}

#[derive(Deserialize)]
struct DecideQuarantineReq {
    decision: String,
}

async fn decide_quarantine(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, item_id)): Path<(String, String)>,
    Json(req): Json<DecideQuarantineReq>,
) -> ApiResult<Json<QuarantineItem>> {
    ensure_human(&auth, "quarantine decisions are strictly human-only")?;
    let decision = QuarantineStatus::from_str(req.decision.trim()).map_err(map_sync_err)?;
    let pid = ProjectId(project_id);
    let db_path = require_db_path(&state)?;
    let actor_handle = auth.principal.handle.clone();
    let caller = CallerAuth::human(auth.principal.id.clone(), Some(auth.credential.kind));
    let updated = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let sync_store = SyncStore::open(&db_path).map_err(map_sync_err)?;
            let existing = sync_store
                .get_quarantine(&caller, &item_id)
                .map_err(map_sync_err)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!("quarantine item {item_id}")));
            }
            sync_store
                .decide_quarantine(&caller, &item_id, decision)
                .map_err(map_sync_err)
        })
        .await?;
    tracing::info!(
        project_id = %updated.project_id.0,
        item_id = %updated.id,
        decision = ?updated.status,
        actor = %format!("@{actor_handle}"),
        "quarantine item decided"
    );
    Ok(Json(updated))
}
