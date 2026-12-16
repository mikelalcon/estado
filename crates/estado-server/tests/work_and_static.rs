//! Integration tests for Work/Overview/Search REST routes, `77.7` awaiting_approval
//! auto-clearing owner Blocking alerts, and `78.2` Web PWA static asset + CSP + SPA serving.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::clock;
use estado_core::domain::{ActorContext, CodeMode, InboundTrustPolicy, PrincipalKind};
use estado_core::identity::{CredentialKind, ProjectRole, ServerRole};
use estado_core::storage::{CreateCredentialInput, EnsurePrincipalInput, Storage};
use estado_server::tokens::mint_user_token;
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn json_req(method: Method, uri: &str, token: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn setup_human_state(web_dist_dir: Option<std::path::PathBuf>) -> (tempfile::TempDir, AppState, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("work_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());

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

    let now = clock::now_ms();
    let mikel_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: mikel.id,
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: mikel_tok.prefix,
            token_hash: mikel_tok.hash,
            name: "laptop".into(),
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
            principal_id: john.id,
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: john_tok.prefix,
            token_hash: john_tok.hash,
            name: "john-laptop".into(),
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

    let cfg = ServerConfig {
        web_dist_dir,
        ..ServerConfig::default()
    };
    (dir, AppState::new(store, cfg), mikel_tok.raw, john_tok.raw)
}

#[tokio::test]
async fn work_crud_overview_metrics_search_and_emergency_brake() {
    let (_dir, state, mikel_tok, _john_tok) = setup_human_state(None);
    let app = build_router(state);

    // 1. Create project
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/projects")
                .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "slug": "v2-app", "name": "Estado v2" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let proj = read_json(resp).await;
    let pid = proj["id"].as_str().unwrap().to_string();

    // 2. Create milestone, epic, parent task, and done subtask
    let ms = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/v1/projects/{pid}/milestones"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "slug": "m1", "title": "Milestone 1" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let mid = ms["id"].as_str().unwrap().to_string();

    let epic = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/v1/projects/{pid}/epics"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "milestone_id": mid,
                            "title": "Auth & Sync",
                            "outcome": "Users can pair devices seamlessly",
                            "priority": 1
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let eid = epic["id"].as_str().unwrap().to_string();

    let task = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/v1/projects/{pid}/tasks"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "epic_id": eid,
                            "title": "Implement passkey login",
                            "description": "WebAuthn Ed25519 challenge verification",
                            "priority": 1,
                            "size": "M"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let tid = task["id"].as_str().unwrap().to_string();

    let sub = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/v1/projects/{pid}/tasks/{tid}/subtasks"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "title": "Sign count check", "size": "S" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let sub_id = sub["id"].as_str().unwrap().to_string();

    // Complete subtask while parent stays open -> overview must clamp parent to 99% & ready_to_close=true
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/projects/{pid}/tasks/{sub_id}/complete"))
                .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 3. Overview metrics check
    let ov = read_json(
        app.clone()
            .oneshot(
                Request::get(format!("/v1/projects/{pid}/overview"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(ov["metrics"]["task_rollups"][0]["pct"], 99);
    assert_eq!(ov["metrics"]["task_rollups"][0]["ready_to_close"], true);
    assert_eq!(ov["insights_count"], 0);
    assert_eq!(
        ov["metrics"]["next_deliverable"]["title"],
        "Auth & Sync"
    );

    // 4. FTS5 search finds the task by description word
    let hits = read_json(
        app.clone()
            .oneshot(
                Request::get(format!("/v1/projects/{pid}/search?q=WebAuthn"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(!hits.as_array().unwrap().is_empty());

    // 5. Emergency Brake pause/resume
    let paused = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/v1/projects/{pid}/pause"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "paused": true, "reason": "human review" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(paused["paused"], true);
}

#[tokio::test]
async fn awaiting_approval_telemetry_enqueues_and_autoclears_owner_blocking_alert() {
    let (_dir, state, mikel_tok, john_tok) = setup_human_state(None);
    let app = build_router(state.clone());

    // Create project and add John as Member
    let mikel = state
        .storage
        .get_principal_by_handle("mikel")
        .unwrap()
        .unwrap();
    let john = state
        .storage
        .get_principal_by_handle("john")
        .unwrap()
        .unwrap();
    let actor = ActorContext::human(mikel.id.clone());
    let proj = state
        .storage
        .create_project(
            &actor,
            estado_core::storage::CreateProjectInput {
                slug: "approval".into(),
                name: "Approval Test".into(),
                description: String::new(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();
    state
        .storage
        .upsert_membership(&actor, &proj.id, &mikel.id, ProjectRole::ProjectAdmin)
        .unwrap();
    state
        .storage
        .upsert_membership(&actor, &proj.id, &john.id, ProjectRole::Member)
        .unwrap();

    // Mikel joins BYOA agent @mikel/claude-fox
    let joined = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/v1/projects/{}/agents/join", proj.id.0))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "slug": "claude-fox" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let agent_tok = joined["token"].as_str().unwrap().to_string();

    // Agent enters `awaiting_approval`
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/v1/projects/{}/agents/me/telemetry", proj.id.0))
                .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "presence_state": "awaiting_approval",
                        "approval_summary": "run_command (BypassSandbox): cargo test",
                        "approval_source": "hook_exact"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let tel = read_json(resp).await;
    assert_eq!(tel["presence_state"], "awaiting_approval");
    assert_eq!(
        tel["approval_summary"],
        "run_command (BypassSandbox): cargo test"
    );

    // Owner (Mikel) sees 1 Blocking inbox item; non-owner (John) sees 0!
    let mikel_inbox = read_json(
        app.clone()
            .oneshot(
                Request::get("/v1/inbox")
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(mikel_inbox["counts"]["blocking"], 1);
    assert_eq!(
        mikel_inbox["blocking"][0]["kind"],
        "agent.awaiting_approval"
    );

    let john_inbox = read_json(
        app.clone()
            .oneshot(
                Request::get("/v1/inbox")
                    .header(header::AUTHORIZATION, format!("Bearer {john_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(john_inbox["counts"]["blocking"], 0);

    // Agent resumes (`active`) -> owner's Blocking alert MUST auto-clear to 0!
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/v1/projects/{}/agents/me/telemetry", proj.id.0))
                .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "presence_state": "active" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let mikel_after = read_json(
        app.oneshot(
            Request::get("/v1/inbox")
                .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(mikel_after["counts"]["blocking"], 0);
}

#[tokio::test]
async fn static_pwa_serving_csp_spa_fallback_and_traversal_defense() {
    let web_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(web_dir.path().join("assets")).unwrap();
    std::fs::write(web_dir.path().join("index.html"), "<!doctype html><div id=root></div>").unwrap();
    std::fs::write(web_dir.path().join("manifest.webmanifest"), r#"{"name":"Estado"}"#).unwrap();
    std::fs::write(web_dir.path().join("sw.js"), "self.addEventListener('fetch',()=>{});").unwrap();
    std::fs::write(web_dir.path().join("assets/app-123.js"), "console.log('ok');").unwrap();

    let (_dir, state, _mikel_tok, _john_tok) = setup_human_state(Some(web_dir.path().to_path_buf()));
    let app = build_router(state);

    // 1. Root serves index.html with CSP & no-cache
    let resp = app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().contains_key(header::CONTENT_SECURITY_POLICY));
    assert_eq!(
        resp.headers().get(header::X_FRAME_OPTIONS).unwrap(),
        "DENY"
    );

    // 2. SPA deep link falls back to index.html
    let resp = app
        .clone()
        .oneshot(
            Request::get("/projects/demo/board")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = String::from_utf8(
        resp.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
    .unwrap();
    assert!(body.contains("<div id=root></div>"));

    // 3. Hashed asset gets immutable cache header
    let resp = app
        .clone()
        .oneshot(
            Request::get("/assets/app-123.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("immutable")
    );

    // 4. Service Worker gets Service-Worker-Allowed: /
    let resp = app
        .clone()
        .oneshot(Request::get("/sw.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("Service-Worker-Allowed").unwrap(), "/");

    // 5. Unknown `/v1/*` route returns JSON 404 (NEVER SPA index.html)
    let resp = app
        .clone()
        .oneshot(Request::get("/v1/nonexistent").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // 6. Path traversal rejected
    let resp = app
        .oneshot(Request::get("/../Cargo.toml").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(matches!(
        resp.status(),
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
    ));
}

#[tokio::test]
async fn v1_log_inspect_preview_and_idempotent_import_end_to_end() {
    let (_dir, state, mikel_tok, _john_tok) = setup_human_state(None);
    let app = build_router(state);

    let repo_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo_dir.path().join(".estado")).unwrap();
    let v1_log_contents = r#"# estado log v1
2026-12-10T16:13:11+01:00 PROJECT_NAME "voxel"
2026-12-10T16:13:11+01:00 NEW_TASK 1 "Chunk mesher"
2026-12-10T16:13:12+01:00 TASK_PRIORITY 1 P1
2026-12-10T16:13:13+01:00 NEW_SUBTASK 1.1 "Greedy face merge"
2026-12-10T16:13:14+01:00 SUBTASK_DONE 1.1 "Merged quads"
2026-12-10T16:13:15+01:00 TASK_DONE 1 "Done"
2026-12-10T16:14:00+01:00 NEW_TASK 2 "Lighting BFS"
2026-12-10T16:14:01+01:00 TASK_STARTED 2
2026-12-10T16:14:02+01:00 TASK_PROGRESS 2 55% "Sunlight done"
2026-12-10T16:14:03+01:00 OPEN_QUESTION Q1 2 "4-bit or 8-bit light?"
2026-12-10T16:14:03+01:00 QUESTION_PICK Q1 85% "4-bit"
2026-12-10T16:14:04+01:00 TASK_STALLED 2 Q1
2026-12-10T16:15:00+01:00 DECISION D1 "Use wgpu"
"#;
    let v1_log_path = repo_dir.path().join(".estado").join("log");
    std::fs::write(&v1_log_path, v1_log_contents).unwrap();

    // 1. Inspect folder returns v1_preview counts
    let inspect_resp = app
        .clone()
        .oneshot(json_req(
            Method::POST,
            "/v1/projects/inspect-folder",
            &mikel_tok,
            json!({ "path": repo_dir.path().display().to_string() }),
        ))
        .await
        .unwrap();
    assert_eq!(inspect_resp.status(), StatusCode::OK);
    let inspected = read_json(inspect_resp).await;
    assert_eq!(inspected["has_v1_log"], true);
    assert_eq!(inspected["v1_preview"]["tasks_total"], 2);
    assert_eq!(inspected["v1_preview"]["tasks_open"], 1);
    assert_eq!(inspected["v1_preview"]["subtasks_total"], 1);
    assert_eq!(inspected["v1_preview"]["questions_open"], 1);
    assert_eq!(inspected["v1_preview"]["decisions_total"], 1);

    // 2. Create project with import_v1_log: true
    let create_resp = app
        .clone()
        .oneshot(json_req(
            Method::POST,
            "/v1/projects",
            &mikel_tok,
            json!({
                "name": "Voxel",
                "slug": "voxel",
                "root_path": repo_dir.path().display().to_string(),
                "import_v1_log": true
            }),
        ))
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let proj = read_json(create_resp).await;
    let pid = proj["id"].as_str().unwrap();

    // Verify imported tasks, questions, decisions & untouched v1 log
    let overview = read_json(
        app.clone()
            .oneshot(
                Request::get(format!("/v1/projects/{pid}/overview"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let tasks = overview["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 3, "2 top-level tasks + 1 subtask");
    assert!(
        tasks
            .iter()
            .any(|t| t["title"] == "Lighting BFS" && t["status"] == "stalled" && t["stall_question_id"].is_string())
    );
    assert!(tasks.iter().any(|t| t["title"] == "Chunk mesher" && t["status"] == "done"));

    let qs = read_json(
        app.clone()
            .oneshot(
                Request::get(format!("/v1/projects/{pid}/questions"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let q_arr = qs.as_array().unwrap();
    assert_eq!(q_arr.len(), 1);
    assert_eq!(q_arr[0]["title"], "4-bit or 8-bit light?");
    assert_eq!(q_arr[0]["current_pick"], "4-bit");
    assert_eq!(q_arr[0]["current_pick_sure"], 85);

    let decisions = read_json(
        app.clone()
            .oneshot(
                Request::get(format!("/v1/projects/{pid}/decisions"))
                    .header(header::AUTHORIZATION, format!("Bearer {mikel_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(decisions.as_array().unwrap().len(), 1);

    // 3. Re-running POST /v1/projects/{id}/import-v1 is strictly idempotent
    let reimport_resp = app
        .clone()
        .oneshot(json_req(
            Method::POST,
            &format!("/v1/projects/{pid}/import-v1"),
            &mikel_tok,
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(reimport_resp.status(), StatusCode::OK);
    let summary = read_json(reimport_resp).await;
    assert_eq!(summary["tasks_imported"], 0);
    assert_eq!(summary["subtasks_imported"], 0);
    assert_eq!(summary["questions_imported"], 0);
    assert_eq!(summary["decisions_imported"], 0);
    assert_eq!(summary["skipped_existing"], 5);

    // 4. Legacy v1 log file is byte-for-byte untouched
    assert_eq!(std::fs::read_to_string(&v1_log_path).unwrap(), v1_log_contents);
}
