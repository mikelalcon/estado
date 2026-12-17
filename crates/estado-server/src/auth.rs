//! Axum `AuthContext` extractor, CSRF protection, sliding TTL refresh, and 2-level RBAC guards.

use crate::error::{ApiError, ApiResult};
use crate::state::{AppState, ServerMode};
use crate::tokens::hash_token;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, header};
use estado_core::clock;
use estado_core::domain::{ActorContext, Principal, PrincipalKind};
use estado_core::identity::{AgentRoleProfile, CredentialKind, CredentialRecord, ServerRole};
use estado_core::ids::ProjectId;
use estado_core::rbac::{Action, RbacSubject, is_allowed};
use estado_core::storage::Storage;

pub const SESSION_COOKIE_NAME: &str = "estado_session";
pub const CSRF_HEADER_NAME: &str = "x-estado-csrf";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthTransport {
    Bearer,
    Cookie,
}

#[derive(Clone, Debug)]
pub struct AuthContext {
    pub credential: CredentialRecord,
    pub principal: Principal,
    pub server_role: ServerRole,
    pub transport: AuthTransport,
}

impl AuthContext {
    pub fn actor_context(&self) -> ActorContext {
        ActorContext {
            actor_principal_id: self.principal.id.clone(),
            owner_principal_id: self
                .credential
                .owner_principal_id
                .clone()
                .or_else(|| self.principal.owner_principal_id.clone()),
            credential_id: Some(self.credential.id.clone()),
        }
    }

    /// True iff authenticated as a Human principal holding a human credential (`est_u_` / cookie).
    /// Explicitly returns `false` for `AgentSpawner` (`est_e_`) and all agent credentials (`est_a_`).
    pub fn is_human(&self) -> bool {
        self.principal.kind == PrincipalKind::Human && self.credential.kind.is_human_token()
    }

    pub fn require_server_admin(&self) -> ApiResult<()> {
        if !self.is_human() || self.server_role != ServerRole::Admin {
            return Err(ApiError::Forbidden("server admin role required".into()));
        }
        Ok(())
    }

    /// Evaluate the 2-level RBAC matrix for an action (optionally scoped to `project_id`).
    pub fn authorize(
        &self,
        storage: &dyn Storage,
        project_id: Option<&ProjectId>,
        action: Action,
    ) -> ApiResult<()> {
        // Enforce project pinning on scoped credentials.
        if let Some(pinned) = &self.credential.project_id
            && let Some(target) = project_id
            && pinned != target
        {
            return Err(ApiError::Forbidden(format!(
                "credential is pinned to project {}",
                pinned.0
            )));
        }

        let (project_role, owner_project_role, agent_role) = if let Some(pid) = project_id {
            match self.principal.kind {
                PrincipalKind::Human => {
                    let pr = storage
                        .get_membership(pid, &self.principal.id)?
                        .map(|m| m.role);
                    if self.credential.kind == CredentialKind::AgentPat {
                        (None, pr, Some(AgentRoleProfile::Worker))
                    } else {
                        (pr, pr, None)
                    }
                }
                PrincipalKind::Agent => {
                    let owner_id = self
                        .credential
                        .owner_principal_id
                        .clone()
                        .or_else(|| self.principal.owner_principal_id.clone());
                    let opr = if let Some(oid) = owner_id {
                        storage.get_membership(pid, &oid)?.map(|m| m.role)
                    } else {
                        None
                    };
                    let ar = if let Some(pa) = storage.get_project_agent(pid, &self.principal.id)? {
                        if !pa.active {
                            return Err(ApiError::Forbidden(
                                "agent is not active in this project".into(),
                            ));
                        }
                        Some(pa.role_profile)
                    } else {
                        None
                    };
                    (None, opr, ar)
                }
            }
        } else {
            (None, None, None)
        };

        let subject = RbacSubject {
            principal_kind: self.principal.kind,
            server_role: self.server_role,
            credential_kind: self.credential.kind,
            scopes: self.credential.scopes.clone(),
            project_role,
            owner_project_role,
            agent_role,
        };

        if !is_allowed(&subject, action) {
            return Err(ApiError::Forbidden(format!(
                "action {:?} not permitted for @{}",
                action, self.principal.handle
            )));
        }
        Ok(())
    }
}

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let val = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let tok = val
        .strip_prefix("Bearer ")
        .or_else(|| val.strip_prefix("bearer "))?;
    let trimmed = tok.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn extract_session_cookie(headers: &HeaderMap) -> Option<String> {
    for hdr in headers.get_all(header::COOKIE) {
        let Ok(s) = hdr.to_str() else { continue };
        for part in s.split(';') {
            let part = part.trim();
            if let Some(val) = part.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")) {
                let v = val.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn is_mutating_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn validate_cookie_csrf(headers: &HeaderMap, state: &AppState) -> ApiResult<()> {
    let has_csrf_hdr = headers
        .get(CSRF_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !has_csrf_hdr {
        return Err(ApiError::Forbidden(
            "missing X-Estado-CSRF header on cookie-authenticated mutation".into(),
        ));
    }

    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let allowed = origin == state.config.public_base_url
            || state.config.allowed_origins.iter().any(|o| o == origin);
        if !allowed {
            return Err(ApiError::Forbidden(format!(
                "cross-origin mutation blocked for Origin {origin}"
            )));
        }
    }
    Ok(())
}

impl FromRequestParts<AppState> for AuthContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let (raw_token, transport) = if let Some(tok) = extract_bearer(&parts.headers) {
            (tok, AuthTransport::Bearer)
        } else if let Some(tok) = extract_session_cookie(&parts.headers) {
            (tok, AuthTransport::Cookie)
        } else {
            return Err(ApiError::Unauthorized(
                "missing Bearer token or session cookie".into(),
            ));
        };

        if transport == AuthTransport::Cookie && is_mutating_method(&parts.method) {
            validate_cookie_csrf(&parts.headers, state)?;
        }

        let token_hash = hash_token(&raw_token);
        let now_ms = clock::now_ms();
        let found = state
            .blocking(move |store| Ok(store.authenticate_token(&token_hash, now_ms)?))
            .await?;

        let Some((credential, principal, server_role)) = found else {
            tracing::warn!(transport = ?transport, "authentication rejected: invalid or expired credential");
            return Err(ApiError::Unauthorized(
                "invalid, expired, or revoked credential".into(),
            ));
        };

        if let Some(slot) = parts.extensions.get::<crate::logging::RequestActorSlot>() {
            slot.set(format!("@{}", principal.handle));
        }

        if credential.kind == CredentialKind::LocalAuto
            && state.config.mode != ServerMode::LocalSolo
        {
            return Err(ApiError::Forbidden(
                "local_auto credentials are only valid in local solo mode".into(),
            ));
        }

        // Debounced sliding TTL refresh.
        let debounce_ms = state
            .config
            .sliding_touch_debounce_secs
            .saturating_mul(1000);
        let should_touch = credential
            .last_used_at_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= debounce_ms);
        if should_touch && credential.sliding_ttl_secs > 0 {
            let cid = credential.id.clone();
            let new_idle = now_ms.saturating_add(credential.sliding_ttl_secs.saturating_mul(1000));
            let store = std::sync::Arc::clone(&state.storage);
            tokio::task::spawn_blocking(move || {
                let _ = store.touch_credential(&cid, now_ms, new_idle);
            });
        }

        Ok(AuthContext {
            credential,
            principal,
            server_role,
            transport,
        })
    }
}

/// Optional auth extractor (returns `None` if unauthenticated instead of `401`).
pub struct OptionalAuth(pub Option<AuthContext>);

impl FromRequestParts<AppState> for OptionalAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match AuthContext::from_request_parts(parts, state).await {
            Ok(ctx) => Ok(Self(Some(ctx))),
            Err(ApiError::Unauthorized(_)) => Ok(Self(None)),
            Err(other) => Err(other),
        }
    }
}

/// Format the `Set-Cookie` header value for a web session cookie.
pub fn build_session_cookie(raw_token: &str, max_age_secs: i64, secure: bool) -> String {
    let mut cookie = format!(
        "{SESSION_COOKIE_NAME}={raw_token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

pub fn build_clear_session_cookie(secure: bool) -> String {
    let mut cookie = format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}
