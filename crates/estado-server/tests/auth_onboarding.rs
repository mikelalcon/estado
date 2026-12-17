//! Phase 2.3 & 2.4 integration tests:
//! 1. Local solo bootstrap (with secret + expiry) & Team-mode rejection
//! 2. 5m single-use QR pairing + SVG + replay rejection + agent forbidden
//! 3. Admin invites (create, preview, single-use accept + project membership auto-grant)
//! 4. RFC 8628 device code flow (pending -> approve -> token -> consumed; denial flow)
//! 5. Mock OAuthProviderClient for GitHub OAuth2 (PKCE) & Google OIDC (PKCE + nonce):
//!    first-user bootstrap, state replay rejection, uninvited Team rejection,
//!    invite onboarding, existing-user re-login, and account linking
//! 6. Passkey WebAuthn register, Ed25519 signature login, monotonic sign_count replay
//!    rejection, and passkey ownership-checked deletion

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use estado_core::clock;
use estado_core::domain::{ActorContext, CodeMode, InboundTrustPolicy};
use estado_core::storage::{CreateProjectInput, Storage};
use estado_server::error::{ApiError, ApiResult};
use estado_server::tokens::{hash_token, pkce_s256_challenge};
use estado_server::{
    AppState, OAuthProviderClient, OAuthProviderConfig, OAuthUserProfile, ServerConfig, ServerMode,
    build_router,
};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

fn open_temp_storage() -> (tempfile::TempDir, Arc<dyn Storage>) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("auth_onboarding.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());
    (dir, store)
}

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "failed to decode json ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

fn has_session_cookie(resp: &axum::response::Response) -> bool {
    resp.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| s.starts_with("estado_session=est_u_") && s.contains("HttpOnly"))
}

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_string());
        }
    }
    None
}

async fn bootstrap_solo_admin(
    state: &AppState,
    app: &axum::Router,
    handle: &str,
) -> (String, String) {
    let secret = format!("test-bootstrap-secret-{handle}");
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token(&secret), clock::now_ms() + 60_000));
    }
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/local-bootstrap")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "secret": secret, "handle": handle }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json(resp).await;
    let token = body["token"].as_str().unwrap().to_string();
    let pid = body["principal"]["id"].as_str().unwrap().to_string();
    (token, pid)
}

// ---------------------------------------------------------------------------
// 1. Local Solo Bootstrap & Team Mode Rejection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_solo_bootstrap_secret_and_team_mode_rejection() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(store, ServerConfig::default());

    // Stage a 60s bootstrap secret (hashed).
    let secret = "one-time-local-secret-42";
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token(secret), clock::now_ms() + 60_000));
    }

    let app = build_router(state.clone());

    // Providers before bootstrap
    let resp = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/providers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let providers = read_json(resp).await;
    assert_eq!(providers["mode"], "local_solo");
    assert_eq!(providers["bootstrap_required"], true);
    assert_eq!(providers["providers"]["local_auto"], true);
    assert_eq!(providers["providers"]["qr_pairing"], true);
    assert_eq!(providers["providers"]["device_code"], true);
    assert_eq!(providers["providers"]["passkey"], true);
    assert_eq!(providers["providers"]["github"], false);
    assert_eq!(providers["providers"]["google"], false);

    // Wrong secret -> 403
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/local-bootstrap")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "secret": "wrong" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Valid secret -> 200 + HttpOnly cookie + Admin role + LocalAuto token
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/local-bootstrap")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "secret": secret, "handle": "maya" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(has_session_cookie(&resp));
    let body = read_json(resp).await;
    assert_eq!(body["principal"]["handle"], "maya");
    assert_eq!(body["server_role"], "admin");
    assert_eq!(body["credential"]["kind"], "local_auto");
    let tok = body["token"].as_str().unwrap().to_string();
    assert!(tok.starts_with("est_u_"));

    // Token works on /v1/auth/me
    let me = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);

    // Subsequent bootstrap after initial setup (even with a newly staged secret) -> 403
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token("post-setup-sec"), clock::now_ms() + 60_000));
    }
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/local-bootstrap")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "secret": "post-setup-sec" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Providers after bootstrap -> bootstrap_required == false
    let resp = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/providers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let providers = read_json(resp).await;
    assert_eq!(providers["bootstrap_required"], false);

    // Team mode rejects local-bootstrap with 403
    let (_dir2, store2) = open_temp_storage();
    let team_cfg = ServerConfig {
        mode: ServerMode::Team,
        ..ServerConfig::default()
    };
    let team_app = build_router(AppState::new(store2, team_cfg));
    let resp = team_app
        .clone()
        .oneshot(
            Request::get("/v1/auth/providers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let tp = read_json(resp).await;
    assert_eq!(tp["mode"], "team");
    assert_eq!(tp["providers"]["local_auto"], false);

    let resp = team_app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/local-bootstrap")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// 2. QR / Device Pairing (Single-Use & Replay Rejection)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn qr_pairing_single_use_exchange_and_replay_rejection() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(store, ServerConfig::default());
    let app = build_router(state.clone());
    let (admin_tok, _) = bootstrap_solo_admin(&state, &app, "maya").await;

    // Mint an agent PAT and ensure agent cannot create pairing codes (403)
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/credentials/agent-token")
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "name": "worker-bot" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let agent_tok = read_json(resp).await["token"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/pair")
                .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Human creates pairing code
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/pair")
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "device_name": "Pixel 9" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let pair = read_json(resp).await;
    let code = pair["code"].as_str().unwrap().to_string();
    let pair_url = pair["pair_url"].as_str().unwrap();
    let qr_svg = pair["qr_svg"].as_str().unwrap();
    assert!(pair_url.contains(&format!("/pair?code={code}")));
    assert!(qr_svg.starts_with("<svg ") && qr_svg.ends_with("</svg>"));
    assert!(pair["expires_at_ms"].as_i64().unwrap() > clock::now_ms());

    // Exchange once -> 200 OK with UserDevice est_u_ token
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/pair/exchange")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "code": code }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let exchanged = read_json(resp).await;
    assert_eq!(exchanged["principal"]["handle"], "maya");
    assert_eq!(exchanged["credential"]["kind"], "user_device");
    assert_eq!(exchanged["credential"]["name"], "Pixel 9");
    let dev_tok = exchanged["token"].as_str().unwrap().to_string();
    assert!(dev_tok.starts_with("est_u_"));

    // Verify paired device token authenticates
    let me = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {dev_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);

    // Replay same pairing code -> 401 Unauthorized
    let replay = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/pair/exchange")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "code": code }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// 3. Admin Invites (Create, Preview, Accept + Project Membership Auto-Grant)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn admin_invite_create_preview_accept_and_membership_grant() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(Arc::clone(&store), ServerConfig::default());
    let app = build_router(state.clone());
    let (admin_tok, admin_pid) = bootstrap_solo_admin(&state, &app, "maya").await;

    let proj = store
        .create_project(
            &ActorContext::human(estado_core::ids::PrincipalId(admin_pid)),
            CreateProjectInput {
                slug: "alpha".into(),
                name: "Alpha".into(),
                description: "test project".into(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();

    // Admin creates invite bound to project
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/invites")
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "server_role": "user",
                        "project_id": proj.id.0,
                        "project_role": "member",
                        "suggested_handle": "alice"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = read_json(resp).await;
    let invite_token = created["invite_token"].as_str().unwrap().to_string();
    assert!(
        created["invite_url"]
            .as_str()
            .unwrap()
            .contains(&invite_token)
    );

    // Preview returns sanitized metadata
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/v1/auth/invites/preview?token={invite_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let preview = read_json(resp).await;
    assert_eq!(preview["server_role"], "user");
    assert_eq!(preview["project_id"], proj.id.0);
    assert_eq!(preview["project_role"], "member");
    assert_eq!(preview["suggested_handle"], "alice");

    // Accept invite -> creates @alice, sets session cookie, grants membership
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/invites/accept")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "token": invite_token, "display_name": "Alice Smith" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(has_session_cookie(&resp));
    let accepted = read_json(resp).await;
    assert_eq!(accepted["principal"]["handle"], "alice");
    assert_eq!(accepted["credential"]["kind"], "web_session");
    let alice_tok = accepted["token"].as_str().unwrap().to_string();
    assert!(alice_tok.starts_with("est_u_"));

    // Verify project membership was auto-granted
    let me = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {alice_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);
    let me_json = read_json(me).await;
    let memberships = me_json["memberships"].as_array().unwrap();
    assert_eq!(memberships.len(), 1);
    assert_eq!(memberships[0]["project_id"], proj.id.0);
    assert_eq!(memberships[0]["role"], "member");

    // Non-admin @alice cannot create invites -> 403
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/invites")
                .header(header::AUTHORIZATION, format!("Bearer {alice_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Replaying invite accept -> 401, preview -> 404
    let replay = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/invites/accept")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "token": invite_token, "handle": "bob" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    let stale_preview = app
        .oneshot(
            Request::get(format!("/v1/auth/invites/preview?token={invite_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale_preview.status(), StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 4. RFC 8628 Device Code Flow (Approve + Consumed + Denial)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rfc8628_device_code_approval_consumption_and_denial() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(store, ServerConfig::default());
    let app = build_router(state.clone());
    let (admin_tok, _) = bootstrap_solo_admin(&state, &app, "maya").await;

    // 1. Start device flow
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/device/start")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "client_name": "macbook-cli" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let started = read_json(resp).await;
    let device_code = started["device_code"].as_str().unwrap().to_string();
    let user_code = started["user_code"].as_str().unwrap().to_string();
    assert_eq!(user_code.len(), 9);
    assert_eq!(started["interval"], 5);
    assert_eq!(started["expires_in"], 600);

    // 2. Poll while pending -> 202 Accepted
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "device_code": device_code }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let pending = read_json(resp).await;
    assert_eq!(pending["status"], "authorization_pending");

    // 3. Human approves device
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/device/approve")
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "user_code": user_code, "approve": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(read_json(resp).await["status"], "approved");

    // 4. Poll returns approved + working est_u_ UserDevice token
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "device_code": device_code }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let approved = read_json(resp).await;
    assert_eq!(approved["status"], "approved");
    assert_eq!(approved["credential"]["kind"], "user_device");
    let cli_tok = approved["token"].as_str().unwrap().to_string();
    assert!(cli_tok.starts_with("est_u_"));

    let me = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {cli_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);

    // 5. Second poll -> 400 already_consumed
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "device_code": device_code }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(resp).await["status"], "already_consumed");

    // 6. Denial flow
    let start2 = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/device/start")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let dc2 = start2["device_code"].as_str().unwrap().to_string();
    let uc2 = start2["user_code"].as_str().unwrap().to_string();

    let deny = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/device/approve")
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "user_code": uc2, "approve": false }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deny.status(), StatusCode::OK);
    assert_eq!(read_json(deny).await["status"], "denied");

    let poll_denied = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "device_code": dc2 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(poll_denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(read_json(poll_denied).await["status"], "access_denied");

    // 7. Unknown device code -> 404
    let unknown = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "device_code": "nonexistent-code" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 5. Mock OAuth2 / OIDC: GitHub (PKCE) & Google (PKCE + nonce)
// ---------------------------------------------------------------------------

struct MockOAuthClient {
    profiles: HashMap<String, OAuthUserProfile>,
    expected_challenges: Mutex<HashMap<String, (String, Option<String>)>>,
}

impl MockOAuthClient {
    fn new(profiles: HashMap<String, OAuthUserProfile>) -> Self {
        Self {
            profiles,
            expected_challenges: Mutex::new(HashMap::new()),
        }
    }

    fn expect_pkce(&self, code: &str, challenge: String, nonce: Option<String>) {
        self.expected_challenges
            .lock()
            .unwrap()
            .insert(code.to_string(), (challenge, nonce));
    }
}

impl OAuthProviderClient for MockOAuthClient {
    fn exchange_code<'a>(
        &'a self,
        provider: &'a str,
        _cfg: &'a OAuthProviderConfig,
        code: &'a str,
        pkce_verifier: &'a str,
        redirect_uri: &'a str,
        expected_nonce: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = ApiResult<OAuthUserProfile>> + Send + 'a>> {
        let computed_challenge = pkce_s256_challenge(pkce_verifier);
        let expected = self.expected_challenges.lock().unwrap().get(code).cloned();
        let profile = self.profiles.get(code).cloned();
        let expected_uri_suffix = format!("/v1/auth/oauth/{provider}/callback");
        let uri_ok = redirect_uri.ends_with(&expected_uri_suffix);
        let provider_s = provider.to_string();
        let nonce_opt = expected_nonce.map(str::to_string);

        Box::pin(async move {
            if !uri_ok {
                return Err(ApiError::BadRequest("unexpected redirect_uri".into()));
            }
            if let Some((exp_challenge, exp_nonce)) = expected {
                if computed_challenge != exp_challenge {
                    return Err(ApiError::Unauthorized("PKCE challenge mismatch".into()));
                }
                if exp_nonce != nonce_opt {
                    return Err(ApiError::Unauthorized("OIDC nonce mismatch".into()));
                }
            }
            let prof = profile.ok_or_else(|| {
                ApiError::Unauthorized(format!("unknown mock auth code for {provider_s}"))
            })?;
            if prof.provider != provider_s {
                return Err(ApiError::Unauthorized("provider mismatch".into()));
            }
            Ok(prof)
        })
    }
}

#[tokio::test]
async fn oauth_github_pkce_and_google_oidc_full_lifecycle() {
    let (_dir, store) = open_temp_storage();

    let mut profiles = HashMap::new();
    profiles.insert(
        "gh-admin-code".to_string(),
        OAuthUserProfile {
            provider: "github".into(),
            external_user_id: "gh_1001".into(),
            handle_hint: Some("Maya-Dev".into()),
            display_name: "Maya Dev".into(),
            email: Some("maya@example.com".into()),
            email_verified: true,
            avatar_url: None,
        },
    );
    profiles.insert(
        "google-uninvited".to_string(),
        OAuthUserProfile {
            provider: "google".into(),
            external_user_id: "sub_9999".into(),
            handle_hint: Some("stranger".into()),
            display_name: "Stranger".into(),
            email: Some("stranger@example.com".into()),
            email_verified: true,
            avatar_url: None,
        },
    );
    profiles.insert(
        "google-invited".to_string(),
        OAuthUserProfile {
            provider: "google".into(),
            external_user_id: "sub_2002".into(),
            handle_hint: Some("Carol.Smith".into()),
            display_name: "Carol Smith".into(),
            email: Some("carol@example.com".into()),
            email_verified: true,
            avatar_url: None,
        },
    );
    profiles.insert(
        "gh-link-carol".to_string(),
        OAuthUserProfile {
            provider: "github".into(),
            external_user_id: "gh_2002".into(),
            handle_hint: Some("carol-gh".into()),
            display_name: "Carol GH".into(),
            email: Some("carol@example.com".into()),
            email_verified: true,
            avatar_url: None,
        },
    );

    let mock_client = Arc::new(MockOAuthClient::new(profiles));
    let cfg = ServerConfig {
        mode: ServerMode::Team,
        github_oauth: Some(OAuthProviderConfig {
            client_id: "gh-client".into(),
            client_secret: "gh-secret".into(),
            auth_url: "https://github.com/login/oauth/authorize".into(),
            token_url: "https://github.com/login/oauth/access_token".into(),
            userinfo_url: "https://api.github.com/user".into(),
            scopes: vec!["read:user".into(), "user:email".into()],
        }),
        google_oauth: Some(OAuthProviderConfig {
            client_id: "google-client".into(),
            client_secret: "google-secret".into(),
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            userinfo_url: "https://openidconnect.googleapis.com/v1/userinfo".into(),
            scopes: vec!["openid".into(), "email".into(), "profile".into()],
        }),
        ..ServerConfig::default()
    };

    let state = AppState::new(Arc::clone(&store), cfg).with_oauth_client(mock_client.clone());
    let app = build_router(state);

    // Providers report github + google enabled
    let providers = read_json(
        app.clone()
            .oneshot(
                Request::get("/v1/auth/providers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(providers["providers"]["github"], true);
    assert_eq!(providers["providers"]["google"], true);

    // 1. First-user bootstrap via GitHub OAuth2 PKCE
    let start = read_json(
        app.clone()
            .oneshot(
                Request::get("/v1/auth/oauth/github/start")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let gh_state = start["state"].as_str().unwrap().to_string();
    let gh_auth_url = start["authorize_url"].as_str().unwrap();
    let gh_challenge = extract_query_param(gh_auth_url, "code_challenge").unwrap();
    assert_eq!(
        extract_query_param(gh_auth_url, "code_challenge_method").as_deref(),
        Some("S256")
    );
    assert!(extract_query_param(gh_auth_url, "nonce").is_none());
    mock_client.expect_pkce("gh-admin-code", gh_challenge, None);

    let cb = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/oauth/github/callback")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "code": "gh-admin-code", "state": gh_state }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cb.status(), StatusCode::OK);
    assert!(has_session_cookie(&cb));
    let cb_json = read_json(cb).await;
    assert_eq!(cb_json["principal"]["handle"], "maya-dev");
    assert_eq!(cb_json["server_role"], "admin");
    let admin_tok = cb_json["token"].as_str().unwrap().to_string();
    let admin_pid = cb_json["principal"]["id"].as_str().unwrap().to_string();

    // 2. Replaying the same OAuth state -> 401
    let replay = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/oauth/github/callback")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "code": "gh-admin-code", "state": gh_state }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    // 3. Uninvited Google user in Team mode -> 403 Forbidden
    let g_start = read_json(
        app.clone()
            .oneshot(
                Request::get("/v1/auth/oauth/google/start")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let g_state = g_start["state"].as_str().unwrap().to_string();
    let g_url = g_start["authorize_url"].as_str().unwrap();
    let g_challenge = extract_query_param(g_url, "code_challenge").unwrap();
    let g_nonce = extract_query_param(g_url, "nonce").unwrap();
    mock_client.expect_pkce("google-uninvited", g_challenge, Some(g_nonce));

    let uninvited = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/v1/auth/oauth/google/callback?code=google-uninvited&state={g_state}"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(uninvited.status(), StatusCode::FORBIDDEN);

    // 4. Invited user onboarding via Google OIDC (PKCE + nonce + project membership)
    let proj = store
        .create_project(
            &ActorContext::human(estado_core::ids::PrincipalId(admin_pid)),
            CreateProjectInput {
                slug: "team-proj".into(),
                name: "Team Project".into(),
                description: String::new(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();

    let inv_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/invites")
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "server_role": "user",
                        "project_id": proj.id.0,
                        "project_role": "member"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(inv_resp.status(), StatusCode::CREATED);
    let invite_token = read_json(inv_resp).await["invite_token"]
        .as_str()
        .unwrap()
        .to_string();

    let inv_start = read_json(
        app.clone()
            .oneshot(
                Request::get(format!(
                    "/v1/auth/oauth/google/start?invite_token={invite_token}&redirect_to=/board"
                ))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let inv_state = inv_start["state"].as_str().unwrap().to_string();
    let inv_url = inv_start["authorize_url"].as_str().unwrap();
    let inv_challenge = extract_query_param(inv_url, "code_challenge").unwrap();
    let inv_nonce = extract_query_param(inv_url, "nonce").unwrap();
    mock_client.expect_pkce("google-invited", inv_challenge, Some(inv_nonce));

    let carol_cb = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/oauth/google/callback")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "code": "google-invited", "state": inv_state }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(carol_cb.status(), StatusCode::OK);
    assert!(has_session_cookie(&carol_cb));
    let carol_json = read_json(carol_cb).await;
    assert_eq!(carol_json["principal"]["handle"], "carol-smith");
    assert_eq!(carol_json["server_role"], "user");
    assert_eq!(carol_json["redirect_to"], "/board");
    let carol_pid = carol_json["principal"]["id"].as_str().unwrap().to_string();
    let carol_tok = carol_json["token"].as_str().unwrap().to_string();

    // 5. Existing user re-login via Google OIDC (no invite needed!)
    let relogin_start = read_json(
        app.clone()
            .oneshot(
                Request::get("/v1/auth/oauth/google/start")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let relogin_state = relogin_start["state"].as_str().unwrap().to_string();
    let relogin_url = relogin_start["authorize_url"].as_str().unwrap();
    mock_client.expect_pkce(
        "google-invited",
        extract_query_param(relogin_url, "code_challenge").unwrap(),
        extract_query_param(relogin_url, "nonce"),
    );

    let relogin = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/oauth/google/callback")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "code": "google-invited", "state": relogin_state }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(relogin.status(), StatusCode::OK);
    assert_eq!(read_json(relogin).await["principal"]["id"], carol_pid);

    // 6. Account linking: Carol (authenticated) links GitHub to her existing account
    let link_start = read_json(
        app.clone()
            .oneshot(
                Request::get("/v1/auth/oauth/github/start")
                    .header(header::AUTHORIZATION, format!("Bearer {carol_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let link_state = link_start["state"].as_str().unwrap().to_string();
    let link_url = link_start["authorize_url"].as_str().unwrap();
    mock_client.expect_pkce(
        "gh-link-carol",
        extract_query_param(link_url, "code_challenge").unwrap(),
        None,
    );

    let linked = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/oauth/github/callback")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "code": "gh-link-carol", "state": link_state }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(linked.status(), StatusCode::OK);
    assert_eq!(read_json(linked).await["principal"]["id"], carol_pid);
}

// ---------------------------------------------------------------------------
// 6. Passkey Registration, Ed25519 Login, Monotonic sign_count & Deletion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn passkey_register_ed25519_login_sign_count_replay_and_delete() {
    let (_dir, store) = open_temp_storage();
    let cfg = ServerConfig::default();
    let origin = cfg.webauthn_rp_origin.clone();
    let rp_id = cfg.webauthn_rp_id.clone();
    let state = AppState::new(store, cfg);
    let app = build_router(state.clone());
    let (admin_tok, _) = bootstrap_solo_admin(&state, &app, "maya").await;

    // Also create a second user to verify cross-user passkey deletion is rejected (403)
    let inv = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/invites")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "suggested_handle": "bob" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let bob_tok = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/invites/accept")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "token": inv["invite_token"] }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Generate Ed25519 keypair
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let keypair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let public_key_b64 = URL_SAFE_NO_PAD.encode(keypair.public_key().as_ref());
    let cred_id_b64 = URL_SAFE_NO_PAD.encode(b"passkey-cred-id-001");

    // 1. Register start -> wrong origin rejected (401)
    let start_bad = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/passkey/register/start")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let bad_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/passkey/register/finish")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "challenge": start_bad["challenge"],
                        "origin": "https://phishing.example",
                        "credential_id_b64": cred_id_b64,
                        "public_key_b64": public_key_b64,
                        "name": "MacBook Touch ID"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::UNAUTHORIZED);

    // 2. Register start + finish validly
    let start_ok = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/passkey/register/start")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(start_ok["rp"]["id"], rp_id);
    assert_eq!(start_ok["user"]["name"], "maya");

    let finish_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/passkey/register/finish")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "challenge": start_ok["challenge"],
                        "origin": origin,
                        "rp_id": rp_id,
                        "credential_id_b64": cred_id_b64,
                        "public_key_b64": public_key_b64,
                        "name": "MacBook Touch ID",
                        "sign_count": 0
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(finish_ok.status(), StatusCode::CREATED);
    let fin = read_json(finish_ok).await;
    assert_eq!(fin["credential_id_b64"], cred_id_b64);
    assert_eq!(fin["name"], "MacBook Touch ID");

    // 3. List passkeys shows registered key
    let list = read_json(
        app.clone()
            .oneshot(
                Request::get("/v1/auth/passkeys")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["credential_id_b64"], cred_id_b64);

    // Helper for passkey login attempt
    let do_login = |app: axum::Router,
                    sign_count: u32,
                    corrupt_sig: bool,
                    origin: String,
                    cred_id_b64: String,
                    pkcs8_bytes: Vec<u8>| async move {
        let lstart = read_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/v1/auth/passkey/login/start")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "handle": "maya" }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let challenge = lstart["challenge"].as_str().unwrap().to_string();
        assert_eq!(lstart["allowCredentials"][0]["id"], cred_id_b64);
        let kp = Ed25519KeyPair::from_pkcs8(&pkcs8_bytes).unwrap();
        let msg = [challenge.as_bytes(), origin.as_bytes()].concat();
        let mut sig = kp.sign(&msg).as_ref().to_vec();
        if corrupt_sig {
            sig[0] ^= 0xFF;
        }
        let sig_b64 = URL_SAFE_NO_PAD.encode(&sig);
        app.oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/passkey/login/finish")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "challenge": challenge,
                        "origin": origin,
                        "credential_id_b64": cred_id_b64,
                        "signature_b64": sig_b64,
                        "sign_count": sign_count
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap()
    };

    // 4. Valid Ed25519 login with sign_count = 1 -> 200 OK + session cookie + working token
    let resp = do_login(
        app.clone(),
        1,
        false,
        origin.clone(),
        cred_id_b64.clone(),
        pkcs8.as_ref().to_vec(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(has_session_cookie(&resp));
    let login_json = read_json(resp).await;
    assert_eq!(login_json["principal"]["handle"], "maya");
    let pk_tok = login_json["token"].as_str().unwrap().to_string();
    assert!(pk_tok.starts_with("est_u_"));

    let me = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {pk_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);

    // 5. Monotonic sign_count replay rejection: sign_count = 1 (<= stored 1) -> 401
    let replay = do_login(
        app.clone(),
        1,
        false,
        origin.clone(),
        cred_id_b64.clone(),
        pkcs8.as_ref().to_vec(),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    // 6. Corrupted Ed25519 signature -> 401
    let bad_sig = do_login(
        app.clone(),
        2,
        true,
        origin.clone(),
        cred_id_b64.clone(),
        pkcs8.as_ref().to_vec(),
    )
    .await;
    assert_eq!(bad_sig.status(), StatusCode::UNAUTHORIZED);

    // 7. Advancing sign_count = 2 -> 200 OK
    let ok2 = do_login(
        app.clone(),
        2,
        false,
        origin.clone(),
        cred_id_b64.clone(),
        pkcs8.as_ref().to_vec(),
    )
    .await;
    assert_eq!(ok2.status(), StatusCode::OK);

    // 8. Another user (@bob) cannot delete @maya's passkey -> 403
    let cross_del = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/v1/auth/passkeys/{cred_id_b64}"))
                .header(header::AUTHORIZATION, format!("Bearer {bob_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_del.status(), StatusCode::FORBIDDEN);

    // 9. Owner deletes passkey -> 200 OK and list becomes empty
    let del = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/v1/auth/passkeys/{cred_id_b64}"))
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    assert_eq!(read_json(del).await["deleted"], true);

    let list_after = read_json(
        app.oneshot(
            Request::get("/v1/auth/passkeys")
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(list_after.as_array().unwrap().len(), 0);
}

// ---------------------------------------------------------------------------
// 7. Team Mode First-Boot Admin Bootstrap & Post-Setup Lockout (#125)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn team_mode_first_boot_admin_bootstrap_and_post_setup_lockout() {
    let (_dir, store) = open_temp_storage();
    let cfg = ServerConfig {
        mode: ServerMode::Team,
        public_base_url: "https://estado.exe.xyz".into(),
        allowed_origins: vec!["https://estado.exe.xyz".into()],
        webauthn_rp_id: "estado.exe.xyz".into(),
        webauthn_rp_origin: "https://estado.exe.xyz".into(),
        secure_cookies: true,
        ..ServerConfig::default()
    };
    let state = AppState::new(store, cfg);
    let app = build_router(state.clone());

    // 1. Without a staged secret, Team bootstrap is rejected (403).
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/local-bootstrap")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "handle": "admin" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 2. Stage a valid single-use bootstrap secret when existing_humans == 0 -> succeeds!
    let secret = "team-first-boot-secret-99";
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token(secret), clock::now_ms() + 60_000));
    }
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/local-bootstrap")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "secret": secret, "handle": "maya" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie_hdr = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("estado_session=est_u_"))
        .expect("should set Secure HttpOnly session cookie");
    assert!(cookie_hdr.contains("HttpOnly") && cookie_hdr.contains("Secure"));
    let body = read_json(resp).await;
    assert_eq!(body["principal"]["handle"], "maya");
    assert_eq!(body["server_role"], "admin");
    assert_eq!(body["credential"]["kind"], "web_session");
    let tok = body["token"].as_str().unwrap().to_string();
    assert!(tok.starts_with("est_u_"));

    // 3. The bootstrapped Team Admin token works on /v1/auth/me (not rejected as local_auto).
    let me = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);
    let me_body = read_json(me).await;
    assert_eq!(me_body["principal"]["handle"], "maya");
    assert_eq!(me_body["server_role"], "admin");

    // 4. Once 1 human exists, even staging a fresh secret MUST reject with 403!
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token("second-team-secret"), clock::now_ms() + 60_000));
    }
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/local-bootstrap")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "secret": "second-team-secret", "handle": "intruder" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// 8. Unified 1-Scan Pair Payload & Inline SVG QR (#126)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pair_endpoint_supports_lan_tls_public_https_and_localhost_hint() {
    let fp = "ab".repeat(32);

    // Case 1: LAN TLS configured -> estado://pair?addr=...&fp=...&code=...&name=...
    {
        let (_dir, store) = open_temp_storage();
        let lan_setup = estado_server::tls_serve::LanTlsSetup {
            bind_addr: "0.0.0.0:7422".parse().unwrap(),
            fingerprint: fp.clone(),
            urls: vec![
                "https://127.0.0.1:7422".into(),
                "https://192.168.1.42:7422".into(),
                "https://100.64.0.9:7422".into(),
            ],
            pair_url: estado_server::tls_serve::build_pair_url(
                &["192.168.1.42:7422".into(), "100.64.0.9:7422".into()],
                &fp,
                Some("studio-mac"),
            ),
            qr_ascii: String::new(),
        };
        let cfg = ServerConfig {
            public_base_url: "http://127.0.0.1:7421".into(),
            lan_tls_setup: Some(lan_setup),
            ..ServerConfig::default()
        };
        let state = AppState::new(store, cfg);
        let app = build_router(state.clone());
        let (admin_tok, _) = bootstrap_solo_admin(&state, &app, "maya").await;

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/pair")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "device_name": "Pixel 9" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let pair = read_json(resp).await;
        let code = pair["code"].as_str().unwrap();
        assert_eq!(pair["pair_code"].as_str().unwrap(), code);
        assert_eq!(pair["lan_tls_enabled"], true);
        assert_eq!(pair["public_https_enabled"], false);
        assert!(pair["pairing_hint"].is_null());

        let pair_url = pair["pair_url"].as_str().unwrap();
        assert!(pair_url.starts_with("estado://pair?"), "got {pair_url}");
        assert!(
            pair_url.contains("addr=192.168.1.42:7422"),
            "got {pair_url}"
        );
        assert!(pair_url.contains("addr=100.64.0.9:7422"), "got {pair_url}");
        assert!(
            !pair_url.contains("127.0.0.1"),
            "loopback should be omitted when LAN addr exists: {pair_url}"
        );
        assert!(pair_url.contains(&format!("fp={fp}")), "got {pair_url}");
        assert!(pair_url.contains(&format!("code={code}")), "got {pair_url}");
        assert!(pair_url.contains("name=studio-mac"), "got {pair_url}");

        let (parsed_url, parsed_fp, parsed_name) =
            estado_client::v2::parse_pair_login_url(pair_url)
                .unwrap()
                .expect("should parse as estado://pair URI");
        assert_eq!(parsed_url, "https://192.168.1.42:7422");
        assert_eq!(parsed_fp, fp);
        assert_eq!(parsed_name.as_deref(), Some("studio-mac"));

        let qr_svg = pair["qr_svg"].as_str().unwrap();
        assert!(qr_svg.starts_with("<svg ") && qr_svg.ends_with("</svg>"));
    }

    // Case 2: Public HTTPS (--public-url https://estado.exe.xyz) without LAN TLS
    {
        let (_dir, store) = open_temp_storage();
        let cfg = ServerConfig {
            public_base_url: "https://estado.exe.xyz".into(),
            secure_cookies: true,
            lan_tls_setup: None,
            ..ServerConfig::default()
        };
        let state = AppState::new(store, cfg);
        let app = build_router(state.clone());
        let (admin_tok, _) = bootstrap_solo_admin(&state, &app, "maya").await;

        let resp = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/pair")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let pair = read_json(resp).await;
        let code = pair["pair_code"].as_str().unwrap();
        assert_eq!(pair["code"].as_str().unwrap(), code);
        assert_eq!(
            pair["pair_url"].as_str().unwrap(),
            format!("https://estado.exe.xyz/pair?code={code}")
        );
        assert_eq!(pair["lan_tls_enabled"], false);
        assert_eq!(pair["public_https_enabled"], true);
        assert!(pair["pairing_hint"].is_null());
        let qr_svg = pair["qr_svg"].as_str().unwrap();
        assert!(qr_svg.starts_with("<svg ") && qr_svg.ends_with("</svg>"));
    }

    // Case 3: Localhost HTTP only -> pairing_hint instructs user to use --lan or --public-url
    {
        let (_dir, store) = open_temp_storage();
        let cfg = ServerConfig {
            public_base_url: "http://127.0.0.1:7421".into(),
            lan_tls_setup: None,
            ..ServerConfig::default()
        };
        let state = AppState::new(store, cfg);
        let app = build_router(state.clone());
        let (admin_tok, _) = bootstrap_solo_admin(&state, &app, "maya").await;

        let resp = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/pair")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let pair = read_json(resp).await;
        let code = pair["pair_code"].as_str().unwrap();
        assert_eq!(
            pair["pair_url"].as_str().unwrap(),
            format!("http://127.0.0.1:7421/pair?code={code}")
        );
        assert_eq!(pair["lan_tls_enabled"], false);
        assert_eq!(pair["public_https_enabled"], false);
        let hint = pair["pairing_hint"]
            .as_str()
            .expect("localhost-only server should include pairing_hint");
        assert!(
            hint.contains("--lan") && hint.contains("--public-url"),
            "{hint}"
        );
    }
}
