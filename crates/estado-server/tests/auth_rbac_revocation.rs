//! Phase 2.2 integration tests: Axum auth middleware, CSRF, RBAC matrix,
//! agent token scope sanitization, and instant (<200ms) SSE stream revocation.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::clock;
use estado_core::domain::{ActorContext, CodeMode, InboundTrustPolicy, PrincipalKind};
use estado_core::identity::{CredentialKind, ProjectRole, ServerRole};
use estado_core::storage::{
    CreateCredentialInput, CreateProjectInput, EnsurePrincipalInput, Storage,
};
use estado_server::tokens::mint_user_token;
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;

fn setup_state() -> (tempfile::TempDir, AppState, String, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());

    let admin = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "mikel".into(),
            display_name: "Mikel".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();
    store
        .set_principal_server_role(&admin.id, ServerRole::Admin)
        .unwrap();

    let viewer = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "guest".into(),
            display_name: "Guest".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();

    let actor = ActorContext::human(admin.id.clone());
    let proj = store
        .create_project(
            &actor,
            CreateProjectInput {
                slug: "demo".into(),
                name: "Demo".into(),
                description: String::new(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &admin.id, ProjectRole::ProjectAdmin)
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &viewer.id, ProjectRole::Viewer)
        .unwrap();

    let now = clock::now_ms();
    let admin_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: admin.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::WebSession,
            token_prefix: admin_tok.prefix,
            token_hash: admin_tok.hash,
            name: "browser".into(),
            scopes: vec!["project:read".into(), "project:write".into()],
            project_id: None,
            session_id: None,
            parent_session_id: None,
            parent_credential_id: None,
            policy_json: None,
            sliding_ttl_secs: 3600,
            idle_expires_at_ms: now + 3_600_000,
            absolute_expires_at_ms: now + 86_400_000,
        })
        .unwrap();

    let viewer_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: viewer.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: viewer_tok.prefix,
            token_hash: viewer_tok.hash,
            name: "phone".into(),
            scopes: vec!["project:read".into()],
            project_id: None,
            session_id: None,
            parent_session_id: None,
            parent_credential_id: None,
            policy_json: None,
            sliding_ttl_secs: 3600,
            idle_expires_at_ms: now + 3_600_000,
            absolute_expires_at_ms: now + 86_400_000,
        })
        .unwrap();

    let state = AppState::new(store, ServerConfig::default());
    (dir, state, proj.id.0, admin_tok.raw, viewer_tok.raw)
}

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn bearer_and_cookie_auth_with_csrf_enforcement() {
    let (_dir, state, _proj_id, admin_tok, _viewer_tok) = setup_state();
    let app = build_router(state);

    // 1. Unauthenticated -> 401
    let resp = app
        .clone()
        .oneshot(Request::get("/v1/auth/me").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Bearer auth -> 200
    let resp = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json(resp).await;
    assert_eq!(body["principal"]["handle"], "mikel");
    assert_eq!(body["server_role"], "admin");

    // 3. Cookie auth on POST without X-Estado-CSRF -> 403 Forbidden
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/credentials/agent-token")
                .header(header::COOKIE, format!("estado_session={admin_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "name": "codex", "scopes": ["project:write", "admin:users"] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 4. Cookie auth on POST with foreign Origin -> 403 Forbidden
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/credentials/agent-token")
                .header(header::COOKIE, format!("estado_session={admin_tok}"))
                .header("x-estado-csrf", "1")
                .header(header::ORIGIN, "https://evil.example")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "name": "codex" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 5. Cookie auth on POST with valid Origin + X-Estado-CSRF -> 201 Created and forbidden scopes stripped!
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/credentials/agent-token")
                .header(header::COOKIE, format!("estado_session={admin_tok}"))
                .header("x-estado-csrf", "1")
                .header(header::ORIGIN, "http://127.0.0.1:7420")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "codex",
                        "scopes": ["project:read", "agent:work", "server:admin", "auth:mint", "project:delete", "*"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = read_json(resp).await;
    assert!(created["token"].as_str().unwrap().starts_with("est_a_"));
    let scopes: Vec<String> = created["credential"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(scopes, vec!["project:read", "agent:work"]);
}

#[tokio::test]
async fn rbac_member_management_and_instant_sse_revocation() {
    let (_dir, state, proj_id, admin_tok, viewer_tok) = setup_state();
    let app = build_router(state.clone());

    // Viewer can read members
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/v1/projects/{proj_id}/members"))
                .header(header::AUTHORIZATION, format!("Bearer {viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Viewer cannot mutate memberships -> 403
    let viewer_me = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let viewer_json = read_json(viewer_me).await;
    let viewer_pid = viewer_json["principal"]["id"].as_str().unwrap().to_string();
    let viewer_cred_id = viewer_json["credential_id"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/v1/projects/{proj_id}/members/{viewer_pid}"))
                .header(header::AUTHORIZATION, format!("Bearer {viewer_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "role": "project_admin" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Register a live SSE stream for the viewer credential and revoke via DELETE /v1/credentials/{id}
    let mut guard = state.revocations.register(
        viewer_cred_id.clone(),
        estado_core::ids::PrincipalId(viewer_pid),
        Some(estado_core::ids::ProjectId(proj_id)),
    );
    assert_eq!(state.revocations.active_stream_count(), 1);

    let t0 = Instant::now();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/v1/credentials/{viewer_cred_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json(resp).await;
    assert_eq!(body["revoked"], true);
    assert_eq!(body["closed_streams"], 1);

    tokio::time::timeout(Duration::from_millis(200), guard.revoked())
        .await
        .expect("revoked SSE stream must close immediately");
    assert!(t0.elapsed() < Duration::from_millis(200));

    // Subsequent call with revoked viewer token MUST return 401
    let resp = app
        .oneshot(
            Request::get("/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
