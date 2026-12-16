//! Zero-friction local & 1-line remote BYOA agent CLI commands (`join`, `leave`, `connect`,
//! `heartbeat`, `next`, `wait`) plus central-DB `root_path` auto-discovery (Task 100).

use estado_core::clock;
use estado_core::dispatch::{
    DispatchCandidate, compute_area_collision_penalty, is_eligible_for_pull, score_candidate,
};
use estado_core::domain::{
    ActorContext, CapsuleEntityKind, PrincipalKind, Project, Task, TaskStatus,
};
use estado_core::identity::{
    AgentRoleProfile, DeliveryMode, PoolMode, PresenceState, ProjectAgent, QuotaState,
    format_byoa_handle,
};
use estado_core::ids::{EpicId, TaskId};
use estado_core::project;
use estado_core::registry;
use estado_core::storage::{
    CapsuleStore, ClaimOutcome, ClaimRequest, EnsurePrincipalInput, InboxStore,
    PartyStore, ProjectStore, TaskFilter, UpsertProjectAgentInput, UpsertTelemetryInput, WorkStore,
};
use estado_storage_sqlite::SqliteStorage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ANIMALS: &[&str] = &[
    "owl", "fox", "lynx", "hawk", "wolf", "bear", "crow", "hare", "puma", "ibex", "seal", "wren",
    "kite", "mink", "orca", "stag", "bison", "otter", "falcon", "gecko", "marten", "badger",
    "heron", "swift",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalAgentSession {
    pub project_id: String,
    pub principal_id: String,
    pub handle: String,
    pub tool: String,
    pub delivery_mode: DeliveryMode,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteProfile {
    pub server_url: String,
    pub project_id: String,
    pub token: String,
    pub delivery_mode: DeliveryMode,
}

pub fn estado_v2_dir() -> Result<PathBuf, String> {
    if let Ok(override_db) = std::env::var("ESTADO_V2_DB")
        && !override_db.trim().is_empty()
    {
        let p = PathBuf::from(override_db);
        if let Some(parent) = p.parent() {
            return Ok(parent.to_path_buf());
        }
    }
    let home = registry::home()
        .ok_or_else(|| "could not determine HOME directory for ~/.estado/v2".to_string())?;
    Ok(home.join(".estado").join("v2"))
}

fn session_file_path(project_id: &str) -> Result<PathBuf, String> {
    Ok(estado_v2_dir()?
        .join("sessions")
        .join(format!("{project_id}.json")))
}

fn remote_profile_path() -> Result<PathBuf, String> {
    Ok(estado_v2_dir()?.join("remote.json"))
}

pub fn load_local_session(project_id: &str) -> Option<LocalAgentSession> {
    let path = session_file_path(project_id).ok()?;
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_local_session(sess: &LocalAgentSession) -> Result<(), String> {
    let path = session_file_path(&sess.project_id)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(sess).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| e.to_string())
}

fn remove_local_session(project_id: &str) {
    if let Ok(path) = session_file_path(project_id) {
        let _ = std::fs::remove_file(path);
    }
}

pub fn load_remote_profile() -> Option<RemoteProfile> {
    if let (Ok(url), Ok(project_id), Ok(token)) = (
        std::env::var("ESTADO_URL"),
        std::env::var("ESTADO_PROJECT"),
        std::env::var("ESTADO_TOKEN"),
    ) {
        let url = url.trim().trim_end_matches('/').to_string();
        let project_id = project_id.trim().to_string();
        let token = token.trim().to_string();
        if !url.is_empty() && !project_id.is_empty() && !token.is_empty() {
            return Some(RemoteProfile {
                server_url: url,
                project_id,
                token,
                delivery_mode: DeliveryMode::Push,
            });
        }
    }
    let path = remote_profile_path().ok()?;
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_remote_profile(profile: &RemoteProfile) -> Result<PathBuf, String> {
    let path = remote_profile_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(profile).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Auto-discover a project inside the central `~/.estado/v2/estado.db` by matching `root_path`
/// against `cwd` (or its main git worktree). Works seamlessly even for projects added via Web UI
/// without a `.estado/project.json` file on disk.
pub fn find_project_in_central_db(
    cwd: &Path,
    central_db_path: &Path,
) -> Result<Option<(SqliteStorage, Project)>, String> {
    if !central_db_path.is_file() {
        return Ok(None);
    }
    let canon = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let main_wt = project::main_worktree_path(&canon);
    let store = SqliteStorage::open(central_db_path).map_err(|e| e.to_string())?;
    let projects = store.list_projects().map_err(|e| e.to_string())?;

    let mut best: Option<(usize, Project)> = None;
    for proj in projects {
        let Some(ref rp) = proj.root_path else {
            continue;
        };
        let rp_path = Path::new(rp);
        let rp_canon = std::fs::canonicalize(rp_path).unwrap_or_else(|_| rp_path.to_path_buf());
        if canon.starts_with(&rp_canon) || main_wt.starts_with(&rp_canon) {
            let score = rp_canon.as_os_str().len();
            if best.as_ref().is_none_or(|(best_len, _)| score > *best_len) {
                best = Some((score, proj));
            }
        }
    }

    Ok(best.map(|(_, proj)| (store, proj)))
}

fn infer_tool_from_env() -> String {
    if std::env::var_os("CLAUDECODE").is_some() || std::env::var_os("CLAUDE_CODE").is_some() {
        return "claude".into();
    }
    if std::env::var_os("CODEX_CI").is_some()
        || std::env::var_os("CODEX_SANDBOX").is_some()
        || std::env::var_os("CODEX_THREAD_ID").is_some()
    {
        return "codex".into();
    }
    if std::env::var_os("ANTIGRAVITY_CLI").is_some() || std::env::var_os("AGY_SESSION").is_some() {
        return "agy".into();
    }
    "agent".into()
}

fn recommended_delivery_for_tool(tool: &str) -> DeliveryMode {
    match tool.trim().to_ascii_lowercase().as_str() {
        "codex" => DeliveryMode::Runner,
        _ => DeliveryMode::Push,
    }
}

pub fn pick_collision_free_slug(tool: &str, active_agents: &[ProjectAgent]) -> String {
    let prefix: String = tool
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let prefix = if prefix.is_empty() {
        "agent".to_string()
    } else {
        prefix
    };

    let mut taken: HashSet<String> = HashSet::new();
    for a in active_agents {
        let lower = a.handle.to_ascii_lowercase();
        taken.insert(lower.clone());
        if let Some((_, suffix)) = lower.split_once('/') {
            taken.insert(suffix.to_string());
        }
    }

    // Deterministic-yet-varied starting offset using current ms.
    let offset = (clock::now_ms().unsigned_abs() as usize) % ANIMALS.len();
    for i in 0..ANIMALS.len() {
        let animal = ANIMALS[(offset + i) % ANIMALS.len()];
        let candidate = format!("{prefix}-{animal}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }

    let mut n = 2usize;
    loop {
        let candidate = format!("{prefix}-{n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

pub fn parse_role_profile(raw: &str) -> Result<AgentRoleProfile, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "worker" => Ok(AgentRoleProfile::Worker),
        "coordinator" => Ok(AgentRoleProfile::Coordinator),
        "reviewer" => Ok(AgentRoleProfile::Reviewer),
        "analyst" => Ok(AgentRoleProfile::Analyst),
        "generalist" => Ok(AgentRoleProfile::Generalist),
        other => Err(format!(
            "invalid role {other:?}: expected worker, coordinator, reviewer, analyst, or generalist"
        )),
    }
}

pub fn parse_pool_mode(raw: &str) -> Result<PoolMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "owner_pool" | "owner" => Ok(PoolMode::OwnerPool),
        "shared_pool" | "shared" => Ok(PoolMode::SharedPool),
        "manual" => Ok(PoolMode::Manual),
        other => Err(format!(
            "invalid pool mode {other:?}: expected owner_pool, shared_pool, or manual"
        )),
    }
}

pub fn parse_delivery_mode(raw: &str) -> Result<DeliveryMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "push" => Ok(DeliveryMode::Push),
        "cron" => Ok(DeliveryMode::Cron),
        "runner" => Ok(DeliveryMode::Runner),
        "pull_only" | "pull" => Ok(DeliveryMode::PullOnly),
        other => Err(format!(
            "invalid delivery mode {other:?}: expected push, cron, runner, or pull_only"
        )),
    }
}

pub fn parse_presence_state(raw: &str) -> Result<PresenceState, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "listening" | "online" => Ok(PresenceState::Listening),
        "active" | "working" => Ok(PresenceState::Active),
        "awaiting_approval" | "approval" => Ok(PresenceState::AwaitingApproval),
        "pull_only" | "pull" => Ok(PresenceState::PullOnly),
        "offline" => Ok(PresenceState::Offline),
        other => Err(format!(
            "invalid presence state {other:?}: expected listening, active, awaiting_approval, pull_only, or offline"
        )),
    }
}

fn resolve_local_agent(
    store: &SqliteStorage,
    proj: &Project,
    explicit_handle: Option<&str>,
) -> Result<ProjectAgent, String> {
    let active = store
        .list_project_agents(&proj.id, true)
        .map_err(|e| e.to_string())?;

    if let Some(raw) = explicit_handle
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = raw.trim_start_matches('@').to_ascii_lowercase();
        if let Some(a) = active.iter().find(|a| {
            let h = a.handle.to_ascii_lowercase();
            h == needle || h.ends_with(&format!("/{needle}"))
        }) {
            return Ok(a.clone());
        }
        return Err(format!(
            "no active agent matching {raw:?} in project '{}' — run `estado-v2 join` first",
            proj.name
        ));
    }

    if let Some(sess) = load_local_session(&proj.id.0)
        && let Some(a) = active
            .iter()
            .find(|a| a.principal_id.0 == sess.principal_id || a.handle == sess.handle)
    {
        return Ok(a.clone());
    }

    if active.len() == 1 {
        return Ok(active[0].clone());
    }

    Err(format!(
        "no active local agent session for '{}' — run `estado-v2 join --tool <agy|claude|codex>` first (or pass `--as <handle>`)",
        proj.name
    ))
}

// ---------------------------------------------------------------------------
// Remote HTTP helper (stdin `-K -` keeps tokens out of `ps` argv!)
// ---------------------------------------------------------------------------

fn remote_http_json(
    profile: &RemoteProfile,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let tok = profile.token.trim();
    if tok.contains('\r') || tok.contains('\n') || tok.contains('"') {
        return Err("invalid characters in ESTADO_TOKEN".into());
    }
    let url = format!("{}{}", profile.server_url.trim_end_matches('/'), path);
    let mut cfg = format!(
        "header = \"Authorization: Bearer {tok}\"\nheader = \"Content-Type: application/json\"\n"
    );
    if body.is_some() {
        cfg.push_str("header = \"Accept: application/json\"\n");
    }

    let mut args = vec![
        "-sS".to_string(),
        "--max-time".to_string(),
        "15".to_string(),
        "-w".to_string(),
        "\n%{http_code}".to_string(),
        "-X".to_string(),
        method.to_string(),
        "-K".to_string(),
        "-".to_string(),
    ];
    let body_str = body.map(|b| b.to_string());
    if let Some(ref payload) = body_str {
        args.push("--data-raw".to_string());
        args.push(payload.clone());
    }
    args.push(url.clone());

    let mut child = Command::new("curl")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run curl: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(cfg.as_bytes())
            .map_err(|e| format!("write curl auth config: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("HTTP request failed: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "HTTP {method} {url} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let full = String::from_utf8_lossy(&output.stdout);
    let (resp_body, status_str) = full
        .rsplit_once('\n')
        .unwrap_or((full.as_ref(), "0"));
    let status: u16 = status_str.trim().parse().unwrap_or(0);
    let parsed: Value = serde_json::from_str(resp_body).unwrap_or_else(|_| json!({ "raw": resp_body.trim() }));
    if !(200..300).contains(&status) {
        let msg = parsed
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or(resp_body.trim());
        return Err(format!("HTTP {status} from {method} {path}: {msg}"));
    }
    Ok(parsed)
}

// ---------------------------------------------------------------------------
// Public CLI Handlers
// ---------------------------------------------------------------------------

pub struct JoinArgs {
    pub tool: Option<String>,
    pub slug: Option<String>,
    pub role: String,
    pub pool: String,
    pub delivery: Option<String>,
    pub max_concurrent: u32,
    pub json: bool,
}

pub fn cmd_join(
    store: &SqliteStorage,
    proj: &Project,
    owner_actor: &ActorContext,
    owner_handle: &str,
    args: JoinArgs,
) -> Result<(), String> {
    let tool = args
        .tool
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(infer_tool_from_env);
    let role_profile = parse_role_profile(&args.role)?;
    let pool_mode = parse_pool_mode(&args.pool)?;
    let delivery_mode = match args.delivery.as_deref() {
        Some(raw) => parse_delivery_mode(raw)?,
        None => recommended_delivery_for_tool(&tool),
    };

    let active_agents = store
        .list_project_agents(&proj.id, true)
        .map_err(|e| e.to_string())?;
    let slug = match args
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(custom) => custom.to_ascii_lowercase(),
        None => pick_collision_free_slug(&tool, &active_agents),
    };

    let canonical_handle = format_byoa_handle(owner_handle, &slug).map_err(|e| e.to_string())?;
    let principal = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Agent,
            handle: canonical_handle.clone(),
            display_name: canonical_handle.clone(),
            owner_principal_id: Some(owner_actor.actor_principal_id.clone()),
            color: None,
        })
        .map_err(|e| e.to_string())?;

    let agent = store
        .upsert_project_agent(
            owner_actor,
            UpsertProjectAgentInput {
                project_id: proj.id.clone(),
                principal_id: principal.id.clone(),
                owner_principal_id: Some(owner_actor.actor_principal_id.clone()),
                tool: Some(tool.clone()),
                role_profile,
                pool_mode,
                max_concurrent_tasks: args.max_concurrent.max(1),
                min_quota_pct: None,
                capabilities: vec![tool.clone()],
                delivery_mode,
                session_id: None,
                worktree_path: proj.root_path.clone(),
            },
        )
        .map_err(|e| e.to_string())?;

    let initial_presence = if delivery_mode == DeliveryMode::PullOnly {
        PresenceState::PullOnly
    } else {
        PresenceState::Listening
    };
    let tel = store
        .upsert_telemetry(UpsertTelemetryInput {
            principal_id: principal.id.clone(),
            project_id: proj.id.clone(),
            presence_state: initial_presence,
            delivery_mode,
            short_term_pct: None,
            short_term_resets_at_ms: None,
            long_term_pct: None,
            long_term_resets_at_ms: None,
            quota_state: QuotaState::Unknown,
            current_task_id: None,
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
        })
        .map_err(|e| e.to_string())?;

    save_local_session(&LocalAgentSession {
        project_id: proj.id.0.clone(),
        principal_id: principal.id.0.clone(),
        handle: agent.handle.clone(),
        tool: tool.clone(),
        delivery_mode,
    })?;

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "project": proj.name,
                "project_id": proj.id.0,
                "agent": agent,
                "telemetry": tel,
            }))
            .map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Joined '{}' as @{} ({:?}, {:?}, {:?}) — online",
            proj.name, agent.handle, agent.role_profile, agent.pool_mode, agent.delivery_mode
        );
    }
    Ok(())
}

pub fn cmd_leave(
    store: &SqliteStorage,
    proj: &Project,
    owner_actor: &ActorContext,
    handle: Option<&str>,
) -> Result<(), String> {
    let agent = resolve_local_agent(store, proj, handle)?;
    let _ = store.upsert_telemetry(UpsertTelemetryInput {
        principal_id: agent.principal_id.clone(),
        project_id: proj.id.clone(),
        presence_state: PresenceState::Offline,
        delivery_mode: agent.delivery_mode,
        short_term_pct: None,
        short_term_resets_at_ms: None,
        long_term_pct: None,
        long_term_resets_at_ms: None,
        quota_state: QuotaState::Unknown,
        current_task_id: None,
        approval_summary: None,
        approval_since_ms: None,
        approval_source: None,
    });
    store
        .leave_project_agent(owner_actor, &proj.id, &agent.principal_id)
        .map_err(|e| e.to_string())?;
    remove_local_session(&proj.id.0);
    println!("Left '{}' (@{} offline)", proj.name, agent.handle);
    Ok(())
}

pub fn cmd_connect(
    server: String,
    project_id: String,
    token: String,
    delivery: String,
) -> Result<(), String> {
    let delivery_mode = parse_delivery_mode(&delivery)?;
    let profile = RemoteProfile {
        server_url: server.trim().trim_end_matches('/').to_string(),
        project_id: project_id.trim().to_string(),
        token: token.trim().to_string(),
        delivery_mode,
    };
    let presence = if delivery_mode == DeliveryMode::PullOnly {
        "pull_only"
    } else {
        "listening"
    };
    let path = format!("/v1/projects/{}/agents/me/telemetry", profile.project_id);
    let _ = remote_http_json(
        &profile,
        "PUT",
        &path,
        Some(&json!({
            "presence_state": presence,
            "delivery_mode": delivery_mode,
        })),
    )?;
    let saved = save_remote_profile(&profile)?;
    println!(
        "Connected to {} (project {}) — online (saved {})",
        profile.server_url,
        profile.project_id,
        saved.display()
    );
    Ok(())
}

pub struct HeartbeatArgs {
    pub state: String,
    pub short_quota: Option<u8>,
    pub long_quota: Option<u8>,
    pub approval: Option<String>,
    pub remote: bool,
}

pub fn cmd_heartbeat(
    local: Option<(&SqliteStorage, &Project, Option<&str>)>,
    args: HeartbeatArgs,
) -> Result<(), String> {
    let presence = parse_presence_state(&args.state)?;
    let quota_state = QuotaState::derive(args.short_quota, args.long_quota);

    if args.remote || local.is_none() {
        let profile = load_remote_profile().ok_or_else(|| {
            "no local project found and no remote connection configured; run `estado-v2 join` or `estado-v2 connect`".to_string()
        })?;
        let path = format!("/v1/projects/{}/agents/me/telemetry", profile.project_id);
        let payload = json!({
            "presence_state": presence,
            "delivery_mode": profile.delivery_mode,
            "short_term_pct": args.short_quota,
            "long_term_pct": args.long_quota,
            "approval_summary": args.approval,
            "approval_source": args.approval.as_ref().map(|_| "cli"),
        });
        remote_http_json(&profile, "PUT", &path, Some(&payload))?;
        println!("Heartbeat sent ({:?}) -> {}", presence, profile.server_url);
        return Ok(());
    }

    let (store, proj, actor_override) = local.unwrap();
    let agent = resolve_local_agent(store, proj, actor_override)?;
    let now_ms = clock::now_ms();
    store
        .upsert_telemetry(UpsertTelemetryInput {
            principal_id: agent.principal_id.clone(),
            project_id: proj.id.clone(),
            presence_state: presence,
            delivery_mode: agent.delivery_mode,
            short_term_pct: args.short_quota,
            short_term_resets_at_ms: None,
            long_term_pct: args.long_quota,
            long_term_resets_at_ms: None,
            quota_state,
            current_task_id: None,
            approval_summary: args.approval.clone(),
            approval_since_ms: args.approval.as_ref().map(|_| now_ms),
            approval_source: args.approval.as_ref().map(|_| "cli".to_string()),
        })
        .map_err(|e| e.to_string())?;
    println!("Heartbeat recorded for @{} ({:?})", agent.handle, presence);
    Ok(())
}

pub fn cmd_next(
    local: Option<(&SqliteStorage, &Project, Option<&str>)>,
    ttl_secs: i64,
    json_out: bool,
    remote: bool,
) -> Result<(), String> {
    if remote || local.is_none() {
        let profile = load_remote_profile().ok_or_else(|| {
            "no local project found and no remote connection configured; run `estado-v2 join` or `estado-v2 connect`".to_string()
        })?;
        let path = format!("/v1/projects/{}/tasks/next", profile.project_id);
        let resp = remote_http_json(
            &profile,
            "POST",
            &path,
            Some(&json!({ "lease_ttl_secs": ttl_secs })),
        )?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?
            );
        } else if resp.get("claimed").and_then(Value::as_bool) == Some(true) {
            let code = resp.pointer("/task/code").and_then(Value::as_str).unwrap_or("?");
            let title = resp.pointer("/task/title").and_then(Value::as_str).unwrap_or("");
            println!("Claimed #{code}: {title}");
        } else {
            let reason = resp
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("no_eligible_tasks");
            println!("No eligible tasks ({reason})");
        }
        return Ok(());
    }

    let (store, proj, actor_override) = local.unwrap();
    let agent = resolve_local_agent(store, proj, actor_override)?;
    let now_ms = clock::now_ms();
    let all_tasks = store
        .list_tasks(&proj.id, &TaskFilter::default())
        .map_err(|e| e.to_string())?;
    let deps = store.list_dependencies(&proj.id).map_err(|e| e.to_string())?;
    let active_leases = store
        .list_active_leases(&proj.id, now_ms)
        .map_err(|e| e.to_string())?;

    let leased_tasks: HashSet<TaskId> = active_leases.iter().map(|l| l.task_id.clone()).collect();
    let done_tasks: HashSet<TaskId> = all_tasks
        .iter()
        .filter(|t| t.deleted_at_ms.is_none() && t.status == TaskStatus::Done)
        .map(|t| t.id.clone())
        .collect();
    let active_task_ids: HashSet<TaskId> = all_tasks
        .iter()
        .filter(|t| t.deleted_at_ms.is_none())
        .map(|t| t.id.clone())
        .collect();
    let mut unmet_deps: HashSet<TaskId> = HashSet::new();
    for d in &deps {
        if active_task_ids.contains(&d.depends_on_task_id)
            && !done_tasks.contains(&d.depends_on_task_id)
        {
            unmet_deps.insert(d.task_id.clone());
        }
    }

    let telemetry = store
        .list_telemetry(&proj.id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|t| t.principal_id == agent.principal_id);
    let active_lease_count = active_leases
        .iter()
        .filter(|l| l.holder_principal_id == agent.principal_id)
        .count() as u32;

    let task_epics: HashMap<TaskId, EpicId> = all_tasks
        .iter()
        .filter_map(|t| t.epic_id.as_ref().map(|e| (t.id.clone(), e.clone())))
        .collect();
    let task_areas: HashMap<TaskId, Vec<String>> = all_tasks
        .iter()
        .filter(|t| !t.area_tags.is_empty())
        .map(|t| (t.id.clone(), t.area_tags.clone()))
        .collect();
    let holder_epics: HashSet<EpicId> = active_leases
        .iter()
        .filter(|l| l.holder_principal_id == agent.principal_id)
        .filter_map(|l| task_epics.get(&l.task_id).cloned())
        .collect();
    let mut peer_active_area_tags: Vec<String> = Vec::new();
    let mut seen_peer = HashSet::new();
    for l in &active_leases {
        if l.holder_principal_id == agent.principal_id {
            continue;
        }
        if let Some(tags) = task_areas.get(&l.task_id) {
            for tag in tags {
                let norm = tag.trim().to_ascii_lowercase();
                if !norm.is_empty() && seen_peer.insert(norm) {
                    peer_active_area_tags.push(tag.clone());
                }
            }
        }
    }

    let mut eligible: Vec<(Task, i32)> = Vec::new();
    let mut last_reject_reason: Option<&'static str> = None;

    for task in &all_tasks {
        if task.deleted_at_ms.is_some()
            || task.status != TaskStatus::Defined
            || leased_tasks.contains(&task.id)
            || unmet_deps.contains(&task.id)
        {
            continue;
        }
        let cand = DispatchCandidate {
            agent: agent.clone(),
            telemetry: telemetry.clone(),
            active_lease_count,
            same_epic_bonus: task
                .epic_id
                .as_ref()
                .is_some_and(|e| holder_epics.contains(e)),
            peer_active_area_tags: peer_active_area_tags.clone(),
        };
        match is_eligible_for_pull(task, &cand, now_ms) {
            Ok(()) => {
                let mut sc = score_candidate(task, &cand).score;
                // Prefer leaf subtasks over parent containers with open subtasks.
                let has_children = all_tasks
                    .iter()
                    .any(|c| c.deleted_at_ms.is_none() && c.parent_task_id.as_ref() == Some(&task.id));
                if has_children {
                    sc -= 50;
                }
                let _ = compute_area_collision_penalty(&task.area_tags, &peer_active_area_tags);
                eligible.push((task.clone(), sc));
            }
            Err(reason) => last_reject_reason = Some(reason),
        }
    }

    eligible.sort_by(|(ta, sa), (tb, sb)| {
        ta.priority
            .cmp(&tb.priority)
            .then_with(|| sb.cmp(sa))
            .then_with(|| ta.task_num.cmp(&tb.task_num))
            .then_with(|| ta.sub_num.cmp(&tb.sub_num))
    });

    let agent_actor = ActorContext {
        actor_principal_id: agent.principal_id.clone(),
        owner_principal_id: agent.owner_principal_id.clone(),
        credential_id: None,
    };

    for (task, _score) in eligible {
        let outcome = store
            .claim_task(
                &agent_actor,
                ClaimRequest {
                    project_id: proj.id.clone(),
                    task_id: task.id.clone(),
                    lease_ttl_secs: ttl_secs,
                    max_concurrent: Some(agent.max_concurrent_tasks),
                    branch: None,
                    worktree_path: agent.worktree_path.clone(),
                    force: false,
                },
            )
            .map_err(|e| e.to_string())?;
        match outcome {
            ClaimOutcome::Claimed { task, lease } => {
                let _ = store.upsert_telemetry(UpsertTelemetryInput {
                    principal_id: agent.principal_id.clone(),
                    project_id: proj.id.clone(),
                    presence_state: PresenceState::Active,
                    delivery_mode: agent.delivery_mode,
                    short_term_pct: telemetry.as_ref().and_then(|t| t.short_term_pct),
                    short_term_resets_at_ms: None,
                    long_term_pct: telemetry.as_ref().and_then(|t| t.long_term_pct),
                    long_term_resets_at_ms: None,
                    quota_state: telemetry
                        .as_ref()
                        .map(|t| t.quota_state)
                        .unwrap_or(QuotaState::Unknown),
                    current_task_id: Some(task.id.clone()),
                    approval_summary: None,
                    approval_since_ms: None,
                    approval_source: None,
                });
                let capsule = store
                    .get_capsule(CapsuleEntityKind::Task, &task.id.0)
                    .ok()
                    .flatten();
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "claimed": true,
                            "agent": agent.handle,
                            "task": task,
                            "lease": lease,
                            "capsule": capsule,
                        }))
                        .map_err(|e| e.to_string())?
                    );
                } else {
                    println!("Claimed #{} [P{} {}] {}", task.code, task.priority, task.size, task.title);
                    if !task.description.trim().is_empty() {
                        println!("\n{}", task.description.trim());
                    }
                    if let Some(cap) = capsule {
                        if !cap.goal.trim().is_empty() {
                            println!("\nGoal: {}", cap.goal.trim());
                        }
                        if !cap.remaining_steps.is_empty() {
                            println!("Remaining: {}", cap.remaining_steps.join(" | "));
                        }
                    }
                }
                return Ok(());
            }
            ClaimOutcome::ConcurrencyLimit { active, max } => {
                if json_out {
                    println!(
                        "{}",
                        json!({ "claimed": false, "reason": format!("concurrency_limit ({active}/{max})") })
                    );
                } else {
                    println!("No task claimed: concurrency_limit ({active}/{max})");
                }
                return Ok(());
            }
            ClaimOutcome::AlreadyClaimed { .. } | ClaimOutcome::DependenciesUnmet { .. } => {
                continue;
            }
        }
    }

    let reason = last_reject_reason.unwrap_or("no_eligible_tasks");
    if json_out {
        println!("{}", json!({ "claimed": false, "reason": reason }));
    } else {
        println!("No eligible tasks ({reason})");
    }
    Ok(())
}

pub fn cmd_wait(
    local: Option<(&SqliteStorage, &Project, Option<&str>)>,
    timeout_secs: Option<u64>,
    poll_ms: u64,
    once: bool,
    json_out: bool,
    remote: bool,
) -> Result<(), String> {
    let start = Instant::now();
    let poll_interval = Duration::from_millis(poll_ms.clamp(100, 10_000));
    let heartbeat_interval = Duration::from_secs(45);

    if remote || local.is_none() {
        let profile = load_remote_profile().ok_or_else(|| {
            "no local project found and no remote connection configured; run `estado-v2 join` or `estado-v2 connect`".to_string()
        })?;
        let mut last_hb = Instant::now() - heartbeat_interval;
        loop {
            if last_hb.elapsed() >= heartbeat_interval {
                let hb_path = format!("/v1/projects/{}/agents/me/telemetry", profile.project_id);
                let _ = remote_http_json(
                    &profile,
                    "PUT",
                    &hb_path,
                    Some(&json!({
                        "presence_state": "listening",
                        "delivery_mode": profile.delivery_mode,
                    })),
                );
                last_hb = Instant::now();
            }
            let inbox_path = format!("/v1/inbox?project_id={}", profile.project_id);
            let resp = remote_http_json(&profile, "GET", &inbox_path, None)?;
            let total = resp
                .pointer("/counts/total")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if total > 0 {
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?
                    );
                } else {
                    println!("Wakeup: {total} pending inbox item(s) on {}", profile.server_url);
                    for tier in ["blocking", "ready_fyi", "background"] {
                        if let Some(arr) = resp.get(tier).and_then(Value::as_array) {
                            for item in arr {
                                let kind = item.get("kind").and_then(Value::as_str).unwrap_or("event");
                                let id = item.get("id").and_then(Value::as_str).unwrap_or("");
                                println!("  [{tier}] {kind} ({id})");
                            }
                        }
                    }
                }
                return Ok(());
            }
            if once || timeout_secs.is_some_and(|t| start.elapsed().as_secs() >= t) {
                if json_out {
                    println!("{}", json!({ "items": [], "timed_out": !once }));
                } else {
                    println!("No pending inbox items.");
                }
                return Ok(());
            }
            std::thread::sleep(poll_interval);
        }
    }

    let (store, proj, actor_override) = local.unwrap();
    let agent = resolve_local_agent(store, proj, actor_override)?;
    let mut last_hb = Instant::now() - heartbeat_interval;

    loop {
        if last_hb.elapsed() >= heartbeat_interval {
            let _ = store.upsert_telemetry(UpsertTelemetryInput {
                principal_id: agent.principal_id.clone(),
                project_id: proj.id.clone(),
                presence_state: PresenceState::Listening,
                delivery_mode: agent.delivery_mode,
                short_term_pct: None,
                short_term_resets_at_ms: None,
                long_term_pct: None,
                long_term_resets_at_ms: None,
                quota_state: QuotaState::Unknown,
                current_task_id: None,
                approval_summary: None,
                approval_since_ms: None,
                approval_source: None,
            });
            last_hb = Instant::now();
        }

        let items = store
            .list_inbox_items(&agent.principal_id, Some(&proj.id), None, false, 50)
            .map_err(|e| e.to_string())?;
        let undelivered: Vec<_> = items
            .into_iter()
            .filter(|i| i.delivered_at_ms.is_none())
            .collect();

        if !undelivered.is_empty() {
            let ids: Vec<String> = undelivered.iter().map(|i| i.id.clone()).collect();
            let _ = store.mark_inbox_delivered(&ids, clock::now_ms());
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "agent": agent.handle,
                        "project": proj.name,
                        "items": undelivered,
                    }))
                    .map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Wakeup for @{} ({} item{}):",
                    agent.handle,
                    undelivered.len(),
                    if undelivered.len() == 1 { "" } else { "s" }
                );
                for item in &undelivered {
                    println!(
                        "  [{:?}] {} {}",
                        item.tier,
                        item.kind,
                        item.payload
                    );
                }
            }
            return Ok(());
        }

        if once || timeout_secs.is_some_and(|t| start.elapsed().as_secs() >= t) {
            if json_out {
                println!(
                    "{}",
                    json!({ "agent": agent.handle, "items": [], "timed_out": !once })
                );
            } else {
                println!("No pending inbox items for @{}.", agent.handle);
            }
            return Ok(());
        }

        std::thread::sleep(poll_interval);
    }
}
