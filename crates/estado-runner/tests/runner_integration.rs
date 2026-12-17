//! Integration tests for `estado-runner` (Phase 2b / 77.1–77.7).

use estado_core::domain::{
    CapsuleEntityKind, ContextCapsule, EntityKind, Task, TaskLease, TaskSize, TaskStatus,
    TestStatus,
};
use estado_core::identity::{DeliveryMode, InboxItem, InboxTier, PoolMode, PresenceState};
use estado_core::ids::{CapsuleId, PrincipalId, ProjectId, TaskId};
use estado_runner::adapters::{
    AdapterEvent, AdapterTurnRequest, AgentAdapter, ClaudePrintAdapter, CodexAppServerAdapter,
    CodexExecAdapter, MockAdapter, MockTurnScript,
};
use estado_runner::capsule::{render_capsule_prompt, render_capsule_prompt_bounded};
use estado_runner::daemon::{
    ControlSignal, InMemoryRunnerTransport, RunnerConfig, RunnerDaemon, RunnerStopReason,
    WorkAssignment,
};
use estado_runner::error::RunnerError;
use estado_runner::native_wake::{
    ApprovalSource, HookAction, NativeWakeMode, format_compact_inbox_poll, generate_hook_snippets,
    parse_claude_hook_event,
};
use estado_runner::pty_wrap::{
    PtyBridgeConfig, PtyQuiescenceDetector, PtyWakeController, PtyWakeEvent, PtyWakeMessage,
    open_pty_pair,
};
use estado_runner::session::{SessionAction, SessionKey, SessionManager, SessionRoleKind};
use estado_runner::tos::{TosGuardrailConfig, validate_tos_compliance};
use estado_runner::worktree::{WorktreeManager, branch_name_for_task, is_dirty};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

// ---------------------------------------------------------------------------
// Test Helpers
// ---------------------------------------------------------------------------

fn sample_task(id: &str, code: &str, title: &str) -> Task {
    Task {
        id: TaskId(id.into()),
        project_id: ProjectId("prj_test".into()),
        epic_id: None,
        milestone_id: None,
        parent_task_id: None,
        task_num: 77,
        sub_num: Some(1),
        code: code.into(),
        title: title.into(),
        description: format!("Implement {title}"),
        status: TaskStatus::InProgress,
        priority: 1,
        size: TaskSize::M,
        area_tags: vec!["runner".into()],
        pct: 40,
        status_msg: Some("working through implementation".into()),
        stall_reason: None,
        stall_question_id: None,
        assignee_principal_id: Some(PrincipalId("prn_agent".into())),
        created_by_principal_id: Some(PrincipalId("prn_maya".into())),
        active_ms_accum: 10_000,
        blocked_ms_accum: 0,
        pace_drift_level: 0,
        branch: Some("estado/t-77-1-runner".into()),
        commit_sha: Some("abc1234".into()),
        pr_url: None,
        no_commit: false,
        review_cycle: 0,
        harness_retry_count: 0,
        completed_at_ms: None,
        deleted_at_ms: None,
        version: 1,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_010_000,
    }
}

fn sample_capsule(entity_id: &str) -> ContextCapsule {
    ContextCapsule {
        id: CapsuleId::new(),
        project_id: ProjectId("prj_test".into()),
        entity_kind: CapsuleEntityKind::Task,
        entity_id: entity_id.into(),
        goal: "Ship headless BYOA runner with zero context rot".into(),
        acceptance_criteria: "All integration tests pass with zero clippy warnings".into(),
        plan_md: "1. Build ToS guardrails\n2. Wire session manager\n3. Run daemon tests".into(),
        linked_decisions: vec!["D12".into(), "D19".into()],
        linked_questions: vec!["Q56".into(), "Q64".into()],
        branch: Some("estado/t-77-2-runner-daemon".into()),
        commit_sha: Some("deadbeef1234".into()),
        pr_url: Some("https://github.com/example/estado/pull/42".into()),
        files_touched: vec![
            "crates/estado-runner/src/daemon.rs".into(),
            "crates/estado-runner/src/session.rs".into(),
        ],
        test_status: TestStatus::Passing,
        test_summary: Some("24 passed, 0 failed".into()),
        remaining_steps: vec![
            "Verify emergency brake pause handling".into(),
            "Verify revocation clean exit".into(),
        ],
        pitfalls: vec!["Never proxy consumer OAuth tokens".into()],
        checkpoint_note: Some("Daemon loop compiles cleanly; adding approval telemetry".into()),
        checkpointed_by: Some(PrincipalId("prn_agent".into())),
        checkpointed_at_ms: Some(1_700_000_020_000),
        version: 2,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_020_000,
    }
}

fn sample_inbox_item(
    id: &str,
    tier: InboxTier,
    kind: &str,
    entity_id: Option<&str>,
    text: &str,
) -> InboxItem {
    InboxItem {
        id: id.into(),
        project_id: ProjectId("prj_test".into()),
        recipient_principal_id: PrincipalId("prn_agent".into()),
        tier,
        kind: kind.into(),
        entity_kind: entity_id.map(|_| EntityKind::Task),
        entity_id: entity_id.map(ToOwned::to_owned),
        thread_id: None,
        message_id: None,
        payload: json!({ "text": text }),
        dedupe_key: None,
        created_at_ms: 1_700_000_000_000,
        delivered_at_ms: None,
        read_at_ms: None,
        acked_at_ms: None,
    }
}

fn sample_lease(task_id: &str, token: &str) -> TaskLease {
    TaskLease {
        task_id: TaskId(task_id.into()),
        project_id: ProjectId("prj_test".into()),
        holder_principal_id: PrincipalId("prn_agent".into()),
        credential_id: Some("cred_1".into()),
        lease_token: token.into(),
        branch: None,
        worktree_path: None,
        acquired_at_ms: 1_700_000_000_000,
        renewed_at_ms: 1_700_000_000_000,
        expires_at_ms: 1_700_000_180_000,
        version: 1,
    }
}

fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    move |key: &str| map.get(key).cloned()
}

fn run_git_test(dir: &Path, args: &[&str]) -> String {
    let run_with = |bin: &str| {
        Command::new(bin)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Estado Test",
                "-c",
                "user.email=test@estado.local",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
    };

    let out = {
        let initial = run_with("git").expect("failed to execute git");
        #[cfg(target_os = "macos")]
        {
            if !initial.status.success() && initial.stderr.windows(12).any(|w| w == b"xcode-select")
            {
                run_with("/Library/Developer/CommandLineTools/usr/bin/git")
                    .expect("failed to execute CLT git")
            } else {
                initial
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            initial
        }
    };
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

// ---------------------------------------------------------------------------
// 1. ToS Guardrails (77.2)
// ---------------------------------------------------------------------------

#[test]
fn tos_guardrails_block_shared_pool_bot_and_ci_without_api_billing() {
    let no_env = env_from(&[]);

    // owner_pool & manual are always permitted without API keys (personal BYOA)
    let owner_cfg = TosGuardrailConfig {
        pool_mode: PoolMode::OwnerPool,
        is_shared_bot: false,
        ci_mode: false,
        ack_api_billing: false,
    };
    assert!(validate_tos_compliance(&owner_cfg, &no_env).is_ok());

    let manual_cfg = TosGuardrailConfig {
        pool_mode: PoolMode::Manual,
        ..owner_cfg.clone()
    };
    assert!(validate_tos_compliance(&manual_cfg, &no_env).is_ok());

    // shared_pool blocked without API key or ack
    let shared_cfg = TosGuardrailConfig {
        pool_mode: PoolMode::SharedPool,
        is_shared_bot: false,
        ci_mode: false,
        ack_api_billing: false,
    };
    let err = validate_tos_compliance(&shared_cfg, &no_env).unwrap_err();
    assert!(matches!(err, RunnerError::TosBlocked(_)));
    assert!(err.to_string().contains("shared_pool"));

    // @bot/* handle blocked without API key or ack
    let bot_cfg =
        TosGuardrailConfig::from_handle("@bot/ci-worker", PoolMode::OwnerPool, false, false);
    assert!(bot_cfg.is_shared_bot);
    let err = validate_tos_compliance(&bot_cfg, &no_env).unwrap_err();
    assert!(matches!(err, RunnerError::TosBlocked(_)));
    assert!(err.to_string().contains("@bot/*"));

    // ci_mode blocked without API key or ack
    let ci_cfg = TosGuardrailConfig {
        pool_mode: PoolMode::OwnerPool,
        is_shared_bot: false,
        ci_mode: true,
        ack_api_billing: false,
    };
    assert!(matches!(
        validate_tos_compliance(&ci_cfg, &no_env),
        Err(RunnerError::TosBlocked(_))
    ));

    // Allowed when any API key is present
    for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY"] {
        let with_key = env_from(&[(key, "sk-test-123")]);
        assert!(validate_tos_compliance(&shared_cfg, &with_key).is_ok());
        assert!(validate_tos_compliance(&bot_cfg, &with_key).is_ok());
        assert!(validate_tos_compliance(&ci_cfg, &with_key).is_ok());
    }

    // Allowed when ack_api_billing == true
    let acked = TosGuardrailConfig {
        ack_api_billing: true,
        ..shared_cfg
    };
    assert!(validate_tos_compliance(&acked, &no_env).is_ok());
}

// ---------------------------------------------------------------------------
// 2. Native Wake & 77.7 Awaiting-Approval Hook Parsing
// ---------------------------------------------------------------------------

#[test]
fn native_wake_modes_and_honest_codex_pull_only() {
    assert_eq!(
        NativeWakeMode::AgyPushSse.delivery_mode(),
        DeliveryMode::Push
    );
    assert_eq!(
        NativeWakeMode::AgyPushSse.presence_state(),
        PresenceState::Listening
    );
    assert!(NativeWakeMode::AgyPushSse.supports_push_wake());

    assert_eq!(
        NativeWakeMode::ClaudeCron.delivery_mode(),
        DeliveryMode::Cron
    );
    assert_eq!(
        NativeWakeMode::ClaudeCron.presence_state(),
        PresenceState::Listening
    );
    assert!(!NativeWakeMode::ClaudeCron.supports_push_wake());

    // Honest pull_only for unwrapped Codex TUI
    assert_eq!(
        NativeWakeMode::for_tool("codex", false),
        NativeWakeMode::CodexPullOnly
    );
    assert_eq!(
        NativeWakeMode::CodexPullOnly.delivery_mode(),
        DeliveryMode::PullOnly
    );
    assert_eq!(
        NativeWakeMode::CodexPullOnly.presence_state(),
        PresenceState::PullOnly
    );

    // Managed by runner switches to RunnerSse
    assert_eq!(
        NativeWakeMode::for_tool("codex", true),
        NativeWakeMode::RunnerSse
    );
    assert_eq!(
        NativeWakeMode::RunnerSse.delivery_mode(),
        DeliveryMode::Runner
    );
    assert_eq!(
        NativeWakeMode::RunnerSse.presence_state(),
        PresenceState::Listening
    );
}

#[test]
fn claude_hook_parsing_and_compact_inbox_poll_and_snippets() {
    // PermissionRequest -> EnterAwaitingApproval (HookExact)
    let perm_json = r#"{
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test --workspace" }
    }"#;
    match parse_claude_hook_event(perm_json) {
        Some(HookAction::EnterAwaitingApproval(sig)) => {
            assert_eq!(sig.source, ApprovalSource::HookExact);
            assert!(sig.summary.contains("Bash"));
            assert!(sig.summary.contains("cargo test --workspace"));
        }
        other => panic!("unexpected hook action: {other:?}"),
    }

    // Notification(permission_prompt) -> EnterAwaitingApproval (HookExact)
    let notif_json = r#"{
        "hook_event_name": "Notification",
        "notification_type": "permission_prompt",
        "message": "Claude wants to edit Cargo.toml"
    }"#;
    match parse_claude_hook_event(notif_json) {
        Some(HookAction::EnterAwaitingApproval(sig)) => {
            assert_eq!(sig.source, ApprovalSource::HookExact);
            assert_eq!(sig.summary, "Claude wants to edit Cargo.toml");
        }
        other => panic!("unexpected hook action: {other:?}"),
    }

    // Unrelated notification ignored
    let idle_notif = r#"{"hook_event_name":"Notification","notification_type":"idle_prompt"}"#;
    assert_eq!(parse_claude_hook_event(idle_notif), None);

    // PostToolUse / PostToolUseFailure / Stop -> ClearAwaitingApproval
    for ev in ["PostToolUse", "PostToolUseFailure", "Stop"] {
        let raw = format!(r#"{{"hook_event_name":"{ev}"}}"#);
        assert_eq!(
            parse_claude_hook_event(&raw),
            Some(HookAction::ClearAwaitingApproval { reason: ev.into() })
        );
    }

    // Compact inbox poll formatting: empty -> empty string (quiet skip)
    assert_eq!(format_compact_inbox_poll(&[], 500), "");

    let items = vec![
        sample_inbox_item(
            "inb_bg",
            InboxTier::Background,
            "task.updated",
            Some("tsk_1"),
            "minor progress",
        ),
        sample_inbox_item(
            "inb_blk",
            InboxTier::Blocking,
            "question.asked",
            Some("tsk_2"),
            "Need approval on DB schema",
        ),
        sample_inbox_item(
            "inb_fyi",
            InboxTier::ReadyFyi,
            "task.ready",
            Some("tsk_3"),
            "PR ready for review",
        ),
    ];
    let digest = format_compact_inbox_poll(&items, 1000);
    assert!(digest.starts_with("INBOX 3 item(s) [blocking=1 fyi=1 bg=1]:"));
    // Blocking item must appear before ReadyFyi and Background
    let pos_blk = digest.find("inb_blk").unwrap();
    let pos_fyi = digest.find("inb_fyi").unwrap();
    let pos_bg = digest.find("inb_bg").unwrap();
    assert!(pos_blk < pos_fyi && pos_fyi < pos_bg);

    // Tight max_chars truncates deterministically with (+N more)
    let short = format_compact_inbox_poll(&items, 130);
    assert!(short.chars().count() <= 130);
    assert!(short.contains("more)") || short.contains("..."));

    // Hook snippets generated cleanly for claude, agy, codex
    let claude_snip = generate_hook_snippets("claude");
    assert!(claude_snip["hooks"]["PermissionRequest"].is_array());
    assert!(claude_snip["hooks"]["PostToolUse"].is_array());
    assert!(claude_snip["hooks"]["Stop"].is_array());

    let agy_snip = generate_hook_snippets("agy");
    assert!(agy_snip["hooks"]["SessionStart"].is_array());
    assert_eq!(agy_snip["delivery_mode"], "push");

    let codex_snip = generate_hook_snippets("codex");
    assert_eq!(codex_snip["delivery_mode"], "pull_only");
    assert_eq!(codex_snip["presence_state"], "pull_only");
}

// ---------------------------------------------------------------------------
// 3. Session Lifecycle & Context Capsule (77.3)
// ---------------------------------------------------------------------------

#[test]
fn session_manager_resumes_same_task_and_resets_on_new_task_or_review_gate() {
    let mut mgr = SessionManager::new();
    let task_a = sample_task("tsk_A", "77.3", "Context Capsule Injector");
    let cap_a = sample_capsule("tsk_A");
    let task_b = sample_task("tsk_B", "77.4", "Official CLI Adapters");
    let cap_b = sample_capsule("tsk_B");

    let key_a_work = SessionKey::task_work("tsk_A");
    let key_a_review = SessionKey::review_gate("tsk_A");
    let key_b_work = SessionKey::task_work("tsk_B");

    // 1. First turn on Task A -> StartFresh seeded with full Context Capsule
    let action1 = mgr.plan_turn(
        &key_a_work,
        &task_a,
        Some(&cap_a),
        None,
        Some("Finish unit tests"),
    );
    match action1 {
        SessionAction::StartFresh { prompt } => {
            assert!(prompt.contains("# Task 77.3: Context Capsule Injector"));
            assert!(prompt.contains("Ship headless BYOA runner with zero context rot"));
            assert!(prompt.contains("D12, D19"));
            assert!(prompt.contains("Q56, Q64"));
            assert!(prompt.contains("estado/t-77-2-runner-daemon"));
            assert!(prompt.contains("deadbeef1234"));
            assert!(prompt.contains("crates/estado-runner/src/daemon.rs"));
            assert!(prompt.contains("24 passed, 0 failed"));
            assert!(prompt.contains("Never proxy consumer OAuth tokens"));
            assert!(prompt.contains("Finish unit tests"));
        }
        other => panic!("expected StartFresh, got {other:?}"),
    }

    // Record provider session emitted by adapter
    mgr.record_session(key_a_work.clone(), "prov-sess-A1");

    // 2. Same entity + same role follow-up -> Resume
    let action2 = mgr.plan_turn(&key_a_work, &task_a, Some(&cap_a), None, None);
    assert_eq!(
        action2,
        SessionAction::Resume {
            provider_session_id: "prov-sess-A1".into()
        }
    );

    // 3. Switching to ReviewGate on the SAME entity -> StartFresh (unbiased review!)
    let action3 = mgr.plan_turn(&key_a_review, &task_a, Some(&cap_a), None, None);
    assert!(matches!(action3, SessionAction::StartFresh { .. }));

    // 4. New entity Task B -> StartFresh seeded with Task B capsule
    let action4 = mgr.plan_turn(&key_b_work, &task_b, Some(&cap_b), None, None);
    match action4 {
        SessionAction::StartFresh { prompt } => {
            assert!(prompt.contains("# Task 77.4: Official CLI Adapters"));
        }
        other => panic!("expected StartFresh for new task, got {other:?}"),
    }

    // 5. Explicit invalidation & clear_all
    assert_eq!(mgr.invalidate("tsk_A"), 1);
    assert!(matches!(
        mgr.plan_turn(&key_a_work, &task_a, Some(&cap_a), None, None),
        SessionAction::StartFresh { .. }
    ));

    mgr.record_session(key_b_work, "prov-sess-B1");
    assert_eq!(mgr.len(), 1);
    mgr.clear_all();
    assert!(mgr.is_empty());

    // Bounded capsule prompt never exceeds max_chars
    let bounded = render_capsule_prompt_bounded(&task_a, Some(&cap_a), None, None, 180);
    assert!(bounded.chars().count() <= 180);
    assert!(bounded.ends_with("[capsule truncated]"));
    let full = render_capsule_prompt(&task_a, Some(&cap_a), None, None);
    assert!(full.len() > bounded.len());
}

// ---------------------------------------------------------------------------
// 4. Official CLI Adapters: Command Building & Stream Parsing (77.4)
// ---------------------------------------------------------------------------

#[test]
fn adapters_build_commands_and_parse_json_and_jsonrpc_streams() {
    let fresh_req = AdapterTurnRequest {
        workdir: PathBuf::from("/tmp/repo"),
        prompt: "Implement feature".into(),
        resume_session_id: None,
        env_overrides: vec![],
    };
    let resume_req = AdapterTurnRequest {
        resume_session_id: Some("thr_42".into()),
        ..fresh_req.clone()
    };

    // CodexExecAdapter command building
    let codex_exec = CodexExecAdapter::default();
    let spec_fresh = codex_exec.build_command(&fresh_req).unwrap();
    assert_eq!(spec_fresh.program, "codex");
    assert_eq!(spec_fresh.args, vec!["exec", "--json", "Implement feature"]);

    let spec_resume = codex_exec.build_command(&resume_req).unwrap();
    assert_eq!(
        spec_resume.args,
        vec!["exec", "resume", "thr_42", "--json", "Implement feature"]
    );

    // CodexExecAdapter JSONL stream parsing
    assert_eq!(
        CodexExecAdapter::parse_line(r#"{"type":"thread.started","thread_id":"thr_99"}"#),
        vec![AdapterEvent::SessionStarted("thr_99".into())]
    );
    assert_eq!(
        CodexExecAdapter::parse_line(r#"{"type":"item.completed","item":{"text":"Done editing"}}"#),
        vec![AdapterEvent::OutputDelta("Done editing".into())]
    );
    assert_eq!(
        CodexExecAdapter::parse_line(r#"{"type":"turn.completed","summary":"All green"}"#),
        vec![AdapterEvent::Completed {
            summary: "All green".into(),
            exit_code: 0
        }]
    );

    // CodexAppServerAdapter JSON-RPC command + approval/request parsing
    let app_server = CodexAppServerAdapter::default();
    let app_spec = app_server.build_command(&resume_req).unwrap();
    assert_eq!(app_spec.args, vec!["app-server"]);
    let stdin = app_spec.stdin_payload.as_deref().unwrap();
    assert!(stdin.contains(r#""method":"turn/start""#));
    assert!(stdin.contains(r#""threadId":"thr_42""#));

    assert_eq!(
        CodexAppServerAdapter::parse_line(
            r#"{"jsonrpc":"2.0","method":"thread/started","params":{"threadId":"thr_rpc_1"}}"#
        ),
        vec![AdapterEvent::SessionStarted("thr_rpc_1".into())]
    );
    assert_eq!(
        CodexAppServerAdapter::parse_line(
            r#"{"jsonrpc":"2.0","method":"approval/request","params":{"tool":"shell","command":"rm -rf target/tmp"}}"#
        ),
        vec![AdapterEvent::ApprovalRequested {
            summary: "shell: rm -rf target/tmp".into()
        }]
    );
    assert_eq!(
        CodexAppServerAdapter::parse_line(
            r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"summary":"RPC ok"}}"#
        ),
        vec![AdapterEvent::Completed {
            summary: "RPC ok".into(),
            exit_code: 0
        }]
    );

    // ClaudePrintAdapter enforces API key when require_api_key=true
    let claude = ClaudePrintAdapter::default();
    let no_env = env_from(&[]);
    assert!(matches!(
        claude.build_command_with_env(&fresh_req, &no_env),
        Err(RunnerError::TosBlocked(_))
    ));

    let with_anthropic = env_from(&[("ANTHROPIC_API_KEY", "sk-ant-test")]);
    let claude_spec = claude
        .build_command_with_env(&resume_req, &with_anthropic)
        .unwrap();
    assert_eq!(claude_spec.program, "claude");
    assert_eq!(
        claude_spec.args,
        vec![
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--resume",
            "thr_42",
            "Implement feature"
        ]
    );

    // ClaudePrintAdapter stream-json parsing
    assert_eq!(
        ClaudePrintAdapter::parse_line(
            r#"{"type":"system","subtype":"init","session_id":"claude_s1"}"#
        ),
        vec![AdapterEvent::SessionStarted("claude_s1".into())]
    );
    assert_eq!(
        ClaudePrintAdapter::parse_line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Working on it"}]}}"#
        ),
        vec![AdapterEvent::OutputDelta("Working on it".into())]
    );
    assert_eq!(
        ClaudePrintAdapter::parse_line(
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Shipped!"}"#
        ),
        vec![AdapterEvent::Completed {
            summary: "Shipped!".into(),
            exit_code: 0
        }]
    );
}

// ---------------------------------------------------------------------------
// 5. Real Temp Git Repo Worktree Lifecycle (77.5)
// ---------------------------------------------------------------------------

#[test]
fn git_worktree_lifecycle_worker_reviewer_and_dirty_preservation() {
    assert_eq!(
        branch_name_for_task("77.5", "Isolated Git Worktree Manager!"),
        "estado/t-77-5-isolated-git-worktree-manager"
    );

    let repo_dir = tempfile::tempdir().unwrap();
    let wt_base = tempfile::tempdir().unwrap();

    run_git_test(repo_dir.path(), &["init", "-q"]);
    std::fs::write(repo_dir.path().join("README.md"), "hello v1\n").unwrap();
    run_git_test(repo_dir.path(), &["add", "README.md"]);
    run_git_test(repo_dir.path(), &["commit", "-q", "-m", "initial commit"]);
    let base_sha = run_git_test(repo_dir.path(), &["rev-parse", "HEAD"]);

    let mgr = WorktreeManager::new(wt_base.path());

    // 1. Worker worktree created on estado/t-... branch
    let worker = mgr
        .ensure_worker_worktree(
            repo_dir.path(),
            "prj_demo",
            "77.5",
            "Worktree Manager",
            "HEAD",
        )
        .unwrap();
    assert!(!worker.detached);
    assert!(!worker.reused);
    assert_eq!(
        worker.branch.as_deref(),
        Some("estado/t-77-5-worktree-manager")
    );
    assert_eq!(worker.head_sha, base_sha);
    assert!(!is_dirty(&worker.path).unwrap());

    // Re-calling reuses existing worktree cleanly
    let worker_reused = mgr
        .ensure_worker_worktree(
            repo_dir.path(),
            "prj_demo",
            "77.5",
            "Worktree Manager",
            "HEAD",
        )
        .unwrap();
    assert!(worker_reused.reused);
    assert_eq!(worker_reused.path, worker.path);

    // Make a commit inside worker worktree so reviewer can inspect that exact commit_sha
    std::fs::write(worker.path.join("feature.rs"), "pub fn ok() {}\n").unwrap();
    run_git_test(&worker.path, &["add", "feature.rs"]);
    run_git_test(&worker.path, &["commit", "-q", "-m", "add feature"]);
    let feature_sha = run_git_test(&worker.path, &["rev-parse", "HEAD"]);

    // Now dirty the worker worktree with uncommitted work (simulating a crash!)
    std::fs::write(worker.path.join("wip.txt"), "uncommitted crash work\n").unwrap();
    assert!(is_dirty(&worker.path).unwrap());

    // 2. Reviewer worktree created as detached HEAD at feature_sha
    let reviewer = mgr
        .ensure_reviewer_worktree(repo_dir.path(), "prj_demo", "77.5", &feature_sha)
        .unwrap();
    assert!(reviewer.detached);
    assert!(reviewer.branch.is_none());
    assert_eq!(reviewer.head_sha, feature_sha);
    assert!(!is_dirty(&reviewer.path).unwrap());
    assert!(reviewer.path.join("feature.rs").exists());
    assert!(!reviewer.path.join("wip.txt").exists());

    // List sees both worktrees (1 dirty, 1 clean)
    let listed = mgr.list_worktrees("prj_demo").unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed.iter().filter(|w| w.dirty).count(), 1);
    assert_eq!(listed.iter().filter(|w| !w.dirty).count(), 1);

    // 3. prune(force_dirty=false) removes clean reviewer worktree but PRESERVES dirty worker!
    let report_safe = mgr
        .prune_worktrees(repo_dir.path(), "prj_demo", false)
        .unwrap();
    assert_eq!(report_safe.removed, vec![reviewer.path.clone()]);
    assert_eq!(report_safe.preserved_dirty, vec![worker.path.clone()]);
    assert!(worker.path.exists());
    assert!(!reviewer.path.exists());

    // 4. prune(force_dirty=true) removes dirty worker worktree too!
    let report_force = mgr
        .prune_worktrees(repo_dir.path(), "prj_demo", true)
        .unwrap();
    assert_eq!(report_force.removed, vec![worker.path.clone()]);
    assert!(report_force.preserved_dirty.is_empty());
    assert!(!worker.path.exists());
}

// ---------------------------------------------------------------------------
// 6. PTY Quiescence & Interactive Approval Prompt Detector (77.6 & 77.7)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pty_quiescence_and_approval_prompt_detection_and_wake_controller() {
    // Verify real Unix PTY allocation works cleanly
    #[cfg(unix)]
    {
        let pair = open_pty_pair().expect("openpty should succeed");
        drop(pair);
    }

    // Detector unit behavior: ANSI stripping, quiescence window, and approval matching
    let mut det = PtyQuiescenceDetector::new(500, 1_000);
    assert!(!det.is_quiescent(1_200));
    assert_eq!(det.ms_until_quiescent(1_200), 300);
    assert!(det.is_quiescent(1_500));

    let none_sig = det.observe_output("\x1b[32mBuilding crate...\x1b[0m\n", 1_600);
    assert!(none_sig.is_none());
    assert!(!det.is_quiescent(1_800));

    let sig = det
        .observe_output(
            "\x1b[1;33mDo you want to proceed with BypassSandbox? [y/N]\x1b[0m\n",
            1_900,
        )
        .expect("should detect interactive approval prompt");
    assert_eq!(sig.source, ApprovalSource::PtyExact);
    assert!(sig.summary.contains("Do you want to proceed"));

    // Async PtyWakeController: holds wake while approval prompt is active, injects once cleared & quiescent
    let cfg = PtyBridgeConfig {
        tool: "codex".into(),
        args: vec![],
        idle_threshold_ms: 40,
        poll_interval_ms: 15,
        wake_prefix: "[wake] ".into(),
    };
    let mut controller = PtyWakeController::new(cfg);

    let (out_tx, out_rx) = mpsc::channel(16);
    let (wake_tx, wake_rx) = mpsc::channel(16);
    let (pty_in_tx, mut pty_in_rx) = mpsc::channel(16);
    let (ev_tx, mut ev_rx) = mpsc::channel(16);

    let handle =
        tokio::spawn(async move { controller.run(out_rx, wake_rx, pty_in_tx, ev_tx).await });

    // Emit an approval prompt and enqueue a wake message
    out_tx
        .send("Allow command `cargo publish`? [y/N]\n".into())
        .await
        .unwrap();
    wake_tx
        .send(PtyWakeMessage::new("New inbox item on task 77.6"))
        .await
        .unwrap();

    // First event must be ApprovalDetected (PtyExact)
    let first_ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        first_ev,
        PtyWakeEvent::ApprovalDetected(ref s) if s.source == ApprovalSource::PtyExact
    ));

    // Confirm wake was NOT prematurely injected into the approval prompt
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(pty_in_rx.try_recv().is_err());

    // Push enough normal output lines (>8) so the approval prompt scrolls out -> ApprovalCleared
    let normal_burst = (0..10)
        .map(|i| format!("step {i} completed ok\n"))
        .collect::<String>();
    out_tx.send(normal_burst).await.unwrap();

    let mut saw_cleared = false;
    let mut saw_injected = false;
    for _ in 0..4 {
        let ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            PtyWakeEvent::ApprovalCleared => saw_cleared = true,
            PtyWakeEvent::Injected(txt) => {
                assert_eq!(txt, "[wake] New inbox item on task 77.6\n");
                saw_injected = true;
                break;
            }
            _ => {}
        }
    }
    assert!(saw_cleared, "expected ApprovalCleared event");
    assert!(saw_injected, "expected Injected event after quiescence");

    let written = pty_in_rx.recv().await.unwrap();
    assert_eq!(
        String::from_utf8(written).unwrap(),
        "[wake] New inbox item on task 77.6\n"
    );

    drop(out_tx);
    drop(wake_tx);
    handle.await.unwrap().unwrap();
}

// ---------------------------------------------------------------------------
// 7. End-to-End RunnerDaemon with MockAdapter (77.2, 77.3, 77.7)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn runner_daemon_end_to_end_capsule_approval_resume_reset_pause_and_revoke() {
    let transport = Arc::new(InMemoryRunnerTransport::new());

    let task_1 = sample_task("tsk_1", "77.2", "Runner Core Loop");
    let cap_1 = sample_capsule("tsk_1");
    let task_2 = sample_task("tsk_2", "77.5", "Isolated Worktrees");
    let cap_2 = sample_capsule("tsk_2");

    transport.put_capsule("tsk_1", cap_1.clone());
    transport.put_capsule("tsk_2", cap_2.clone());

    // Queue Turn 1 via pull: emits SessionStarted -> ApprovalRequested -> OutputDelta -> Completed
    // Includes a lease so periodic lease renewal fires during the turn!
    transport.enqueue_pull_work(WorkAssignment {
        task: task_1.clone(),
        lease: Some(sample_lease("tsk_1", "lease_tok_1")),
        capsule: None, // forces daemon to fetch capsule from transport
        role_kind: SessionRoleKind::TaskWork,
        inbox_item: None,
        extra_instructions: None,
    });

    // Register Turn 2 via Inbox follow-up on SAME task_1 (must RESUME prov_sess_1!)
    let followup_item = sample_inbox_item(
        "inb_followup_1",
        InboxTier::Blocking,
        "thread.reply",
        Some("tsk_1"),
        "Please also check clippy warnings",
    );
    transport.register_inbox_work(
        "inb_followup_1",
        WorkAssignment {
            task: task_1.clone(),
            lease: None,
            capsule: None,
            role_kind: SessionRoleKind::TaskWork,
            inbox_item: Some(followup_item.clone()),
            extra_instructions: None,
        },
    );

    // Register Turn 3 via Inbox on NEW task_2 (must START FRESH with Context Capsule!)
    let task2_item = sample_inbox_item(
        "inb_task_2",
        InboxTier::Blocking,
        "task.assigned",
        Some("tsk_2"),
        "Start worktree implementation",
    );
    transport.register_inbox_work(
        "inb_task_2",
        WorkAssignment {
            task: task_2.clone(),
            lease: None,
            capsule: None,
            role_kind: SessionRoleKind::TaskWork,
            inbox_item: Some(task2_item.clone()),
            extra_instructions: None,
        },
    );

    // Queue Turn 4 on pull that MUST NOT run while paused!
    transport.enqueue_pull_work(WorkAssignment {
        task: sample_task("tsk_paused_blocked", "77.9", "Must Not Run While Paused"),
        lease: None,
        capsule: None,
        role_kind: SessionRoleKind::TaskWork,
        inbox_item: None,
        extra_instructions: None,
    });

    let adapter = Arc::new(MockAdapter::new([
        // Turn 1: starts session, requests approval, resumes output, completes
        MockTurnScript::from_events(vec![
            AdapterEvent::SessionStarted("prov_sess_1".into()),
            AdapterEvent::ApprovalRequested {
                summary: "Run cargo test -p estado-runner".into(),
            },
            AdapterEvent::OutputDelta("Approval granted; running tests...".into()),
            AdapterEvent::Completed {
                summary: "Turn 1 done".into(),
                exit_code: 0,
            },
        ])
        .with_delay(20),
        // Turn 2: same-task follow-up
        MockTurnScript::from_events(vec![AdapterEvent::Completed {
            summary: "Turn 2 clippy clean".into(),
            exit_code: 0,
        }]),
        // Turn 3: new task 2 -> fresh session
        MockTurnScript::from_events(vec![
            AdapterEvent::SessionStarted("prov_sess_2".into()),
            AdapterEvent::Completed {
                summary: "Turn 3 done".into(),
                exit_code: 0,
            },
        ]),
    ]));

    let mut cfg = RunnerConfig::new(
        ProjectId("prj_test".into()),
        PrincipalId("prn_agent".into()),
        "@maya/codex-fox",
        PathBuf::from("/tmp"),
        TosGuardrailConfig::from_handle("@maya/codex-fox", PoolMode::OwnerPool, false, false),
    );
    cfg.lease_renew_interval = Duration::from_millis(25);
    cfg.pull_poll_interval = Duration::from_millis(200);
    cfg.heartbeat_interval = Duration::from_secs(60);

    let mut daemon = RunnerDaemon::new(cfg, transport.clone(), adapter.clone());
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);

    let driver_transport = transport.clone();
    let driver_adapter = adapter.clone();
    let driver = tokio::spawn(async move {
        // Wait for Turn 1 to finish
        wait_until(|| !driver_adapter.recorded_requests().is_empty()).await;
        // Pause before Turn 4 can be claimed on pull? Wait: Turn 4 is in pull queue;
        // immediately pause, send follow-up & task 2 only after checking pause behavior!
        // Let's pause right after Turn 1 starts or after Turn 1+2+3.
        // Actually, let's drive in a crisp deterministic sequence:
        // Send inbox follow-up for task 1 right away (it's processed ahead of next pull tick or buffered during Turn 1)
        driver_transport
            .send_signal(ControlSignal::inbox(followup_item))
            .await
            .unwrap();
        driver_transport
            .send_signal(ControlSignal::inbox(task2_item))
            .await
            .unwrap();
        // Immediately send Emergency Brake Paused so pull_queue's `tsk_paused_blocked` is NEVER claimed!
        driver_transport.set_paused(true);
        driver_transport
            .send_signal(ControlSignal::Paused {
                reason: Some("human emergency brake".into()),
            })
            .await
            .unwrap();

        // Wait a bit; since paused is active, nothing past Turn 1 should dispatch while paused!
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            driver_adapter.recorded_requests().len(),
            1,
            "daemon must not dispatch new work while paused"
        );

        // Resume only to process the 2 deferred inbox items, then re-pause before pull claims Turn 4
        driver_transport.set_paused(false);
        driver_transport
            .send_signal(ControlSignal::Resumed)
            .await
            .unwrap();

        wait_until(|| driver_adapter.recorded_requests().len() >= 3).await;

        // Pause again and verify Turn 4 stays unclaimed, then revoke to stop cleanly
        driver_transport.set_paused(true);
        driver_transport
            .send_signal(ControlSignal::Paused {
                reason: Some("brake before revoke".into()),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;

        driver_transport
            .send_signal(ControlSignal::Revoked {
                reason: "owner revoked agent token".into(),
            })
            .await
            .unwrap();
    });

    let stop_reason = daemon
        .run_with_env(shutdown_rx, env_from(&[]))
        .await
        .expect("daemon should exit cleanly on revocation");
    driver.await.unwrap();

    assert_eq!(
        stop_reason,
        RunnerStopReason::Revoked("owner revoked agent token".into())
    );

    // Inspect recorded adapter requests (exact 3 turns; paused Turn 4 never ran!)
    let reqs = adapter.recorded_requests();
    assert_eq!(reqs.len(), 3);

    // Turn 1: fresh session seeded with Context Capsule for task 1
    assert_eq!(reqs[0].resume_session_id, None);
    assert!(reqs[0].prompt.contains("# Task 77.2: Runner Core Loop"));
    assert!(
        reqs[0]
            .prompt
            .contains("Ship headless BYOA runner with zero context rot")
    );

    // Turn 2: same-task follow-up RESUMED prov_sess_1!
    assert_eq!(reqs[1].resume_session_id.as_deref(), Some("prov_sess_1"));
    assert!(reqs[1].prompt.contains("Please also check clippy warnings"));

    // Turn 3: new task 2 RESET to fresh session seeded with Context Capsule!
    assert_eq!(reqs[2].resume_session_id, None);
    assert!(reqs[2].prompt.contains("# Task 77.5: Isolated Worktrees"));

    // Verify telemetry captured AwaitingApproval (hook_exact) and auto-cleared back to Active & Listening
    let telemetry = transport.telemetry_log();
    let approval_idx = telemetry
        .iter()
        .position(|t| {
            t.presence_state == PresenceState::AwaitingApproval
                && t.approval_summary.as_deref() == Some("Run cargo test -p estado-runner")
                && t.approval_source.as_deref() == Some("hook_exact")
                && t.approval_since_ms.is_some()
        })
        .expect("expected AwaitingApproval telemetry event");

    // Must clear back to Active (on OutputDelta) and Listening (on turn completion) after approval
    assert!(
        telemetry[approval_idx + 1..]
            .iter()
            .any(|t| t.presence_state == PresenceState::Active && t.approval_summary.is_none()),
        "expected Active telemetry clearing approval on resumed output"
    );
    assert!(
        telemetry[approval_idx + 1..]
            .iter()
            .any(|t| t.presence_state == PresenceState::Listening && t.current_task_id.is_none()),
        "expected Listening telemetry after turn completion"
    );

    // Verify lease renewal happened during Turn 1
    assert!(
        !transport.lease_renewals().is_empty(),
        "expected periodic lease renewal during Turn 1"
    );
    assert_eq!(transport.lease_renewals()[0].1, "lease_tok_1");

    // Verify both inbox items were acked
    let acked = transport.acked_inbox_ids();
    assert!(acked.contains(&"inb_followup_1".to_string()));
    assert!(acked.contains(&"inb_task_2".to_string()));

    // Verify daemon stats
    assert_eq!(daemon.stats().turns_completed, 3);
    assert_eq!(daemon.stats().approvals_reported, 1);
    assert!(daemon.stats().leases_renewed >= 1);
}

#[tokio::test]
async fn runner_daemon_blocks_startup_when_tos_guardrail_fails() {
    let transport = Arc::new(InMemoryRunnerTransport::new());
    let adapter = Arc::new(MockAdapter::new([]));
    let cfg = RunnerConfig::new(
        ProjectId("prj_test".into()),
        PrincipalId("prn_bot".into()),
        "@bot/shared-ci",
        PathBuf::from("/tmp"),
        TosGuardrailConfig::from_handle("@bot/shared-ci", PoolMode::SharedPool, true, false),
    );

    let mut daemon = RunnerDaemon::new(cfg, transport, adapter);
    let (_tx, rx) = watch::channel(false);
    let err = daemon.run_with_env(rx, env_from(&[])).await.unwrap_err();
    assert!(matches!(err, RunnerError::TosBlocked(_)));
}

async fn wait_until<F>(mut pred: F)
where
    F: FnMut() -> bool,
{
    for _ in 0..200 {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for condition");
}
