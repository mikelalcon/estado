//! Phase 2.9 integration tests:
//! 1. Zero agent room firehose, shorthand `@mention` resolution, and thread subscribe/mute/leave.
//! 2. `coordinator_watch` room auto-subscription & `@coordinator` routing.
//! 3. 1-click promote message -> task, entity thread, and multi-party approvals.
//! 4. Multi-party question, pick re-evaluation history, human-only answer sign-off & calm 3-tier inbox.
//! 5. Live principal-scoped SSE streams (`/v1/events/stream` & `/agents/me/stream`) + instant revocation (<200ms).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::clock;
use estado_core::domain::{ActorContext, CodeMode, InboundTrustPolicy, Principal, PrincipalKind};
use estado_core::identity::{
    AgentRoleProfile, CredentialKind, DeliveryMode, PoolMode, ProjectRole, ServerRole,
};
use estado_core::ids::{PrincipalId, ProjectId};
use estado_core::storage::{
    AskQuestionInput, CreateCredentialInput, CreateProjectInput, EnsurePrincipalInput, Storage,
    UpsertProjectAgentInput,
};
use estado_server::tokens::{mint_agent_token, mint_user_token};
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;

struct TestFixture {
    _dir: tempfile::TempDir,
    state: AppState,
    project_id: ProjectId,
    admin: Principal,
    admin_tok: String,
    member_tok: String,
    member_cred_id: String,
    viewer_tok: String,
    agent: Principal,
    agent_tok: String,
    agent_cred_id: String,
    coord: Principal,
    coord_tok: String,
}

fn setup_fixture() -> TestFixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("collab_inbox_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());

    let admin = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "maya".into(),
            display_name: "Maya".into(),
            owner_principal_id: None,
            color: Some("emerald".into()),
        })
        .unwrap();
    store
        .set_principal_server_role(&admin.id, ServerRole::Admin)
        .unwrap();

    let member = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "alex".into(),
            display_name: "Alex".into(),
            owner_principal_id: None,
            color: Some("amber".into()),
        })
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

    let agent = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Agent,
            handle: "maya/agy-owl".into(),
            display_name: "Agy Owl".into(),
            owner_principal_id: Some(admin.id.clone()),
            color: Some("violet".into()),
        })
        .unwrap();

    let coord = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Agent,
            handle: "maya/agy-coord".into(),
            display_name: "Agy Coordinator".into(),
            owner_principal_id: Some(admin.id.clone()),
            color: Some("rose".into()),
        })
        .unwrap();

    let actor = ActorContext::human(admin.id.clone());
    let proj = store
        .create_project(
            &actor,
            CreateProjectInput {
                slug: "estado-v2".into(),
                name: "Estado v2".into(),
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
        .upsert_membership(&actor, &proj.id, &member.id, ProjectRole::Member)
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &viewer.id, ProjectRole::Viewer)
        .unwrap();

    store
        .upsert_project_agent(
            &actor,
            UpsertProjectAgentInput {
                project_id: proj.id.clone(),
                principal_id: agent.id.clone(),
                owner_principal_id: Some(admin.id.clone()),
                tool: Some("antigravity".into()),
                role_profile: AgentRoleProfile::Worker,
                pool_mode: PoolMode::OwnerPool,
                max_concurrent_tasks: 2,
                min_quota_pct: None,
                capabilities: vec!["rust".into()],
                delivery_mode: DeliveryMode::Push,
                session_id: Some("sess_owl".into()),
                worktree_path: None,
            },
        )
        .unwrap();

    store
        .upsert_project_agent(
            &actor,
            UpsertProjectAgentInput {
                project_id: proj.id.clone(),
                principal_id: coord.id.clone(),
                owner_principal_id: Some(admin.id.clone()),
                tool: Some("antigravity".into()),
                role_profile: AgentRoleProfile::Coordinator,
                pool_mode: PoolMode::Manual,
                max_concurrent_tasks: 1,
                min_quota_pct: None,
                capabilities: vec!["triage".into()],
                delivery_mode: DeliveryMode::Push,
                session_id: Some("sess_coord".into()),
                worktree_path: None,
            },
        )
        .unwrap();
    store
        .set_project_coordinator(&actor, &proj.id, &coord.id, Some("initial".into()))
        .unwrap();

    let now = clock::now_ms();
    let mint_human_cred = |pid: &PrincipalId, name: &str| -> (String, String) {
        let tok = mint_user_token();
        let cred = store
            .create_credential(CreateCredentialInput {
                principal_id: pid.clone(),
                owner_principal_id: None,
                kind: CredentialKind::UserDevice,
                token_prefix: tok.prefix,
                token_hash: tok.hash,
                name: name.into(),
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
        (tok.raw, cred.id)
    };

    let mint_agent_cred =
        |pid: &PrincipalId, owner: &PrincipalId, name: &str| -> (String, String) {
            let tok = mint_agent_token();
            let cred = store
                .create_credential(CreateCredentialInput {
                    principal_id: pid.clone(),
                    owner_principal_id: Some(owner.clone()),
                    kind: CredentialKind::AgentSession,
                    token_prefix: tok.prefix,
                    token_hash: tok.hash,
                    name: name.into(),
                    scopes: vec!["project:read".into(), "agent:work".into()],
                    project_id: Some(proj.id.clone()),
                    session_id: Some(name.into()),
                    parent_session_id: None,
                    parent_credential_id: None,
                    policy_json: None,
                    sliding_ttl_secs: 3600,
                    idle_expires_at_ms: now + 3_600_000,
                    absolute_expires_at_ms: now + 86_400_000,
                })
                .unwrap();
            (tok.raw, cred.id)
        };

    let (admin_tok, _) = mint_human_cred(&admin.id, "admin-cli");
    let (member_tok, member_cred_id) = mint_human_cred(&member.id, "member-cli");
    let (viewer_tok, _) = mint_human_cred(&viewer.id, "viewer-cli");
    let (agent_tok, agent_cred_id) = mint_agent_cred(&agent.id, &admin.id, "owl-session");
    let (coord_tok, _) = mint_agent_cred(&coord.id, &admin.id, "coord-session");

    let state = AppState::new(store, ServerConfig::default());
    TestFixture {
        _dir: dir,
        state,
        project_id: proj.id,
        admin,
        admin_tok,
        member_tok,
        member_cred_id,
        viewer_tok,
        agent,
        agent_tok,
        agent_cred_id,
        coord,
        coord_tok,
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
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let req_body = if let Some(v) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let val = read_json(resp).await;
    (status, val)
}

#[tokio::test]
async fn zero_agent_room_firehose_and_thread_subscription_lifecycle() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // 1. Create #lounge room (coordinator_watch = false) and a thread (default #general already exists).
    let (st, rooms) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/rooms"),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        rooms
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["slug"] == "general")
    );

    let (st, room) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms"),
        &fx.admin_tok,
        Some(json!({
            "slug": "lounge",
            "name": "Lounge",
            "description": "Team lounge",
            "coordinator_watch": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_id = room["id"].as_str().unwrap();

    let (st, thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms/{room_id}/threads"),
        &fx.admin_tok,
        Some(json!({ "title": "Release checklist" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap();

    // 2. Post message without mentioning @maya/agy-owl (even with @all -> humans only!).
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Hey @all, coffee is ready! Email ops@example.com for snacks." })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Agent inbox MUST be completely empty (zero room firehose!).
    let (st, owl_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(owl_inbox["counts"]["total"], 0);

    // Human @alex received the @all mention calmly in Ready & FYI (NOT Tier 1 Blocking!).
    let (st, alex_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.member_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(alex_inbox["counts"]["blocking"], 0);
    assert_eq!(alex_inbox["counts"]["ready_fyi"], 1);
    assert_eq!(alex_inbox["ready_fyi"][0]["kind"], "message.mention");

    // 3. Post message mentioning @agy-owl via shorthand -> resolves to @maya/agy-owl, auto-subscribes & delivers!
    let (st, msg2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Can @agy-owl check the migration script?" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let mentions = msg2["mentions"].as_array().unwrap();
    assert!(
        mentions.iter().any(|m| m.as_str() == Some(&fx.agent.id.0)),
        "shorthand @agy-owl must resolve to maya/agy-owl principal_id"
    );

    let (st, owl_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(owl_inbox["counts"]["blocking"], 1);
    assert_eq!(owl_inbox["counts"]["total"], 1);
    let first_item_id = owl_inbox["blocking"][0]["id"].as_str().unwrap().to_string();

    // 4. Subsequent unmentioned reply in THAT SAME thread delivers to @maya/agy-owl (ready_fyi).
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Also double-check foreign key pragmas." })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, owl_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(owl_inbox["counts"]["blocking"], 1);
    assert_eq!(owl_inbox["counts"]["ready_fyi"], 1);
    assert_eq!(owl_inbox["counts"]["total"], 2);

    // 5. @maya/agy-owl leaves the thread -> further unmentioned replies do NOT enter its inbox!
    let (st, sub) = send_json(
        &app,
        Method::PUT,
        &format!("/v1/projects/{pid}/threads/{thread_id}/subscription"),
        &fx.agent_tok,
        Some(json!({ "state": "left" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sub["state"], "muted");

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Unrelated chatter after agent left." })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, owl_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(owl_inbox["counts"]["total"], 2);

    // Verify list_threads(?room_id=...) and list_messages endpoints.
    let (st, threads) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/threads?room_id={room_id}"),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(threads.as_array().unwrap().len(), 1);

    let (st, messages) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(messages.as_array().unwrap().len(), 4);

    // 6. Test single-item ack, tier filter, include_acked, and ack-all.
    let (st, ack_res) = send_json(
        &app,
        Method::POST,
        &format!("/v1/inbox/{first_item_id}/ack"),
        &fx.agent_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ack_res["acked"], true);

    let (st, only_blocking) = send_json(
        &app,
        Method::GET,
        "/v1/inbox?tier=blocking",
        &fx.agent_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(only_blocking["counts"]["blocking"], 0);

    let (st, with_acked) = send_json(
        &app,
        Method::GET,
        "/v1/inbox?include_acked=true",
        &fx.agent_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(with_acked["counts"]["total"], 2);

    let (st, ack_all_res) = send_json(
        &app,
        Method::POST,
        "/v1/inbox/ack-all",
        &fx.agent_tok,
        Some(json!({ "project_id": pid })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ack_all_res["acked"], 1);

    let (st, owl_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(owl_inbox["counts"]["total"], 0);
}

#[tokio::test]
async fn coordinator_watch_room_auto_subscribes_coordinator() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // Create a coordinator_watch = true room.
    let (st, room) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms"),
        &fx.admin_tok,
        Some(json!({
            "slug": "triage",
            "name": "Triage",
            "coordinator_watch": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_id = room["id"].as_str().unwrap();

    // Create a thread in #triage.
    let (st, thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms/{room_id}/threads"),
        &fx.admin_tok,
        Some(json!({ "title": "CI flaky on macOS" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap();

    // Verify subscriptions include creator ("created") and coordinator ("coordinator_watch").
    let (st, subs) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/threads/{thread_id}/subscriptions"),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let subs_arr = subs.as_array().unwrap();
    assert!(subs_arr.iter().any(|s| {
        s["principal_id"] == fx.coord.id.0
            && s["state"] == "subscribed"
            && s["reason"] == "coordinator_watch"
    }));
    assert!(
        !subs_arr.iter().any(|s| s["principal_id"] == fx.agent.id.0),
        "non-coordinator worker must NOT be auto-subscribed"
    );

    // Post message without @mention -> coordinator gets it, worker does NOT!
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Please triage the flaky macOS test." })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, coord_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.coord_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(coord_inbox["counts"]["ready_fyi"], 1);

    let (st, owl_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(owl_inbox["counts"]["total"], 0);

    // Also test `@coordinator` mention inside a non-watch room routes to the active coordinator.
    let (_, quiet_room) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms"),
        &fx.admin_tok,
        Some(json!({ "slug": "quiet", "name": "Quiet", "coordinator_watch": false })),
    )
    .await;
    let quiet_room_id = quiet_room["id"].as_str().unwrap();
    let (_, quiet_thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms/{quiet_room_id}/threads"),
        &fx.admin_tok,
        Some(json!({ "title": "Need triage" })),
    )
    .await;
    let quiet_thread_id = quiet_thread["id"].as_str().unwrap();
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{quiet_thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Hey @coordinator please look at this." })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, coord_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.coord_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(coord_inbox["counts"]["blocking"], 1);
    assert_eq!(coord_inbox["counts"]["ready_fyi"], 1);
}

#[tokio::test]
async fn one_click_promote_entity_thread_and_approvals() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    let (_, room) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms"),
        &fx.admin_tok,
        Some(json!({ "slug": "ideas", "name": "Ideas" })),
    )
    .await;
    let room_id = room["id"].as_str().unwrap();

    let (_, thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms/{room_id}/threads"),
        &fx.admin_tok,
        Some(json!({ "title": "Performance" })),
    )
    .await;
    let thread_id = thread["id"].as_str().unwrap();

    let (_, msg) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "We should add an index on inbox_items(created_at_ms)." })),
    )
    .await;
    let msg_id = msg["id"].as_str().unwrap();

    // 1-click promote message -> Task.
    let (st, promoted) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/messages/{msg_id}/promote"),
        &fx.admin_tok,
        Some(json!({
            "target_kind": "task",
            "title": "Add inbox index"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(promoted["entity_kind"], "task");
    let task_id = promoted["entity_id"].as_str().unwrap();
    assert!(task_id.starts_with("tsk_"));
    assert_eq!(promoted["message"]["promoted_to_kind"], "task");
    assert_eq!(promoted["message"]["promoted_to_id"], task_id);

    // Ensure entity thread for promoted task.
    let (st, ethread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/entities/task/{task_id}/thread"),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ethread["entity_kind"], "task");
    assert_eq!(ethread["entity_id"], task_id);

    // Peer review verdict from agent + human approval sign-off + viewer forbidden.
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/entities/task/{task_id}/approvals"),
        &fx.agent_tok,
        Some(json!({ "verdict": "changes_requested", "note": "Need composite index" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/entities/task/{task_id}/approvals"),
        &fx.viewer_tok,
        Some(json!({ "verdict": "approved" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/entities/task/{task_id}/approvals"),
        &fx.admin_tok,
        Some(json!({ "verdict": "approved", "note": "LGTM", "commit_sha": "abc1234" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, approvals) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/entities/task/{task_id}/approvals"),
        &fx.viewer_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(approvals.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn multi_party_question_pick_history_and_calm_3_tier_inbox() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // 1. Agent asks a blocking question with an initial pick.
    let (st, q) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions"),
        &fx.agent_tok,
        Some(json!({
            "title": "Choose primary storage engine",
            "why": "Impacts deployment complexity",
            "body": "Should we default to SQLite WAL or require Postgres?",
            "options": ["SQLite WAL", "Postgres"],
            "priority": 0,
            "blocking": true,
            "pick": ["Postgres", 65]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q["id"].as_str().unwrap();

    // 2. Human sees it in the `blocking` tier of their calm 3-tier inbox.
    let (st, admin_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.admin_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(admin_inbox["counts"]["blocking"], 1);
    assert_eq!(admin_inbox["counts"]["ready_fyi"], 0);
    assert_eq!(admin_inbox["counts"]["background"], 0);
    assert_eq!(admin_inbox["blocking"][0]["kind"], "question.asked");
    assert_eq!(admin_inbox["blocking"][0]["entity_id"], qid);

    // 3. Agent re-evaluates its pick -> full pick history recorded.
    let (st, pick_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions/{qid}/pick"),
        &fx.agent_tok,
        Some(json!({
            "pick_text": "SQLite WAL",
            "sure_pct": 92,
            "rationale": "Zero-ops local startup under 2ms"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pick_resp["question"]["current_pick"], "SQLite WAL");
    assert_eq!(pick_resp["question"]["current_pick_sure"], 92);
    assert_eq!(pick_resp["pick_history"].as_array().unwrap().len(), 2);

    let (st, picks) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/questions/{qid}/picks"),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let picks_arr = picks.as_array().unwrap();
    assert_eq!(picks_arr.len(), 2);
    assert_eq!(picks_arr[0]["pick_text"], "Postgres");
    assert_eq!(picks_arr[1]["pick_text"], "SQLite WAL");

    // 4. Agent CANNOT answer its own question (human-only sign-off!).
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions/{qid}/answer"),
        &fx.agent_tok,
        Some(json!({ "summary": "SQLite WAL" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 5. Human answers -> blocking inbox item auto-clears for all humans, and `question.answered` lands in agent inbox!
    let (st, answered) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions/{qid}/answer"),
        &fx.admin_tok,
        Some(json!({ "summary": "Go with SQLite WAL by default." })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(answered["state"], "answered");
    assert_eq!(answered["answered_by"], fx.admin.id.0);

    let (st, admin_inbox_after) =
        send_json(&app, Method::GET, "/v1/inbox", &fx.admin_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(admin_inbox_after["counts"]["blocking"], 0);
    assert_eq!(admin_inbox_after["counts"]["total"], 0);

    let (st, member_inbox_after) =
        send_json(&app, Method::GET, "/v1/inbox", &fx.member_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(member_inbox_after["counts"]["blocking"], 0);

    let (st, owl_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(owl_inbox["counts"]["ready_fyi"], 1);
    assert_eq!(owl_inbox["ready_fyi"][0]["kind"], "question.answered");
    assert_eq!(owl_inbox["ready_fyi"][0]["entity_id"], qid);
}

/// D47: question urgency comes from priority alone. P0 pages humans (Blocking tier),
/// P1-P3 land quietly in Ready & FYI, and the legacy `blocking` flag is derived.
#[tokio::test]
async fn question_urgency_is_derived_from_priority() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;
    let path = format!("/v1/projects/{pid}/questions");

    // P1 question, even with a stale `blocking: true`, is quiet: explicit priority wins.
    let (st, p1) = send_json(
        &app,
        Method::POST,
        &path,
        &fx.agent_tok,
        Some(json!({ "title": "Rename the config key?", "priority": 1, "blocking": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{p1}");
    assert_eq!(p1["priority"], 1);
    assert_eq!(p1["blocking"], false);

    let (st, inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.admin_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(inbox["counts"]["blocking"], 0);
    assert_eq!(inbox["counts"]["ready_fyi"], 1);
    assert_eq!(inbox["ready_fyi"][0]["kind"], "question.asked");
    assert_eq!(inbox["ready_fyi"][0]["entity_id"], p1["id"]);

    // P0 question pages the human: Blocking tier, derived `blocking: true`.
    let (st, p0) = send_json(
        &app,
        Method::POST,
        &path,
        &fx.agent_tok,
        Some(json!({ "title": "Drop the prod table?", "priority": 0 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{p0}");
    assert_eq!(p0["priority"], 0);
    assert_eq!(p0["blocking"], true);

    let (st, inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.admin_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(inbox["counts"]["blocking"], 1);
    assert_eq!(inbox["blocking"][0]["entity_id"], p0["id"]);

    // Legacy `blocking: true` without a priority becomes P0.
    let (st, legacy) = send_json(
        &app,
        Method::POST,
        &path,
        &fx.agent_tok,
        Some(json!({ "title": "Ship tonight?", "blocking": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{legacy}");
    assert_eq!(legacy["priority"], 0);
    assert_eq!(legacy["blocking"], true);

    // No priority and no flag keeps the quiet default.
    let (st, plain) = send_json(
        &app,
        Method::POST,
        &path,
        &fx.agent_tok,
        Some(json!({ "title": "Prefer tabs?" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{plain}");
    assert_ne!(plain["priority"], 0);
    assert_eq!(plain["blocking"], false);

    let (st, inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.admin_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(inbox["counts"]["blocking"], 2);
    assert_eq!(inbox["counts"]["ready_fyi"], 2);
}

#[tokio::test]
async fn live_sse_stream_delivers_events_and_closes_on_revocation() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // Prepare a room & thread.
    let (_, room) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms"),
        &fx.admin_tok,
        Some(json!({ "slug": "live", "name": "Live" })),
    )
    .await;
    let room_id = room["id"].as_str().unwrap();

    let (_, thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms/{room_id}/threads"),
        &fx.admin_tok,
        Some(json!({ "title": "Live alerts" })),
    )
    .await;
    let thread_id = thread["id"].as_str().unwrap();

    // 1. Human @alex opens live SSE stream on GET /v1/events/stream.
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/v1/events/stream?project_id={pid}"))
                .header(header::AUTHORIZATION, format!("Bearer {}", fx.member_tok))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();

    // Consume initial `:connected` frame.
    let first_frame = tokio::time::timeout(Duration::from_millis(500), body.frame())
        .await
        .expect("connected comment should flush immediately")
        .expect("stream open")
        .expect("valid frame");
    let first_txt = String::from_utf8(first_frame.into_data().unwrap().to_vec()).unwrap();
    assert!(first_txt.contains("connected"));
    assert_eq!(fx.state.revocations.active_stream_count(), 1);

    // 2. Post a @alex mention -> verify live delivery over SSE!
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Ping @alex live check!" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let event_frame = tokio::time::timeout(Duration::from_millis(500), body.frame())
        .await
        .expect("live inbox_item SSE event must arrive immediately")
        .expect("stream open")
        .expect("valid frame");
    let event_txt = String::from_utf8(event_frame.into_data().unwrap().to_vec()).unwrap();
    assert!(event_txt.contains("event: inbox_item"));
    assert!(event_txt.contains("Ping @alex live check!"));

    // 3. Revoke @alex's credential via DELETE /v1/credentials/{id} -> stream MUST close in <200ms!
    let t0 = Instant::now();
    let (st, rev_resp) = send_json(
        &app,
        Method::DELETE,
        &format!("/v1/credentials/{}", fx.member_cred_id),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev_resp["revoked"], true);
    assert_eq!(rev_resp["closed_streams"], 1);

    // Drain until EOF and assert revoked frame + clean closure under 200ms.
    let mut saw_revoked = false;
    tokio::time::timeout(Duration::from_millis(200), async {
        while let Some(Ok(frame)) = body.frame().await {
            if let Ok(data) = frame.into_data() {
                let s = String::from_utf8_lossy(&data);
                if s.contains("event: revoked") {
                    saw_revoked = true;
                }
            }
        }
    })
    .await
    .expect("SSE stream must terminate cleanly within 200ms after revocation");
    assert!(t0.elapsed() < Duration::from_millis(200));
    assert!(saw_revoked, "expected event: revoked frame before EOF");

    // 4. Verify GET /v1/projects/{pid}/agents/me/stream rejects humans and delivers strictly to the agent.
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/v1/projects/{pid}/agents/me/stream"))
                .header(header::AUTHORIZATION, format!("Bearer {}", fx.admin_tok))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/v1/projects/{pid}/agents/me/stream"))
                .header(header::AUTHORIZATION, format!("Bearer {}", fx.agent_tok))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut agent_body = resp.into_body();
    let _ = tokio::time::timeout(Duration::from_millis(500), agent_body.frame())
        .await
        .unwrap();

    // Post an unmentioned message -> agent stream receives NOTHING.
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Quiet message not mentioning agent" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert!(
        tokio::time::timeout(Duration::from_millis(60), agent_body.frame())
            .await
            .is_err(),
        "agent stream must NOT receive unmentioned room traffic"
    );

    // Mention @agy-owl -> agent stream receives it live and marks it delivered!
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Wake up @agy-owl!" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let ag_frame = tokio::time::timeout(Duration::from_millis(500), agent_body.frame())
        .await
        .expect("agent stream must wake up immediately on @mention")
        .expect("stream open")
        .expect("valid frame");
    let ag_txt = String::from_utf8(ag_frame.into_data().unwrap().to_vec()).unwrap();
    assert!(ag_txt.contains("event: inbox_item"));
    assert!(ag_txt.contains("Wake up @agy-owl!"));

    // Verify `delivered_at_ms` was marked in SQLite.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let items = fx
        .state
        .storage
        .list_inbox_items(&fx.agent.id, Some(&fx.project_id), None, false, 10)
        .unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].delivered_at_ms.is_some());

    // Revoke agent credential -> agent stream closes in <200ms!
    let t1 = Instant::now();
    let (st, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/v1/credentials/{}", fx.agent_cred_id),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    tokio::time::timeout(Duration::from_millis(200), async {
        while let Some(Ok(_)) = agent_body.frame().await {}
    })
    .await
    .expect("agent SSE stream must terminate cleanly within 200ms after revocation");
    assert!(t1.elapsed() < Duration::from_millis(200));
}

#[tokio::test]
async fn retire_question_endpoint_retires_and_clears_inbox() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // Agent asks a blocking question -> enqueues Blocking inbox item for project humans
    let (st, q) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions"),
        &fx.agent_tok,
        Some(json!({
            "title": "Obsolete caching question?",
            "blocking": true,
            "pick": ["Redis", 60]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q["id"].as_str().unwrap();

    let (_, admin_before) = send_json(&app, Method::GET, "/v1/inbox", &fx.admin_tok, None).await;
    assert_eq!(admin_before["counts"]["blocking"], 1);

    // Agent retires the question with reason -> state becomes retired and blocking inbox item clears!
    let (st, retired) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions/{qid}/retire"),
        &fx.agent_tok,
        Some(json!({ "reason": "no longer needed after refactor" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(retired["state"], "retired");
    assert_eq!(retired["retire_reason"], "no longer needed after refactor");

    let (_, admin_after) = send_json(&app, Method::GET, "/v1/inbox", &fx.admin_tok, None).await;
    assert_eq!(admin_after["counts"]["blocking"], 0);
}

#[tokio::test]
async fn question_thread_and_answer_notify_asker_and_coordinator_with_history() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // 1. Non-coordinator agent asks Q1.
    let (st, q) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions"),
        &fx.agent_tok,
        Some(json!({
            "title": "Should we use protobuf or JSON?",
            "why": "Impacts wire framing between CLI and server",
            "blocking": true,
            "pick": ["JSON", 75]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q["id"].as_str().unwrap();

    // 2. Human opens the question's chat thread and posts "foo" WITHOUT @mentioning anyone.
    let (st, thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/entities/question/{qid}/thread"),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let thread_id = thread["id"].as_str().unwrap();

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "foo: let's keep JSON for readability" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // BOTH the question author (fx.agent) AND active coordinator (fx.coord) receive thread.reply
    // along with linked Question entity_context!
    let (st, agent_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(agent_inbox["counts"]["ready_fyi"], 1);
    assert_eq!(agent_inbox["ready_fyi"][0]["kind"], "thread.reply");
    assert_eq!(
        agent_inbox["ready_fyi"][0]["payload"]["entity_context"]["code"],
        "Q1"
    );

    let (st, coord_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.coord_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(coord_inbox["counts"]["ready_fyi"], 1);
    assert_eq!(coord_inbox["ready_fyi"][0]["kind"], "thread.reply");

    // 3. Human posts a follow-up "@coordinator?" -> mention payload includes recent_messages with "foo"!
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "@coordinator?" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, coord_inbox2) = send_json(&app, Method::GET, "/v1/inbox", &fx.coord_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(coord_inbox2["counts"]["blocking"], 1);
    let mention_item = &coord_inbox2["blocking"][0];
    assert_eq!(mention_item["kind"], "message.mention");
    assert_eq!(mention_item["payload"]["body"], "@coordinator?");
    let history = mention_item["payload"]["recent_messages"]
        .as_array()
        .expect("recent_messages array must be included");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["body"], "foo: let's keep JSON for readability");
    assert_eq!(history[0]["author_handle"], fx.admin.handle);

    // 4. Human formally answers Q1 -> BOTH asker AND coordinator receive `question.answered`
    //    with `answer_summary`, `thread_id`, and `recent_messages`!
    let (st, answered) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions/{qid}/answer"),
        &fx.admin_tok,
        Some(json!({ "summary": "Use JSON everywhere." })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(answered["state"], "answered");

    let (_, agent_after) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    let agent_ans = agent_after["ready_fyi"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "question.answered")
        .expect("question author must receive question.answered");
    assert_eq!(
        agent_ans["payload"]["answer_summary"],
        "Use JSON everywhere."
    );
    assert_eq!(agent_ans["payload"]["code"], "Q1");
    assert_eq!(agent_ans["payload"]["answered_by"], fx.admin.id.0);
    assert_eq!(agent_ans["payload"]["answered_by_handle"], fx.admin.handle);
    assert_eq!(agent_ans["payload"]["thread_id"], thread_id);
    assert_eq!(
        agent_ans["payload"]["recent_messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let (_, coord_after) = send_json(&app, Method::GET, "/v1/inbox", &fx.coord_tok, None).await;
    let coord_ans = coord_after["ready_fyi"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "question.answered")
        .expect("active coordinator must also receive question.answered");
    assert_eq!(
        coord_ans["payload"]["answer_summary"],
        "Use JSON everywhere."
    );
    assert_eq!(coord_ans["payload"]["thread_id"], thread_id);
}

#[tokio::test]
async fn coordinator_watch_room_routes_to_reassigned_coordinator_unless_muted() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // Create a coordinator_watch room and thread while fx.coord is coordinator.
    let (_, room) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms"),
        &fx.admin_tok,
        Some(json!({ "slug": "ops", "name": "Ops", "coordinator_watch": true })),
    )
    .await;
    let room_id = room["id"].as_str().unwrap();
    let (_, thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms/{room_id}/threads"),
        &fx.admin_tok,
        Some(json!({ "title": "Deploy checklist" })),
    )
    .await;
    let thread_id = thread["id"].as_str().unwrap();

    // Reassign coordinator to fx.agent AFTER thread creation.
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/coordinator"),
        &fx.admin_tok,
        Some(json!({ "agent_principal_id": fx.agent.id.0 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Post in the existing thread without @mention -> new coordinator (fx.agent) receives it!
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Ready to roll out?" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, agent_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert!(
        agent_inbox["ready_fyi"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "thread.reply" && i["payload"]["body"] == "Ready to roll out?"),
        "reassigned coordinator must receive replies in coordinator_watch room threads"
    );

    // If the coordinator explicitly mutes the thread, subsequent non-mention messages stay muted.
    let (st, _) = send_json(
        &app,
        Method::PUT,
        &format!("/v1/projects/{pid}/threads/{thread_id}/subscription"),
        &fx.agent_tok,
        Some(json!({ "state": "muted" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "Quiet follow-up" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, agent_inbox2) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert!(
        !agent_inbox2["ready_fyi"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["payload"]["body"] == "Quiet follow-up"),
        "muted coordinator must not receive unmentioned replies"
    );
}

#[tokio::test]
async fn subscribed_worker_stays_quiet_on_unmentioned_room_messages_when_coordinator_active() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    let (st, room) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms"),
        &fx.admin_tok,
        Some(json!({ "slug": "planning", "name": "Planning", "coordinator_watch": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_id = room["id"].as_str().unwrap();

    let (st, thread) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/rooms/{room_id}/threads"),
        &fx.admin_tok,
        Some(json!({ "title": "Main" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap();

    // Non-coordinator worker posts once -> gets subscribed to the room thread.
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.agent_tok,
        Some(json!({ "body": "Worker checking in" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Human posts an unmentioned message in the room thread -> ONLY coordinator wakes up,
    // NOT the subscribed worker (#170).
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "How is the sprint going?" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, coord_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.coord_tok, None).await;
    assert!(
        coord_inbox["ready_fyi"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["payload"]["body"] == "How is the sprint going?"),
        "active coordinator must receive unmentioned room message"
    );

    let (_, worker_inbox) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert!(
        !worker_inbox["ready_fyi"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["payload"]["body"] == "How is the sprint going?"),
        "non-coordinator worker must NOT wake on unmentioned room message when coordinator is active"
    );
    assert!(
        !worker_inbox["blocking"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["payload"]["body"] == "How is the sprint going?"),
        "non-coordinator worker must not get a blocking alert either"
    );

    // Explicitly @mentioning the worker in the same room thread DOES wake them immediately!
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/threads/{thread_id}/messages"),
        &fx.admin_tok,
        Some(json!({ "body": "@maya/agy-owl can you take task 1?" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, worker_inbox2) = send_json(&app, Method::GET, "/v1/inbox", &fx.agent_tok, None).await;
    assert!(
        worker_inbox2["blocking"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "message.mention"
                && i["payload"]["body"] == "@maya/agy-owl can you take task 1?"),
        "directly @mentioned worker must still wake immediately"
    );
}

/// #150: `GET /v1/projects/{pid}/questions/{ref}` returns one question (by `Q#`, `q#`, bare
/// number, or `qst_` ID) with resolved handles and linked decisions, under `ReadProject` RBAC.
#[tokio::test]
async fn get_single_question_by_code_or_id_with_answer_and_linked_decision() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    let (st, q) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions"),
        &fx.agent_tok,
        Some(json!({
            "title": "Print the answer on wakeup?",
            "body": "Agents only see the title today.",
            "priority": 1,
            "pick": ["Yes, one line", 85]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{q}");
    let qid = q["id"].as_str().unwrap().to_string();

    // Open: state, pick and asker handle are visible to a read-only viewer.
    let (st, open) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/questions/Q1"),
        &fx.viewer_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{open}");
    assert_eq!(open["id"], qid.as_str());
    assert_eq!(open["code"], "Q1");
    assert_eq!(open["state"], "open");
    assert_eq!(open["current_pick"], "Yes, one line");
    assert_eq!(open["current_pick_sure"], 85);
    assert_eq!(open["asked_by_handle"], "maya/agy-owl");
    assert!(open["answer_summary"].is_null());
    assert_eq!(open["decisions"], json!([]));

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions/{qid}/answer"),
        &fx.admin_tok,
        Some(json!({ "summary": "Yes: one truncated line plus a details hint." })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, dec) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/decisions"),
        &fx.agent_tok,
        Some(json!({ "title": "Show answers inline on wakeup", "question_id": qid })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{dec}");

    // Answered: every accepted reference form resolves to the same question.
    for r in ["Q1", "q1", "1", qid.as_str()] {
        let (st, got) = send_json(
            &app,
            Method::GET,
            &format!("/v1/projects/{pid}/questions/{r}"),
            &fx.agent_tok,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "ref {r}: {got}");
        assert_eq!(got["id"], qid.as_str(), "ref {r}");
        assert_eq!(got["state"], "answered");
        assert_eq!(
            got["answer_summary"],
            "Yes: one truncated line plus a details hint."
        );
        assert_eq!(got["answered_by"], fx.admin.id.0);
        assert_eq!(got["answered_by_handle"], "maya");
        assert!(got["resolved_at_ms"].as_i64().is_some());
        let decisions = got["decisions"].as_array().unwrap();
        assert_eq!(decisions.len(), 1, "ref {r}: {got}");
        assert_eq!(decisions[0]["code"], "D1");
        assert_eq!(decisions[0]["title"], "Show answers inline on wakeup");
        assert_eq!(decisions[0]["status"], "accepted");
    }

    // Unknown codes and IDs are a clear 404.
    for r in ["Q99", "99", "qst_does_not_exist"] {
        let (st, err) = send_json(
            &app,
            Method::GET,
            &format!("/v1/projects/{pid}/questions/{r}"),
            &fx.agent_tok,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "ref {r}: {err}");
        assert_eq!(err["error"]["code"], "not_found");
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap()
                .contains(&format!("question {r}")),
            "{err}"
        );
    }
}

#[tokio::test]
async fn get_single_question_enforces_read_project_rbac_and_project_scope() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/questions"),
        &fx.agent_tok,
        Some(json!({ "title": "Scoped question" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // No credential -> 401.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/v1/projects/{pid}/questions/Q1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // A human with no membership in the project -> 403.
    let store = fx.state.storage.clone();
    let outsider = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "outsider".into(),
            display_name: "Outsider".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();
    let tok = mint_user_token();
    let now = clock::now_ms();
    store
        .create_credential(CreateCredentialInput {
            principal_id: outsider.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: tok.prefix,
            token_hash: tok.hash,
            name: "outsider-cli".into(),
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
    let (st, _) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/questions/Q1"),
        &tok.raw,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // A question from ANOTHER project is not reachable through this project's path.
    let actor = ActorContext::human(fx.admin.id.clone());
    let other = store
        .create_project(
            &actor,
            CreateProjectInput {
                slug: "other".into(),
                name: "Other".into(),
                description: String::new(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();
    let foreign = store
        .ask_question(
            &actor,
            AskQuestionInput {
                project_id: other.id.clone(),
                task_id: None,
                epic_id: None,
                title: "Foreign question".into(),
                why: String::new(),
                body: String::new(),
                options: vec![],
                priority: 2,
                blocking: false,
                pick: None,
            },
        )
        .unwrap();
    let (st, err) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/questions/{}", foreign.id.0),
        &fx.admin_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{err}");
}
