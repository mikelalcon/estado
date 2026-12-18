//! Unified HTTP/SSE server, project (4-step), and 6-layer multi-agent session isolation
//! plus TTY human step-up authentication (Task 101.4).

use aws_lc_rs::digest::{SHA256, digest};
use estado_client::v2::{ServerConfigStore, ServersConfig, V2Client, V2ClientError, V2ServerEntry};
use estado_core::clock;
use estado_core::domain::Project;
use estado_core::identity::DeliveryMode;
use estado_core::project;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Exit code emitted by `estado wait` when the agent's credential is revoked (`401`/`403` or `event: revoked`).
pub const EXIT_REVOKED: u8 = 41;

/// CLI error carrying an explicit process exit code (defaults to `1`).
#[derive(Clone, Debug)]
pub struct CliError {
    pub code: u8,
    pub message: String,
}

impl CliError {
    pub fn msg(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }

    pub fn with_code(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::msg(message)
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        Self::msg(message)
    }
}

impl From<V2ClientError> for CliError {
    fn from(err: V2ClientError) -> Self {
        Self::msg(err.to_string())
    }
}

pub type CliResult<T> = Result<T, CliError>;

/// Global CLI context options passed into resolution helpers.
#[derive(Clone, Debug, Default)]
pub struct GlobalOpts {
    pub dir: Option<PathBuf>,
    pub actor: Option<String>,
    pub session: Option<String>,
    pub server: Option<String>,
    pub project: Option<String>,
    pub auto_join: bool,
    pub as_human: bool,
}

/// Clean secret-free repo pointer stored in `.estado/project.json` or `.estado/local.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectBindingFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

/// Per-session agent credential file stored at `<session_dir>/<server_hash>/<project_id>/<session_key>.json` (`0600`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentSessionFile {
    pub server_url: String,
    pub project_id: String,
    pub principal_id: String,
    pub handle: String,
    pub tool: String,
    pub delivery_mode: DeliveryMode,
    pub agent_token: String,
    pub credential_id: String,
    pub session_key: String,
    pub created_at_ms: i64,
}

/// Resolved server connection + machine enrollment token (if configured in `servers.json`).
#[derive(Clone, Debug)]
pub struct ResolvedServer {
    pub server_url: String,
    pub enroll_token: Option<String>,
    pub client: V2Client,
    /// Present only in Pre-minted Container Mode (`ESTADO_AGENT_TOKEN` + `ESTADO_URL` + `ESTADO_PROJECT`).
    pub container_agent_token: Option<String>,
}

/// Resolved target project + server connection.
#[derive(Clone, Debug)]
pub struct ResolvedProject {
    pub server: ResolvedServer,
    pub project_id: String,
    pub slug: String,
    pub name: String,
}

/// Active bearer token & optional saved session context for a command invocation.
#[derive(Clone, Debug)]
pub struct ActiveAuth {
    pub token: String,
    pub session: Option<AgentSessionFile>,
    pub session_path: Option<PathBuf>,
}

// ---------------------------------------------------------------------------
// Utility Helpers
// ---------------------------------------------------------------------------

pub fn sha256_hex_prefix(input: &str, hex_chars: usize) -> String {
    let d = digest(&SHA256, input.as_bytes());
    let full: String = d.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    full[..full.len().min(hex_chars)].to_string()
}

pub fn url_encode_query(input: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

pub fn new_idempotency_key() -> String {
    ulid::Ulid::new().to_string()
}

pub fn hostname_hint() -> String {
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.trim().is_empty()
    {
        return h.trim().to_string();
    }
    if let Ok(out) = Command::new("hostname")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    "estado-cli".to_string()
}

pub fn infer_tool_from_env() -> String {
    if std::env::var_os("CLAUDECODE").is_some()
        || std::env::var_os("CLAUDE_CODE").is_some()
        || std::env::var_os("CLAUDE_SESSION_ID").is_some()
        || std::env::var_os("CLAUDE_CODE_SESSION_ID").is_some()
    {
        return "claude".into();
    }
    if std::env::var_os("CODEX_CI").is_some()
        || std::env::var_os("CODEX_SANDBOX").is_some()
        || std::env::var_os("CODEX_THREAD_ID").is_some()
    {
        return "codex".into();
    }
    if std::env::var_os("ANTIGRAVITY_CLI").is_some()
        || std::env::var_os("AGY_SESSION").is_some()
        || std::env::var_os("AGY_SESSION_ID").is_some()
        || std::env::var_os("ANTIGRAVITY_CONVERSATION_ID").is_some()
    {
        return "agy".into();
    }
    "agent".into()
}

pub fn recommended_delivery_for_tool(tool: &str) -> DeliveryMode {
    match tool.trim().to_ascii_lowercase().as_str() {
        "codex" => DeliveryMode::Runner,
        _ => DeliveryMode::Push,
    }
}

/// True when running inside a recognized AI coding-agent environment.
pub fn is_agent_env() -> bool {
    const VARS: &[&str] = &[
        "CLAUDECODE",
        "CLAUDE_CODE",
        "CLAUDE_SESSION_ID",
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_CI",
        "CODEX_SANDBOX",
        "CODEX_THREAD_ID",
        "ANTIGRAVITY_CLI",
        "AGY_SESSION",
        "AGY_SESSION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
        "ESTADO_AGENT",
        "ESTADO_SESSION",
    ];
    VARS.iter()
        .any(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()))
}

/// Normalize git remote URLs (`git@github.com:org/repo.git` and `https://github.com/org/repo.git`)
/// into a canonical comparable string `github.com/org/repo`.
pub fn normalize_git_remote(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    for prefix in ["https://", "http://", "ssh://", "git://"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    if let Some((_, after_at)) = s.split_once('@') {
        s = after_at.to_string();
    }
    // Convert SCP-style `host:org/repo` -> `host/org/repo` (but preserve port if numeric)
    if let Some((before_colon, after_colon)) = s.split_once(':')
        && !before_colon.contains('/')
        && !after_colon
            .split('/')
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        s = format!("{before_colon}/{after_colon}");
    }
    s = s.trim_end_matches('/').to_string();
    if let Some(stripped) = s.strip_suffix(".git") {
        s = stripped.to_string();
    }
    s
}

/// Best-effort browser opener for interactive TTY login / human step-up.
pub fn try_open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let cmd = ("open", vec![url]);
    #[cfg(target_os = "linux")]
    let cmd = ("xdg-open", vec![url]);
    #[cfg(target_os = "windows")]
    let cmd = ("cmd", vec!["/C", "start", "", url]);
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let cmd: (&str, Vec<&str>) = ("", vec![]);

    if !cmd.0.is_empty() {
        let _ = Command::new(cmd.0)
            .args(&cmd.1)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub fn cwd_or_dir(dir: Option<&Path>) -> CliResult<PathBuf> {
    match dir {
        Some(p) => Ok(p.to_path_buf()),
        None => std::env::current_dir().map_err(|e| CliError::msg(e.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Pre-minted Container Mode & Server Resolution
// ---------------------------------------------------------------------------

struct ContainerEnv {
    server_url: String,
    project_id: String,
    agent_token: String,
    tls_fingerprint: Option<String>,
    allow_insecure_http: bool,
}

fn load_container_env() -> Option<ContainerEnv> {
    let token = std::env::var("ESTADO_AGENT_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let server_url = std::env::var("ESTADO_URL")
        .or_else(|_| std::env::var("ESTADO_SERVER"))
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())?;
    let project_id = std::env::var("ESTADO_PROJECT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let tls_fingerprint = std::env::var("ESTADO_TLS_FINGERPRINT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let allow_insecure_http = std::env::var("ESTADO_ALLOW_INSECURE_HTTP")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    Some(ContainerEnv {
        server_url,
        project_id,
        agent_token: token,
        tls_fingerprint,
        allow_insecure_http,
    })
}

pub fn server_store() -> CliResult<ServerConfigStore> {
    ServerConfigStore::default_location().map_err(CliError::msg)
}

fn entry_to_resolved_server(entry: &V2ServerEntry) -> CliResult<ResolvedServer> {
    let client = V2Client::from_entry(entry)?;
    Ok(ResolvedServer {
        server_url: client.canonical_url(),
        enroll_token: Some(entry.enroll_token.clone()),
        client,
        container_agent_token: None,
    })
}

/// Load all configured servers from `~/.estado/v2/servers.json` (plus optional container env),
/// returning `(entry, resolved_server, is_default)` tuples for multi-server clients like `estado tui`.
pub fn list_configured_servers() -> CliResult<Vec<(V2ServerEntry, ResolvedServer, bool)>> {
    let cfg: ServersConfig = server_store()?.load()?;
    let default_name = cfg.default_server.clone();
    let mut out = Vec::new();
    for (_alias, entry) in cfg.servers {
        if let Ok(resolved) = entry_to_resolved_server(&entry) {
            let is_default = default_name
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(&entry.name));
            out.push((entry, resolved, is_default));
        }
    }
    if out.is_empty()
        && let Some(c) = load_container_env()
    {
        let client = V2Client::new(
            &c.server_url,
            c.tls_fingerprint.as_deref(),
            c.allow_insecure_http,
        )?;
        let entry = V2ServerEntry {
            name: "container".into(),
            server_url: client.canonical_url(),
            enroll_token: String::new(),
            credential_id: String::new(),
            owner_handle: "agent".into(),
            tls_fingerprint: c.tls_fingerprint,
            allow_insecure_http: c.allow_insecure_http,
        };
        let resolved = ResolvedServer {
            server_url: client.canonical_url(),
            enroll_token: None,
            client,
            container_agent_token: Some(c.agent_token),
        };
        out.push((entry, resolved, true));
    }
    Ok(out)
}

/// Best-effort local directory binding detection (`(server_url, project_id, slug)`) without
/// failing when run outside any Estado project folder (used by `estado tui`).
pub fn detect_local_project_binding(
    dir: Option<&Path>,
) -> Option<(Option<String>, String, Option<String>)> {
    let cwd = cwd_or_dir(dir).ok()?;
    if let Some((_, b)) = find_binding_upwards(&cwd, "local.json")
        .or_else(|| find_binding_upwards(&cwd, "project.json"))
    {
        return Some((b.server_url, b.project_id, b.slug));
    }
    None
}

/// Resolve server from `--server` / `ESTADO_SERVER` / `ESTADO_URL` / binding URL / default server.
pub fn resolve_server(
    opts: &GlobalOpts,
    binding_server_url: Option<&str>,
) -> CliResult<ResolvedServer> {
    if let Some(c) = load_container_env()
        && opts.server.is_none()
    {
        let client = V2Client::new(
            &c.server_url,
            c.tls_fingerprint.as_deref(),
            c.allow_insecure_http,
        )?;
        tracing::debug!(
            source = "container_env",
            server_url = %client.canonical_url(),
            "resolved server"
        );
        return Ok(ResolvedServer {
            server_url: client.canonical_url(),
            enroll_token: None,
            client,
            container_agent_token: Some(c.agent_token),
        });
    }

    let cfg: ServersConfig = server_store()?.load()?;
    let explicit_env = std::env::var("ESTADO_SERVER")
        .or_else(|_| std::env::var("ESTADO_URL"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let spec = opts
        .server
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(explicit_env.as_deref())
        .or(binding_server_url);

    if let Some(wanted) = spec {
        if let Some(entry) = cfg.get_by_alias_or_url(wanted) {
            tracing::debug!(
                source = "explicit_or_binding",
                alias = %entry.name,
                server_url = %entry.server_url,
                "resolved server"
            );
            return entry_to_resolved_server(entry);
        }
        tracing::warn!(spec = wanted, "requested server not found in servers.json");
        return Err(CliError::msg(format!(
            "server {wanted:?} is not configured in ~/.estado/v2/servers.json — run `estado login {wanted}` first"
        )));
    }

    let entry = cfg.default_entry().ok_or_else(|| {
        tracing::warn!("no default server configured in servers.json");
        CliError::msg(
            "not logged in to any Estado v2 server — run `estado login` (local) or `estado login https://...` (remote)",
        )
    })?;
    tracing::debug!(
        source = "default",
        alias = %entry.name,
        server_url = %entry.server_url,
        "resolved server"
    );
    entry_to_resolved_server(entry)
}

// ---------------------------------------------------------------------------
// 4-Step Unified Project Resolution
// ---------------------------------------------------------------------------

fn find_binding_upwards(start: &Path, filename: &str) -> Option<(PathBuf, ProjectBindingFile)> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        let candidate = dir.join(".estado").join(filename);
        if candidate.is_file()
            && let Ok(raw) = fs::read_to_string(&candidate)
            && let Ok(binding) = serde_json::from_str::<ProjectBindingFile>(&raw)
            && !binding.project_id.trim().is_empty()
        {
            return Some((dir.to_path_buf(), binding));
        }
        cur = dir.parent();
    }
    None
}

#[derive(Deserialize)]
struct ProjectSummaryWire {
    #[serde(flatten)]
    project: Project,
}

fn fetch_projects(server: &ResolvedServer, token: &str) -> CliResult<Vec<Project>> {
    let (_, val) = server
        .client
        .request_json("GET", "/v1/projects", Some(token), None, None)?;
    let list: Vec<ProjectSummaryWire> = serde_json::from_value(val)
        .map_err(|e| CliError::msg(format!("parse /v1/projects response: {e}")))?;
    Ok(list.into_iter().map(|w| w.project).collect())
}

fn match_project_by_git_or_path(cwd: &Path, projects: &[Project]) -> Option<Project> {
    let canon = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let main_wt = project::main_worktree_path(&canon);

    // 1. Canonical git origin remote match (works seamlessly across laptops & clones!).
    if let Some(local_remote) =
        estado_core::git::origin_url(&main_wt).or_else(|| estado_core::git::origin_url(&canon))
    {
        let norm_local = normalize_git_remote(&local_remote);
        if !norm_local.is_empty()
            && let Some(p) = projects.iter().find(|p| {
                p.git_remote
                    .as_deref()
                    .is_some_and(|r| normalize_git_remote(r) == norm_local)
            })
        {
            return Some(p.clone());
        }
    }

    // 2. Canonical root_path / main git worktree longest-prefix match.
    let mut best: Option<(usize, &Project)> = None;
    for proj in projects {
        let Some(ref rp) = proj.root_path else {
            continue;
        };
        let rp_path = Path::new(rp);
        let rp_canon = fs::canonicalize(rp_path).unwrap_or_else(|_| rp_path.to_path_buf());
        if canon.starts_with(&rp_canon) || main_wt.starts_with(&rp_canon) {
            let score = rp_canon.as_os_str().len();
            if best.as_ref().is_none_or(|(best_len, _)| score > *best_len) {
                best = Some((score, proj));
            }
        }
    }
    best.map(|(_, p)| p.clone())
}

/// Resolve the target Estado v2 project using the unified 4-step pipeline:
/// 1. Explicit `--project` / `ESTADO_PROJECT` (or container env)
/// 2. `.estado/local.json` (git-ignored developer override)
/// 3. `.estado/project.json` (walk up parent dirs)
/// 4. Zero-file auto-discovery via `GET /v1/projects` matching canonical `git_remote` or `root_path`.
pub fn resolve_project(opts: &GlobalOpts) -> CliResult<ResolvedProject> {
    // Pre-minted container mode shortcut.
    if let Some(c) = load_container_env()
        && opts.server.is_none()
        && opts.project.is_none()
    {
        let server = resolve_server(opts, None)?;
        let (slug, name) = match server.client.request_json(
            "GET",
            &format!("/v1/projects/{}", c.project_id),
            Some(&c.agent_token),
            None,
            None,
        ) {
            Ok((_, val)) => {
                let slug = val["slug"].as_str().unwrap_or(&c.project_id).to_string();
                let name = val["name"].as_str().unwrap_or(&c.project_id).to_string();
                (slug, name)
            }
            Err(_) => (c.project_id.clone(), c.project_id.clone()),
        };
        tracing::debug!(
            source = "container_env",
            project_id = %c.project_id,
            slug = %slug,
            "resolved project"
        );
        return Ok(ResolvedProject {
            server,
            project_id: c.project_id,
            slug,
            name,
        });
    }

    let cwd = cwd_or_dir(opts.dir.as_deref())?;

    // Step 1: Explicit `--project` or `ESTADO_PROJECT`.
    let env_proj = std::env::var("ESTADO_PROJECT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(explicit) = opts
        .project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(env_proj.as_deref())
    {
        let server = resolve_server(opts, None)?;
        if let Some(tok) = server
            .enroll_token
            .as_deref()
            .or(server.container_agent_token.as_deref())
            && let Ok(projects) = fetch_projects(&server, tok)
            && let Some(p) = projects
                .into_iter()
                .find(|p| p.id.0 == explicit || p.slug.eq_ignore_ascii_case(explicit))
        {
            tracing::debug!(
                source = "explicit",
                project_id = %p.id.0,
                slug = %p.slug,
                "resolved project"
            );
            return Ok(ResolvedProject {
                server,
                project_id: p.id.0,
                slug: p.slug,
                name: p.name,
            });
        }
        tracing::debug!(
            source = "explicit_raw",
            project_id = explicit,
            "resolved project"
        );
        return Ok(ResolvedProject {
            server,
            project_id: explicit.to_string(),
            slug: explicit.to_string(),
            name: explicit.to_string(),
        });
    }

    // Step 2: `.estado/local.json` override, then Step 3: `.estado/project.json`.
    let binding = find_binding_upwards(&cwd, "local.json")
        .map(|(p, b)| ("local.json", p, b))
        .or_else(|| {
            find_binding_upwards(&cwd, "project.json").map(|(p, b)| ("project.json", p, b))
        });
    if let Some((source, _, b)) = binding {
        let server = resolve_server(opts, b.server_url.as_deref())?;
        let (slug, name) = if let Some(tok) = server
            .enroll_token
            .as_deref()
            .or(server.container_agent_token.as_deref())
        {
            match server.client.request_json(
                "GET",
                &format!("/v1/projects/{}", b.project_id),
                Some(tok),
                None,
                None,
            ) {
                Ok((_, val)) => (
                    val["slug"]
                        .as_str()
                        .map(String::from)
                        .or_else(|| b.slug.clone())
                        .unwrap_or_else(|| b.project_id.clone()),
                    val["name"]
                        .as_str()
                        .map(String::from)
                        .or_else(|| b.slug.clone())
                        .unwrap_or_else(|| b.project_id.clone()),
                ),
                Err(_) => (
                    b.slug.clone().unwrap_or_else(|| b.project_id.clone()),
                    b.slug.clone().unwrap_or_else(|| b.project_id.clone()),
                ),
            }
        } else {
            (
                b.slug.clone().unwrap_or_else(|| b.project_id.clone()),
                b.slug.clone().unwrap_or_else(|| b.project_id.clone()),
            )
        };
        tracing::debug!(
            source,
            project_id = %b.project_id,
            slug = %slug,
            "resolved project"
        );
        return Ok(ResolvedProject {
            server,
            project_id: b.project_id,
            slug,
            name,
        });
    }

    // Step 4: Zero-file auto-discovery via `GET /v1/projects` using `est_e_`.
    let server = resolve_server(opts, None)?;
    let tok = server
        .enroll_token
        .as_deref()
        .or(server.container_agent_token.as_deref())
        .ok_or_else(|| {
            tracing::warn!("project auto-discovery unavailable: no enrollment token");
            CliError::msg(
                "no project binding found and no enrollment token available for auto-discovery",
            )
        })?;
    let projects = fetch_projects(&server, tok)?;
    if let Some(proj) = match_project_by_git_or_path(&cwd, &projects) {
        tracing::debug!(
            source = "auto_discovery",
            project_id = %proj.id.0,
            slug = %proj.slug,
            "resolved project"
        );
        return Ok(ResolvedProject {
            server,
            project_id: proj.id.0,
            slug: proj.slug,
            name: proj.name,
        });
    }

    tracing::warn!(
        cwd = %cwd.display(),
        server_url = %server.server_url,
        "failed to resolve project"
    );
    Err(CliError::msg(format!(
        "no Estado v2 project matched '{}' on {} — run `estado attach` or pass `--project <id|slug>`",
        cwd.display(),
        server.server_url
    )))
}

// ---------------------------------------------------------------------------
// 6-Layer Multi-Agent Session Isolation
// ---------------------------------------------------------------------------

fn sanitize_session_key(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('@');
    let mut out = String::with_capacity(trimmed.len().min(48));
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    let clean = out.trim_matches(['_', '.']).to_string();
    if clean.is_empty() || clean.len() > 64 {
        format!("s-{}", sha256_hex_prefix(trimmed, 16))
    } else {
        clean
    }
}

fn current_uid_suffix() -> String {
    #[cfg(unix)]
    {
        if let Ok(u) = std::env::var("UID")
            && !u.trim().is_empty()
        {
            return u.trim().to_string();
        }
        if let Ok(out) = Command::new("id")
            .arg("-u")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    "user".to_string()
}

fn fallback_tmp_session_root() -> PathBuf {
    std::env::temp_dir().join(format!("estado-sessions-{}", current_uid_suffix()))
}

fn primary_session_root() -> PathBuf {
    if let Ok(override_dir) = std::env::var("ESTADO_SESSION_DIR")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir.trim());
    }
    if let Ok(v2_home) = ServerConfigStore::default_v2_home() {
        return v2_home.join("sessions");
    }
    fallback_tmp_session_root()
}

fn project_session_dirs(server_url: &str, project_id: &str) -> Vec<PathBuf> {
    let sh = sha256_hex_prefix(server_url.trim_end_matches('/'), 16);
    let primary = primary_session_root().join(&sh).join(project_id);
    let fallback = fallback_tmp_session_root().join(&sh).join(project_id);
    if primary == fallback {
        vec![primary]
    } else {
        vec![primary, fallback]
    }
}

#[derive(Clone, Debug)]
struct SessionKeyChoice {
    key: String,
    is_explicit: bool,
    explicit_handle: Option<String>,
}

/// Layer 5: deterministic process ancestry fingerprint on Unix (`ps -o ppid=,lstart=,comm=`).
fn process_ancestry_fingerprint() -> Option<String> {
    #[cfg(unix)]
    {
        let mut pid = std::process::id();
        let mut chain = Vec::new();
        for depth in 0..8 {
            let out = Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "ppid=,lstart=,comm="])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !out.status.success() {
                break;
            }
            let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if line.is_empty() {
                break;
            }
            let mut parts = line.split_whitespace();
            let ppid: u32 = parts.next()?.parse().ok()?;
            let rest: Vec<&str> = parts.collect();
            if depth > 0 {
                // Record ancestor (pid + lstart + comm) so sibling CLI invocations from the
                // same shell/agent host share the exact same fingerprint.
                let comm = rest.last().copied().unwrap_or("");
                let lstart = if rest.len() > 1 {
                    rest[..rest.len() - 1].join(" ")
                } else {
                    String::new()
                };
                chain.push(format!("{pid}:{lstart}:{comm}"));
                let base_comm = Path::new(comm)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(comm)
                    .trim_start_matches('-');
                if matches!(
                    base_comm,
                    "claude"
                        | "codex"
                        | "agy"
                        | "node"
                        | "zsh"
                        | "bash"
                        | "fish"
                        | "sh"
                        | "tmux"
                        | "screen"
                        | "sshd"
                ) {
                    break;
                }
            }
            if ppid <= 1 || ppid == pid {
                break;
            }
            pid = ppid;
        }
        if !chain.is_empty() {
            return Some(format!("proc-{}", sha256_hex_prefix(&chain.join("|"), 12)));
        }
    }
    None
}

/// Resolve deterministic session key across layers 1..=5.
fn compute_session_key(opts: &GlobalOpts) -> SessionKeyChoice {
    // Layer 1: `--as <handle|slug>` or `--session <key>`
    if let Some(raw) = opts
        .session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return SessionKeyChoice {
            key: sanitize_session_key(raw),
            is_explicit: true,
            explicit_handle: None,
        };
    }
    if let Some(raw) = opts
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return SessionKeyChoice {
            key: sanitize_session_key(raw),
            is_explicit: true,
            explicit_handle: Some(raw.trim_start_matches('@').to_ascii_lowercase()),
        };
    }

    // Layer 2: `ESTADO_SESSION` or `ESTADO_AGENT`
    for var in ["ESTADO_SESSION", "ESTADO_AGENT"] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            let explicit_handle = if var == "ESTADO_AGENT" {
                Some(val.trim().trim_start_matches('@').to_ascii_lowercase())
            } else {
                None
            };
            return SessionKeyChoice {
                key: sanitize_session_key(&val),
                is_explicit: true,
                explicit_handle,
            };
        }
    }

    // Layer 3: Agent runtime session IDs
    for var in [
        "CLAUDE_SESSION_ID",
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_THREAD_ID",
        "AGY_SESSION_ID",
        "AGY_SESSION",
        "ANTIGRAVITY_CONVERSATION_ID",
    ] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            return SessionKeyChoice {
                key: format!("rt-{}", sha256_hex_prefix(&format!("{var}={val}"), 16)),
                is_explicit: false,
                explicit_handle: None,
            };
        }
    }

    // Layer 4: Terminal / multiplexer pane IDs
    for var in [
        "TMUX_PANE",
        "WEZTERM_PANE",
        "KITTY_WINDOW_ID",
        "TERM_SESSION_ID",
        "ITERM_SESSION_ID",
        "REX_PANE_ID",
        "VSCODE_IPC_HOOK_CLI",
    ] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            return SessionKeyChoice {
                key: format!("pane-{}", sha256_hex_prefix(&format!("{var}={val}"), 16)),
                is_explicit: false,
                explicit_handle: None,
            };
        }
    }

    // Layer 5: Process ancestry fingerprint
    if let Some(fp) = process_ancestry_fingerprint() {
        return SessionKeyChoice {
            key: fp,
            is_explicit: false,
            explicit_handle: None,
        };
    }

    SessionKeyChoice {
        key: "default".into(),
        is_explicit: false,
        explicit_handle: None,
    }
}

pub fn list_project_sessions(
    server_url: &str,
    project_id: &str,
) -> Vec<(PathBuf, AgentSessionFile)> {
    let mut out = Vec::new();
    let mut seen_keys = std::collections::HashSet::new();
    for dir in project_session_dirs(server_url, project_id) {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&path)
                && let Ok(sess) = serde_json::from_str::<AgentSessionFile>(&raw)
                && seen_keys.insert(sess.session_key.clone())
            {
                out.push((path, sess));
            }
        }
    }
    out.sort_by(|a, b| a.1.handle.cmp(&b.1.handle));
    out
}

fn load_session_by_key(
    server_url: &str,
    project_id: &str,
    key: &str,
) -> Option<(PathBuf, AgentSessionFile)> {
    for dir in project_session_dirs(server_url, project_id) {
        let path = dir.join(format!("{key}.json"));
        if path.is_file()
            && let Ok(raw) = fs::read_to_string(&path)
            && let Ok(sess) = serde_json::from_str::<AgentSessionFile>(&raw)
        {
            return Some((path, sess));
        }
    }
    None
}

/// Atomically save an [`AgentSessionFile`] with `0600` permissions (falling back to `$TMPDIR`
/// if `$HOME` is read-only inside a sandbox).
pub fn save_agent_session(sess: &AgentSessionFile) -> CliResult<PathBuf> {
    let dirs = project_session_dirs(&sess.server_url, &sess.project_id);
    let mut last_err = None;
    for dir in dirs {
        match write_session_atomic(&dir, sess) {
            Ok(path) => return Ok(path),
            Err(e) => last_err = Some(e),
        }
    }
    Err(CliError::msg(format!(
        "failed to save agent session: {}",
        last_err.unwrap_or_else(|| "unknown I/O error".into())
    )))
}

fn write_session_atomic(dir: &Path, sess: &AgentSessionFile) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".sess.{}.{seq}.tmp", std::process::id()));
    let final_path = dir.join(format!("{}.json", sess.session_key));
    let json = serde_json::to_string_pretty(sess).map_err(|e| e.to_string())?;

    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|e| format!("{}: {e}", tmp_path.display()))?
    };
    #[cfg(not(unix))]
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| format!("{}: {e}", tmp_path.display()))?;

    if let Err(e) = f
        .write_all(json.as_bytes())
        .and_then(|_| f.write_all(b"\n"))
        .and_then(|_| f.sync_all())
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("write {}: {e}", tmp_path.display()));
    }
    drop(f);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("rename -> {}: {e}", final_path.display())
    })?;
    Ok(final_path)
}

pub fn remove_session_file(path: &Path) {
    let _ = fs::remove_file(path);
}

pub fn remove_all_sessions_for_server(server_url: &str) {
    let sh = sha256_hex_prefix(server_url.trim_end_matches('/'), 16);
    for root in [primary_session_root(), fallback_tmp_session_root()] {
        let _ = fs::remove_dir_all(root.join(&sh));
    }
}

/// Resolve an existing agent session across all 6 layers (returning `Ok(None)` when none exists).
/// Layer 6 fails fast if >1 active sessions exist for this project and no deterministic key matched.
pub fn find_agent_session(
    resolved: &ResolvedProject,
    opts: &GlobalOpts,
    handle_override: Option<&str>,
) -> CliResult<Option<(PathBuf, AgentSessionFile)>> {
    let mut effective_opts = opts.clone();
    if let Some(h) = handle_override.map(str::trim).filter(|s| !s.is_empty()) {
        effective_opts.actor = Some(h.to_string());
    }
    let choice = compute_session_key(&effective_opts);

    // Exact key match in layers 1..=5.
    if let Some(found) = load_session_by_key(
        &resolved.server.server_url,
        &resolved.project_id,
        &choice.key,
    ) {
        tracing::debug!(
            project_id = %resolved.project_id,
            session_key = %choice.key,
            handle = %found.1.handle,
            layer = "exact_key",
            "resolved agent session"
        );
        return Ok(Some(found));
    }

    let all = list_project_sessions(&resolved.server.server_url, &resolved.project_id);

    // If an explicit handle/slug was given via `--as`, `ESTADO_AGENT`, or `leave <handle>`,
    // match against `session.handle` or `/<slug>`.
    if let Some(ref needle) = choice.explicit_handle {
        if let Some(found) = all.into_iter().find(|(_, s)| {
            let h = s.handle.to_ascii_lowercase();
            h == *needle || h.ends_with(&format!("/{needle}"))
        }) {
            tracing::debug!(
                project_id = %resolved.project_id,
                handle = %found.1.handle,
                layer = "explicit_handle",
                "resolved agent session"
            );
            return Ok(Some(found));
        }
        return Ok(None);
    }

    if choice.is_explicit {
        return Ok(None);
    }

    // Layer 6: Single-session fallback (never silently clobber when >1 exist!).
    match all.len() {
        0 => Ok(None),
        1 => {
            let found = all.into_iter().next();
            if let Some((_, ref s)) = found {
                tracing::debug!(
                    project_id = %resolved.project_id,
                    handle = %s.handle,
                    session_key = %s.session_key,
                    layer = "single_session_fallback",
                    "resolved agent session"
                );
            }
            Ok(found)
        }
        n => {
            tracing::warn!(
                project_id = %resolved.project_id,
                session_count = n,
                "ambiguous agent sessions without deterministic session key"
            );
            let handles: Vec<String> = all
                .iter()
                .map(|(_, s)| format!("@{} (session={})", s.handle, s.session_key))
                .collect();
            Err(CliError::msg(format!(
                "multiple ({n}) active agent sessions exist for '{}' — pass `--as <handle>` or set `ESTADO_SESSION` to select one:\n  {}",
                resolved.name,
                handles.join("\n  ")
            )))
        }
    }
}

/// Deterministic session key to use when creating a new agent session via `join` or auto-join.
pub fn session_key_for_join(opts: &GlobalOpts, explicit_slug: Option<&str>) -> String {
    let choice = compute_session_key(opts);
    if choice.is_explicit {
        return choice.key;
    }
    if let Some(slug) = explicit_slug.map(str::trim).filter(|s| !s.is_empty()) {
        // Keep layer 3/4/5 key if one was detected so subsequent commands in the same
        // terminal/runtime automatically find this session without needing `--as`.
        if choice.key != "default" {
            return choice.key;
        }
        return sanitize_session_key(slug);
    }
    choice.key
}

// ---------------------------------------------------------------------------
// Enrollment (`POST /agents/join`) & Transparent Auto-Join
// ---------------------------------------------------------------------------

pub struct EnrollParams {
    pub tool: Option<String>,
    pub slug: Option<String>,
    pub role: String,
    pub pool: String,
    pub delivery: Option<String>,
    pub max_concurrent: u32,
}

pub fn enroll_agent_session(
    resolved: &ResolvedProject,
    opts: &GlobalOpts,
    params: EnrollParams,
) -> CliResult<(PathBuf, AgentSessionFile, Value)> {
    let enroll_token = resolved.server.enroll_token.as_deref().ok_or_else(|| {
        CliError::msg("no machine enrollment token (`est_e_`) available — run `estado login` first")
    })?;

    let tool = params
        .tool
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(infer_tool_from_env);
    let delivery_mode = match params.delivery.as_deref() {
        Some(raw) => parse_delivery_mode(raw)?,
        None => recommended_delivery_for_tool(&tool),
    };
    let session_key = session_key_for_join(opts, params.slug.as_deref());
    let cwd = cwd_or_dir(opts.dir.as_deref()).ok();
    let worktree_path = cwd
        .as_deref()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
        .map(|p| p.display().to_string());

    let role_lower = params.role.trim().to_ascii_lowercase();
    let mut payload = json!({
        "tool": tool,
        "role_profile": role_lower,
        "claim_coordinator": role_lower == "coordinator",
        "pool_mode": normalize_pool_mode_str(&params.pool)?,
        "max_concurrent_tasks": params.max_concurrent.max(1),
        "capabilities": [tool],
        "delivery_mode": delivery_mode,
        "session_id": session_key,
        "worktree_path": worktree_path,
    });
    if let Some(slug) = params
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        payload["slug"] = json!(slug.to_ascii_lowercase());
    }

    let path = format!("/v1/projects/{}/agents/join", resolved.project_id);
    let (_, resp) = resolved.server.client.request_json(
        "POST",
        &path,
        Some(enroll_token),
        Some(&payload),
        Some(&new_idempotency_key()),
    )?;

    let agent_token = resp["token"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /agents/join response missing token"))?
        .to_string();
    let principal_id = resp
        .pointer("/principal/id")
        .and_then(Value::as_str)
        .or_else(|| resp.pointer("/agent/principal_id").and_then(Value::as_str))
        .ok_or_else(|| CliError::msg("server /agents/join response missing principal_id"))?
        .to_string();
    let handle = resp
        .pointer("/agent/handle")
        .and_then(Value::as_str)
        .or_else(|| resp.pointer("/principal/handle").and_then(Value::as_str))
        .ok_or_else(|| CliError::msg("server /agents/join response missing agent handle"))?
        .to_string();
    let credential_id = resp
        .pointer("/credential/id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let sess = AgentSessionFile {
        server_url: resolved.server.server_url.clone(),
        project_id: resolved.project_id.clone(),
        principal_id,
        handle,
        tool,
        delivery_mode,
        agent_token,
        credential_id,
        session_key,
        created_at_ms: clock::now_ms(),
    };
    let saved_path = save_agent_session(&sess)?;
    Ok((saved_path, sess, resp))
}

pub fn parse_delivery_mode(raw: &str) -> CliResult<DeliveryMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "push" => Ok(DeliveryMode::Push),
        "cron" => Ok(DeliveryMode::Cron),
        "runner" => Ok(DeliveryMode::Runner),
        "pull_only" | "pull" => Ok(DeliveryMode::PullOnly),
        other => Err(CliError::msg(format!(
            "invalid delivery mode {other:?}: expected push, cron, runner, or pull_only"
        ))),
    }
}

pub fn normalize_pool_mode_str(raw: &str) -> CliResult<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "owner_pool" | "owner" => Ok("owner_pool"),
        "shared_pool" | "shared" => Ok("shared_pool"),
        "manual" => Ok("manual"),
        other => Err(CliError::msg(format!(
            "invalid pool mode {other:?}: expected owner_pool, shared_pool, or manual"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Token Acquisition for Read / Work / Human Step-Up
// ---------------------------------------------------------------------------

/// Acquire a bearer token for read-only verbs (`status`, `search`, `resume`, `insights list`):
/// prefers active `est_a_` session (or container token), otherwise falls back to `est_e_`
/// (`ReadProject`) without spawning a ghost agent!
pub fn acquire_read_auth(resolved: &ResolvedProject, opts: &GlobalOpts) -> CliResult<ActiveAuth> {
    if let Some(ref tok) = resolved.server.container_agent_token {
        tracing::debug!(
            project_id = %resolved.project_id,
            auth_tier = "agent_session",
            source = "container_env",
            "selected read auth"
        );
        return Ok(ActiveAuth {
            token: tok.clone(),
            session: None,
            session_path: None,
        });
    }
    if let Ok(Some((path, sess))) = find_agent_session(resolved, opts, None) {
        tracing::debug!(
            project_id = %resolved.project_id,
            auth_tier = "agent_session",
            handle = %sess.handle,
            "selected read auth"
        );
        return Ok(ActiveAuth {
            token: sess.agent_token.clone(),
            session: Some(sess),
            session_path: Some(path),
        });
    }
    if let Some(ref tok) = resolved.server.enroll_token {
        tracing::debug!(
            project_id = %resolved.project_id,
            auth_tier = "spawner",
            "selected read auth (fallback to spawner)"
        );
        return Ok(ActiveAuth {
            token: tok.clone(),
            session: None,
            session_path: None,
        });
    }
    tracing::warn!(
        project_id = %resolved.project_id,
        "failed to acquire read auth: no credentials available"
    );
    Err(CliError::msg(
        "no credentials available — run `estado login` first",
    ))
}

/// Acquire a bearer token for agent/work mutations (`add`, `start`, `progress`, `stall`, `done`,
/// `checkpoint`, `ask`, `decide`, `msg`, `next`, `heartbeat`, `wait`):
/// - If `--as-human`: performs interactive TTY human step-up (`est_u_` in RAM only).
/// - Else if container `ESTADO_AGENT_TOKEN` is set: uses it directly.
/// - Else if a session file exists for `(server, project, session_key)`: uses its `est_a_`.
/// - Else if `is_agent_env() || opts.auto_join`: transparently auto-joins via `est_e_` and caches `est_a_`.
pub fn acquire_work_auth(
    resolved: &ResolvedProject,
    opts: &GlobalOpts,
    action_hint: &str,
) -> CliResult<ActiveAuth> {
    if opts.as_human {
        tracing::debug!(
            project_id = %resolved.project_id,
            auth_tier = "human_step_up",
            action = action_hint,
            "selected work auth"
        );
        let token = run_human_step_up(&resolved.server.client, action_hint, false)?;
        return Ok(ActiveAuth {
            token,
            session: None,
            session_path: None,
        });
    }
    if let Some(ref tok) = resolved.server.container_agent_token {
        tracing::debug!(
            project_id = %resolved.project_id,
            auth_tier = "agent_session",
            source = "container_env",
            action = action_hint,
            "selected work auth"
        );
        return Ok(ActiveAuth {
            token: tok.clone(),
            session: None,
            session_path: None,
        });
    }
    if let Some((path, sess)) = find_agent_session(resolved, opts, None)? {
        tracing::debug!(
            project_id = %resolved.project_id,
            auth_tier = "agent_session",
            handle = %sess.handle,
            action = action_hint,
            "selected work auth"
        );
        return Ok(ActiveAuth {
            token: sess.agent_token.clone(),
            session: Some(sess),
            session_path: Some(path),
        });
    }
    if is_agent_env() || opts.auto_join {
        tracing::warn!(
            project_id = %resolved.project_id,
            auth_tier = "spawner",
            action = action_hint,
            "no active agent session; falling back to auto-join via spawner"
        );
        let (path, sess, _) = enroll_agent_session(
            resolved,
            opts,
            EnrollParams {
                tool: None,
                slug: None,
                role: "worker".into(),
                pool: "owner_pool".into(),
                delivery: None,
                max_concurrent: 1,
            },
        )?;
        eprintln!(
            "[estado] auto-joined '{}' as @{}",
            resolved.name, sess.handle
        );
        return Ok(ActiveAuth {
            token: sess.agent_token.clone(),
            session: Some(sess),
            session_path: Some(path),
        });
    }
    tracing::warn!(
        project_id = %resolved.project_id,
        action = action_hint,
        "failed to acquire work auth: no active agent session"
    );
    Err(CliError::msg(format!(
        "no active agent session for '{}' — run `estado join` first (or pass `--auto-join` / `--as-human`)",
        resolved.name
    )))
}

/// Interactive TTY-only RFC 8628 human step-up (`grant_kind: "human_step_up"`).
/// Holds the short-lived `est_u_` token strictly in process RAM and NEVER persists it to disk.
pub fn run_human_step_up(
    client: &V2Client,
    action_hint: &str,
    no_browser: bool,
) -> CliResult<String> {
    if !std::io::stdin().is_terminal() {
        tracing::warn!(
            action = action_hint,
            "human step-up auth rejected: stdin is not a TTY"
        );
        return Err(CliError::msg(format!(
            "human step-up for `{action_hint}` requires an interactive terminal (TTY); non-interactive agent subshells cannot escalate to human privileges"
        )));
    }
    let (_, start) = client.request_json(
        "POST",
        "/v1/auth/device/start",
        None,
        Some(&json!({
            "grant_kind": "human_step_up",
            "client_name": hostname_hint(),
            "action_hint": action_hint,
        })),
        None,
    )?;

    let device_code = start["device_code"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /auth/device/start missing device_code"))?
        .to_string();
    let user_code = start["user_code"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /auth/device/start missing user_code"))?
        .to_string();
    let verification_uri = start["verification_uri"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| format!("{}/device", client.canonical_url()));
    let interval_secs = start["interval"].as_u64().unwrap_or(5).clamp(1, 30);
    let expires_in = start["expires_in"].as_u64().unwrap_or(600);

    let full_url = format!("{verification_uri}?code={}", url_encode_query(&user_code));
    eprintln!("Human step-up required for: {action_hint}");
    eprintln!("Approve in browser: {full_url}");
    eprintln!("Code: {user_code}");
    if !no_browser {
        try_open_browser(&full_url);
    }

    let resp = poll_device_code(client, &device_code, interval_secs, expires_in)?;
    let token = resp["token"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /auth/device/poll missing token"))?
        .to_string();
    Ok(token)
}

/// Shared RFC 8628 device-code polling loop used by `estado login` and `run_human_step_up`.
pub fn poll_device_code(
    client: &V2Client,
    device_code: &str,
    interval_secs: u64,
    expires_in_secs: u64,
) -> CliResult<Value> {
    let poll_sleep = std::env::var("ESTADO_DEVICE_POLL_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(interval_secs.max(1)));
    let deadline = Instant::now() + Duration::from_secs(expires_in_secs.max(10));

    loop {
        if Instant::now() >= deadline {
            tracing::warn!("device code authorization timed out");
            return Err(CliError::msg(
                "device authorization timed out; please retry",
            ));
        }
        match client.request_json(
            "POST",
            "/v1/auth/device/poll",
            None,
            Some(&json!({ "device_code": device_code })),
            None,
        ) {
            Ok((200, val)) => return Ok(val),
            Ok((202, _)) => {
                std::thread::sleep(poll_sleep);
            }
            Ok((status, val)) => {
                tracing::warn!(status, "unexpected status from device auth poll");
                return Err(CliError::msg(format!(
                    "unexpected HTTP {status} from /v1/auth/device/poll: {val}"
                )));
            }
            Err(V2ClientError::AuthRejected { status: 403, .. }) => {
                tracing::warn!("device authorization request denied");
                return Err(CliError::msg("authorization request was denied"));
            }
            Err(V2ClientError::HttpStatus { status: 410, .. }) => {
                tracing::warn!("device authorization request expired");
                return Err(CliError::msg("authorization request expired; please retry"));
            }
            Err(V2ClientError::Transport(err)) => {
                tracing::warn!(error = %err, "transient transport error polling device auth");
                std::thread::sleep(poll_sleep);
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Write secret-free `.estado/project.json` for a project root.
pub fn write_project_binding(
    root: &Path,
    server_url: &str,
    project_id: &str,
    slug: &str,
) -> CliResult<PathBuf> {
    let estado_dir = root.join(".estado");
    fs::create_dir_all(&estado_dir).map_err(|e| CliError::msg(e.to_string()))?;
    let binding = ProjectBindingFile {
        server_url: Some(server_url.trim_end_matches('/').to_string()),
        project_id: project_id.to_string(),
        slug: Some(slug.to_string()),
    };
    let json = serde_json::to_string_pretty(&binding).map_err(|e| CliError::msg(e.to_string()))?;
    let path = estado_dir.join("project.json");
    fs::write(&path, format!("{json}\n")).map_err(|e| CliError::msg(e.to_string()))?;
    Ok(path)
}
