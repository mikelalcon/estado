//! End-to-end integration tests for HTTPS/TLS serving (`serve_https` / `PreparedTlsServer`),
//! pinned SHA-256 `V2Client` verification, `estado://pair` URL parsing, QR rendering,
//! cert persistence, and graceful shutdown.

use estado_client::v2::{V2Client, V2ClientError, parse_pair_login_url};
use estado_core::clock;
use estado_core::domain::PrincipalKind;
use estado_core::identity::{CredentialKind, ServerRole};
use estado_core::storage::{CreateCredentialInput, EnsurePrincipalInput, Storage};
use estado_server::tls_serve::{PreparedTlsServer, TlsServeOptions, serve_dual, serve_https};
use estado_server::tokens::mint_user_token;
use estado_server::{AppState, ServerConfig, build_router};
use estado_storage_sqlite::SqliteStorage;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};

fn build_test_router(dir: &std::path::Path) -> (axum::Router, String) {
    let db_path = dir.join("estado_tls_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db_path).unwrap());

    let user = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "mikel".into(),
            display_name: "Mikel".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();
    store
        .set_principal_server_role(&user.id, ServerRole::Admin)
        .unwrap();

    let now = clock::now_ms();
    let tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: user.id,
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: tok.prefix,
            token_hash: tok.hash,
            name: "tls-test-device".into(),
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
        secure_cookies: true,
        disable_web: true,
        ..ServerConfig::default()
    };
    let state = AppState::new(store, cfg);
    (build_router(state), tok.raw)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_https_pinned_tls_pair_url_and_graceful_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let (router, user_token) = build_test_router(tmp.path());

    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let opts = TlsServeOptions::new(bind, tmp.path().to_path_buf())
        .with_mdns(false)
        .with_server_name("test-host");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (ready_tx, ready_rx) = oneshot::channel();

    let server_task = tokio::spawn(serve_https(opts, router, shutdown_rx, Some(ready_tx)));

    let setup = tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("server should bind promptly")
        .expect("ready_tx should deliver LanTlsSetup");

    assert_ne!(setup.bind_addr.port(), 0);
    assert_eq!(setup.fingerprint.len(), 64);
    assert_eq!(setup.urls, vec![format!("https://{}", setup.bind_addr)]);
    assert!(
        setup.qr_ascii.lines().count() > 15,
        "expected multi-line terminal QR code, got:\n{}",
        setup.qr_ascii
    );

    // 1. Parse pair_url with estado-client's v2 pair URL parser.
    let (parsed_url, parsed_fp, parsed_name) = parse_pair_login_url(&setup.pair_url)
        .expect("pair_url should parse without error")
        .expect("pair_url should have estado://pair? prefix");
    assert_eq!(parsed_url, format!("https://{}", setup.bind_addr));
    assert_eq!(parsed_fp, setup.fingerprint);
    assert_eq!(parsed_name.as_deref(), Some("test-host"));

    // 2. Strict pinned SHA-256 TLS succeeds on GET /healthz and authenticated GET /v1/auth/me.
    let good_client = V2Client::new(&parsed_url, Some(&parsed_fp), false)
        .expect("V2Client should accept https URL with 64-hex pinned fingerprint")
        .with_timeouts(Duration::from_secs(3), Duration::from_secs(5));

    let health_client = good_client.clone();
    let (health_status, health_body) = tokio::task::spawn_blocking(move || {
        health_client
            .request_json("GET", "/healthz", None, None, None)
            .map_err(Box::new)
    })
    .await
    .unwrap()
    .expect("GET /healthz over pinned HTTPS should succeed");
    assert_eq!(health_status, 200);
    assert_eq!(health_body["ok"], serde_json::json!(true));

    let auth_client = good_client.clone();
    let tok = user_token.clone();
    let (me_status, me_body) = tokio::task::spawn_blocking(move || {
        auth_client
            .request_json("GET", "/v1/auth/me", Some(&tok), None, None)
            .map_err(Box::new)
    })
    .await
    .unwrap()
    .expect("authenticated GET /v1/auth/me over pinned HTTPS should succeed");
    assert_eq!(me_status, 200);
    assert_eq!(me_body["principal"]["handle"], serde_json::json!("mikel"));

    // Unauthenticated call still traverses TLS and gets 401 AuthRejected.
    let unauth_client = good_client.clone();
    let unauth_err = tokio::task::spawn_blocking(move || {
        unauth_client
            .request_json("GET", "/v1/auth/me", None, None, None)
            .map_err(Box::new)
    })
    .await
    .unwrap()
    .expect_err("unauthenticated /v1/auth/me should be rejected");
    assert!(
        matches!(*unauth_err, V2ClientError::AuthRejected { status: 401, .. }),
        "expected 401 AuthRejected, got {unauth_err:?}"
    );

    // 3. Wrong fingerprint MUST be rejected during TLS handshake!
    let wrong_fp = if let Some(rest) = parsed_fp.strip_prefix('0') {
        format!("f{rest}")
    } else {
        format!("0{}", &parsed_fp[1..])
    };
    let bad_client = V2Client::new(&parsed_url, Some(&wrong_fp), false)
        .expect("wrong fingerprint is still valid 64-hex syntax")
        .with_timeouts(Duration::from_secs(3), Duration::from_secs(5));
    let bad_err = tokio::task::spawn_blocking(move || {
        bad_client
            .request_json("GET", "/healthz", None, None, None)
            .map_err(Box::new)
    })
    .await
    .unwrap()
    .expect_err("mismatched SHA-256 fingerprint must be rejected");
    assert!(
        bad_err.is_transport(),
        "expected TLS transport rejection for wrong fingerprint, got {bad_err:?}"
    );

    // 4. Graceful shutdown exits cleanly and promptly.
    shutdown_tx.send(true).unwrap();
    let finished = tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("serve_https should shut down within timeout")
        .expect("server task should not panic")
        .expect("serve_https should return Ok");
    assert_eq!(finished.fingerprint, setup.fingerprint);
    assert_eq!(finished.bind_addr, setup.bind_addr);

    // 5. Restarting with the same data_dir preserves the exact pinned certificate fingerprint.
    let second = PreparedTlsServer::bind(
        TlsServeOptions::new(bind, tmp.path().to_path_buf()).with_mdns(false),
    )
    .await
    .expect("second bind should reload persisted cert");
    assert_eq!(second.setup().fingerprint, setup.fingerprint);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_dual_http_and_pinned_https_share_state_and_shut_down_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("estado_dual_test.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db_path).unwrap());

    let user = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "mikel".into(),
            display_name: "Mikel".into(),
            owner_principal_id: None,
            color: None,
        })
        .unwrap();
    store
        .set_principal_server_role(&user.id, ServerRole::Admin)
        .unwrap();

    let now = clock::now_ms();
    let tok = mint_user_token();
    store
        .create_credential(CreateCredentialInput {
            principal_id: user.id,
            owner_principal_id: None,
            kind: CredentialKind::UserDevice,
            token_prefix: tok.prefix,
            token_hash: tok.hash,
            name: "mac-browser".into(),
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

    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let http_url = format!("http://{http_addr}");

    let tls_bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let tls_opts = TlsServeOptions::new(tls_bind, tmp.path().to_path_buf())
        .with_mdns(false)
        .with_server_name("dual-host");
    let prepared = PreparedTlsServer::bind(tls_opts).await.unwrap();
    let setup = prepared.setup().clone();

    let mut allowed_origins = vec![http_url.clone()];
    allowed_origins.extend(setup.urls.clone());
    let cfg = ServerConfig {
        public_base_url: http_url.clone(),
        allowed_origins,
        secure_cookies: false,
        disable_web: true,
        lan_tls_setup: Some(setup.clone()),
        ..ServerConfig::default()
    };
    let state = AppState::new(store, cfg);
    let router = build_router(state);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(serve_dual(http_listener, prepared, router, shutdown_rx));

    // 1. Local HTTP client (like Mac browser / CLI) mints a 1-scan pairing payload via POST /v1/auth/pair.
    let http_client = V2Client::new(&http_url, None, false)
        .unwrap()
        .with_timeouts(Duration::from_secs(3), Duration::from_secs(5));
    let admin_tok = tok.raw.clone();
    let (pair_status, pair_body) = tokio::task::spawn_blocking(move || {
        http_client
            .request_json(
                "POST",
                "/v1/auth/pair",
                Some(&admin_tok),
                Some(&serde_json::json!({ "device_name": "Android Phone" })),
                None,
            )
            .map_err(Box::new)
    })
    .await
    .unwrap()
    .expect("POST /v1/auth/pair over local HTTP should succeed");
    assert_eq!(pair_status, 201);
    assert_eq!(pair_body["lan_tls_enabled"], serde_json::json!(true));
    assert_eq!(pair_body["public_https_enabled"], serde_json::json!(false));
    assert!(pair_body["pairing_hint"].is_null());
    let pair_code = pair_body["pair_code"].as_str().unwrap().to_string();
    assert_eq!(pair_body["code"].as_str().unwrap(), pair_code);
    let pair_url = pair_body["pair_url"].as_str().unwrap();
    let qr_svg = pair_body["qr_svg"].as_str().unwrap();
    assert!(qr_svg.starts_with("<svg ") && qr_svg.ends_with("</svg>"));

    // 2. Parse the 1-scan `estado://pair?...` URI and exchange the code over pinned HTTPS on the LAN listener!
    let (https_url, parsed_fp, parsed_name) = parse_pair_login_url(pair_url)
        .expect("pair_url should parse")
        .expect("pair_url should use estado://pair? scheme");
    assert_eq!(https_url, format!("https://{}", setup.bind_addr));
    assert_eq!(parsed_fp, setup.fingerprint);
    assert_eq!(parsed_name.as_deref(), Some("dual-host"));

    let https_client = V2Client::new(&https_url, Some(&parsed_fp), false)
        .unwrap()
        .with_timeouts(Duration::from_secs(3), Duration::from_secs(5));
    let exchange_client = https_client.clone();
    let code_c = pair_code.clone();
    let (ex_status, ex_body) = tokio::task::spawn_blocking(move || {
        exchange_client
            .request_json(
                "POST",
                "/v1/auth/pair/exchange",
                None,
                Some(&serde_json::json!({ "code": code_c })),
                None,
            )
            .map_err(Box::new)
    })
    .await
    .unwrap()
    .expect("POST /v1/auth/pair/exchange over pinned HTTPS should succeed on shared AppState");
    assert_eq!(ex_status, 200);
    let phone_tok = ex_body["token"].as_str().unwrap().to_string();
    assert!(phone_tok.starts_with("est_u_"));
    assert_eq!(ex_body["principal"]["handle"], serde_json::json!("mikel"));

    // 3. Verify the phone's newly minted token works on GET /v1/auth/me over pinned HTTPS.
    let (me_status, me_body) = tokio::task::spawn_blocking(move || {
        https_client
            .request_json("GET", "/v1/auth/me", Some(&phone_tok), None, None)
            .map_err(Box::new)
    })
    .await
    .unwrap()
    .expect("GET /v1/auth/me over pinned HTTPS should succeed");
    assert_eq!(me_status, 200);
    assert_eq!(me_body["principal"]["handle"], serde_json::json!("mikel"));

    // 4. Graceful shutdown terminates both HTTP and HTTPS listeners cleanly.
    shutdown_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("serve_dual should shut down within timeout")
        .expect("serve_dual task should not panic")
        .expect("serve_dual should return Ok");
}
