//! Declarative Harness & Quality Gate HTTP routes (Phase 4b / 81).
//!
//! Routes:
//! - `GET  /v1/harness/presets`
//! - `GET  /v1/projects/{project_id}/harness`
//! - `PUT  /v1/projects/{project_id}/harness/{layer}`
//! - `POST /v1/projects/{project_id}/tasks/{task_id}/submit-review`
//! - `GET  /v1/projects/{project_id}/tasks/{task_id}/gates`
//! - `POST /v1/projects/{project_id}/gates/{run_id}/verdict`
//! - `POST /v1/projects/{project_id}/gates/{run_id}/findings`
//! - `POST /v1/projects/{project_id}/gates/{run_id}/waive`
//! - `POST /v1/projects/{project_id}/tasks/{task_id}/retry-reset`

use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};
use crate::harness_store::{
    CallerIdentity, CompletionGateOutcome, GateFindingInput, GateFindingRecord, GateRunStatus,
    HarnessStore, RetryResetOutcome, StoredPolicyLayer, TaskGatesSnapshot, VerdictDecision,
    VerdictInput, VerdictOutcome, WaiveOutcome,
};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use estado_core::domain::PrincipalKind;
use estado_core::harness::{
    CompiledHarness, HarnessPolicySpec, HarnessPreset, PolicyLayer, compile_layered_policy,
    preset_policy, preset_policy_for_root, to_harness_yaml,
};
use estado_core::ids::{ProjectId, TaskId};
use estado_core::rbac::Action;
use estado_core::storage::Storage;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::str::FromStr;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/harness/presets", get(list_presets))
        .route(
            "/v1/projects/{project_id}/harness",
            get(get_project_harness),
        )
        .route(
            "/v1/projects/{project_id}/harness/{layer}",
            put(put_project_harness_layer),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/submit-review",
            post(submit_review),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/gates",
            get(get_task_gates),
        )
        .route(
            "/v1/projects/{project_id}/gates/{run_id}/verdict",
            post(submit_gate_verdict),
        )
        .route(
            "/v1/projects/{project_id}/gates/{run_id}/findings",
            post(record_gate_findings),
        )
        .route(
            "/v1/projects/{project_id}/gates/{run_id}/waive",
            post(waive_gate),
        )
        .route(
            "/v1/projects/{project_id}/tasks/{task_id}/retry-reset",
            post(reset_task_retry_cap),
        )
}

// ---------------------------------------------------------------------------
// Presets
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct PresetsQuery {
    project_id: Option<String>,
}

#[derive(Serialize)]
struct PresetEntry {
    id: &'static str,
    preset: &'static str,
    label: &'static str,
    description: &'static str,
    autonomous: bool,
    recommended: bool,
    yaml: String,
    policy: HarnessPolicySpec,
    spec: HarnessPolicySpec,
    compiled: CompiledHarness,
}

async fn list_presets(
    State(state): State<AppState>,
    Query(q): Query<PresetsQuery>,
) -> ApiResult<Json<Vec<PresetEntry>>> {
    let root_path: Option<std::path::PathBuf> = if let Some(pid) = q.project_id {
        let project_id = ProjectId(pid);
        state
            .blocking(move |store| {
                Ok(store
                    .get_project(&project_id)
                    .ok()
                    .and_then(|p| p.root_path)
                    .map(std::path::PathBuf::from))
            })
            .await?
    } else {
        None
    };

    let mut out = Vec::with_capacity(HarnessPreset::ALL.len());
    for &preset in HarnessPreset::ALL {
        let policy = preset_policy_for_root(preset, root_path.as_deref());
        let yaml = to_harness_yaml(&policy).map_err(ApiError::Internal)?;
        let compiled =
            compile_layered_policy(&[(PolicyLayer::ServerPreset, false, policy.clone())])
                .map_err(ApiError::Internal)?;
        out.push(PresetEntry {
            id: preset.as_str(),
            preset: preset.as_str(),
            label: preset.label(),
            description: preset.description(),
            autonomous: preset.is_autonomous(),
            recommended: preset.is_recommended(),
            yaml,
            spec: policy.clone(),
            policy,
            compiled,
        });
    }
    Ok(Json(out))
}

// ---------------------------------------------------------------------------
// Project Harness Policy Layers
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct ProjectHarnessResp {
    layers: Vec<StoredPolicyLayer>,
    compiled: CompiledHarness,
}

async fn get_project_harness(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(project_id): Path<String>,
) -> ApiResult<Json<ProjectHarnessResp>> {
    let pid = ProjectId(project_id);
    let resp = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let _ = store.get_project(&pid)?;
            let hstore = HarnessStore::open_for_storage(store.as_ref())?;
            let layers = hstore.list_policy_layers(&pid)?;
            let compiled = hstore.compile_project_harness(&pid)?;
            Ok(ProjectHarnessResp { layers, compiled })
        })
        .await?;
    Ok(Json(resp))
}

#[derive(Deserialize)]
struct PutHarnessLayerReq {
    yaml: Option<String>,
    preset: Option<HarnessPreset>,
    locked: Option<bool>,
    trusted_branch: Option<bool>,
    source: Option<String>,
}

#[derive(Serialize)]
struct PutHarnessLayerResp {
    layer: StoredPolicyLayer,
    compiled: CompiledHarness,
}

async fn put_project_harness_layer(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, layer_raw)): Path<(String, String)>,
    Json(req): Json<PutHarnessLayerReq>,
) -> ApiResult<Json<PutHarnessLayerResp>> {
    let pid = ProjectId(project_id);
    let layer = PolicyLayer::from_str(&layer_raw).map_err(ApiError::BadRequest)?;

    // Enforce untrusted worker-branch guard on `repo_yaml` (never dynamically apply from
    // an unmerged worker branch!).
    if layer == PolicyLayer::RepoYaml && req.trusted_branch == Some(false) {
        return Err(ApiError::Forbidden(
            "repo_yaml harness policy cannot be applied from an untrusted or unmerged worker branch"
                .into(),
        ));
    }

    let yaml_text = match (req.yaml, req.preset) {
        (Some(y), _) => y,
        (None, Some(preset)) => {
            to_harness_yaml(&preset_policy(preset)).map_err(ApiError::BadRequest)?
        }
        (None, None) => {
            return Err(ApiError::BadRequest(
                "request must specify either `yaml` or `preset`".into(),
            ));
        }
    };

    let locked = if layer == PolicyLayer::OrgBaseline {
        req.locked.unwrap_or(true)
    } else {
        false
    };
    let trusted_source = req.source.unwrap_or_else(|| match layer {
        PolicyLayer::OrgBaseline => "org_admin".into(),
        PolicyLayer::ServerPreset => "server_preset".into(),
        PolicyLayer::RepoYaml => "trusted_branch".into(),
        PolicyLayer::ProjectDb => "project_admin".into(),
    });
    let updated_by = auth.principal.id.clone();

    let resp = state
        .blocking(move |store| {
            let required_action = if layer == PolicyLayer::OrgBaseline {
                Action::ServerAdmin
            } else {
                Action::ManageProjectMembers
            };
            auth.authorize(store.as_ref(), Some(&pid), required_action)?;
            let _ = store.get_project(&pid)?;
            let hstore = HarnessStore::open_for_storage(store.as_ref())?;
            let (stored, compiled) = hstore.upsert_policy_layer(
                &pid,
                layer,
                locked,
                &yaml_text,
                &trusted_source,
                &updated_by,
            )?;
            Ok(PutHarnessLayerResp {
                layer: stored,
                compiled,
            })
        })
        .await?;

    Ok(Json(resp))
}

// ---------------------------------------------------------------------------
// Submit Review / Evaluate Task for Completion
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct SubmitReviewReq {
    commit_sha: String,
    #[serde(default)]
    files_touched: Vec<String>,
}

async fn submit_review(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(req): Json<SubmitReviewReq>,
) -> Result<Response, ApiError> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let actor = auth.actor_context();
    let notifier = state.inbox_notifier.clone();

    let outcome_or_paused = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WriteWorkItems)?;
            let project = store.get_project(&pid)?;
            if project.paused {
                let reason = project
                    .paused_reason
                    .unwrap_or_else(|| "emergency brake active".into());
                return Ok(Err(reason));
            }
            let caller = resolve_caller_identity(store.as_ref(), &auth, &pid)?;
            let hstore = HarnessStore::open_for_storage(store.as_ref())?;
            let outcome = hstore.evaluate_task_for_completion(
                store.as_ref(),
                &actor,
                &caller,
                &pid,
                &tid,
                &req.commit_sha,
                &req.files_touched,
            )?;
            Ok(Ok(outcome))
        })
        .await?;

    match outcome_or_paused {
        Err(reason) => Ok((
            StatusCode::LOCKED,
            Json(json!({
                "error": {
                    "code": "ERR_PAUSED",
                    "message": format!("project is paused: {reason}"),
                }
            })),
        )
            .into_response()),
        Ok(outcome) => {
            if let CompletionGateOutcome::EnteredReview {
                ref blocking_human_alerts,
                ..
            } = outcome
            {
                for item in blocking_human_alerts {
                    notifier.notify(&item.recipient_principal_id, item.id.clone());
                }
            }
            Ok((StatusCode::OK, Json(outcome)).into_response())
        }
    }
}

// ---------------------------------------------------------------------------
// Task Gates Snapshot
// ---------------------------------------------------------------------------

async fn get_task_gates(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
) -> ApiResult<Json<TaskGatesSnapshot>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let snapshot = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::ReadProject)?;
            let hstore = HarnessStore::open_for_storage(store.as_ref())?;
            hstore.get_task_gates_snapshot(store.as_ref(), &pid, &tid)
        })
        .await?;
    Ok(Json(snapshot))
}

// ---------------------------------------------------------------------------
// Gate Verdict
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct SubmitVerdictReq {
    commit_sha: String,
    verdict: VerdictDecision,
    note: Option<String>,
    ci_url: Option<String>,
    ci_passed: Option<bool>,
    merged: Option<bool>,
    pr_url: Option<String>,
    #[serde(default)]
    findings: Vec<GateFindingInput>,
}

async fn submit_gate_verdict(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, run_id)): Path<(String, String)>,
    Json(req): Json<SubmitVerdictReq>,
) -> ApiResult<Json<VerdictOutcome>> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();
    let notifier = state.inbox_notifier.clone();

    let outcome = state
        .blocking(move |store| {
            let hstore = HarnessStore::open_for_storage(store.as_ref())?;
            let Some(run) = hstore.get_gate_run(&run_id)? else {
                return Err(ApiError::NotFound(format!("gate run {run_id}")));
            };
            if run.project_id != pid {
                return Err(ApiError::NotFound(format!(
                    "gate run {run_id} not in project {}",
                    pid.0
                )));
            }

            let action = match run.gate_kind.as_str() {
                "human_approval" => Action::HumanApprovalSignOff,
                "independent_review" | "specialist_pipeline" => Action::SubmitReviewVerdict,
                _ => Action::WriteWorkItems,
            };
            auth.authorize(store.as_ref(), Some(&pid), action)?;
            let caller = resolve_caller_identity(store.as_ref(), &auth, &pid)?;

            hstore.submit_verdict(
                store.as_ref(),
                &actor,
                &caller,
                &pid,
                &run_id,
                VerdictInput {
                    expected_commit_sha: req.commit_sha,
                    verdict: req.verdict,
                    note: req.note,
                    ci_url: req.ci_url,
                    ci_passed: req.ci_passed,
                    merged: req.merged,
                    pr_url: req.pr_url,
                    findings: req.findings,
                },
            )
        })
        .await?;

    for item in &outcome.blocking_human_alerts {
        notifier.notify(&item.recipient_principal_id, item.id.clone());
    }

    Ok(Json(outcome))
}

// ---------------------------------------------------------------------------
// Specialist Findings (Idempotent)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RecordFindingsReq {
    commit_sha: String,
    findings: Vec<GateFindingInput>,
}

#[derive(Serialize)]
struct RecordFindingsResp {
    findings: Vec<GateFindingRecord>,
    spawned_subtask_ids: Vec<TaskId>,
}

async fn record_gate_findings(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, run_id)): Path<(String, String)>,
    Json(req): Json<RecordFindingsReq>,
) -> ApiResult<Json<RecordFindingsResp>> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();

    let resp = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::SubmitReviewVerdict)?;
            let hstore = HarnessStore::open_for_storage(store.as_ref())?;
            let Some(run) = hstore.get_gate_run(&run_id)? else {
                return Err(ApiError::NotFound(format!("gate run {run_id}")));
            };
            if run.project_id != pid {
                return Err(ApiError::NotFound(format!(
                    "gate run {run_id} not in project {}",
                    pid.0
                )));
            }
            if run.status == GateRunStatus::Stale || run.commit_sha != req.commit_sha.trim() {
                return Err(ApiError::Conflict(format!(
                    "gate run {run_id} is stale or commit_sha does not match {}",
                    run.commit_sha
                )));
            }
            let task = store.get_task(&run.task_id)?;
            let compiled = hstore.compile_project_harness(&pid)?;
            let rule = compiled.rules.iter().find(|r| r.id == run.rule_id);
            let (findings, spawned_subtask_ids) = hstore.record_findings(
                store.as_ref(),
                &actor,
                &pid,
                &run,
                rule,
                &task,
                &req.findings,
            )?;
            Ok(RecordFindingsResp {
                findings,
                spawned_subtask_ids,
            })
        })
        .await?;

    Ok(Json(resp))
}

// ---------------------------------------------------------------------------
// Waive Gate (`project_admin` human only)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct WaiveGateReq {
    reason: String,
}

async fn waive_gate(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, run_id)): Path<(String, String)>,
    Json(req): Json<WaiveGateReq>,
) -> ApiResult<Json<WaiveOutcome>> {
    let pid = ProjectId(project_id);
    let actor = auth.actor_context();

    let outcome = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::WaiveHarnessGate)?;
            let hstore = HarnessStore::open_for_storage(store.as_ref())?;
            hstore.waive_gate_run(store.as_ref(), &actor, &pid, &run_id, &req.reason)
        })
        .await?;

    Ok(Json(outcome))
}

// ---------------------------------------------------------------------------
// Max-Retry Loop Cap Reset (Human Only)
// ---------------------------------------------------------------------------

async fn reset_task_retry_cap(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((project_id, task_id)): Path<(String, String)>,
) -> ApiResult<Json<RetryResetOutcome>> {
    let pid = ProjectId(project_id);
    let tid = TaskId(task_id);
    let actor = auth.actor_context();

    let outcome = state
        .blocking(move |store| {
            auth.authorize(store.as_ref(), Some(&pid), Action::EmergencyPause)?;
            let hstore = HarnessStore::open_for_storage(store.as_ref())?;
            hstore.reset_retry_cap(store.as_ref(), &actor, &pid, &tid)
        })
        .await?;

    Ok(Json(outcome))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn resolve_caller_identity(
    storage: &dyn Storage,
    auth: &AuthContext,
    project_id: &ProjectId,
) -> ApiResult<CallerIdentity> {
    let owner_principal_id = auth
        .credential
        .owner_principal_id
        .clone()
        .or_else(|| auth.principal.owner_principal_id.clone());

    let project_role = if auth.is_human() {
        storage
            .get_membership(project_id, &auth.principal.id)?
            .map(|m| m.role)
    } else {
        None
    };

    let (session_id, tool) = if auth.principal.kind == PrincipalKind::Agent {
        let pa = storage.get_project_agent(project_id, &auth.principal.id)?;
        let sess = auth
            .credential
            .session_id
            .clone()
            .or_else(|| pa.as_ref().and_then(|a| a.session_id.clone()));
        let tool = pa.and_then(|a| a.tool);
        (sess, tool)
    } else {
        (auth.credential.session_id.clone(), None)
    };

    Ok(CallerIdentity {
        principal_id: auth.principal.id.clone(),
        principal_kind: auth.principal.kind,
        owner_principal_id,
        credential_id: Some(auth.credential.id.clone()),
        session_id,
        tool,
        project_role,
    })
}
