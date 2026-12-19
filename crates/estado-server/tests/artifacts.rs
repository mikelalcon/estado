//! Integration tests for First-Class Artifacts (`A#`, #154):
//! CRUD, revision history, secret redaction, FTS5 search, entity threads, and human approval sign-off.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::clock;
use estado_core::domain::{ActorContext, CodeMode, InboundTrustPolicy, PrincipalKind, TaskSize};
use estado_core::identity::{
    AgentRoleProfile, CredentialKind, DeliveryMode, PoolMode, ProjectRole, ServerRole,
};
use estado_core::ids::ProjectId;
use estado_core::storage::{
    CreateCredentialInput, CreateProjectInput, CreateTaskInput, EnsurePrincipalInput, Storage,
    UpsertProjectAgentInput,
};
use estado_server::tokens::{mint_agent_token, mint_user_token};
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct Fixture {
    _dir: tempfile::TempDir,
    state: AppState,
    project_id: ProjectId,
    human_tok: String,
    agent_tok: String,
    task_code: String,
}

fn setup() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("artifacts_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());

    let human = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "maya".into(),
            display_name: "Maya".into(),
            owner_principal_id: None,
            color: Some("emerald".into()),
        })
        .unwrap();
    store
        .set_principal_server_role(&human.id, ServerRole::Admin)
        .unwrap();

    let agent = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Agent,
            handle: "maya/agy-owl".into(),
            display_name: "Agy Owl".into(),
            owner_principal_id: Some(human.id.clone()),
            color: Some("violet".into()),
        })
        .unwrap();

    let actor = ActorContext::human(human.id.clone());
    let project = store
        .create_project(
            &actor,
            CreateProjectInput {
                slug: "demo".into(),
                name: "Demo".into(),
                description: "Artifacts test".into(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();
    store
        .upsert_membership(&actor, &project.id, &human.id, ProjectRole::ProjectAdmin)
        .unwrap();
    store
        .upsert_project_agent(
            &actor,
            UpsertProjectAgentInput {
                project_id: project.id.clone(),
                principal_id: agent.id.clone(),
                owner_principal_id: Some(human.id.clone()),
                role_profile: AgentRoleProfile::Coordinator,
                pool_mode: PoolMode::OwnerPool,
                delivery_mode: DeliveryMode::Push,
                session_id: Some("sess-1".into()),
                tool: Some("agy".into()),
                max_concurrent_tasks: 2,
                min_quota_pct: Some(10),
                capabilities: vec![],
                worktree_path: None,
            },
        )
        .unwrap();

    let task = store
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: project.id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Build artifacts".into(),
                description: "Design and build artifacts".into(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let now = clock::now_ms();
    let h_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: human.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: h_tok.prefix,
            token_hash: h_tok.hash,
            name: "maya-browser".into(),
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

    let a_tok = mint_agent_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: agent.id.clone(),
            owner_principal_id: Some(human.id.clone()),
            kind: CredentialKind::AgentSession,
            token_prefix: a_tok.prefix,
            token_hash: a_tok.hash,
            name: "agy-owl".into(),
            scopes: vec!["project:read".into(), "agent:work".into()],
            project_id: Some(project.id.clone()),
            session_id: Some("sess-1".into()),
            parent_session_id: None,
            parent_credential_id: None,
            policy_json: None,
            sliding_ttl_secs: 3600,
            idle_expires_at_ms: now + 3_600_000,
            absolute_expires_at_ms: now + 86_400_000,
        })
        .unwrap();

    let state = AppState::new(store, ServerConfig::default());
    Fixture {
        _dir: dir,
        state,
        project_id: project.id,
        human_tok: h_tok.raw,
        agent_tok: a_tok.raw,
        task_code: task.code,
    }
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
    let req = if let Some(val) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        builder.body(Body::from(val.to_string())).unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, json)
}

#[tokio::test]
async fn artifacts_crud_redaction_fts5_revisions_thread_and_human_approval() {
    let fx = setup();
    let app = build_router(fx.state.clone());
    let pid = &fx.project_id.0;

    // 1. Agent creates a Plan artifact linked to the task, with an embedded secret that MUST be redacted.
    let secret_tok = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ123456";
    let (st, created) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/artifacts"),
        &fx.agent_tok,
        Some(json!({
            "kind": "plan",
            "status": "in_review",
            "title": "Artifacts Rollout Plan",
            "content_md": format!("# Rollout\n\nQuantum index plan with leaked {secret_tok} token."),
            "task_code": fx.task_code,
            "commit_sha": "abcdef1234567890",
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "resp={created}");
    assert_eq!(created["code"], "A1");
    assert_eq!(created["kind"], "plan");
    assert_eq!(created["status"], "in_review");
    assert_eq!(created["version"], 1);
    assert_eq!(created["created_by_handle"], "maya/agy-owl");
    assert!(created["redacted_count"].as_u64().unwrap() >= 1);
    assert!(!created["content_md"].as_str().unwrap().contains(secret_tok));
    let art1_id = created["id"].as_str().unwrap().to_string();

    // 2. Human receives an in_review Ready/FYI inbox notification.
    let (st, inbox) = send_json(
        &app,
        Method::GET,
        &format!("/v1/inbox?project_id={pid}"),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let has_review_notif = inbox["ready_fyi"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["kind"] == "artifact.in_review" && i["entity_id"] == art1_id);
    assert!(
        has_review_notif,
        "expected artifact.in_review inbox item: {inbox}"
    );

    // 3. List + filter by kind and task.
    let (st, list) = send_json(
        &app,
        Method::GET,
        &format!(
            "/v1/projects/{pid}/artifacts?kind=plan&task={}",
            fx.task_code
        ),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["code"], "A1");

    // 4. FTS5 search finds A1 by body term and NEVER matches the redacted secret.
    let (st, hits) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/search?q=Quantum&kind=artifact"),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "hits={hits}");
    assert_eq!(hits.as_array().unwrap().len(), 1);
    assert_eq!(hits[0]["code"], "A1");
    assert_eq!(hits[0]["entity_kind"], "artifact");

    let (st, secret_hits) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/search?q={secret_tok}"),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(secret_hits.as_array().unwrap().is_empty());

    // 5. Update A1 by code (case-insensitive) -> bumps version to 2 and records revision history.
    let (st, updated) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/projects/{pid}/artifacts/a1"),
        &fx.agent_tok,
        Some(json!({
            "content_md": "# Rollout v2\n\nUpdated architecture notes.",
            "expected_version": 1,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "updated={updated}");
    assert_eq!(updated["version"], 2);

    // Stale expected_version -> 409 Conflict.
    let (st, _) = send_json(
        &app,
        Method::PATCH,
        &format!("/v1/projects/{pid}/artifacts/A1"),
        &fx.agent_tok,
        Some(json!({ "title": "Stale", "expected_version": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, detail) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/artifacts/A1"),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["revisions"].as_array().unwrap().len(), 2);
    assert_eq!(detail["revisions"][0]["version"], 2);
    assert_eq!(detail["revisions"][1]["version"], 1);

    // 6. Inline entity discussion thread on EntityKind::Artifact works seamlessly.
    let (st, thr) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/entities/artifact/{art1_id}/thread"),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "thr={thr}");
    assert_eq!(thr["entity_kind"], "artifact");
    assert_eq!(thr["entity_id"], art1_id);
    assert!(
        thr["title"].as_str().unwrap().starts_with("A1:"),
        "thread title={}",
        thr["title"]
    );

    // 7. Agent cannot self-approve artifact (403 Forbidden); human approves -> status=approved + clears inbox.
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/artifacts/A1/approve"),
        &fx.agent_tok,
        Some(json!({ "verdict": "approved", "note": "self-approve attempt" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, approved) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/artifacts/A1/approve"),
        &fx.human_tok,
        Some(json!({ "verdict": "approved", "note": "Looks great!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "approved={approved}");
    assert_eq!(approved["artifact"]["status"], "approved");
    assert_eq!(approved["approval"]["verdict"], "approved");

    // 8. Creating A2 superseding A1 marks A1 as superseded; deleting A2 removes it from FTS5.
    let (st, art2) = send_json(
        &app,
        Method::POST,
        &format!("/v1/projects/{pid}/artifacts"),
        &fx.agent_tok,
        Some(json!({
            "kind": "report",
            "title": "Final Benchmark Report",
            "content_md": "UniquePhotonWord benchmark results.",
            "supersedes_artifact_id": "A1",
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "art2={art2}");
    assert_eq!(art2["code"], "A2");

    let (st, art1_after) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/artifacts/A1"),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(art1_after["status"], "superseded");

    let (st, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/v1/projects/{pid}/artifacts/A2"),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, after_del_hits) = send_json(
        &app,
        Method::GET,
        &format!("/v1/projects/{pid}/search?q=UniquePhotonWord&kind=artifact"),
        &fx.human_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(after_del_hits.as_array().unwrap().is_empty());
}
