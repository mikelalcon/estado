//! Passwordless Auth & Onboarding routes (Phase 2.3 & 2.4):
//! - Auth capabilities & Local Solo auto-auth/bootstrap
//! - 5-minute single-use QR / device pairing
//! - Admin invites (create, preview, accept)
//! - RFC 8628 Device Code flow (start, approve, poll)
//! - Pluggable OAuth2 / OIDC (GitHub PKCE & Google PKCE + nonce)
//! - Passkeys / WebAuthn (register, login with Ed25519 + monotonic sign_count, list, delete)

use crate::auth::{AuthContext, OptionalAuth, build_session_cookie};
use crate::error::{ApiError, ApiResult};
use crate::state::{AppState, OAuthProviderConfig, PasskeyChallenge, ServerMode};
use crate::tokens::{
    constant_time_eq, hash_token, mint_opaque_secret, mint_spawner_token, mint_user_code,
    mint_user_token, pkce_s256_challenge,
};
use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use estado_core::clock;
use estado_core::domain::{ActorContext, Principal, PrincipalKind};
use estado_core::identity::{
    CredentialKind, CredentialRecord, DeviceCodeStatus, InviteRecord, OAuthStateRecord,
    PasskeyCredential, ProjectRole, ServerRole, SpawnerPolicy, validate_human_handle,
};
use estado_core::ids::{PrincipalId, ProjectId};
use estado_core::rbac::{Action, sanitize_spawner_scopes};
use estado_core::storage::{
    CreateCredentialInput, CreateDeviceCodeInput, CreateInviteInput, EnsurePrincipalInput,
    LinkExternalIdentityInput, Storage,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fmt::Write as _;

const PAIRING_TTL_MS: i64 = 5 * 60 * 1000;
const DEVICE_CODE_TTL_SECS: i64 = 10 * 60;
const DEVICE_CODE_INTERVAL_SECS: i64 = 5;
const OAUTH_STATE_TTL_MS: i64 = 10 * 60 * 1000;
const PASSKEY_CHALLENGE_TTL_MS: i64 = 5 * 60 * 1000;
const WEB_SESSION_IDLE_SECS: i64 = 7 * 86_400;
const WEB_SESSION_ABS_SECS: i64 = 30 * 86_400;
const USER_DEVICE_IDLE_SECS: i64 = 30 * 86_400;
const USER_DEVICE_ABS_SECS: i64 = 90 * 86_400;
const AGENT_SPAWNER_TTL_SECS: i64 = 90 * 86_400;
const HUMAN_STEP_UP_TTL_SECS: i64 = 300;
const HUMAN_TUI_SESSION_IDLE_SECS: i64 = 8 * 3600;
const HUMAN_TUI_SESSION_ABS_SECS: i64 = 24 * 3600;
const DEFAULT_INVITE_TTL_SECS: i64 = 7 * 86_400;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/auth/providers", get(get_providers))
        .route("/v1/auth/local-bootstrap", post(local_bootstrap))
        .route("/v1/auth/pair", post(create_pairing_code))
        .route("/v1/auth/pair/exchange", post(exchange_pairing_code))
        .route("/v1/auth/invites", post(create_invite))
        .route("/v1/auth/invites/preview", get(preview_invite))
        .route("/v1/auth/invites/accept", post(accept_invite))
        .route("/v1/auth/device/start", post(device_start))
        .route("/v1/auth/device/info", get(device_info))
        .route("/v1/auth/device/approve", post(device_approve))
        .route("/v1/auth/device/poll", post(device_poll))
        .route("/v1/auth/oauth/{provider}/start", get(oauth_start))
        .route(
            "/v1/auth/oauth/{provider}/callback",
            get(oauth_callback_get).post(oauth_callback_post),
        )
        .route(
            "/v1/auth/passkey/register/start",
            post(passkey_register_start),
        )
        .route(
            "/v1/auth/passkey/register/finish",
            post(passkey_register_finish),
        )
        .route("/v1/auth/passkey/login/start", post(passkey_login_start))
        .route("/v1/auth/passkey/login/finish", post(passkey_login_finish))
        .route("/v1/auth/passkeys", get(list_passkeys))
        .route(
            "/v1/auth/passkeys/{credential_id_b64}",
            delete(delete_passkey),
        )
}

// ---------------------------------------------------------------------------
// Shared Helpers
// ---------------------------------------------------------------------------

fn default_human_scopes() -> Vec<String> {
    vec!["project:read".into(), "project:write".into()]
}

fn capitalize_handle(handle: &str) -> String {
    let mut chars = handle.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
        None => "User".into(),
    }
}

fn session_cookie_headers(raw_token: &str, max_age_secs: i64, secure: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let cookie = build_session_cookie(raw_token, max_age_secs, secure);
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        headers.insert(header::SET_COOKIE, val);
    }
    headers
}

fn count_human_principals(store: &dyn Storage) -> ApiResult<usize> {
    let principals = store.list_principals(false)?;
    Ok(principals
        .into_iter()
        .filter(|p| p.kind == PrincipalKind::Human)
        .count())
}

struct CredentialTtl {
    idle_secs: i64,
    abs_secs: i64,
}

const WEB_SESSION_TTL: CredentialTtl = CredentialTtl {
    idle_secs: WEB_SESSION_IDLE_SECS,
    abs_secs: WEB_SESSION_ABS_SECS,
};

const USER_DEVICE_TTL: CredentialTtl = CredentialTtl {
    idle_secs: USER_DEVICE_IDLE_SECS,
    abs_secs: USER_DEVICE_ABS_SECS,
};

const HUMAN_STEP_UP_TTL: CredentialTtl = CredentialTtl {
    idle_secs: HUMAN_STEP_UP_TTL_SECS,
    abs_secs: HUMAN_STEP_UP_TTL_SECS,
};

const HUMAN_TUI_SESSION_TTL: CredentialTtl = CredentialTtl {
    idle_secs: HUMAN_TUI_SESSION_IDLE_SECS,
    abs_secs: HUMAN_TUI_SESSION_ABS_SECS,
};

fn mint_human_credential(
    store: &dyn Storage,
    principal_id: &PrincipalId,
    kind: CredentialKind,
    name: String,
    scopes: Vec<String>,
    ttl: CredentialTtl,
    now_ms: i64,
) -> ApiResult<(CredentialRecord, String)> {
    let minted = mint_user_token();
    let cred = store.create_credential(CreateCredentialInput {
        principal_id: principal_id.clone(),
        owner_principal_id: None,
        kind,
        token_prefix: minted.prefix,
        token_hash: minted.hash,
        name,
        scopes,
        project_id: None,
        session_id: None,
        parent_session_id: None,
        parent_credential_id: None,
        policy_json: None,
        sliding_ttl_secs: ttl.idle_secs,
        idle_expires_at_ms: now_ms.saturating_add(ttl.idle_secs.saturating_mul(1000)),
        absolute_expires_at_ms: now_ms.saturating_add(ttl.abs_secs.saturating_mul(1000)),
    })?;
    Ok((cred, minted.raw))
}

fn render_qr_svg(payload: &str) -> ApiResult<String> {
    crate::creds::qr_svg(payload)
        .map_err(|e| ApiError::Internal(format!("QR code generation failed: {e}")))
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

fn sanitize_handle_candidate(raw: &str) -> String {
    let mut buf = String::with_capacity(raw.len());
    for ch in raw.trim().trim_start_matches('@').chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '_' || lower == '-' {
            buf.push(lower);
        } else if ch == '.' || ch.is_whitespace() {
            buf.push('-');
        }
    }
    let trimmed = buf.trim_matches(|c| c == '-' || c == '_');
    let mut base = if trimmed.is_empty() {
        "user".to_string()
    } else if !trimmed.as_bytes()[0].is_ascii_lowercase() {
        format!("u-{trimmed}")
    } else {
        trimmed.to_string()
    };
    if base.len() > 32 {
        base.truncate(32);
    }
    if validate_human_handle(&base).is_err() {
        base = format!("{}-u", &base[..base.len().min(30)]);
    }
    if validate_human_handle(&base).is_err() {
        "user".to_string()
    } else {
        base
    }
}

fn pick_available_handle(store: &dyn Storage, preferred: Option<&str>) -> ApiResult<String> {
    let base = preferred
        .map(sanitize_handle_candidate)
        .unwrap_or_else(|| "user".to_string());
    if store.get_principal_by_handle(&base)?.is_none() {
        return Ok(base);
    }
    for n in 2..=1000 {
        let suffix = format!("-{n}");
        let prefix_len = 32usize.saturating_sub(suffix.len());
        let prefix = &base[..base.len().min(prefix_len)];
        let candidate = format!("{prefix}{suffix}");
        if validate_human_handle(&candidate).is_ok()
            && store.get_principal_by_handle(&candidate)?.is_none()
        {
            return Ok(candidate);
        }
    }
    Err(ApiError::Conflict(
        "could not allocate a unique handle".into(),
    ))
}

fn validate_redirect_target(state: &AppState, target: &str) -> ApiResult<()> {
    if target.starts_with('/') && !target.starts_with("//") {
        return Ok(());
    }
    let base = state.config.public_base_url.trim_end_matches('/');
    if target == base || target.starts_with(&format!("{base}/")) {
        return Ok(());
    }
    for origin in &state.config.allowed_origins {
        let o = origin.trim_end_matches('/');
        if target == o || target.starts_with(&format!("{o}/")) {
            return Ok(());
        }
    }
    Err(ApiError::BadRequest(format!(
        "disallowed redirect_to target: {target}"
    )))
}

fn oauth_provider_config<'a>(
    state: &'a AppState,
    provider: &str,
) -> ApiResult<&'a OAuthProviderConfig> {
    match provider {
        "github" => {
            state.config.github_oauth.as_ref().ok_or_else(|| {
                ApiError::BadRequest("github OAuth provider is not configured".into())
            })
        }
        "google" => {
            state.config.google_oauth.as_ref().ok_or_else(|| {
                ApiError::BadRequest("google OIDC provider is not configured".into())
            })
        }
        _ => Err(ApiError::BadRequest(format!(
            "unsupported OAuth provider: {provider}"
        ))),
    }
}

fn apply_invite_to_new_principal(
    store: &dyn Storage,
    invite: &InviteRecord,
    principal: &Principal,
    force_admin: bool,
    now_ms: i64,
) -> ApiResult<ServerRole> {
    if let Err(_e) = store.consume_invite(&invite.id, &principal.id, now_ms) {
        let _ = store.set_principal_active(&principal.id, false);
        tracing::warn!(
            invite_id = %invite.id,
            reason = "already_consumed_or_expired",
            "invite consumption failed"
        );
        return Err(ApiError::Unauthorized(
            "invite already consumed or expired".into(),
        ));
    }
    let server_role = if force_admin {
        ServerRole::Admin
    } else {
        invite.server_role
    };
    store.set_principal_server_role(&principal.id, server_role)?;
    if let (Some(pid), Some(prole)) = (&invite.project_id, invite.project_role) {
        let inviter = ActorContext::human(invite.created_by.clone());
        store.upsert_membership(&inviter, pid, &principal.id, prole)?;
    }
    Ok(server_role)
}

// ---------------------------------------------------------------------------
// 1. Auth Capabilities & Local Solo Auto-Auth / Bootstrap (76.3)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct EnabledProviders {
    local_auto: bool,
    qr_pairing: bool,
    device_code: bool,
    passkey: bool,
    github: bool,
    google: bool,
}

#[derive(Serialize)]
struct AuthProvidersResponse {
    mode: ServerMode,
    bootstrap_required: bool,
    providers: EnabledProviders,
    enabled_providers: Vec<&'static str>,
}

async fn get_providers(State(state): State<AppState>) -> ApiResult<Json<AuthProvidersResponse>> {
    let human_count = state
        .blocking(|store| count_human_principals(store.as_ref()))
        .await?;
    let local_auto = state.config.mode == ServerMode::LocalSolo;
    let github = state.config.github_oauth.is_some();
    let google = state.config.google_oauth.is_some();

    let mut enabled_providers = Vec::with_capacity(6);
    if local_auto {
        enabled_providers.push("local_auto");
    }
    enabled_providers.push("qr_pairing");
    enabled_providers.push("device_code");
    enabled_providers.push("passkey");
    if github {
        enabled_providers.push("github");
    }
    if google {
        enabled_providers.push("google");
    }

    Ok(Json(AuthProvidersResponse {
        mode: state.config.mode,
        bootstrap_required: human_count == 0,
        providers: EnabledProviders {
            local_auto,
            qr_pairing: true,
            device_code: true,
            passkey: true,
            github,
            google,
        },
        enabled_providers,
    }))
}

#[derive(Default, Deserialize)]
struct LocalBootstrapReq {
    #[serde(default)]
    secret: Option<String>,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    device_name: Option<String>,
}

#[derive(Serialize)]
struct AuthSessionResponse {
    principal: Principal,
    server_role: ServerRole,
    credential: CredentialRecord,
    token: String,
}

async fn local_bootstrap(
    State(state): State<AppState>,
    body: Option<Json<LocalBootstrapReq>>,
) -> ApiResult<impl IntoResponse> {
    // Permanently disable first-boot bootstrap once initial setup has created any human principal
    // (applies to both `local_solo` and `team` modes).
    let existing_humans = state
        .blocking(|store| count_human_principals(store.as_ref()))
        .await?;
    if existing_humans > 0 {
        tracing::warn!(reason = "already_bootstrapped", "local bootstrap rejected");
        return Err(ApiError::Forbidden(
            "local bootstrap is disabled after initial setup".into(),
        ));
    }

    let req = body.map(|Json(b)| b).unwrap_or_default();
    let now_ms = clock::now_ms();

    // Verify the staged single-use bootstrap secret first (never leak validation errors to
    // unauthenticated callers), and only consume it after the handle validates so typos never
    // burn the setup link.
    let provided_secret = {
        let mut guard = state
            .bootstrap_secret
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some((expected, expires_at_ms)) = guard.as_ref() else {
            tracing::warn!(reason = "no_staged_secret", "local bootstrap rejected");
            return Err(ApiError::Forbidden(
                "local bootstrap requires a staged bootstrap secret".into(),
            ));
        };
        if now_ms > *expires_at_ms {
            *guard = None;
            tracing::warn!(reason = "expired_secret", "local bootstrap rejected");
            return Err(ApiError::Forbidden("bootstrap secret expired".into()));
        }
        let Some(provided) = req.secret.as_deref() else {
            tracing::warn!(reason = "missing_secret", "local bootstrap rejected");
            return Err(ApiError::Forbidden("bootstrap secret required".into()));
        };
        let hashed = hash_token(provided);
        let matches_raw = constant_time_eq(provided.as_bytes(), expected);
        let matches_hash = constant_time_eq(&hashed, expected);
        if !matches_raw && !matches_hash {
            tracing::warn!(reason = "invalid_secret", "local bootstrap rejected");
            return Err(ApiError::Forbidden("invalid bootstrap secret".into()));
        }
        provided.to_string()
    };

    let raw_handle = match req
        .handle
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(h) => h,
        None if state.config.mode == ServerMode::LocalSolo => "owner".to_string(),
        None => {
            return Err(ApiError::BadRequest(
                "handle is required for first-time admin setup".into(),
            ));
        }
    };
    let handle = validate_human_handle(&raw_handle)?;
    let display_name = req
        .display_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| capitalize_handle(&handle));

    // Re-verify & atomically consume the single-use secret now that input is valid.
    {
        let mut guard = state
            .bootstrap_secret
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some((expected, expires_at_ms)) = guard.as_ref() else {
            tracing::warn!(reason = "no_staged_secret", "local bootstrap rejected");
            return Err(ApiError::Forbidden(
                "local bootstrap requires a staged bootstrap secret".into(),
            ));
        };
        if now_ms > *expires_at_ms {
            *guard = None;
            tracing::warn!(reason = "expired_secret", "local bootstrap rejected");
            return Err(ApiError::Forbidden("bootstrap secret expired".into()));
        }
        let hashed = hash_token(&provided_secret);
        let matches_raw = constant_time_eq(provided_secret.as_bytes(), expected);
        let matches_hash = constant_time_eq(&hashed, expected);
        if !matches_raw && !matches_hash {
            tracing::warn!(reason = "invalid_secret", "local bootstrap rejected");
            return Err(ApiError::Forbidden("invalid bootstrap secret".into()));
        }
        *guard = None;
    }
    let (cred_kind, cred_ttl, cookie_max_age, default_cred_name) = match state.config.mode {
        ServerMode::LocalSolo => (
            CredentialKind::LocalAuto,
            USER_DEVICE_TTL,
            USER_DEVICE_IDLE_SECS,
            "local-solo",
        ),
        ServerMode::Team => (
            CredentialKind::WebSession,
            WEB_SESSION_TTL,
            WEB_SESSION_IDLE_SECS,
            "team-admin-bootstrap",
        ),
    };
    let cred_name = req
        .device_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_cred_name.into());

    let (principal, server_role, credential, raw_token) = state
        .blocking(move |store| {
            let existing_humans = count_human_principals(store.as_ref())?;
            if existing_humans > 0 {
                tracing::warn!(reason = "already_bootstrapped", "local bootstrap rejected");
                return Err(ApiError::Forbidden(
                    "local bootstrap is disabled after initial setup".into(),
                ));
            }
            let principal = store.ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Human,
                handle,
                display_name,
                owner_principal_id: None,
                color: None,
            })?;
            store.set_principal_server_role(&principal.id, ServerRole::Admin)?;
            let server_role = store.get_principal_server_role(&principal.id)?;
            if server_role == ServerRole::Admin {
                let actor = ActorContext::human(principal.id.clone());
                for proj in store.list_projects()? {
                    if store.get_membership(&proj.id, &principal.id)?.is_none() {
                        store.upsert_membership(
                            &actor,
                            &proj.id,
                            &principal.id,
                            ProjectRole::ProjectAdmin,
                        )?;
                    }
                }
            }
            let (credential, raw_token) = mint_human_credential(
                store.as_ref(),
                &principal.id,
                cred_kind,
                cred_name,
                default_human_scopes(),
                cred_ttl,
                now_ms,
            )?;
            Ok((principal, server_role, credential, raw_token))
        })
        .await?;

    tracing::info!(
        actor = %format!("@{}", principal.handle),
        principal_id = %principal.id.0,
        server_role = ?server_role,
        credential_id = %credential.id,
        mode = ?state.config.mode,
        "bootstrap admin created"
    );

    let headers = session_cookie_headers(&raw_token, cookie_max_age, state.config.secure_cookies);
    Ok((
        StatusCode::OK,
        headers,
        Json(AuthSessionResponse {
            principal,
            server_role,
            credential,
            token: raw_token,
        }),
    ))
}

// ---------------------------------------------------------------------------
// 2. QR / Device Pairing (76.3)
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct CreatePairReq {
    #[serde(default)]
    device_name: Option<String>,
}

#[derive(Serialize)]
struct CreatePairResponse {
    code: String,
    pair_code: String,
    pair_url: String,
    qr_svg: String,
    expires_at_ms: i64,
    lan_tls_enabled: bool,
    public_https_enabled: bool,
    pairing_hint: Option<String>,
}

async fn create_pairing_code(
    State(state): State<AppState>,
    auth: AuthContext,
    body: Option<Json<CreatePairReq>>,
) -> ApiResult<(StatusCode, Json<CreatePairResponse>)> {
    let device_name = body
        .and_then(|Json(b)| b.device_name)
        .filter(|s| !s.trim().is_empty());
    let (code, code_hash) = mint_opaque_secret(24);
    let now_ms = clock::now_ms();
    let expires_at_ms = now_ms.saturating_add(PAIRING_TTL_MS);

    let lan_tls_enabled = state.config.lan_tls_setup.is_some();
    let public_https_enabled =
        state.config.public_base_url.starts_with("https://") && !lan_tls_enabled;
    let pair_url = if let Some(ref setup) = state.config.lan_tls_setup {
        setup.pair_url_with_code(&code)
    } else {
        format!(
            "{}/pair?code={}",
            state.config.public_base_url.trim_end_matches('/'),
            url_encode(&code)
        )
    };
    let pairing_hint = if lan_tls_enabled || public_https_enabled {
        None
    } else {
        Some(
            "Server is listening on localhost only. Restart with `estado serve --lan` (for Wi-Fi) or `--public-url https://...` (for cloud/exe.dev) so your phone can reach it."
                .to_string(),
        )
    };
    let qr_svg = render_qr_svg(&pair_url)?;
    let actor_handle = auth.principal.handle.clone();
    let principal_id_log = auth.principal.id.0.clone();

    state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), None, Action::PairOwnDevice)?;
            store.create_pairing_code(
                &code_hash,
                &auth.principal.id,
                &auth.credential.id,
                device_name,
                expires_at_ms,
            )?;
            Ok(())
        })
        .await?;

    tracing::info!(
        actor = %format!("@{actor_handle}"),
        principal_id = %principal_id_log,
        lan_tls_enabled,
        public_https_enabled,
        "mobile pairing code minted"
    );

    Ok((
        StatusCode::CREATED,
        Json(CreatePairResponse {
            pair_code: code.clone(),
            code,
            pair_url,
            qr_svg,
            expires_at_ms,
            lan_tls_enabled,
            public_https_enabled,
            pairing_hint,
        }),
    ))
}

#[derive(Deserialize)]
struct ExchangePairReq {
    code: String,
    #[serde(default)]
    device_name: Option<String>,
}

#[derive(Serialize)]
struct CredentialTokenResponse {
    principal: Principal,
    credential: CredentialRecord,
    token: String,
}

async fn exchange_pairing_code(
    State(state): State<AppState>,
    Json(req): Json<ExchangePairReq>,
) -> ApiResult<Json<CredentialTokenResponse>> {
    let trimmed = req.code.trim();
    if trimmed.is_empty() {
        return Err(ApiError::BadRequest("pairing code is required".into()));
    }
    let code_hash = hash_token(trimmed);
    let override_name = req.device_name.filter(|s| !s.trim().is_empty());
    let now_ms = clock::now_ms();

    let (principal, credential, token) = state
        .blocking(move |store| {
            let Some((principal_id, saved_device_name)) =
                store.consume_pairing_code(&code_hash, now_ms)?
            else {
                tracing::warn!(
                    reason = "invalid_or_expired",
                    "mobile pairing code exchange rejected"
                );
                return Err(ApiError::Unauthorized(
                    "invalid, expired, or already-used pairing code".into(),
                ));
            };
            let principal = store.get_principal(&principal_id)?;
            if !principal.active {
                tracing::warn!(
                    actor = %format!("@{}", principal.handle),
                    principal_id = %principal.id.0,
                    reason = "principal_inactive",
                    "mobile pairing code exchange rejected"
                );
                return Err(ApiError::Forbidden("principal is inactive".into()));
            }
            let name = override_name
                .or(saved_device_name)
                .unwrap_or_else(|| "paired-device".into());
            let (credential, token) = mint_human_credential(
                store.as_ref(),
                &principal.id,
                CredentialKind::UserDevice,
                name,
                default_human_scopes(),
                USER_DEVICE_TTL,
                now_ms,
            )?;
            Ok((principal, credential, token))
        })
        .await?;

    tracing::info!(
        actor = %format!("@{}", principal.handle),
        principal_id = %principal.id.0,
        credential_id = %credential.id,
        "mobile pairing code redeemed"
    );

    Ok(Json(CredentialTokenResponse {
        principal,
        credential,
        token,
    }))
}

// ---------------------------------------------------------------------------
// 3. Admin Invites (76.3)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct CreateInviteReq {
    #[serde(default)]
    server_role: ServerRole,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    project_role: Option<ProjectRole>,
    #[serde(default)]
    suggested_handle: Option<String>,
    #[serde(default)]
    email_hint: Option<String>,
    #[serde(default)]
    ttl_secs: Option<i64>,
}

#[derive(Serialize)]
struct CreateInviteResponse {
    invite: InviteRecord,
    invite_token: String,
    invite_url: String,
}

async fn create_invite(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<CreateInviteReq>,
) -> ApiResult<(StatusCode, Json<CreateInviteResponse>)> {
    auth.require_server_admin()?;

    let suggested_handle = match req.suggested_handle {
        Some(raw) if !raw.trim().is_empty() => Some(validate_human_handle(&raw)?),
        _ => None,
    };
    let (project_id, project_role) = match (req.project_id, req.project_role) {
        (Some(pid), pr) => (
            Some(ProjectId(pid)),
            Some(pr.unwrap_or(ProjectRole::Member)),
        ),
        (None, Some(_)) => {
            return Err(ApiError::BadRequest(
                "project_role requires project_id".into(),
            ));
        }
        (None, None) => (None, None),
    };

    let ttl_secs = req
        .ttl_secs
        .unwrap_or(DEFAULT_INVITE_TTL_SECS)
        .clamp(60, 30 * 86_400);
    let now_ms = clock::now_ms();
    let expires_at_ms = now_ms.saturating_add(ttl_secs.saturating_mul(1000));
    let (invite_token, token_hash) = mint_opaque_secret(24);
    let invite_url = format!(
        "{}/invite?token={}",
        state.config.public_base_url.trim_end_matches('/'),
        url_encode(&invite_token)
    );
    let created_by = auth.principal.id.clone();
    let actor_handle = auth.principal.handle.clone();
    let server_role = req.server_role;
    let email_hint = req.email_hint;

    let invite = state
        .blocking(move |store| {
            if let Some(pid) = &project_id {
                let _ = store.get_project(pid)?;
            }
            Ok(store.create_invite(CreateInviteInput {
                token_hash,
                server_role,
                project_id,
                project_role,
                suggested_handle,
                email_hint,
                created_by,
                expires_at_ms,
            })?)
        })
        .await?;

    tracing::info!(
        invite_id = %invite.id,
        server_role = ?invite.server_role,
        project_id = ?invite.project_id.as_ref().map(|p| p.0.as_str()),
        project_role = ?invite.project_role,
        actor = %format!("@{actor_handle}"),
        "invite created"
    );

    Ok((
        StatusCode::CREATED,
        Json(CreateInviteResponse {
            invite,
            invite_token,
            invite_url,
        }),
    ))
}

#[derive(Deserialize)]
struct InvitePreviewQuery {
    token: String,
}

#[derive(Serialize)]
struct InvitePreviewResponse {
    id: String,
    server_role: ServerRole,
    project_id: Option<ProjectId>,
    project_role: Option<ProjectRole>,
    suggested_handle: Option<String>,
    expires_at_ms: i64,
}

async fn preview_invite(
    State(state): State<AppState>,
    Query(query): Query<InvitePreviewQuery>,
) -> ApiResult<Json<InvitePreviewResponse>> {
    let token_hash = hash_token(query.token.trim());
    let now_ms = clock::now_ms();

    let invite = state
        .blocking(move |store| {
            store
                .get_invite_by_hash(&token_hash, now_ms)?
                .ok_or_else(|| {
                    ApiError::NotFound("invite not found, expired, or already used".into())
                })
        })
        .await?;

    Ok(Json(InvitePreviewResponse {
        id: invite.id,
        server_role: invite.server_role,
        project_id: invite.project_id,
        project_role: invite.project_role,
        suggested_handle: invite.suggested_handle,
        expires_at_ms: invite.expires_at_ms,
    }))
}

#[derive(Deserialize)]
struct AcceptInviteReq {
    token: String,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

async fn accept_invite(
    State(state): State<AppState>,
    Json(req): Json<AcceptInviteReq>,
) -> ApiResult<impl IntoResponse> {
    let token_hash = hash_token(req.token.trim());
    let now_ms = clock::now_ms();
    let req_handle = req.handle;
    let req_display_name = req.display_name;

    let (invite_id, invite_project_id, principal, server_role, credential, token) = state
        .blocking(move |store| {
            let Some(invite) = store.get_invite_by_hash(&token_hash, now_ms)? else {
                tracing::warn!(reason = "invalid_or_expired", "invite redemption rejected");
                return Err(ApiError::Unauthorized(
                    "invalid, expired, or already-used invite".into(),
                ));
            };
            let raw_handle = req_handle
                .filter(|s| !s.trim().is_empty())
                .or_else(|| invite.suggested_handle.clone())
                .ok_or_else(|| {
                    ApiError::BadRequest("handle is required to accept invite".into())
                })?;
            let handle = validate_human_handle(&raw_handle)?;
            if store.get_principal_by_handle(&handle)?.is_some() {
                tracing::warn!(
                    invite_id = %invite.id,
                    reason = "handle_taken",
                    "invite redemption rejected"
                );
                return Err(ApiError::Conflict(format!(
                    "handle @{handle} is already taken"
                )));
            }
            let display_name = req_display_name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| capitalize_handle(&handle));

            let principal = store.ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Human,
                handle,
                display_name,
                owner_principal_id: None,
                color: None,
            })?;

            let server_role =
                apply_invite_to_new_principal(store.as_ref(), &invite, &principal, false, now_ms)?;
            let (credential, token) = mint_human_credential(
                store.as_ref(),
                &principal.id,
                CredentialKind::WebSession,
                "invite-web-session".into(),
                default_human_scopes(),
                WEB_SESSION_TTL,
                now_ms,
            )?;
            Ok((
                invite.id,
                invite.project_id,
                principal,
                server_role,
                credential,
                token,
            ))
        })
        .await?;

    tracing::info!(
        invite_id = %invite_id,
        actor = %format!("@{}", principal.handle),
        principal_id = %principal.id.0,
        server_role = ?server_role,
        project_id = ?invite_project_id.as_ref().map(|p| p.0.as_str()),
        "invite redeemed"
    );

    let headers =
        session_cookie_headers(&token, WEB_SESSION_IDLE_SECS, state.config.secure_cookies);
    Ok((
        StatusCode::OK,
        headers,
        Json(AuthSessionResponse {
            principal,
            server_role,
            credential,
            token,
        }),
    ))
}

// ---------------------------------------------------------------------------
// 4. RFC 8628 Device Code Flow (76.3)
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct DeviceStartReq {
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    grant_kind: Option<String>,
    #[serde(default)]
    policy: Option<SpawnerPolicy>,
    #[serde(default)]
    action_hint: Option<String>,
}

#[derive(Serialize)]
struct DeviceStartResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: i64,
    expires_at_ms: i64,
    interval: i64,
    interval_secs: i64,
    grant_kind: String,
}

async fn device_start(
    State(state): State<AppState>,
    body: Option<Json<DeviceStartReq>>,
) -> ApiResult<Json<DeviceStartResponse>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let client_name = req
        .client_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "estado-cli".into());

    let grant_kind = match req
        .grant_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("user_device") => "user_device".to_string(),
        Some("agent_spawner") => "agent_spawner".to_string(),
        Some("human_step_up") => "human_step_up".to_string(),
        Some("human_tui_session") => "human_tui_session".to_string(),
        Some(other) => {
            tracing::warn!(
                grant_kind = %other,
                reason = "invalid_grant_kind",
                "device authorization start rejected"
            );
            return Err(ApiError::BadRequest(format!(
                "invalid grant_kind {other:?}; expected agent_spawner, human_step_up, human_tui_session, or user_device"
            )));
        }
    };

    let (scopes, policy_json) = if grant_kind == "agent_spawner" {
        let scopes = sanitize_spawner_scopes(&req.scopes);
        let policy = req.policy.unwrap_or_default();
        let val = serde_json::to_value(&policy)
            .map_err(|e| ApiError::Internal(format!("serialize spawner policy: {e}")))?;
        (scopes, Some(val))
    } else {
        let scopes = if req.scopes.is_empty() {
            default_human_scopes()
        } else {
            req.scopes
        };
        (scopes, None)
    };

    let action_hint = req.action_hint.filter(|s| !s.trim().is_empty());

    let (device_code, device_code_hash) = mint_opaque_secret(24);
    let user_code = mint_user_code();
    let now_ms = clock::now_ms();
    let expires_at_ms = now_ms.saturating_add(DEVICE_CODE_TTL_SECS * 1000);
    let user_code_c = user_code.clone();
    let grant_kind_c = grant_kind.clone();
    let client_name_log = client_name.clone();

    state
        .blocking(move |store| {
            store.create_device_code(CreateDeviceCodeInput {
                device_code_hash,
                user_code: user_code_c,
                client_name,
                scopes,
                grant_kind: grant_kind_c,
                action_hint,
                policy_json,
                interval_secs: DEVICE_CODE_INTERVAL_SECS,
                expires_at_ms,
            })?;
            Ok(())
        })
        .await?;

    tracing::info!(
        grant_kind = %grant_kind,
        client_name = %client_name_log,
        "device authorization started"
    );

    let verification_uri = format!(
        "{}/device",
        state.config.public_base_url.trim_end_matches('/')
    );
    Ok(Json(DeviceStartResponse {
        device_code,
        user_code,
        verification_uri,
        expires_in: DEVICE_CODE_TTL_SECS,
        expires_at_ms,
        interval: DEVICE_CODE_INTERVAL_SECS,
        interval_secs: DEVICE_CODE_INTERVAL_SECS,
        grant_kind,
    }))
}

#[derive(Deserialize)]
struct DeviceInfoQuery {
    user_code: String,
}

#[derive(Serialize)]
struct DeviceInfoResponse {
    user_code: String,
    client_name: String,
    grant_kind: String,
    action_hint: Option<String>,
    policy: Option<serde_json::Value>,
    status: DeviceCodeStatus,
    expires_at_ms: i64,
}

async fn device_info(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<DeviceInfoQuery>,
) -> ApiResult<Json<DeviceInfoResponse>> {
    if !auth.is_human() {
        return Err(ApiError::Forbidden(
            "only human principals may inspect device authorization requests".into(),
        ));
    }
    let user_code = query.user_code.trim().to_ascii_uppercase();
    if user_code.is_empty() {
        return Err(ApiError::BadRequest("user_code is required".into()));
    }
    let now_ms = clock::now_ms();

    let rec = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), None, Action::PairOwnDevice)?;
            store
                .get_device_code_by_user_code(&user_code)?
                .ok_or_else(|| ApiError::NotFound("device code not found".into()))
        })
        .await?;

    let status = if rec.status == DeviceCodeStatus::Pending && rec.expires_at_ms <= now_ms {
        DeviceCodeStatus::Expired
    } else {
        rec.status
    };

    Ok(Json(DeviceInfoResponse {
        user_code: rec.user_code,
        client_name: rec.client_name,
        grant_kind: rec.grant_kind,
        action_hint: rec.action_hint,
        policy: rec.policy_json,
        status,
        expires_at_ms: rec.expires_at_ms,
    }))
}

#[derive(Deserialize)]
struct DeviceApproveReq {
    user_code: String,
    approve: bool,
    #[serde(default)]
    policy: Option<SpawnerPolicy>,
}

#[derive(Serialize)]
struct DeviceApproveResponse {
    status: DeviceCodeStatus,
    user_code: String,
}

async fn device_approve(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<DeviceApproveReq>,
) -> ApiResult<Json<DeviceApproveResponse>> {
    if !auth.is_human() {
        return Err(ApiError::Forbidden(
            "only human principals may approve device authorization requests".into(),
        ));
    }
    let user_code = req.user_code.trim().to_ascii_uppercase();
    if user_code.is_empty() {
        return Err(ApiError::BadRequest("user_code is required".into()));
    }
    let approve = req.approve;
    let updated_policy = req
        .policy
        .map(|p| {
            serde_json::to_value(&p)
                .map_err(|e| ApiError::Internal(format!("serialize spawner policy: {e}")))
        })
        .transpose()?;
    let now_ms = clock::now_ms();
    let actor_handle = auth.principal.handle.clone();
    let actor_handle_c = actor_handle.clone();

    let rec = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), None, Action::PairOwnDevice)?;
            if approve && let Some(policy_val) = updated_policy {
                store.update_device_code_policy(&user_code, Some(policy_val))?;
            }
            store
                .decide_device_code(&user_code, &auth.principal.id, approve, now_ms)?
                .ok_or_else(|| {
                    tracing::warn!(
                        actor = %format!("@{actor_handle_c}"),
                        approve,
                        reason = "not_found_or_decided",
                        "device authorization decision rejected"
                    );
                    ApiError::NotFound("device code not found, expired, or already decided".into())
                })
        })
        .await?;

    if approve {
        tracing::info!(
            actor = %format!("@{actor_handle}"),
            grant_kind = %rec.grant_kind,
            client_name = %rec.client_name,
            status = ?rec.status,
            "device authorization approved"
        );
    } else {
        tracing::info!(
            actor = %format!("@{actor_handle}"),
            grant_kind = %rec.grant_kind,
            client_name = %rec.client_name,
            status = ?rec.status,
            "device authorization denied"
        );
    }

    Ok(Json(DeviceApproveResponse {
        status: rec.status,
        user_code: rec.user_code,
    }))
}

#[derive(Deserialize)]
struct DevicePollReq {
    device_code: String,
}

async fn device_poll(
    State(state): State<AppState>,
    Json(req): Json<DevicePollReq>,
) -> ApiResult<Response> {
    let trimmed = req.device_code.trim();
    if trimmed.is_empty() {
        return Err(ApiError::BadRequest("device_code is required".into()));
    }
    let device_code_hash = hash_token(trimmed);
    let now_ms = clock::now_ms();

    let outcome = state
        .blocking(move |store| {
            let Some((rec, status)) = store.poll_device_code(&device_code_hash, now_ms)? else {
                tracing::warn!(
                    reason = "unknown_device_code",
                    "device authorization poll rejected"
                );
                return Err(ApiError::NotFound("unknown device_code".into()));
            };
            match status {
                DeviceCodeStatus::Pending => Ok((
                    StatusCode::ACCEPTED,
                    json!({
                        "status": "authorization_pending",
                        "interval": rec.interval_secs,
                    }),
                )),
                DeviceCodeStatus::Denied => {
                    tracing::warn!(
                        grant_kind = %rec.grant_kind,
                        client_name = %rec.client_name,
                        status = "denied",
                        "device authorization poll rejected"
                    );
                    Ok((
                        StatusCode::FORBIDDEN,
                        json!({
                            "status": "access_denied",
                        }),
                    ))
                }
                DeviceCodeStatus::Expired => {
                    tracing::warn!(
                        grant_kind = %rec.grant_kind,
                        client_name = %rec.client_name,
                        status = "expired",
                        "device authorization poll rejected"
                    );
                    Ok((
                        StatusCode::GONE,
                        json!({
                            "status": "expired_token",
                        }),
                    ))
                }
                DeviceCodeStatus::Consumed => {
                    tracing::warn!(
                        grant_kind = %rec.grant_kind,
                        client_name = %rec.client_name,
                        status = "consumed",
                        "device authorization poll rejected"
                    );
                    Ok((
                        StatusCode::BAD_REQUEST,
                        json!({
                            "status": "already_consumed",
                        }),
                    ))
                }
                DeviceCodeStatus::Approved => {
                    let Some(consumed) =
                        store.consume_approved_device_code(&device_code_hash, now_ms)?
                    else {
                        tracing::warn!(
                            grant_kind = %rec.grant_kind,
                            reason = "already_consumed",
                            "device authorization exchange rejected"
                        );
                        return Ok((
                            StatusCode::BAD_REQUEST,
                            json!({ "status": "already_consumed" }),
                        ));
                    };
                    let Some(pid) = consumed.principal_id else {
                        tracing::error!(
                            grant_kind = %consumed.grant_kind,
                            "approved device code missing principal_id"
                        );
                        return Err(ApiError::Internal(
                            "approved device code missing principal_id".into(),
                        ));
                    };
                    let principal = store.get_principal(&pid)?;
                    if !principal.active {
                        tracing::warn!(
                            actor = %format!("@{}", principal.handle),
                            principal_id = %principal.id.0,
                            grant_kind = %consumed.grant_kind,
                            reason = "principal_inactive",
                            "device authorization exchange rejected"
                        );
                        return Err(ApiError::Forbidden("principal is inactive".into()));
                    }
                    let grant_kind = consumed.grant_kind.clone();
                    let client_name_log = consumed.client_name.clone();
                    let (credential, token) = match grant_kind.as_str() {
                        "agent_spawner" => {
                            let minted = mint_spawner_token();
                            let scopes = sanitize_spawner_scopes(&consumed.scopes);
                            let policy_json = consumed
                                .policy_json
                                .or_else(|| serde_json::to_value(SpawnerPolicy::default()).ok());
                            let ttl_ms = AGENT_SPAWNER_TTL_SECS.saturating_mul(1000);
                            let cred = store.create_credential(CreateCredentialInput {
                                principal_id: principal.id.clone(),
                                owner_principal_id: None,
                                kind: CredentialKind::AgentSpawner,
                                token_prefix: minted.prefix,
                                token_hash: minted.hash,
                                name: consumed.client_name,
                                scopes,
                                project_id: None,
                                session_id: None,
                                parent_session_id: None,
                                parent_credential_id: None,
                                policy_json,
                                sliding_ttl_secs: AGENT_SPAWNER_TTL_SECS,
                                idle_expires_at_ms: now_ms.saturating_add(ttl_ms),
                                absolute_expires_at_ms: now_ms.saturating_add(ttl_ms),
                            })?;
                            (cred, minted.raw)
                        }
                        "human_step_up" => {
                            let scopes = if consumed.scopes.is_empty() {
                                default_human_scopes()
                            } else {
                                consumed.scopes
                            };
                            mint_human_credential(
                                store.as_ref(),
                                &principal.id,
                                CredentialKind::UserDevice,
                                consumed.client_name,
                                scopes,
                                HUMAN_STEP_UP_TTL,
                                now_ms,
                            )?
                        }
                        "human_tui_session" => {
                            let scopes = if consumed.scopes.is_empty() {
                                default_human_scopes()
                            } else {
                                consumed.scopes
                            };
                            mint_human_credential(
                                store.as_ref(),
                                &principal.id,
                                CredentialKind::UserDevice,
                                consumed.client_name,
                                scopes,
                                HUMAN_TUI_SESSION_TTL,
                                now_ms,
                            )?
                        }
                        _ => {
                            let scopes = if consumed.scopes.is_empty() {
                                default_human_scopes()
                            } else {
                                consumed.scopes
                            };
                            mint_human_credential(
                                store.as_ref(),
                                &principal.id,
                                CredentialKind::UserDevice,
                                consumed.client_name,
                                scopes,
                                USER_DEVICE_TTL,
                                now_ms,
                            )?
                        }
                    };
                    tracing::info!(
                        actor = %format!("@{}", principal.handle),
                        principal_id = %principal.id.0,
                        grant_kind = %grant_kind,
                        credential_id = %credential.id,
                        credential_kind = ?credential.kind,
                        client_name = %client_name_log,
                        "device authorization exchanged for credential"
                    );
                    Ok((
                        StatusCode::OK,
                        json!({
                            "status": "approved",
                            "grant_kind": grant_kind,
                            "principal": principal,
                            "credential": credential,
                            "token": token,
                        }),
                    ))
                }
            }
        })
        .await?;

    Ok((outcome.0, Json(outcome.1)).into_response())
}

// ---------------------------------------------------------------------------
// 5. Pluggable OAuth2 / OIDC: GitHub & Google (76.4)
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct OAuthStartQuery {
    #[serde(default)]
    invite_token: Option<String>,
    #[serde(default)]
    redirect_to: Option<String>,
}

#[derive(Serialize)]
struct OAuthStartResponse {
    authorize_url: String,
    state: String,
}

async fn oauth_start(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    OptionalAuth(opt_auth): OptionalAuth,
    Query(query): Query<OAuthStartQuery>,
) -> ApiResult<Json<OAuthStartResponse>> {
    let provider = provider.to_ascii_lowercase();
    let cfg = oauth_provider_config(&state, &provider)?.clone();

    if let Some(ref auth) = opt_auth
        && !auth.is_human()
    {
        return Err(ApiError::Forbidden(
            "only human principals may link OAuth identities".into(),
        ));
    }

    if let Some(ref target) = query.redirect_to {
        validate_redirect_target(&state, target)?;
    }

    let now_ms = clock::now_ms();
    let invite_token = query.invite_token.filter(|s| !s.trim().is_empty());
    let has_invite = invite_token.is_some();
    let link_principal_id = opt_auth.map(|a| a.principal.id);
    let is_link = link_principal_id.is_some();
    let redirect_to = query.redirect_to;

    let (oauth_state, state_hash) = mint_opaque_secret(24);
    let (pkce_verifier, _) = mint_opaque_secret(32);
    let code_challenge = pkce_s256_challenge(&pkce_verifier);
    let nonce = if provider == "google" {
        Some(mint_opaque_secret(24).0)
    } else {
        None
    };

    let provider_c = provider.clone();
    let nonce_c = nonce.clone();
    state
        .blocking(move |store| {
            let invite_id = if let Some(raw_inv) = invite_token {
                let h = hash_token(raw_inv.trim());
                let Some(inv) = store.get_invite_by_hash(&h, now_ms)? else {
                    tracing::warn!(
                        provider = %provider_c,
                        reason = "invalid_invite_token",
                        "oauth start rejected"
                    );
                    return Err(ApiError::Unauthorized(
                        "invalid, expired, or already-used invite_token".into(),
                    ));
                };
                Some(inv.id)
            } else {
                None
            };
            store.create_oauth_state(
                &state_hash,
                OAuthStateRecord {
                    provider: provider_c,
                    pkce_verifier,
                    nonce: nonce_c,
                    invite_id,
                    link_principal_id,
                    redirect_to,
                    expires_at_ms: now_ms.saturating_add(OAUTH_STATE_TTL_MS),
                },
            )?;
            Ok(())
        })
        .await?;

    tracing::debug!(
        provider = %provider,
        has_invite,
        is_link,
        "oauth authorization started"
    );

    let redirect_uri = format!(
        "{}/v1/auth/oauth/{provider}/callback",
        state.config.public_base_url.trim_end_matches('/')
    );
    let scope = if cfg.scopes.is_empty() {
        if provider == "google" {
            "openid email profile".to_string()
        } else {
            "read:user user:email".to_string()
        }
    } else {
        cfg.scopes.join(" ")
    };

    let sep = if cfg.auth_url.contains('?') { '&' } else { '?' };
    let mut authorize_url = format!(
        "{}{sep}client_id={}&redirect_uri={}&response_type=code&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        cfg.auth_url,
        url_encode(&cfg.client_id),
        url_encode(&redirect_uri),
        url_encode(&scope),
        url_encode(&oauth_state),
        url_encode(&code_challenge),
    );
    if let Some(ref n) = nonce {
        let _ = write!(&mut authorize_url, "&nonce={}", url_encode(n));
    }

    Ok(Json(OAuthStartResponse {
        authorize_url,
        state: oauth_state,
    }))
}

#[derive(Deserialize)]
struct OAuthCallbackParams {
    code: String,
    state: String,
}

#[derive(Serialize)]
struct OAuthCallbackResponse {
    principal: Principal,
    server_role: ServerRole,
    credential: CredentialRecord,
    token: String,
    redirect_to: Option<String>,
}

async fn oauth_callback_get(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(params): Query<OAuthCallbackParams>,
) -> ApiResult<impl IntoResponse> {
    handle_oauth_callback(state, provider, params).await
}

async fn oauth_callback_post(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Json(params): Json<OAuthCallbackParams>,
) -> ApiResult<impl IntoResponse> {
    handle_oauth_callback(state, provider, params).await
}

async fn handle_oauth_callback(
    state: AppState,
    provider: String,
    params: OAuthCallbackParams,
) -> ApiResult<impl IntoResponse> {
    let provider = provider.to_ascii_lowercase();
    let cfg = oauth_provider_config(&state, &provider)?.clone();
    if params.code.trim().is_empty() || params.state.trim().is_empty() {
        return Err(ApiError::BadRequest("code and state are required".into()));
    }

    let now_ms = clock::now_ms();
    let state_hash = hash_token(params.state.trim());
    let provider_state_log = provider.clone();
    let rec = state
        .blocking(move |store| {
            store
                .consume_oauth_state(&state_hash, now_ms)?
                .ok_or_else(|| {
                    tracing::warn!(
                        provider = %provider_state_log,
                        reason = "invalid_or_expired_state",
                        "oauth callback rejected"
                    );
                    ApiError::Unauthorized("invalid, expired, or replayed oauth state".into())
                })
        })
        .await?;

    if rec.provider != provider {
        tracing::warn!(
            provider = %provider,
            expected_provider = %rec.provider,
            reason = "provider_mismatch",
            "oauth callback rejected"
        );
        return Err(ApiError::Unauthorized(
            "oauth state provider mismatch".into(),
        ));
    }

    let redirect_uri = format!(
        "{}/v1/auth/oauth/{provider}/callback",
        state.config.public_base_url.trim_end_matches('/')
    );
    let profile = match state
        .oauth_client
        .exchange_code(
            &provider,
            &cfg,
            params.code.trim(),
            &rec.pkce_verifier,
            &redirect_uri,
            rec.nonce.as_deref(),
        )
        .await
    {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!(
                provider = %provider,
                error = %err,
                "oauth code exchange failed"
            );
            return Err(err);
        }
    };

    let redirect_to = rec.redirect_to.clone();
    let link_pid = rec.link_principal_id;
    let is_link = link_pid.is_some();
    let invite_id = rec.invite_id;
    let provider_log = provider.clone();

    let (principal, server_role, credential, token) = state
        .blocking(move |store| {
            let principal = if let Some(pid) = link_pid {
                if let Some(existing_owner) =
                    store.find_principal_by_external(&provider, &profile.external_user_id)?
                {
                    if existing_owner.id != pid {
                        tracing::warn!(
                            provider = %provider,
                            principal_id = %pid.0,
                            reason = "already_linked",
                            "oauth callback rejected"
                        );
                        return Err(ApiError::Conflict(
                            "external identity is already linked to another principal".into(),
                        ));
                    }
                } else {
                    store.link_external_identity(LinkExternalIdentityInput {
                        principal_id: pid.clone(),
                        provider: provider.clone(),
                        external_user_id: profile.external_user_id.clone(),
                        external_handle: profile.handle_hint.clone(),
                        email: profile.email.clone(),
                        verified: profile.email_verified,
                    })?;
                }
                let p = store.get_principal(&pid)?;
                if !p.active {
                    tracing::warn!(
                        provider = %provider,
                        principal_id = %p.id.0,
                        reason = "principal_inactive",
                        "oauth callback rejected"
                    );
                    return Err(ApiError::Forbidden("principal is inactive".into()));
                }
                p
            } else if let Some(existing) =
                store.find_principal_by_external(&provider, &profile.external_user_id)?
            {
                if !existing.active {
                    tracing::warn!(
                        provider = %provider,
                        principal_id = %existing.id.0,
                        reason = "principal_inactive",
                        "oauth callback rejected"
                    );
                    return Err(ApiError::Forbidden("principal is inactive".into()));
                }
                existing
            } else {
                let existing_humans = count_human_principals(store.as_ref())?;
                let is_first_human = existing_humans == 0;
                if !is_first_human && invite_id.is_none() {
                    tracing::warn!(
                        provider = %provider,
                        reason = "invite_required",
                        "oauth callback rejected"
                    );
                    return Err(ApiError::Forbidden("invite required".into()));
                }

                let invite = if let Some(ref inv_id) = invite_id {
                    let Some(inv) = store.get_invite_by_id(inv_id)? else {
                        tracing::warn!(
                            provider = %provider,
                            invite_id = %inv_id,
                            reason = "invite_not_found",
                            "oauth callback rejected"
                        );
                        return Err(ApiError::Unauthorized("invite not found".into()));
                    };
                    if inv.consumed_at_ms.is_some() || inv.expires_at_ms <= now_ms {
                        tracing::warn!(
                            provider = %provider,
                            invite_id = %inv.id,
                            reason = "invite_expired_or_consumed",
                            "oauth callback rejected"
                        );
                        return Err(ApiError::Unauthorized(
                            "invite already consumed or expired".into(),
                        ));
                    }
                    Some(inv)
                } else {
                    None
                };

                let email_local = profile
                    .email
                    .as_deref()
                    .and_then(|e| e.split('@').next())
                    .filter(|s| !s.is_empty());
                let preferred_hint = invite
                    .as_ref()
                    .and_then(|i| i.suggested_handle.as_deref())
                    .or(profile.handle_hint.as_deref())
                    .or(email_local)
                    .or(Some(profile.display_name.as_str()));
                let handle = pick_available_handle(store.as_ref(), preferred_hint)?;
                let display_name = if profile.display_name.trim().is_empty() {
                    capitalize_handle(&handle)
                } else {
                    profile.display_name.clone()
                };

                let created = store.ensure_principal(EnsurePrincipalInput {
                    kind: PrincipalKind::Human,
                    handle,
                    display_name,
                    owner_principal_id: None,
                    color: None,
                })?;

                if let Some(ref inv) = invite {
                    apply_invite_to_new_principal(
                        store.as_ref(),
                        inv,
                        &created,
                        is_first_human,
                        now_ms,
                    )?;
                } else if is_first_human {
                    store.set_principal_server_role(&created.id, ServerRole::Admin)?;
                }

                store.link_external_identity(LinkExternalIdentityInput {
                    principal_id: created.id.clone(),
                    provider: provider.clone(),
                    external_user_id: profile.external_user_id.clone(),
                    external_handle: profile.handle_hint.clone(),
                    email: profile.email.clone(),
                    verified: profile.email_verified,
                })?;

                created
            };

            let server_role = store.get_principal_server_role(&principal.id)?;
            let (credential, token) = mint_human_credential(
                store.as_ref(),
                &principal.id,
                CredentialKind::WebSession,
                format!("oauth-{provider}"),
                default_human_scopes(),
                WEB_SESSION_TTL,
                now_ms,
            )?;
            Ok((principal, server_role, credential, token))
        })
        .await?;

    tracing::info!(
        provider = %provider_log,
        actor = %format!("@{}", principal.handle),
        principal_id = %principal.id.0,
        credential_id = %credential.id,
        server_role = ?server_role,
        is_link,
        "oauth callback succeeded"
    );

    let headers =
        session_cookie_headers(&token, WEB_SESSION_IDLE_SECS, state.config.secure_cookies);
    Ok((
        StatusCode::OK,
        headers,
        Json(OAuthCallbackResponse {
            principal,
            server_role,
            credential,
            token,
            redirect_to,
        }),
    ))
}

// ---------------------------------------------------------------------------
// 6. Passkeys / WebAuthn Endpoints (76.4)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct StoredPasskeyData {
    alg: String,
    public_key_b64: String,
    rp_id: String,
}

#[derive(Default, Deserialize)]
struct PasskeyRegisterStartReq {
    #[serde(default)]
    invite_token: Option<String>,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

#[derive(Serialize)]
struct PasskeyDescriptor {
    #[serde(rename = "type")]
    cred_type: &'static str,
    id: String,
}

#[derive(Serialize)]
struct PasskeyRp {
    id: String,
    name: &'static str,
}

#[derive(Serialize)]
struct PasskeyUserInfo {
    id: String,
    name: String,
    #[serde(rename = "displayName")]
    display_name: String,
}

#[derive(Serialize)]
struct PasskeyRegisterStartResponse {
    challenge: String,
    rp: PasskeyRp,
    user: PasskeyUserInfo,
    #[serde(rename = "pubKeyCredParams")]
    pub_key_cred_params: Vec<serde_json::Value>,
    #[serde(rename = "excludeCredentials")]
    exclude_credentials: Vec<PasskeyDescriptor>,
    timeout: i64,
}

async fn passkey_register_start(
    State(state): State<AppState>,
    OptionalAuth(opt_auth): OptionalAuth,
    body: Option<Json<PasskeyRegisterStartReq>>,
) -> ApiResult<Json<PasskeyRegisterStartResponse>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let now_ms = clock::now_ms();
    let (challenge_b64, _) = mint_opaque_secret(32);

    let (user_info, exclude_credentials, challenge_entry) = if let Some(auth) = opt_auth {
        if !auth.is_human() {
            return Err(ApiError::Forbidden(
                "only human principals may register passkeys".into(),
            ));
        }
        let pid = auth.principal.id.clone();
        let existing = state
            .blocking(move |store| Ok(store.list_passkeys(&pid)?))
            .await?;
        let exclude = existing
            .into_iter()
            .map(|pk| PasskeyDescriptor {
                cred_type: "public-key",
                id: URL_SAFE_NO_PAD.encode(&pk.credential_id),
            })
            .collect();
        let user_info = PasskeyUserInfo {
            id: URL_SAFE_NO_PAD.encode(auth.principal.id.0.as_bytes()),
            name: auth.principal.handle.clone(),
            display_name: auth.principal.display_name.clone(),
        };
        let entry = PasskeyChallenge {
            challenge_b64: challenge_b64.clone(),
            principal_id: Some(auth.principal.id),
            invite_id: None,
            suggested_handle: None,
            is_registration: true,
            expires_at_ms: now_ms.saturating_add(PASSKEY_CHALLENGE_TTL_MS),
        };
        (user_info, exclude, entry)
    } else if let Some(raw_inv) = req.invite_token.filter(|s| !s.trim().is_empty()) {
        let h = hash_token(raw_inv.trim());
        let invite = state
            .blocking(move |store| {
                store.get_invite_by_hash(&h, now_ms)?.ok_or_else(|| {
                    tracing::warn!(
                        reason = "invalid_invite_token",
                        "passkey registration start rejected"
                    );
                    ApiError::Unauthorized("invalid, expired, or already-used invite_token".into())
                })
            })
            .await?;
        let suggested = match req
            .handle
            .filter(|s| !s.trim().is_empty())
            .or(invite.suggested_handle)
        {
            Some(raw) => Some(validate_human_handle(&raw)?),
            None => None,
        };
        let uname = suggested.clone().unwrap_or_else(|| "new-user".into());
        let display = req
            .display_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| capitalize_handle(&uname));
        let user_info = PasskeyUserInfo {
            id: URL_SAFE_NO_PAD.encode(invite.id.as_bytes()),
            name: uname,
            display_name: display,
        };
        let entry = PasskeyChallenge {
            challenge_b64: challenge_b64.clone(),
            principal_id: None,
            invite_id: Some(invite.id),
            suggested_handle: suggested,
            is_registration: true,
            expires_at_ms: now_ms.saturating_add(PASSKEY_CHALLENGE_TTL_MS),
        };
        (user_info, Vec::new(), entry)
    } else {
        return Err(ApiError::Unauthorized(
            "authentication or valid invite_token required to register a passkey".into(),
        ));
    };

    {
        let mut map = state
            .passkey_challenges
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.expires_at_ms > now_ms);
        map.insert(challenge_b64.clone(), challenge_entry);
    }

    Ok(Json(PasskeyRegisterStartResponse {
        challenge: challenge_b64,
        rp: PasskeyRp {
            id: state.config.webauthn_rp_id.clone(),
            name: "Estado",
        },
        user: user_info,
        pub_key_cred_params: vec![json!({ "type": "public-key", "alg": -8 })],
        exclude_credentials,
        timeout: PASSKEY_CHALLENGE_TTL_MS,
    }))
}

#[derive(Deserialize)]
struct PasskeyRegisterFinishReq {
    challenge: String,
    origin: String,
    #[serde(default)]
    rp_id: Option<String>,
    credential_id_b64: String,
    public_key_b64: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    sign_count: Option<u32>,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

#[derive(Serialize)]
struct PasskeyRegisterFinishResponse {
    credential_id_b64: String,
    name: String,
}

async fn passkey_register_finish(
    State(state): State<AppState>,
    Json(req): Json<PasskeyRegisterFinishReq>,
) -> ApiResult<(StatusCode, Json<PasskeyRegisterFinishResponse>)> {
    let now_ms = clock::now_ms();
    let entry = {
        let mut map = state
            .passkey_challenges
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.expires_at_ms > now_ms);
        map.remove(&req.challenge)
    };
    let Some(entry) = entry else {
        tracing::warn!(
            reason = "invalid_or_expired_challenge",
            "passkey registration rejected"
        );
        return Err(ApiError::Unauthorized(
            "invalid, expired, or already-used passkey challenge".into(),
        ));
    };
    if !entry.is_registration {
        tracing::warn!(
            reason = "wrong_challenge_type",
            "passkey registration rejected"
        );
        return Err(ApiError::Unauthorized(
            "challenge was not issued for registration".into(),
        ));
    }
    if req.origin != state.config.webauthn_rp_origin {
        tracing::warn!(reason = "origin_mismatch", "passkey registration rejected");
        return Err(ApiError::Unauthorized(format!(
            "origin mismatch: expected {}",
            state.config.webauthn_rp_origin
        )));
    }
    if let Some(ref rp) = req.rp_id
        && rp != &state.config.webauthn_rp_id
    {
        tracing::warn!(reason = "rp_id_mismatch", "passkey registration rejected");
        return Err(ApiError::Unauthorized(format!(
            "rp_id mismatch: expected {}",
            state.config.webauthn_rp_id
        )));
    }

    let credential_id = URL_SAFE_NO_PAD
        .decode(req.credential_id_b64.trim())
        .map_err(|_| ApiError::BadRequest("invalid base64url credential_id_b64".into()))?;
    if credential_id.is_empty() {
        return Err(ApiError::BadRequest(
            "credential_id_b64 cannot be empty".into(),
        ));
    }
    let public_key = URL_SAFE_NO_PAD
        .decode(req.public_key_b64.trim())
        .map_err(|_| ApiError::BadRequest("invalid base64url public_key_b64".into()))?;
    if public_key.len() != 32 {
        return Err(ApiError::BadRequest(
            "public_key_b64 must decode to a 32-byte Ed25519 public key".into(),
        ));
    }

    let name = req
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Passkey".into());
    let passkey_json = serde_json::to_string(&StoredPasskeyData {
        alg: "Ed25519".into(),
        public_key_b64: req.public_key_b64.trim().to_string(),
        rp_id: state.config.webauthn_rp_id.clone(),
    })
    .map_err(|e| ApiError::Internal(format!("serialize passkey json: {e}")))?;

    let sign_count = req.sign_count.unwrap_or(0);
    let cred_id_b64 = URL_SAFE_NO_PAD.encode(&credential_id);
    let name_c = name.clone();
    let req_handle = req.handle;
    let req_display = req.display_name;

    let principal_id = state
        .blocking(move |store| {
            let principal_id = if let Some(pid) = entry.principal_id {
                pid
            } else if let Some(inv_id) = entry.invite_id {
                let Some(invite) = store.get_invite_by_id(&inv_id)? else {
                    tracing::warn!(
                        invite_id = %inv_id,
                        reason = "invite_not_found",
                        "passkey registration rejected"
                    );
                    return Err(ApiError::Unauthorized("invite not found".into()));
                };
                if invite.consumed_at_ms.is_some() || invite.expires_at_ms <= now_ms {
                    tracing::warn!(
                        invite_id = %invite.id,
                        reason = "invite_expired_or_consumed",
                        "passkey registration rejected"
                    );
                    return Err(ApiError::Unauthorized(
                        "invite already consumed or expired".into(),
                    ));
                }
                let raw_handle = req_handle
                    .filter(|s| !s.trim().is_empty())
                    .or(entry.suggested_handle)
                    .or(invite.suggested_handle.clone())
                    .ok_or_else(|| {
                        ApiError::BadRequest("handle is required for invited passkey signup".into())
                    })?;
                let handle = validate_human_handle(&raw_handle)?;
                if store.get_principal_by_handle(&handle)?.is_some() {
                    tracing::warn!(
                        invite_id = %invite.id,
                        reason = "handle_taken",
                        "passkey registration rejected"
                    );
                    return Err(ApiError::Conflict(format!(
                        "handle @{handle} is already taken"
                    )));
                }
                let display_name = req_display
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| capitalize_handle(&handle));
                let created = store.ensure_principal(EnsurePrincipalInput {
                    kind: PrincipalKind::Human,
                    handle,
                    display_name,
                    owner_principal_id: None,
                    color: None,
                })?;
                apply_invite_to_new_principal(store.as_ref(), &invite, &created, false, now_ms)?;
                created.id
            } else {
                return Err(ApiError::Internal(
                    "passkey registration challenge missing principal and invite".into(),
                ));
            };

            store.insert_passkey(PasskeyCredential {
                credential_id,
                principal_id: principal_id.clone(),
                name: name_c,
                passkey_json,
                sign_count,
                created_at_ms: now_ms,
                last_used_at_ms: None,
            })?;
            Ok(principal_id)
        })
        .await?;

    tracing::info!(
        principal_id = %principal_id.0,
        passkey_name = %name,
        "passkey registered"
    );

    Ok((
        StatusCode::CREATED,
        Json(PasskeyRegisterFinishResponse {
            credential_id_b64: cred_id_b64,
            name,
        }),
    ))
}

#[derive(Default, Deserialize)]
struct PasskeyLoginStartReq {
    #[serde(default)]
    handle: Option<String>,
}

#[derive(Serialize)]
struct PasskeyLoginStartResponse {
    challenge: String,
    #[serde(rename = "rpId")]
    rp_id: String,
    #[serde(rename = "allowCredentials")]
    allow_credentials: Vec<PasskeyDescriptor>,
    timeout: i64,
}

async fn passkey_login_start(
    State(state): State<AppState>,
    body: Option<Json<PasskeyLoginStartReq>>,
) -> ApiResult<Json<PasskeyLoginStartResponse>> {
    let handle = body
        .and_then(|Json(b)| b.handle)
        .filter(|s| !s.trim().is_empty());
    let now_ms = clock::now_ms();
    let (challenge_b64, _) = mint_opaque_secret(32);

    let (principal_id, allow_credentials) = if let Some(h) = handle {
        state
            .blocking(move |store| {
                let Some(p) = store.get_principal_by_handle(&h)? else {
                    return Ok((None, Vec::new()));
                };
                let keys = store.list_passkeys(&p.id)?;
                let descs = keys
                    .into_iter()
                    .map(|pk| PasskeyDescriptor {
                        cred_type: "public-key",
                        id: URL_SAFE_NO_PAD.encode(&pk.credential_id),
                    })
                    .collect();
                Ok((Some(p.id), descs))
            })
            .await?
    } else {
        (None, Vec::new())
    };

    {
        let mut map = state
            .passkey_challenges
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.expires_at_ms > now_ms);
        map.insert(
            challenge_b64.clone(),
            PasskeyChallenge {
                challenge_b64: challenge_b64.clone(),
                principal_id,
                invite_id: None,
                suggested_handle: None,
                is_registration: false,
                expires_at_ms: now_ms.saturating_add(PASSKEY_CHALLENGE_TTL_MS),
            },
        );
    }

    Ok(Json(PasskeyLoginStartResponse {
        challenge: challenge_b64,
        rp_id: state.config.webauthn_rp_id.clone(),
        allow_credentials,
        timeout: PASSKEY_CHALLENGE_TTL_MS,
    }))
}

#[derive(Deserialize)]
struct PasskeyLoginFinishReq {
    challenge: String,
    origin: String,
    #[serde(default)]
    rp_id: Option<String>,
    credential_id_b64: String,
    signature_b64: String,
    sign_count: u32,
}

async fn passkey_login_finish(
    State(state): State<AppState>,
    Json(req): Json<PasskeyLoginFinishReq>,
) -> ApiResult<impl IntoResponse> {
    let now_ms = clock::now_ms();
    let entry = {
        let mut map = state
            .passkey_challenges
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.expires_at_ms > now_ms);
        map.remove(&req.challenge)
    };
    let Some(entry) = entry else {
        tracing::warn!(
            reason = "invalid_or_expired_challenge",
            "passkey authentication rejected"
        );
        return Err(ApiError::Unauthorized(
            "invalid, expired, or already-used passkey challenge".into(),
        ));
    };
    if entry.is_registration {
        tracing::warn!(
            reason = "wrong_challenge_type",
            "passkey authentication rejected"
        );
        return Err(ApiError::Unauthorized(
            "challenge was not issued for login".into(),
        ));
    }
    if req.origin != state.config.webauthn_rp_origin {
        tracing::warn!(
            reason = "origin_mismatch",
            "passkey authentication rejected"
        );
        return Err(ApiError::Unauthorized(format!(
            "origin mismatch: expected {}",
            state.config.webauthn_rp_origin
        )));
    }
    if let Some(ref rp) = req.rp_id
        && rp != &state.config.webauthn_rp_id
    {
        tracing::warn!(reason = "rp_id_mismatch", "passkey authentication rejected");
        return Err(ApiError::Unauthorized(format!(
            "rp_id mismatch: expected {}",
            state.config.webauthn_rp_id
        )));
    }

    let credential_id = URL_SAFE_NO_PAD
        .decode(req.credential_id_b64.trim())
        .map_err(|_| ApiError::BadRequest("invalid base64url credential_id_b64".into()))?;
    let signature = URL_SAFE_NO_PAD
        .decode(req.signature_b64.trim())
        .map_err(|_| ApiError::BadRequest("invalid base64url signature_b64".into()))?;

    let signed_payload = [req.challenge.as_bytes(), req.origin.as_bytes()].concat();
    let new_sign_count = req.sign_count;
    let expected_rp_id = state.config.webauthn_rp_id.clone();

    let (principal, credential, token) = state
        .blocking(move |store| {
            let Some(passkey) = store.get_passkey(&credential_id)? else {
                tracing::warn!(
                    reason = "unknown_credential",
                    "passkey authentication rejected"
                );
                return Err(ApiError::Unauthorized("unknown passkey credential".into()));
            };
            if let Some(expected_pid) = entry.principal_id
                && passkey.principal_id != expected_pid
            {
                tracing::warn!(
                    principal_id = %passkey.principal_id.0,
                    reason = "principal_mismatch",
                    "passkey authentication rejected"
                );
                return Err(ApiError::Unauthorized(
                    "passkey does not belong to requested principal".into(),
                ));
            }
            let stored: StoredPasskeyData =
                serde_json::from_str(&passkey.passkey_json).map_err(|e| {
                    tracing::error!(
                        principal_id = %passkey.principal_id.0,
                        error = %e,
                        "corrupt passkey metadata"
                    );
                    ApiError::Internal(format!("corrupt passkey metadata: {e}"))
                })?;
            if stored.rp_id != expected_rp_id {
                tracing::warn!(
                    principal_id = %passkey.principal_id.0,
                    reason = "stored_rp_id_mismatch",
                    "passkey authentication rejected"
                );
                return Err(ApiError::Unauthorized("passkey rp_id mismatch".into()));
            }
            let pk_bytes = URL_SAFE_NO_PAD
                .decode(&stored.public_key_b64)
                .map_err(|e| {
                    tracing::error!(
                        principal_id = %passkey.principal_id.0,
                        error = %e,
                        "corrupt passkey public key"
                    );
                    ApiError::Internal(format!("corrupt passkey public key: {e}"))
                })?;
            let verifier = UnparsedPublicKey::new(&ED25519, &pk_bytes);
            if verifier.verify(&signed_payload, &signature).is_err() {
                tracing::warn!(
                    principal_id = %passkey.principal_id.0,
                    reason = "invalid_signature",
                    "passkey authentication rejected"
                );
                return Err(ApiError::Unauthorized("invalid passkey signature".into()));
            }

            if new_sign_count <= passkey.sign_count {
                tracing::warn!(
                    principal_id = %passkey.principal_id.0,
                    stored_sign_count = passkey.sign_count,
                    provided_sign_count = new_sign_count,
                    reason = "sign_count_rollback",
                    "passkey authentication rejected"
                );
                return Err(ApiError::Unauthorized(
                    "passkey sign_count must strictly increase (cloned authenticator rejected)"
                        .into(),
                ));
            }
            store.update_passkey_sign_count(&credential_id, new_sign_count, now_ms)?;

            let principal = store.get_principal(&passkey.principal_id)?;
            if !principal.active {
                tracing::warn!(
                    actor = %format!("@{}", principal.handle),
                    principal_id = %principal.id.0,
                    reason = "principal_inactive",
                    "passkey authentication rejected"
                );
                return Err(ApiError::Forbidden("principal is inactive".into()));
            }
            let (credential, token) = mint_human_credential(
                store.as_ref(),
                &principal.id,
                CredentialKind::WebSession,
                format!("passkey:{}", passkey.name),
                default_human_scopes(),
                WEB_SESSION_TTL,
                now_ms,
            )?;
            Ok((principal, credential, token))
        })
        .await?;

    tracing::info!(
        actor = %format!("@{}", principal.handle),
        principal_id = %principal.id.0,
        credential_id = %credential.id,
        sign_count = new_sign_count,
        "passkey authentication succeeded"
    );

    let headers =
        session_cookie_headers(&token, WEB_SESSION_IDLE_SECS, state.config.secure_cookies);
    Ok((
        StatusCode::OK,
        headers,
        Json(CredentialTokenResponse {
            principal,
            credential,
            token,
        }),
    ))
}

#[derive(Serialize)]
struct PasskeySummary {
    credential_id_b64: String,
    name: String,
    sign_count: u32,
    created_at_ms: i64,
    last_used_at_ms: Option<i64>,
}

async fn list_passkeys(
    State(state): State<AppState>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<PasskeySummary>>> {
    let keys = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), None, Action::ManageOwnCredentials)?;
            Ok(store.list_passkeys(&auth.principal.id)?)
        })
        .await?;

    let summaries = keys
        .into_iter()
        .map(|k| PasskeySummary {
            credential_id_b64: URL_SAFE_NO_PAD.encode(&k.credential_id),
            name: k.name,
            sign_count: k.sign_count,
            created_at_ms: k.created_at_ms,
            last_used_at_ms: k.last_used_at_ms,
        })
        .collect();
    Ok(Json(summaries))
}

async fn delete_passkey(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(credential_id_b64): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let cred_id = URL_SAFE_NO_PAD
        .decode(credential_id_b64.trim())
        .map_err(|_| ApiError::BadRequest("invalid base64url credential_id_b64".into()))?;
    let actor_handle = auth.principal.handle.clone();
    let actor_handle_c = actor_handle.clone();
    let principal_id_log = auth.principal.id.0.clone();

    let deleted = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), None, Action::ManageOwnCredentials)?;
            let Some(existing) = store.get_passkey(&cred_id)? else {
                return Err(ApiError::NotFound("passkey not found".into()));
            };
            if existing.principal_id != auth.principal.id {
                tracing::warn!(
                    actor = %format!("@{actor_handle_c}"),
                    reason = "not_owner",
                    "passkey deletion rejected"
                );
                return Err(ApiError::Forbidden(
                    "cannot delete another principal's passkey".into(),
                ));
            }
            Ok(store.delete_passkey(&cred_id)?)
        })
        .await?;

    tracing::info!(
        actor = %format!("@{actor_handle}"),
        principal_id = %principal_id_log,
        deleted,
        "passkey deleted"
    );

    Ok(Json(json!({
        "deleted": deleted,
        "credential_id_b64": credential_id_b64,
    })))
}
