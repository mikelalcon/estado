//! Integration tests for Phase 4b (81): Declarative Harnesses, Quality Gates,
//! Commit-SHA Staleness, Specialist Pipelines, Human Approval Routing, Waivers,
//! Emergency Brake, and Max-Retry Loop Cap Runaway Safety.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::clock;
use estado_core::domain::PrincipalKind;
use estado_core::identity::{CredentialKind, ProjectRole, ServerRole};
use estado_core::ids::{PrincipalId, ProjectId};
use estado_core::storage::{CreateCredentialInput, EnsurePrincipalInput, Storage};
use estado_server::tokens::mint_user_token;
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct TestEnv {
    _dir: tempfile::TempDir,
    app: axum::Router,
    storage: Arc<dyn Storage>,
    project_id: String,
    admin_tok: String,
    admin_id: PrincipalId,
    member_tok: String,
    member_id: PrincipalId,
}

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "failed to parse JSON ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    })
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
    let req = if let Some(b) = body {
        builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let json = read_json(resp).await;
    (status, json)
}

async fn setup_env() -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("harness_gates.db");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());

    let maya = storage
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "maya".into(),
            display_name: "Maya".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();
    storage
        .set_principal_server_role(&maya.id, ServerRole::Admin)
        .unwrap();

    let john = storage
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "john".into(),
            display_name: "John".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();

    let now = clock::now_ms();
    let maya_tok = mint_user_token();
    storage
        .create_credential(CreateCredentialInput {
            principal_id: maya.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: maya_tok.prefix,
            token_hash: maya_tok.hash,
            name: "maya-laptop".into(),
            scopes: vec!["project:read".into(), "project:write".into()],
            project_id: None,
            session_id: Some("sess-maya".into()),
            parent_session_id: None,
            parent_credential_id: None,
            policy_json: None,
            sliding_ttl_secs: 3600,
            idle_expires_at_ms: now + 3_600_000,
            absolute_expires_at_ms: now + 86_400_000,
        })
        .unwrap();

    let john_tok = mint_user_token();
    storage
        .create_credential(CreateCredentialInput {
            principal_id: john.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: john_tok.prefix,
            token_hash: john_tok.hash,
            name: "john-laptop".into(),
            scopes: vec!["project:read".into(), "project:write".into()],
            project_id: None,
            session_id: Some("sess-john".into()),
            parent_session_id: None,
            parent_credential_id: None,
            policy_json: None,
            sliding_ttl_secs: 3600,
            idle_expires_at_ms: now + 3_600_000,
            absolute_expires_at_ms: now + 86_400_000,
        })
        .unwrap();

    let state = AppState::new(Arc::clone(&storage), ServerConfig::default());
    let app = build_router(state);

    // Create project as maya (becomes ProjectAdmin automatically).
    let (st, proj) = send_json(
        &app,
        Method::POST,
        "/v1/projects",
        Some(&maya_tok.raw),
        Some(json!({ "slug": "harness-proj", "name": "Harness Test Project" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let project_id = proj["id"].as_str().unwrap().to_string();

    // Add john as a regular project Member (NOT ProjectAdmin).
    let (st, _) = send_json(
        &app,
        Method::PUT,
        &format!("/v1/projects/{project_id}/members/{}", john.id.0),
        Some(&maya_tok.raw),
        Some(json!({ "role": ProjectRole::Member })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    TestEnv {
        _dir: dir,
        app,
        storage,
        project_id,
        admin_tok: maya_tok.raw,
        admin_id: maya.id,
        member_tok: john_tok.raw,
        member_id: john.id,
    }
}

async fn join_agent(
    env: &TestEnv,
    owner_tok: &str,
    slug: &str,
    role_profile: &str,
    tool: &str,
    session_id: &str,
) -> (String, String) {
    let (st, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{}/agents/join", env.project_id),
        Some(owner_tok),
        Some(json!({
            "slug": slug,
            "role_profile": role_profile,
            "tool": tool,
            "session_id": session_id,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "join agent failed: {body}");
    (
        body["token"].as_str().unwrap().to_string(),
        body["principal"]["id"].as_str().unwrap().to_string(),
    )
}

async fn create_task(env: &TestEnv, title: &str) -> String {
    let (st, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{}/tasks", env.project_id),
        Some(&env.admin_tok),
        Some(json!({
            "title": title,
            "description": "Test task for harness verification",
            "priority": 1,
            "size": "M",
            "area_tags": ["backend", "security"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create task failed: {body}");
    body["id"].as_str().unwrap().to_string()
}

// ---------------------------------------------------------------------------
// Test 1: Presets, pr_merge epic/milestone rejection, locked org_baseline
//         anti-weakening, and untrusted worker branch repo_yaml rejection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn presets_validation_locked_org_baseline_and_untrusted_repo_yaml() {
    let env = setup_env().await;
    let pid = &env.project_id;

    // 1. List all 4 built-in presets.
    let (st, presets) = send_json(&env.app, Method::GET, "/v1/harness/presets", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let ids: Vec<&str> = presets
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            "minimal",
            "solo_subagent_review",
            "cross_tool_adversarial",
            "autonomous_specialists",
            "risk_tiered",
            "team_peer_review"
        ]
    );
    // Autonomous specialists preset must NOT bundle a forced human_approval gate.
    let auto_spec = presets
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "autonomous_specialists")
        .unwrap();
    assert_eq!(auto_spec["autonomous"], true);
    let auto_rules = auto_spec["policy"]["rules"].as_array().unwrap();
    assert!(
        !auto_rules
            .iter()
            .any(|r| r["gate"]["kind"] == "human_approval"),
        "autonomous_specialists must not force human_approval"
    );

    // 2. Reject pr_merge scoped to epic or milestone (400).
    let bad_pr_epic = r#"
version: 1
rules:
  - id: bad-epic-pr
    name: Invalid epic PR gate
    scope:
      entity_kinds: [epic]
    gate:
      kind: pr_merge
      trigger: manual
"#;
    let (st, err) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/project_db"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": bad_pr_epic })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400, got: {err}");

    let bad_pr_ms = r#"
version: 1
rules:
  - id: bad-ms-pr
    name: Invalid milestone PR gate
    scope:
      entity_kinds: [milestone]
    gate:
      kind: pr_merge
      trigger: auto_after_ci
"#;
    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/project_db"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": bad_pr_ms })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. Reject untrusted worker-branch repo_yaml (403).
    let repo_yaml = r#"
version: 1
rules:
  - id: repo-tests
    name: Repo tests
    gate:
      kind: deterministic_check
      commands: ["cargo test"]
"#;
    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/repo_yaml"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": repo_yaml, "trusted_branch": false })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Trusted branch repo_yaml succeeds.
    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/repo_yaml"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": repo_yaml, "trusted_branch": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 4. Set locked org_baseline (ServerAdmin human).
    let org_baseline = r#"
version: 1
max_gate_retries: 3
rules:
  - id: org-peer-review
    name: Org peer review
    gate:
      kind: independent_review
      independence: distinct_tool
      require_subagent_ro: false
"#;
    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/org_baseline"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": org_baseline, "locked": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Attempting to weaken locked org_baseline from project_db MUST fail with 400!
    let weaken_yaml = r#"
version: 1
rules:
  - id: org-peer-review
    name: Weakened session review
    gate:
      kind: independent_review
      independence: distinct_session
"#;
    let (st, err) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/project_db"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": weaken_yaml })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400, got: {err}");

    // Tightening locked org_baseline (distinct_tool -> distinct_owner, retries 3 -> 2) succeeds!
    let tighten_yaml = r#"
version: 1
max_gate_retries: 2
rules:
  - id: org-peer-review
    name: Stricter distinct owner review
    gate:
      kind: independent_review
      independence: distinct_owner
"#;
    let (st, resp) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/project_db"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": tighten_yaml })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "tighten failed: {resp}");
    assert_eq!(resp["compiled"]["max_gate_retries"], 2);
}

// ---------------------------------------------------------------------------
// Test 2: submit-review -> InReview (<=99%), Blocking inbox alert, agent 403
//         on human_approval, human approves -> auto_complete_on_pass Done (100%),
//         plus Emergency Brake (paused -> 423 Locked)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn submit_review_in_review_human_approval_auto_complete_and_emergency_brake() {
    let env = setup_env().await;
    let pid = &env.project_id;
    let (worker_tok, _) =
        join_agent(&env, &env.admin_tok, "worker-1", "worker", "codex", "s-w1").await;
    let (reviewer_tok, _) = join_agent(
        &env,
        &env.admin_tok,
        "reviewer-1",
        "reviewer",
        "claude",
        "s-r1",
    )
    .await;

    let policy = r#"
version: 1
auto_complete_on_pass: true
max_gate_retries: 3
rules:
  - id: ci-tests
    name: Cargo tests
    gate:
      kind: deterministic_check
      commands: ["cargo test"]
      require_github_ci: false
  - id: peer-review
    name: Independent review
    gate:
      kind: independent_review
      independence: distinct_session
  - id: human-signoff
    name: Human approval
    gate:
      kind: human_approval
      min_approvals: 1
"#;
    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/project_db"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": policy })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let tid = create_task(&env, "Implement OAuth token rotation").await;

    // Verify Emergency Brake blocks submit-review with 423 Locked when paused.
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/pause"),
        Some(&env.admin_tok),
        Some(json!({ "paused": true, "reason": "incident freeze" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, paused_err) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/submit-review"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-abc1" })),
    )
    .await;
    assert_eq!(st, StatusCode::LOCKED, "expected 423, got: {paused_err}");
    assert_eq!(paused_err["error"]["code"], "ERR_PAUSED");

    // Unpause project.
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/pause"),
        Some(&env.admin_tok),
        Some(json!({ "paused": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Submit review -> enters InReview (<= 99%) and spawns 3 gate runs + Blocking human inbox alerts.
    let (st, sr) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/submit-review"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-abc1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "submit-review failed: {sr}");
    assert_eq!(sr["outcome"], "entered_review");
    assert_eq!(sr["task"]["status"], "in_review");
    assert!(sr["task"]["pct"].as_u64().unwrap() <= 99);

    let runs = sr["gate_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    let ci_id = runs.iter().find(|r| r["rule_id"] == "ci-tests").unwrap()["id"]
        .as_str()
        .unwrap();
    let rev_id = runs.iter().find(|r| r["rule_id"] == "peer-review").unwrap()["id"]
        .as_str()
        .unwrap();
    let human_id = runs
        .iter()
        .find(|r| r["rule_id"] == "human-signoff")
        .unwrap()["id"]
        .as_str()
        .unwrap();

    // Verify Tier 1 Blocking inbox item was enqueued for both human admin and member.
    let admin_inbox = env
        .storage
        .list_inbox_items(
            &env.admin_id,
            Some(&ProjectId(pid.clone())),
            Some(estado_core::identity::InboxTier::Blocking),
            false,
            20,
        )
        .unwrap();
    assert!(
        admin_inbox
            .iter()
            .any(|i| i.kind == "harness.human_approval"
                && i.entity_id.as_deref() == Some(tid.as_str())),
        "expected Blocking human_approval inbox alert for admin, got: {admin_inbox:?}"
    );
    let member_inbox = env
        .storage
        .list_inbox_items(
            &env.member_id,
            Some(&ProjectId(pid.clone())),
            Some(estado_core::identity::InboxTier::Blocking),
            false,
            20,
        )
        .unwrap();
    assert!(
        member_inbox
            .iter()
            .any(|i| i.kind == "harness.human_approval"
                && i.entity_id.as_deref() == Some(tid.as_str())),
        "expected Blocking human_approval inbox alert for member, got: {member_inbox:?}"
    );

    // Pass deterministic_check and independent_review.
    let (st, v1) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{ci_id}/verdict"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-abc1", "verdict": "passed", "note": "all tests green" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "ci verdict failed: {v1}");
    assert_eq!(v1["auto_completed"], false);

    let (st, v2) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{rev_id}/verdict"),
        Some(&reviewer_tok),
        Some(json!({ "commit_sha": "sha-abc1", "verdict": "passed", "note": "LGTM" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "review verdict failed: {v2}");
    assert_eq!(v2["auto_completed"], false);

    // Agent trying to approve human_approval MUST get 403 Forbidden!
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{human_id}/verdict"),
        Some(&reviewer_tok),
        Some(json!({ "commit_sha": "sha-abc1", "verdict": "passed" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Human approves -> auto_complete_on_pass transitions task to Done (100%)!
    let (st, v3) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{human_id}/verdict"),
        Some(&env.admin_tok),
        Some(json!({ "commit_sha": "sha-abc1", "verdict": "passed", "note": "Ship it" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "human verdict failed: {v3}");
    assert_eq!(v3["auto_completed"], true);
    assert_eq!(v3["task"]["status"], "done");
    assert_eq!(v3["task"]["pct"], 100);
}

// ---------------------------------------------------------------------------
// Test 3: Commit-SHA staleness invalidation & 409 Conflict late-verdict guard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn commit_sha_staleness_invalidation_rejects_late_verdict_with_409() {
    let env = setup_env().await;
    let pid = &env.project_id;
    let (worker_tok, _) =
        join_agent(&env, &env.admin_tok, "w-stale", "worker", "codex", "s-st1").await;

    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/server_preset"),
        Some(&env.admin_tok),
        Some(json!({ "preset": "minimal" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let tid = create_task(&env, "Staleness guard task").await;

    // Submit SHA 1.
    let (st, sr1) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/submit-review"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-v1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let old_run_id = sr1["gate_runs"][0]["id"].as_str().unwrap().to_string();

    // Push SHA 2 -> invalidates SHA 1 runs as `stale`.
    let (st, sr2) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/submit-review"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-v2" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let new_run_id = sr2["gate_runs"][0]["id"].as_str().unwrap().to_string();
    assert_ne!(old_run_id, new_run_id);

    // Late verdict against old_run_id MUST be rejected with 409 Conflict!
    let (st, err) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{old_run_id}/verdict"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-v1", "verdict": "passed" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "expected 409, got: {err}");

    // Wrong commit_sha against new_run_id MUST also be rejected with 409 Conflict!
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{new_run_id}/verdict"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-v1", "verdict": "passed" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Snapshot shows old run `stale` and new run `pending`.
    let (st, snap) = send_json(
        &env.app,
        Method::GET,
        &format!("/v1/projects/{pid}/tasks/{tid}/gates"),
        Some(&env.admin_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let all_runs = snap["gate_runs"].as_array().unwrap();
    assert_eq!(
        all_runs.iter().find(|r| r["id"] == old_run_id).unwrap()["status"],
        "stale"
    );
    assert_eq!(
        all_runs.iter().find(|r| r["id"] == new_run_id).unwrap()["status"],
        "pending"
    );
}

// ---------------------------------------------------------------------------
// Test 4: IndependentReview self-review rejection (403) + distinct_owner check
// ---------------------------------------------------------------------------

#[tokio::test]
async fn independent_review_rejects_self_review_and_enforces_distinct_owner() {
    let env = setup_env().await;
    let pid = &env.project_id;
    let (author_tok, _) = join_agent(
        &env,
        &env.admin_tok,
        "author-codex",
        "worker",
        "codex",
        "s-a1",
    )
    .await;
    let (same_owner_rev_tok, _) = join_agent(
        &env,
        &env.admin_tok,
        "rev-claude",
        "reviewer",
        "claude",
        "s-r2",
    )
    .await;
    let (other_owner_rev_tok, _) = join_agent(
        &env,
        &env.member_tok,
        "john-rev",
        "reviewer",
        "claude",
        "s-jr1",
    )
    .await;

    let policy = r#"
version: 1
rules:
  - id: distinct-owner-review
    name: Distinct owner peer review
    gate:
      kind: independent_review
      independence: distinct_owner
"#;
    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/project_db"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": policy })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let tid = create_task(&env, "Sensitive payment handler").await;
    let (st, sr) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/submit-review"),
        Some(&author_tok),
        Some(json!({ "commit_sha": "sha-pay1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let run_id = sr["gate_runs"][0]["id"].as_str().unwrap();

    // 1. Author self-review -> 403 Forbidden.
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{run_id}/verdict"),
        Some(&author_tok),
        Some(json!({ "commit_sha": "sha-pay1", "verdict": "passed" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Same-owner reviewer (maya/rev-claude reviewing maya/author-codex) -> 403 under distinct_owner.
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{run_id}/verdict"),
        Some(&same_owner_rev_tok),
        Some(json!({ "commit_sha": "sha-pay1", "verdict": "passed" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. Different-owner reviewer (john/john-rev) -> 200 OK & auto-completes!
    let (st, res) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{run_id}/verdict"),
        Some(&other_owner_rev_tok),
        Some(json!({ "commit_sha": "sha-pay1", "verdict": "passed", "note": "Verified" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "distinct owner review failed: {res}");
    assert_eq!(res["auto_completed"], true);
    assert_eq!(res["task"]["status"], "done");
}

// ---------------------------------------------------------------------------
// Test 5: SpecialistPipeline parallel fan-out & idempotent fix subtask spawn
// ---------------------------------------------------------------------------

#[tokio::test]
async fn specialist_pipeline_fanout_and_idempotent_fix_subtask_spawn() {
    let env = setup_env().await;
    let pid = &env.project_id;
    let (worker_tok, _) =
        join_agent(&env, &env.admin_tok, "w-spec", "worker", "codex", "s-spw").await;
    let (sec_rev_tok, _) = join_agent(
        &env,
        &env.admin_tok,
        "rev-sec",
        "reviewer",
        "claude",
        "s-spr",
    )
    .await;

    let policy = r#"
version: 1
rules:
  - id: specialists
    name: Security & Reliability Pipeline
    gate:
      kind: specialist_pipeline
      specialists: [security, reliability]
      spawn_fix_subtasks: true
"#;
    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/project_db"),
        Some(&env.admin_tok),
        Some(json!({ "yaml": policy })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let tid = create_task(&env, "Add webhook signature verifier").await;

    let (st, sr) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/submit-review"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-hook1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let runs = sr["gate_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);

    let sec_run_id = runs
        .iter()
        .find(|r| r["specialist_role"] == "security")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert!(runs.iter().any(|r| r["specialist_role"] == "reliability"));

    let critical_finding = json!({
        "severity": "critical",
        "file_path": "crates/estado-server/src/webhooks.rs",
        "line": 42,
        "summary": "Non-constant-time HMAC comparison leaks timing side channel"
    });

    // Report the same critical finding twice via /findings AND again in /verdict ->
    // MUST spawn EXACTLY ONE `DEFINED` fix subtask!
    let (st, f1) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{sec_run_id}/findings"),
        Some(&sec_rev_tok),
        Some(json!({
            "commit_sha": "sha-hook1",
            "findings": [critical_finding.clone(), critical_finding.clone()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "findings failed: {f1}");
    assert_eq!(f1["spawned_subtask_ids"].as_array().unwrap().len(), 1);
    let spawned_id = f1["spawned_subtask_ids"][0].as_str().unwrap().to_string();

    // Submit verdict with the exact same finding again -> 0 additional subtasks spawned!
    let (st, v) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{sec_run_id}/verdict"),
        Some(&sec_rev_tok),
        Some(json!({
            "commit_sha": "sha-hook1",
            "verdict": "failed",
            "note": "Timing attack found",
            "findings": [critical_finding]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "specialist verdict failed: {v}");
    assert!(v["spawned_subtask_ids"].as_array().unwrap().is_empty());

    // Verify exactly 1 DEFINED subtask exists under `tid`.
    let subtasks = env
        .storage
        .list_tasks(
            &ProjectId(pid.clone()),
            &estado_core::storage::TaskFilter {
                parent_task_id: Some(estado_core::ids::TaskId(tid.clone())),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(subtasks.len(), 1);
    assert_eq!(subtasks[0].id.0, spawned_id);
    assert_eq!(subtasks[0].status, estado_core::domain::TaskStatus::Defined);
}

// ---------------------------------------------------------------------------
// Test 6: Max-Retry Loop Cap (3 failed cycles -> auto-stall + blocking Q#)
//         and POST /retry-reset clears counter and resumes task
// ---------------------------------------------------------------------------

#[tokio::test]
async fn max_retry_loop_cap_auto_stalls_opens_blocking_question_and_resets() {
    let env = setup_env().await;
    let pid = &env.project_id;
    let (worker_tok, _) =
        join_agent(&env, &env.admin_tok, "w-retry", "worker", "codex", "s-ret").await;

    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/server_preset"),
        Some(&env.admin_tok),
        Some(json!({ "preset": "minimal" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let tid = create_task(&env, "Flaky integration fix").await;

    for (idx, sha) in ["sha-r1", "sha-r2", "sha-r3"].iter().enumerate() {
        let (st, sr) = send_json(
            &env.app,
            Method::POST,
            &format!("/v1/projects/{pid}/tasks/{tid}/submit-review"),
            Some(&worker_tok),
            Some(json!({ "commit_sha": sha })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "cycle {} submit failed: {sr}", idx + 1);
        let run_id = sr["gate_runs"][0]["id"].as_str().unwrap();

        let (st, vr) = send_json(
            &env.app,
            Method::POST,
            &format!("/v1/projects/{pid}/gates/{run_id}/verdict"),
            Some(&worker_tok),
            Some(json!({
                "commit_sha": sha,
                "verdict": "failed",
                "note": format!("test failure #{idx}")
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "cycle {} verdict failed: {vr}", idx + 1);
        assert_eq!(vr["failed_cycles"], (idx + 1) as u64);

        if idx < 2 {
            assert_eq!(vr["retry_cap_triggered"], false);
            assert!(vr["stall_question"].is_null());
        } else {
            assert_eq!(vr["retry_cap_triggered"], true);
            assert_eq!(vr["task"]["status"], "stalled");
            assert_eq!(vr["stall_question"]["blocking"], true);
            assert!(!vr["blocking_human_alerts"].as_array().unwrap().is_empty());
        }
    }

    // Agent cannot call retry-reset (403 Forbidden).
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/retry-reset"),
        Some(&worker_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Human resets retry cap -> counter resets to 0 and task resumes to InProgress!
    let (st, reset) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/retry-reset"),
        Some(&env.admin_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "retry-reset failed: {reset}");
    assert_eq!(reset["previous_failed_cycles"], 3);
    assert_eq!(reset["failed_cycles"], 0);
    assert_eq!(reset["task"]["status"], "in_progress");
}

// ---------------------------------------------------------------------------
// Test 7: WaiveHarnessGate RBAC (non-admin/agent -> 403, project_admin -> 200
//         and triggers auto_complete_on_pass)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn waive_gate_enforces_project_admin_human_and_triggers_auto_complete() {
    let env = setup_env().await;
    let pid = &env.project_id;
    let (worker_tok, _) =
        join_agent(&env, &env.admin_tok, "w-waive", "worker", "codex", "s-wv").await;

    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/v1/projects/{pid}/harness/server_preset"),
        Some(&env.admin_tok),
        Some(json!({ "preset": "minimal" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let tid = create_task(&env, "Urgent hotfix needing waiver").await;
    let (st, sr) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/tasks/{tid}/submit-review"),
        Some(&worker_tok),
        Some(json!({ "commit_sha": "sha-hotfix1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let run_id = sr["gate_runs"][0]["id"].as_str().unwrap();

    // 1. Agent cannot waive -> 403.
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{run_id}/waive"),
        Some(&worker_tok),
        Some(json!({ "reason": "agent bypass attempt" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Non-admin human Member (john) cannot waive -> 403.
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{run_id}/waive"),
        Some(&env.member_tok),
        Some(json!({ "reason": "member bypass attempt" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. ProjectAdmin human (maya) waives -> 200 OK & auto-completes task to Done (100%)!
    let (st, waived) = send_json(
        &env.app,
        Method::POST,
        &format!("/v1/projects/{pid}/gates/{run_id}/waive"),
        Some(&env.admin_tok),
        Some(json!({ "reason": "CI runner outage; verified locally" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "waive failed: {waived}");
    assert_eq!(waived["gate_run"]["status"], "waived");
    assert_eq!(waived["waiver"]["waived_by"], env.admin_id.0);
    assert_eq!(waived["auto_completed"], true);
    assert_eq!(waived["task"]["status"], "done");
    assert_eq!(waived["task"]["pct"], 100);

    // Verify waiver is visible in GET /tasks/{task_id}/gates.
    let (st, snap) = send_json(
        &env.app,
        Method::GET,
        &format!("/v1/projects/{pid}/tasks/{tid}/gates"),
        Some(&env.admin_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(snap["waivers"].as_array().unwrap().len(), 1);
    assert_eq!(
        snap["waivers"][0]["reason"],
        "CI runner outage; verified locally"
    );
}
