//! Integration tests for Estado v2 Task 101.1 & 101.2:
//! - Hardened `POST /v1/auth/local-bootstrap` (secret required, permanently disabled after setup)
//! - RFC 8628 device flow extensions (`grant_kind: "agent_spawner" | "human_step_up"`, `/device/info`, policy override)
//! - `AgentSpawner` (`est_e_`) hard RBAC ceiling, `SpawnerPolicy` enforcement, auto-slug, initial telemetry
//! - Cascade revocation on `DELETE /v1/credentials/{id}` & `leave_agent` credential revocation
//! - SSE `event: server_shutdown` vs `event: revoked`, `?undelivered_only=true`, and presence coupling
//! - `Project.git_remote` explicit & auto-detected from git `origin` remote

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::clock;
use estado_core::identity::{AgentRoleProfile, PoolMode, SpawnerPolicy};
use estado_core::storage::Storage;
use estado_server::tokens::hash_token;
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;

fn open_temp_storage() -> (tempfile::TempDir, Arc<dyn Storage>) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("estado.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());
    (dir, store)
}

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    if bytes.is_empty() {
        return Value::Null;
    }
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&bytes)))
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req = match body {
        Some(v) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let json = read_json(resp).await;
    (status, json)
}

async fn bootstrap_admin(state: &AppState, app: &axum::Router, handle: &str) -> (String, String) {
    let secret = format!("bootstrap-secret-{handle}");
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token(&secret), clock::now_ms() + 60_000));
    }
    let (status, body) = send_json(
        app,
        Method::POST,
        "/v1/auth/local-bootstrap",
        None,
        Some(json!({ "secret": secret, "handle": handle })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bootstrap failed: {body}");
    (
        body["token"].as_str().unwrap().to_string(),
        body["principal"]["id"].as_str().unwrap().to_string(),
    )
}

// ---------------------------------------------------------------------------
// 1. Hardened `local_bootstrap`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_bootstrap_rejects_missing_wrong_expired_and_post_setup() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(store, ServerConfig::default());
    let app = build_router(state.clone());

    // 1. No staged bootstrap_secret -> 403 Forbidden
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/local-bootstrap",
        None,
        Some(json!({ "handle": "maya" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Expired staged secret -> 403 Forbidden
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token("expired-secret"), clock::now_ms() - 5_000));
    }
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/local-bootstrap",
        None,
        Some(json!({ "secret": "expired-secret", "handle": "maya" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. Stage valid secret: missing or wrong secret -> 403 Forbidden (and secret not consumed!)
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token("valid-secret-123"), clock::now_ms() + 60_000));
    }
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/local-bootstrap",
        None,
        Some(json!({ "handle": "maya" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/local-bootstrap",
        None,
        Some(json!({ "secret": "wrong-secret", "handle": "maya" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 4. Correct secret when human_count == 0 -> 200 OK
    let (st, ok_body) = send_json(
        &app,
        Method::POST,
        "/v1/auth/local-bootstrap",
        None,
        Some(json!({ "secret": "valid-secret-123", "handle": "maya" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ok_body["token"].as_str().unwrap().starts_with("est_u_"));

    // 5. Once human_count > 0, even staging a fresh valid secret MUST return 403 Forbidden!
    {
        let mut guard = state.bootstrap_secret.lock().unwrap();
        *guard = Some((hash_token("second-secret"), clock::now_ms() + 60_000));
    }
    let (st, err_body) = send_json(
        &app,
        Method::POST,
        "/v1/auth/local-bootstrap",
        None,
        Some(json!({ "secret": "second-secret", "handle": "attacker" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(
        err_body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("disabled after initial setup"),
        "unexpected error body: {err_body}"
    );
}

// ---------------------------------------------------------------------------
// 2. Device Flow (`agent_spawner` & `human_step_up`), SpawnerPolicy & Hard RBAC Ceiling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agent_spawner_device_flow_policy_caps_and_hard_rbac_ceiling() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(store, ServerConfig::default());
    let app = build_router(state.clone());
    let (admin_tok, admin_pid) = bootstrap_admin(&state, &app, "maya").await;

    // Create a project as admin
    let (st, proj) = send_json(
        &app,
        Method::POST,
        "/v1/projects",
        Some(&admin_tok),
        Some(json!({
            "slug": "spawner-test",
            "name": "Spawner Test",
            "git_remote": "git@github.com:acme/spawner.git"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pid = proj["id"].as_str().unwrap().to_string();
    assert_eq!(
        proj["git_remote"].as_str(),
        Some("git@github.com:acme/spawner.git")
    );

    // 1. Start device flow for `agent_spawner`
    let initial_policy = SpawnerPolicy {
        allowed_roles: vec![AgentRoleProfile::Worker, AgentRoleProfile::Reviewer],
        allowed_pools: vec![PoolMode::OwnerPool],
        max_session_ttl_secs: 7200,
        max_active_sessions: 2,
    };
    let (st, started) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/start",
        None,
        Some(json!({
            "client_name": "macbook-pro",
            "grant_kind": "agent_spawner",
            "action_hint": "Enroll local coding agents on MacBook Pro",
            "policy": initial_policy,
            "scopes": ["agent:enroll", "project:read", "server:admin", "*"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(started["grant_kind"], "agent_spawner");
    assert!(started["expires_at_ms"].as_i64().unwrap() > clock::now_ms());
    assert_eq!(started["interval_secs"], 5);
    let device_code = started["device_code"].as_str().unwrap().to_string();
    let user_code = started["user_code"].as_str().unwrap().to_string();

    // 2. GET /v1/auth/device/info requires human auth and returns grant_kind + policy + action_hint
    let (st, _) = send_json(
        &app,
        Method::GET,
        &format!("/v1/auth/device/info?user_code={user_code}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, info) = send_json(
        &app,
        Method::GET,
        &format!("/v1/auth/device/info?user_code={user_code}"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(info["grant_kind"], "agent_spawner");
    assert_eq!(
        info["action_hint"],
        "Enroll local coding agents on MacBook Pro"
    );
    assert_eq!(info["status"], "pending");
    assert_eq!(info["policy"]["max_active_sessions"], 2);

    // 3. Human approves with narrowed policy (only Worker allowed!)
    let narrowed_policy = SpawnerPolicy {
        allowed_roles: vec![AgentRoleProfile::Worker],
        allowed_pools: vec![PoolMode::OwnerPool],
        max_session_ttl_secs: 3600,
        max_active_sessions: 2,
    };
    let (st, approved_resp) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/approve",
        Some(&admin_tok),
        Some(json!({
            "user_code": user_code,
            "approve": true,
            "policy": narrowed_policy,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(approved_resp["status"], "approved");

    // 4. Poll mints an `est_e_` AgentSpawner token with sanitized scopes + narrowed policy
    let (st, polled) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/poll",
        None,
        Some(json!({ "device_code": device_code })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(polled["status"], "approved");
    assert_eq!(polled["grant_kind"], "agent_spawner");
    assert_eq!(polled["credential"]["kind"], "agent_spawner");
    assert_eq!(
        polled["credential"]["scopes"],
        json!(["agent:enroll", "project:read"])
    );
    let spawner_tok = polled["token"].as_str().unwrap().to_string();
    let spawner_cred_id = polled["credential"]["id"].as_str().unwrap().to_string();
    assert!(spawner_tok.starts_with("est_e_"));

    // 5. Verify `human_step_up` device flow mints a short 300s `est_u_` token
    let (st, su_start) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/start",
        None,
        Some(json!({
            "client_name": "cli-step-up",
            "grant_kind": "human_step_up",
            "action_hint": "Emergency pause project"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(su_start["grant_kind"], "human_step_up");
    let su_dc = su_start["device_code"].as_str().unwrap().to_string();
    let su_uc = su_start["user_code"].as_str().unwrap().to_string();
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/approve",
        Some(&admin_tok),
        Some(json!({ "user_code": su_uc, "approve": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, su_polled) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/poll",
        None,
        Some(json!({ "device_code": su_dc })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(su_polled["grant_kind"], "human_step_up");
    assert_eq!(su_polled["credential"]["kind"], "user_device");
    assert_eq!(su_polled["credential"]["sliding_ttl_secs"], 300);
    assert!(su_polled["token"].as_str().unwrap().starts_with("est_u_"));

    // 5b. Verify `human_tui_session` device flow mints an 8h sliding / 24h absolute `est_u_` token (#173)
    let (st, tui_start) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/start",
        None,
        Some(json!({
            "client_name": "estado-tui@workstation",
            "grant_kind": "human_tui_session",
            "action_hint": "Reply in room"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tui_start["grant_kind"], "human_tui_session");
    let tui_dc = tui_start["device_code"].as_str().unwrap().to_string();
    let tui_uc = tui_start["user_code"].as_str().unwrap().to_string();
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/approve",
        Some(&admin_tok),
        Some(json!({ "user_code": tui_uc, "approve": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, tui_polled) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/poll",
        None,
        Some(json!({ "device_code": tui_dc })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tui_polled["grant_kind"], "human_tui_session");
    assert_eq!(tui_polled["credential"]["kind"], "user_device");
    assert_eq!(tui_polled["credential"]["sliding_ttl_secs"], 8 * 3600);
    let tui_idle_ms = tui_polled["credential"]["idle_expires_at_ms"]
        .as_i64()
        .unwrap();
    let tui_abs_ms = tui_polled["credential"]["absolute_expires_at_ms"]
        .as_i64()
        .unwrap();
    assert_eq!(
        tui_abs_ms - tui_idle_ms,
        16 * 3600 * 1000,
        "24h absolute - 8h sliding idle should equal 16h"
    );
    assert!(tui_polled["token"].as_str().unwrap().starts_with("est_u_"));

    // 6. `est_e_` CAN read project & enroll agents (with auto-slug, TTL clamping, parent_credential_id, initial telemetry)
    let (st, _) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}"),
        Some(&spawner_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Disallowed role (Reviewer) -> 403
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&spawner_tok),
        Some(json!({ "tool": "claude", "role_profile": "reviewer" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Disallowed pool (SharedPool) -> 403
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&spawner_tok),
        Some(json!({ "tool": "claude", "pool_mode": "shared_pool" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // First auto-join (omitting slug!) -> succeeds with `maya/claude-owl`, TTL clamped to 3600, parent_credential_id set
    let (st, join1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&spawner_tok),
        Some(json!({ "tool": "claude", "ttl_secs": 999_999 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "join1 failed: {join1}");
    let h1 = join1["principal"]["handle"].as_str().unwrap().to_string();
    let a1_pid = join1["principal"]["id"].as_str().unwrap().to_string();
    let a1_tok = join1["token"].as_str().unwrap().to_string();
    assert!(h1.starts_with("maya/claude-"), "got handle {h1}");
    assert_eq!(join1["credential"]["parent_credential_id"], spawner_cred_id);
    assert_eq!(join1["credential"]["sliding_ttl_secs"], 3600);

    // Initial online telemetry written immediately!
    let (st, tel_list) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/telemetry"),
        Some(&spawner_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tel_arr = tel_list.as_array().unwrap();
    assert!(
        tel_arr
            .iter()
            .any(|t| t["principal_id"] == a1_pid && t["presence_state"] == "listening"),
        "expected initial Listening telemetry: {tel_list}"
    );

    // Second auto-join with same tool gets a DIFFERENT collision-free slug!
    let (st, join2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&spawner_tok),
        Some(json!({ "tool": "claude" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let h2 = join2["principal"]["handle"].as_str().unwrap().to_string();
    assert_ne!(h1, h2);
    assert!(h2.starts_with("maya/claude-"));

    // Third join exceeds `max_active_sessions: 2` -> 403 Forbidden!
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&spawner_tok),
        Some(json!({ "tool": "claude" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Leaving agent 1 revokes its `est_a_` session token and frees a slot!
    let (st, leave_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/{a1_pid}/leave"),
        Some(&a1_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(leave_resp["left"], true);
    assert_eq!(leave_resp["revoked_credentials"], 1);

    // Old `est_a_` token is immediately invalid (401)!
    let (st, _) = send_json(&app, Method::GET, "/v1/auth/me", Some(&a1_tok), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 7. HARD RBAC CEILING: `est_e_` MUST get 403 on ALL human-only & work-mutation endpoints!
    let forbidden_calls: Vec<(Method, String, Option<Value>)> = vec![
        // Emergency pause
        (
            Method::POST,
            format!("/v1/projects/{pid}/pause"),
            Some(json!({ "paused": true, "reason": "hack" })),
        ),
        // Sync quarantine
        (
            Method::GET,
            format!("/v1/projects/{pid}/sync/quarantine"),
            None,
        ),
        // Member management
        (
            Method::PUT,
            format!("/v1/projects/{pid}/members/{admin_pid}"),
            Some(json!({ "role": "viewer" })),
        ),
        // Approvals
        (
            Method::POST,
            format!("/v1/projects/{pid}/entities/task/tsk_1/approvals"),
            Some(json!({ "verdict": "approved" })),
        ),
        // Mint agent PAT
        (
            Method::POST,
            "/v1/credentials/agent-token".into(),
            Some(json!({ "name": "escalated" })),
        ),
        // List credentials
        (Method::GET, "/v1/credentials".into(), None),
        // Revoke credential
        (
            Method::DELETE,
            format!("/v1/credentials/{spawner_cred_id}"),
            None,
        ),
        // QR pairing
        (Method::POST, "/v1/auth/pair".into(), Some(json!({}))),
        // Device info / approve
        (
            Method::GET,
            format!("/v1/auth/device/info?user_code={user_code}"),
            None,
        ),
        (
            Method::POST,
            "/v1/auth/device/approve".into(),
            Some(json!({ "user_code": user_code, "approve": true })),
        ),
        // Create project
        (
            Method::POST,
            "/v1/projects".into(),
            Some(json!({ "slug": "rogue", "name": "Rogue" })),
        ),
        // Reassign coordinator
        (
            Method::POST,
            format!("/v1/projects/{pid}/coordinator"),
            Some(json!({ "agent_principal_id": a1_pid })),
        ),
        // Write work item (create task)
        (
            Method::POST,
            format!("/v1/projects/{pid}/tasks"),
            Some(json!({ "title": "unauthorized task" })),
        ),
        // Join analyst
        (
            Method::POST,
            format!("/v1/projects/{pid}/analyst/join"),
            Some(json!({ "slug": "analyst-bot" })),
        ),
        // Push devices
        (Method::GET, "/v1/push/devices".into(), None),
    ];

    for (method, uri, body) in forbidden_calls {
        let (st, resp) = send_json(&app, method.clone(), &uri, Some(&spawner_tok), body).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "est_e_ MUST be 403 Forbidden on {method} {uri}, got {st}: {resp}"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Cascade Revocation of `est_e_` Kills All Child `est_a_` Tokens & SSE Streams
// ---------------------------------------------------------------------------

#[tokio::test]
async fn revoking_spawner_cascade_revokes_children_and_closes_sse_streams() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(store, ServerConfig::default());
    let app = build_router(state.clone());
    let (admin_tok, _) = bootstrap_admin(&state, &app, "maya").await;

    let (st, proj) = send_json(
        &app,
        Method::POST,
        "/v1/projects",
        Some(&admin_tok),
        Some(json!({ "slug": "cascade-proj", "name": "Cascade" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pid = proj["id"].as_str().unwrap().to_string();

    // Mint an `est_e_` spawner via device flow
    let (_, started) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/start",
        None,
        Some(json!({ "client_name": "devbox", "grant_kind": "agent_spawner" })),
    )
    .await;
    let dc = started["device_code"].as_str().unwrap().to_string();
    let uc = started["user_code"].as_str().unwrap().to_string();
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/approve",
        Some(&admin_tok),
        Some(json!({ "user_code": uc, "approve": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, polled) = send_json(
        &app,
        Method::POST,
        "/v1/auth/device/poll",
        None,
        Some(json!({ "device_code": dc })),
    )
    .await;
    let spawner_tok = polled["token"].as_str().unwrap().to_string();
    let spawner_cred_id = polled["credential"]["id"].as_str().unwrap().to_string();

    // Enroll 2 child agents
    let (st, j1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&spawner_tok),
        Some(json!({ "tool": "agy" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tok1 = j1["token"].as_str().unwrap().to_string();

    let (st, j2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&spawner_tok),
        Some(json!({ "tool": "codex" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tok2 = j2["token"].as_str().unwrap().to_string();

    // Open SSE streams for both child agents
    let r1 = app
        .clone()
        .oneshot(
            Request::get(format!("/v1/projects/{pid}/agents/me/stream"))
                .header(header::AUTHORIZATION, format!("Bearer {tok1}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let mut b1 = r1.into_body();
    let _ = tokio::time::timeout(Duration::from_millis(500), b1.frame())
        .await
        .unwrap();

    let r2 = app
        .clone()
        .oneshot(
            Request::get(format!("/v1/projects/{pid}/agents/me/stream"))
                .header(header::AUTHORIZATION, format!("Bearer {tok2}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let mut b2 = r2.into_body();
    let _ = tokio::time::timeout(Duration::from_millis(500), b2.frame())
        .await
        .unwrap();

    // Revoke parent `est_e_` credential -> cascades to both children & closes both streams!
    let t0 = Instant::now();
    let (st, rev) = send_json(
        &app,
        Method::DELETE,
        &format!("/v1/credentials/{spawner_cred_id}"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev["revoked"], true);
    assert_eq!(rev["revoked_children"], 2);
    assert_eq!(rev["closed_streams"], 2);

    // Both streams emit `event: revoked` and hit EOF in <200ms
    for (idx, mut body) in [(1, b1), (2, b2)] {
        let mut saw_revoked = false;
        tokio::time::timeout(Duration::from_millis(200), async {
            while let Some(Ok(frame)) = body.frame().await {
                if let Ok(data) = frame.into_data() {
                    let txt = String::from_utf8_lossy(&data);
                    if txt.contains("event: revoked") {
                        saw_revoked = true;
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("child stream {idx} did not close within 200ms"));
        assert!(saw_revoked, "child stream {idx} missing event: revoked");
    }
    assert!(t0.elapsed() < Duration::from_millis(250));

    // Both child tokens and the parent spawner token are immediately rejected (401)
    for tok in [&spawner_tok, &tok1, &tok2] {
        let (st, _) = send_json(&app, Method::GET, "/v1/auth/me", Some(tok), None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
}

// ---------------------------------------------------------------------------
// 4. SSE `server_shutdown` vs `revoked` & `?undelivered_only=true` + Git Remote Auto-Detect
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sse_server_shutdown_event_and_undelivered_only_prevents_duplicates() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(store, ServerConfig::default());
    let app = build_router(state.clone());
    let (admin_tok, _) = bootstrap_admin(&state, &app, "maya").await;

    // Also verify git_remote auto-detection from a real local temp git repo!
    let repo_dir = tempfile::tempdir().unwrap();
    let git_ok = Command::new("git")
        .current_dir(repo_dir.path())
        .args(["init", "-q"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if git_ok {
        let _ = Command::new("git")
            .current_dir(repo_dir.path())
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/acme/auto-detected.git",
            ])
            .output();
    }

    let (st, proj) = send_json(
        &app,
        Method::POST,
        "/v1/projects",
        Some(&admin_tok),
        Some(json!({
            "slug": "sse-proj",
            "name": "SSE Proj",
            "root_path": repo_dir.path().to_str().unwrap(),
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pid = proj["id"].as_str().unwrap().to_string();
    if git_ok {
        assert_eq!(
            proj["git_remote"].as_str(),
            Some("https://github.com/acme/auto-detected.git")
        );
    }

    // Join an agent
    let (st, joined) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&admin_tok),
        Some(json!({ "slug": "agy-owl", "tool": "agy" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let agent_tok = joined["token"].as_str().unwrap().to_string();

    // Create a thread in #general
    let (_, rooms) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/rooms"),
        Some(&admin_tok),
        None,
    )
    .await;
    let room_id = rooms[0]["id"].as_str().unwrap().to_string();
    let (st, thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms/{room_id}/threads"),
        Some(&admin_tok),
        Some(json!({ "title": "Wakeup test" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // Open agent SSE stream with ?undelivered_only=true
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/v1/projects/{pid}/agents/me/stream?undelivered_only=true"
            ))
            .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body1 = resp.into_body();
    let _ = tokio::time::timeout(Duration::from_millis(500), body1.frame())
        .await
        .unwrap();

    // Send first @mention -> agent receives it and server marks delivered_at_ms
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        Some(&admin_tok),
        Some(json!({ "body": "First ping @agy-owl" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let frame = tokio::time::timeout(Duration::from_millis(500), body1.frame())
        .await
        .expect("first inbox_item must arrive")
        .expect("stream open")
        .expect("valid frame");
    let txt = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
    assert!(txt.contains("event: inbox_item"));
    assert!(txt.contains("First ping @agy-owl"));

    // Allow mark_inbox_delivered spawn_blocking to complete
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Trigger graceful server shutdown -> stream MUST emit `event: server_shutdown`, NOT `event: revoked`!
    state.revocations.shutdown_all();
    let mut saw_shutdown = false;
    let mut saw_revoked = false;
    tokio::time::timeout(Duration::from_millis(200), async {
        while let Some(Ok(frame)) = body1.frame().await {
            if let Ok(data) = frame.into_data() {
                let s = String::from_utf8_lossy(&data);
                if s.contains("event: server_shutdown") {
                    saw_shutdown = true;
                }
                if s.contains("event: revoked") {
                    saw_revoked = true;
                }
            }
        }
    })
    .await
    .expect("SSE stream must close cleanly on shutdown_all");
    assert!(saw_shutdown, "expected event: server_shutdown");
    assert!(
        !saw_revoked,
        "must NOT emit event: revoked on server shutdown"
    );

    // Reconnect with ?undelivered_only=true -> first item (unacked, but delivered!) MUST NOT replay!
    let resp2 = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/v1/projects/{pid}/agents/me/stream?undelivered_only=true"
            ))
            .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let mut body2 = resp2.into_body();
    let _ = tokio::time::timeout(Duration::from_millis(500), body2.frame())
        .await
        .unwrap();

    // No duplicate delivery of "First ping @agy-owl"
    assert!(
        tokio::time::timeout(Duration::from_millis(80), body2.frame())
            .await
            .is_err(),
        "undelivered_only=true must NOT re-emit already-delivered unacked items on reconnect"
    );

    // Send a second @mention -> ONLY the second item arrives!
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        Some(&admin_tok),
        Some(json!({ "body": "Second ping @agy-owl" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let frame2 = tokio::time::timeout(Duration::from_millis(500), body2.frame())
        .await
        .expect("second inbox_item must arrive")
        .expect("stream open")
        .expect("valid frame");
    let txt2 = String::from_utf8(frame2.into_data().unwrap().to_vec()).unwrap();
    assert!(txt2.contains("event: inbox_item"));
    let data_line = txt2
        .lines()
        .find_map(|l| l.strip_prefix("data: "))
        .expect("SSE frame must include data: line");
    let item2: Value = serde_json::from_str(data_line).expect("valid inbox_item JSON");
    assert_eq!(item2["payload"]["body"], "Second ping @agy-owl");
    assert_eq!(
        item2["payload"]["recent_messages"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|m| m["body"].as_str()),
        Some("First ping @agy-owl"),
        "second mention carries prior thread context in recent_messages"
    );
}

#[tokio::test]
async fn agent_presence_goes_offline_on_sse_disconnect_and_server_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("restart.db");
    let store = Arc::new(SqliteStorage::open(&db_path).unwrap());
    let state = AppState::new(store.clone(), ServerConfig::default());
    let app = build_router(state.clone());

    let (admin_tok, _) = bootstrap_admin(&state, &app, "maya").await;
    let (st, proj) = send_json(
        &app,
        Method::POST,
        "/v1/projects",
        Some(&admin_tok),
        Some(json!({ "slug": "presence-test", "name": "Presence Test" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pid = proj["id"].as_str().unwrap().to_string();

    // Join an agent and connect its SSE stream
    let (st, join) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&admin_tok),
        Some(json!({ "tool": "agy", "slug": "agy-owl" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let agent_pid = join["principal"]["id"].as_str().unwrap().to_string();
    let agent_tok = join["token"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/v1/projects/{pid}/agents/me/stream?undelivered_only=true"
            ))
            .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let _ = tokio::time::timeout(Duration::from_millis(500), body.frame())
        .await
        .unwrap();

    // While SSE stream is connected, agent shows `listening`.
    let (st, agents) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/agents"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        agents
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["principal_id"] == agent_pid)
            .unwrap()["telemetry"]["presence_state"],
        "listening"
    );

    // Drop the SSE response body (simulating a killed SSH tunnel / dropped TCP stream).
    drop(body);
    let mut went_offline = false;
    for _ in 0..30 {
        let (_, agents) = send_json(
            &app,
            Method::GET,
            &format!("/v1/projects/{pid}/agents"),
            Some(&admin_tok),
            None,
        )
        .await;
        if agents
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["principal_id"] == agent_pid)
            .unwrap()["telemetry"]["presence_state"]
            == "offline"
        {
            went_offline = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        went_offline,
        "agent must transition to offline as soon as its SSE stream disconnects"
    );

    // Now mark the agent `active` via telemetry, then simulate a full server restart on the same DB.
    let (st, _) = send_json(
        &app,
        Method::PUT,
        &format!("/v1/projects/{pid}/agents/me/telemetry"),
        Some(&agent_tok),
        Some(json!({ "presence_state": "active" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    drop(app);
    drop(state);
    drop(store);

    let restarted_store = Arc::new(SqliteStorage::open(&db_path).unwrap());
    let restarted_app = build_router(AppState::new(restarted_store, ServerConfig::default()));

    // After restart, unreachable agent MUST report `offline` (never stale `active`/`listening`).
    let (st, agents_after_restart) = send_json(
        &restarted_app,
        Method::GET,
        &format!("/v1/projects/{pid}/agents"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        agents_after_restart
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["principal_id"] == agent_pid)
            .unwrap()["telemetry"]["presence_state"],
        "offline",
        "restarted server must reset pre-restart agent presence to offline"
    );
}

#[tokio::test]
async fn role_change_notifies_agent_and_sse_backfill_emits_batch_end() {
    let (_dir, store) = open_temp_storage();
    let state = AppState::new(store, ServerConfig::default());
    let app = build_router(state.clone());
    let (admin_tok, _) = bootstrap_admin(&state, &app, "maya").await;

    let (st, proj) = send_json(
        &app,
        Method::POST,
        "/v1/projects",
        Some(&admin_tok),
        Some(json!({ "slug": "role-notify", "name": "Role Notify" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pid = proj["id"].as_str().unwrap().to_string();

    // Agent joins as reviewer
    let (st, join) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&admin_tok),
        Some(json!({ "tool": "claude", "slug": "claude-owl", "role_profile": "reviewer" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let agent_pid = join["principal"]["id"].as_str().unwrap().to_string();
    let agent_tok = join["token"].as_str().unwrap().to_string();

    // While agent is NOT connected to SSE, change role to coordinator AND assign coordinator
    let (st, _) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/projects/{pid}/agents/{agent_pid}/role"),
        Some(&admin_tok),
        Some(json!({ "role_profile": "coordinator" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/coordinator"),
        Some(&admin_tok),
        Some(json!({ "agent_principal_id": agent_pid, "handoff_note": "You own triage now" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Connect SSE stream -> BOTH items must arrive in order, terminated by `: batch_end`!
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/v1/projects/{pid}/agents/me/stream?undelivered_only=true"
            ))
            .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();

    let mut combined = String::new();
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_millis(500), body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(bytes) = frame.into_data() {
                    combined.push_str(&String::from_utf8_lossy(&bytes));
                    if combined.contains(": batch_end") {
                        break;
                    }
                }
            }
            _ => break,
        }
    }
    assert!(
        combined.contains("agent.role_changed"),
        "expected agent.role_changed in SSE backfill, got: {combined}"
    );
    assert!(
        combined.contains("coordinator.takeover"),
        "expected coordinator.takeover in SSE backfill, got: {combined}"
    );
    assert!(
        combined.contains(": batch_end"),
        "expected : batch_end boundary marker after backfill burst, got: {combined}"
    );
}

#[tokio::test]
async fn deterministic_agent_handles_reconnect_reclaim_and_ghost_reaper() {
    use estado_core::storage::PartyStore as _;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStorage::open(&dir.path().join("reclaim.db")).unwrap());
    let state = AppState::new(store.clone(), ServerConfig::default());
    let app = build_router(state.clone());

    let (admin_tok, _) = bootstrap_admin(&state, &app, "maya").await;
    let (_, proj) = send_json(
        &app,
        Method::POST,
        "/v1/projects",
        Some(&admin_tok),
        Some(json!({ "name": "Reclaim Demo", "slug": "reclaim-demo" })),
    )
    .await;
    let pid = proj["id"].as_str().unwrap();

    // 1. First join in worktree A with session_id "sess-a1" -> deterministic hash-seeded handle.
    let (st, j1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&admin_tok),
        Some(json!({
            "tool": "claude",
            "session_id": "sess-a1",
            "worktree_path": "/work/repo-a"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let h1 = j1["principal"]["handle"].as_str().unwrap().to_string();
    let tok1 = j1["token"].as_str().unwrap().to_string();
    assert!(h1.starts_with("maya/claude-"));
    assert_eq!(j1["reclaimed"], false);

    // 2. 143.1: Re-join with the SAME session_id -> reuses exact handle & revokes old token!
    let (st, j1_re) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&admin_tok),
        Some(json!({
            "tool": "claude",
            "session_id": "sess-a1",
            "worktree_path": "/work/repo-a"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(j1_re["principal"]["handle"], h1);
    assert_eq!(j1_re["reclaimed"], true);
    let tok1_re = j1_re["token"].as_str().unwrap().to_string();
    // Old superseded token is revoked!
    let (st_old, _) = send_json(&app, Method::GET, "/v1/auth/me", Some(&tok1), None).await;
    assert_eq!(st_old, StatusCode::UNAUTHORIZED);
    let (st_new, _) = send_json(&app, Method::GET, "/v1/auth/me", Some(&tok1_re), None).await;
    assert_eq!(st_new, StatusCode::OK);

    // 3. 143.2: Mark agent 1 offline (simulating server restart / disconnect without leave),
    //    then join a NEW session in a DIFFERENT worktree B -> must NOT steal briefly-offline A!
    let _ = store.reset_all_presence_offline();

    let (st, j_b) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&admin_tok),
        Some(json!({
            "tool": "claude",
            "session_id": "sess-b1",
            "worktree_path": "/work/repo-b"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let h_b = j_b["principal"]["handle"].as_str().unwrap().to_string();
    assert_ne!(
        h_b, h1,
        "must not steal briefly-offline agent from different worktree"
    );

    // 4. Now a NEW session joins in the SAME worktree A -> reclaims offline h1 (no duplicate!)
    let (st, j_a2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        Some(&admin_tok),
        Some(json!({
            "tool": "claude",
            "session_id": "sess-a2",
            "worktree_path": "/work/repo-a"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(j_a2["principal"]["handle"], h1);
    assert_eq!(j_a2["reclaimed"], true);

    // Only 2 agents total in roster (h1 and h_b — zero ghost duplicates!).
    let (_, roster) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/agents"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(roster.as_array().unwrap().len(), 2);

    // 5. 143.4: Ghost reaper deactivates non-coordinator agents offline >= 24h while sparing online ones.
    let _ = store.reset_all_presence_offline();
    // Promote h1 to coordinator so it must be spared even when offline > 24h.
    let h1_pid = j_a2["principal"]["id"].as_str().unwrap();
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/coordinator"),
        Some(&admin_tok),
        Some(json!({ "agent_principal_id": h1_pid })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let future_ms = estado_core::clock::now_ms()
        + estado_server::patrol_worker::DEFAULT_GHOST_AGENT_OFFLINE_MS
        + 5_000;
    let reaped = estado_server::patrol_worker::reap_stale_offline_agents_at(
        &state,
        future_ms,
        estado_server::patrol_worker::DEFAULT_GHOST_AGENT_OFFLINE_MS,
    )
    .await;
    assert_eq!(reaped.len(), 1);
    assert_eq!(
        reaped[0].1.len(),
        1,
        "only non-coordinator h_b should be reaped"
    );

    let (_, roster_after) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/agents"),
        Some(&admin_tok),
        None,
    )
    .await;
    let remaining = roster_after.as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["handle"], h1);
}
