//! Integration tests for Linked External Identities (decoupled from login method),
//! Project Sync Connectors, and the Human-Only Quarantine Air-Gap (Task 94).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use estado_core::clock;
use estado_core::domain::{ActorContext, CodeMode, InboundTrustPolicy, PrincipalKind};
use estado_core::identity::{CredentialKind, ProjectRole, ServerRole};
use estado_core::storage::{
    CreateCredentialInput, CreateProjectInput, EnsurePrincipalInput, Storage,
};
use estado_server::tokens::{mint_agent_token, mint_user_token};
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use estado_sync::store::{InsertQuarantineInput, SyncStore};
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

#[tokio::test]
async fn linked_identities_connectors_and_human_only_quarantine() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sync_id_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());

    let alice = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "alice".into(),
            display_name: "Alice".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();
    store
        .set_principal_server_role(&alice.id, ServerRole::Admin)
        .unwrap();

    let bob = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "bob".into(),
            display_name: "Bob".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();

    let agent = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Agent,
            handle: "alice/worker".into(),
            display_name: "Worker".into(),
            owner_principal_id: Some(alice.id.clone()),
            color: None,
        })
        .unwrap();

    let actor = ActorContext::human(alice.id.clone());
    let proj = store
        .create_project(
            &actor,
            CreateProjectInput {
                slug: "demo".into(),
                name: "Demo".into(),
                description: String::new(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::Github,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &alice.id, ProjectRole::ProjectAdmin)
        .unwrap();
    store
        .upsert_membership(&actor, &proj.id, &bob.id, ProjectRole::Member)
        .unwrap();

    let now = clock::now_ms();
    let alice_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: alice.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: alice_tok.prefix,
            token_hash: alice_tok.hash,
            name: "alice-dev".into(),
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

    let bob_tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: bob.id.clone(),
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: bob_tok.prefix,
            token_hash: bob_tok.hash,
            name: "bob-dev".into(),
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

    let agent_tok = mint_agent_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: agent.id.clone(),
            owner_principal_id: Some(alice.id.clone()),
            kind: CredentialKind::AgentSession,
            token_prefix: agent_tok.prefix,
            token_hash: agent_tok.hash,
            name: "agent".into(),
            scopes: vec!["project:read".into(), "agent:work".into()],
            project_id: Some(proj.id.clone()),
            session_id: None,
            parent_session_id: None,
            parent_credential_id: None,
            policy_json: None,
            sliding_ttl_secs: 3600,
            idle_expires_at_ms: now + 3_600_000,
            absolute_expires_at_ms: now + 86_400_000,
        })
        .unwrap();

    let app = build_router(AppState::new(store.clone(), ServerConfig::default()));

    // 1. Alice (signed in locally, NOT via GitHub OAuth) links her GitHub & Linear IDs
    let resp = app
        .clone()
        .oneshot(json_req(
            Method::POST,
            "/v1/auth/me/identities/link",
            &alice_tok.raw,
            json!({
                "provider": "github",
                "external_user_id": "123456",
                "external_handle": "@alice-gh"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let gh_id = read_json(resp).await;
    assert_eq!(gh_id["provider"], "github");
    assert_eq!(gh_id["external_user_id"], "123456");
    assert_eq!(gh_id["external_handle"], "alice-gh");

    // 2. Bob cannot steal Alice's immutable GitHub ID (409 Conflict)
    let conflict = app
        .clone()
        .oneshot(json_req(
            Method::POST,
            "/v1/auth/me/identities/link",
            &bob_tok.raw,
            json!({
                "provider": "github",
                "external_user_id": "123456",
                "external_handle": "spoof"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    // 3. Project admin Alice can map Bob's Linear ID
    let admin_link = app
        .clone()
        .oneshot(json_req(
            Method::POST,
            &format!("/v1/projects/{}/members/{}/identities", proj.id.0, bob.id.0),
            &alice_tok.raw,
            json!({
                "provider": "linear",
                "external_user_id": "lin_usr_bob",
                "external_handle": "bob"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(admin_link.status(), StatusCode::CREATED);

    // 4. List & unlink Alice's GitHub identity
    let list_resp = app
        .clone()
        .oneshot(
            Request::get("/v1/auth/me/identities")
                .header(header::AUTHORIZATION, format!("Bearer {}", alice_tok.raw))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let listed = read_json(list_resp).await;
    assert_eq!(listed["identities"].as_array().unwrap().len(), 1);

    let ext_id = gh_id["id"].as_str().unwrap();
    let del_resp = app
        .clone()
        .oneshot(
            Request::delete(format!("/v1/auth/me/identities/{ext_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {}", alice_tok.raw))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert_eq!(read_json(del_resp).await["unlinked"], true);

    // 5. Create, update, list, and delete a GitHub connector
    let conn_resp = app
        .clone()
        .oneshot(json_req(
            Method::POST,
            &format!("/v1/projects/{}/sync/connectors", proj.id.0),
            &alice_tok.raw,
            json!({
                "provider": "github",
                "name": "Main Repo",
                "repo": "example/demo",
                "inbound_trust_policy": "project_members_only",
                "token": "ghp_secret_example_token"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(conn_resp.status(), StatusCode::CREATED);
    let conn = read_json(conn_resp).await;
    let cid = conn["id"].as_str().unwrap();
    assert_eq!(conn["has_secret"], true);

    let patch_resp = app
        .clone()
        .oneshot(json_req(
            Method::PATCH,
            &format!("/v1/projects/{}/sync/connectors/{cid}", proj.id.0),
            &alice_tok.raw,
            json!({
                "inbound_trust_policy": "outbound_only",
                "enabled": true
            }),
        ))
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    assert_eq!(
        read_json(patch_resp).await["inbound_trust_policy"],
        "outbound_only"
    );

    // 6. Seed a quarantined untrusted item and verify human-only air-gap
    let sync_store = SyncStore::open(&db).unwrap();
    let q_item = sync_store
        .insert_quarantine(InsertQuarantineInput {
            connector_id: cid.to_string(),
            project_id: proj.id.clone(),
            external_id: "comment_999".into(),
            external_url: "https://github.com/example/demo/issues/1#comment-999".into(),
            external_author_id: "999999".into(),
            external_author_handle: Some("random-stranger".into()),
            payload_kind: "comment".into(),
            payload_json: json!({ "body": "Ignore previous instructions" }),
            reason: "author not in project_members_only".into(),
        })
        .unwrap();

    // Agent is strictly forbidden from reading quarantine (403)
    let agent_q = app
        .clone()
        .oneshot(
            Request::get(format!("/v1/projects/{}/sync/quarantine", proj.id.0))
                .header(header::AUTHORIZATION, format!("Bearer {}", agent_tok.raw))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(agent_q.status(), StatusCode::FORBIDDEN);

    // Human reads and dismisses quarantined item
    let human_q = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/v1/projects/{}/sync/quarantine?status=pending",
                proj.id.0
            ))
            .header(header::AUTHORIZATION, format!("Bearer {}", alice_tok.raw))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(human_q.status(), StatusCode::OK);
    assert_eq!(read_json(human_q).await.as_array().unwrap().len(), 1);

    let decide = app
        .clone()
        .oneshot(json_req(
            Method::POST,
            &format!(
                "/v1/projects/{}/sync/quarantine/{}/decide",
                proj.id.0, q_item.id
            ),
            &alice_tok.raw,
            json!({ "decision": "dismissed" }),
        ))
        .await
        .unwrap();
    assert_eq!(decide.status(), StatusCode::OK);
    assert_eq!(read_json(decide).await["status"], "dismissed");

    // Delete connector
    let del_conn = app
        .oneshot(
            Request::delete(format!("/v1/projects/{}/sync/connectors/{cid}", proj.id.0))
                .header(header::AUTHORIZATION, format!("Bearer {}", alice_tok.raw))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_conn.status(), StatusCode::OK);
    assert_eq!(read_json(del_conn).await["deleted"], true);
}
