//! Work hierarchy (Projects, Milestones, Epics, Tasks, Subtasks, Dependencies),
//! Context Capsules, Decisions, Emergency Brake (`pause`), Overview Metrics, and FTS5 Search routes.

use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use estado_core::domain::{
    CapsuleEntityKind, CodeMode, ContextCapsule, Decision, DecisionStatus, Epic, EventEnvelope,
    InboundTrustPolicy, Milestone, PrincipalKind, Project, QuestionState, SearchEntityKind,
    SearchHit, Task, TaskDependency, TaskSize, TaskStatus, TestStatus,
};
use estado_core::identity::{ProjectRole, ServerRole};
use estado_core::ids::{DecisionId, EpicId, MilestoneId, PrincipalId, ProjectId, TaskId};
use estado_core::metrics::{
    BurnupSeries, CriticalPath, EpicRollup, EtaBand, MilestoneRollup, NextDeliverable, TaskRollup,
    compute_burnup, compute_critical_path, compute_epic_rollup, compute_eta,
    compute_milestone_rollup, compute_task_rollup, pick_next_deliverable,
};
use estado_core::rbac::Action;
use estado_core::storage::{
    CheckpointInput, CreateDecisionInput, CreateEpicInput, CreateMilestoneInput,
    CreateProjectInput, CreateSubtaskInput, CreateTaskInput, TaskFilter, TaskTransition,
    UpdateEpicPatch, UpdateMilestonePatch, UpdateProjectPatch, UpdateTaskPatch, UpsertCapsuleInput,
};
use estado_core::v1_import::{
    V1ImportOptions, V1ImportSummary, V1LogPreview, import_v1_log_into_project, inspect_v1_log_file,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/projects", get(list_projects).post(create_project))
        .route("/v1/projects/inspect-folder", post(inspect_folder))
        .route(
            "/v1/projects/{project_id}",
            get(get_project)
                .patch(update_project)
                .delete(delete_project),
        )
        .route("/v1/projects/{project_id}/pause", post(set_project_paused))
        .route("/v1/projects/{project_id}/import-v1", post(import_v1_log))
        .route("/v1/projects/{project_id}/overview", get(project_overview))
        .route("/v1/projects/{project_id}/events", get(list_events))
        .route("/v1/projects/{project_id}/search", get(search_project))
        .route(
            "/v1/projects/{project_id}/milestones",
            get(list_milestones).post(create_milestone),
        )
        .route(
            "/v1/projects/{project_id}/milestones/{milestone_id}",
            patch(update_milestone),
        )
        .route(
            "/v1/projects/{project_id}/milestones/{milestone_id}/complete",
            post(complete_milestone),
        )
        .route(
            "/v1/projects/{project_id}/epics",
            get(list_epics).post(create_epic),
        )
        .route(
            "/v1/projects/{project_id}/epics/{epic_id}",
            patch(update_epic),
        )
        .route(
            "/v1/projects/{project_id}/epics/{epic_id}/move",
            post(move_epic_milestone),
        )
        .route(
            "/v1/projects/{project_id}/epics/{epic_id}/complete",
            post(complete_epic),
        )
        .route(
            "/v1/projects/{project_id}/tasks",
            get(list_tasks).post(create_task),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}",
            get(get_task).patch(update_task).delete(soft_delete_task),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/subtasks",
            post(create_subtask),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/transition",
            post(transition_task),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/complete",
            post(complete_task),
        )
        .route(
            "/v1/projects/{project_id}/dependencies",
            get(list_dependencies).post(add_dependency),
        )
        .route(
            "/v1/projects/{project_id}/dependencies/{task_id}/{depends_on_id}",
            delete(remove_dependency),
        )
        .route(
            "/v1/projects/{project_id}/capsules/{kind}/{entity_id}",
            get(get_capsule).put(upsert_capsule),
        )
        .route(
            "/v1/projects/{project_id}/capsules/{kind}/{entity_id}/checkpoint",
            post(record_checkpoint),
        )
        .route(
            "/v1/projects/{project_id}/decisions",
            get(list_decisions).post(create_decision),
        )
        .route(
            "/v1/projects/{project_id}/decisions/{decision_id}/supersede",
            post(supersede_decision),
        )
}

// ---------------------------------------------------------------------------
// Projects & Emergency Brake
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct ProjectWithSummary {
    #[serde(flatten)]
    project: Project,
    done_tasks: usize,
    total_tasks: usize,
    open_questions: usize,
}

fn summarize_project_counts(tasks: &[Task], open_questions: usize) -> (usize, usize, usize) {
    let active: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.deleted_at_ms.is_none() && t.status != TaskStatus::Cancelled)
        .collect();
    let parents_with_children: std::collections::HashSet<&TaskId> = active
        .iter()
        .filter_map(|t| t.parent_task_id.as_ref())
        .collect();
    let mut done = 0usize;
    let mut total = 0usize;
    for t in &active {
        if t.parent_task_id.is_none() && parents_with_children.contains(&t.id) {
            continue;
        }
        total += 1;
        if t.status == TaskStatus::Done {
            done += 1;
        }
    }
    (done, total, open_questions)
}

async fn list_projects(
    State(state): State<AppState>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<ProjectWithSummary>>> {
    let projects = state
        .blocking(move |store| {
            let all = store.list_projects()?;
            let visible: Vec<Project> = if auth.is_human() && auth.server_role == ServerRole::Admin
            {
                all
            } else {
                let effective_pid = match auth.principal.kind {
                    PrincipalKind::Human => auth.principal.id.clone(),
                    PrincipalKind::Agent => auth
                        .credential
                        .owner_principal_id
                        .clone()
                        .or_else(|| auth.principal.owner_principal_id.clone())
                        .unwrap_or_else(|| auth.principal.id.clone()),
                };
                let memberships = store.list_principal_memberships(&effective_pid)?;
                let allowed: std::collections::HashSet<&str> = memberships
                    .iter()
                    .map(|m| m.project_id.0.as_str())
                    .collect();
                all.into_iter()
                    .filter(|p| allowed.contains(p.id.0.as_str()))
                    .collect()
            };

            let mut out = Vec::with_capacity(visible.len());
            for project in visible {
                let tasks = store.list_tasks(&project.id, &TaskFilter::default())?;
                let open_q = store
                    .list_questions(&project.id, Some(QuestionState::Open))?
                    .len();
                let (done_tasks, total_tasks, open_questions) =
                    summarize_project_counts(&tasks, open_q);
                out.push(ProjectWithSummary {
                    project,
                    done_tasks,
                    total_tasks,
                    open_questions,
                });
            }
            Ok(out)
        })
        .await?;
    Ok(Json(projects))
}

#[derive(Deserialize)]
struct CreateProjectReq {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    root_path: Option<String>,
    #[serde(default)]
    git_remote: Option<String>,
    #[serde(default = "default_code_mode")]
    code_mode: CodeMode,
    #[serde(default = "default_trust_policy")]
    inbound_trust_policy: InboundTrustPolicy,
    #[serde(default)]
    import_v1_log: bool,
}

fn expand_tilde(raw: &str) -> std::path::PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return std::path::PathBuf::from(home).join(rest);
    }
    if trimmed == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return std::path::PathBuf::from(home);
    }
    std::path::PathBuf::from(trimmed)
}

#[derive(Deserialize)]
struct InspectFolderReq {
    path: String,
}

#[derive(Serialize)]
struct FolderInspectResponse {
    resolved_path: String,
    exists: bool,
    is_dir: bool,
    is_git_repo: bool,
    has_v1_log: bool,
    suggested_name: String,
    suggested_slug: String,
    detected_commands: Vec<String>,
    v1_preview: Option<V1LogPreview>,
}

async fn inspect_folder(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<InspectFolderReq>,
) -> ApiResult<Json<FolderInspectResponse>> {
    if !auth.is_human() {
        return Err(ApiError::Forbidden(
            "only human principals may inspect local folders".into(),
        ));
    }
    if state.config.mode != crate::state::ServerMode::LocalSolo
        && auth.server_role != ServerRole::Admin
    {
        return Err(ApiError::Forbidden(
            "folder inspection requires local solo mode or server admin".into(),
        ));
    }
    let raw = req.path.trim();
    if raw.is_empty() {
        return Err(ApiError::BadRequest("folder path is required".into()));
    }
    let expanded = expand_tilde(raw);
    let exists = expanded.exists();
    let is_dir = expanded.is_dir();
    let resolved = if is_dir {
        let canon = std::fs::canonicalize(&expanded).unwrap_or(expanded);
        estado_core::project::main_worktree_path(&canon)
    } else {
        expanded
    };
    let is_git_repo = is_dir && resolved.join(".git").exists();
    let v1_log_path = resolved.join(".estado").join("log");
    let has_v1_log = is_dir && v1_log_path.is_file();
    let v1_preview = if has_v1_log {
        inspect_v1_log_file(&v1_log_path).ok()
    } else {
        None
    };
    let suggested_name = estado_core::project::name(&resolved);
    let suggested_slug = estado_core::project::slugify(&suggested_name);
    let detected_commands = if is_dir {
        estado_core::harness::detect_stack_commands(&resolved)
    } else {
        Vec::new()
    };

    Ok(Json(FolderInspectResponse {
        resolved_path: resolved.display().to_string(),
        exists,
        is_dir,
        is_git_repo,
        has_v1_log,
        suggested_name,
        suggested_slug,
        detected_commands,
        v1_preview,
    }))
}

fn default_code_mode() -> CodeMode {
    CodeMode::LocalGit
}

fn default_trust_policy() -> InboundTrustPolicy {
    InboundTrustPolicy::ProjectMembersOnly
}

async fn create_project(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<CreateProjectReq>,
) -> ApiResult<(StatusCode, Json<Project>)> {
    if !auth.is_human() {
        return Err(ApiError::Forbidden(
            "only human principals may create projects".into(),
        ));
    }
    let resolved_root = match req
        .root_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let p = expand_tilde(raw);
            if !p.is_dir() {
                return Err(ApiError::BadRequest(format!(
                    "folder does not exist or is not a directory: {}",
                    p.display()
                )));
            }
            let canon = std::fs::canonicalize(&p).unwrap_or(p);
            Some(estado_core::project::main_worktree_path(&canon))
        }
        None => None,
    };

    let name = if !req.name.trim().is_empty() {
        req.name.trim().to_string()
    } else if let Some(ref root) = resolved_root {
        estado_core::project::name(root)
    } else {
        return Err(ApiError::BadRequest(
            "project name (or valid root_path) is required".into(),
        ));
    };
    let slug = if !req.slug.trim().is_empty() {
        estado_core::project::slugify(&req.slug)
    } else {
        estado_core::project::slugify(&name)
    };
    let git_remote = req
        .git_remote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            resolved_root
                .as_deref()
                .and_then(estado_core::git::origin_url)
        });
    let root_path_for_import = resolved_root.clone();
    let root_path_str = resolved_root.map(|p| p.display().to_string());
    let should_import_v1 = req.import_v1_log;

    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let creator_id = auth.principal.id.clone();
    let project = state
        .blocking(move |store| {
            let p = store.create_project(
                &actor,
                CreateProjectInput {
                    slug,
                    name,
                    description: req.description,
                    root_path: root_path_str,
                    git_remote,
                    code_mode: req.code_mode,
                    inbound_trust_policy: req.inbound_trust_policy,
                },
            )?;
            store.upsert_membership(&actor, &p.id, &creator_id, ProjectRole::ProjectAdmin)?;
            if should_import_v1 && let Some(ref root) = root_path_for_import {
                let v1_log = root.join(".estado").join("log");
                if v1_log.is_file() {
                    let summary = import_v1_log_into_project(
                        store.as_ref(),
                        &actor,
                        &p.id,
                        &v1_log,
                        &V1ImportOptions::default(),
                    )?;
                    tracing::info!(
                        project_id = %p.id.0,
                        tasks = summary.tasks_imported,
                        subtasks = summary.subtasks_imported,
                        questions = summary.questions_imported,
                        decisions = summary.decisions_imported,
                        skipped = summary.skipped_existing,
                        "v1 log imported during project creation"
                    );
                }
            }
            Ok(p)
        })
        .await?;
    tracing::info!(
        project_id = %project.id.0,
        slug = %project.slug,
        actor = %format!("@{actor_handle}"),
        import_v1_log = should_import_v1,
        "project created"
    );
    Ok((StatusCode::CREATED, Json(project)))
}

async fn import_v1_log(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    body: Option<Json<V1ImportOptions>>,
) -> ApiResult<Json<V1ImportSummary>> {
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let opts = body.map(|Json(o)| o).unwrap_or_default();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();

    let summary = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let proj = store.get_project(&pid)?;
            let Some(root_raw) = proj
                .root_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(ApiError::BadRequest(
                    "project has no local root_path configured".into(),
                ));
            };
            let v1_log = expand_tilde(root_raw).join(".estado").join("log");
            if !v1_log.is_file() {
                return Err(ApiError::NotFound(format!(
                    "no v1 .estado/log found at {}",
                    v1_log.display()
                )));
            }
            Ok(import_v1_log_into_project(
                store.as_ref(),
                &actor,
                &pid,
                &v1_log,
                &opts,
            )?)
        })
        .await?;
    tracing::info!(
        project_id = %pid_log,
        actor = %format!("@{actor_handle}"),
        tasks = summary.tasks_imported,
        subtasks = summary.subtasks_imported,
        questions = summary.questions_imported,
        decisions = summary.decisions_imported,
        skipped = summary.skipped_existing,
        "v1 log imported into project"
    );
    Ok(Json(summary))
}

async fn get_project(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Project>> {
    let pid = ProjectId(project_id);
    let proj = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.get_project(&pid)?)
        })
        .await?;
    Ok(Json(proj))
}

#[derive(Deserialize)]
struct UpdateProjectReq {
    #[serde(flatten)]
    patch: UpdateProjectPatch,
    expected_version: i64,
}

async fn update_project(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<UpdateProjectReq>,
) -> ApiResult<Json<Project>> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let proj = state
        .blocking(move |store| {
            let UpdateProjectPatch {
                ref name,
                ref description,
                ref git_remote,
                ref code_mode,
                ref patrol_interval_secs,
                ref inbound_trust_policy,
                ref max_gate_retries,
            } = req.patch;
            let description_only = description.is_some()
                && name.is_none()
                && git_remote.is_none()
                && code_mode.is_none()
                && patrol_interval_secs.is_none()
                && inbound_trust_policy.is_none()
                && max_gate_retries.is_none();
            let required_action = if description_only {
                Action::WriteWorkItems
            } else {
                Action::ManageProjectMembers
            };
            auth.authorize(store.as_ref(), Some(&pid), required_action)?;
            Ok(store.update_project(&actor, &pid, req.patch, req.expected_version)?)
        })
        .await?;
    Ok(Json(proj))
}

async fn delete_project(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let pid = ProjectId(project_id.clone());
    let pid_c = pid.clone();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let agent_pids = state
        .blocking(move |store| {
            // Strictly human `project_admin` only (`Action::ManageProjectMembers` denies agents & spawners).
            auth.authorize(store.as_ref(), Some(&pid_c), Action::ManageProjectMembers)?;
            let agents = store.list_project_agents(&pid_c, false)?;
            store.delete_project(&actor, &pid_c)?;
            Ok(agents
                .into_iter()
                .map(|a| a.principal_id)
                .collect::<Vec<_>>())
        })
        .await?;
    for agent_pid in &agent_pids {
        state.revocations.revoke_project_principal(&pid, agent_pid);
    }
    tracing::warn!(
        project_id = %project_id,
        actor = %format!("@{actor_handle}"),
        revoked_agents = agent_pids.len(),
        "project deleted"
    );
    Ok(Json(json!({ "deleted": true, "project_id": project_id })))
}

#[derive(Deserialize)]
struct PauseProjectReq {
    paused: bool,
    reason: Option<String>,
}

async fn set_project_paused(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<PauseProjectReq>,
) -> ApiResult<Json<Project>> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let reason_log = req.reason.clone();
    let proj = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::EmergencyPause)?;
            Ok(store.set_project_paused(&actor, &pid, req.paused, req.reason)?)
        })
        .await?;
    tracing::warn!(
        project_id = %proj.id.0,
        actor = %format!("@{actor_handle}"),
        paused = proj.paused,
        reason = ?reason_log,
        "project emergency pause updated"
    );
    Ok(Json(proj))
}

// ---------------------------------------------------------------------------
// Overview (Rollups, Deterministic Timekeeper, Burnup, Critical Path)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct OverviewMetrics {
    milestone_rollups: Vec<MilestoneRollup>,
    epic_rollups: Vec<EpicRollup>,
    task_rollups: Vec<TaskRollup>,
    eta_summary: EtaBand,
    burnup: BurnupSeries,
    critical_path: CriticalPath,
    next_deliverable: Option<NextDeliverable>,
}

#[derive(Serialize)]
struct ProjectOverviewResponse {
    project: Project,
    milestones: Vec<Milestone>,
    epics: Vec<Epic>,
    tasks: Vec<Task>,
    dependencies: Vec<TaskDependency>,
    metrics: OverviewMetrics,
    insights_count: usize,
}

async fn project_overview(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<ProjectOverviewResponse>> {
    let pid = ProjectId(project_id);
    let out = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let project = store.get_project(&pid)?;
            let milestones = store.list_milestones(&pid)?;
            let epics = store.list_epics(&pid)?;
            let tasks = store.list_tasks(&pid, &TaskFilter::default())?;
            let dependencies = store.list_dependencies(&pid)?;
            let open_questions = store.list_questions(&pid, Some(QuestionState::Open))?;
            let ledger = store.list_scope_ledger(&pid, None)?;
            let samples = store.list_completed_samples(&pid, 50)?;
            let active_agents = store.list_project_agents(&pid, true)?;

            let task_rollups: Vec<TaskRollup> = tasks
                .iter()
                .filter(|t| t.parent_task_id.is_none())
                .map(|t| compute_task_rollup(t, &tasks))
                .collect();
            let epic_rollups: Vec<EpicRollup> = epics
                .iter()
                .map(|e| compute_epic_rollup(e, &tasks, &open_questions))
                .collect();
            let milestone_rollups: Vec<MilestoneRollup> = milestones
                .iter()
                .map(|m| compute_milestone_rollup(m, &epics, &tasks))
                .collect();

            let scope_refs: Vec<&Task> = tasks.iter().collect();
            let active_workers = active_agents
                .iter()
                .filter(|a| !a.is_coordinator)
                .count()
                .max(1);
            let eta_summary = compute_eta(
                &scope_refs,
                &dependencies,
                &open_questions,
                active_workers,
                &samples,
            );
            let baseline_cutoff_ms = project.created_at_ms.saturating_add(3_600_000);
            let burnup = compute_burnup(&ledger, baseline_cutoff_ms);
            let critical_path = compute_critical_path(&scope_refs, &dependencies);
            let next_deliverable = pick_next_deliverable(&epics, &tasks, &open_questions);

            let insights_count = store
                .db_path()
                .and_then(|p| crate::analyst_store::AnalystStore::open(p).ok())
                .and_then(|a| a.count_reports(&pid.0).ok())
                .unwrap_or(0);

            Ok(ProjectOverviewResponse {
                project,
                milestones,
                epics,
                tasks,
                dependencies,
                metrics: OverviewMetrics {
                    milestone_rollups,
                    epic_rollups,
                    task_rollups,
                    eta_summary,
                    burnup,
                    critical_path,
                    next_deliverable,
                },
                insights_count,
            })
        })
        .await?;
    Ok(Json(out))
}

// ---------------------------------------------------------------------------
// Project Events Timeline
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct ListEventsQuery {
    #[serde(default)]
    since_seq: i64,
    limit: Option<usize>,
    order: Option<String>,
}

async fn list_events(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Query(query): Query<ListEventsQuery>,
) -> ApiResult<Json<Vec<EventEnvelope>>> {
    let pid = ProjectId(project_id);
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let descending = match query.order.as_deref().map(str::trim) {
        Some(o) if o.eq_ignore_ascii_case("desc") => true,
        Some(o) if o.eq_ignore_ascii_case("asc") => false,
        _ => query.since_seq <= 0,
    };
    let since_seq = query.since_seq.max(0);
    let events = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            if descending {
                Ok(store.list_events_desc(&pid, since_seq, limit)?)
            } else {
                Ok(store.list_events(&pid, since_seq, limit)?)
            }
        })
        .await?;
    Ok(Json(events))
}

// ---------------------------------------------------------------------------
// FTS5 Search
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    kind: Option<SearchEntityKind>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn search_project(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Vec<SearchHit>>> {
    let pid = ProjectId(project_id);
    let hits = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.search(
                &pid,
                &query.q,
                query.kind,
                query.limit.unwrap_or(25).clamp(1, 100),
                query.offset.unwrap_or(0),
            )?)
        })
        .await?;
    Ok(Json(hits))
}

// ---------------------------------------------------------------------------
// Milestones & Epics
// ---------------------------------------------------------------------------

async fn list_milestones(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<Milestone>>> {
    let pid = ProjectId(project_id);
    let ms = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_milestones(&pid)?)
        })
        .await?;
    Ok(Json(ms))
}

#[derive(Deserialize)]
struct CreateMilestoneReq {
    slug: String,
    title: String,
    #[serde(default)]
    description: String,
    target_date: Option<String>,
}

async fn create_milestone(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<CreateMilestoneReq>,
) -> ApiResult<(StatusCode, Json<Milestone>)> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let m = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.create_milestone(
                &actor,
                CreateMilestoneInput {
                    project_id: pid,
                    slug: req.slug,
                    title: req.title,
                    description: req.description,
                    target_date: req.target_date,
                },
            )?)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(m)))
}

#[derive(Deserialize)]
struct UpdateMilestoneReq {
    #[serde(flatten)]
    patch: UpdateMilestonePatch,
    expected_version: i64,
}

async fn update_milestone(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, milestone_id)): Path<(String, String)>,
    Json(req): Json<UpdateMilestoneReq>,
) -> ApiResult<Json<Milestone>> {
    let pid = ProjectId(project_id);
    let mid = MilestoneId(milestone_id);
    let actor = auth.actor_context();
    let m = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.update_milestone(&actor, &mid, req.patch, req.expected_version)?)
        })
        .await?;
    Ok(Json(m))
}

#[derive(Deserialize, Default)]
struct CompleteReq {
    #[serde(default)]
    force: bool,
    msg: Option<String>,
}

async fn complete_milestone(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, milestone_id)): Path<(String, String)>,
    body: Option<Json<CompleteReq>>,
) -> ApiResult<Json<Milestone>> {
    let pid = ProjectId(project_id);
    let mid = MilestoneId(milestone_id);
    let force = body.map(|b| b.force).unwrap_or(false);
    let actor = auth.actor_context();
    let m = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.complete_milestone(&actor, &mid, force)?)
        })
        .await?;
    Ok(Json(m))
}

async fn list_epics(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<Epic>>> {
    let pid = ProjectId(project_id);
    let epics = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_epics(&pid)?)
        })
        .await?;
    Ok(Json(epics))
}

#[derive(Deserialize)]
struct CreateEpicReq {
    milestone_id: Option<String>,
    title: String,
    #[serde(default)]
    outcome: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_prio")]
    priority: u8,
}

fn default_prio() -> u8 {
    2
}

async fn create_epic(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<CreateEpicReq>,
) -> ApiResult<(StatusCode, Json<Epic>)> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let epic = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.create_epic(
                &actor,
                CreateEpicInput {
                    project_id: pid,
                    milestone_id: req.milestone_id.map(MilestoneId),
                    title: req.title,
                    outcome: req.outcome,
                    description: req.description,
                    priority: req.priority,
                },
            )?)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(epic)))
}

#[derive(Deserialize)]
struct UpdateEpicReq {
    #[serde(flatten)]
    patch: UpdateEpicPatch,
    expected_version: i64,
}

async fn update_epic(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, epic_id)): Path<(String, String)>,
    Json(req): Json<UpdateEpicReq>,
) -> ApiResult<Json<Epic>> {
    let pid = ProjectId(project_id);
    let eid = EpicId(epic_id);
    let actor = auth.actor_context();
    let epic = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.update_epic(&actor, &eid, req.patch, req.expected_version)?)
        })
        .await?;
    Ok(Json(epic))
}

#[derive(Deserialize)]
struct MoveEpicReq {
    milestone_id: Option<String>,
}

async fn move_epic_milestone(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, epic_id)): Path<(String, String)>,
    Json(req): Json<MoveEpicReq>,
) -> ApiResult<Json<Epic>> {
    let pid = ProjectId(project_id);
    let eid = EpicId(epic_id);
    let actor = auth.actor_context();
    let epic = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.move_epic_milestone(&actor, &eid, req.milestone_id.map(MilestoneId))?)
        })
        .await?;
    Ok(Json(epic))
}

async fn complete_epic(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, epic_id)): Path<(String, String)>,
    body: Option<Json<CompleteReq>>,
) -> ApiResult<Json<Epic>> {
    let pid = ProjectId(project_id);
    let eid = EpicId(epic_id);
    let force = body.map(|b| b.force).unwrap_or(false);
    let actor = auth.actor_context();
    let epic = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.complete_epic(&actor, &eid, force)?)
        })
        .await?;
    Ok(Json(epic))
}

// ---------------------------------------------------------------------------
// Tasks, Subtasks, Transitions & Dependencies
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct ListTasksQuery {
    epic_id: Option<String>,
    milestone_id: Option<String>,
    parent_task_id: Option<String>,
    status: Option<TaskStatus>,
    #[serde(default)]
    include_deleted: bool,
}

async fn list_tasks(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Query(q): Query<ListTasksQuery>,
) -> ApiResult<Json<Vec<Task>>> {
    let pid = ProjectId(project_id);
    let filter = TaskFilter {
        epic_id: q.epic_id.map(EpicId),
        milestone_id: q.milestone_id.map(MilestoneId),
        parent_task_id: q.parent_task_id.map(TaskId),
        status: q.status,
        include_deleted: q.include_deleted,
    };
    let tasks = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_tasks(&pid, &filter)?)
        })
        .await?;
    Ok(Json(tasks))
}

#[derive(Deserialize)]
struct CreateTaskReq {
    epic_id: Option<String>,
    milestone_id: Option<String>,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_prio")]
    priority: u8,
    #[serde(default = "default_size")]
    size: TaskSize,
    #[serde(default)]
    area_tags: Vec<String>,
    assignee_principal_id: Option<String>,
}

fn default_size() -> TaskSize {
    TaskSize::M
}

async fn create_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<CreateTaskReq>,
) -> ApiResult<(StatusCode, Json<Task>)> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let task = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.create_task(
                &actor,
                CreateTaskInput {
                    project_id: pid,
                    epic_id: req.epic_id.map(EpicId),
                    milestone_id: req.milestone_id.map(MilestoneId),
                    title: req.title,
                    description: req.description,
                    priority: req.priority,
                    size: req.size,
                    area_tags: req.area_tags,
                    assignee_principal_id: req.assignee_principal_id.map(PrincipalId),
                },
            )?)
        })
        .await?;
    tracing::info!(
        project_id = %task.project_id.0,
        task_id = %task.id.0,
        code = %task.code,
        priority = task.priority,
        actor = %format!("@{actor_handle}"),
        "task created"
    );
    Ok((StatusCode::CREATED, Json(task)))
}

async fn create_subtask(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, parent_task_id)): Path<(String, String)>,
    Json(req): Json<CreateTaskReq>,
) -> ApiResult<(StatusCode, Json<Task>)> {
    let pid = ProjectId(project_id);
    let parent_id = TaskId(parent_task_id);
    let parent_id_log = parent_id.0.clone();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let task = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.create_subtask(
                &actor,
                CreateSubtaskInput {
                    project_id: pid,
                    parent_task_id: parent_id,
                    title: req.title,
                    description: req.description,
                    priority: req.priority,
                    size: req.size,
                    area_tags: req.area_tags,
                    assignee_principal_id: req.assignee_principal_id.map(PrincipalId),
                },
            )?)
        })
        .await?;
    tracing::info!(
        project_id = %task.project_id.0,
        task_id = %task.id.0,
        parent_task_id = %parent_id_log,
        code = %task.code,
        priority = task.priority,
        actor = %format!("@{actor_handle}"),
        "subtask created"
    );
    Ok((StatusCode::CREATED, Json(task)))
}

async fn get_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
) -> ApiResult<Json<Task>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let task = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let t = store.get_task(&tid)?;
            if t.project_id != pid {
                return Err(ApiError::NotFound(format!("task {}", tid.0)));
            }
            Ok(t)
        })
        .await?;
    Ok(Json(task))
}

#[derive(Deserialize)]
struct UpdateTaskReq {
    #[serde(flatten)]
    patch: UpdateTaskPatch,
    #[serde(default)]
    expected_version: Option<i64>,
}

async fn update_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(req): Json<UpdateTaskReq>,
) -> ApiResult<Json<Task>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let actor = auth.actor_context();
    let task = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let existing = store.get_task(&tid)?;
            if existing.project_id != pid {
                return Err(ApiError::NotFound(format!("task {}", tid.0)));
            }
            let expected = req.expected_version.unwrap_or(existing.version);
            Ok(store.update_task(&actor, &tid, req.patch, expected)?)
        })
        .await?;
    Ok(Json(task))
}

#[derive(Deserialize)]
struct TransitionTaskReq {
    transition: TaskTransition,
    expected_version: Option<i64>,
}

async fn transition_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(req): Json<TransitionTaskReq>,
) -> ApiResult<Json<Task>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let task = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.transition_task(&actor, &tid, req.transition, req.expected_version)?)
        })
        .await?;
    tracing::info!(
        project_id = %task.project_id.0,
        task_id = %task.id.0,
        code = %task.code,
        status = task.status.as_str(),
        actor = %format!("@{actor_handle}"),
        "task transitioned"
    );
    Ok(Json(task))
}

async fn complete_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
    body: Option<Json<CompleteReq>>,
) -> ApiResult<Json<Task>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let req = body.map(|b| b.0).unwrap_or_default();
    let force = req.force;
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let task = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.complete_task(&actor, &tid, req.msg, req.force)?)
        })
        .await?;
    tracing::info!(
        project_id = %task.project_id.0,
        task_id = %task.id.0,
        code = %task.code,
        status = task.status.as_str(),
        force,
        actor = %format!("@{actor_handle}"),
        "task completed"
    );
    Ok(Json(task))
}

async fn soft_delete_task(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    let pid = ProjectId(project_id);
    let pid_log = pid.0.clone();
    let tid = TaskId(task_id);
    let tid_log = tid.0.clone();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            store.soft_delete_task(&actor, &tid, None)?;
            Ok(())
        })
        .await?;
    tracing::info!(
        project_id = %pid_log,
        task_id = %tid_log,
        actor = %format!("@{actor_handle}"),
        "task deleted"
    );
    Ok(Json(json!({ "deleted": true })))
}

async fn list_dependencies(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<TaskDependency>>> {
    let pid = ProjectId(project_id);
    let deps = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_dependencies(&pid)?)
        })
        .await?;
    Ok(Json(deps))
}

#[derive(Deserialize)]
struct AddDepReq {
    task_id: String,
    depends_on_task_id: String,
}

async fn add_dependency(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<AddDepReq>,
) -> ApiResult<(StatusCode, Json<TaskDependency>)> {
    let pid = ProjectId(project_id);
    let tid = TaskId(req.task_id);
    let dep = TaskId(req.depends_on_task_id);
    let actor = auth.actor_context();
    let created = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.add_dependency(&actor, &tid, &dep)?)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn remove_dependency(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id, depends_on_id)): Path<(String, String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let dep = TaskId(depends_on_id);
    let actor = auth.actor_context();
    state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            store.remove_dependency(&actor, &tid, &dep)?;
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "removed": true })))
}

// ---------------------------------------------------------------------------
// Context Capsules & Decisions
// ---------------------------------------------------------------------------

fn parse_capsule_kind(raw: &str) -> ApiResult<CapsuleEntityKind> {
    raw.parse::<CapsuleEntityKind>()
        .map_err(|_| ApiError::BadRequest(format!("invalid capsule kind: {raw}")))
}

async fn get_capsule(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, kind, entity_id)): Path<(String, String, String)>,
) -> ApiResult<Json<Option<ContextCapsule>>> {
    let pid = ProjectId(project_id);
    let ek = parse_capsule_kind(&kind)?;
    let cap = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.get_capsule(ek, &entity_id)?)
        })
        .await?;
    Ok(Json(cap))
}

#[derive(Deserialize)]
struct UpsertCapsuleReq {
    goal: Option<String>,
    acceptance_criteria: Option<String>,
    plan_md: Option<String>,
    linked_decisions: Option<Vec<String>>,
    linked_questions: Option<Vec<String>>,
    expected_version: Option<i64>,
}

async fn upsert_capsule(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, kind, entity_id)): Path<(String, String, String)>,
    Json(req): Json<UpsertCapsuleReq>,
) -> ApiResult<Json<ContextCapsule>> {
    let pid = ProjectId(project_id);
    let ek = parse_capsule_kind(&kind)?;
    let actor = auth.actor_context();
    let cap = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.upsert_capsule(
                &actor,
                UpsertCapsuleInput {
                    project_id: pid,
                    entity_kind: ek,
                    entity_id,
                    goal: req.goal,
                    acceptance_criteria: req.acceptance_criteria,
                    plan_md: req.plan_md,
                    linked_decisions: req.linked_decisions,
                    linked_questions: req.linked_questions,
                },
                req.expected_version,
            )?)
        })
        .await?;
    Ok(Json(cap))
}

#[derive(Deserialize)]
struct RecordCheckpointReq {
    branch: Option<String>,
    commit_sha: Option<String>,
    pr_url: Option<String>,
    #[serde(default)]
    files_touched: Vec<String>,
    #[serde(default = "default_test_status")]
    test_status: TestStatus,
    test_summary: Option<String>,
    #[serde(default)]
    remaining_steps: Vec<String>,
    #[serde(default)]
    pitfalls: Vec<String>,
    #[serde(default)]
    note: String,
}

fn default_test_status() -> TestStatus {
    TestStatus::Unknown
}

async fn record_checkpoint(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, kind, entity_id)): Path<(String, String, String)>,
    Json(req): Json<RecordCheckpointReq>,
) -> ApiResult<Json<ContextCapsule>> {
    let pid = ProjectId(project_id);
    let ek = parse_capsule_kind(&kind)?;
    let actor = auth.actor_context();
    let cap = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.record_checkpoint(
                &actor,
                CheckpointInput {
                    project_id: pid,
                    entity_kind: ek,
                    entity_id,
                    branch: req.branch,
                    commit_sha: req.commit_sha,
                    pr_url: req.pr_url,
                    files_touched: req.files_touched,
                    test_status: req.test_status,
                    test_summary: req.test_summary,
                    remaining_steps: req.remaining_steps,
                    pitfalls: req.pitfalls,
                    note: req.note,
                },
            )?)
        })
        .await?;
    Ok(Json(cap))
}

async fn list_decisions(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Vec<Decision>>> {
    let pid = ProjectId(project_id);
    let decs = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            Ok(store.list_decisions(&pid)?)
        })
        .await?;
    Ok(Json(decs))
}

#[derive(Deserialize)]
struct CreateDecisionReq {
    question_id: Option<String>,
    task_id: Option<String>,
    epic_id: Option<String>,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    alternatives: Vec<String>,
    #[serde(default = "default_dec_status")]
    status: DecisionStatus,
}

fn default_dec_status() -> DecisionStatus {
    DecisionStatus::Accepted
}

async fn create_decision(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<CreateDecisionReq>,
) -> ApiResult<(StatusCode, Json<Decision>)> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let dec = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.create_decision(
                &actor,
                CreateDecisionInput {
                    project_id: pid,
                    question_id: req.question_id.map(estado_core::ids::QuestionId),
                    task_id: req.task_id.map(TaskId),
                    epic_id: req.epic_id.map(EpicId),
                    title: req.title,
                    body: req.body,
                    alternatives: req.alternatives,
                    status: req.status,
                },
            )?)
        })
        .await?;
    tracing::info!(
        project_id = %dec.project_id.0,
        decision_id = %dec.id.0,
        code = %dec.code(),
        status = dec.status.as_str(),
        actor = %format!("@{actor_handle}"),
        "decision created"
    );
    Ok((StatusCode::CREATED, Json(dec)))
}

#[derive(Deserialize)]
struct SupersedeDecisionReq {
    new_decision_id: String,
}

async fn supersede_decision(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, decision_id)): Path<(String, String)>,
    Json(req): Json<SupersedeDecisionReq>,
) -> ApiResult<Json<Decision>> {
    let pid = ProjectId(project_id);
    let old_id = DecisionId(decision_id);
    let new_id = DecisionId(req.new_decision_id);
    let new_id_log = new_id.0.clone();
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let dec = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            Ok(store.supersede_decision(&actor, &old_id, &new_id)?)
        })
        .await?;
    tracing::info!(
        project_id = %dec.project_id.0,
        decision_id = %dec.id.0,
        code = %dec.code(),
        superseded_by = %new_id_log,
        actor = %format!("@{actor_handle}"),
        "decision superseded"
    );
    Ok(Json(dec))
}
