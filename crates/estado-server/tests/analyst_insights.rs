//! Phase 4c (`82`) integration tests:
//! - Optional `analyst` role join (strictly read-only + `insight:write`, cannot claim coding tasks,
//!   mutually exclusive with `coordinator` -> `409 Conflict`)
//! - 0-token quiet-skip on scheduled runs vs `milestone_closed` hook running even with 0 new events
//! - All 7 deterministic SQLite metric suites over real `tasks`, `task_state_spans`, `questions`,
//!   `approvals`, `scope_ledger`, and `events`
//! - Atomic 1-click promotion (`Task`, `Decision`, `project_admin`-gated `HarnessTweak`) + `409`
//!   duplicate promotion guard + `GET /insights` count `0 -> 1` conditional visibility

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::analyst::{PerformanceReport, RecommendationKind, RecommendationStatus};
use estado_core::clock;
use estado_core::domain::{
    ActorContext, ApprovalVerdict, CapsuleEntityKind, CodeMode, DecisionStatus, EntityKind,
    InboundTrustPolicy, PrincipalKind, TaskSize, TaskStatus, TestStatus,
};
use estado_core::identity::{
    AgentRoleProfile, CredentialKind, DeliveryMode, InboxTier, PoolMode, ProjectRole, ServerRole,
};
use estado_core::ids::{PrincipalId, ProjectId, TaskId};
use estado_core::storage::{
    AskQuestionInput, CheckpointInput, CreateCredentialInput, CreateProjectInput, CreateTaskInput,
    EnsurePrincipalInput, RecordApprovalInput, Storage, TaskTransition, UpdateTaskPatch,
    UpsertProjectAgentInput,
};
use estado_server::tokens::mint_user_token;
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

struct TestFixture {
    _dir: tempfile::TempDir,
    db_path: PathBuf,
    state: AppState,
    project_id: ProjectId,
    mikel_id: PrincipalId,
    mikel_tok: String,
    john_id: PrincipalId,
    john_tok: String,
}

fn setup_fixture() -> TestFixture {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("analyst_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db_path).unwrap());

    let mikel = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "mikel".into(),
            display_name: "Mikel".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();
    store
        .set_principal_server_role(&mikel.id, ServerRole::Admin)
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

    let actor = ActorContext::human(mikel.id.clone());
    let proj = store
        .create_project(
            &actor,
            CreateProjectInput {
                slug: "estado-analyst".into(),
                name: "Estado Analyst".into(),
                description: String::new(),
                root_path: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &mikel.id, ProjectRole::ProjectAdmin)
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &john.id, ProjectRole::Member)
        .unwrap();

    let now = clock::now_ms();
    let mikel_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: mikel.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: mikel_tok.prefix,
            token_hash: mikel_tok.hash,
            name: "mikel-cli".into(),
            scopes: vec!["project:read".into(), "project:write".into()],
            project_id: None,
            session_id: None,
            parent_session_id: None,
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
            sliding_ttl_secs: 3600,
            idle_expires_at_ms: now + 3_600_000,
            absolute_expires_at_ms: now + 86_400_000,
        })
        .unwrap();

    let state = AppState::new(store, ServerConfig::default());
    TestFixture {
        _dir: dir,
        db_path,
        state,
        project_id: proj.id,
        mikel_id: mikel.id,
        mikel_tok: mikel_tok.raw,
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
            Request::builder()
                .method(Method::GET)
                .uri(uri)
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
async fn analyst_join_scopes_claim_block_and_coordinator_mutual_exclusion() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // 1. Join an active coordinator agent via party route.
    let (status, coord_join) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/agents/join"),
        &fx.mikel_tok,
        json!({
            "slug": "agy-coord",
            "tool": "agy",
            "role_profile": "worker"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let coord_pid = coord_join["principal"]["id"].as_str().unwrap().to_string();

    let (status, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/coordinator"),
        &fx.mikel_tok,
        json!({ "agent_principal_id": coord_pid }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 2. Attempting to join the coordinator principal as analyst MUST fail with 409 Conflict
    // (both by matching slug and by explicit principal_id).
    let (status, err_slug) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/join"),
        &fx.mikel_tok,
        json!({ "slug": "agy-coord", "tool": "agy" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "resp={err_slug}");

    let (status, err_pid) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/join"),
        &fx.mikel_tok,
        json!({ "principal_id": coord_pid }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "resp={err_pid}");

    // 3. Join a distinct optional `analyst` agent -> 201 Created with read-only + insights scopes.
    let (status, analyst_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/join"),
        &fx.mikel_tok,
        json!({
            "slug": "retro-owl",
            "display_name": "Retro Analyst",
            "tool": "claude"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "resp={analyst_resp}");
    assert_eq!(analyst_resp["agent"]["role_profile"], "analyst");
    let scopes: Vec<String> = serde_json::from_value(analyst_resp["credential"]["scopes"].clone())
        .unwrap();
    assert_eq!(
        scopes,
        vec![
            "project:read".to_string(),
            "agent:observe".to_string(),
            "insight:write".to_string(),
        ]
    );
    let analyst_tok = analyst_resp["token"].as_str().unwrap().to_string();

    // 4. Analyst token CANNOT join another analyst (human-only -> 403).
    let (status, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/join"),
        &analyst_tok,
        json!({ "slug": "nested-analyst" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 5. Analyst token CANNOT claim coding tasks -> 403 Forbidden.
    let task = fx
        .state
        .storage
        .create_task(
            &ActorContext::human(fx.mikel_id.clone()),
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Coding task".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::S,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let (status, claim_err) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{}/claim", task.id.0),
        &analyst_tok,
        json!({}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "analyst must not be allowed to claim coding tasks: {claim_err}"
    );
}

#[tokio::test]
async fn quiet_skip_zero_events_milestone_hook_and_conditional_insights_visibility() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // 1. Before any run, GET /insights returns count: 0 (UI strictly hides Insights tab).
    let (status, list_before) =
        send_get(&app, &format!("/v1/projects/{pid}/insights"), &fx.mikel_tok).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list_before["count"], 0);
    assert_eq!(list_before["reports"].as_array().unwrap().len(), 0);

    // 2. Join analyst (note: `agent.joined` is roster noise, NOT a meaningful work event).
    let (status, analyst_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/join"),
        &fx.mikel_tok,
        json!({ "slug": "quiet-analyst", "tool": "agy" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let analyst_tok = analyst_resp["token"].as_str().unwrap().to_string();

    // 3. Scheduled run with 0 meaningful events -> 200 OK quiet-skip, 0 reports, 0 inbox items!
    let (status, skip_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/run"),
        &analyst_tok,
        json!({ "trigger": "scheduled" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resp={skip_resp}");
    assert_eq!(skip_resp["skipped"], true);
    assert_eq!(skip_resp["reason"], "no_meaningful_events");
    assert!(skip_resp["report"].is_null());

    let (_, list_after_skip) =
        send_get(&app, &format!("/v1/projects/{pid}/insights"), &fx.mikel_tok).await;
    assert_eq!(list_after_skip["count"], 0);
    let inbox_after_skip = fx
        .state
        .storage
        .list_inbox_items(&fx.mikel_id, Some(&fx.project_id), None, false, 50)
        .unwrap();
    assert!(
        inbox_after_skip.is_empty(),
        "quiet-skip must not enqueue inbox items"
    );

    // 4. Milestone-close trigger runs even with 0 meaningful events -> 201 Created!
    let (status, ms_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/run"),
        &analyst_tok,
        json!({
            "trigger": "milestone_closed",
            "milestone_id": "ms_v2_alpha"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "resp={ms_resp}");
    assert_eq!(ms_resp["skipped"], false);
    assert_eq!(ms_resp["report"]["trigger_kind"], "milestone_closed:ms_v2_alpha");

    // 5. GET /insights now returns count: 1, and human received quiet ReadyFyi inbox notification.
    let (status, list_after_run) =
        send_get(&app, &format!("/v1/projects/{pid}/insights"), &fx.mikel_tok).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list_after_run["count"], 1);
    let report_id = list_after_run["reports"][0]["id"].as_str().unwrap();

    let (status, single) = send_get(
        &app,
        &format!("/v1/projects/{pid}/insights/{report_id}"),
        &fx.mikel_tok,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(single["id"], report_id);

    let inbox = fx
        .state
        .storage
        .list_inbox_items(&fx.mikel_id, Some(&fx.project_id), Some(InboxTier::ReadyFyi), false, 50)
        .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].kind, "insight.published");

    // 6. Another scheduled run immediately afterward (0 new events) quiet-skips again.
    let (status, skip2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/run"),
        &analyst_tok,
        json!({ "trigger": "scheduled" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(skip2["skipped"], true);
}

#[tokio::test]
async fn all_seven_deterministic_sqlite_suites_and_atomic_promotion_rbac() {
    let fx = setup_fixture();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;
    let mikel_actor = ActorContext::human(fx.mikel_id.clone());
    let john_actor = ActorContext::human(fx.john_id.clone());

    // Register two worker agents so Suite 7 tracks cross-agent/tool effectiveness.
    let worker_a = fx
        .state
        .storage
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Agent,
            handle: "mikel/codex-fox".into(),
            display_name: "Codex Fox".into(),
            owner_principal_id: Some(fx.mikel_id.clone()),
            color: None,
        })
        .unwrap();
    let worker_b = fx
        .state
        .storage
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Agent,
            handle: "mikel/claude-lynx".into(),
            display_name: "Claude Lynx".into(),
            owner_principal_id: Some(fx.mikel_id.clone()),
            color: None,
        })
        .unwrap();

    for (w, tool) in [(&worker_a, "codex"), (&worker_b, "claude")] {
        fx.state
            .storage
            .upsert_project_agent(
                &mikel_actor,
                UpsertProjectAgentInput {
                    project_id: fx.project_id.clone(),
                    principal_id: w.id.clone(),
                    owner_principal_id: Some(fx.mikel_id.clone()),
                    tool: Some(tool.into()),
                    role_profile: AgentRoleProfile::Worker,
                    pool_mode: PoolMode::OwnerPool,
                    max_concurrent_tasks: 2,
                    min_quota_pct: None,
                    capabilities: vec!["rust".into()],
                    delivery_mode: DeliveryMode::Push,
                    session_id: None,
                    worktree_path: None,
                },
            )
            .unwrap();
    }

    // Join analyst agent to execute the review.
    let (status, analyst_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/join"),
        &fx.mikel_tok,
        json!({ "slug": "metrics-analyst", "tool": "agy" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let analyst_tok = analyst_resp["token"].as_str().unwrap().to_string();

    // --- Seed real canonical data across all 7 metric suites ---

    // Task 1 (P0, M): stalled on a blocking Q# (Suite 1 & Suite 2).
    let t_p0 = fx
        .state
        .storage
        .create_task(
            &mikel_actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "P0 Auth outage".into(),
                description: String::new(),
                priority: 0,
                size: TaskSize::M,
                area_tags: vec!["auth".into()],
                assignee_principal_id: Some(worker_a.id.clone()),
            },
        )
        .unwrap();
    let q_block = fx
        .state
        .storage
        .ask_question(
            &mikel_actor,
            AskQuestionInput {
                project_id: fx.project_id.clone(),
                task_id: Some(t_p0.id.clone()),
                epic_id: None,
                title: "Rotate OAuth key now?".into(),
                why: "Blocking P0 deploy".into(),
                body: String::new(),
                options: vec!["Yes".into(), "Wait".into()],
                priority: 0,
                blocking: true,
                pick: Some(("Yes".into(), 85)),
            },
        )
        .unwrap();
    fx.state
        .storage
        .transition_task(&mikel_actor, &t_p0.id, TaskTransition::Start, None)
        .unwrap();
    fx.state
        .storage
        .transition_task(
            &mikel_actor,
            &t_p0.id,
            TaskTransition::Stall {
                reason: "Waiting on Q1".into(),
                question_id: Some(q_block.id.clone()),
                stall_kind: Some("question".into()),
            },
            None,
        )
        .unwrap();

    // Task 2 (P1, S): stalled P1 task (Suite 2) + resized S -> XL for scope creep (Suite 6).
    let t_p1 = fx
        .state
        .storage
        .create_task(
            &mikel_actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "P1 Cache invalidation".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::S,
                area_tags: vec!["cache".into()],
                assignee_principal_id: Some(worker_a.id.clone()),
            },
        )
        .unwrap();
    fx.state
        .storage
        .update_task(
            &mikel_actor,
            &t_p1.id,
            UpdateTaskPatch {
                size: Some(TaskSize::XL),
                ..Default::default()
            },
            t_p1.version,
        )
        .unwrap();
    fx.state
        .storage
        .transition_task(&mikel_actor, &t_p1.id, TaskTransition::Start, None)
        .unwrap();
    fx.state
        .storage
        .transition_task(
            &mikel_actor,
            &t_p1.id,
            TaskTransition::Stall {
                reason: "Upstream dependency".into(),
                question_id: None,
                stall_kind: Some("dependency".into()),
            },
            None,
        )
        .unwrap();

    // Task 3 (M, worker_a): completed first-pass approved (Suites 4, 5, 7).
    let t_done_m = fx
        .state
        .storage
        .create_task(
            &mikel_actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Implement metrics endpoint".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::M,
                area_tags: vec!["api".into()],
                assignee_principal_id: Some(worker_a.id.clone()),
            },
        )
        .unwrap();
    fx.state
        .storage
        .transition_task(&mikel_actor, &t_done_m.id, TaskTransition::Start, None)
        .unwrap();
    fx.state
        .storage
        .record_approval(
            &mikel_actor,
            RecordApprovalInput {
                project_id: fx.project_id.clone(),
                entity_kind: EntityKind::Task,
                entity_id: t_done_m.id.0.clone(),
                verdict: ApprovalVerdict::Approved,
                note: Some("Clean first pass".into()),
                commit_sha: Some("abc111".into()),
            },
        )
        .unwrap();
    fx.state
        .storage
        .complete_task(&mikel_actor, &t_done_m.id, Some("done".into()), false)
        .unwrap();

    // Task 4 (L, worker_b): oscillated in review + commit thrashing + changes_requested rejections (Suites 3, 4, 5, 7).
    let t_loop = fx
        .state
        .storage
        .create_task(
            &mikel_actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Refactor sync loop".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::L,
                area_tags: vec!["sync".into()],
                assignee_principal_id: Some(worker_b.id.clone()),
            },
        )
        .unwrap();
    fx.state
        .storage
        .transition_task(&mikel_actor, &t_loop.id, TaskTransition::Start, None)
        .unwrap();
    // 4 checkpoints to trigger commit thrashing (>= 4).
    for i in 0..4 {
        fx.state
            .storage
            .record_checkpoint(
                &mikel_actor,
                CheckpointInput {
                    project_id: fx.project_id.clone(),
                    entity_kind: CapsuleEntityKind::Task,
                    entity_id: t_loop.id.0.clone(),
                    branch: Some("estado/t-4-sync".into()),
                    commit_sha: Some(format!("deadbeef{i}")),
                    pr_url: None,
                    files_touched: vec!["src/sync.rs".into()],
                    test_status: TestStatus::Failing,
                    test_summary: Some("flaky test".into()),
                    remaining_steps: vec![],
                    pitfalls: vec![],
                    note: format!("retry #{i}"),
                },
            )
            .unwrap();
    }
    // Enter review twice (oscillation) & record two rejections.
    fx.state
        .storage
        .transition_task(
            &mikel_actor,
            &t_loop.id,
            TaskTransition::EnterReview { msg: None },
            None,
        )
        .unwrap();
    fx.state
        .storage
        .transition_task(&mikel_actor, &t_loop.id, TaskTransition::Start, None)
        .unwrap();
    fx.state
        .storage
        .transition_task(
            &mikel_actor,
            &t_loop.id,
            TaskTransition::EnterReview { msg: None },
            None,
        )
        .unwrap();
    fx.state
        .storage
        .record_approval(
            &mikel_actor,
            RecordApprovalInput {
                project_id: fx.project_id.clone(),
                entity_kind: EntityKind::Task,
                entity_id: t_loop.id.0.clone(),
                verdict: ApprovalVerdict::ChangesRequested,
                note: Some("missing integration tests".into()),
                commit_sha: Some("deadbeef3".into()),
            },
        )
        .unwrap();
    fx.state
        .storage
        .record_approval(
            &john_actor,
            RecordApprovalInput {
                project_id: fx.project_id.clone(),
                entity_kind: EntityKind::Task,
                entity_id: t_loop.id.0.clone(),
                verdict: ApprovalVerdict::Rejected,
                note: Some("missing integration tests".into()),
                commit_sha: Some("deadbeef3".into()),
            },
        )
        .unwrap();
    fx.state
        .storage
        .complete_task(&mikel_actor, &t_loop.id, Some("eventually done".into()), false)
        .unwrap();

    // Task 5 (S): cancelled to populate `removed_weight` in Suite 6.
    let t_cancel = fx
        .state
        .storage
        .create_task(
            &mikel_actor,
            CreateTaskInput {
                project_id: fx.project_id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Dropped experiment".into(),
                description: String::new(),
                priority: 3,
                size: TaskSize::S,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();
    fx.state
        .storage
        .transition_task(
            &mikel_actor,
            &t_cancel.id,
            TaskTransition::Cancel {
                reason: "out of scope".into(),
            },
            None,
        )
        .unwrap();

    // Backdate timestamps on spans & blocking Q# by realistic durations so latencies & sizing spans
    // are deterministic and non-zero (simulating elapsed wall-clock time without sleeping).
    {
        let conn = Connection::open(&fx.db_path).unwrap();
        let now = clock::now_ms();
        // Blocking Q# asked 2 hours ago; stalled span started 90 minutes ago.
        conn.execute(
            "UPDATE questions SET created_at_ms = ?2 WHERE id = ?1",
            params![q_block.id.0, now - 120 * 60_000],
        )
        .unwrap();
        conn.execute(
            "UPDATE task_state_spans SET started_at_ms = ?2
             WHERE task_id = ?1 AND status = 'stalled'",
            params![t_p0.id.0, now - 90 * 60_000],
        )
        .unwrap();
        conn.execute(
            "UPDATE task_state_spans SET started_at_ms = ?2
             WHERE task_id = ?1 AND status = 'stalled'",
            params![t_p1.id.0, now - 45 * 60_000],
        )
        .unwrap();
        // Give done M task a 20m active span, and done L task a 100m active span (+150% drift vs 2x M).
        conn.execute(
            "UPDATE task_state_spans SET started_at_ms = ?2, ended_at_ms = ?3
             WHERE task_id = ?1 AND status = 'in_progress'",
            params![t_done_m.id.0, now - 25 * 60_000, now - 5 * 60_000],
        )
        .unwrap();
        conn.execute(
            "UPDATE task_state_spans SET started_at_ms = ?2, ended_at_ms = ?3
             WHERE task_id = ?1 AND status = 'in_progress'",
            params![t_loop.id.0, now - 110 * 60_000, now - 10 * 60_000],
        )
        .unwrap();
        // Bump review_cycle on t_loop to 3.
        conn.execute(
            "UPDATE tasks SET review_cycle = 3 WHERE id = ?1",
            params![t_loop.id.0],
        )
        .unwrap();
    }

    // --- Run scheduled analyst review (meaningful events > 0 -> executes!) ---
    let (status, run_resp) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/analyst/run"),
        &analyst_tok,
        json!({ "trigger": "scheduled" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "resp={run_resp}");
    assert_eq!(run_resp["skipped"], false);

    let report: PerformanceReport = serde_json::from_value(run_resp["report"].clone()).unwrap();
    let m = &report.metrics;

    // Suite 1: Human starvation
    assert_eq!(m.human_starvation.open_blocking_questions, 1);
    assert!(m.human_starvation.avg_question_latency_ms >= 100 * 60_000);
    assert!(m.human_starvation.p90_question_latency_ms >= 100 * 60_000);
    assert!(m.human_starvation.party_idle_starvation_ms >= 80 * 60_000);
    assert_eq!(m.human_starvation.starved_task_count, 1);

    // Suite 2: Blocked P0/P1
    assert_eq!(m.blocked_priority.blocked_p0_count, 1);
    assert_eq!(m.blocked_priority.blocked_p1_count, 1);
    assert!(m.blocked_priority.longest_blocked_ms >= 80 * 60_000);
    assert!(m.blocked_priority.blocked_task_ids.contains(&t_p0.id.0));
    assert!(m.blocked_priority.blocked_task_ids.contains(&t_p1.id.0));

    // Suite 3: Loop & commit thrashing
    assert!(m.loop_thrash.review_oscillation_tasks.contains(&t_loop.id.0));
    assert!(m.loop_thrash.commit_thrash_tasks.contains(&t_loop.id.0));
    assert!(m.loop_thrash.total_rework_cycles >= 3);

    // Suite 4: Harness / review rejections
    assert_eq!(m.harness_rejections.total_rejections, 2);
    assert_eq!(
        m.harness_rejections.top_rejection_reasons[0],
        ("missing integration tests".to_string(), 2)
    );
    assert_eq!(m.harness_rejections.first_pass_rate_pct, Some(50));

    // Suite 5: Sizing accuracy
    assert!(m.sizing_accuracy.buckets.len() >= 2);
    let m_bucket = m
        .sizing_accuracy
        .buckets
        .iter()
        .find(|b| b.size == TaskSize::M)
        .unwrap();
    assert_eq!(m_bucket.sample_count, 1);
    assert!(m_bucket.p50_active_ms >= 19 * 60_000);
    let l_bucket = m
        .sizing_accuracy
        .buckets
        .iter()
        .find(|b| b.size == TaskSize::L)
        .unwrap();
    assert_eq!(l_bucket.sample_count, 1);
    assert!(l_bucket.p50_active_ms >= 90 * 60_000);
    assert!(l_bucket.expected_ratio_drift_pct > 50);

    // Suite 6: Scope creep (baseline = M(4)+S(2)+M(4)+L(8)+S(2) = 20; added resize S->XL = +14; removed cancel S = 2; net = +12 -> +60%)
    assert_eq!(m.scope_creep.baseline_weight, 20);
    assert_eq!(m.scope_creep.added_weight, 14);
    assert_eq!(m.scope_creep.removed_weight, 2);
    assert_eq!(m.scope_creep.net_scope_delta_weight, 12);
    assert_eq!(m.scope_creep.scope_creep_pct, 60);

    // Suite 7: Agent/tool effectiveness
    let row_a = m
        .agent_effectiveness
        .rows
        .iter()
        .find(|r| r.principal_id == worker_a.id.0)
        .unwrap();
    assert_eq!(row_a.tool.as_deref(), Some("codex"));
    assert_eq!(row_a.completed_tasks, 1);
    assert_eq!(row_a.approved_first_pass, 1);
    assert_eq!(row_a.changes_requested, 0);
    assert_eq!(row_a.first_pass_approval_pct, Some(100));

    let row_b = m
        .agent_effectiveness
        .rows
        .iter()
        .find(|r| r.principal_id == worker_b.id.0)
        .unwrap();
    assert_eq!(row_b.tool.as_deref(), Some("claude"));
    assert_eq!(row_b.completed_tasks, 1);
    assert_eq!(row_b.approved_first_pass, 0);
    assert_eq!(row_b.changes_requested, 2);
    assert_eq!(row_b.first_pass_approval_pct, Some(0));

    // --- Atomic 1-Click Recommendation Promotion & RBAC ---
    let task_rec = report
        .recommendations
        .iter()
        .find(|r| r.kind == RecommendationKind::Task)
        .expect("expected synthesized Task recommendation");
    let decision_recs: Vec<_> = report
        .recommendations
        .iter()
        .filter(|r| r.kind == RecommendationKind::Decision)
        .collect();
    assert!(
        decision_recs.len() >= 2,
        "expected >= 2 Decision recommendations (starvation + scope creep)"
    );
    let harness_rec = report
        .recommendations
        .iter()
        .find(|r| r.kind == RecommendationKind::HarnessTweak)
        .expect("expected synthesized HarnessTweak recommendation");

    // A) Promote `Task` recommendation as regular member -> creates real canonical Task.
    let (status, prom_task) = send_json(
        &app,
        Method::POST,
        &format!(
            "/v1/projects/{pid}/insights/recommendations/{}/promote",
            task_rec.id
        ),
        &fx.john_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resp={prom_task}");
    assert_eq!(prom_task["promoted_entity_kind"], "task");
    let promoted_task_id = prom_task["promoted_entity_id"].as_str().unwrap().to_string();
    let created_task = fx
        .state
        .storage
        .get_task(&TaskId(promoted_task_id))
        .unwrap();
    assert_eq!(created_task.title, task_rec.title);
    assert_eq!(created_task.status, TaskStatus::Defined);

    // Duplicate promotion of the same recommendation MUST fail with 409 Conflict!
    let (status, dup_err) = send_json(
        &app,
        Method::POST,
        &format!(
            "/v1/projects/{pid}/insights/recommendations/{}/promote",
            task_rec.id
        ),
        &fx.mikel_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "resp={dup_err}");

    // Cannot dismiss an already-promoted recommendation -> 409 Conflict.
    let (status, _) = send_json(
        &app,
        Method::POST,
        &format!(
            "/v1/projects/{pid}/insights/recommendations/{}/dismiss",
            task_rec.id
        ),
        &fx.mikel_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // B) Promote `Decision` recommendation -> creates real canonical Proposed Decision.
    let (status, prom_dec) = send_json(
        &app,
        Method::POST,
        &format!(
            "/v1/projects/{pid}/insights/recommendations/{}/promote",
            decision_recs[0].id
        ),
        &fx.john_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resp={prom_dec}");
    assert_eq!(prom_dec["promoted_entity_kind"], "decision");
    let dec_id = prom_dec["promoted_entity_id"].as_str().unwrap();
    let decisions = fx.state.storage.list_decisions(&fx.project_id).unwrap();
    let created_dec = decisions.iter().find(|d| d.id.0 == dec_id).unwrap();
    assert_eq!(created_dec.status, DecisionStatus::Proposed);
    assert_eq!(created_dec.title, decision_recs[0].title);

    // Dismiss the second Decision recommendation -> status = dismissed.
    let (status, dismiss_resp) = send_json(
        &app,
        Method::POST,
        &format!(
            "/v1/projects/{pid}/insights/recommendations/{}/dismiss",
            decision_recs[1].id
        ),
        &fx.john_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resp={dismiss_resp}");
    assert_eq!(dismiss_resp["recommendation"]["status"], "dismissed");

    // C) Promote `HarnessTweak` recommendation:
    // - Non-admin member (`john`) MUST get 403 Forbidden!
    let (status, member_forbid) = send_json(
        &app,
        Method::POST,
        &format!(
            "/v1/projects/{pid}/insights/recommendations/{}/promote",
            harness_rec.id
        ),
        &fx.john_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "resp={member_forbid}");

    // - Analyst agent MUST get 403 Forbidden!
    let (status, agent_forbid) = send_json(
        &app,
        Method::POST,
        &format!(
            "/v1/projects/{pid}/insights/recommendations/{}/promote",
            harness_rec.id
        ),
        &analyst_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "resp={agent_forbid}");

    // - `project_admin` (`mikel`) succeeds -> creates Proposed `[HarnessTweak]` Decision!
    let (status, prom_ht) = send_json(
        &app,
        Method::POST,
        &format!(
            "/v1/projects/{pid}/insights/recommendations/{}/promote",
            harness_rec.id
        ),
        &fx.mikel_tok,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resp={prom_ht}");
    assert_eq!(prom_ht["promoted_entity_kind"], "decision");
    assert_eq!(
        prom_ht["recommendation"]["status"],
        serde_json::to_value(RecommendationStatus::Promoted).unwrap()
    );
    let ht_dec_id = prom_ht["promoted_entity_id"].as_str().unwrap();
    let decisions_after = fx.state.storage.list_decisions(&fx.project_id).unwrap();
    let ht_dec = decisions_after.iter().find(|d| d.id.0 == ht_dec_id).unwrap();
    assert!(ht_dec.title.starts_with("[HarnessTweak]"));
    assert_eq!(ht_dec.status, DecisionStatus::Proposed);
}
