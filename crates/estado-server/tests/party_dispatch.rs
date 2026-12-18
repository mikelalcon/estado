//! Phase 2.5–2.8 integration tests:
//! - BYOA join (`@owner/<slug>` namespace, `owner_pool` default, `subagent_ro` isolation)
//! - Owner pool isolation vs shared pool, quota-floor gating & hybrid dispatch recommendation
//! - Pull-mode `POST /tasks/next`, atomic lease contention (`409`), renew, handoff & lease sweeper
//! - Ephemeral telemetry (`PUT /agents/me/telemetry`) with ZERO rows written to `events`
//! - Human-only Coordinator assignment & clean handoff (`step_down` + `takeover` inbox items)
//! - Coordinator Patrol 0-token quiet-skip vs anomaly detection (`<= 2048` byte `patrol_digest`)

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::clock;
use estado_core::domain::{
    ActorContext, CodeMode, InboundTrustPolicy, PrincipalKind, TaskSize, TaskStatus,
};
use estado_core::identity::{CredentialKind, ProjectRole, ServerRole};
use estado_core::ids::{PrincipalId, ProjectId, TaskId};
use estado_core::patrol::{MAX_PATROL_DIGEST_BYTES, PatrolThresholds};
use estado_core::storage::{
    AskQuestionInput, CreateCredentialInput, CreateProjectInput, CreateTaskInput,
    EnsurePrincipalInput, Storage, TaskTransition,
};
use estado_server::patrol_worker::{
    run_lease_sweep_at, run_lease_sweep_once, run_patrol_for_project_at, run_patrol_sweep_once,
};
use estado_server::tokens::mint_user_token;
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct TestFixture {
    _dir: tempfile::TempDir,
    state: AppState,
    project_id: ProjectId,
    maya_id: PrincipalId,
    maya_tok: String,
    john_id: PrincipalId,
    john_tok: String,
}

fn setup_fixture() -> TestFixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("party_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());

    let maya = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "maya".into(),
            display_name: "Maya".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();
    store
        .set_principal_server_role(&maya.id, ServerRole::Admin)
        .unwrap();

    let john = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "john".into(),
            display_name: "John".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();

    let actor = ActorContext::human(maya.id.clone());
    let proj = store
        .create_project(
            &actor,
            CreateProjectInput {
                slug: "estado-party".into(),
                name: "Estado Party".into(),
                description: String::new(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &maya.id, ProjectRole::ProjectAdmin)
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &john.id, ProjectRole::Member)
        .unwrap();

    let now = clock::now_ms();
    let maya_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: maya.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: maya_tok.prefix,
            token_hash: maya_tok.hash,
            name: "maya-cli".into(),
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

    let john_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: john.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: john_tok.prefix,
            token_hash: john_tok.hash,
            name: "john-cli".into(),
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

    let state = AppState::new(store, ServerConfig::default());
    TestFixture {
        _dir: dir,
        state,
        project_id: proj.id,
        maya_id: maya.id,
        maya_tok: maya_tok.raw,
        john_id: john.id,
        john_tok: john_tok.raw,
    }
}

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: &str,
    body: Value,
) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, read_json(resp).await)
}

async fn send_get(app: &axum::Router, uri: &str, bearer: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(uri)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, read_json(resp).await)
}

#[tokio::test]
async fn byoa_join_namespace_default_pool_and_subagent_ro_isolation() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // 1. Slug with '/' attempting namespace spoofing MUST be rejected (400 Bad Request)
    let (status, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({ "slug": "john/spoofed" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 2. Normal BYOA join enforces @maya/<slug> and defaults to owner_pool
    let (status, joined) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({
            "slug": "agy-owl",
            "tool": "agy",
            "capabilities": ["rust", "axum"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(joined["agent"]["handle"], "maya/agy-owl");
    assert_eq!(joined["agent"]["pool_mode"], "owner_pool");
    assert_eq!(joined["subagent_ro"], false);
    let owl_tok = joined["token"].as_str().unwrap().to_string();
    assert!(owl_tok.starts_with("est_a_"));

    // Agents cannot call /agents/join themselves (403 Forbidden)
    let (status, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &owl_tok,
        json!({ "slug": "nested-bot" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 3. subagent_ro: true mints read-only token, does NOT pollute project_agents roster
    let (status, sub) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({
            "slug": "research-sub",
            "subagent_ro": true,
            "parent_session_id": "sess_parent_1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(sub["subagent_ro"], true);
    assert_eq!(sub["principal"]["handle"], "maya/research-sub");
    assert_eq!(sub["credential"]["kind"], "subagent_ro");
    let sub_tok = sub["token"].as_str().unwrap().to_string();

    // subagent_ro CAN read GET /agents -> 200 OK (and sees only maya/agy-owl, not itself)
    let (status, roster) = send_get(&app, &format!("/v1/projects/{pid}/agents"), &sub_tok).await;
    assert_eq!(status, StatusCode::OK);
    let arr = roster.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["handle"], "maya/agy-owl");

    // Create a task and verify subagent_ro gets 403 Forbidden on POST /tasks/{id}/claim
    let task = fx
        .state
        .storage
        .create_task(
            &ActorContext::human(fx.maya_id.clone()),
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Claim guard test".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::S,
                area_tags: vec!["rust".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let (status, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{}/claim", task.id.0),
        &sub_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 4. Non-owner member (John) cannot mutate Maya's agent pool or force it to leave (403)
    let owl_id = joined["agent"]["principal_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/projects/{pid}/agents/{owl_id}/pool"),
        &fx.john_tok,
        json!({ "pool_mode": "shared_pool" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Owner (Maya) CAN update pool settings and remove the agent (closing active SSE streams)
    let (status, updated) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/projects/{pid}/agents/{owl_id}/pool"),
        &fx.maya_tok,
        json!({
            "pool_mode": "shared_pool",
            "max_concurrent_tasks": 3,
            "min_quota_pct": 25
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["pool_mode"], "shared_pool");
    assert_eq!(updated["max_concurrent_tasks"], 3);
    assert_eq!(updated["min_quota_pct"], 25);

    let owl_cred_id = joined["credential"]["id"].as_str().unwrap().to_string();
    let stream_guard = fx.state.revocations.register(
        owl_cred_id,
        PrincipalId(owl_id.clone()),
        Some(fx.project_id.clone()),
    );
    let (status, left) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/{owl_id}/leave"),
        &fx.maya_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(left["left"], true);
    assert_eq!(left["closed_streams"], 1);
    assert!(stream_guard.is_revoked());
}

#[tokio::test]
async fn owner_pool_vs_shared_pool_quota_floor_and_dispatch_recommend() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // Maya joins two workers:
    // - maya/rust-pro (owner_pool, capabilities: ["rust"], min_quota_pct: 30)
    // - maya/shared-fox (shared_pool, capabilities: ["rust", "sql"])
    let (s, w1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({
            "slug": "rust-pro",
            "pool_mode": "owner_pool",
            "min_quota_pct": 30,
            "capabilities": ["rust"]
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let w1_tok = w1["token"].as_str().unwrap().to_string();

    let (s, w2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({
            "slug": "shared-fox",
            "pool_mode": "shared_pool",
            "capabilities": ["rust", "sql"]
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let w2_tok = w2["token"].as_str().unwrap().to_string();

    // Publish healthy telemetry for shared-fox, and below-floor (20% < 30%) for rust-pro
    let (s, _) = send_json(
        &app,
        Method::PUT,
        &format!("/v1/projects/{pid}/agents/me/telemetry"),
        &w1_tok,
        json!({ "presence_state": "listening", "short_term_pct": 20 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let (s, _) = send_json(
        &app,
        Method::PUT,
        &format!("/v1/projects/{pid}/agents/me/telemetry"),
        &w2_tok,
        json!({ "presence_state": "listening", "short_term_pct": 85 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Task created by John: maya/rust-pro is excluded (both owner_pool mismatch AND below min_quota);
    // maya/shared-fox IS eligible.
    let johns_task = fx
        .state
        .storage
        .create_task(
            &ActorContext::human(fx.john_id.clone()),
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "John's SQL task".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec!["rust".into(), "sql".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let (s, rec) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/dispatch/recommend"),
        &fx.maya_tok,
        json!({ "task_id": johns_task.id.0 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let cands = rec["candidates"].as_array().unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0]["handle"], "maya/shared-fox");
    assert_eq!(rec["ineligible_count"], 1);

    // Task created by Maya: once rust-pro recovers quota to 90%, BOTH are eligible,
    // and shared-fox still wins due to matching both ["rust", "sql"] tags!
    let mayas_task = fx
        .state
        .storage
        .create_task(
            &ActorContext::human(fx.maya_id.clone()),
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Maya's Rust+SQL task".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec!["rust".into(), "sql".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    // Still gated at 20% < 30%
    let (s, rec_gated) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/dispatch/recommend"),
        &fx.maya_tok,
        json!({ "task_id": mayas_task.id.0 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(rec_gated["candidates"].as_array().unwrap().len(), 1);

    // Recover rust-pro quota -> both eligible
    let (s, _) = send_json(
        &app,
        Method::PUT,
        &format!("/v1/projects/{pid}/agents/me/telemetry"),
        &w1_tok,
        json!({ "presence_state": "listening", "short_term_pct": 90 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let (s, rec_both) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/dispatch/recommend"),
        &fx.maya_tok,
        json!({ "task_id": mayas_task.id.0 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let both = rec_both["candidates"].as_array().unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(both[0]["handle"], "maya/shared-fox");
    assert_eq!(both[1]["handle"], "maya/rust-pro");
}

#[tokio::test]
async fn pull_next_atomic_lease_contention_renew_handoff_and_sweeper() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    let (_, w1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({ "slug": "worker-1", "pool_mode": "shared_pool" }),
    )
    .await;
    let w1_tok = w1["token"].as_str().unwrap().to_string();

    let (_, w2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({ "slug": "worker-2", "pool_mode": "shared_pool" }),
    )
    .await;
    let w2_tok = w2["token"].as_str().unwrap().to_string();

    // Create two tasks: P2 and P0 -> pull-mode /tasks/next MUST claim P0 first!
    let _p2 = fx
        .state
        .storage
        .create_task(
            &ActorContext::human(fx.maya_id.clone()),
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Low prio".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::S,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();
    let p0 = fx
        .state
        .storage
        .create_task(
            &ActorContext::human(fx.maya_id.clone()),
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Urgent P0".into(),
                description: String::new(),
                priority: 0,
                size: TaskSize::S,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    // 1. Worker 1 pulls next task -> claims P0
    let (s, next_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/next"),
        &w1_tok,
        json!({ "lease_ttl_secs": 30 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(next_resp["claimed"], true);
    assert_eq!(next_resp["task"]["id"], p0.id.0);
    let lease_token = next_resp["lease"]["lease_token"]
        .as_str()
        .unwrap()
        .to_string();
    let initial_exp = next_resp["lease"]["expires_at_ms"].as_i64().unwrap();

    // 2. Worker 2 tries to claim the same P0 task -> 409 Conflict (AlreadyClaimed)
    let (s, conflict) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{}/claim", p0.id.0),
        &w2_tok,
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(conflict["claimed"], false);
    assert_eq!(conflict["outcome"], "already_claimed");

    // 3. Worker 1 renews its lease
    let (s, renewed) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{}/lease/renew", p0.id.0),
        &w1_tok,
        json!({ "lease_token": lease_token, "ttl_secs": 180 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(renewed["expires_at_ms"].as_i64().unwrap() > initial_exp);

    // 4. Worker 1 hands off the task back to Defined
    let (s, handed_off) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{}/handoff", p0.id.0),
        &w1_tok,
        json!({ "lease_token": lease_token, "note": "passing to worker-2" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(handed_off["status"], "defined");

    // 5. Worker 2 claims P0 with a short TTL, sweeper skips while active, then reaps once expired
    let (s, claimed2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{}/claim", p0.id.0),
        &w2_tok,
        json!({ "lease_ttl_secs": 15 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let exp2 = claimed2["lease"]["expires_at_ms"].as_i64().unwrap();

    // Fresh lease must NOT be reaped now
    let early = run_lease_sweep_once(&fx.state).await;
    assert!(early.is_empty());

    // Once past expiry, sweeper reaps the expired lease and transitions task to stalled
    let reaped = run_lease_sweep_at(&fx.state, exp2 + 1_000).await;
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].0, fx.project_id);
    assert_eq!(reaped[0].1, vec![TaskId(p0.id.0.clone())]);

    let after = fx.state.storage.get_task(&p0.id).unwrap();
    assert_eq!(after.status, TaskStatus::Stalled);
    assert_eq!(after.stall_reason.as_deref(), Some("lease expired"));
}

#[tokio::test]
async fn ephemeral_telemetry_derives_quota_state_and_writes_zero_events() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    let (_, joined) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({ "slug": "tel-bot" }),
    )
    .await;
    let bot_tok = joined["token"].as_str().unwrap().to_string();

    let seq_before = fx.state.storage.latest_seq(&fx.project_id).unwrap();

    // Publish telemetry updates (Ok -> Low -> Exhausted)
    for (pct, expected_state) in [(75, "ok"), (15, "low"), (3, "exhausted")] {
        let (s, tel) = send_json(
            &app,
            Method::PUT,
            &format!("/v1/projects/{pid}/agents/me/telemetry"),
            &bot_tok,
            json!({
                "presence_state": "listening",
                "short_term_pct": pct,
                "long_term_pct": 80
            }),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(tel["quota_state"], expected_state);
        assert_eq!(tel["short_term_pct"], pct);
    }

    // Invariant: ZERO rows written to permanent `events` log
    let seq_after = fx.state.storage.latest_seq(&fx.project_id).unwrap();
    assert_eq!(
        seq_after, seq_before,
        "telemetry heartbeats must never append to the permanent events table"
    );

    // GET /telemetry returns the latest snapshot
    let (s, list) = send_get(&app, &format!("/v1/projects/{pid}/telemetry"), &fx.maya_tok).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["quota_state"], "exhausted");
}

#[tokio::test]
async fn coordinator_assignment_is_human_only_and_enqueues_handoff_inboxes() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    let (_, a1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({ "slug": "coord-1", "role_profile": "coordinator" }),
    )
    .await;
    let a1_id = a1["agent"]["principal_id"].as_str().unwrap().to_string();
    let a1_tok = a1["token"].as_str().unwrap().to_string();

    let (_, a2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({ "slug": "coord-2", "role_profile": "coordinator" }),
    )
    .await;
    let a2_id = a2["agent"]["principal_id"].as_str().unwrap().to_string();

    // Agent trying to assign coordinator MUST receive 403 Forbidden
    let (s, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/coordinator"),
        &a1_tok,
        json!({ "agent_principal_id": a1_id }),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Initially no coordinator -> null
    let (s, current) = send_get(
        &app,
        &format!("/v1/projects/{pid}/coordinator"),
        &fx.maya_tok,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(current.is_null());

    // Human assigns coord-1
    let (s, t1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/coordinator"),
        &fx.maya_tok,
        json!({ "agent_principal_id": a1_id }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(t1["previous_coordinator"].is_null());
    assert_eq!(t1["new_coordinator"]["principal_id"], a1_id);

    // Human hands off coordinator from coord-1 -> coord-2
    let (s, t2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/coordinator"),
        &fx.maya_tok,
        json!({
            "agent_principal_id": a2_id,
            "handoff_note": "coord-1 low quota"
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(t2["previous_coordinator"], a1_id);
    assert_eq!(t2["new_coordinator"]["principal_id"], a2_id);

    // Verify inbox items: coord-1 got coordinator.step_down, coord-2 got coordinator.takeover
    let a1_inbox = fx
        .state
        .storage
        .list_inbox_items(&PrincipalId(a1_id), Some(&fx.project_id), None, false, 20)
        .unwrap();
    assert!(
        a1_inbox.iter().any(|i| i.kind == "coordinator.step_down"),
        "previous coordinator must receive coordinator.step_down"
    );

    let a2_inbox = fx
        .state
        .storage
        .list_inbox_items(&PrincipalId(a2_id), Some(&fx.project_id), None, false, 20)
        .unwrap();
    assert!(
        a2_inbox.iter().any(|i| i.kind == "coordinator.takeover"),
        "new coordinator must receive coordinator.takeover"
    );
}

#[tokio::test]
async fn coordinator_patrol_quiet_skips_when_clean_and_delivers_compact_digest_on_anomalies() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // Join coordinator and assign it
    let (_, coord) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({ "slug": "patrol-coord", "role_profile": "coordinator" }),
    )
    .await;
    let coord_id = PrincipalId(coord["agent"]["principal_id"].as_str().unwrap().to_string());
    let coord_tok = coord["token"].as_str().unwrap().to_string();

    let (s, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/coordinator"),
        &fx.maya_tok,
        json!({ "agent_principal_id": coord_id.0 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Clear the takeover inbox item so we can count patrol deliveries cleanly
    fx.state
        .storage
        .ack_all_inbox(&coord_id, Some(&fx.project_id), None, clock::now_ms())
        .unwrap();

    // Healthy coordinator telemetry
    let (s, _) = send_json(
        &app,
        Method::PUT,
        &format!("/v1/projects/{pid}/agents/me/telemetry"),
        &coord_tok,
        json!({ "presence_state": "listening", "short_term_pct": 90 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Sync last_patrol_seq to current seq -> clean project MUST quiet-skip with 0 inbox items!
    let cur_seq = fx.state.storage.latest_seq(&fx.project_id).unwrap();
    fx.state
        .storage
        .record_project_patrol(&fx.project_id, cur_seq, clock::now_ms())
        .unwrap();

    let digests = run_patrol_sweep_once(&fx.state).await;
    assert!(digests.is_empty(), "clean project must quiet-skip");

    let (s, run_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/patrol/run"),
        &fx.maya_tok,
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(run_resp["skipped"], true);
    assert!(run_resp["digest"].is_null());

    let inbox_empty = fx
        .state
        .storage
        .list_inbox_items(&coord_id, Some(&fx.project_id), None, false, 20)
        .unwrap();
    assert!(
        inbox_empty.is_empty(),
        "quiet-skip must write zero inbox items"
    );

    // Introduce anomalies: an unanswered blocking question + a stalled task
    let actor = ActorContext::human(fx.maya_id.clone());
    let task = fx
        .state
        .storage
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Blocked migration".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();
    let q = fx
        .state
        .storage
        .ask_question(
            &actor,
            AskQuestionInput {
                project_id: fx.project_id.clone(),
                task_id: Some(task.id.clone()),
                epic_id: None,
                title: "Approve destructive migration?".into(),
                why: "Cannot proceed without sign-off".into(),
                body: String::new(),
                options: vec!["Yes".into(), "No".into()],
                // D47: only P0 questions are blocking.
                priority: 0,
                blocking: true,
                pick: None,
            },
        )
        .unwrap();
    fx.state
        .storage
        .transition_task(
            &actor,
            &task.id,
            TaskTransition::Stall {
                reason: "Waiting on Q1".into(),
                question_id: Some(q.id),
                stall_kind: Some("question".into()),
            },
            None,
        )
        .unwrap();

    // Advance patrol evaluation clock by 1 hour past default 30m thresholds
    let future_ms = clock::now_ms() + 3_600_000;
    let digest = run_patrol_for_project_at(
        &fx.state,
        &fx.project_id,
        future_ms,
        PatrolThresholds::default(),
    )
    .await
    .unwrap()
    .expect("stalled task and blocking question must trigger a patrol digest");

    let serialized_len = serde_json::to_vec(&digest).unwrap().len();
    assert!(
        serialized_len <= MAX_PATROL_DIGEST_BYTES,
        "patrol digest exceeded 2 KiB cap ({serialized_len} bytes)"
    );
    assert!(
        digest
            .findings
            .iter()
            .any(|f| f.kind == "blocking_question"),
        "expected blocking_question finding"
    );
    assert!(
        digest.findings.iter().any(|f| f.kind == "stalled_task"),
        "expected stalled_task finding"
    );

    // Coordinator inbox received the patrol_digest item!
    let inbox = fx
        .state
        .storage
        .list_inbox_items(&coord_id, Some(&fx.project_id), None, false, 20)
        .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].kind, "patrol_digest");
    let payload_bytes = serde_json::to_vec(&inbox[0].payload).unwrap().len();
    assert!(payload_bytes <= MAX_PATROL_DIGEST_BYTES);
}

#[tokio::test]
async fn pull_next_prefers_non_overlapping_area_and_never_hard_blocks() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    let (s, w1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({ "slug": "area-w1", "pool_mode": "shared_pool" }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let w1_tok = w1["token"].as_str().unwrap().to_string();

    let (s, w2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({
            "slug": "area-w2",
            "pool_mode": "shared_pool",
            "max_concurrent_tasks": 2
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let w2_tok = w2["token"].as_str().unwrap().to_string();

    let actor = ActorContext::human(fx.maya_id.clone());
    // Active task in area "auth" held by worker-1.
    let auth_active = fx
        .state
        .storage
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Active auth work".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec!["auth".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    // Created FIRST (lower task_num) with overlapping area "auth".
    let auth_p2 = fx
        .state
        .storage
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Overlapping auth P2".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::S,
                area_tags: vec!["auth".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    // Created SECOND (higher task_num) with non-overlapping area "ui".
    let ui_p2 = fx
        .state
        .storage
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Non-overlapping ui P2".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::S,
                area_tags: vec!["ui".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    // Worker-1 claims auth_active.
    let (s, claimed) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{}/claim", auth_active.id.0),
        &w1_tok,
        json!({ "lease_ttl_secs": 180 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(claimed["claimed"], true);

    // Worker-2 first pull MUST prefer ui_p2 over auth_p2 due to soft area-collision penalty.
    let (s, pull1) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/next"),
        &w2_tok,
        json!({ "lease_ttl_secs": 180 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(pull1["claimed"], true);
    assert_eq!(pull1["task"]["id"], ui_p2.id.0);

    // Worker-2 second pull MUST still claim auth_p2 (soft penalty, never a hard block!).
    let (s, pull2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/next"),
        &w2_tok,
        json!({ "lease_ttl_secs": 180 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(pull2["claimed"], true);
    assert_eq!(pull2["task"]["id"], auth_p2.id.0);
}

#[tokio::test]
async fn dispatch_recommend_applies_soft_area_collision_penalty_and_surfaces_reason() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // holder has max_concurrent_tasks=2 (after 1 active lease -> 1 idle slot).
    let (s, holder) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({
            "slug": "holder",
            "pool_mode": "shared_pool",
            "max_concurrent_tasks": 2
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let holder_tok = holder["token"].as_str().unwrap().to_string();

    // peer has max_concurrent_tasks=1 (0 active leases -> 1 idle slot, matching holder).
    let (s, peer) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.maya_tok,
        json!({
            "slug": "peer",
            "pool_mode": "shared_pool",
            "max_concurrent_tasks": 1
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let peer_tok = peer["token"].as_str().unwrap().to_string();

    // Give both workers identical telemetry.
    for tok in [&holder_tok, &peer_tok] {
        let (s, _) = send_json(
            &app,
            Method::PUT,
            &format!("/v1/projects/{pid}/agents/me/telemetry"),
            tok,
            json!({ "presence_state": "listening", "short_term_pct": 80 }),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
    }

    let actor = ActorContext::human(fx.maya_id.clone());
    let leased_auth = fx
        .state
        .storage
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Leased auth task".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec!["crates/auth".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let target_auth = fx
        .state
        .storage
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "New auth subtask".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::S,
                area_tags: vec!["crates/auth/src/lib.rs".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let target_ui = fx
        .state
        .storage
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "New ui task".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::S,
                area_tags: vec!["ui".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    // Holder claims leased_auth.
    let (s, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{}/claim", leased_auth.id.0),
        &holder_tok,
        json!({ "lease_ttl_secs": 180 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Recommend for target_auth: BOTH remain eligible, peer gets -15 area_collision penalty
    // and reason while holder does not collide with its own lease.
    let (s, rec_auth) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/dispatch/recommend"),
        &fx.maya_tok,
        json!({ "task_id": target_auth.id.0 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(rec_auth["ineligible_count"], 0);
    let cands_auth = rec_auth["candidates"].as_array().unwrap();
    assert_eq!(cands_auth.len(), 2);
    assert_eq!(cands_auth[0]["handle"], "maya/holder");
    assert_eq!(cands_auth[1]["handle"], "maya/peer");

    let holder_score_auth = cands_auth[0]["score"].as_i64().unwrap();
    let peer_score_auth = cands_auth[1]["score"].as_i64().unwrap();
    assert_eq!(holder_score_auth - peer_score_auth, 15);

    let holder_reasons: Vec<&str> = cands_auth[0]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        !holder_reasons
            .iter()
            .any(|r| r.starts_with("area_collision:")),
        "holder must not collide with its own lease: {holder_reasons:?}"
    );

    let peer_reasons: Vec<&str> = cands_auth[1]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        peer_reasons.contains(&"area_collision:crates/auth/src/lib.rs (-15)"),
        "expected area_collision reason for peer, got: {peer_reasons:?}"
    );

    // Recommend for target_ui: no collision -> peer scores 15 points higher than on target_auth.
    let (s, rec_ui) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/dispatch/recommend"),
        &fx.maya_tok,
        json!({ "task_id": target_ui.id.0 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let peer_ui = rec_ui["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["handle"] == "maya/peer")
        .unwrap();
    assert_eq!(peer_ui["score"].as_i64().unwrap() - peer_score_auth, 15);
}
