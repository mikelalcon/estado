//! Estado v2 CLI — unified HTTP/SSE client for local & remote servers.
//!
//! Only `estado serve` opens SQLite directly. All operational commands speak HTTP/1.1 + SSE
//! through `estado-client::v2::V2Client`, enforcing capability-separated 2-tier auth
//! (`est_e_` machine spawner + scoped `est_a_` agent sessions + ephemeral TTY `est_u_` step-up).

mod agent_cmd;
mod artifact_cmd;
mod assets;
mod check_cmd;
mod hook;
mod install;
mod prompt_audit;
mod question_cmd;
mod session;
mod tui;

use clap::{Parser, Subcommand};
use estado_client::v2::{ServerConfigStore, V2ClientError};
use estado_core::clock;
use estado_core::domain::{
    CodeMode, ContextCapsule, Decision, DecisionStatus, Epic, InboundTrustPolicy, Milestone,
    PrincipalKind, Project, Question, QuestionState, Room, SearchEntityKind, SearchHit, Task,
    TaskSize, TaskStatus, TestStatus,
};
use estado_core::ids::{EpicCode, MilestoneCode, QuestionCode, TaskCode};
use estado_core::metrics::{
    BurnupSeries, CriticalPath, EpicRollup, EtaBand, MilestoneRollup, NextDeliverable, TaskRollup,
    compute_task_rollup,
};
use estado_core::project;
use estado_core::storage::{IdentityStore, TaskTransition};
use estado_storage_sqlite::SqliteStorage;
use serde::Deserialize;
use serde_json::{Value, json};
use session::{
    CliError, CliResult, GlobalOpts, ResolvedProject, acquire_read_auth, acquire_work_auth,
    cwd_or_dir, new_idempotency_key, normalize_git_remote, remove_session_file, resolve_project,
    resolve_server, run_human_step_up, url_encode_query, write_project_binding,
};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "estado",
    version,
    about = "Estado v2 — collaborative project state for humans and AI agents"
)]
struct Cli {
    /// Project folder (any directory inside the project or linked worktree).
    #[arg(short = 'C', long, global = true)]
    dir: Option<PathBuf>,

    /// Agent handle/slug or explicit session selector.
    #[arg(long = "as", global = true)]
    actor: Option<String>,

    /// Explicit session isolation key (overrides runtime/pane detection).
    #[arg(long, global = true)]
    session: Option<String>,

    /// Target server alias or URL (from ~/.estado/v2/servers.json).
    #[arg(long, global = true)]
    server: Option<String>,

    /// Target project ID or slug (skips directory lookup).
    #[arg(long, global = true)]
    project: Option<String>,

    /// Auto-join as an agent via `est_e_` when no active session exists.
    #[arg(long, global = true)]
    auto_join: bool,

    /// Execute with interactive TTY human step-up (`est_u_` in RAM only).
    #[arg(long, global = true)]
    as_human: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

impl Cli {
    fn global_opts(&self) -> GlobalOpts {
        GlobalOpts {
            dir: self.dir.clone(),
            actor: self.actor.clone(),
            session: self.session.clone(),
            server: self.server.clone(),
            project: self.project.clone(),
            auto_join: self.auto_join,
            as_human: self.as_human,
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Authenticate this machine with an Estado v2 server (stores `est_e_` in ~/.estado/v2/servers.json).
    Login {
        /// Server URL or `estado://pair?...` URL (defaults to http://127.0.0.1:7421).
        server_url: Option<String>,
        /// Alias for this server (defaults to `local` for loopback, or hostname slug).
        #[arg(long)]
        name: Option<String>,
        /// Explicitly allow plaintext `http://` to a non-loopback host (unsafe on untrusted networks).
        #[arg(long)]
        allow_insecure_http: bool,
        /// Do not attempt to open the browser automatically.
        #[arg(long)]
        no_browser: bool,
    },
    /// Revoke machine enrollment (`est_e_`) and remove a server from ~/.estado/v2/servers.json.
    Logout {
        /// Server alias or URL (defaults to the default server).
        alias: Option<String>,
    },
    /// List configured Estado v2 servers in ~/.estado/v2/servers.json (never prints tokens).
    Servers,
    /// Inspect authentication & active agent session status.
    Auth {
        #[command(subcommand)]
        sub: AuthCmd,
    },
    /// Initialize/bind a folder to an Estado v2 project via HTTP (writes secret-free `.estado/project.json`).
    Init {
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "local_git")]
        code_mode: String,
        #[arg(long, default_value = "project_members_only")]
        trust: String,
        /// Allow initializing `.estado/project.json` alongside a legacy v1 `.estado/log`.
        #[arg(long)]
        fresh: bool,
    },
    /// Attach a local folder/git repo to an Estado v2 server project and write `.estado/project.json`.
    Attach {
        /// Folder path to attach (defaults to current directory or `-C`).
        path: Option<PathBuf>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "local_git")]
        code_mode: String,
        #[arg(long, default_value = "project_members_only")]
        trust: String,
        /// Import tasks, subtasks, questions & decisions from an existing v1 `.estado/log`.
        #[arg(long)]
        import_v1: bool,
    },
    /// Update the project's short description (shown in overview and project switcher).
    About { description: String },
    /// Show project status, Milestones/Epics rollups, empirical ETA, Critical Path & tasks.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Manage Milestones (MS#).
    Milestone {
        #[command(subcommand)]
        sub: MilestoneCmd,
    },
    /// Manage Epics (E#).
    Epic {
        #[command(subcommand)]
        sub: EpicCmd,
    },
    /// Add a top-level Task or Subtask (`estado add [PARENT] <TITLE>`).
    Add {
        /// Optional parent task code (e.g. `1`) when adding a subtask, or the task title.
        first: String,
        /// Task title when `first` is a parent task code.
        second: Option<String>,
        #[arg(long)]
        epic: Option<String>,
        #[arg(long)]
        milestone: Option<String>,
        #[arg(long, default_value = "P2")]
        priority: String,
        #[arg(long, default_value = "M")]
        size: String,
        #[arg(long, default_value = "")]
        body: String,
    },
    /// Start a task or subtask.
    Start { code: String },
    /// Record progress (`estado progress <code> <pct> "<msg>"` or `estado progress <code> "<msg>"`).
    Progress {
        code: String,
        pct_or_msg: String,
        msg: Option<String>,
    },
    /// Mark a task stalled on a reason or question (`Q#`).
    Stall { code: String, reason: String },
    /// Complete a task or subtask (`100%`; refuses unfinished children without `--force`).
    Done {
        code: String,
        msg: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Mark a task as FAILED with an optional reason.
    Fail {
        code: String,
        reason: Option<String>,
    },
    /// Mark a task as CANCELLED with an optional reason.
    Cancel {
        code: String,
        reason: Option<String>,
    },
    /// Rename a task or subtask.
    Rename { code: String, title: String },
    /// Soft-delete a task or subtask.
    Delete { code: String },
    /// Release your active lease on a task (returning it to DEFINED).
    Release { code: String },
    /// Record a commit SHA on a task (defaults to current git HEAD).
    Committed { code: String, sha: Option<String> },
    /// Mark a task as requiring no git commit.
    NoCommit { code: String },
    /// Record the pushed git branch on a task (defaults to current git branch).
    Pushed {
        code: String,
        branch: Option<String>,
    },
    /// Attach a pull request URL to a task.
    Pr { code: String, url: String },
    /// Move a task to an Epic (`E#` or `none`) and/or Milestone (`MS#` or `none`).
    Move {
        code: String,
        #[arg(long)]
        epic: Option<String>,
        #[arg(long)]
        milestone: Option<String>,
    },
    /// Add a DAG dependency (`<TASK>` depends on `<DEPENDS_ON>`).
    Dep { task: String, depends_on: String },
    /// Record a durable Context Capsule checkpoint (branch/SHA/tests/remaining/pitfalls).
    Checkpoint {
        code: String,
        note: String,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        sha: Option<String>,
        #[arg(long)]
        pr: Option<String>,
        #[arg(long, default_value = "unknown")]
        tests: String,
        #[arg(long)]
        test_summary: Option<String>,
        #[arg(long)]
        remaining: Vec<String>,
        #[arg(long)]
        pitfall: Vec<String>,
    },
    /// Emit a task's structured Context Capsule brief for fresh-context restart or handoff.
    Resume { code: String },
    /// Ask a tracked Question (`Q#`).
    Ask {
        title: String,
        #[arg(long)]
        task: Option<String>,
        #[arg(long, default_value = "")]
        why: String,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long)]
        pick: Option<String>,
        #[arg(long)]
        sure: Option<u8>,
        /// P0 pages the human (use only when you cannot continue); P1-P3 are quiet. Default P2.
        #[arg(long)]
        priority: Option<String>,
        /// Deprecated alias for `--priority P0`.
        #[arg(long, hide = true)]
        blocking: bool,
    },
    /// Answer an open Question (`Q#`) (requires TTY human step-up).
    Answer { code: String, summary: String },
    /// Propose or update a pick on an open Question (`Q#`).
    Pick {
        code: String,
        choice: String,
        #[arg(long)]
        sure: u8,
        #[arg(long)]
        rationale: Option<String>,
    },
    /// Retire an open Question (`Q#`) that is no longer relevant.
    Retire {
        code: String,
        reason: Option<String>,
    },
    /// Show one Question (`Q74`, `q74` or `74`): state, pick, answer, answerer & linked decisions.
    Question {
        code: String,
        #[arg(long)]
        json: bool,
    },
    /// Record a Decision (`D#`).
    Decide {
        title: String,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long)]
        question: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        alt: Vec<String>,
    },
    /// Publish, inspect, update, and approve first-class Artifacts (`A#`).
    Artifact {
        #[command(subcommand)]
        cmd: artifact_cmd::ArtifactCmd,
    },
    /// Run deterministic verification checks and record an immutable `verification` Artifact (`A#`).
    Check {
        /// Task code (e.g. `156` or `156.1`) to attach the verification artifact to.
        code: String,
        /// Optional path to a harness YAML file (defaults to `.estado/harness.yaml`).
        #[arg(long)]
        file: Option<PathBuf>,
        /// Override commands to execute (repeatable).
        #[arg(long = "cmd")]
        commands: Vec<String>,
        /// Run checks locally without uploading an Artifact to the server.
        #[arg(long)]
        no_upload: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect project health, harness guardrails, and audit AI instruction files (`--prompt-audit`).
    Doctor {
        /// Audit CLAUDE.md / AGENTS.md / GEMINI.md / rules for bloat, prose bans, and directory trees.
        #[arg(long)]
        prompt_audit: bool,
        #[arg(long)]
        json: bool,
    },
    /// Manage project chat Rooms.
    Room {
        #[command(subcommand)]
        sub: RoomCmd,
    },
    /// Post a message to a room thread (reuses an existing thread matching `--thread` or `--thread-title`).
    Msg {
        room: String,
        text: String,
        /// Post directly into an existing thread ID (`thr_...`) instead of looking up/creating by title.
        #[arg(long)]
        thread: Option<String>,
        #[arg(long, default_value = "Discussion")]
        thread_title: String,
    },
    /// Reply inline to an existing room or entity thread (`thr_...`).
    Reply { thread_id: String, text: String },
    /// Show recent message history in a room or entity thread (`thr_...`).
    Thread {
        thread_id: String,
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Full-text FTS5 search across Epics, Tasks, Questions, Decisions, Capsules & Messages.
    Search {
        query: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Export project overview snapshot as `jsonl` or `markdown` over HTTP.
    Export {
        #[arg(long, default_value = "jsonl")]
        format: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Emergency Brake: pause project dispatches/patrols/runners (requires TTY human step-up).
    Pause { reason: Option<String> },
    /// Release the Emergency Brake and resume project execution (requires TTY human step-up).
    Unpause,
    /// Manage external tracker sync connectors, quarantine triage & secret redaction checks.
    Sync {
        #[command(subcommand)]
        sub: SyncCmd,
    },
    /// List or prune isolated git worktrees managed by `estado runner`.
    Worktrees {
        #[command(subcommand)]
        sub: WorktreeCmd,
    },
    /// Emit native-wake & awaiting-approval hook JSON snippets for coding agents.
    Hooks {
        #[command(subcommand)]
        sub: HooksCmd,
    },
    /// Inspect built-in declarative harness presets or validate a `.estado/harness.yaml`.
    Harness {
        #[command(subcommand)]
        sub: HarnessCmd,
    },
    /// List performance review reports generated by an optional `analyst` agent.
    Insights {
        #[command(subcommand)]
        sub: InsightsCmd,
    },
    /// Enroll an agent session via `est_e_` and cache its scoped `est_a_` token in an isolated session file.
    Join {
        #[arg(long)]
        tool: Option<String>,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long, default_value = "worker")]
        role: String,
        #[arg(long, default_value = "owner_pool")]
        pool: String,
        #[arg(long)]
        delivery: Option<String>,
        #[arg(long, default_value_t = 1)]
        max_concurrent: u32,
        #[arg(long)]
        json: bool,
    },
    /// Sign off an active agent session, revoke its `est_a_` server-side, and remove its session file.
    Leave {
        /// Optional agent handle or slug (defaults to active session).
        handle: Option<String>,
    },
    /// Send an ephemeral online/quota/awaiting-approval telemetry heartbeat over HTTP.
    Heartbeat {
        #[arg(long, default_value = "listening")]
        state: String,
        #[arg(long)]
        short_quota: Option<u8>,
        #[arg(long)]
        long_quota: Option<u8>,
        #[arg(long)]
        approval: Option<String>,
    },
    /// Atomically claim the next highest-priority eligible task over HTTP.
    Next {
        #[arg(long, default_value_t = 180)]
        ttl: i64,
        #[arg(long)]
        json: bool,
    },
    /// SSE reactive listener: stays connected to `/agents/me/stream`, exits `0` on wakeup, `41` on revocation.
    Wait {
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        once: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show pending unacked inbox notifications (mentions, replies, role changes) without blocking.
    Inbox {
        #[arg(long)]
        json: bool,
    },
    /// Install embedded skill, rules, hooks, and CLI allowlists for Agy, Claude Code, and Codex.
    Install {
        #[arg(long)]
        claude: bool,
        #[arg(long)]
        codex: bool,
        #[arg(long)]
        antigravity: bool,
        /// Install `estado serve` as a user service (launchd on macOS, systemd on Linux).
        #[arg(long)]
        service: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove estado skill, rules, hooks, and allowlists installed by `estado install`.
    Uninstall {
        #[arg(long)]
        claude: bool,
        #[arg(long)]
        codex: bool,
        #[arg(long)]
        antigravity: bool,
        #[arg(long)]
        service: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Internal hook entrypoint invoked by Claude Code, Codex, and Antigravity.
    #[command(hide = true)]
    Hook {
        agent: String,
        event: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        extra: Vec<String>,
    },
    /// Run the Estado v2 HTTP/HTTPS + SSE + Web PWA server (the ONLY command that opens SQLite).
    Serve {
        /// Primary HTTP bind address (`127.0.0.1:7421` by default), or HTTPS bind address when
        /// `--tls` is used without `--lan`.
        #[arg(long)]
        bind: Option<String>,
        /// LAN pinned-TLS HTTPS bind address when `--lan` is set (default `0.0.0.0:7422`).
        #[arg(long)]
        tls_bind: Option<String>,
        /// External public base URL (e.g. `https://estado.exe.xyz` behind an HTTPS reverse proxy).
        #[arg(long)]
        public_url: Option<String>,
        #[arg(long)]
        db: Option<PathBuf>,
        /// Override embedded Web UI assets with a local directory (for frontend dev).
        #[arg(long)]
        web_dir: Option<PathBuf>,
        /// Disable serving the Web UI (headless API/SSE server only).
        #[arg(long)]
        no_web: bool,
        #[arg(long, default_value = "local_solo")]
        mode: String,
        /// Serve single-listener HTTPS on `--bind` with a persisted self-signed certificate.
        #[arg(long)]
        tls: bool,
        /// Run dual-listener LAN mode: keep local HTTP on `--bind` (`127.0.0.1:7421`) while
        /// serving pinned-TLS HTTPS + mDNS (`_estado._tcp.local.`) on `--tls-bind` (`0.0.0.0:7422`).
        #[arg(long)]
        lan: bool,
        /// Print a terminal ASCII server-identity QR code (enables dual-listener `--lan` when
        /// `--tls` is not set).
        #[arg(long)]
        qr: bool,
        /// Optional server display name included in `estado://pair` URLs.
        #[arg(long)]
        server_name: Option<String>,
        /// Structured server log output format (`compact` or `json`).
        #[arg(long, default_value = "compact")]
        log_format: String,
        /// Optional append-only log file path (tees structured logs to both stderr and this file).
        #[arg(long)]
        log_file: Option<PathBuf>,
    },
    /// Launch the interactive Mission Control terminal app (7 views, live SSE, any folder).
    Tui {
        /// Background refresh interval in seconds.
        #[arg(long, default_value_t = 5)]
        refresh_secs: u64,
        /// Show done and cancelled tasks initially (toggleable with `A`).
        #[arg(long)]
        all: bool,
        /// Colour theme: default, light, dracula, tokyo-night, catppuccin, nord or
        /// high-contrast. `T` cycles themes; the last choice is remembered in
        /// ~/.estado/v2/tui.json.
        #[arg(long, value_name = "NAME", value_parser = tui::theme::Preset::parse_arg)]
        theme: Option<tui::theme::Preset>,
    },
}

#[derive(Subcommand)]
enum AuthCmd {
    /// Show active server, owner handle, and active agent session (never prints tokens).
    Status,
}

#[derive(Subcommand)]
enum SyncCmd {
    /// Show configured sync connectors for this project.
    Status,
    /// List quarantined untrusted inbound items (human-only air-gap; requires TTY step-up).
    Quarantine,
    /// Dismiss a quarantined inbound item by ID (human-only; requires TTY step-up).
    Dismiss { id: String },
    /// Test the mandatory outbound secret redactor against a sample string.
    RedactCheck { text: String },
}

#[derive(Subcommand)]
enum WorktreeCmd {
    /// List runner worktrees for this project.
    List,
    /// Prune clean worktrees (dirty worktrees are preserved unless `--force-dirty` is set).
    Prune {
        #[arg(long)]
        force_dirty: bool,
    },
}

#[derive(Subcommand)]
enum HooksCmd {
    /// Print hook configuration snippet for `claude`, `agy`, or `codex`.
    Snippet { tool: String },
}

#[derive(Subcommand)]
enum HarnessCmd {
    /// List the 4 built-in declarative harness presets.
    Presets,
    /// Validate a harness YAML file against v2 schema & Q60 small-PR rules.
    Validate { path: PathBuf },
}

#[derive(Subcommand)]
enum InsightsCmd {
    /// List published analyst performance reports for this project.
    List,
}

#[derive(Subcommand)]
enum MilestoneCmd {
    Add {
        slug: String,
        title: String,
        #[arg(long)]
        target: Option<String>,
    },
    Done {
        code: String,
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum EpicCmd {
    Add {
        title: String,
        #[arg(long, default_value = "")]
        outcome: String,
        #[arg(long)]
        milestone: Option<String>,
        #[arg(long, default_value = "P2")]
        priority: String,
    },
    Done {
        code: String,
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum RoomCmd {
    Add {
        slug: String,
        name: String,
        #[arg(long)]
        watch: bool,
    },
    List,
}

// ---------------------------------------------------------------------------
// Wire Response Types & HTTP Lookup Helpers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct OverviewMetricsWire {
    milestone_rollups: Vec<MilestoneRollup>,
    epic_rollups: Vec<EpicRollup>,
    #[allow(dead_code)]
    task_rollups: Vec<TaskRollup>,
    eta_summary: EtaBand,
    burnup: BurnupSeries,
    critical_path: CriticalPath,
    next_deliverable: Option<NextDeliverable>,
}

#[derive(Deserialize)]
struct ProjectOverviewWire {
    project: Project,
    milestones: Vec<Milestone>,
    epics: Vec<Epic>,
    tasks: Vec<Task>,
    metrics: OverviewMetricsWire,
}

#[derive(Deserialize)]
struct ProjectListItemWire {
    #[serde(flatten)]
    project: Project,
}

fn parse_priority(s: &str) -> CliResult<u8> {
    let norm = s.trim().to_ascii_uppercase();
    let num = norm.strip_prefix('P').unwrap_or(&norm);
    let p: u8 = num
        .parse()
        .map_err(|_| CliError::msg(format!("invalid priority {s:?} (expected P0..P3)")))?;
    if p > 3 {
        return Err(CliError::msg(format!(
            "invalid priority {s:?} (expected P0..P3)"
        )));
    }
    Ok(p)
}

/// D47: question urgency comes from priority alone. `--blocking` is a deprecated
/// alias for `--priority P0` and conflicts with any other explicit priority.
fn resolve_ask_priority(priority: Option<&str>, blocking: bool) -> CliResult<u8> {
    let explicit = priority.map(parse_priority).transpose()?;
    match (explicit, blocking) {
        (Some(p), true) if p != 0 => Err(CliError::msg(format!(
            "--blocking means --priority P0 and conflicts with --priority P{p}; \
             drop --blocking for a quiet P{p} question, or use --priority P0 to page the human"
        ))),
        (Some(p), _) => Ok(p),
        (None, true) => Ok(0),
        (None, false) => Ok(2),
    }
}

fn format_duration_ms(ms: i64) -> String {
    let secs = (ms / 1_000).max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{m}m")
        }
    }
}

fn handle_auth_err(err: V2ClientError, session_path: Option<&Path>) -> CliError {
    if let V2ClientError::AuthRejected { status: 401, .. } = err
        && let Some(sp) = session_path
    {
        remove_session_file(sp);
    }
    err.into()
}

fn api_request(
    resolved: &ResolvedProject,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&Value>,
    idem: Option<&str>,
    session_path: Option<&Path>,
) -> CliResult<Value> {
    match resolved
        .server
        .client
        .request_json(method, path, Some(token), body, idem)
    {
        Ok((_, val)) => Ok(val),
        Err(err) => Err(handle_auth_err(err, session_path)),
    }
}

fn fetch_tasks(
    resolved: &ResolvedProject,
    token: &str,
    session_path: Option<&Path>,
) -> CliResult<Vec<Task>> {
    let val = api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{}/tasks", resolved.project_id),
        token,
        None,
        None,
        session_path,
    )?;
    serde_json::from_value(val).map_err(|e| CliError::msg(format!("parse tasks: {e}")))
}

fn find_task_by_code(
    resolved: &ResolvedProject,
    token: &str,
    session_path: Option<&Path>,
    code: &str,
) -> CliResult<Task> {
    let trimmed = code.trim();
    let tasks = fetch_tasks(resolved, token, session_path)?;
    tasks
        .into_iter()
        .find(|t| t.code.eq_ignore_ascii_case(trimmed))
        .ok_or_else(|| CliError::msg(format!("task {code} not found")))
}

fn fetch_milestones(
    resolved: &ResolvedProject,
    token: &str,
    session_path: Option<&Path>,
) -> CliResult<Vec<Milestone>> {
    let val = api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{}/milestones", resolved.project_id),
        token,
        None,
        None,
        session_path,
    )?;
    serde_json::from_value(val).map_err(|e| CliError::msg(format!("parse milestones: {e}")))
}

fn fetch_epics(
    resolved: &ResolvedProject,
    token: &str,
    session_path: Option<&Path>,
) -> CliResult<Vec<Epic>> {
    let val = api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{}/epics", resolved.project_id),
        token,
        None,
        None,
        session_path,
    )?;
    serde_json::from_value(val).map_err(|e| CliError::msg(format!("parse epics: {e}")))
}

fn fetch_questions(
    resolved: &ResolvedProject,
    token: &str,
    state_filter: Option<&str>,
    session_path: Option<&Path>,
) -> CliResult<Vec<Question>> {
    let path = match state_filter {
        Some(s) => format!(
            "/v1/projects/{}/questions?state={}",
            resolved.project_id,
            url_encode_query(s)
        ),
        None => format!("/v1/projects/{}/questions", resolved.project_id),
    };
    let val = api_request(resolved, "GET", &path, token, None, None, session_path)?;
    serde_json::from_value(val).map_err(|e| CliError::msg(format!("parse questions: {e}")))
}

fn find_question_by_code(
    resolved: &ResolvedProject,
    token: &str,
    session_path: Option<&Path>,
    code: &str,
) -> CliResult<Question> {
    let parsed: QuestionCode = code
        .trim()
        .parse()
        .map_err(|e: estado_core::ids::ParseIdError| CliError::msg(e.to_string()))?;
    fetch_questions(resolved, token, None, session_path)?
        .into_iter()
        .find(|q| q.num == parsed.0)
        .ok_or_else(|| CliError::msg(format!("question {code} not found")))
}

fn attach_or_init_http(
    opts: &GlobalOpts,
    target_dir: PathBuf,
    name: Option<String>,
    code_mode: String,
    trust: String,
    import_v1: bool,
    check_v1_fresh: Option<bool>,
) -> CliResult<()> {
    if !target_dir.exists() {
        std::fs::create_dir_all(&target_dir).map_err(|e| CliError::msg(e.to_string()))?;
    }
    if !target_dir.is_dir() {
        return Err(CliError::msg(format!(
            "folder does not exist or is not a directory: {}",
            target_dir.display()
        )));
    }
    let canon = std::fs::canonicalize(&target_dir).unwrap_or(target_dir);
    let root = project::main_worktree_path(&canon);
    let v1_log = root.join(".estado").join("log");
    let has_v1 = v1_log.is_file();

    if let Some(fresh) = check_v1_fresh
        && has_v1
        && !fresh
    {
        return Err(CliError::msg(
            "found legacy v1 `.estado/log`; pass `--fresh` to bind v2 alongside it (v1 log will not be modified) or use `estado attach --import-v1`",
        ));
    }

    let cm: CodeMode = code_mode.parse().map_err(CliError::msg)?;
    let tp: InboundTrustPolicy = trust.parse().map_err(CliError::msg)?;
    let server = resolve_server(opts, None)?;
    let proj_name = name.unwrap_or_else(|| project::name(&root));
    let slug = project::slugify(&proj_name);
    let root_str = root.display().to_string();
    let git_remote = estado_core::git::origin_url(&root);
    let norm_remote = git_remote.as_deref().map(normalize_git_remote);

    let read_token = server
        .enroll_token
        .as_deref()
        .or(server.container_agent_token.as_deref())
        .ok_or_else(|| CliError::msg("not logged in — run `estado login` first"))?;

    let (_, val) =
        server
            .client
            .request_json("GET", "/v1/projects", Some(read_token), None, None)?;
    let existing_list: Vec<ProjectListItemWire> =
        serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;

    let matched = existing_list.into_iter().map(|w| w.project).find(|p| {
        if let Some(ref nr) = norm_remote
            && p.git_remote
                .as_deref()
                .is_some_and(|r| normalize_git_remote(r) == *nr)
        {
            return true;
        }
        if let Some(ref rp) = p.root_path {
            let rp_canon = std::fs::canonicalize(rp).unwrap_or_else(|_| PathBuf::from(rp));
            if rp_canon == root {
                return true;
            }
        }
        p.slug.eq_ignore_ascii_case(&slug)
    });

    let (proj, created_now) = match matched {
        Some(p) => (p, false),
        None => {
            let human_token = run_human_step_up(
                &server.client,
                &format!("create project '{proj_name}'"),
                false,
            )?;
            let (_, created_val) = server.client.request_json(
                "POST",
                "/v1/projects",
                Some(&human_token),
                Some(&json!({
                    "slug": slug,
                    "name": proj_name,
                    "description": "",
                    "root_path": root_str,
                    "git_remote": git_remote,
                    "code_mode": cm,
                    "inbound_trust_policy": tp,
                    "import_v1_log": import_v1,
                })),
                Some(&new_idempotency_key()),
            )?;
            let proj: Project =
                serde_json::from_value(created_val).map_err(|e| CliError::msg(e.to_string()))?;
            (proj, true)
        }
    };

    let binding_path = write_project_binding(&root, &server.server_url, &proj.id.0, &proj.slug)?;
    println!(
        "{} '{}' ({}) -> {} ({}){}",
        if created_now {
            "Created & attached"
        } else {
            "Attached"
        },
        proj.name,
        proj.slug,
        server.server_url,
        binding_path.display(),
        if has_v1 {
            " [v1 .estado/log untouched]"
        } else {
            ""
        }
    );

    if import_v1 && !created_now {
        if has_v1 {
            let resolved = ResolvedProject {
                server,
                project_id: proj.id.0.clone(),
                slug: proj.slug.clone(),
                name: proj.name.clone(),
            };
            let auth = acquire_work_auth(&resolved, opts, "import-v1")?;
            let val = api_request(
                &resolved,
                "POST",
                &format!("/v1/projects/{}/import-v1", proj.id.0),
                &auth.token,
                Some(&json!({})),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!(
                "Imported v1 log: {} tasks, {} subtasks, {} questions, {} decisions ({} skipped)",
                val["tasks_imported"].as_u64().unwrap_or(0),
                val["subtasks_imported"].as_u64().unwrap_or(0),
                val["questions_imported"].as_u64().unwrap_or(0),
                val["decisions_imported"].as_u64().unwrap_or(0),
                val["skipped_existing"].as_u64().unwrap_or(0),
            );
        } else {
            println!(
                "No v1 .estado/log found at {}; skipped import.",
                v1_log.display()
            );
        }
    }
    Ok(())
}

fn central_serve_db_path(explicit: Option<PathBuf>) -> CliResult<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    if let Ok(override_path) = std::env::var("ESTADO_V2_DB")
        && !override_path.trim().is_empty()
    {
        return Ok(PathBuf::from(override_path.trim()));
    }
    Ok(ServerConfigStore::default_v2_home()
        .map_err(CliError::msg)?
        .join("estado.db"))
}

// ---------------------------------------------------------------------------
// Main Command Dispatcher
// ---------------------------------------------------------------------------

fn run(cli: Cli) -> CliResult<()> {
    let opts = cli.global_opts();

    match cli.cmd {
        Cmd::Login {
            server_url,
            name,
            allow_insecure_http,
            no_browser,
        } => agent_cmd::cmd_login(server_url, name, allow_insecure_http, no_browser),

        Cmd::Logout { alias } => agent_cmd::cmd_logout(alias),

        Cmd::Servers => agent_cmd::cmd_servers(),

        Cmd::Auth { sub } => match sub {
            AuthCmd::Status => agent_cmd::cmd_auth_status(&opts),
        },

        Cmd::Init {
            name,
            code_mode,
            trust,
            fresh,
        } => {
            let target = cwd_or_dir(opts.dir.as_deref())?;
            attach_or_init_http(&opts, target, name, code_mode, trust, false, Some(fresh))
        }

        Cmd::Attach {
            path,
            name,
            code_mode,
            trust,
            import_v1,
        } => {
            let target = match path.or_else(|| opts.dir.clone()) {
                Some(p) => p,
                None => cwd_or_dir(None)?,
            };
            attach_or_init_http(&opts, target, name, code_mode, trust, import_v1, None)
        }

        Cmd::About { description } => {
            let trimmed = description.trim().to_string();
            if trimmed.is_empty() {
                return Err(CliError::msg("description cannot be empty"));
            }
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "update project description")?;
            let current_val = api_request(
                &resolved,
                "GET",
                &format!("/v1/projects/{}", resolved.project_id),
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            )?;
            let current: Project =
                serde_json::from_value(current_val).map_err(|e| CliError::msg(e.to_string()))?;
            let updated_val = api_request(
                &resolved,
                "PATCH",
                &format!("/v1/projects/{}", resolved.project_id),
                &auth.token,
                Some(&json!({
                    "description": trimmed,
                    "expected_version": current.version,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            let updated: Project =
                serde_json::from_value(updated_val).map_err(|e| CliError::msg(e.to_string()))?;
            println!("ABOUT {}: {}", updated.slug, updated.description);
            Ok(())
        }

        Cmd::Status { json: json_out } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_read_auth(&resolved, &opts)?;
            let overview_val = api_request(
                &resolved,
                "GET",
                &format!("/v1/projects/{}/overview", resolved.project_id),
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            )?;
            let open_questions = fetch_questions(
                &resolved,
                &auth.token,
                Some("open"),
                auth.session_path.as_deref(),
            )?;
            let ov: ProjectOverviewWire = serde_json::from_value(overview_val.clone())
                .map_err(|e| CliError::msg(format!("parse overview: {e}")))?;

            if json_out {
                let mut out = overview_val;
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("open_questions".into(), json!(open_questions));
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).map_err(|e| CliError::msg(e.to_string()))?
                );
                return Ok(());
            }

            let proj = &ov.project;
            let paused_tag = if proj.paused { " [PAUSED]" } else { "" };
            println!(
                "{} ({}) · code={} · trust={}{paused_tag}",
                proj.name,
                proj.slug,
                proj.code_mode.as_str(),
                proj.inbound_trust_policy.as_str()
            );
            if proj.paused
                && let Some(r) = &proj.paused_reason
            {
                println!("  PAUSED: {r}");
            }

            let eta_str = match &ov.metrics.eta_summary {
                EtaBand::Complete => "Complete".to_string(),
                EtaBand::Calibrating {
                    samples,
                    min_required,
                } => format!("Calibrating ({samples}/{min_required} tasks)"),
                EtaBand::Estimate {
                    p50_ms,
                    p85_ms,
                    active_workers,
                } => format!(
                    "ETA ~{}–{} (p50–p85 · {active_workers} worker(s))",
                    format_duration_ms(*p50_ms),
                    format_duration_ms(*p85_ms)
                ),
                EtaBand::Blocked {
                    blocking_questions, ..
                } => format!("Blocked on {} question(s)", blocking_questions.len()),
            };
            println!(
                "PACE  {eta_str} · scope {}/{} pts (+{} added)",
                ov.metrics.burnup.done_weight,
                ov.metrics.burnup.total_weight,
                ov.metrics.burnup.scope_added_weight
            );

            if let Some(d) = &ov.metrics.next_deliverable {
                println!(
                    "NEXT  {} {} — {} ({} task(s) left, {}%)",
                    d.code, d.title, d.outcome, d.remaining_tasks, d.pct
                );
            }
            if let Some(head) = &ov.metrics.critical_path.bottleneck_head
                && let Some(t) = ov.tasks.iter().find(|t| &t.id == head)
            {
                println!("CRIT  {} ({} · {}%)", t.code, t.title, t.effective_pct());
            }

            for m in &ov.metrics.milestone_rollups {
                println!(
                    "MS    {} {} — {}% ({}/{} tasks)",
                    m.code, m.title, m.pct, m.done_tasks, m.total_tasks
                );
            }
            for e in &ov.metrics.epic_rollups {
                let ready = if e.ready_to_close {
                    " [ready to close]"
                } else {
                    ""
                };
                println!(
                    "EPIC  {} {} — {}% ({}/{} tasks){ready}",
                    e.code, e.title, e.pct, e.done_tasks, e.total_tasks
                );
            }

            let mut in_prog = Vec::new();
            let mut pending = Vec::new();
            let mut done = Vec::new();
            for t in ov.tasks.iter().filter(|t| t.parent_task_id.is_none()) {
                let r = compute_task_rollup(t, &ov.tasks);
                match r.bucket {
                    estado_core::domain::WorkflowBucket::InProgress => in_prog.push((t, r)),
                    estado_core::domain::WorkflowBucket::Pending => pending.push((t, r)),
                    estado_core::domain::WorkflowBucket::Done => done.push((t, r)),
                }
            }
            if !in_prog.is_empty() {
                println!("IN PROGRESS ({}):", in_prog.len());
                for (t, r) in in_prog {
                    println!(
                        "  {} [P{} · {} · {} {}%] {}",
                        t.code,
                        t.priority,
                        t.size.as_str(),
                        t.status.as_str(),
                        r.pct,
                        t.title
                    );
                }
            }
            if !pending.is_empty() {
                println!("PENDING ({}):", pending.len());
                for (t, r) in pending {
                    println!(
                        "  {} [P{} · {} · {}%] {}",
                        t.code,
                        t.priority,
                        t.size.as_str(),
                        r.pct,
                        t.title
                    );
                }
            }
            if !done.is_empty() {
                println!("DONE ({}):", done.len());
                for (t, _) in done {
                    println!("  {} [{} · 100%] {}", t.code, t.size.as_str(), t.title);
                }
            }

            for q in open_questions
                .iter()
                .filter(|q| q.state == QuestionState::Open)
            {
                let pick = match (&q.current_pick, q.current_pick_sure) {
                    (Some(p), Some(s)) => format!(" · PICK {p:?} ({s}%)"),
                    _ => String::new(),
                };
                println!("OPEN  {} [P{}] {}{pick}", q.code(), q.priority, q.title);
            }
            Ok(())
        }

        Cmd::Milestone { sub } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "milestone")?;
            match sub {
                MilestoneCmd::Add {
                    slug,
                    title,
                    target,
                } => {
                    let val = api_request(
                        &resolved,
                        "POST",
                        &format!("/v1/projects/{}/milestones", resolved.project_id),
                        &auth.token,
                        Some(&json!({
                            "slug": slug,
                            "title": title,
                            "description": "",
                            "target_date": target,
                        })),
                        Some(&new_idempotency_key()),
                        auth.session_path.as_deref(),
                    )?;
                    let m: Milestone =
                        serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
                    println!("{}", m.code());
                }
                MilestoneCmd::Done { code, force } => {
                    let parsed: MilestoneCode =
                        code.parse().map_err(|e: estado_core::ids::ParseIdError| {
                            CliError::msg(e.to_string())
                        })?;
                    let ms =
                        fetch_milestones(&resolved, &auth.token, auth.session_path.as_deref())?
                            .into_iter()
                            .find(|m| m.num == parsed.0)
                            .ok_or_else(|| CliError::msg(format!("milestone {code} not found")))?;
                    let _ = api_request(
                        &resolved,
                        "POST",
                        &format!(
                            "/v1/projects/{}/milestones/{}/complete",
                            resolved.project_id, ms.id.0
                        ),
                        &auth.token,
                        Some(&json!({ "force": force })),
                        Some(&new_idempotency_key()),
                        auth.session_path.as_deref(),
                    )?;
                    println!("{} DONE", ms.code());
                }
            }
            Ok(())
        }

        Cmd::Epic { sub } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "epic")?;
            match sub {
                EpicCmd::Add {
                    title,
                    outcome,
                    milestone,
                    priority,
                } => {
                    let p = parse_priority(&priority)?;
                    let ms_id = match milestone {
                        Some(code) => {
                            let parsed: MilestoneCode =
                                code.parse().map_err(|e: estado_core::ids::ParseIdError| {
                                    CliError::msg(e.to_string())
                                })?;
                            let ms = fetch_milestones(
                                &resolved,
                                &auth.token,
                                auth.session_path.as_deref(),
                            )?
                            .into_iter()
                            .find(|m| m.num == parsed.0)
                            .ok_or_else(|| CliError::msg(format!("milestone {code} not found")))?;
                            Some(ms.id.0)
                        }
                        None => None,
                    };
                    let val = api_request(
                        &resolved,
                        "POST",
                        &format!("/v1/projects/{}/epics", resolved.project_id),
                        &auth.token,
                        Some(&json!({
                            "milestone_id": ms_id,
                            "title": title,
                            "outcome": outcome,
                            "description": "",
                            "priority": p,
                        })),
                        Some(&new_idempotency_key()),
                        auth.session_path.as_deref(),
                    )?;
                    let e: Epic = serde_json::from_value(val)
                        .map_err(|err| CliError::msg(err.to_string()))?;
                    println!("{}", e.code());
                }
                EpicCmd::Done { code, force } => {
                    let parsed: EpicCode =
                        code.parse().map_err(|e: estado_core::ids::ParseIdError| {
                            CliError::msg(e.to_string())
                        })?;
                    let ep = fetch_epics(&resolved, &auth.token, auth.session_path.as_deref())?
                        .into_iter()
                        .find(|e| e.num == parsed.0)
                        .ok_or_else(|| CliError::msg(format!("epic {code} not found")))?;
                    let _ = api_request(
                        &resolved,
                        "POST",
                        &format!(
                            "/v1/projects/{}/epics/{}/complete",
                            resolved.project_id, ep.id.0
                        ),
                        &auth.token,
                        Some(&json!({ "force": force })),
                        Some(&new_idempotency_key()),
                        auth.session_path.as_deref(),
                    )?;
                    println!("{} DONE", ep.code());
                }
            }
            Ok(())
        }

        Cmd::Add {
            first,
            second,
            epic,
            milestone,
            priority,
            size,
            body,
        } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "add task")?;
            let p = parse_priority(&priority)?;
            let sz: TaskSize = size.parse().map_err(CliError::msg)?;

            if let Some(title) = second {
                let _: TaskCode = first
                    .parse()
                    .map_err(|e: estado_core::ids::ParseIdError| CliError::msg(e.to_string()))?;
                let parent = find_task_by_code(
                    &resolved,
                    &auth.token,
                    auth.session_path.as_deref(),
                    &first,
                )?;
                let val = api_request(
                    &resolved,
                    "POST",
                    &format!(
                        "/v1/projects/{}/tasks/{}/subtasks",
                        resolved.project_id, parent.id.0
                    ),
                    &auth.token,
                    Some(&json!({
                        "title": title,
                        "description": body,
                        "priority": p,
                        "size": sz,
                    })),
                    Some(&new_idempotency_key()),
                    auth.session_path.as_deref(),
                )?;
                let sub: Task =
                    serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
                println!("{}", sub.code);
            } else {
                let epic_id = match epic {
                    Some(code) => {
                        let parsed: EpicCode =
                            code.parse().map_err(|e: estado_core::ids::ParseIdError| {
                                CliError::msg(e.to_string())
                            })?;
                        let ep = fetch_epics(&resolved, &auth.token, auth.session_path.as_deref())?
                            .into_iter()
                            .find(|e| e.num == parsed.0)
                            .ok_or_else(|| CliError::msg(format!("epic {code} not found")))?;
                        Some(ep.id.0)
                    }
                    None => None,
                };
                let ms_id = match milestone {
                    Some(code) => {
                        let parsed: MilestoneCode =
                            code.parse().map_err(|e: estado_core::ids::ParseIdError| {
                                CliError::msg(e.to_string())
                            })?;
                        let ms =
                            fetch_milestones(&resolved, &auth.token, auth.session_path.as_deref())?
                                .into_iter()
                                .find(|m| m.num == parsed.0)
                                .ok_or_else(|| {
                                    CliError::msg(format!("milestone {code} not found"))
                                })?;
                        Some(ms.id.0)
                    }
                    None => None,
                };
                let val = api_request(
                    &resolved,
                    "POST",
                    &format!("/v1/projects/{}/tasks", resolved.project_id),
                    &auth.token,
                    Some(&json!({
                        "epic_id": epic_id,
                        "milestone_id": ms_id,
                        "title": first,
                        "description": body,
                        "priority": p,
                        "size": sz,
                    })),
                    Some(&new_idempotency_key()),
                    auth.session_path.as_deref(),
                )?;
                let t: Task =
                    serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
                println!("{}", t.code);
            }
            Ok(())
        }

        Cmd::Start { code } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "start task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let _ = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/tasks/{}/transition",
                    resolved.project_id, t.id.0
                ),
                &auth.token,
                Some(&json!({ "transition": TaskTransition::Start })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} IN_PROGRESS", t.code);
            Ok(())
        }

        Cmd::Progress {
            code,
            pct_or_msg,
            msg,
        } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "progress task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            if let Some(msg) = msg {
                let pct: u8 = pct_or_msg.parse().map_err(|_| {
                    CliError::msg(format!(
                        "invalid percentage {pct_or_msg:?}; expected 0..=99 or omit pct and pass only a status message"
                    ))
                })?;
                let val = api_request(
                    &resolved,
                    "POST",
                    &format!(
                        "/v1/projects/{}/tasks/{}/transition",
                        resolved.project_id, t.id.0
                    ),
                    &auth.token,
                    Some(&json!({
                        "transition": TaskTransition::Progress { pct, msg },
                    })),
                    Some(&new_idempotency_key()),
                    auth.session_path.as_deref(),
                )?;
                let updated: Task =
                    serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
                println!("{} {}%", updated.code, updated.pct);
            } else {
                let trimmed = pct_or_msg.trim();
                let status_val = if trimmed.is_empty() {
                    serde_json::Value::Null
                } else {
                    json!(trimmed)
                };
                let val = api_request(
                    &resolved,
                    "PATCH",
                    &format!("/v1/projects/{}/tasks/{}", resolved.project_id, t.id.0),
                    &auth.token,
                    Some(&json!({ "status_msg": status_val })),
                    Some(&new_idempotency_key()),
                    auth.session_path.as_deref(),
                )?;
                let updated: Task =
                    serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
                println!(
                    "{} {}%{}",
                    updated.code,
                    updated.pct,
                    updated
                        .status_msg
                        .as_deref()
                        .map(|m| format!(" — {m}"))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }

        Cmd::Stall { code, reason } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "stall task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let q_id = if let Ok(qc) = reason.parse::<QuestionCode>() {
                fetch_questions(&resolved, &auth.token, None, auth.session_path.as_deref())?
                    .into_iter()
                    .find(|q| q.num == qc.0)
                    .map(|q| q.id)
            } else {
                None
            };
            let _ = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/tasks/{}/transition",
                    resolved.project_id, t.id.0
                ),
                &auth.token,
                Some(&json!({
                    "transition": TaskTransition::Stall {
                        reason,
                        question_id: q_id,
                        stall_kind: None,
                    },
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} STALLED", t.code);
            Ok(())
        }

        Cmd::Done { code, msg, force } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "complete task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let _ = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/tasks/{}/complete",
                    resolved.project_id, t.id.0
                ),
                &auth.token,
                Some(&json!({ "msg": msg, "force": force })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} DONE 100%", t.code);
            Ok(())
        }

        Cmd::Fail { code, reason } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "fail task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let reason = reason
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "failed".to_string());
            let _ = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/tasks/{}/transition",
                    resolved.project_id, t.id.0
                ),
                &auth.token,
                Some(&json!({ "transition": TaskTransition::Fail { reason } })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} FAILED", t.code);
            Ok(())
        }

        Cmd::Cancel { code, reason } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "cancel task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let reason = reason
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "cancelled".to_string());
            let _ = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/tasks/{}/transition",
                    resolved.project_id, t.id.0
                ),
                &auth.token,
                Some(&json!({ "transition": TaskTransition::Cancel { reason } })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} CANCELLED", t.code);
            Ok(())
        }

        Cmd::Rename { code, title } => {
            let trimmed_title = title.trim().to_string();
            if trimmed_title.is_empty() {
                return Err(CliError::msg("title cannot be empty"));
            }
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "rename task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let val = api_request(
                &resolved,
                "PATCH",
                &format!("/v1/projects/{}/tasks/{}", resolved.project_id, t.id.0),
                &auth.token,
                Some(&json!({
                    "title": trimmed_title,
                    "expected_version": t.version,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            let updated: Task =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            println!("{} RENAMED: {}", updated.code, updated.title);
            Ok(())
        }

        Cmd::Delete { code } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "delete task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let _ = api_request(
                &resolved,
                "DELETE",
                &format!("/v1/projects/{}/tasks/{}", resolved.project_id, t.id.0),
                &auth.token,
                None,
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} DELETED", t.code);
            Ok(())
        }

        Cmd::Release { code } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "release task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let val = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/tasks/{}/release",
                    resolved.project_id, t.id.0
                ),
                &auth.token,
                Some(&json!({})),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            let updated: Task =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            println!("{} RELEASED ({})", updated.code, updated.status.as_str());
            Ok(())
        }

        Cmd::Committed { code, sha } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "record commit")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let resolved_sha = match sha.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(s) => s.to_string(),
                None => {
                    let dir = cwd_or_dir(opts.dir.as_deref())?;
                    estado_core::git::head_short(&dir).ok_or_else(|| {
                        CliError::msg("could not detect git HEAD SHA; pass <sha> explicitly")
                    })?
                }
            };
            let _ = api_request(
                &resolved,
                "PATCH",
                &format!("/v1/projects/{}/tasks/{}", resolved.project_id, t.id.0),
                &auth.token,
                Some(&json!({
                    "commit_sha": resolved_sha,
                    "no_commit": false,
                    "expected_version": t.version,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} COMMITTED {}", t.code, resolved_sha);
            Ok(())
        }

        Cmd::NoCommit { code } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "mark no-commit")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let _ = api_request(
                &resolved,
                "PATCH",
                &format!("/v1/projects/{}/tasks/{}", resolved.project_id, t.id.0),
                &auth.token,
                Some(&json!({
                    "no_commit": true,
                    "expected_version": t.version,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} NO_COMMIT", t.code);
            Ok(())
        }

        Cmd::Pushed { code, branch } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "record pushed branch")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let resolved_branch = match branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(b) => b.to_string(),
                None => {
                    let dir = cwd_or_dir(opts.dir.as_deref())?;
                    estado_core::git::current_branch(&dir).ok_or_else(|| {
                        CliError::msg(
                            "could not detect current git branch; pass <branch> explicitly",
                        )
                    })?
                }
            };
            let _ = api_request(
                &resolved,
                "PATCH",
                &format!("/v1/projects/{}/tasks/{}", resolved.project_id, t.id.0),
                &auth.token,
                Some(&json!({
                    "branch": resolved_branch,
                    "expected_version": t.version,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} PUSHED {}", t.code, resolved_branch);
            Ok(())
        }

        Cmd::Pr { code, url } => {
            let trimmed_url = url.trim().to_string();
            if trimmed_url.is_empty() {
                return Err(CliError::msg("PR url cannot be empty"));
            }
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "attach PR")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let _ = api_request(
                &resolved,
                "PATCH",
                &format!("/v1/projects/{}/tasks/{}", resolved.project_id, t.id.0),
                &auth.token,
                Some(&json!({
                    "pr_url": trimmed_url,
                    "expected_version": t.version,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} PR {}", t.code, trimmed_url);
            Ok(())
        }

        Cmd::Move {
            code,
            epic,
            milestone,
        } => {
            if epic.is_none() && milestone.is_none() {
                return Err(CliError::msg(
                    "pass at least one of --epic <E#|none> or --milestone <MS#|none>",
                ));
            }
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "move task")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let mut body = serde_json::Map::new();
            body.insert("expected_version".to_string(), json!(t.version));
            let mut summary_parts: Vec<String> = Vec::new();

            if let Some(ec) = epic {
                let trimmed = ec.trim();
                if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
                    body.insert("epic_id".to_string(), serde_json::Value::Null);
                    summary_parts.push("epic=none".to_string());
                } else {
                    let parsed: EpicCode =
                        trimmed
                            .parse()
                            .map_err(|e: estado_core::ids::ParseIdError| {
                                CliError::msg(e.to_string())
                            })?;
                    let found = fetch_epics(&resolved, &auth.token, auth.session_path.as_deref())?
                        .into_iter()
                        .find(|e| e.num == parsed.0)
                        .ok_or_else(|| CliError::msg(format!("epic {trimmed} not found")))?;
                    body.insert("epic_id".to_string(), json!(found.id.0));
                    summary_parts.push(format!("epic={}", found.code()));
                }
            }
            if let Some(mc) = milestone {
                let trimmed = mc.trim();
                if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
                    body.insert("milestone_id".to_string(), serde_json::Value::Null);
                    summary_parts.push("milestone=none".to_string());
                } else {
                    let parsed: MilestoneCode =
                        trimmed
                            .parse()
                            .map_err(|e: estado_core::ids::ParseIdError| {
                                CliError::msg(e.to_string())
                            })?;
                    let found =
                        fetch_milestones(&resolved, &auth.token, auth.session_path.as_deref())?
                            .into_iter()
                            .find(|m| m.num == parsed.0)
                            .ok_or_else(|| {
                                CliError::msg(format!("milestone {trimmed} not found"))
                            })?;
                    body.insert("milestone_id".to_string(), json!(found.id.0));
                    summary_parts.push(format!("milestone={}", found.code()));
                }
            }

            let _ = api_request(
                &resolved,
                "PATCH",
                &format!("/v1/projects/{}/tasks/{}", resolved.project_id, t.id.0),
                &auth.token,
                Some(&serde_json::Value::Object(body)),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} MOVED ({})", t.code, summary_parts.join(", "));
            Ok(())
        }

        Cmd::Dep { task, depends_on } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "add dependency")?;
            let tasks = fetch_tasks(&resolved, &auth.token, auth.session_path.as_deref())?;
            let t1 = tasks
                .iter()
                .find(|t| t.code.eq_ignore_ascii_case(task.trim()))
                .ok_or_else(|| CliError::msg(format!("task {task} not found")))?;
            let t2 = tasks
                .iter()
                .find(|t| t.code.eq_ignore_ascii_case(depends_on.trim()))
                .ok_or_else(|| CliError::msg(format!("task {depends_on} not found")))?;
            let _ = api_request(
                &resolved,
                "POST",
                &format!("/v1/projects/{}/dependencies", resolved.project_id),
                &auth.token,
                Some(&json!({
                    "task_id": t1.id.0,
                    "depends_on_task_id": t2.id.0,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} DEPENDS_ON {}", t1.code, t2.code);
            Ok(())
        }

        Cmd::Checkpoint {
            code,
            note,
            branch,
            sha,
            pr,
            tests,
            test_summary,
            remaining,
            pitfall,
        } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "checkpoint")?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let ts: TestStatus = tests.parse().map_err(CliError::msg)?;
            let val = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/capsules/task/{}/checkpoint",
                    resolved.project_id, t.id.0
                ),
                &auth.token,
                Some(&json!({
                    "branch": branch,
                    "commit_sha": sha,
                    "pr_url": pr,
                    "files_touched": [],
                    "test_status": ts,
                    "test_summary": test_summary,
                    "remaining_steps": remaining,
                    "pitfalls": pitfall,
                    "note": note,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            let cap: ContextCapsule =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            println!(
                "{} CHECKPOINTED (v{}, tests={})",
                t.code,
                cap.version,
                cap.test_status.as_str()
            );
            Ok(())
        }

        Cmd::Resume { code } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_read_auth(&resolved, &opts)?;
            let t = find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let cap_val = api_request(
                &resolved,
                "GET",
                &format!(
                    "/v1/projects/{}/capsules/task/{}",
                    resolved.project_id, t.id.0
                ),
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            )?;
            let cap: Option<ContextCapsule> =
                serde_json::from_value(cap_val).map_err(|e| CliError::msg(e.to_string()))?;

            println!(
                "TASK {} [P{} · {} · {} {}%]: {}",
                t.code,
                t.priority,
                t.size.as_str(),
                t.status.as_str(),
                t.effective_pct(),
                t.title
            );
            if !t.description.is_empty() {
                println!("DESC: {}", t.description);
            }
            if let Some(c) = cap {
                if !c.goal.is_empty() {
                    println!("GOAL: {}", c.goal);
                }
                if let Some(b) = &c.branch {
                    println!("BRANCH: {b}");
                }
                if let Some(s) = &c.commit_sha {
                    println!("SHA: {s}");
                }
                if let Some(p) = &c.pr_url {
                    println!("PR: {p}");
                }
                println!("TESTS: {}", c.test_status.as_str());
                if let Some(note) = &c.checkpoint_note {
                    println!("CHECKPOINT: {note}");
                }
                if !c.remaining_steps.is_empty() {
                    println!("REMAINING:");
                    for step in &c.remaining_steps {
                        println!("  - {step}");
                    }
                }
                if !c.pitfalls.is_empty() {
                    println!("PITFALLS:");
                    for pit in &c.pitfalls {
                        println!("  - {pit}");
                    }
                }
            }
            Ok(())
        }

        Cmd::Ask {
            title,
            task,
            why,
            body,
            pick,
            sure,
            priority,
            blocking,
        } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "ask question")?;
            let prio = resolve_ask_priority(priority.as_deref(), blocking)?;
            if blocking {
                eprintln!("note: --blocking is deprecated; use --priority P0 (it pages the human)");
            }
            let task_id = match task {
                Some(c) => Some(
                    find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &c)?
                        .id
                        .0,
                ),
                None => None,
            };
            let pick_json = pick.map(|p| json!([p, sure.unwrap_or(75)]));
            let val = api_request(
                &resolved,
                "POST",
                &format!("/v1/projects/{}/questions", resolved.project_id),
                &auth.token,
                Some(&json!({
                    "task_id": task_id,
                    "title": title,
                    "why": why,
                    "body": body,
                    "priority": prio,
                    "pick": pick_json,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            let q: Question =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            println!("{}", q.code());
            Ok(())
        }

        Cmd::Answer { code, summary } => {
            let resolved = resolve_project(&opts)?;
            let human_token = run_human_step_up(
                &resolved.server.client,
                &format!("answer question {code}"),
                false,
            )?;
            let q = find_question_by_code(&resolved, &human_token, None, &code)?;
            let _ = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/questions/{}/answer",
                    resolved.project_id, q.id.0
                ),
                &human_token,
                Some(&json!({ "summary": summary })),
                Some(&new_idempotency_key()),
                None,
            )?;
            println!("{} ANSWERED", q.code());
            Ok(())
        }

        Cmd::Pick {
            code,
            choice,
            sure,
            rationale,
        } => {
            if sure > 100 {
                return Err(CliError::msg("--sure must be 0..=100"));
            }
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "propose pick")?;
            let q =
                find_question_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let _ = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/questions/{}/pick",
                    resolved.project_id, q.id.0
                ),
                &auth.token,
                Some(&json!({
                    "pick_text": choice,
                    "sure_pct": sure,
                    "rationale": rationale,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} PICK {:?} ({sure}%)", q.code(), choice);
            Ok(())
        }

        Cmd::Retire { code, reason } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "retire question")?;
            let q =
                find_question_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &code)?;
            let reason = reason
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "retired".to_string());
            let _ = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/questions/{}/retire",
                    resolved.project_id, q.id.0
                ),
                &auth.token,
                Some(&json!({ "reason": reason })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            println!("{} RETIRED", q.code());
            Ok(())
        }

        Cmd::Question {
            code,
            json: json_out,
        } => question_cmd::cmd_question(&opts, &code, json_out),

        Cmd::Artifact { cmd } => artifact_cmd::cmd_artifact(&opts, cmd),

        Cmd::Check {
            code,
            file,
            commands,
            no_upload,
            json: json_out,
        } => check_cmd::cmd_check(&opts, &code, file, commands, no_upload, json_out),

        Cmd::Doctor {
            prompt_audit,
            json: json_out,
        } => prompt_audit::cmd_doctor(&opts, prompt_audit, json_out),

        Cmd::Decide {
            title,
            body,
            question,
            task,
            alt,
        } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "decide")?;
            let q_id = match question {
                Some(code) => {
                    let parsed: QuestionCode =
                        code.parse().map_err(|e: estado_core::ids::ParseIdError| {
                            CliError::msg(e.to_string())
                        })?;
                    Some(
                        fetch_questions(
                            &resolved,
                            &auth.token,
                            None,
                            auth.session_path.as_deref(),
                        )?
                        .into_iter()
                        .find(|q| q.num == parsed.0)
                        .ok_or_else(|| CliError::msg(format!("question {code} not found")))?
                        .id
                        .0,
                    )
                }
                None => None,
            };
            let t_id = match task {
                Some(c) => Some(
                    find_task_by_code(&resolved, &auth.token, auth.session_path.as_deref(), &c)?
                        .id
                        .0,
                ),
                None => None,
            };
            let val = api_request(
                &resolved,
                "POST",
                &format!("/v1/projects/{}/decisions", resolved.project_id),
                &auth.token,
                Some(&json!({
                    "question_id": q_id,
                    "task_id": t_id,
                    "title": title,
                    "body": body,
                    "alternatives": alt,
                    "status": DecisionStatus::Accepted,
                })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            let d: Decision =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            println!("{}", d.code());
            Ok(())
        }

        Cmd::Room { sub } => {
            let resolved = resolve_project(&opts)?;
            match sub {
                RoomCmd::Add { slug, name, watch } => {
                    let auth = acquire_work_auth(&resolved, &opts, "create room")?;
                    let val = api_request(
                        &resolved,
                        "POST",
                        &format!("/v1/projects/{}/rooms", resolved.project_id),
                        &auth.token,
                        Some(&json!({
                            "slug": slug,
                            "name": name,
                            "description": "",
                            "coordinator_watch": watch,
                        })),
                        Some(&new_idempotency_key()),
                        auth.session_path.as_deref(),
                    )?;
                    let r: Room =
                        serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
                    println!("#{}", r.slug);
                }
                RoomCmd::List => {
                    let auth = acquire_read_auth(&resolved, &opts)?;
                    let val = api_request(
                        &resolved,
                        "GET",
                        &format!("/v1/projects/{}/rooms", resolved.project_id),
                        &auth.token,
                        None,
                        None,
                        auth.session_path.as_deref(),
                    )?;
                    let rooms: Vec<Room> =
                        serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
                    for r in rooms {
                        let w = if r.coordinator_watch { " [watch]" } else { "" };
                        println!("#{} ({}){w}", r.slug, r.name);
                    }
                }
            }
            Ok(())
        }

        Cmd::Msg {
            room,
            text,
            thread,
            thread_title,
        } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "post message")?;
            let slug = room.trim().trim_start_matches('#');

            let thread_id =
                if let Some(tid) = thread.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    tid.to_string()
                } else {
                    let rooms_val = api_request(
                        &resolved,
                        "GET",
                        &format!("/v1/projects/{}/rooms", resolved.project_id),
                        &auth.token,
                        None,
                        None,
                        auth.session_path.as_deref(),
                    )?;
                    let rooms: Vec<Room> = serde_json::from_value(rooms_val)
                        .map_err(|e| CliError::msg(e.to_string()))?;
                    let rm = rooms
                        .into_iter()
                        .find(|r| r.slug == slug)
                        .ok_or_else(|| CliError::msg(format!("room #{slug} not found")))?;

                    // Reuse an existing open thread with the same title in this room instead of duplicating it.
                    let existing_threads = api_request(
                        &resolved,
                        "GET",
                        &format!(
                            "/v1/projects/{}/threads?room_id={}",
                            resolved.project_id,
                            url_encode_query(&rm.id.0)
                        ),
                        &auth.token,
                        None,
                        None,
                        auth.session_path.as_deref(),
                    )
                    .ok()
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default();

                    let want_title = thread_title.trim();
                    if let Some(found_id) = existing_threads.iter().find_map(|t| {
                        let is_open = t["status"].as_str().unwrap_or("open") == "open";
                        let same_room = t["room_id"].as_str() == Some(rm.id.0.as_str());
                        let title = t["title"].as_str().unwrap_or("").trim();
                        if is_open && same_room && title.eq_ignore_ascii_case(want_title) {
                            t["id"].as_str().map(String::from)
                        } else {
                            None
                        }
                    }) {
                        found_id
                    } else {
                        let thread_val = api_request(
                            &resolved,
                            "POST",
                            &format!(
                                "/v1/projects/{}/rooms/{}/threads",
                                resolved.project_id, rm.id.0
                            ),
                            &auth.token,
                            Some(&json!({ "title": thread_title })),
                            Some(&new_idempotency_key()),
                            auth.session_path.as_deref(),
                        )?;
                        thread_val["id"]
                            .as_str()
                            .ok_or_else(|| CliError::msg("server /threads response missing id"))?
                            .to_string()
                    }
                };

            let msg_val = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/threads/{thread_id}/messages",
                    resolved.project_id
                ),
                &auth.token,
                Some(&json!({ "body": text })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            let msg_id = msg_val["id"].as_str().unwrap_or("msg");
            println!("{msg_id} posted in #{slug} (thread={thread_id})");
            Ok(())
        }

        Cmd::Reply { thread_id, text } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_work_auth(&resolved, &opts, "reply to thread")?;
            let tid = thread_id.trim();
            let msg_val = api_request(
                &resolved,
                "POST",
                &format!(
                    "/v1/projects/{}/threads/{tid}/messages",
                    resolved.project_id
                ),
                &auth.token,
                Some(&json!({ "body": text })),
                Some(&new_idempotency_key()),
                auth.session_path.as_deref(),
            )?;
            let msg_id = msg_val["id"].as_str().unwrap_or("msg");
            println!("{msg_id} replied in {tid}");
            Ok(())
        }

        Cmd::Thread {
            thread_id,
            limit,
            json: json_out,
        } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_read_auth(&resolved, &opts)?;
            let tid = thread_id.trim();
            let val = api_request(
                &resolved,
                "GET",
                &format!(
                    "/v1/projects/{}/threads/{tid}/messages",
                    resolved.project_id
                ),
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            )?;
            let mut msgs: Vec<estado_core::domain::Message> =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            msgs.retain(|m| m.deleted_at_ms.is_none());
            if limit > 0 && msgs.len() > limit {
                let start = msgs.len() - limit;
                msgs = msgs.split_off(start);
            }
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&msgs)
                        .map_err(|e| CliError::msg(e.to_string()))?
                );
                return Ok(());
            }
            if msgs.is_empty() {
                println!("No messages in {tid}");
                return Ok(());
            }
            // Best-effort principal_id -> @handle resolution from project members & agents.
            let mut handles: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            if let Ok(agents_val) = api_request(
                &resolved,
                "GET",
                &format!("/v1/projects/{}/agents", resolved.project_id),
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            ) && let Some(arr) = agents_val.as_array()
            {
                for a in arr {
                    if let (Some(pid), Some(h)) = (a["principal_id"].as_str(), a["handle"].as_str())
                    {
                        handles.insert(pid.to_string(), h.to_string());
                    }
                }
            }
            if let Ok(members_val) = api_request(
                &resolved,
                "GET",
                &format!("/v1/projects/{}/members", resolved.project_id),
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            ) && let Some(arr) = members_val.as_array()
            {
                for m in arr {
                    if let (Some(pid), Some(h)) = (m["principal_id"].as_str(), m["handle"].as_str())
                    {
                        handles.insert(pid.to_string(), h.to_string());
                    }
                }
            }
            for m in &msgs {
                let author = m
                    .author_principal_id
                    .as_ref()
                    .map(|p| {
                        handles
                            .get(&p.0)
                            .map(|h| format!("@{h}"))
                            .unwrap_or_else(|| p.0.clone())
                    })
                    .unwrap_or_else(|| "system".to_string());
                println!("#{:<3} {}: {}", m.seq_in_thread, author, m.body);
            }
            Ok(())
        }

        Cmd::Search { query, kind, limit } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_read_auth(&resolved, &opts)?;
            let mut path = format!(
                "/v1/projects/{}/search?q={}&limit={limit}",
                resolved.project_id,
                url_encode_query(&query)
            );
            if let Some(k_str) = kind {
                let k: SearchEntityKind = k_str.parse().map_err(CliError::msg)?;
                path.push_str("&kind=");
                path.push_str(k.as_str());
            }
            let val = api_request(
                &resolved,
                "GET",
                &path,
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            )?;
            let hits: Vec<SearchHit> =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            if hits.is_empty() {
                println!("No matches for {query:?}");
            } else {
                for h in hits {
                    println!(
                        "[{} {}] {} — {}",
                        h.entity_kind.as_str(),
                        h.code,
                        h.title,
                        h.snippet
                    );
                }
            }
            Ok(())
        }

        Cmd::Export { format, out } => {
            let resolved = resolve_project(&opts)?;
            let auth = acquire_read_auth(&resolved, &opts)?;
            let overview_val = api_request(
                &resolved,
                "GET",
                &format!("/v1/projects/{}/overview", resolved.project_id),
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            )?;
            let questions =
                fetch_questions(&resolved, &auth.token, None, auth.session_path.as_deref())?;
            let dec_val = api_request(
                &resolved,
                "GET",
                &format!("/v1/projects/{}/decisions", resolved.project_id),
                &auth.token,
                None,
                None,
                auth.session_path.as_deref(),
            )?;
            let decisions: Vec<Decision> =
                serde_json::from_value(dec_val).map_err(|e| CliError::msg(e.to_string()))?;
            let ov: ProjectOverviewWire =
                serde_json::from_value(overview_val).map_err(|e| CliError::msg(e.to_string()))?;

            let rendered = match format.to_ascii_lowercase().as_str() {
                "jsonl" => render_export_jsonl(&ov, &questions, &decisions)?,
                "markdown" | "md" => render_export_markdown(&ov, &questions, &decisions),
                other => {
                    return Err(CliError::msg(format!(
                        "unsupported export format: {other:?}"
                    )));
                }
            };
            if let Some(path) = out {
                std::fs::write(&path, rendered).map_err(|e| CliError::msg(e.to_string()))?;
                println!("Exported {} to {}", format, path.display());
            } else {
                print!("{rendered}");
            }
            Ok(())
        }

        Cmd::Pause { reason } => {
            let resolved = resolve_project(&opts)?;
            let human_token = run_human_step_up(
                &resolved.server.client,
                &format!("pause project '{}'", resolved.name),
                false,
            )?;
            let _ = api_request(
                &resolved,
                "POST",
                &format!("/v1/projects/{}/pause", resolved.project_id),
                &human_token,
                Some(&json!({ "paused": true, "reason": reason })),
                Some(&new_idempotency_key()),
                None,
            )?;
            println!("PROJECT PAUSED");
            Ok(())
        }

        Cmd::Unpause => {
            let resolved = resolve_project(&opts)?;
            let human_token = run_human_step_up(
                &resolved.server.client,
                &format!("unpause project '{}'", resolved.name),
                false,
            )?;
            let _ = api_request(
                &resolved,
                "POST",
                &format!("/v1/projects/{}/pause", resolved.project_id),
                &human_token,
                Some(&json!({ "paused": false, "reason": null })),
                Some(&new_idempotency_key()),
                None,
            )?;
            println!("PROJECT RESUMED");
            Ok(())
        }

        Cmd::Sync { sub } => match sub {
            SyncCmd::Status => {
                let resolved = resolve_project(&opts)?;
                let auth = acquire_read_auth(&resolved, &opts)?;
                let val = api_request(
                    &resolved,
                    "GET",
                    &format!("/v1/projects/{}/sync/connectors", resolved.project_id),
                    &auth.token,
                    None,
                    None,
                    auth.session_path.as_deref(),
                )?;
                let arr = val.as_array().cloned().unwrap_or_default();
                if arr.is_empty() {
                    println!(
                        "No external sync connectors configured for {}.",
                        resolved.slug
                    );
                } else {
                    for c in arr {
                        println!(
                            "{} [{}] {} policy={} enabled={}",
                            c["id"].as_str().unwrap_or(""),
                            c["provider"].as_str().unwrap_or(""),
                            c["name"].as_str().unwrap_or(""),
                            c["inbound_trust_policy"].as_str().unwrap_or(""),
                            c["enabled"].as_bool().unwrap_or(false)
                        );
                    }
                }
                Ok(())
            }
            SyncCmd::Quarantine => {
                let resolved = resolve_project(&opts)?;
                let human_token = run_human_step_up(
                    &resolved.server.client,
                    &format!("inspect quarantine for '{}'", resolved.name),
                    false,
                )?;
                let val = api_request(
                    &resolved,
                    "GET",
                    &format!(
                        "/v1/projects/{}/sync/quarantine?status=pending",
                        resolved.project_id
                    ),
                    &human_token,
                    None,
                    None,
                    None,
                )?;
                let arr = val.as_array().cloned().unwrap_or_default();
                if arr.is_empty() {
                    println!("Quarantine is empty.");
                } else {
                    for it in arr {
                        println!(
                            "{} [{}] author={} ({}) reason={}",
                            it["id"].as_str().unwrap_or(""),
                            it["payload_kind"].as_str().unwrap_or(""),
                            it["external_author_handle"].as_str().unwrap_or("unknown"),
                            it["external_author_id"].as_str().unwrap_or(""),
                            it["reason"].as_str().unwrap_or(""),
                        );
                    }
                }
                Ok(())
            }
            SyncCmd::Dismiss { id } => {
                let resolved = resolve_project(&opts)?;
                let human_token = run_human_step_up(
                    &resolved.server.client,
                    &format!("dismiss quarantine item {id}"),
                    false,
                )?;
                let _ = api_request(
                    &resolved,
                    "POST",
                    &format!(
                        "/v1/projects/{}/sync/quarantine/{id}/decide",
                        resolved.project_id
                    ),
                    &human_token,
                    Some(&json!({ "decision": "dismissed" })),
                    Some(&new_idempotency_key()),
                    None,
                )?;
                println!("Dismissed quarantine item {id}");
                Ok(())
            }
            SyncCmd::RedactCheck { text } => {
                let (redacted, report) = estado_sync::redactor::redact_secrets(&text);
                println!("redacted_count={}", report.redacted_count);
                if !report.rules_triggered.is_empty() {
                    println!("rules={}", report.rules_triggered.join(","));
                }
                println!("{redacted}");
                Ok(())
            }
        },

        Cmd::Worktrees { sub } => {
            let resolved = resolve_project(&opts)?;
            let mgr = estado_runner::WorktreeManager::default_home()
                .map_err(|e| CliError::msg(e.to_string()))?;
            match sub {
                WorktreeCmd::List => {
                    let list = mgr
                        .list_worktrees(&resolved.project_id)
                        .map_err(|e| CliError::msg(e.to_string()))?;
                    if list.is_empty() {
                        println!("No managed worktrees for {}.", resolved.slug);
                    } else {
                        for w in list {
                            println!(
                                "{} branch={} dirty={}",
                                w.path.display(),
                                w.branch.as_deref().unwrap_or("(detached)"),
                                w.dirty
                            );
                        }
                    }
                    Ok(())
                }
                WorktreeCmd::Prune { force_dirty } => {
                    let root = project::main_worktree_path(
                        opts.dir.as_deref().unwrap_or_else(|| Path::new(".")),
                    );
                    let rep = mgr
                        .prune_worktrees(&root, &resolved.project_id, force_dirty)
                        .map_err(|e| CliError::msg(e.to_string()))?;
                    println!(
                        "Pruned {} worktrees (preserved {} dirty)",
                        rep.removed.len(),
                        rep.preserved_dirty.len()
                    );
                    Ok(())
                }
            }
        }

        Cmd::Hooks { sub } => match sub {
            HooksCmd::Snippet { tool } => {
                let snippet = estado_runner::generate_hook_snippets(&tool);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&snippet)
                        .map_err(|e| CliError::msg(e.to_string()))?
                );
                Ok(())
            }
        },

        Cmd::Harness { sub } => match sub {
            HarnessCmd::Presets => {
                use estado_core::harness::{HarnessPreset, preset_policy};
                for &preset in HarnessPreset::ALL {
                    let spec = preset_policy(preset);
                    println!(
                        "{} ({}): {} rule(s), autonomous={}, max_gate_retries={}",
                        preset.as_str(),
                        preset.label(),
                        spec.rules.len(),
                        preset.is_autonomous(),
                        spec.max_gate_retries
                    );
                }
                Ok(())
            }
            HarnessCmd::Validate { path } => {
                let raw = std::fs::read_to_string(&path)
                    .map_err(|e| CliError::msg(format!("read {}: {e}", path.display())))?;
                let spec = estado_core::harness::parse_harness_yaml(&raw).map_err(CliError::msg)?;
                println!(
                    "VALID: {} rule(s), auto_complete_on_pass={}, max_gate_retries={}",
                    spec.rules.len(),
                    spec.auto_complete_on_pass,
                    spec.max_gate_retries
                );
                Ok(())
            }
        },

        Cmd::Insights { sub } => match sub {
            InsightsCmd::List => {
                let resolved = resolve_project(&opts)?;
                let auth = acquire_read_auth(&resolved, &opts)?;
                let val = api_request(
                    &resolved,
                    "GET",
                    &format!("/v1/projects/{}/insights", resolved.project_id),
                    &auth.token,
                    None,
                    None,
                    auth.session_path.as_deref(),
                )?;
                let arr = val.as_array().cloned().unwrap_or_default();
                if arr.is_empty() {
                    println!(
                        "No analyst performance reports published for {}.",
                        resolved.slug
                    );
                } else {
                    for r in arr {
                        let created = r["created_at_ms"].as_i64().unwrap_or(0);
                        let recs = r["recommendations"]
                            .as_array()
                            .map(|a| a.len())
                            .unwrap_or(0);
                        println!(
                            "{} [{}] seq={} recs={} created_at={}",
                            r["id"].as_str().unwrap_or(""),
                            r["trigger_kind"].as_str().unwrap_or(""),
                            r["last_event_seq"].as_i64().unwrap_or(0),
                            recs,
                            clock::format_ms(created),
                        );
                    }
                }
                Ok(())
            }
        },

        Cmd::Join {
            tool,
            slug,
            role,
            pool,
            delivery,
            max_concurrent,
            json,
        } => agent_cmd::cmd_join(
            &opts,
            agent_cmd::JoinArgs {
                tool,
                slug,
                role,
                pool,
                delivery,
                max_concurrent,
                json,
            },
        ),

        Cmd::Leave { handle } => agent_cmd::cmd_leave(&opts, handle.as_deref()),

        Cmd::Heartbeat {
            state,
            short_quota,
            long_quota,
            approval,
        } => agent_cmd::cmd_heartbeat(
            &opts,
            agent_cmd::HeartbeatArgs {
                state,
                short_quota,
                long_quota,
                approval,
            },
        ),

        Cmd::Next { ttl, json } => agent_cmd::cmd_next(&opts, ttl, json),

        Cmd::Wait {
            timeout,
            once,
            json,
        } => agent_cmd::cmd_wait(&opts, timeout, once, json),

        Cmd::Inbox { json } => agent_cmd::cmd_inbox(&opts, json),

        // -------------------------------------------------------------------
        // `estado serve` — the ONLY command that opens SQLite directly
        // -------------------------------------------------------------------
        Cmd::Install {
            claude,
            codex,
            antigravity,
            service,
            dry_run,
        } => install::run_install(true, claude, codex, antigravity, service, dry_run),

        Cmd::Uninstall {
            claude,
            codex,
            antigravity,
            service,
            dry_run,
        } => install::run_install(false, claude, codex, antigravity, service, dry_run),

        Cmd::Hook {
            agent,
            event,
            extra,
        } => {
            hook::run_hook(&agent, &event, &extra);
            Ok(())
        }

        Cmd::Serve {
            bind,
            tls_bind,
            public_url,
            db,
            web_dir,
            no_web,
            mode,
            tls,
            lan,
            qr,
            server_name,
            log_format,
            log_file,
        } => {
            init_server_tracing(&log_format, log_file.as_deref())?;
            let normalized_public_url = match public_url {
                Some(raw) => {
                    let trimmed = raw.trim().trim_end_matches('/').to_string();
                    let (parsed, _) = estado_client::v2::parse_server_url(&trimmed, None, true)
                        .map_err(|e| CliError::msg(format!("invalid --public-url '{raw}': {e}")))?;
                    Some((trimmed, parsed))
                }
                None => None,
            };
            let public_url_is_https = normalized_public_url
                .as_ref()
                .is_some_and(|(u, _)| u.starts_with("https://"));
            let webauthn_rp_id = normalized_public_url
                .as_ref()
                .map(|(_, p)| p.host.as_str())
                .filter(|h| !h.is_empty() && h.parse::<std::net::IpAddr>().is_err())
                .unwrap_or("localhost")
                .to_string();

            let dual_lan = lan || tls_bind.is_some() || (qr && !tls);
            let single_tls = !dual_lan && tls;
            let bind = bind.unwrap_or_else(|| "127.0.0.1:7421".to_string());
            let tls_bind = tls_bind.unwrap_or_else(|| "0.0.0.0:7422".to_string());

            let db_path = central_serve_db_path(db)?;
            let data_dir = db_path
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            let store = SqliteStorage::open(&db_path).map_err(|e| CliError::msg(e.to_string()))?;
            let existing_humans = store
                .list_principals(false)
                .map_err(|e| CliError::msg(e.to_string()))?
                .into_iter()
                .filter(|p| p.kind == PrincipalKind::Human)
                .count();

            let server_mode = match mode.as_str() {
                "team" => estado_server::ServerMode::Team,
                _ => estado_server::ServerMode::LocalSolo,
            };
            let web_status = if no_web {
                "disabled (--no-web)".to_string()
            } else if let Some(ref d) = web_dir {
                format!("dir {}", d.display())
            } else if estado_server::static_web::has_embedded_web_assets() {
                "embedded".to_string()
            } else {
                "none (build clients/app or pass --web-dir)".to_string()
            };

            let rt = tokio::runtime::Runtime::new().map_err(|e| CliError::msg(e.to_string()))?;
            let result: CliResult<()> = rt.block_on(async move {
                if dual_lan {
                    let http_listener = tokio::net::TcpListener::bind(&bind)
                        .await
                        .map_err(|e| CliError::msg(format!("bind {bind}: {e}")))?;
                    let http_addr = http_listener
                        .local_addr()
                        .map_err(|e| CliError::msg(format!("local_addr {bind}: {e}")))?;
                    let http_url = format!("http://{http_addr}");

                    let tls_bind_addr: std::net::SocketAddr = tls_bind.parse().map_err(|e| {
                        CliError::msg(format!(
                            "invalid --tls-bind socket address '{tls_bind}': {e}"
                        ))
                    })?;
                    let mut tls_opts =
                        estado_server::tls_serve::TlsServeOptions::new(tls_bind_addr, data_dir)
                            .with_mdns(!tls_bind_addr.ip().is_loopback());
                    if let Some(ref name) = server_name {
                        tls_opts = tls_opts.with_server_name(name.clone());
                    }
                    let prepared = estado_server::tls_serve::PreparedTlsServer::bind(tls_opts)
                        .await
                        .map_err(|e| CliError::msg(e.to_string()))?;
                    let setup = prepared.setup().clone();

                    let public_base_url = normalized_public_url
                        .as_ref()
                        .map(|(u, _)| u.clone())
                        .unwrap_or_else(|| http_url.clone());

                    let mut allowed_origins = Vec::new();
                    push_unique_origin(&mut allowed_origins, public_base_url.clone());
                    push_unique_origin(&mut allowed_origins, http_url.clone());
                    let http_port = http_addr.port();
                    for candidate in [
                        format!("http://127.0.0.1:{http_port}"),
                        format!("http://localhost:{http_port}"),
                        format!("https://127.0.0.1:{http_port}"),
                        format!("https://localhost:{http_port}"),
                    ] {
                        push_unique_origin(&mut allowed_origins, candidate);
                    }
                    for u in &setup.urls {
                        push_unique_origin(&mut allowed_origins, u.clone());
                    }
                    let tls_port = setup.bind_addr.port();
                    for candidate in [
                        format!("https://127.0.0.1:{tls_port}"),
                        format!("https://localhost:{tls_port}"),
                    ] {
                        push_unique_origin(&mut allowed_origins, candidate);
                    }

                    let cfg = estado_server::ServerConfig {
                        mode: server_mode,
                        public_base_url: public_base_url.clone(),
                        allowed_origins,
                        webauthn_rp_id,
                        webauthn_rp_origin: public_base_url.clone(),
                        secure_cookies: public_url_is_https,
                        web_dist_dir: web_dir,
                        disable_web: no_web,
                        lan_tls_setup: Some(setup.clone()),
                        ..estado_server::ServerConfig::default()
                    };
                    let state = estado_server::AppState::new(std::sync::Arc::new(store), cfg);
                    let bootstrap_url =
                        stage_first_boot_admin_secret(&state, existing_humans, &public_base_url);

                    let workers =
                        estado_server::patrol_worker::spawn_background_workers(state.clone());
                    let revocations = std::sync::Arc::clone(&state.revocations);
                    let app = estado_server::build_router(state);

                    let primary_lan_url = setup
                        .urls
                        .iter()
                        .find(|u| {
                            let host = u
                                .strip_prefix("https://")
                                .and_then(|rest| rest.rsplit_once(':').map(|(h, _)| h))
                                .unwrap_or("");
                            !estado_client::v2::is_loopback_host(host)
                        })
                        .cloned()
                        .or_else(|| setup.urls.first().cloned())
                        .unwrap_or_else(|| format!("https://{}", setup.bind_addr));
                    let mdns_label = if !setup.bind_addr.ip().is_loopback() {
                        ", mDNS: _estado._tcp.local."
                    } else {
                        ""
                    };

                    println!(
                        "Estado server running (DB: {}, Web UI: {web_status})",
                        db_path.display()
                    );
                    println!("  Local Web UI & CLI: {http_url}");
                    println!(
                        "  LAN HTTPS (for Android/remote): {primary_lan_url} (TLS SHA-256: {}{mdns_label})",
                        setup.fingerprint
                    );
                    for u in &setup.urls {
                        if u != &primary_lan_url {
                            println!("  Additional HTTPS URL: {u}");
                        }
                    }
                    if let Some((ref pub_url, _)) = normalized_public_url {
                        println!("  Public URL: {pub_url}");
                    }
                    println!(
                        "  Android pairing: open Web UI -> Pair Mobile Device for a 1-scan QR code."
                    );
                    if qr {
                        println!(
                            "  Server identity / address QR (no 5-min pairing code; use Web UI -> Pair Mobile Device for 1-scan Android pairing):"
                        );
                        println!("  Server identity URL: {}", setup.pair_url);
                        println!("\n{}\n", setup.qr_ascii);
                    }
                    if let Some(url) = bootstrap_url {
                        println!("First-time Admin setup URL (5m single-use): {url}");
                    }

                    tracing::info!(
                        mode = %mode,
                        local_http_url = %http_url,
                        lan_https_url = %primary_lan_url,
                        public_url = ?normalized_public_url.as_ref().map(|(u, _)| u.as_str()),
                        db = %db_path.display(),
                        web_ui = %web_status,
                        "estado server started (dual LAN)"
                    );
                    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
                    tokio::spawn(async move {
                        wait_for_shutdown_signal().await;
                        let closed = revocations.shutdown_all();
                        workers.abort();
                        tracing::info!(
                            closed_streams = closed,
                            "shutting down estado server"
                        );
                        let _ = shutdown_tx.send(true);
                    });

                    estado_server::tls_serve::serve_dual(http_listener, prepared, app, shutdown_rx)
                        .await
                        .map_err(|e| CliError::msg(e.to_string()))
                } else if single_tls {
                    let bind_addr: std::net::SocketAddr = bind.parse().map_err(|e| {
                        CliError::msg(format!("invalid --bind socket address '{bind}': {e}"))
                    })?;
                    let enable_mdns = !bind_addr.ip().is_loopback();
                    let mut tls_opts =
                        estado_server::tls_serve::TlsServeOptions::new(bind_addr, data_dir)
                            .with_mdns(enable_mdns);
                    if let Some(ref name) = server_name {
                        tls_opts = tls_opts.with_server_name(name.clone());
                    }
                    let prepared = estado_server::tls_serve::PreparedTlsServer::bind(tls_opts)
                        .await
                        .map_err(|e| CliError::msg(e.to_string()))?;
                    let setup = prepared.setup().clone();
                    let primary_url = normalized_public_url
                        .as_ref()
                        .map(|(u, _)| u.clone())
                        .or_else(|| setup.urls.first().cloned())
                        .unwrap_or_else(|| format!("https://{}", setup.bind_addr));
                    let port = setup.bind_addr.port();
                    let mut allowed_origins = Vec::new();
                    push_unique_origin(&mut allowed_origins, primary_url.clone());
                    for u in &setup.urls {
                        push_unique_origin(&mut allowed_origins, u.clone());
                    }
                    for candidate in [
                        format!("https://127.0.0.1:{port}"),
                        format!("https://localhost:{port}"),
                        format!("http://127.0.0.1:{port}"),
                        format!("http://localhost:{port}"),
                    ] {
                        push_unique_origin(&mut allowed_origins, candidate);
                    }

                    let cfg = estado_server::ServerConfig {
                        mode: server_mode,
                        public_base_url: primary_url.clone(),
                        allowed_origins,
                        webauthn_rp_id,
                        webauthn_rp_origin: primary_url.clone(),
                        secure_cookies: true,
                        web_dist_dir: web_dir,
                        disable_web: no_web,
                        lan_tls_setup: Some(setup.clone()),
                        ..estado_server::ServerConfig::default()
                    };
                    let state = estado_server::AppState::new(std::sync::Arc::new(store), cfg);
                    let bootstrap_url =
                        stage_first_boot_admin_secret(&state, existing_humans, &primary_url);

                    let workers =
                        estado_server::patrol_worker::spawn_background_workers(state.clone());
                    let revocations = std::sync::Arc::clone(&state.revocations);
                    let app = estado_server::build_router(state);

                    println!(
                        "Estado server listening over HTTPS on {} (DB: {}, Web UI: {web_status})",
                        setup.bind_addr,
                        db_path.display()
                    );
                    for u in &setup.urls {
                        println!("  URL: {u}");
                    }
                    println!("  TLS SHA-256: {}", setup.fingerprint);
                    println!("  Server identity URL: {}", setup.pair_url);
                    if enable_mdns {
                        println!("  mDNS: advertising _estado._tcp.local.");
                    }
                    if qr {
                        println!("\n{}\n", setup.qr_ascii);
                    }
                    if let Some(url) = bootstrap_url {
                        println!("First-time Admin setup URL (5m single-use): {url}");
                    }

                    tracing::info!(
                        mode = %mode,
                        bind_addr = %setup.bind_addr,
                        primary_url = %primary_url,
                        db = %db_path.display(),
                        web_ui = %web_status,
                        "estado server started (TLS)"
                    );
                    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
                    tokio::spawn(async move {
                        wait_for_shutdown_signal().await;
                        let closed = revocations.shutdown_all();
                        workers.abort();
                        tracing::info!(
                            closed_streams = closed,
                            "shutting down estado server"
                        );
                        let _ = shutdown_tx.send(true);
                    });

                    prepared
                        .serve(app, shutdown_rx)
                        .await
                        .map_err(|e| CliError::msg(e.to_string()))
                } else {
                    let listener = tokio::net::TcpListener::bind(&bind)
                        .await
                        .map_err(|e| CliError::msg(format!("bind {bind}: {e}")))?;
                    let local_addr = listener
                        .local_addr()
                        .map_err(|e| CliError::msg(format!("local_addr {bind}: {e}")))?;
                    let local_http_url = format!("http://{local_addr}");
                    let public_base_url = normalized_public_url
                        .as_ref()
                        .map(|(u, _)| u.clone())
                        .unwrap_or_else(|| local_http_url.clone());

                    let mut allowed_origins = Vec::new();
                    push_unique_origin(&mut allowed_origins, public_base_url.clone());
                    push_unique_origin(&mut allowed_origins, local_http_url.clone());
                    let port = local_addr.port();
                    for candidate in [
                        format!("http://127.0.0.1:{port}"),
                        format!("http://localhost:{port}"),
                        format!("https://127.0.0.1:{port}"),
                        format!("https://localhost:{port}"),
                    ] {
                        push_unique_origin(&mut allowed_origins, candidate);
                    }

                    let cfg = estado_server::ServerConfig {
                        mode: server_mode,
                        public_base_url: public_base_url.clone(),
                        allowed_origins,
                        webauthn_rp_id,
                        webauthn_rp_origin: public_base_url.clone(),
                        secure_cookies: public_url_is_https,
                        web_dist_dir: web_dir,
                        disable_web: no_web,
                        lan_tls_setup: None,
                        ..estado_server::ServerConfig::default()
                    };
                    let state = estado_server::AppState::new(std::sync::Arc::new(store), cfg);
                    let bootstrap_url =
                        stage_first_boot_admin_secret(&state, existing_humans, &public_base_url);

                    let workers =
                        estado_server::patrol_worker::spawn_background_workers(state.clone());
                    let revocations = std::sync::Arc::clone(&state.revocations);
                    let app = estado_server::build_router(state);

                    println!(
                        "Estado server listening on {local_http_url} (DB: {}, Web UI: {web_status})",
                        db_path.display()
                    );
                    if let Some((ref pub_url, _)) = normalized_public_url {
                        println!("  Public URL: {pub_url}");
                    }
                    if let Some(url) = bootstrap_url {
                        println!("First-time Admin setup URL (5m single-use): {url}");
                    }

                    tracing::info!(
                        mode = %mode,
                        local_http_url = %local_http_url,
                        public_url = ?normalized_public_url.as_ref().map(|(u, _)| u.as_str()),
                        db = %db_path.display(),
                        web_ui = %web_status,
                        "estado server started"
                    );
                    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
                    tokio::spawn(async move {
                        wait_for_shutdown_signal().await;
                        let closed = revocations.shutdown_all();
                        workers.abort();
                        tracing::info!(
                            closed_streams = closed,
                            "shutting down estado server"
                        );
                        let _ = shutdown_tx.send(true);
                    });

                    let mut shutdown_wait = shutdown_rx.clone();
                    let mut serve_fut = std::pin::pin!(async {
                        axum::serve(listener, app)
                            .with_graceful_shutdown(async move {
                                while !*shutdown_wait.borrow() {
                                    if shutdown_wait.changed().await.is_err() {
                                        break;
                                    }
                                }
                            })
                            .await
                    });

                    tokio::select! {
                        res = &mut serve_fut => res.map_err(|e| CliError::msg(e.to_string())),
                        _ = async {
                            while !*shutdown_rx.borrow() {
                                if shutdown_rx.changed().await.is_err() {
                                    break;
                                }
                            }
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        } => Ok(()),
                    }
                }
            });
            rt.shutdown_timeout(std::time::Duration::from_secs(1));
            result
        }

        Cmd::Tui {
            refresh_secs,
            all,
            theme,
        } => tui::run_tui(&opts, refresh_secs, all, theme),
    }
}

#[derive(Clone)]
struct TeeLogWriter {
    file: std::sync::Arc<std::sync::Mutex<std::fs::File>>,
}

impl std::io::Write for TeeLogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        if let Ok(mut f) = self.file.lock() {
            let _ = f.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stderr().flush();
        if let Ok(mut f) = self.file.lock() {
            let _ = f.flush();
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for TeeLogWriter {
    type Writer = TeeLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Enable client-side structured tracing to `stderr` for non-`serve` commands ONLY when
/// `ESTADO_LOG` or `RUST_LOG` is explicitly set (keeps normal CLI / `--json` output clean).
fn init_cli_tracing_if_requested() {
    use tracing_subscriber::EnvFilter;

    let Some(spec) = std::env::var("ESTADO_LOG")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("RUST_LOG")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
    else {
        return;
    };
    let Ok(env_filter) = EnvFilter::try_new(&spec) else {
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .with_target(true)
        .compact()
        .try_init();
}

fn init_server_tracing(log_format: &str, log_file: Option<&Path>) -> CliResult<()> {
    use tracing_subscriber::EnvFilter;

    let default_directive = "estado_server=info,estado_cli=info,estado_storage_sqlite=info,estado_sync=info,estado_runner=info,warn";
    let env_filter = std::env::var("ESTADO_LOG")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("RUST_LOG")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .map(|spec| EnvFilter::try_new(&spec).unwrap_or_else(|_| EnvFilter::new(default_directive)))
        .unwrap_or_else(|| EnvFilter::new(default_directive));

    let tee = if let Some(path) = log_file {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                CliError::msg(format!("create log dir '{}': {e}", parent.display()))
            })?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| CliError::msg(format!("open --log-file '{}': {e}", path.display())))?;
        Some(TeeLogWriter {
            file: std::sync::Arc::new(std::sync::Mutex::new(file)),
        })
    } else {
        None
    };

    match (log_format.trim().to_ascii_lowercase().as_str(), tee) {
        ("compact", None) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(std::io::stderr)
                .with_target(true)
                .compact()
                .try_init();
            Ok(())
        }
        ("compact", Some(writer)) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(writer)
                .with_ansi(false)
                .with_target(true)
                .compact()
                .try_init();
            Ok(())
        }
        ("json", None) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(std::io::stderr)
                .with_target(true)
                .json()
                .try_init();
            Ok(())
        }
        ("json", Some(writer)) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(writer)
                .with_ansi(false)
                .with_target(true)
                .json()
                .try_init();
            Ok(())
        }
        (other, _) => Err(CliError::msg(format!(
            "invalid --log-format '{other}' (expected 'compact' or 'json')"
        ))),
    }
}

fn push_unique_origin(origins: &mut Vec<String>, candidate: String) {
    if !candidate.is_empty() && !origins.contains(&candidate) {
        origins.push(candidate);
    }
}

/// Hardened first-time setup: stage a 5-min single-use bootstrap secret ONLY when
/// no human principals exist yet (works in both `local_solo` and `team` modes).
fn stage_first_boot_admin_secret(
    state: &estado_server::AppState,
    existing_humans: usize,
    public_base_url: &str,
) -> Option<String> {
    if existing_humans > 0 {
        return None;
    }
    let (raw_secret, secret_hash) = estado_server::tokens::mint_opaque_secret(32);
    let expires_at_ms = clock::now_ms().saturating_add(5 * 60 * 1000);
    {
        let mut guard = state
            .bootstrap_secret
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some((secret_hash, expires_at_ms));
    }
    Some(format!(
        "{}/bootstrap#secret={raw_secret}",
        public_base_url.trim_end_matches('/')
    ))
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn render_export_jsonl(
    ov: &ProjectOverviewWire,
    questions: &[Question],
    decisions: &[Decision],
) -> CliResult<String> {
    let mut lines = Vec::new();
    lines.push(
        serde_json::to_string(&json!({ "kind": "project", "data": ov.project }))
            .map_err(|e| CliError::msg(e.to_string()))?,
    );
    for m in &ov.milestones {
        lines.push(
            serde_json::to_string(&json!({ "kind": "milestone", "data": m }))
                .map_err(|e| CliError::msg(e.to_string()))?,
        );
    }
    for e in &ov.epics {
        lines.push(
            serde_json::to_string(&json!({ "kind": "epic", "data": e }))
                .map_err(|e| CliError::msg(e.to_string()))?,
        );
    }
    for t in &ov.tasks {
        lines.push(
            serde_json::to_string(&json!({ "kind": "task", "data": t }))
                .map_err(|e| CliError::msg(e.to_string()))?,
        );
    }
    for q in questions {
        lines.push(
            serde_json::to_string(&json!({ "kind": "question", "data": q }))
                .map_err(|e| CliError::msg(e.to_string()))?,
        );
    }
    for d in decisions {
        lines.push(
            serde_json::to_string(&json!({ "kind": "decision", "data": d }))
                .map_err(|e| CliError::msg(e.to_string()))?,
        );
    }
    let mut out = lines.join("\n");
    out.push('\n');
    Ok(out)
}

fn render_export_markdown(
    ov: &ProjectOverviewWire,
    questions: &[Question],
    decisions: &[Decision],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(&mut out, "# {}\n", ov.project.name);
    if !ov.milestones.is_empty() {
        let _ = writeln!(&mut out, "## Milestones");
        for m in &ov.milestones {
            let _ = writeln!(
                &mut out,
                "- **{}** {} ({})",
                m.code(),
                m.title,
                m.status.as_str()
            );
        }
        out.push('\n');
    }
    if !ov.epics.is_empty() {
        let _ = writeln!(&mut out, "## Epics");
        for e in &ov.epics {
            let _ = writeln!(
                &mut out,
                "- **{}** {} ({})",
                e.code(),
                e.title,
                e.status.as_str()
            );
        }
        out.push('\n');
    }
    if !ov.tasks.is_empty() {
        let _ = writeln!(&mut out, "## Tasks");
        for t in &ov.tasks {
            let _ = writeln!(
                &mut out,
                "- **{}** [P{} · {} · {} {}%] {}",
                t.code,
                t.priority,
                t.size.as_str(),
                t.status.as_str(),
                t.effective_pct(),
                t.title
            );
        }
        out.push('\n');
    }
    if !questions.is_empty() {
        let _ = writeln!(&mut out, "## Questions");
        for q in questions {
            let _ = writeln!(
                &mut out,
                "- **{}** ({}) {}",
                q.code(),
                q.state.as_str(),
                q.title
            );
        }
        out.push('\n');
    }
    if !decisions.is_empty() {
        let _ = writeln!(&mut out, "## Decisions");
        for d in decisions {
            let _ = writeln!(&mut out, "- **{}** {}", d.code(), d.title);
        }
        out.push('\n');
    }
    out
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if !matches!(cli.cmd, Cmd::Serve { .. }) {
        init_cli_tracing_if_requested();
    }
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(exit_code = err.code, error = %err.message, "command failed");
            eprintln!("estado: {}", err.message);
            ExitCode::from(err.code)
        }
    }
}

#[allow(dead_code)]
fn _status_ref(_: TaskStatus) {}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn clap_definition_has_no_flag_collisions() {
        Cli::command().debug_assert();
    }

    #[test]
    fn ask_priority_defaults_to_quiet_p2() {
        assert_eq!(resolve_ask_priority(None, false).unwrap(), 2);
        assert_eq!(resolve_ask_priority(Some("P1"), false).unwrap(), 1);
        assert_eq!(resolve_ask_priority(Some("p0"), false).unwrap(), 0);
    }

    #[test]
    fn ask_blocking_flag_is_alias_for_p0() {
        assert_eq!(resolve_ask_priority(None, true).unwrap(), 0);
        assert_eq!(resolve_ask_priority(Some("P0"), true).unwrap(), 0);
    }

    #[test]
    fn ask_blocking_flag_conflicts_with_non_p0_priority() {
        let err = resolve_ask_priority(Some("P2"), true).unwrap_err().message;
        assert!(err.contains("--blocking"), "{err}");
        assert!(err.contains("P0"), "{err}");
    }

    #[test]
    fn tui_theme_flag_parses_presets_and_lists_valid_names_on_error() {
        let cli = Cli::try_parse_from(["estado", "tui", "--theme", "Tokyo-Night", "--all"])
            .expect("--theme parses");
        match cli.cmd {
            Cmd::Tui { theme, all, .. } => {
                assert_eq!(theme, Some(tui::theme::Preset::TokyoNight));
                assert!(all);
            }
            _ => panic!("expected tui"),
        }
        let cli = Cli::try_parse_from(["estado", "tui"]).expect("no flag");
        assert!(matches!(cli.cmd, Cmd::Tui { theme: None, .. }));

        let err = Cli::try_parse_from(["estado", "tui", "--theme", "solarized"])
            .err()
            .expect("unknown theme rejected")
            .to_string();
        assert!(err.contains("solarized"), "{err}");
        for name in [
            "default",
            "light",
            "dracula",
            "tokyo-night",
            "catppuccin",
            "nord",
            "high-contrast",
        ] {
            assert!(err.contains(name), "{err} lacks {name}");
        }
    }

    #[test]
    fn serve_flags_parse_dual_lan_and_public_url() {
        let cli = Cli::try_parse_from([
            "estado",
            "serve",
            "--lan",
            "--bind",
            "127.0.0.1:7421",
            "--tls-bind",
            "0.0.0.0:7422",
            "--public-url",
            "https://estado.exe.xyz/",
            "--mode",
            "team",
            "--server-name",
            "studio-mac",
            "--log-format",
            "json",
            "--log-file",
            "/tmp/estado.log",
        ])
        .expect("serve flags should parse cleanly");

        match cli.cmd {
            Cmd::Serve {
                bind,
                tls_bind,
                public_url,
                mode,
                lan,
                tls,
                server_name,
                log_format,
                log_file,
                ..
            } => {
                assert_eq!(bind.as_deref(), Some("127.0.0.1:7421"));
                assert_eq!(tls_bind.as_deref(), Some("0.0.0.0:7422"));
                assert_eq!(public_url.as_deref(), Some("https://estado.exe.xyz/"));
                assert_eq!(mode, "team");
                assert!(lan);
                assert!(!tls);
                assert_eq!(server_name.as_deref(), Some("studio-mac"));
                assert_eq!(log_format, "json");
                assert_eq!(log_file, Some(PathBuf::from("/tmp/estado.log")));
            }
            _ => panic!("expected Cmd::Serve"),
        }
    }
}
