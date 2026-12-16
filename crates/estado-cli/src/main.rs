//! Estado v2 CLI (local SQLite WAL + FTS5 + zero-friction local & remote BYOA agent verbs).

mod agent_cmd;

use clap::{Parser, Subcommand};
use estado_core::clock;
use estado_core::domain::{
    ActorContext, CapsuleEntityKind, CodeMode, DecisionStatus, InboundTrustPolicy, PrincipalKind,
    QuestionState, SearchEntityKind, TaskSize, TaskStatus, TestStatus,
};
use estado_core::ids::{EpicCode, MilestoneCode, QuestionCode, TaskCode};
use estado_core::metrics::{
    EtaBand, compute_burnup, compute_critical_path, compute_epic_rollup, compute_eta,
    compute_milestone_rollup, compute_task_rollup, pick_next_deliverable,
};
use estado_core::project;
use estado_core::registry;
use estado_core::storage::{
    AdminStore, AskQuestionInput, CapsuleStore, CheckpointInput, CollabStore, CreateDecisionInput,
    CreateEpicInput, CreateMilestoneInput, CreateProjectInput, CreateRoomInput, CreateSubtaskInput,
    CreateTaskInput, EnsurePrincipalInput, PostMessageInput, ProjectStore, SearchStore, TaskFilter,
    TaskTransition, WorkStore,
};
use estado_storage_sqlite::SqliteStorage;
use estado_storage_sqlite::search_admin::{snapshot_to_jsonl, snapshot_to_markdown};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "estado", version, about = "Estado v2 — collaborative project state for humans and AI agents")]
struct Cli {
    /// Project folder (any directory inside the project or linked worktree).
    #[arg(short = 'C', long, global = true)]
    dir: Option<PathBuf>,

    /// Acting principal handle (defaults to OS username in solo local mode).
    #[arg(long = "as", global = true)]
    actor: Option<String>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Initialize a clean Estado v2 SQLite database in `.estado/estado.db`.
    Init {
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "local_git")]
        code_mode: String,
        #[arg(long, default_value = "project_members_only")]
        trust: String,
        /// Allow initializing `.estado/estado.db` alongside a legacy v1 `.estado/log`.
        #[arg(long)]
        fresh: bool,
    },
    /// Attach an existing local folder/git repo to the central Estado v2 DB (`~/.estado/v2/estado.db`)
    /// without touching any v1 `.estado/log`.
    Attach {
        /// Folder path to attach (defaults to current directory or `-C`).
        path: Option<PathBuf>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long, default_value = "local_git")]
        code_mode: String,
        #[arg(long, default_value = "project_members_only")]
        trust: String,
        /// Import tasks, subtasks, questions & decisions from an existing v1 `.estado/log` (read-only & idempotent).
        #[arg(long)]
        import_v1: bool,
    },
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
    /// Record progress (0..=99%) on an active task.
    Progress {
        code: String,
        pct: u8,
        msg: String,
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
    /// Add a DAG dependency (`<TASK>` depends on `<DEPENDS_ON>`).
    Dep {
        task: String,
        depends_on: String,
    },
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
        #[arg(long)]
        blocking: bool,
    },
    /// Answer an open Question (`Q#`).
    Answer { code: String, summary: String },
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
    /// Manage project chat Rooms.
    Room {
        #[command(subcommand)]
        sub: RoomCmd,
    },
    /// Post a message to a room thread.
    Msg {
        room: String,
        text: String,
        #[arg(long, default_value = "Discussion")]
        thread_title: String,
    },
    /// Full-text FTS5 search across Epics, Tasks, Questions, Decisions, Capsules & Messages.
    Search {
        query: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Create a WAL-safe online SQLite backup (`VACUUM INTO` + `PRAGMA quick_check`).
    Backup { dest: PathBuf },
    /// Export project snapshot as `jsonl` or `markdown`.
    Export {
        #[arg(long, default_value = "jsonl")]
        format: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Emergency Brake: pause project dispatches/patrols/runners.
    Pause { reason: Option<String> },
    /// Release the Emergency Brake and resume project execution.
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
    /// Zero-setup local agent join: auto-picks a `<tool>-<animal>` handle and marks online in SQLite WAL.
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
    /// Sign off an active local agent and mark it offline.
    Leave {
        /// Optional agent handle or slug (defaults to active local session).
        handle: Option<String>,
    },
    /// One-line remote BYOA agent connect (saves `~/.estado/v2/remote.json` and verifies online heartbeat).
    Connect {
        #[arg(long)]
        server: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        token: String,
        #[arg(long, default_value = "push")]
        delivery: String,
    },
    /// Send an ephemeral online/quota/awaiting-approval telemetry heartbeat (local WAL or remote HTTP).
    Heartbeat {
        #[arg(long, default_value = "listening")]
        state: String,
        #[arg(long)]
        short_quota: Option<u8>,
        #[arg(long)]
        long_quota: Option<u8>,
        #[arg(long)]
        approval: Option<String>,
        #[arg(long)]
        remote: bool,
    },
    /// Atomically claim the next highest-priority eligible task (respecting pool consent & soft area-collision penalty).
    Next {
        #[arg(long, default_value_t = 180)]
        ttl: i64,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        remote: bool,
    },
    /// Reactive listener: auto-heartbeats every 45s and exits when an inbox wakeup arrives.
    Wait {
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long, default_value_t = 500)]
        poll_ms: u64,
        #[arg(long)]
        once: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        remote: bool,
    },
    /// Run the Estado v2 HTTP/SSE + Web PWA server (defaults to central `~/.estado/v2/estado.db`).
    Serve {
        #[arg(long, default_value = "127.0.0.1:7420")]
        bind: String,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        web_dir: Option<PathBuf>,
        #[arg(long, default_value = "local_solo")]
        mode: String,
    },
}

#[derive(Subcommand)]
enum SyncCmd {
    /// Show configured sync connectors for this project.
    Status,
    /// List quarantined untrusted inbound items (human-only air-gap).
    Quarantine,
    /// Dismiss a quarantined inbound item by ID.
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

fn parse_priority(s: &str) -> Result<u8, String> {
    let norm = s.trim().to_ascii_uppercase();
    let num = norm.strip_prefix('P').unwrap_or(&norm);
    let p: u8 = num
        .parse()
        .map_err(|_| format!("invalid priority {s:?} (expected P0..P3)"))?;
    if p > 3 {
        return Err(format!("invalid priority {s:?} (expected P0..P3)"));
    }
    Ok(p)
}

fn default_handle() -> String {
    let raw = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "owner".into());
    project::slugify(&raw)
}

fn central_v2_db_path() -> Result<PathBuf, String> {
    if let Ok(override_path) = std::env::var("ESTADO_V2_DB")
        && !override_path.trim().is_empty()
    {
        return Ok(PathBuf::from(override_path));
    }
    let home = registry::home()
        .ok_or_else(|| "could not determine HOME directory for ~/.estado/v2/estado.db".to_string())?;
    Ok(home.join(".estado").join("v2").join("estado.db"))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ProjectPointer {
    project_id: String,
    slug: String,
    name: String,
    db_path: String,
    root_path: String,
}

fn find_project_pointer(start: &Path) -> Option<ProjectPointer> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        let candidate = dir.join(".estado").join("project.json");
        if candidate.is_file()
            && let Ok(raw) = std::fs::read_to_string(&candidate)
            && let Ok(ptr) = serde_json::from_str::<ProjectPointer>(&raw)
        {
            return Some(ptr);
        }
        cur = dir.parent();
    }
    None
}

fn open_project(
    dir: Option<&Path>,
    actor_override: Option<&str>,
) -> Result<(SqliteStorage, estado_core::domain::Project, ActorContext), String> {
    let cwd = match dir {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let (store, proj) = if let Some(ptr) = find_project_pointer(&cwd) {
        let store = SqliteStorage::open(Path::new(&ptr.db_path)).map_err(|e| e.to_string())?;
        let proj = store
            .get_project(&estado_core::ids::ProjectId(ptr.project_id))
            .map_err(|e| e.to_string())?;
        (store, proj)
    } else if let Some(root) = {
        let home = registry::home();
        project::find_root(&cwd, home.as_deref())
    } {
        let store = SqliteStorage::open(&project::db_path(&root)).map_err(|e| e.to_string())?;
        let projects = store.list_projects().map_err(|e| e.to_string())?;
        let proj = projects
            .into_iter()
            .next()
            .ok_or_else(|| "database contains no projects".to_string())?;
        (store, proj)
    } else if let Ok(central_db) = central_v2_db_path()
        && let Some(found) = agent_cmd::find_project_in_central_db(&cwd, &central_db)?
    {
        found
    } else {
        return Err(
            "no Estado v2 project found for this folder; run `estado-v2 attach` or create it in the web UI"
                .to_string(),
        );
    };

    let handle = actor_override
        .map(|s| s.trim().trim_start_matches('@').to_ascii_lowercase())
        .unwrap_or_else(default_handle);
    let principal = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: handle.clone(),
            display_name: handle,
            owner_principal_id: None,
            color: Some("emerald".into()),
        })
        .map_err(|e| e.to_string())?;
    Ok((store, proj, ActorContext::human(principal.id)))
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

fn run(cli: Cli) -> Result<(), String> {
    match cli.cmd {
        Cmd::Init {
            name,
            code_mode,
            trust,
            fresh,
        } => {
            let cwd = match cli.dir {
                Some(p) => {
                    if !p.exists() {
                        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
                    }
                    p
                }
                None => std::env::current_dir().map_err(|e| e.to_string())?,
            };
            let cm: CodeMode = code_mode.parse()?;
            let tp: InboundTrustPolicy = trust.parse()?;
            let root = project::prepare_dir(&cwd, fresh).map_err(|e| e.to_string())?;
            let db = project::db_path(&root);
            let store = SqliteStorage::open(&db).map_err(|e| e.to_string())?;

            let handle = cli
                .actor
                .as_deref()
                .map(|s| s.trim().trim_start_matches('@').to_ascii_lowercase())
                .unwrap_or_else(default_handle);
            let owner = store
                .ensure_principal(EnsurePrincipalInput {
                    kind: PrincipalKind::Human,
                    handle: handle.clone(),
                    display_name: handle,
                    owner_principal_id: None,
                    color: Some("emerald".into()),
                })
                .map_err(|e| e.to_string())?;
            use estado_core::identity::{ProjectRole, ServerRole};
            use estado_core::storage::IdentityStore;
            let _ = store.set_principal_server_role(&owner.id, ServerRole::Admin);
            let actor = ActorContext::human(owner.id.clone());

            let proj_name = name.unwrap_or_else(|| project::name(&root));
            let slug = project::slugify(&proj_name);
            let proj = if let Some(existing) =
                store.get_project_by_slug(&slug).map_err(|e| e.to_string())?
            {
                existing
            } else {
                store
                    .create_project(
                        &actor,
                        CreateProjectInput {
                            slug,
                            name: proj_name,
                            description: String::new(),
                            root_path: Some(root.display().to_string()),
                            code_mode: cm,
                            inbound_trust_policy: tp,
                        },
                    )
                    .map_err(|e| e.to_string())?
            };
            store
                .upsert_membership(&actor, &proj.id, &owner.id, ProjectRole::ProjectAdmin)
                .map_err(|e| e.to_string())?;

            if let Some(home) = registry::home() {
                let _ = registry::add(&home, &root);
            }
            println!(
                "Initialized Estado v2 project '{}' ({}) at {}",
                proj.name,
                proj.slug,
                db.display()
            );
            Ok(())
        }
        Cmd::Attach {
            path,
            name,
            db,
            code_mode,
            trust,
            import_v1,
        } => {
            let target = match path.or(cli.dir) {
                Some(p) => p,
                None => std::env::current_dir().map_err(|e| e.to_string())?,
            };
            if !target.is_dir() {
                return Err(format!(
                    "folder does not exist or is not a directory: {}",
                    target.display()
                ));
            }
            let canon = std::fs::canonicalize(&target).unwrap_or(target);
            let root = project::main_worktree_path(&canon);
            let db_path = match db {
                Some(p) => p,
                None => central_v2_db_path()?,
            };
            let store = SqliteStorage::open(&db_path).map_err(|e| e.to_string())?;
            let cm: CodeMode = code_mode.parse()?;
            let tp: InboundTrustPolicy = trust.parse()?;

            let handle = cli
                .actor
                .as_deref()
                .map(|s| s.trim().trim_start_matches('@').to_ascii_lowercase())
                .unwrap_or_else(default_handle);
            let owner = store
                .ensure_principal(EnsurePrincipalInput {
                    kind: PrincipalKind::Human,
                    handle: handle.clone(),
                    display_name: handle,
                    owner_principal_id: None,
                    color: Some("emerald".into()),
                })
                .map_err(|e| e.to_string())?;
            use estado_core::identity::{ProjectRole, ServerRole};
            use estado_core::storage::IdentityStore;
            let _ = store.set_principal_server_role(&owner.id, ServerRole::Admin);
            let actor = ActorContext::human(owner.id.clone());

            let proj_name = name.unwrap_or_else(|| project::name(&root));
            let root_str = root.display().to_string();
            let slug = project::slugify(&proj_name);
            let existing = store
                .list_projects()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|p| p.root_path.as_deref() == Some(root_str.as_str()) || p.slug == slug);
            let proj = match existing {
                Some(p) => p,
                None => store
                    .create_project(
                        &actor,
                        CreateProjectInput {
                            slug,
                            name: proj_name,
                            description: String::new(),
                            root_path: Some(root_str.clone()),
                            code_mode: cm,
                            inbound_trust_policy: tp,
                        },
                    )
                    .map_err(|e| e.to_string())?,
            };
            store
                .upsert_membership(&actor, &proj.id, &owner.id, ProjectRole::ProjectAdmin)
                .map_err(|e| e.to_string())?;

            // Write lightweight `.estado/project.json` pointer without touching any v1 `.estado/log`.
            let estado_dir = root.join(".estado");
            std::fs::create_dir_all(&estado_dir).map_err(|e| e.to_string())?;
            let pointer = ProjectPointer {
                project_id: proj.id.0.clone(),
                slug: proj.slug.clone(),
                name: proj.name.clone(),
                db_path: db_path.display().to_string(),
                root_path: root_str.clone(),
            };
            let ptr_json = serde_json::to_string_pretty(&pointer).map_err(|e| e.to_string())?;
            std::fs::write(estado_dir.join("project.json"), ptr_json)
                .map_err(|e| e.to_string())?;

            let v1_log = estado_dir.join("log");
            let has_v1 = v1_log.is_file();
            println!(
                "Attached '{}' ({}) -> {} (DB: {}){}",
                proj.name,
                proj.slug,
                root_str,
                db_path.display(),
                if has_v1 {
                    " [v1 .estado/log untouched]"
                } else {
                    ""
                }
            );
            if import_v1 {
                if has_v1 {
                    let summary = estado_core::v1_import::import_v1_log_into_project(
                        &store,
                        &actor,
                        &proj.id,
                        &v1_log,
                        &estado_core::v1_import::V1ImportOptions::default(),
                    )
                    .map_err(|e| e.to_string())?;
                    println!(
                        "Imported v1 log: {} tasks, {} subtasks, {} questions, {} decisions ({} skipped)",
                        summary.tasks_imported,
                        summary.subtasks_imported,
                        summary.questions_imported,
                        summary.decisions_imported,
                        summary.skipped_existing
                    );
                } else {
                    println!("No v1 .estado/log found at {}; skipped import.", v1_log.display());
                }
            }
            Ok(())
        }
        Cmd::Status { json } => {
            let (store, proj, _) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let milestones = store.list_milestones(&proj.id).map_err(|e| e.to_string())?;
            let epics = store.list_epics(&proj.id).map_err(|e| e.to_string())?;
            let tasks = store
                .list_tasks(&proj.id, &TaskFilter::default())
                .map_err(|e| e.to_string())?;
            let deps = store.list_dependencies(&proj.id).map_err(|e| e.to_string())?;
            let questions = store.list_questions(&proj.id, None).map_err(|e| e.to_string())?;
            let samples = store
                .list_completed_samples(&proj.id, 50)
                .map_err(|e| e.to_string())?;
            let leases = store
                .list_active_leases(&proj.id, clock::now_ms())
                .map_err(|e| e.to_string())?;
            let ledger = store
                .list_scope_ledger(&proj.id, None)
                .map_err(|e| e.to_string())?;

            let ms_rollups: Vec<_> = milestones
                .iter()
                .map(|m| compute_milestone_rollup(m, &epics, &tasks))
                .collect();
            let epic_rollups: Vec<_> = epics
                .iter()
                .map(|e| compute_epic_rollup(e, &tasks, &questions))
                .collect();
            let top_refs: Vec<_> = tasks.iter().filter(|t| t.parent_task_id.is_none()).collect();
            let eta = compute_eta(&top_refs, &deps, &questions, leases.len(), &samples);
            let cp = compute_critical_path(&top_refs, &deps);
            let next_deliv = pick_next_deliverable(&epics, &tasks, &questions);
            let burnup = compute_burnup(&ledger, proj.created_at_ms + 3_600_000);

            if json {
                let out = serde_json::json!({
                    "project": proj,
                    "milestones": ms_rollups,
                    "epics": epic_rollups,
                    "eta": eta,
                    "critical_path": cp,
                    "next_deliverable": next_deliv,
                    "burnup": burnup,
                    "tasks": tasks,
                    "open_questions": questions.iter().filter(|q| q.state == QuestionState::Open).collect::<Vec<_>>(),
                });
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
                return Ok(());
            }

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

            let eta_str = match &eta {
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
                burnup.done_weight, burnup.total_weight, burnup.scope_added_weight
            );

            if let Some(d) = &next_deliv {
                println!(
                    "NEXT  {} {} — {} ({} task(s) left, {}%)",
                    d.code, d.title, d.outcome, d.remaining_tasks, d.pct
                );
            }
            if let Some(head) = &cp.bottleneck_head
                && let Some(t) = tasks.iter().find(|t| &t.id == head)
            {
                println!("CRIT  {} ({} · {}%)", t.code, t.title, t.effective_pct());
            }

            for m in &ms_rollups {
                println!(
                    "MS    {} {} — {}% ({}/{} tasks)",
                    m.code, m.title, m.pct, m.done_tasks, m.total_tasks
                );
            }
            for e in &epic_rollups {
                let ready = if e.ready_to_close { " [ready to close]" } else { "" };
                println!(
                    "EPIC  {} {} — {}% ({}/{} tasks){ready}",
                    e.code, e.title, e.pct, e.done_tasks, e.total_tasks
                );
            }

            let mut in_prog = Vec::new();
            let mut pending = Vec::new();
            let mut done = Vec::new();
            for t in tasks.iter().filter(|t| t.parent_task_id.is_none()) {
                let r = compute_task_rollup(t, &tasks);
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

            for q in questions.iter().filter(|q| q.state == QuestionState::Open) {
                let pick = match (&q.current_pick, q.current_pick_sure) {
                    (Some(p), Some(s)) => format!(" · PICK {p:?} ({s}%)"),
                    _ => String::new(),
                };
                println!("OPEN  {} [P{}] {}{pick}", q.code(), q.priority, q.title);
            }
            Ok(())
        }
        Cmd::Milestone { sub } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            match sub {
                MilestoneCmd::Add {
                    slug,
                    title,
                    target,
                } => {
                    let m = store
                        .create_milestone(
                            &actor,
                            CreateMilestoneInput {
                                project_id: proj.id,
                                slug,
                                title,
                                description: String::new(),
                                target_date: target,
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    println!("{}", m.code());
                }
                MilestoneCmd::Done { code, force } => {
                    let parsed: MilestoneCode = code.parse().map_err(|e: estado_core::ids::ParseIdError| e.to_string())?;
                    let all = store.list_milestones(&proj.id).map_err(|e| e.to_string())?;
                    let ms = all
                        .into_iter()
                        .find(|m| m.num == parsed.0)
                        .ok_or_else(|| format!("milestone {code} not found"))?;
                    store
                        .complete_milestone(&actor, &ms.id, force)
                        .map_err(|e| e.to_string())?;
                    println!("{} DONE", ms.code());
                }
            }
            Ok(())
        }
        Cmd::Epic { sub } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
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
                            let parsed: MilestoneCode = code.parse().map_err(|e: estado_core::ids::ParseIdError| e.to_string())?;
                            let ms = store
                                .list_milestones(&proj.id)
                                .map_err(|e| e.to_string())?
                                .into_iter()
                                .find(|m| m.num == parsed.0)
                                .ok_or_else(|| format!("milestone {code} not found"))?;
                            Some(ms.id)
                        }
                        None => None,
                    };
                    let e = store
                        .create_epic(
                            &actor,
                            CreateEpicInput {
                                project_id: proj.id,
                                milestone_id: ms_id,
                                title,
                                outcome,
                                description: String::new(),
                                priority: p,
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    println!("{}", e.code());
                }
                EpicCmd::Done { code, force } => {
                    let parsed: EpicCode = code.parse().map_err(|e: estado_core::ids::ParseIdError| e.to_string())?;
                    let epic = store
                        .list_epics(&proj.id)
                        .map_err(|e| e.to_string())?
                        .into_iter()
                        .find(|e| e.num == parsed.0)
                        .ok_or_else(|| format!("epic {code} not found"))?;
                    store
                        .complete_epic(&actor, &epic.id, force)
                        .map_err(|e| e.to_string())?;
                    println!("{} DONE", epic.code());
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
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let p = parse_priority(&priority)?;
            let sz: TaskSize = size.parse()?;

            if let Some(title) = second {
                let _: TaskCode = first.parse().map_err(|e: estado_core::ids::ParseIdError| e.to_string())?;
                let parent = store
                    .get_task_by_code(&proj.id, &first)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("parent task {first} not found"))?;
                let sub = store
                    .create_subtask(
                        &actor,
                        CreateSubtaskInput {
                            project_id: proj.id,
                            parent_task_id: parent.id,
                            title,
                            description: body,
                            priority: p,
                            size: sz,
                            area_tags: vec![],
                            assignee_principal_id: None,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                println!("{}", sub.code);
            } else {
                let epic_id = match epic {
                    Some(code) => {
                        let parsed: EpicCode = code.parse().map_err(|e: estado_core::ids::ParseIdError| e.to_string())?;
                        let ep = store
                            .list_epics(&proj.id)
                            .map_err(|e| e.to_string())?
                            .into_iter()
                            .find(|e| e.num == parsed.0)
                            .ok_or_else(|| format!("epic {code} not found"))?;
                        Some(ep.id)
                    }
                    None => None,
                };
                let ms_id = match milestone {
                    Some(code) => {
                        let parsed: MilestoneCode = code.parse().map_err(|e: estado_core::ids::ParseIdError| e.to_string())?;
                        let ms = store
                            .list_milestones(&proj.id)
                            .map_err(|e| e.to_string())?
                            .into_iter()
                            .find(|m| m.num == parsed.0)
                            .ok_or_else(|| format!("milestone {code} not found"))?;
                        Some(ms.id)
                    }
                    None => None,
                };
                let t = store
                    .create_task(
                        &actor,
                        CreateTaskInput {
                            project_id: proj.id,
                            epic_id,
                            milestone_id: ms_id,
                            title: first,
                            description: body,
                            priority: p,
                            size: sz,
                            area_tags: vec![],
                            assignee_principal_id: None,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                println!("{}", t.code);
            }
            Ok(())
        }
        Cmd::Start { code } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let t = store
                .get_task_by_code(&proj.id, &code)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task {code} not found"))?;
            store
                .transition_task(&actor, &t.id, TaskTransition::Start, None)
                .map_err(|e| e.to_string())?;
            println!("{} IN_PROGRESS", t.code);
            Ok(())
        }
        Cmd::Progress { code, pct, msg } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let t = store
                .get_task_by_code(&proj.id, &code)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task {code} not found"))?;
            let updated = store
                .transition_task(&actor, &t.id, TaskTransition::Progress { pct, msg }, None)
                .map_err(|e| e.to_string())?;
            println!("{} {}%", updated.code, updated.pct);
            Ok(())
        }
        Cmd::Stall { code, reason } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let t = store
                .get_task_by_code(&proj.id, &code)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task {code} not found"))?;
            let q_id = if let Ok(qc) = reason.parse::<QuestionCode>() {
                store
                    .list_questions(&proj.id, None)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|q| q.num == qc.0)
                    .map(|q| q.id)
            } else {
                None
            };
            store
                .transition_task(
                    &actor,
                    &t.id,
                    TaskTransition::Stall {
                        reason,
                        question_id: q_id,
                        stall_kind: None,
                    },
                    None,
                )
                .map_err(|e| e.to_string())?;
            println!("{} STALLED", t.code);
            Ok(())
        }
        Cmd::Done { code, msg, force } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let t = store
                .get_task_by_code(&proj.id, &code)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task {code} not found"))?;
            store
                .complete_task(&actor, &t.id, msg, force)
                .map_err(|e| e.to_string())?;
            println!("{} DONE 100%", t.code);
            Ok(())
        }
        Cmd::Dep { task, depends_on } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let t1 = store
                .get_task_by_code(&proj.id, &task)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task {task} not found"))?;
            let t2 = store
                .get_task_by_code(&proj.id, &depends_on)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task {depends_on} not found"))?;
            store
                .add_dependency(&actor, &t1.id, &t2.id)
                .map_err(|e| e.to_string())?;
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
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let t = store
                .get_task_by_code(&proj.id, &code)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task {code} not found"))?;
            let ts: TestStatus = tests.parse()?;
            let cap = store
                .record_checkpoint(
                    &actor,
                    CheckpointInput {
                        project_id: proj.id,
                        entity_kind: CapsuleEntityKind::Task,
                        entity_id: t.id.0,
                        branch,
                        commit_sha: sha,
                        pr_url: pr,
                        files_touched: vec![],
                        test_status: ts,
                        test_summary,
                        remaining_steps: remaining,
                        pitfalls: pitfall,
                        note,
                    },
                )
                .map_err(|e| e.to_string())?;
            println!(
                "{} CHECKPOINTED (v{}, tests={})",
                t.code,
                cap.version,
                cap.test_status.as_str()
            );
            Ok(())
        }
        Cmd::Resume { code } => {
            let (store, proj, _) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let t = store
                .get_task_by_code(&proj.id, &code)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task {code} not found"))?;
            let cap = store
                .get_capsule(CapsuleEntityKind::Task, &t.id.0)
                .map_err(|e| e.to_string())?;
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
            blocking,
        } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let task_id = match task {
                Some(c) => Some(
                    store
                        .get_task_by_code(&proj.id, &c)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("task {c} not found"))?
                        .id,
                ),
                None => None,
            };
            let pick_pair = pick.map(|p| (p, sure.unwrap_or(75)));
            let q = store
                .ask_question(
                    &actor,
                    AskQuestionInput {
                        project_id: proj.id,
                        task_id,
                        epic_id: None,
                        title,
                        why,
                        body,
                        options: vec![],
                        priority: if blocking { 1 } else { 2 },
                        blocking,
                        pick: pick_pair,
                    },
                )
                .map_err(|e| e.to_string())?;
            println!("{}", q.code());
            Ok(())
        }
        Cmd::Answer { code, summary } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let parsed: QuestionCode = code.parse().map_err(|e: estado_core::ids::ParseIdError| e.to_string())?;
            let q = store
                .list_questions(&proj.id, None)
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|q| q.num == parsed.0)
                .ok_or_else(|| format!("question {code} not found"))?;
            store
                .answer_question(&actor, &q.id, summary)
                .map_err(|e| e.to_string())?;
            println!("{} ANSWERED", q.code());
            Ok(())
        }
        Cmd::Decide {
            title,
            body,
            question,
            task,
            alt,
        } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let q_id = match question {
                Some(code) => {
                    let parsed: QuestionCode = code.parse().map_err(|e: estado_core::ids::ParseIdError| e.to_string())?;
                    Some(
                        store
                            .list_questions(&proj.id, None)
                            .map_err(|e| e.to_string())?
                            .into_iter()
                            .find(|q| q.num == parsed.0)
                            .ok_or_else(|| format!("question {code} not found"))?
                            .id,
                    )
                }
                None => None,
            };
            let t_id = match task {
                Some(c) => Some(
                    store
                        .get_task_by_code(&proj.id, &c)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("task {c} not found"))?
                        .id,
                ),
                None => None,
            };
            let d = store
                .create_decision(
                    &actor,
                    CreateDecisionInput {
                        project_id: proj.id,
                        question_id: q_id,
                        task_id: t_id,
                        epic_id: None,
                        title,
                        body,
                        alternatives: alt,
                        status: DecisionStatus::Accepted,
                    },
                )
                .map_err(|e| e.to_string())?;
            println!("{}", d.code());
            Ok(())
        }
        Cmd::Room { sub } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            match sub {
                RoomCmd::Add { slug, name, watch } => {
                    let r = store
                        .create_room(
                            &actor,
                            CreateRoomInput {
                                project_id: proj.id,
                                slug,
                                name,
                                description: String::new(),
                                coordinator_watch: watch,
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    println!("#{}", r.slug);
                }
                RoomCmd::List => {
                    for r in store.list_rooms(&proj.id).map_err(|e| e.to_string())? {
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
            thread_title,
        } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let slug = room.trim().trim_start_matches('#');
            let rm = store
                .list_rooms(&proj.id)
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|r| r.slug == slug)
                .ok_or_else(|| format!("room #{slug} not found"))?;
            let thread = store
                .create_room_thread(&actor, &proj.id, &rm.id, thread_title)
                .map_err(|e| e.to_string())?;
            let m = store
                .post_message(
                    &actor,
                    PostMessageInput {
                        project_id: proj.id,
                        thread_id: thread.id,
                        body: text,
                        mentions: vec![],
                        reply_to_message_id: None,
                        on_behalf_of_principal_id: None,
                    },
                )
                .map_err(|e| e.to_string())?;
            println!("{} posted in #{}", m.id, rm.slug);
            Ok(())
        }
        Cmd::Search { query, kind, limit } => {
            let (store, proj, _) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let k: Option<SearchEntityKind> = match kind {
                Some(s) => Some(s.parse()?),
                None => None,
            };
            let hits = store
                .search(&proj.id, &query, k, limit, 0)
                .map_err(|e| e.to_string())?;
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
        Cmd::Backup { dest } => {
            let (store, _, _) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let report = store.backup_to(&dest).map_err(|e| e.to_string())?;
            println!(
                "Backup written to {} ({} bytes, quick_check={})",
                report.dest_path, report.size_bytes, report.quick_check_ok
            );
            Ok(())
        }
        Cmd::Export { format, out } => {
            let (store, proj, _) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let snap = store.export_snapshot(&proj.id).map_err(|e| e.to_string())?;
            let rendered = match format.to_ascii_lowercase().as_str() {
                "jsonl" => snapshot_to_jsonl(&snap).map_err(|e| e.to_string())?,
                "markdown" | "md" => snapshot_to_markdown(&snap),
                other => return Err(format!("unsupported export format: {other:?}")),
            };
            if let Some(path) = out {
                std::fs::write(&path, rendered).map_err(|e| e.to_string())?;
                println!("Exported {} to {}", format, path.display());
            } else {
                print!("{rendered}");
            }
            Ok(())
        }
        Cmd::Pause { reason } => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            store
                .set_project_paused(&actor, &proj.id, true, reason)
                .map_err(|e| e.to_string())?;
            println!("PROJECT PAUSED");
            Ok(())
        }
        Cmd::Unpause => {
            let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            store
                .set_project_paused(&actor, &proj.id, false, None)
                .map_err(|e| e.to_string())?;
            println!("PROJECT RESUMED");
            Ok(())
        }
        Cmd::Sync { sub } => match sub {
            SyncCmd::Status => {
                let (store, proj, _) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
                let sync_store =
                    estado_sync::store::SyncStore::open(store.db_path()).map_err(|e| e.to_string())?;
                let connectors = sync_store
                    .list_connectors(&proj.id)
                    .map_err(|e| e.to_string())?;
                if connectors.is_empty() {
                    println!("No external sync connectors configured for {}.", proj.slug);
                } else {
                    for c in connectors {
                        println!(
                            "{} [{}] {} policy={} enabled={}",
                            c.id,
                            c.provider.as_str(),
                            c.name,
                            c.inbound_trust_policy.as_str(),
                            c.enabled
                        );
                    }
                }
                Ok(())
            }
            SyncCmd::Quarantine => {
                let (store, proj, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
                let sync_store =
                    estado_sync::store::SyncStore::open(store.db_path()).map_err(|e| e.to_string())?;
                let caller = estado_sync::store::CallerAuth::human(actor.actor_principal_id, None);
                let items = estado_sync::trust::list_quarantine_for_human(
                    &sync_store,
                    &caller,
                    &proj.id,
                    Some(estado_sync::store::QuarantineStatus::Pending),
                )
                    .map_err(|e| e.to_string())?;
                if items.is_empty() {
                    println!("Quarantine is empty.");
                } else {
                    for it in items {
                        println!(
                            "{} [{}] author={} ({}) reason={}",
                            it.id,
                            it.payload_kind,
                            it.external_author_handle.as_deref().unwrap_or("unknown"),
                            it.external_author_id,
                            it.reason
                        );
                    }
                }
                Ok(())
            }
            SyncCmd::Dismiss { id } => {
                let (store, _, actor) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
                let sync_store =
                    estado_sync::store::SyncStore::open(store.db_path()).map_err(|e| e.to_string())?;
                let caller = estado_sync::store::CallerAuth::human(actor.actor_principal_id, None);
                estado_sync::trust::dismiss_quarantine_item(&sync_store, &caller, &id)
                    .map_err(|e| e.to_string())?;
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
            let (_store, proj, _) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let mgr = estado_runner::WorktreeManager::default_home().map_err(|e| e.to_string())?;
            match sub {
                WorktreeCmd::List => {
                    let list = mgr.list_worktrees(&proj.id.0).map_err(|e| e.to_string())?;
                    if list.is_empty() {
                        println!("No managed worktrees for {}.", proj.slug);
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
                        cli.dir.as_deref().unwrap_or_else(|| Path::new(".")),
                    );
                    let rep = mgr
                        .prune_worktrees(&root, &proj.id.0, force_dirty)
                        .map_err(|e| e.to_string())?;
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
                    serde_json::to_string_pretty(&snippet).map_err(|e| e.to_string())?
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
                    .map_err(|e| format!("read {}: {e}", path.display()))?;
                let spec = estado_core::harness::parse_harness_yaml(&raw)?;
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
                let (store, proj, _) = open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
                let analyst_store = estado_server::analyst_store::AnalystStore::open(store.db_path())
                    .map_err(|e| e.to_string())?;
                let reports = analyst_store
                    .list_reports(&proj.id.0)
                    .map_err(|e| e.to_string())?;
                if reports.is_empty() {
                    println!("No analyst performance reports published for {}.", proj.slug);
                } else {
                    for r in reports {
                        println!(
                            "{} [{}] seq={} recs={} created_at={}",
                            r.id,
                            r.trigger_kind,
                            r.last_event_seq,
                            r.recommendations.len(),
                            clock::format_ms(r.created_at_ms)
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
        } => {
            let (store, proj, owner_actor) =
                open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            let owner_handle = cli
                .actor
                .as_deref()
                .map(|s| s.trim().trim_start_matches('@').to_ascii_lowercase())
                .unwrap_or_else(default_handle);
            agent_cmd::cmd_join(
                &store,
                &proj,
                &owner_actor,
                &owner_handle,
                agent_cmd::JoinArgs {
                    tool,
                    slug,
                    role,
                    pool,
                    delivery,
                    max_concurrent,
                    json,
                },
            )
        }
        Cmd::Leave { handle } => {
            let (store, proj, owner_actor) =
                open_project(cli.dir.as_deref(), cli.actor.as_deref())?;
            agent_cmd::cmd_leave(
                &store,
                &proj,
                &owner_actor,
                handle.as_deref().or(cli.actor.as_deref()),
            )
        }
        Cmd::Connect {
            server,
            project,
            token,
            delivery,
        } => agent_cmd::cmd_connect(server, project, token, delivery),
        Cmd::Heartbeat {
            state,
            short_quota,
            long_quota,
            approval,
            remote,
        } => {
            let local = if remote {
                None
            } else {
                open_project(cli.dir.as_deref(), None).ok()
            };
            let local_ref = local
                .as_ref()
                .map(|(s, p, _)| (s, p, cli.actor.as_deref()));
            agent_cmd::cmd_heartbeat(
                local_ref,
                agent_cmd::HeartbeatArgs {
                    state,
                    short_quota,
                    long_quota,
                    approval,
                    remote,
                },
            )
        }
        Cmd::Next { ttl, json, remote } => {
            let local = if remote {
                None
            } else {
                open_project(cli.dir.as_deref(), None).ok()
            };
            let local_ref = local
                .as_ref()
                .map(|(s, p, _)| (s, p, cli.actor.as_deref()));
            agent_cmd::cmd_next(local_ref, ttl, json, remote)
        }
        Cmd::Wait {
            timeout,
            poll_ms,
            once,
            json,
            remote,
        } => {
            let local = if remote {
                None
            } else {
                open_project(cli.dir.as_deref(), None).ok()
            };
            let local_ref = local
                .as_ref()
                .map(|(s, p, _)| (s, p, cli.actor.as_deref()));
            agent_cmd::cmd_wait(local_ref, timeout, poll_ms, once, json, remote)
        }
        Cmd::Serve {
            bind,
            db,
            web_dir,
            mode,
        } => {
            let db_path = if let Some(explicit_db) = db {
                explicit_db
            } else if let Some(dir) = cli.dir.as_deref() {
                if let Some(ptr) = find_project_pointer(dir) {
                    PathBuf::from(ptr.db_path)
                } else {
                    let local_db = project::db_path(dir);
                    if local_db.is_file() {
                        local_db
                    } else {
                        central_v2_db_path()?
                    }
                }
            } else {
                central_v2_db_path()?
            };
            let store = SqliteStorage::open(&db_path).map_err(|e| e.to_string())?;
            let server_mode = match mode.as_str() {
                "team" => estado_server::ServerMode::Team,
                _ => estado_server::ServerMode::LocalSolo,
            };
            let public_base_url = format!("http://{bind}");
            let mut allowed_origins = vec![public_base_url.clone()];
            if let Some(port) = bind.rsplit_once(':').map(|(_, p)| p) {
                allowed_origins.push(format!("http://127.0.0.1:{port}"));
                allowed_origins.push(format!("http://localhost:{port}"));
                allowed_origins.push(format!("https://127.0.0.1:{port}"));
                allowed_origins.push(format!("https://localhost:{port}"));
            }
            let cfg = estado_server::ServerConfig {
                mode: server_mode,
                public_base_url: public_base_url.clone(),
                allowed_origins,
                webauthn_rp_origin: public_base_url,
                web_dist_dir: web_dir,
                ..estado_server::ServerConfig::default()
            };
            let state = estado_server::AppState::new(std::sync::Arc::new(store), cfg);
            let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
            let result: Result<(), String> = rt.block_on(async move {
                let workers = estado_server::patrol_worker::spawn_background_workers(state.clone());
                let revocations = std::sync::Arc::clone(&state.revocations);
                let app = estado_server::build_router(state);
                let listener = tokio::net::TcpListener::bind(&bind)
                    .await
                    .map_err(|e| format!("bind {bind}: {e}"))?;
                println!(
                    "Estado v2 server listening on http://{bind} (DB: {})",
                    db_path.display()
                );

                let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
                tokio::spawn(async move {
                    #[cfg(unix)]
                    {
                        let mut sigterm = tokio::signal::unix::signal(
                            tokio::signal::unix::SignalKind::terminate(),
                        )
                        .ok();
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
                    let closed = revocations.shutdown_all();
                    workers.abort();
                    eprintln!("Shutting down Estado v2 server (closed {closed} live SSE stream(s))...");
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
                    res = &mut serve_fut => res.map_err(|e| e.to_string()),
                    _ = async {
                        while !*shutdown_rx.borrow() {
                            if shutdown_rx.changed().await.is_err() {
                                break;
                            }
                        }
                        // Cap graceful drain at 2s so keep-alive sockets never hang Ctrl+C.
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    } => Ok(()),
                }
            });
            rt.shutdown_timeout(std::time::Duration::from_secs(1));
            result
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("estado: {msg}");
            ExitCode::from(1)
        }
    }
}

#[allow(dead_code)]
fn _status_ref(_: TaskStatus) {}
