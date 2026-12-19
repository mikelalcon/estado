//! First-class Artifacts (`A#`) REST API: CRUD, revision history, secret redaction,
//! and human approval sign-off (#154).

use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use estado_core::clock;
use estado_core::domain::{
    Approval, ApprovalVerdict, Artifact, ArtifactKind, ArtifactRevision, ArtifactStatus, EntityKind,
};
use estado_core::identity::InboxTier;
use estado_core::ids::{
    ArtifactCode, ArtifactId, DecisionCode, EpicCode, MilestoneCode, PrincipalId, ProjectId,
    QuestionCode, TaskCode,
};
use estado_core::rbac::Action;
use estado_core::storage::{
    ArtifactFilter, CreateArtifactInput, EnqueueInboxInput, RecordApprovalInput, Storage,
    UpdateArtifactPatch,
};
use estado_sync::redactor::redact_secrets;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::str::FromStr;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/projects/{project_id}/artifacts",
            get(list_artifacts).post(create_artifact),
        )
        .route(
            "/v1/projects/{project_id}/artifacts/{artifact_ref}",
            get(get_artifact)
                .patch(update_artifact)
                .delete(delete_artifact),
        )
        .route(
            "/v1/projects/{project_id}/artifacts/{artifact_ref}/revisions",
            get(list_revisions),
        )
        .route(
            "/v1/projects/{project_id}/artifacts/{artifact_ref}/approve",
            post(approve_artifact),
        )
}

#[derive(Serialize)]
pub struct ArtifactView {
    #[serde(flatten)]
    pub artifact: Artifact,
    pub code: String,
    pub created_by_handle: Option<String>,
    pub updated_by_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redacted_count: Option<usize>,
}

#[derive(Serialize)]
pub struct ArtifactDetailView {
    #[serde(flatten)]
    pub artifact: Artifact,
    pub code: String,
    pub created_by_handle: Option<String>,
    pub updated_by_handle: Option<String>,
    pub approvals: Vec<Approval>,
    pub revisions: Vec<ArtifactRevision>,
}

fn resolve_artifact_ref(
    store: &dyn Storage,
    project_id: &ProjectId,
    raw_ref: &str,
) -> ApiResult<Artifact> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty() {
        return Err(ApiError::BadRequest(
            "artifact reference cannot be empty".into(),
        ));
    }
    if trimmed.starts_with("art_") {
        let art = store.get_artifact(&ArtifactId(trimmed.to_string()))?;
        if art.project_id != *project_id {
            return Err(ApiError::NotFound(format!("artifact {trimmed}")));
        }
        return Ok(art);
    }
    if let Ok(code) = trimmed.parse::<ArtifactCode>() {
        return Ok(store.get_artifact_by_num(project_id, code.0)?);
    }
    if let Ok(num) = trimmed.parse::<u32>()
        && num >= 1
    {
        return Ok(store.get_artifact_by_num(project_id, num)?);
    }
    Err(ApiError::BadRequest(format!(
        "invalid artifact reference {trimmed:?}; expected A#, bare number, or art_... id"
    )))
}

fn handle_lookup(store: &dyn Storage) -> HashMap<PrincipalId, String> {
    store
        .list_principals(true)
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.id, p.handle))
        .collect()
}

fn to_view(
    artifact: Artifact,
    handles: &HashMap<PrincipalId, String>,
    redacted_count: Option<usize>,
) -> ArtifactView {
    let code = artifact.code();
    let created_by_handle = artifact
        .created_by
        .as_ref()
        .and_then(|id| handles.get(id).cloned());
    let updated_by_handle = artifact
        .updated_by
        .as_ref()
        .and_then(|id| handles.get(id).cloned());
    ArtifactView {
        artifact,
        code,
        created_by_handle,
        updated_by_handle,
        redacted_count,
    }
}

fn authorize_artifact_write(
    auth: &AuthContext,
    store: &dyn Storage,
    project_id: &ProjectId,
) -> ApiResult<()> {
    if auth
        .authorize(store, Some(project_id), Action::WriteWorkItems)
        .is_ok()
    {
        return Ok(());
    }
    auth.authorize(store, Some(project_id), Action::PublishInsights)
}

#[derive(Default, Deserialize)]
struct ListArtifactsQuery {
    kind: Option<String>,
    status: Option<String>,
    entity_kind: Option<String>,
    entity_id: Option<String>,
    task: Option<String>,
    #[serde(default)]
    include_deleted: bool,
}

async fn list_artifacts(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Query(q): Query<ListArtifactsQuery>,
) -> ApiResult<Json<Vec<ArtifactView>>> {
    let pid = ProjectId(project_id);
    let kind = q
        .kind
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ArtifactKind::from_str)
        .transpose()
        .map_err(ApiError::BadRequest)?;
    let status = q
        .status
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ArtifactStatus::from_str)
        .transpose()
        .map_err(ApiError::BadRequest)?;
    let entity_kind = q
        .entity_kind
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(EntityKind::from_str)
        .transpose()
        .map_err(ApiError::BadRequest)?;

    let out = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let mut filter = ArtifactFilter {
                kind,
                status,
                entity_kind,
                entity_id: q.entity_id.filter(|s| !s.trim().is_empty()),
                include_deleted: q.include_deleted,
            };
            if let Some(task_ref) = q.task.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let tid = resolve_task_id(store.as_ref(), &pid, task_ref)?;
                filter.entity_kind = Some(EntityKind::Task);
                filter.entity_id = Some(tid);
            }
            let handles = handle_lookup(store.as_ref());
            let arts = store.list_artifacts(&pid, &filter)?;
            Ok(arts
                .into_iter()
                .map(|a| to_view(a, &handles, None))
                .collect::<Vec<_>>())
        })
        .await?;

    Ok(Json(out))
}

#[derive(Deserialize)]
struct CreateArtifactReq {
    kind: String,
    #[serde(default)]
    status: Option<String>,
    title: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    content_md: String,
    #[serde(default)]
    mime_type: Option<String>,
    repo_path: Option<String>,
    external_url: Option<String>,
    entity_kind: Option<String>,
    entity_id: Option<String>,
    task_code: Option<String>,
    epic_code: Option<String>,
    milestone_code: Option<String>,
    decision_code: Option<String>,
    question_code: Option<String>,
    commit_sha: Option<String>,
    supersedes_artifact_id: Option<String>,
}

fn resolve_task_id(store: &dyn Storage, pid: &ProjectId, raw: &str) -> ApiResult<String> {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.starts_with("tsk_") {
        let task = store.get_task(&estado_core::ids::TaskId(trimmed.to_string()))?;
        if task.project_id != *pid {
            return Err(ApiError::NotFound(format!("task {trimmed}")));
        }
        return Ok(task.id.0);
    }
    let code: TaskCode = trimmed
        .parse()
        .map_err(|_| ApiError::BadRequest(format!("invalid task code {raw:?}")))?;
    let task = store
        .get_task_by_code(pid, &code.to_string())?
        .ok_or_else(|| ApiError::NotFound(format!("task {code}")))?;
    Ok(task.id.0)
}

fn resolve_linked_entity(
    store: &dyn Storage,
    pid: &ProjectId,
    req: &CreateArtifactReq,
) -> ApiResult<(Option<EntityKind>, Option<String>)> {
    if let Some(raw) = req
        .task_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok((
            Some(EntityKind::Task),
            Some(resolve_task_id(store, pid, raw)?),
        ));
    }
    if let Some(raw) = req
        .epic_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if raw.starts_with("epc_") {
            return Ok((Some(EntityKind::Epic), Some(raw.to_string())));
        }
        let code: EpicCode = raw
            .parse()
            .map_err(|_| ApiError::BadRequest(format!("invalid epic code {raw:?}")))?;
        let epic = store
            .list_epics(pid)?
            .into_iter()
            .find(|e| e.num == code.0)
            .ok_or_else(|| ApiError::NotFound(format!("epic {code}")))?;
        return Ok((Some(EntityKind::Epic), Some(epic.id.0)));
    }
    if let Some(raw) = req
        .milestone_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if raw.starts_with("ms_") {
            return Ok((Some(EntityKind::Milestone), Some(raw.to_string())));
        }
        let code: MilestoneCode = raw
            .parse()
            .map_err(|_| ApiError::BadRequest(format!("invalid milestone code {raw:?}")))?;
        let ms = store
            .list_milestones(pid)?
            .into_iter()
            .find(|m| m.num == code.0)
            .ok_or_else(|| ApiError::NotFound(format!("milestone {code}")))?;
        return Ok((Some(EntityKind::Milestone), Some(ms.id.0)));
    }
    if let Some(raw) = req
        .decision_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if raw.starts_with("dec_") {
            return Ok((Some(EntityKind::Decision), Some(raw.to_string())));
        }
        let code: DecisionCode = raw
            .parse()
            .map_err(|_| ApiError::BadRequest(format!("invalid decision code {raw:?}")))?;
        let dec = store
            .list_decisions(pid)?
            .into_iter()
            .find(|d| d.num == code.0)
            .ok_or_else(|| ApiError::NotFound(format!("decision {code}")))?;
        return Ok((Some(EntityKind::Decision), Some(dec.id.0)));
    }
    if let Some(raw) = req
        .question_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if raw.starts_with("qst_") {
            return Ok((Some(EntityKind::Question), Some(raw.to_string())));
        }
        let code: QuestionCode = raw
            .parse()
            .map_err(|_| ApiError::BadRequest(format!("invalid question code {raw:?}")))?;
        let q = store
            .list_questions(pid, None)?
            .into_iter()
            .find(|q| q.num == code.0)
            .ok_or_else(|| ApiError::NotFound(format!("question {code}")))?;
        return Ok((Some(EntityKind::Question), Some(q.id.0)));
    }
    match (&req.entity_kind, &req.entity_id) {
        (Some(k), Some(id)) if !k.trim().is_empty() && !id.trim().is_empty() => {
            let parsed = EntityKind::from_str(k.trim()).map_err(ApiError::BadRequest)?;
            Ok((Some(parsed), Some(id.trim().to_string())))
        }
        (None, None) => Ok((None, None)),
        _ => Err(ApiError::BadRequest(
            "entity_kind and entity_id must both be provided".into(),
        )),
    }
}

fn auto_summary(summary: &str, content_md: &str) -> String {
    let trimmed = summary.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    for line in content_md.lines() {
        let s = line.trim().trim_start_matches('#').trim();
        if !s.is_empty() && !s.starts_with("```") && !s.starts_with("---") {
            let mut out: String = s.chars().take(160).collect();
            if s.chars().count() > 160 {
                out.push('…');
            }
            return out;
        }
    }
    String::new()
}

async fn create_artifact(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
    Json(req): Json<CreateArtifactReq>,
) -> ApiResult<(StatusCode, Json<ArtifactView>)> {
    let pid = ProjectId(project_id);
    let kind = ArtifactKind::from_str(&req.kind).map_err(ApiError::BadRequest)?;
    let status = req
        .status
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ArtifactStatus::from_str)
        .transpose()
        .map_err(ApiError::BadRequest)?
        .unwrap_or(ArtifactStatus::Draft);

    let (redacted_title, mut report) = redact_secrets(&req.title);
    let (redacted_summary_raw, r2) = redact_secrets(&req.summary);
    report.merge(r2);
    let (redacted_content, r3) = redact_secrets(&req.content_md);
    report.merge(r3);
    let redacted_count = report.redacted_count;
    if redacted_count > 0 {
        tracing::warn!(
            project_id = %pid.0,
            redacted_count,
            "redacted secrets before persisting artifact"
        );
    }

    let summary = auto_summary(&redacted_summary_raw, &redacted_content);
    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();

    let (view, notifs) = state
        .blocking(move |store| {
            authorize_artifact_write(&auth, store.as_ref(), &pid)?;
            let (entity_kind, entity_id) = resolve_linked_entity(store.as_ref(), &pid, &req)?;
            let supersedes_artifact_id = match req
                .supersedes_artifact_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(r) => Some(resolve_artifact_ref(store.as_ref(), &pid, r)?.id),
                None => None,
            };

            let art = store.create_artifact(
                &actor,
                CreateArtifactInput {
                    project_id: pid.clone(),
                    kind,
                    status,
                    title: redacted_title,
                    summary,
                    content_md: redacted_content,
                    mime_type: req
                        .mime_type
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "text/markdown".into()),
                    repo_path: req.repo_path.filter(|s| !s.trim().is_empty()),
                    external_url: req.external_url.filter(|s| !s.trim().is_empty()),
                    entity_kind,
                    entity_id,
                    commit_sha: req.commit_sha.filter(|s| !s.trim().is_empty()),
                    supersedes_artifact_id,
                },
            )?;

            let mut notifs: Vec<(PrincipalId, String)> = Vec::new();
            if art.status == ArtifactStatus::InReview {
                let dedupe_key = format!("art:{}:review", art.id.0);
                for m in store.list_memberships(&pid)? {
                    if m.principal_id == actor.actor_principal_id {
                        continue;
                    }
                    if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                        project_id: pid.clone(),
                        recipient_principal_id: m.principal_id.clone(),
                        tier: InboxTier::ReadyFyi,
                        kind: "artifact.in_review".into(),
                        entity_kind: Some(EntityKind::Artifact),
                        entity_id: Some(art.id.0.clone()),
                        thread_id: None,
                        message_id: None,
                        payload: json!({
                            "artifact_id": art.id.0,
                            "code": art.code(),
                            "kind": art.kind.as_str(),
                            "title": art.title,
                            "summary": art.summary,
                            "author_handle": actor_handle,
                        }),
                        dedupe_key: Some(dedupe_key.clone()),
                    })? {
                        notifs.push((m.principal_id, item.id));
                    }
                }
            }

            let handles = handle_lookup(store.as_ref());
            let view = to_view(art, &handles, Some(redacted_count));
            Ok((view, notifs))
        })
        .await?;

    for (rid, item_id) in notifs {
        state.inbox_notifier.notify(&rid, item_id);
    }

    tracing::info!(
        project_id = %view.artifact.project_id.0,
        artifact_id = %view.artifact.id.0,
        code = %view.code,
        kind = %view.artifact.kind.as_str(),
        status = %view.artifact.status.as_str(),
        redacted_count,
        "artifact created"
    );

    Ok((StatusCode::CREATED, Json(view)))
}

async fn get_artifact(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, artifact_ref)): Path<(String, String)>,
) -> ApiResult<Json<ArtifactDetailView>> {
    let pid = ProjectId(project_id);
    let detail = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let art = resolve_artifact_ref(store.as_ref(), &pid, &artifact_ref)?;
            let handles = handle_lookup(store.as_ref());
            let approvals = store.list_approvals(&pid, EntityKind::Artifact, &art.id.0)?;
            let revisions = store.list_artifact_revisions(&art.id)?;
            let code = art.code();
            let created_by_handle = art
                .created_by
                .as_ref()
                .and_then(|id| handles.get(id).cloned());
            let updated_by_handle = art
                .updated_by
                .as_ref()
                .and_then(|id| handles.get(id).cloned());
            Ok(ArtifactDetailView {
                artifact: art,
                code,
                created_by_handle,
                updated_by_handle,
                approvals,
                revisions,
            })
        })
        .await?;
    Ok(Json(detail))
}

#[derive(Deserialize)]
struct UpdateArtifactReq {
    title: Option<String>,
    summary: Option<String>,
    content_md: Option<String>,
    mime_type: Option<String>,
    status: Option<String>,
    #[serde(default)]
    repo_path: Option<Option<String>>,
    #[serde(default)]
    external_url: Option<Option<String>>,
    #[serde(default)]
    commit_sha: Option<Option<String>>,
    expected_version: Option<i64>,
}

async fn update_artifact(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, artifact_ref)): Path<(String, String)>,
    Json(req): Json<UpdateArtifactReq>,
) -> ApiResult<Json<ArtifactView>> {
    let pid = ProjectId(project_id);
    let status = req
        .status
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ArtifactStatus::from_str)
        .transpose()
        .map_err(ApiError::BadRequest)?;

    let mut redacted_count = 0usize;
    let title = req.title.map(|t| {
        let (clean, r) = redact_secrets(&t);
        redacted_count += r.redacted_count;
        clean
    });
    let summary = req.summary.map(|s| {
        let (clean, r) = redact_secrets(&s);
        redacted_count += r.redacted_count;
        clean
    });
    let content_md = req.content_md.map(|c| {
        let (clean, r) = redact_secrets(&c);
        redacted_count += r.redacted_count;
        clean
    });
    if redacted_count > 0 {
        tracing::warn!(
            project_id = %pid.0,
            artifact_ref = %artifact_ref,
            redacted_count,
            "redacted secrets before updating artifact"
        );
    }

    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();

    let (view, notifs) = state
        .blocking(move |store| {
            authorize_artifact_write(&auth, store.as_ref(), &pid)?;
            let existing = resolve_artifact_ref(store.as_ref(), &pid, &artifact_ref)?;
            let prev_status = existing.status;
            let updated = store.update_artifact(
                &actor,
                &existing.id,
                UpdateArtifactPatch {
                    title,
                    summary,
                    content_md,
                    mime_type: req.mime_type,
                    status,
                    repo_path: req.repo_path,
                    external_url: req.external_url,
                    commit_sha: req.commit_sha,
                },
                req.expected_version,
            )?;

            let mut notifs: Vec<(PrincipalId, String)> = Vec::new();
            if prev_status != ArtifactStatus::InReview && updated.status == ArtifactStatus::InReview
            {
                let dedupe_key = format!("art:{}:review", updated.id.0);
                for m in store.list_memberships(&pid)? {
                    if m.principal_id == actor.actor_principal_id {
                        continue;
                    }
                    if let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                        project_id: pid.clone(),
                        recipient_principal_id: m.principal_id.clone(),
                        tier: InboxTier::ReadyFyi,
                        kind: "artifact.in_review".into(),
                        entity_kind: Some(EntityKind::Artifact),
                        entity_id: Some(updated.id.0.clone()),
                        thread_id: None,
                        message_id: None,
                        payload: json!({
                            "artifact_id": updated.id.0,
                            "code": updated.code(),
                            "kind": updated.kind.as_str(),
                            "title": updated.title,
                            "summary": updated.summary,
                            "author_handle": actor_handle,
                        }),
                        dedupe_key: Some(dedupe_key.clone()),
                    })? {
                        notifs.push((m.principal_id, item.id));
                    }
                }
            }

            let handles = handle_lookup(store.as_ref());
            let view = to_view(updated, &handles, Some(redacted_count));
            Ok((view, notifs))
        })
        .await?;

    for (rid, item_id) in notifs {
        state.inbox_notifier.notify(&rid, item_id);
    }

    Ok(Json(view))
}

async fn delete_artifact(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, artifact_ref)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    state
        .blocking(move |store| {
            authorize_artifact_write(&auth, store.as_ref(), &pid)?;
            let existing = resolve_artifact_ref(store.as_ref(), &pid, &artifact_ref)?;
            store.delete_artifact(&actor, &existing.id)?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_revisions(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, artifact_ref)): Path<(String, String)>,
) -> ApiResult<Json<Vec<ArtifactRevision>>> {
    let pid = ProjectId(project_id);
    let revs = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let existing = resolve_artifact_ref(store.as_ref(), &pid, &artifact_ref)?;
            Ok(store.list_artifact_revisions(&existing.id)?)
        })
        .await?;
    Ok(Json(revs))
}

#[derive(Default, Deserialize)]
struct ApproveArtifactReq {
    #[serde(default)]
    verdict: Option<String>,
    note: Option<String>,
    commit_sha: Option<String>,
}

#[derive(Serialize)]
struct ApproveArtifactResp {
    artifact: ArtifactView,
    approval: Approval,
}

async fn approve_artifact(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, artifact_ref)): Path<(String, String)>,
    body: Option<Json<ApproveArtifactReq>>,
) -> ApiResult<Json<ApproveArtifactResp>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let pid = ProjectId(project_id);
    let verdict = match req
        .verdict
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("approved") => ApprovalVerdict::Approved,
        Some("changes_requested") => ApprovalVerdict::ChangesRequested,
        Some("rejected") => ApprovalVerdict::Rejected,
        Some(other) => {
            return Err(ApiError::BadRequest(format!(
                "invalid verdict {other:?}; expected approved, changes_requested, or rejected"
            )));
        }
    };
    let next_status = match verdict {
        ApprovalVerdict::Approved => ArtifactStatus::Approved,
        ApprovalVerdict::ChangesRequested => ArtifactStatus::Draft,
        ApprovalVerdict::Rejected => ArtifactStatus::Archived,
        ApprovalVerdict::Pending => ArtifactStatus::InReview,
    };

    let actor = auth.actor_context();
    let actor_handle = auth.principal.handle.clone();
    let now_ms = clock::now_ms();

    let (resp, notifs) = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::HumanApprovalSignOff)?;
            let existing = resolve_artifact_ref(store.as_ref(), &pid, &artifact_ref)?;
            let approval = store.record_approval(
                &actor,
                RecordApprovalInput {
                    project_id: pid.clone(),
                    entity_kind: EntityKind::Artifact,
                    entity_id: existing.id.0.clone(),
                    verdict,
                    note: req.note.clone(),
                    commit_sha: req.commit_sha.or_else(|| existing.commit_sha.clone()),
                },
            )?;
            let updated = store.update_artifact(
                &actor,
                &existing.id,
                UpdateArtifactPatch {
                    status: Some(next_status),
                    ..Default::default()
                },
                None,
            )?;

            let mut notifs: Vec<(PrincipalId, String)> = Vec::new();
            let dedupe_key = format!("art:{}:review", updated.id.0);
            for m in store.list_memberships(&pid)? {
                if store.cancel_inbox_by_dedupe(&m.principal_id, &dedupe_key, now_ms)? > 0 {
                    notifs.push((m.principal_id, format!("cleared:{dedupe_key}")));
                }
            }
            if let Some(ref author_id) = updated.created_by
                && *author_id != actor.actor_principal_id
                && let Some(item) = store.enqueue_inbox_item(EnqueueInboxInput {
                    project_id: pid.clone(),
                    recipient_principal_id: author_id.clone(),
                    tier: InboxTier::ReadyFyi,
                    kind: "artifact.reviewed".into(),
                    entity_kind: Some(EntityKind::Artifact),
                    entity_id: Some(updated.id.0.clone()),
                    thread_id: None,
                    message_id: None,
                    payload: json!({
                        "artifact_id": updated.id.0,
                        "code": updated.code(),
                        "title": updated.title,
                        "verdict": verdict.as_str(),
                        "note": req.note,
                        "reviewer_handle": actor_handle,
                    }),
                    dedupe_key: None,
                })?
            {
                notifs.push((author_id.clone(), item.id));
            }

            let handles = handle_lookup(store.as_ref());
            let view = to_view(updated, &handles, None);
            Ok((
                ApproveArtifactResp {
                    artifact: view,
                    approval,
                },
                notifs,
            ))
        })
        .await?;

    for (rid, item_id) in notifs {
        state.inbox_notifier.notify(&rid, item_id);
    }

    tracing::info!(
        project_id = %resp.artifact.artifact.project_id.0,
        artifact_id = %resp.artifact.artifact.id.0,
        code = %resp.artifact.code,
        verdict = %resp.approval.verdict.as_str(),
        "artifact approval recorded"
    );

    Ok(Json(resp))
}
