//! End-to-end Unified HTTP/SSE CLI integration tests (Task 101.4):
//! - Hardened single-use bootstrap secret
//! - RFC 8628 `estado login` (`est_e_` Machine Agent Spawner in `servers.json` `0600`)
//! - Zero-file `root_path` project auto-discovery
//! - Multi-agent session isolation (2 concurrent agents in the same directory do NOT clobber each other)
//! - Full HTTP work lifecycle (`join`, `add`, `next`, `start`, `progress`, `checkpoint`, `resume`, `done`, `ask`, `decide`, `msg`, `search`, `status`, `heartbeat`, `wait --once`, `leave`)
//! - Transparent auto-join + live SSE `wait` wakeup (`event: inbox_item` -> exit `0`)
//! - Live SSE revocation (`event: revoked` / `401` -> exit `41` + stale session file deleted)
//! - Non-interactive TTY rejection on human-only `pause` (zero agent -> human escalation)

use assert_cmd::Command;
use estado_client::v2::{ServerConfigStore, V2Client};
use estado_core::clock;
use estado_server::{AppState, ServerConfig, ServerMode, build_router};
use estado_storage_sqlite::SqliteStorage;
use predicates::prelude::*;
use serde_json::json;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

struct TestServer {
    base_url: String,
    admin_token: String,
    _db_dir: tempfile::TempDir,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let db_dir = tempfile::tempdir().unwrap();
        let db_path = db_dir.path().join("estado.db");
        let store = SqliteStorage::open(&db_path).unwrap();

        let (addr_tx, addr_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let (raw_secret, secret_hash) = estado_server::tokens::mint_opaque_secret(32);

        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let base_url = format!("http://{addr}");

                let cfg = ServerConfig {
                    mode: ServerMode::LocalSolo,
                    public_base_url: base_url.clone(),
                    allowed_origins: vec![base_url.clone()],
                    webauthn_rp_origin: base_url.clone(),
                    ..ServerConfig::default()
                };
                let state = AppState::new(Arc::new(store), cfg);
                {
                    let mut guard = state.bootstrap_secret.lock().unwrap();
                    *guard = Some((secret_hash, clock::now_ms() + 300_000));
                }
                let revocations = Arc::clone(&state.revocations);
                let app = build_router(state);
                addr_tx.send(base_url).unwrap();

                let _ = axum::serve(listener, app)
                    .with_graceful_shutdown(async move {
                        let _ = shutdown_rx.await;
                        revocations.shutdown_all();
                    })
                    .await;
            });
        });

        let base_url = addr_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let client = V2Client::new(&base_url, None, false).unwrap();

        // Verify unauthenticated bootstrap without secret is rejected (403).
        let unauth = client
            .request_json(
                "POST",
                "/v1/auth/local-bootstrap",
                None,
                Some(&json!({})),
                None,
            )
            .unwrap_err();
        assert!(unauth.is_auth_rejected(), "expected 403, got {unauth}");

        // Complete hardened single-use bootstrap as human admin `@maya`.
        let (status, boot) = client
            .request_json(
                "POST",
                "/v1/auth/local-bootstrap",
                None,
                Some(&json!({
                    "secret": raw_secret,
                    "handle": "maya",
                    "display_name": "Maya",
                })),
                None,
            )
            .unwrap();
        assert_eq!(status, 200);
        let admin_token = boot["token"].as_str().unwrap().to_string();
        assert!(admin_token.starts_with("est_u_"));

        // Verify second bootstrap attempt is permanently disabled (403).
        let replay = client
            .request_json(
                "POST",
                "/v1/auth/local-bootstrap",
                None,
                Some(&json!({ "secret": raw_secret })),
                None,
            )
            .unwrap_err();
        assert!(replay.is_auth_rejected());

        Self {
            base_url,
            admin_token,
            _db_dir: db_dir,
            shutdown_tx: Some(shutdown_tx),
            handle: Some(handle),
        }
    }

    fn client(&self) -> V2Client {
        V2Client::new(&self.base_url, None, false).unwrap()
    }

    fn create_project(&self, name: &str, root_path: &Path) -> String {
        let (_, proj) = self
            .client()
            .request_json(
                "POST",
                "/v1/projects",
                Some(&self.admin_token),
                Some(&json!({
                    "name": name,
                    "root_path": root_path.display().to_string(),
                    "code_mode": "github",
                })),
                None,
            )
            .unwrap();
        proj["id"].as_str().unwrap().to_string()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn estado_cmd(dir: &Path, v2_home: &Path) -> Command {
    let mut cmd = Command::cargo_bin("estado").expect("estado binary");
    cmd.arg("-C")
        .arg(dir)
        .env("ESTADO_V2_HOME", v2_home)
        .env("ESTADO_SESSION_DIR", v2_home.join("sessions"))
        // Scrub parent coding-agent / terminal env vars so tests control session isolation deterministically.
        .env_remove("ESTADO_SESSION")
        .env_remove("ESTADO_AGENT")
        .env_remove("ESTADO_AGENT_TOKEN")
        .env_remove("ESTADO_URL")
        .env_remove("ESTADO_SERVER")
        .env_remove("ESTADO_PROJECT")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CODEX_CI")
        .env_remove("CODEX_SANDBOX")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("ANTIGRAVITY_CLI")
        .env_remove("AGY_SESSION")
        .env_remove("AGY_SESSION_ID")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .env_remove("TMUX_PANE")
        .env_remove("WEZTERM_PANE")
        .env_remove("KITTY_WINDOW_ID")
        .env_remove("TERM_SESSION_ID")
        .env_remove("ITERM_SESSION_ID")
        .env_remove("REX_PANE_ID")
        .env_remove("VSCODE_IPC_HOOK_CLI");
    cmd
}

/// Run the real `estado login` flow against `srv`, approving the RFC 8628 user code as human admin.
fn login_machine_via_cli(srv: &TestServer, repo: &Path, v2_home: &Path) {
    let bin = assert_cmd::cargo::cargo_bin("estado");
    let mut child = std::process::Command::new(bin)
        .args(["login", &srv.base_url, "--name", "local", "--no-browser"])
        .current_dir(repo)
        .env("ESTADO_V2_HOME", v2_home)
        .env("ESTADO_DEVICE_POLL_MS", "50")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Read the verification user code from stdout as soon as `login` prints it.
    let stdout = child.stdout.take().unwrap();
    let mut reader = std::io::BufReader::new(stdout);
    let mut user_code = String::new();
    let mut collected_out = String::new();
    for _ in 0..10 {
        let mut line = String::new();
        use std::io::BufRead;
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        collected_out.push_str(&line);
        if let Some(code) = line.strip_prefix("Verification code: ") {
            user_code = code.trim().to_string();
            break;
        }
    }
    assert!(
        !user_code.is_empty(),
        "did not receive user_code from estado login; stdout={collected_out:?}"
    );

    // Human admin approves the machine spawner grant.
    let (st, _) = srv
        .client()
        .request_json(
            "POST",
            "/v1/auth/device/approve",
            Some(&srv.admin_token),
            Some(&json!({ "user_code": user_code, "approve": true })),
            None,
        )
        .unwrap();
    assert_eq!(st, 200);

    // Drain remaining stdout and wait for login to complete.
    use std::io::Read;
    let mut rest = String::new();
    let _ = reader.read_to_string(&mut rest);
    collected_out.push_str(&rest);
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "estado login failed (exit={status:?}); out={collected_out:?}"
    );
    assert!(
        collected_out.contains("Logged in to local")
            && collected_out.contains("Machine Agent Spawner est_e_"),
        "unexpected login output: {collected_out}"
    );
    // Ensure raw token is never leaked to stdout!
    assert!(!collected_out.contains("est_e_0") && !collected_out.contains("enroll_token"));
}

#[test]
fn unified_http_cli_end_to_end_multi_agent_and_sse_revocation() {
    let srv = TestServer::start();
    let v2_home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();

    // Create project on server with root_path = repo (NO `.estado/project.json` on disk!).
    let project_id = srv.create_project("Voxel Game", repo.path());

    // 1. One-time machine login (`estado login` -> saves `est_e_` in servers.json with 0600 perms).
    login_machine_via_cli(&srv, repo.path(), v2_home.path());

    let cfg = ServerConfigStore::at(v2_home.path().join("servers.json"))
        .load()
        .unwrap();
    let entry = cfg.default_entry().unwrap();
    assert!(entry.enroll_token.starts_with("est_e_"));
    assert_eq!(entry.owner_handle, "maya");

    // `estado servers` lists server without ever printing tokens.
    estado_cmd(repo.path(), v2_home.path())
        .args(["servers"])
        .assert()
        .success()
        .stdout(predicate::str::contains("* local"))
        .stdout(predicate::str::contains("@maya"))
        .stdout(predicate::str::contains("est_e_").not());

    // `estado status` works read-only via `est_e_` + zero-file `root_path` auto-discovery without spawning a ghost agent!
    estado_cmd(repo.path(), v2_home.path())
        .args(["status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Voxel Game"))
        .stdout(predicate::str::contains("PACE  Complete"));

    // 2. Two concurrent agents in the SAME directory with distinct `ESTADO_SESSION` keys do NOT clobber each other!
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["join", "--tool", "agy", "--slug", "agy-alpha"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Joined 'Voxel Game' as @maya/agy-alpha",
        ));

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-beta")
        .args(["join", "--tool", "claude", "--slug", "claude-beta"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Joined 'Voxel Game' as @maya/claude-beta",
        ));

    // Verify each session resolves its own distinct handle.
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["auth", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("@maya/agy-alpha"))
        .stdout(predicate::str::contains("est_a_").not());

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-beta")
        .args(["auth", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("@maya/claude-beta"));

    // Layer 6 guard: when >1 sessions exist and no deterministic session key matches, fail fast listing handles!
    estado_cmd(repo.path(), v2_home.path())
        .args(["heartbeat"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "multiple (2) active agent sessions",
        ));

    // 3. Full HTTP work lifecycle as Agent A (`pane-alpha`):
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["milestone", "add", "alpha", "Alpha Release"])
        .assert()
        .success()
        .stdout("MS1\n");

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args([
            "epic",
            "add",
            "Chunk Meshing",
            "--outcome",
            "Playable 60fps terrain",
            "--milestone",
            "MS1",
            "--priority",
            "P1",
        ])
        .assert()
        .success()
        .stdout("E1\n");

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args([
            "add",
            "Greedy mesher",
            "--epic",
            "E1",
            "--priority",
            "P1",
            "--size",
            "L",
        ])
        .assert()
        .success()
        .stdout("1\n");

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["add", "1", "Face culling pass", "--size", "S"])
        .assert()
        .success()
        .stdout("1.1\n");

    // Human owner creates a task (matching real-world OwnerPool dispatch), and Agent A claims it via `next`!
    let (st_t, _) = srv
        .client()
        .request_json(
            "POST",
            &format!("/v1/projects/{project_id}/tasks"),
            Some(&srv.admin_token),
            Some(&json!({ "title": "Owner queued task", "priority": 0 })),
            None,
        )
        .unwrap();
    assert_eq!(st_t, 201);

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Claimed #2: Owner queued task"));

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["start", "1.1"])
        .assert()
        .success();

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["progress", "1.1", "100", "almost done"])
        .assert()
        .success()
        .stdout("1.1 99%\n");

    // Parent cannot close while 1.1 is unfinished
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["done", "1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unfinished children"));

    // Checkpoint & resume brief
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args([
            "checkpoint",
            "1.1",
            "Culling tests green",
            "--branch",
            "estado/t-1.1-culling",
            "--sha",
            "deadbeef",
            "--tests",
            "passing",
            "--remaining",
            "Benchmark 64x64 chunks",
            "--pitfall",
            "Avoid reallocating vertex vec",
        ])
        .assert()
        .success();

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["resume", "1.1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("BRANCH: estado/t-1.1-culling"))
        .stdout(predicate::str::contains("Benchmark 64x64 chunks"))
        .stdout(predicate::str::contains("Avoid reallocating vertex vec"));

    // Complete 1.1
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["done", "1.1", "landed"])
        .assert()
        .success()
        .stdout("1.1 DONE 100%\n");

    // Ask question, record decision, post room message, FTS5 search, heartbeat, wait --once
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args([
            "ask",
            "Use ambient occlusion?",
            "--task",
            "1",
            "--pick",
            "Baked vertex AO",
            "--sure",
            "90",
            "--blocking",
        ])
        .assert()
        .success()
        .stdout("Q1\n")
        .stderr(predicate::str::contains("--blocking is deprecated"));

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args([
            "decide",
            "Use greedy meshing with vertex AO",
            "--question",
            "Q1",
        ])
        .assert()
        .success()
        .stdout("D1\n");

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["msg", "general", "Mesher milestone looking sharp"])
        .assert()
        .success();

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["search", "ambient occlusion"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Q1"));

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Voxel Game"))
        .stdout(predicate::str::contains("E1 Chunk Meshing"));

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["heartbeat", "--state", "listening", "--short-quota", "85"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Heartbeat recorded"));

    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["wait", "--once"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No pending inbox items"));

    // 4. Non-interactive agent subshell MUST be rejected on human-only `pause` (TTY step-up guard!)
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["pause", "Should be rejected without TTY"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("interactive terminal (TTY)"));

    // 5. Clean leave for Agent A leaves Agent B's session intact!
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-alpha")
        .args(["leave"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Left 'Voxel Game' (@maya/agy-alpha offline)",
        ));

    // 6. Live SSE `wait` for Agent B (`pane-beta`): revoking its credential causes exit code `41` & clears session file!
    let sess_files: Vec<_> = walk_json_files(&v2_home.path().join("sessions"));
    assert_eq!(sess_files.len(), 1, "only pane-beta session should remain");
    let beta_sess_path = sess_files[0].clone();
    let beta_sess: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&beta_sess_path).unwrap()).unwrap();
    let beta_cred_id = beta_sess["credential_id"].as_str().unwrap().to_string();

    let bin = assert_cmd::cargo::cargo_bin("estado");
    let wait_child = std::process::Command::new(&bin)
        .args([
            "-C",
            repo.path().to_str().unwrap(),
            "wait",
            "--timeout",
            "10",
        ])
        .env("ESTADO_V2_HOME", v2_home.path())
        .env("ESTADO_SESSION_DIR", v2_home.path().join("sessions"))
        .env("ESTADO_SESSION", "pane-beta")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Give the SSE stream a brief moment to connect, then revoke Agent B's credential as human admin.
    std::thread::sleep(Duration::from_millis(250));
    let (rev_status, rev_body) = srv
        .client()
        .request_json(
            "DELETE",
            &format!("/v1/credentials/{beta_cred_id}"),
            Some(&srv.admin_token),
            None,
            None,
        )
        .unwrap();
    assert_eq!(rev_status, 200);
    assert_eq!(rev_body["revoked"], true);

    let wait_output = wait_child.wait_with_output().unwrap();
    assert_eq!(
        wait_output.status.code(),
        Some(41),
        "expected exit code 41 on revocation, got {:?}; stderr={}",
        wait_output.status.code(),
        String::from_utf8_lossy(&wait_output.stderr)
    );
    assert!(
        !beta_sess_path.exists(),
        "stale session file must be deleted on revocation"
    );

    // 7. Transparent auto-join + live SSE `wait` wakeup on `@mention` -> exit `0`!
    estado_cmd(repo.path(), v2_home.path())
        .env("ESTADO_SESSION", "pane-gamma")
        .args(["add", "Auto-joined task"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "[estado] auto-joined 'Voxel Game'",
        ))
        .stdout("3\n");

    let gamma_files = walk_json_files(&v2_home.path().join("sessions"));
    assert_eq!(gamma_files.len(), 1);
    let gamma_sess: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&gamma_files[0]).unwrap()).unwrap();
    let gamma_handle = gamma_sess["handle"].as_str().unwrap().to_string();

    let wait_gamma = std::process::Command::new(&bin)
        .args([
            "-C",
            repo.path().to_str().unwrap(),
            "wait",
            "--timeout",
            "10",
        ])
        .env("ESTADO_V2_HOME", v2_home.path())
        .env("ESTADO_SESSION_DIR", v2_home.path().join("sessions"))
        .env("ESTADO_SESSION", "pane-gamma")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    std::thread::sleep(Duration::from_millis(250));
    // Human posts a room message @mentioning gamma -> wakes SSE stream immediately!
    let (_, rooms) = srv
        .client()
        .request_json(
            "GET",
            &format!("/v1/projects/{project_id}/rooms"),
            Some(&srv.admin_token),
            None,
            None,
        )
        .unwrap();
    let room_id = rooms.as_array().unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, thread) = srv
        .client()
        .request_json(
            "POST",
            &format!("/v1/projects/{project_id}/rooms/{room_id}/threads"),
            Some(&srv.admin_token),
            Some(&json!({ "title": "Wakeup" })),
            None,
        )
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();
    let _ = srv
        .client()
        .request_json(
            "POST",
            &format!("/v1/projects/{project_id}/threads/{thread_id}/messages"),
            Some(&srv.admin_token),
            Some(&json!({ "body": format!("@{gamma_handle} please check task 2") })),
            None,
        )
        .unwrap();

    let gamma_out = wait_gamma.wait_with_output().unwrap();
    assert!(
        gamma_out.status.success(),
        "expected SSE wait wakeup exit 0, got {:?}; stderr={}",
        gamma_out.status.code(),
        String::from_utf8_lossy(&gamma_out.stderr)
    );
    let gamma_stdout = String::from_utf8_lossy(&gamma_out.stdout);
    assert!(
        gamma_stdout.contains("please check task 2"),
        "expected wakeup payload in stdout, got: {gamma_stdout}"
    );

    // 8. `estado attach` binds existing server project into clean secret-free `.estado/project.json`
    estado_cmd(repo.path(), v2_home.path())
        .args(["attach"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Attached 'Voxel Game'"));
    let binding_raw = std::fs::read_to_string(repo.path().join(".estado/project.json")).unwrap();
    assert!(binding_raw.contains(&project_id));
    assert!(!binding_raw.contains("est_e_") && !binding_raw.contains("est_a_"));

    // 9. `estado logout` cleans up servers.json and revokes `est_e_`!
    estado_cmd(repo.path(), v2_home.path())
        .args(["logout"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Logged out from local"));
    let cfg_after = ServerConfigStore::at(v2_home.path().join("servers.json"))
        .load()
        .unwrap();
    assert!(cfg_after.servers.is_empty());
}

#[test]
fn pre_minted_container_mode_works_without_servers_json() {
    let srv = TestServer::start();
    let empty_home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let project_id = srv.create_project("Container Repo", repo.path());

    // Mint an `est_a_` session directly via human admin API (simulating CI/container injection).
    let (st, joined) = srv
        .client()
        .request_json(
            "POST",
            &format!("/v1/projects/{project_id}/agents/join"),
            Some(&srv.admin_token),
            Some(&json!({ "slug": "ci-bot", "tool": "codex" })),
            None,
        )
        .unwrap();
    assert_eq!(st, 201);
    let agent_token = joined["token"].as_str().unwrap().to_string();
    assert!(agent_token.starts_with("est_a_"));

    // With zero servers.json on disk, container env vars run status + add + wait --once!
    estado_cmd(repo.path(), empty_home.path())
        .env("ESTADO_AGENT_TOKEN", &agent_token)
        .env("ESTADO_URL", &srv.base_url)
        .env("ESTADO_PROJECT", &project_id)
        .args(["status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Container Repo"));

    estado_cmd(repo.path(), empty_home.path())
        .env("ESTADO_AGENT_TOKEN", &agent_token)
        .env("ESTADO_URL", &srv.base_url)
        .env("ESTADO_PROJECT", &project_id)
        .args(["add", "CI container task"])
        .assert()
        .success()
        .stdout("1\n");

    estado_cmd(repo.path(), empty_home.path())
        .env("ESTADO_AGENT_TOKEN", &agent_token)
        .env("ESTADO_URL", &srv.base_url)
        .env("ESTADO_PROJECT", &project_id)
        .args(["wait", "--once"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No pending inbox items"));
}

/// #150: `estado question <Q#>` shows state, pick, answer, answerer and linked decision, and the
/// `question.answered` wakeup carries the answer plus a `Details:` hint.
#[test]
fn question_command_shows_state_answer_and_linked_decision() {
    let srv = TestServer::start();
    let empty_home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let project_id = srv.create_project("Parser Repo", repo.path());
    let (st, joined) = srv
        .client()
        .request_json(
            "POST",
            &format!("/v1/projects/{project_id}/agents/join"),
            Some(&srv.admin_token),
            Some(&json!({ "slug": "q-bot", "tool": "claude" })),
            None,
        )
        .unwrap();
    assert_eq!(st, 201);
    let agent_token = joined["token"].as_str().unwrap().to_string();
    let run = |args: &[&str]| {
        let mut cmd = estado_cmd(repo.path(), empty_home.path());
        cmd.env("ESTADO_AGENT_TOKEN", &agent_token)
            .env("ESTADO_URL", &srv.base_url)
            .env("ESTADO_PROJECT", &project_id)
            .args(args);
        cmd.assert()
    };

    run(&[
        "ask",
        "Ship the parser behind a flag?",
        "--pick",
        "Flag",
        "--sure",
        "85",
        "--priority",
        "P1",
        "--body",
        "Untested on Windows.",
    ])
    .success()
    .stdout("Q1\n");
    run(&["ask", "Obsolete question"]).success().stdout("Q2\n");
    run(&["retire", "Q2", "superseded by Q1"]).success();

    run(&["question", "Q1"])
        .success()
        .stdout(predicate::str::contains(
            "QUESTION Q1 [OPEN · P1]: Ship the parser behind a flag?",
        ))
        .stdout(predicate::str::contains("BODY: Untested on Windows."))
        .stdout(predicate::str::contains("ASKED: @maya/q-bot · "))
        .stdout(predicate::str::contains(
            "PICK: \"Flag\" (85% sure) by @maya/q-bot",
        ))
        .stdout(predicate::str::contains("ANSWER").not());

    // Human answers Q1, then the agent records a decision against it.
    let (_, questions) = srv
        .client()
        .request_json(
            "GET",
            &format!("/v1/projects/{project_id}/questions"),
            Some(&srv.admin_token),
            None,
            None,
        )
        .unwrap();
    let q1_id = questions
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["num"] == 1)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, _) = srv
        .client()
        .request_json(
            "POST",
            &format!("/v1/projects/{project_id}/questions/{q1_id}/answer"),
            Some(&srv.admin_token),
            Some(&json!({ "summary": "Yes, behind --parser-v2.\nRevisit after Windows CI." })),
            None,
        )
        .unwrap();
    assert_eq!(st, 200);
    run(&["decide", "Ship parser behind a flag", "--question", "Q1"])
        .success()
        .stdout("D1\n");

    for code in ["Q1", "q1", "1"] {
        run(&["question", code])
            .success()
            .stdout(predicate::str::contains(
                "QUESTION Q1 [ANSWERED · P1]: Ship the parser behind a flag?",
            ))
            .stdout(predicate::str::contains(
                "ANSWER: Yes, behind --parser-v2.\nRevisit after Windows CI.",
            ))
            .stdout(predicate::str::contains("ANSWERED: @maya · "))
            .stdout(predicate::str::contains(
                "DECISION: D1 Ship parser behind a flag [accepted]",
            ));
    }

    let out = run(&["question", "Q1", "--json"]).success();
    let detail: serde_json::Value =
        serde_json::from_slice(&out.get_output().stdout).expect("question --json is JSON");
    assert_eq!(detail["code"], "Q1");
    assert_eq!(detail["state"], "answered");
    assert_eq!(
        detail["answer_summary"],
        "Yes, behind --parser-v2.\nRevisit after Windows CI."
    );
    assert_eq!(detail["answered_by_handle"], "maya");
    assert_eq!(detail["decisions"][0]["code"], "D1");

    run(&["question", "Q2"])
        .success()
        .stdout(predicate::str::contains(
            "QUESTION Q2 [RETIRED · P2]: Obsolete question",
        ))
        .stdout(predicate::str::contains("RETIRED: superseded by Q1 · "));

    run(&["question", "Q99"])
        .failure()
        .stderr(predicate::str::contains(
            "question Q99 not found in project",
        ));
    run(&["question", "D4"])
        .failure()
        .stderr(predicate::str::contains("expected Q#, q# or a number"));

    // The asker's `question.answered` wakeup shows the answer on one line + a details hint.
    run(&["wait", "--once"])
        .success()
        .stdout(predicate::str::contains("question.answered Q1"))
        .stdout(predicate::str::contains(
            "Answer by @maya: Yes, behind --parser-v2. Revisit after Windows CI.",
        ))
        .stdout(predicate::str::contains("Details: estado question Q1"));
}

#[test]
fn init_refuses_legacy_v1_log_without_fresh_flag() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".estado")).unwrap();
    std::fs::write(repo.path().join(".estado/log"), "ESTADO 1\n").unwrap();

    estado_cmd(repo.path(), home.path())
        .args(["init"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--fresh"));
}

#[test]
fn v1_parity_cli_verbs_work_end_to_end_over_http() {
    let srv = TestServer::start();
    let empty_home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let project_id = srv.create_project("Parity Verbs", repo.path());

    // Mint an agent session token for container mode so we can exercise all 11 HTTP verbs directly.
    let (st, joined) = srv
        .client()
        .request_json(
            "POST",
            &format!("/v1/projects/{project_id}/agents/join"),
            Some(&srv.admin_token),
            Some(&json!({
                "slug": "verb-bot",
                "tool": "claude",
                "role_profile": "worker",
                "pool_mode": "shared_pool"
            })),
            None,
        )
        .unwrap();
    assert_eq!(st, 201);
    let agent_token = joined["token"].as_str().unwrap().to_string();

    let run = |args: &[&str]| {
        let mut c = estado_cmd(repo.path(), empty_home.path());
        c.env("ESTADO_AGENT_TOKEN", &agent_token)
            .env("ESTADO_URL", &srv.base_url)
            .env("ESTADO_PROJECT", &project_id)
            .args(args);
        c
    };

    // Add 3 tasks (1, 2, 3)
    run(&["add", "Task one"]).assert().success().stdout("1\n");
    run(&["add", "Task two"]).assert().success().stdout("2\n");
    run(&["add", "Task three"]).assert().success().stdout("3\n");

    // Claim task 1 with `next`, then `release` it
    run(&["next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Claimed #1"));
    run(&["release", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 RELEASED (defined)"));

    // `rename`, `committed`, `no-commit`, `pushed`, `pr`
    run(&["rename", "1", "Task one renamed"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 RENAMED: Task one renamed"));
    run(&["committed", "1", "deadbeef"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 COMMITTED deadbeef"));
    run(&["no-commit", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 NO_COMMIT"));
    run(&["pushed", "1", "feat/verbs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 PUSHED feat/verbs"));
    run(&["pr", "1", "https://github.com/org/repo/pull/99"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "1 PR https://github.com/org/repo/pull/99",
        ));

    // Verify task 1 fields on server
    let (_, tasks_val) = srv
        .client()
        .request_json(
            "GET",
            &format!("/v1/projects/{project_id}/tasks"),
            Some(&agent_token),
            None,
            None,
        )
        .unwrap();
    let t1 = tasks_val
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["code"] == "1")
        .unwrap();
    assert_eq!(t1["title"], "Task one renamed");
    assert_eq!(t1["commit_sha"], "deadbeef");
    assert_eq!(t1["no_commit"], true);
    assert_eq!(t1["branch"], "feat/verbs");
    assert_eq!(t1["pr_url"], "https://github.com/org/repo/pull/99");

    // `fail` task 1, `cancel` task 2, `delete` task 3
    run(&["fail", "1", "tests flaky"])
        .assert()
        .success()
        .stdout("1 FAILED\n");
    run(&["cancel", "2", "superseded"])
        .assert()
        .success()
        .stdout("2 CANCELLED\n");
    run(&["delete", "3"])
        .assert()
        .success()
        .stdout("3 DELETED\n");

    // `ask`, `pick`, `retire`
    run(&["ask", "Use YAML or TOML?", "--pick", "TOML", "--sure", "70"])
        .assert()
        .success()
        .stdout("Q1\n");
    run(&[
        "pick",
        "Q1",
        "YAML",
        "--sure",
        "90",
        "--rationale",
        "matches existing configs",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("Q1 PICK \"YAML\" (90%)"));
    run(&["retire", "Q1", "config format locked elsewhere"])
        .assert()
        .success()
        .stdout("Q1 RETIRED\n");

    let (_, qs_val) = srv
        .client()
        .request_json(
            "GET",
            &format!("/v1/projects/{project_id}/questions"),
            Some(&agent_token),
            None,
            None,
        )
        .unwrap();
    let q1 = &qs_val.as_array().unwrap()[0];
    assert_eq!(q1["current_pick"], "YAML");
    assert_eq!(q1["current_pick_sure"], 90);
    assert_eq!(q1["state"], "retired");
    assert_eq!(q1["retire_reason"], "config format locked elsewhere");

    // `about` updates the project description end-to-end over HTTP (using expected_version).
    // Empty/whitespace-only descriptions are rejected before making network calls.
    let run_admin = |args: &[&str]| {
        let mut c = estado_cmd(repo.path(), empty_home.path());
        c.env("ESTADO_AGENT_TOKEN", &srv.admin_token)
            .env("ESTADO_URL", &srv.base_url)
            .env("ESTADO_PROJECT", &project_id)
            .args(args);
        c
    };
    run_admin(&["about", "   "])
        .assert()
        .failure()
        .stderr(predicate::str::contains("description cannot be empty"));
    run_admin(&["about", "  Collaborative project state testbed  "])
        .assert()
        .success()
        .stdout("ABOUT parity-verbs: Collaborative project state testbed\n");
    run_admin(&["about", "Updated v2 project description"])
        .assert()
        .success()
        .stdout("ABOUT parity-verbs: Updated v2 project description\n");

    let (_, proj_val) = srv
        .client()
        .request_json(
            "GET",
            &format!("/v1/projects/{project_id}"),
            Some(&agent_token),
            None,
            None,
        )
        .unwrap();
    assert_eq!(proj_val["description"], "Updated v2 project description");

    // First-class Artifacts (`estado artifact add|list|show|update|delete`, #154):
    let report_path = repo.path().join("plan.md");
    std::fs::write(
        &report_path,
        "# Phase 1 Plan\n\nShip A# artifacts cleanly.\n",
    )
    .unwrap();
    run(&[
        "artifact",
        "add",
        "Artifacts Phase 1 Plan",
        "--kind",
        "plan",
        "--status",
        "draft",
        "--file",
        report_path.to_str().unwrap(),
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains(
        "A1 [plan · draft] Artifacts Phase 1 Plan",
    ));

    run(&["artifact", "list", "--kind", "plan"])
        .assert()
        .success()
        .stdout(predicate::str::contains("A1"))
        .stdout(predicate::str::contains("Artifacts Phase 1 Plan"));

    run(&[
        "artifact",
        "update",
        "A1",
        "--status",
        "in_review",
        "--body",
        "# Phase 1 Plan v2\n\nReady for sign-off.",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("A1 UPDATED [v2 · in_review]"));

    run(&["artifact", "show", "a1", "--revisions"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "ARTIFACT A1 [PLAN · IN_REVIEW · v2]",
        ))
        .stdout(predicate::str::contains("REVISIONS:"))
        .stdout(predicate::str::contains("Ready for sign-off."));

    run(&["artifact", "show", "A1", "--raw"])
        .assert()
        .success()
        .stdout("# Phase 1 Plan v2\n\nReady for sign-off.\n");

    // Non-interactive `artifact approve` must require a TTY (human step-up guard).
    run(&["artifact", "approve", "A1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("interactive terminal (TTY)"));

    run(&["artifact", "delete", "A1"])
        .assert()
        .success()
        .stdout("A1 DELETED\n");
}

fn walk_json_files(root: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk_json_files(&p));
        } else if p.extension().and_then(|s| s.to_str()) == Some("json") {
            out.push(p);
        }
    }
    out
}
