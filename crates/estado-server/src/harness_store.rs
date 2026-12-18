//! SQLite Harness Policy, Gate Runs, Findings, Waivers & Max-Retry Store (Phase 4b / 81).
//!
//! Opens the shared SQLite database (`storage.db_path()`) in WAL mode with `busy_timeout = 5000`
//! and keeps every write transaction short and non-overlapping with `Storage` calls.

use crate::error::{ApiError, ApiResult};
use estado_core::clock;
use estado_core::domain::{
    ActorContext, ApprovalVerdict, CapsuleEntityKind, EntityKind, PrincipalKind, Question, Task,
    TaskSize, TaskStatus,
};
use estado_core::error::StorageError;
use estado_core::harness::{
    CompiledHarness, GateKind, HarnessPolicySpec, HarnessRule, IndependenceLevel, MergeTrigger,
    PolicyLayer, compile_layered_policy, match_rules_for_task, parse_harness_yaml,
};
use estado_core::identity::{InboxItem, InboxTier, ProjectRole};
use estado_core::ids::{PrincipalId, ProjectId, TaskId};
use estado_core::storage::{
    AskQuestionInput, CreateSubtaskInput, EnqueueInboxInput, RecordApprovalInput, Storage,
    TaskTransition, UpdateTaskPatch,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::path::Path;
use std::str::FromStr;

// ---------------------------------------------------------------------------
// Domain Records & DTOs
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPolicyLayer {
    pub id: String,
    pub project_id: ProjectId,
    pub layer: PolicyLayer,
    pub locked: bool,
    pub yaml_text: String,
    pub trusted_source: String,
    pub updated_by: PrincipalId,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateRunStatus {
    Pending,
    Running,
    Passed,
    Failed,
    Stale,
    Waived,
}

impl GateRunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Stale => "stale",
            Self::Waived => "waived",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Passed | Self::Failed | Self::Stale | Self::Waived
        )
    }

    pub const fn is_satisfied(self) -> bool {
        matches!(self, Self::Passed | Self::Waived)
    }
}

impl FromStr for GateRunStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "passed" => Ok(Self::Passed),
            "failed" => Ok(Self::Failed),
            "stale" => Ok(Self::Stale),
            "waived" => Ok(Self::Waived),
            _ => Err(format!("invalid gate run status: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateRunRecord {
    pub id: String,
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub rule_id: String,
    pub gate_kind: String,
    pub commit_sha: String,
    pub review_cycle: u32,
    pub status: GateRunStatus,
    pub assigned_principal_id: Option<PrincipalId>,
    pub specialist_role: Option<String>,
    pub verdict_by: Option<PrincipalId>,
    pub verdict_note: Option<String>,
    pub ci_url: Option<String>,
    pub submitted_by_principal_id: Option<PrincipalId>,
    pub submitted_by_owner_id: Option<PrincipalId>,
    pub submitted_by_credential_id: Option<String>,
    pub submitted_by_session_id: Option<String>,
    pub submitted_by_tool: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Critical,
    High,
    Medium,
    Low,
}

impl FindingSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    pub const fn spawns_fix(self) -> bool {
        matches!(self, Self::Critical | Self::High)
    }
}

impl FromStr for FindingSeverity {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "critical" => Ok(Self::Critical),
            "high" => Ok(Self::High),
            "medium" => Ok(Self::Medium),
            "low" => Ok(Self::Low),
            _ => Err(format!("invalid finding severity: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GateFindingInput {
    pub severity: FindingSeverity,
    pub file_path: Option<String>,
    pub line: Option<u32>,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateFindingRecord {
    pub id: String,
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub gate_run_id: String,
    pub specialist: String,
    pub severity: FindingSeverity,
    pub file_path: Option<String>,
    pub line: Option<u32>,
    pub summary: String,
    pub spawned_subtask_id: Option<TaskId>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessWaiverRecord {
    pub id: String,
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub gate_run_id: String,
    pub rule_id: String,
    pub waived_by: PrincipalId,
    pub reason: String,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug)]
pub struct CallerIdentity {
    pub principal_id: PrincipalId,
    pub principal_kind: PrincipalKind,
    pub owner_principal_id: Option<PrincipalId>,
    pub credential_id: Option<String>,
    pub session_id: Option<String>,
    pub tool: Option<String>,
    pub project_role: Option<ProjectRole>,
}

impl CallerIdentity {
    pub fn effective_owner(&self) -> &PrincipalId {
        self.owner_principal_id
            .as_ref()
            .unwrap_or(&self.principal_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictDecision {
    Passed,
    Failed,
}

#[derive(Clone, Debug)]
pub struct VerdictInput {
    pub expected_commit_sha: String,
    pub verdict: VerdictDecision,
    pub note: Option<String>,
    pub ci_url: Option<String>,
    pub ci_passed: Option<bool>,
    pub merged: Option<bool>,
    pub pr_url: Option<String>,
    pub findings: Vec<GateFindingInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CompletionGateOutcome {
    EnteredReview {
        task: Task,
        commit_sha: String,
        review_cycle: u32,
        gate_runs: Vec<GateRunRecord>,
        blocking_human_alerts: Vec<InboxItem>,
    },
    Completed {
        task: Task,
        commit_sha: String,
        gate_runs: Vec<GateRunRecord>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerdictOutcome {
    pub gate_run: GateRunRecord,
    pub findings: Vec<GateFindingRecord>,
    pub spawned_subtask_ids: Vec<TaskId>,
    pub auto_completed: bool,
    pub auto_complete_blocked_reason: Option<String>,
    pub retry_cap_triggered: bool,
    pub failed_cycles: u32,
    pub max_gate_retries: u32,
    pub stall_question: Option<Question>,
    pub blocking_human_alerts: Vec<InboxItem>,
    pub task: Task,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WaiveOutcome {
    pub waiver: HarnessWaiverRecord,
    pub gate_run: GateRunRecord,
    pub auto_completed: bool,
    pub auto_complete_blocked_reason: Option<String>,
    pub task: Task,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetryResetOutcome {
    pub task: Task,
    pub previous_failed_cycles: u32,
    pub failed_cycles: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskGatesSnapshot {
    pub task_id: TaskId,
    pub commit_sha: Option<String>,
    pub gate_runs: Vec<GateRunRecord>,
    pub findings: Vec<GateFindingRecord>,
    pub waivers: Vec<HarnessWaiverRecord>,
    pub failed_cycles: u32,
    pub max_gate_retries: u32,
}

// ---------------------------------------------------------------------------
// HarnessStore
// ---------------------------------------------------------------------------

pub struct HarnessStore {
    conn: Connection,
}

impl HarnessStore {
    /// Open (and initialize schema on) the SQLite database backing `storage`.
    pub fn open_for_storage(storage: &dyn Storage) -> ApiResult<Self> {
        let Some(path) = storage.db_path() else {
            return Err(ApiError::Internal(
                "harness store requires SQLite storage backend with db_path".into(),
            ));
        };
        Self::open(path)
    }

    pub fn open(path: &Path) -> ApiResult<Self> {
        let conn = Connection::open(path)
            .map_err(|e| ApiError::Internal(format!("open harness sqlite db: {e}")))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;

             CREATE TABLE IF NOT EXISTS harness_policies (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 layer TEXT NOT NULL,
                 locked INTEGER NOT NULL DEFAULT 0,
                 yaml_text TEXT NOT NULL,
                 trusted_source TEXT NOT NULL,
                 updated_by TEXT NOT NULL,
                 updated_at_ms INTEGER NOT NULL,
                 UNIQUE(project_id, layer)
             );

             CREATE TABLE IF NOT EXISTS gate_runs (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 task_id TEXT NOT NULL,
                 rule_id TEXT NOT NULL,
                 gate_kind TEXT NOT NULL,
                 commit_sha TEXT NOT NULL,
                 review_cycle INTEGER NOT NULL,
                 status TEXT NOT NULL CHECK(status IN ('pending','running','passed','failed','stale','waived')),
                 assigned_principal_id TEXT,
                 specialist_role TEXT,
                 verdict_by TEXT,
                 verdict_note TEXT,
                 ci_url TEXT,
                 submitted_by_principal_id TEXT,
                 submitted_by_owner_id TEXT,
                 submitted_by_credential_id TEXT,
                 submitted_by_session_id TEXT,
                 submitted_by_tool TEXT,
                 created_at_ms INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_gate_runs_task
                 ON gate_runs(project_id, task_id, commit_sha);

             CREATE TABLE IF NOT EXISTS gate_findings (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 task_id TEXT NOT NULL,
                 gate_run_id TEXT NOT NULL,
                 specialist TEXT NOT NULL,
                 severity TEXT NOT NULL CHECK(severity IN ('critical','high','medium','low')),
                 file_path TEXT,
                 line INTEGER,
                 summary TEXT NOT NULL,
                 spawned_subtask_id TEXT,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_gate_findings_task
                 ON gate_findings(project_id, task_id);

             CREATE TABLE IF NOT EXISTS harness_waivers (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 task_id TEXT NOT NULL,
                 gate_run_id TEXT NOT NULL,
                 rule_id TEXT NOT NULL,
                 waived_by TEXT NOT NULL,
                 reason TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_harness_waivers_task
                 ON harness_waivers(project_id, task_id);

             CREATE TABLE IF NOT EXISTS gate_human_approvals (
                 gate_run_id TEXT NOT NULL,
                 principal_id TEXT NOT NULL,
                 note TEXT,
                 created_at_ms INTEGER NOT NULL,
                 PRIMARY KEY (gate_run_id, principal_id)
             );

             CREATE TABLE IF NOT EXISTS harness_retry_state (
                 project_id TEXT NOT NULL,
                 task_id TEXT NOT NULL,
                 failed_cycles INTEGER NOT NULL DEFAULT 0,
                 last_failed_cycle INTEGER NOT NULL DEFAULT 0,
                 last_failure_summary TEXT,
                 reset_at_ms INTEGER,
                 reset_by TEXT,
                 updated_at_ms INTEGER NOT NULL,
                 PRIMARY KEY (project_id, task_id)
             );",
        )
        .map_err(|e| ApiError::Internal(format!("init harness sqlite schema: {e}")))?;

        Ok(Self { conn })
    }

    // -----------------------------------------------------------------------
    // Policy Layers & Compilation
    // -----------------------------------------------------------------------

    pub fn list_policy_layers(&self, project_id: &ProjectId) -> ApiResult<Vec<StoredPolicyLayer>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, project_id, layer, locked, yaml_text, trusted_source, updated_by, updated_at_ms
                 FROM harness_policies
                 WHERE project_id = ?1",
            )
            .map_err(sql_err)?;
        let mut layers: Vec<StoredPolicyLayer> = stmt
            .query_map([&project_id.0], |r| {
                let layer_s: String = r.get(2)?;
                let layer = PolicyLayer::from_str(&layer_s).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
                    )
                })?;
                Ok(StoredPolicyLayer {
                    id: r.get(0)?,
                    project_id: ProjectId(r.get(1)?),
                    layer,
                    locked: r.get::<_, i64>(3)? != 0,
                    yaml_text: r.get(4)?,
                    trusted_source: r.get(5)?,
                    updated_by: PrincipalId(r.get(6)?),
                    updated_at_ms: r.get(7)?,
                })
            })
            .map_err(sql_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_err)?;
        layers.sort_by_key(|l| l.layer.precedence());
        Ok(layers)
    }

    pub fn compile_project_harness(&self, project_id: &ProjectId) -> ApiResult<CompiledHarness> {
        let stored = self.list_policy_layers(project_id)?;
        let mut parsed: Vec<(PolicyLayer, bool, HarnessPolicySpec)> =
            Vec::with_capacity(stored.len());
        for entry in stored {
            let spec = parse_harness_yaml(&entry.yaml_text).map_err(ApiError::BadRequest)?;
            parsed.push((entry.layer, entry.locked, spec));
        }
        compile_layered_policy(&parsed).map_err(ApiError::BadRequest)
    }

    /// Validate, anti-weakening check against all other layers, and upsert a policy layer.
    pub fn upsert_policy_layer(
        &self,
        project_id: &ProjectId,
        layer: PolicyLayer,
        locked: bool,
        yaml_text: &str,
        trusted_source: &str,
        updated_by: &PrincipalId,
    ) -> ApiResult<(StoredPolicyLayer, CompiledHarness)> {
        let new_spec = parse_harness_yaml(yaml_text).map_err(ApiError::BadRequest)?;
        let effective_locked = if layer == PolicyLayer::OrgBaseline {
            locked
        } else {
            false
        };

        // Compile proposed full layer stack BEFORE persisting to reject any baseline weakening.
        let existing = self.list_policy_layers(project_id)?;
        let mut candidate_layers: Vec<(PolicyLayer, bool, HarnessPolicySpec)> = Vec::new();
        for entry in existing {
            if entry.layer == layer {
                continue;
            }
            let spec = parse_harness_yaml(&entry.yaml_text).map_err(ApiError::BadRequest)?;
            candidate_layers.push((entry.layer, entry.locked, spec));
        }
        candidate_layers.push((layer, effective_locked, new_spec));
        let compiled = compile_layered_policy(&candidate_layers).map_err(ApiError::BadRequest)?;

        let id = format!("hp_{}", ulid::Ulid::new());
        let now_ms = clock::now_ms();
        self.conn
            .execute(
                "INSERT INTO harness_policies
                     (id, project_id, layer, locked, yaml_text, trusted_source, updated_by, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(project_id, layer) DO UPDATE SET
                     locked = excluded.locked,
                     yaml_text = excluded.yaml_text,
                     trusted_source = excluded.trusted_source,
                     updated_by = excluded.updated_by,
                     updated_at_ms = excluded.updated_at_ms",
                params![
                    id,
                    project_id.0,
                    layer.as_str(),
                    if effective_locked { 1i64 } else { 0i64 },
                    yaml_text,
                    trusted_source,
                    updated_by.0,
                    now_ms,
                ],
            )
            .map_err(sql_err)?;

        let stored = self
            .list_policy_layers(project_id)?
            .into_iter()
            .find(|l| l.layer == layer)
            .ok_or_else(|| {
                ApiError::Internal("failed to read back stored harness policy".into())
            })?;
        Ok((stored, compiled))
    }

    // -----------------------------------------------------------------------
    // Commit-SHA Staleness & Gate Runs Queries
    // -----------------------------------------------------------------------

    /// Mark all non-stale gate runs for `(project_id, task_id)` whose `commit_sha != new_commit_sha`
    /// as `stale`. Returns the number of invalidated runs.
    pub fn invalidate_stale_runs(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
        new_commit_sha: &str,
    ) -> ApiResult<usize> {
        let now_ms = clock::now_ms();
        let changed = self
            .conn
            .execute(
                "UPDATE gate_runs
                 SET status = 'stale', updated_at_ms = ?4
                 WHERE project_id = ?1
                   AND task_id = ?2
                   AND commit_sha != ?3
                   AND status != 'stale'",
                params![project_id.0, task_id.0, new_commit_sha, now_ms],
            )
            .map_err(sql_err)?;
        Ok(changed)
    }

    pub fn get_gate_run(&self, run_id: &str) -> ApiResult<Option<GateRunRecord>> {
        self.conn
            .query_row(
                "SELECT id, project_id, task_id, rule_id, gate_kind, commit_sha, review_cycle,
                        status, assigned_principal_id, specialist_role, verdict_by, verdict_note,
                        ci_url, submitted_by_principal_id, submitted_by_owner_id,
                        submitted_by_credential_id, submitted_by_session_id, submitted_by_tool,
                        created_at_ms, updated_at_ms
                 FROM gate_runs WHERE id = ?1",
                [run_id],
                row_to_gate_run,
            )
            .optional()
            .map_err(sql_err)
    }

    pub fn list_gate_runs(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
        commit_sha: Option<&str>,
    ) -> ApiResult<Vec<GateRunRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, project_id, task_id, rule_id, gate_kind, commit_sha, review_cycle,
                        status, assigned_principal_id, specialist_role, verdict_by, verdict_note,
                        ci_url, submitted_by_principal_id, submitted_by_owner_id,
                        submitted_by_credential_id, submitted_by_session_id, submitted_by_tool,
                        created_at_ms, updated_at_ms
                 FROM gate_runs
                 WHERE project_id = ?1
                   AND task_id = ?2
                   AND (?3 IS NULL OR commit_sha = ?3)
                 ORDER BY review_cycle ASC, created_at_ms ASC, id ASC",
            )
            .map_err(sql_err)?;
        let runs = stmt
            .query_map(
                params![project_id.0, task_id.0, commit_sha],
                row_to_gate_run,
            )
            .map_err(sql_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_err)?;
        Ok(runs)
    }

    pub fn list_findings(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
    ) -> ApiResult<Vec<GateFindingRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, project_id, task_id, gate_run_id, specialist, severity,
                        file_path, line, summary, spawned_subtask_id, created_at_ms
                 FROM gate_findings
                 WHERE project_id = ?1 AND task_id = ?2
                 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(sql_err)?;
        let out = stmt
            .query_map(params![project_id.0, task_id.0], row_to_finding)
            .map_err(sql_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_err)?;
        Ok(out)
    }

    pub fn list_waivers(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
    ) -> ApiResult<Vec<HarnessWaiverRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, project_id, task_id, gate_run_id, rule_id, waived_by, reason, created_at_ms
                 FROM harness_waivers
                 WHERE project_id = ?1 AND task_id = ?2
                 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(sql_err)?;
        let out = stmt
            .query_map(params![project_id.0, task_id.0], |r| {
                Ok(HarnessWaiverRecord {
                    id: r.get(0)?,
                    project_id: ProjectId(r.get(1)?),
                    task_id: TaskId(r.get(2)?),
                    gate_run_id: r.get(3)?,
                    rule_id: r.get(4)?,
                    waived_by: PrincipalId(r.get(5)?),
                    reason: r.get(6)?,
                    created_at_ms: r.get(7)?,
                })
            })
            .map_err(sql_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_err)?;
        Ok(out)
    }

    pub fn get_failed_cycles(&self, project_id: &ProjectId, task_id: &TaskId) -> ApiResult<u32> {
        let count: Option<i64> = self
            .conn
            .query_row(
                "SELECT failed_cycles FROM harness_retry_state WHERE project_id = ?1 AND task_id = ?2",
                params![project_id.0, task_id.0],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_err)?;
        Ok(count.unwrap_or(0).max(0) as u32)
    }

    pub fn get_task_gates_snapshot(
        &self,
        storage: &dyn Storage,
        project_id: &ProjectId,
        task_id: &TaskId,
    ) -> ApiResult<TaskGatesSnapshot> {
        let task = storage.get_task(task_id)?;
        if task.project_id != *project_id {
            return Err(ApiError::NotFound(format!(
                "task {} not in project {}",
                task_id.0, project_id.0
            )));
        }
        let project = storage.get_project(project_id)?;
        let compiled = self.compile_project_harness(project_id)?;
        let max_gate_retries = effective_max_retries(&compiled, project.max_gate_retries);
        let gate_runs = self.list_gate_runs(project_id, task_id, None)?;
        let findings = self.list_findings(project_id, task_id)?;
        let waivers = self.list_waivers(project_id, task_id)?;
        let failed_cycles = self.get_failed_cycles(project_id, task_id)?;
        Ok(TaskGatesSnapshot {
            task_id: task_id.clone(),
            commit_sha: task.commit_sha,
            gate_runs,
            findings,
            waivers,
            failed_cycles,
            max_gate_retries,
        })
    }

    // -----------------------------------------------------------------------
    // 81.3 / 81.4 / 81.6 / 81.7: Evaluate Task for Completion (submit-review)
    // -----------------------------------------------------------------------

    /// Evaluate all matching harness rules for `(task, commit_sha, files_touched)`.
    ///
    /// - Invalidates any prior-SHA gate runs as `stale` (`81.4`).
    /// - Creates pending gate runs for missing rules (fanning out per specialist for
    ///   `SpecialistPipeline`) (`81.6`).
    /// - Transitions task into `InReview` (`<= 99%`) if required gates are unsatisfied (`81.3`).
    /// - Enqueues Tier 1 `Blocking` human inbox alerts for `HumanApproval` runs (`81.7`).
    /// - If all required gates are satisfied (or no required rules match) and
    ///   `auto_complete_on_pass == true`, completes the task (`100%`).
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_task_for_completion(
        &self,
        storage: &dyn Storage,
        actor: &ActorContext,
        caller: &CallerIdentity,
        project_id: &ProjectId,
        task_id: &TaskId,
        commit_sha: &str,
        files_touched: &[String],
    ) -> ApiResult<CompletionGateOutcome> {
        let commit_sha = commit_sha.trim();
        if commit_sha.is_empty() {
            return Err(ApiError::BadRequest("commit_sha must not be empty".into()));
        }

        let mut task = storage.get_task(task_id)?;
        if task.project_id != *project_id {
            return Err(ApiError::NotFound(format!(
                "task {} not in project {}",
                task_id.0, project_id.0
            )));
        }

        // Gather files_touched from request or fall back to ContextCapsule files_touched.
        let effective_files: Vec<String> = if !files_touched.is_empty() {
            files_touched.to_vec()
        } else {
            storage
                .get_capsule(CapsuleEntityKind::Task, &task.id.0)?
                .map(|c| c.files_touched)
                .unwrap_or_default()
        };

        // Persist the submitted commit_sha on the task if changed.
        if task.commit_sha.as_deref() != Some(commit_sha) {
            task = storage.update_task(
                actor,
                task_id,
                UpdateTaskPatch {
                    commit_sha: Some(Some(commit_sha.to_string())),
                    ..UpdateTaskPatch::default()
                },
                task.version,
            )?;
        }

        // 81.4: Invalidate any prior-SHA runs as stale.
        let invalidated = self.invalidate_stale_runs(project_id, task_id, commit_sha)?;
        if invalidated > 0 {
            cancel_stale_human_approval_alerts(storage, project_id, task_id, commit_sha)?;
        }

        let compiled = self.compile_project_harness(project_id)?;
        let matching_rules = match_rules_for_task(&compiled, &task, &effective_files);
        let required_rules: Vec<&HarnessRule> = matching_rules
            .iter()
            .copied()
            .filter(|r| r.required)
            .collect();

        // Check if we already have runs for this commit_sha.
        let existing_for_sha = self.list_gate_runs(project_id, task_id, Some(commit_sha))?;

        // Determine whether we need to create missing runs for matching rules.
        let max_prev_cycle: u32 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(review_cycle), 0) FROM gate_runs WHERE project_id = ?1 AND task_id = ?2",
                params![project_id.0, task_id.0],
                |r| r.get::<_, i64>(0),
            )
            .map_err(sql_err)?
            .max(0) as u32;

        // If no required rules match at all, complete immediately if auto_complete_on_pass.
        if required_rules.is_empty() {
            if compiled.auto_complete_on_pass && task.status != TaskStatus::Done {
                task = storage.complete_task(
                    actor,
                    task_id,
                    Some("No required harness gates matched; auto-completed".into()),
                    false,
                )?;
            }
            return Ok(CompletionGateOutcome::Completed {
                task,
                commit_sha: commit_sha.to_string(),
                gate_runs: existing_for_sha,
            });
        }

        // Determine if all required rules are already satisfied for this commit_sha.
        let already_satisfied = are_required_rules_satisfied(&required_rules, &existing_for_sha);
        if already_satisfied {
            if compiled.auto_complete_on_pass && task.status != TaskStatus::Done {
                task = storage.complete_task(
                    actor,
                    task_id,
                    Some("All required harness gates passed".into()),
                    false,
                )?;
            }
            return Ok(CompletionGateOutcome::Completed {
                task,
                commit_sha: commit_sha.to_string(),
                gate_runs: existing_for_sha,
            });
        }

        // Transition task into `InReview` (clamped <= 99%) before creating runs.
        if task.status != TaskStatus::InReview {
            task = storage.transition_task(
                actor,
                task_id,
                TaskTransition::EnterReview {
                    msg: Some(format!("Awaiting harness gates for commit {commit_sha}")),
                },
                None,
            )?;
        }

        // Compute deterministic review_cycle: reuse existing cycle for this SHA if any open runs
        // exist, otherwise bump above max_prev_cycle so every new commit SHA is a new cycle.
        let review_cycle = if let Some(first) = existing_for_sha.first() {
            first.review_cycle
        } else {
            task.review_cycle.max(max_prev_cycle + 1).max(1)
        };

        // Insert missing pending runs for all matching rules (fanned out for SpecialistPipeline).
        let now_ms = clock::now_ms();
        let mut newly_created_human_rules: Vec<(&HarnessRule, String)> = Vec::new();
        for rule in &matching_rules {
            match &rule.gate {
                GateKind::SpecialistPipeline { specialists, .. } => {
                    for spec in specialists {
                        let norm_spec = spec.trim().to_ascii_lowercase();
                        let exists = existing_for_sha.iter().any(|r| {
                            r.rule_id == rule.id
                                && r.specialist_role
                                    .as_deref()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(&norm_spec))
                        });
                        if !exists {
                            self.insert_gate_run(
                                project_id,
                                task_id,
                                &rule.id,
                                rule.gate.kind_str(),
                                commit_sha,
                                review_cycle,
                                Some(&norm_spec),
                                caller,
                                now_ms,
                            )?;
                        }
                    }
                }
                _ => {
                    let exists = existing_for_sha.iter().any(|r| r.rule_id == rule.id);
                    if !exists {
                        let run_id = self.insert_gate_run(
                            project_id,
                            task_id,
                            &rule.id,
                            rule.gate.kind_str(),
                            commit_sha,
                            review_cycle,
                            None,
                            caller,
                            now_ms,
                        )?;
                        if matches!(rule.gate, GateKind::HumanApproval { .. }) {
                            newly_created_human_rules.push((rule, run_id));
                        }
                    }
                }
            }
        }

        // 81.7: Enqueue Tier 1 Blocking human inbox alerts for newly created HumanApproval runs.
        let mut blocking_human_alerts = Vec::new();
        for (rule, run_id) in newly_created_human_rules {
            let require_admin = matches!(
                rule.gate,
                GateKind::HumanApproval {
                    require_project_admin: true,
                    ..
                }
            );
            let alerts = enqueue_human_approval_alerts(
                storage,
                project_id,
                &task,
                rule,
                &run_id,
                commit_sha,
                require_admin,
            )?;
            blocking_human_alerts.extend(alerts);
        }

        let gate_runs = self.list_gate_runs(project_id, task_id, Some(commit_sha))?;

        Ok(CompletionGateOutcome::EnteredReview {
            task,
            commit_sha: commit_sha.to_string(),
            review_cycle,
            gate_runs,
            blocking_human_alerts,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_gate_run(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
        rule_id: &str,
        gate_kind: &str,
        commit_sha: &str,
        review_cycle: u32,
        specialist_role: Option<&str>,
        caller: &CallerIdentity,
        now_ms: i64,
    ) -> ApiResult<String> {
        let id = format!("gr_{}", ulid::Ulid::new());
        self.conn
            .execute(
                "INSERT INTO gate_runs (
                     id, project_id, task_id, rule_id, gate_kind, commit_sha, review_cycle,
                     status, assigned_principal_id, specialist_role, verdict_by, verdict_note,
                     ci_url, submitted_by_principal_id, submitted_by_owner_id,
                     submitted_by_credential_id, submitted_by_session_id, submitted_by_tool,
                     created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', NULL, ?8, NULL, NULL, NULL, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
                params![
                    id,
                    project_id.0,
                    task_id.0,
                    rule_id,
                    gate_kind,
                    commit_sha,
                    review_cycle as i64,
                    specialist_role,
                    caller.principal_id.0,
                    caller.effective_owner().0,
                    caller.credential_id.as_deref(),
                    caller.session_id.as_deref(),
                    caller.tool.as_deref(),
                    now_ms,
                ],
            )
            .map_err(sql_err)?;
        Ok(id)
    }

    // -----------------------------------------------------------------------
    // 81.6: Specialist Findings & Idempotent Fix Subtask Spawning
    // -----------------------------------------------------------------------

    /// Record findings for a gate run idempotently. For `critical`/`high` findings on a
    /// `SpecialistPipeline` with `spawn_fix_subtasks == true`, spawns at most ONE `DEFINED`
    /// fix subtask per unique finding (reusing `spawned_subtask_id` on duplicate reports).
    #[allow(clippy::too_many_arguments)]
    pub fn record_findings(
        &self,
        storage: &dyn Storage,
        actor: &ActorContext,
        project_id: &ProjectId,
        run: &GateRunRecord,
        rule: Option<&HarnessRule>,
        task: &Task,
        inputs: &[GateFindingInput],
    ) -> ApiResult<(Vec<GateFindingRecord>, Vec<TaskId>)> {
        let spawn_fix = rule
            .map(|r| {
                matches!(
                    r.gate,
                    GateKind::SpecialistPipeline {
                        spawn_fix_subtasks: true,
                        ..
                    }
                )
            })
            .unwrap_or(false);
        let specialist = run
            .specialist_role
            .clone()
            .unwrap_or_else(|| run.rule_id.clone());

        let mut records = Vec::with_capacity(inputs.len());
        let mut spawned_ids = Vec::new();
        let now_ms = clock::now_ms();

        for input in inputs {
            let summary = input.summary.trim();
            if summary.is_empty() {
                return Err(ApiError::BadRequest(
                    "gate finding summary must not be empty".into(),
                ));
            }

            // Idempotency check across the task for identical finding (prevents duplicate fix subtasks).
            let existing: Option<GateFindingRecord> = self
                .conn
                .query_row(
                    "SELECT id, project_id, task_id, gate_run_id, specialist, severity,
                            file_path, line, summary, spawned_subtask_id, created_at_ms
                     FROM gate_findings
                     WHERE project_id = ?1
                       AND task_id = ?2
                       AND specialist = ?3
                       AND severity = ?4
                       AND COALESCE(file_path, '') = COALESCE(?5, '')
                       AND COALESCE(line, -1) = COALESCE(?6, -1)
                       AND summary = ?7
                     ORDER BY created_at_ms ASC
                     LIMIT 1",
                    params![
                        project_id.0,
                        task.id.0,
                        specialist,
                        input.severity.as_str(),
                        input.file_path.as_deref(),
                        input.line.map(|l| l as i64),
                        summary,
                    ],
                    row_to_finding,
                )
                .optional()
                .map_err(sql_err)?;

            if let Some(found) = existing {
                records.push(found);
                continue;
            }

            let spawned_subtask_id = if spawn_fix && input.severity.spawns_fix() {
                let parent_id = task
                    .parent_task_id
                    .clone()
                    .unwrap_or_else(|| task.id.clone());
                let title = format!(
                    "Fix [{}/{}]: {}",
                    specialist,
                    input.severity.as_str(),
                    truncate_chars(summary, 72)
                );
                let loc = match (&input.file_path, input.line) {
                    (Some(p), Some(l)) => format!("{p}:{l}"),
                    (Some(p), None) => p.clone(),
                    _ => "unspecified".into(),
                };
                let description = format!(
                    "Auto-spawned fix subtask from harness specialist `{specialist}` ({}) on commit `{}`.\n\nLocation: {loc}\nSummary: {summary}",
                    input.severity.as_str(),
                    run.commit_sha,
                );
                let priority = if input.severity == FindingSeverity::Critical {
                    0
                } else {
                    1
                };
                let sub = storage.create_subtask(
                    actor,
                    CreateSubtaskInput {
                        project_id: project_id.clone(),
                        parent_task_id: parent_id,
                        title,
                        description,
                        priority,
                        size: TaskSize::S,
                        area_tags: vec![specialist.clone(), "harness-fix".into()],
                        assignee_principal_id: None,
                    },
                )?;
                spawned_ids.push(sub.id.clone());
                Some(sub.id)
            } else {
                None
            };

            let fid = format!("gf_{}", ulid::Ulid::new());
            self.conn
                .execute(
                    "INSERT INTO gate_findings (
                         id, project_id, task_id, gate_run_id, specialist, severity,
                         file_path, line, summary, spawned_subtask_id, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        fid,
                        project_id.0,
                        task.id.0,
                        run.id,
                        specialist,
                        input.severity.as_str(),
                        input.file_path.as_deref(),
                        input.line.map(|l| l as i64),
                        summary,
                        spawned_subtask_id.as_ref().map(|t| t.0.as_str()),
                        now_ms,
                    ],
                )
                .map_err(sql_err)?;

            records.push(GateFindingRecord {
                id: fid,
                project_id: project_id.clone(),
                task_id: task.id.clone(),
                gate_run_id: run.id.clone(),
                specialist: specialist.clone(),
                severity: input.severity,
                file_path: input.file_path.clone(),
                line: input.line,
                summary: summary.to_string(),
                spawned_subtask_id,
                created_at_ms: now_ms,
            });
        }

        Ok((records, spawned_ids))
    }

    // -----------------------------------------------------------------------
    // 81.4 / 81.5 / 81.6 / 81.7 / 81.8: Submit Verdict
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn submit_verdict(
        &self,
        storage: &dyn Storage,
        actor: &ActorContext,
        caller: &CallerIdentity,
        project_id: &ProjectId,
        run_id: &str,
        input: VerdictInput,
    ) -> ApiResult<VerdictOutcome> {
        let run = self
            .get_gate_run(run_id)?
            .ok_or_else(|| ApiError::NotFound(format!("gate run {run_id}")))?;
        if run.project_id != *project_id {
            return Err(ApiError::NotFound(format!(
                "gate run {run_id} not in project {}",
                project_id.0
            )));
        }

        // 81.4: Late-verdict / staleness concurrency guards (strict 409 Conflict).
        if run.status == GateRunStatus::Stale {
            return Err(ApiError::Conflict(format!(
                "gate run {run_id} is stale (superseded by a newer commit_sha)"
            )));
        }
        if run.commit_sha != input.expected_commit_sha.trim() {
            return Err(ApiError::Conflict(format!(
                "commit_sha mismatch for gate run {run_id}: expected {}, got {}",
                run.commit_sha,
                input.expected_commit_sha.trim()
            )));
        }
        if run.status.is_terminal() {
            return Err(ApiError::Conflict(format!(
                "gate run {run_id} is already in terminal status {}",
                run.status.as_str()
            )));
        }

        let mut task = storage.get_task(&run.task_id)?;
        if let Some(ref current_sha) = task.commit_sha
            && current_sha != &run.commit_sha
        {
            // Task has moved to a newer commit_sha; mark run stale and reject late verdict.
            let _ = self.invalidate_stale_runs(project_id, &run.task_id, current_sha);
            return Err(ApiError::Conflict(format!(
                "gate run {run_id} is stale: task is now at commit {current_sha}, run was for {}",
                run.commit_sha
            )));
        }

        let project = storage.get_project(project_id)?;
        let compiled = self.compile_project_harness(project_id)?;
        let rule = compiled.rules.iter().find(|r| r.id == run.rule_id);
        let max_gate_retries = effective_max_retries(&compiled, project.max_gate_retries);

        // Enforce gate-specific authorization, independence, and trigger prerequisites.
        let mut multi_approval_pending = false;
        match rule.map(|r| &r.gate) {
            Some(GateKind::HumanApproval {
                min_approvals,
                require_project_admin,
            }) => {
                if caller.principal_kind != PrincipalKind::Human {
                    return Err(ApiError::Forbidden(
                        "human_approval gate strictly requires a human principal".into(),
                    ));
                }
                if *require_project_admin && caller.project_role != Some(ProjectRole::ProjectAdmin)
                {
                    return Err(ApiError::Forbidden(
                        "human_approval gate requires project_admin role".into(),
                    ));
                }
                let approval_verdict = match input.verdict {
                    VerdictDecision::Passed => ApprovalVerdict::Approved,
                    VerdictDecision::Failed => ApprovalVerdict::ChangesRequested,
                };
                storage.record_approval(
                    actor,
                    RecordApprovalInput {
                        project_id: project_id.clone(),
                        entity_kind: EntityKind::Task,
                        entity_id: task.id.0.clone(),
                        verdict: approval_verdict,
                        note: input.note.clone(),
                        commit_sha: Some(run.commit_sha.clone()),
                    },
                )?;
                if input.verdict == VerdictDecision::Passed {
                    let now_ms = clock::now_ms();
                    self.conn
                        .execute(
                            "INSERT INTO gate_human_approvals (gate_run_id, principal_id, note, created_at_ms)
                             VALUES (?1, ?2, ?3, ?4)
                             ON CONFLICT(gate_run_id, principal_id) DO UPDATE SET
                                 note = excluded.note,
                                 created_at_ms = excluded.created_at_ms",
                            params![run.id, caller.principal_id.0, input.note.as_deref(), now_ms],
                        )
                        .map_err(sql_err)?;
                    let approval_count: i64 = self
                        .conn
                        .query_row(
                            "SELECT COUNT(*) FROM gate_human_approvals WHERE gate_run_id = ?1",
                            [&run.id],
                            |r| r.get(0),
                        )
                        .map_err(sql_err)?;
                    if (approval_count as u32) < *min_approvals {
                        multi_approval_pending = true;
                    }
                }
            }
            Some(GateKind::IndependentReview { independence, .. }) => {
                verify_reviewer_independence(
                    storage,
                    project_id,
                    &task,
                    &run,
                    caller,
                    *independence,
                )?;
            }
            Some(GateKind::SpecialistPipeline { .. }) => {
                verify_reviewer_independence(
                    storage,
                    project_id,
                    &task,
                    &run,
                    caller,
                    IndependenceLevel::DistinctSession,
                )?;
            }
            Some(GateKind::DeterministicCheck {
                require_github_ci, ..
            }) => {
                if input.verdict == VerdictDecision::Passed && *require_github_ci {
                    if input.ci_passed == Some(false) {
                        return Err(ApiError::BadRequest(
                            "deterministic_check cannot pass when ci_passed=false".into(),
                        ));
                    }
                    let has_ci_evidence = input
                        .ci_url
                        .as_deref()
                        .is_some_and(|u| !u.trim().is_empty())
                        || input.ci_passed == Some(true);
                    if !has_ci_evidence {
                        return Err(ApiError::BadRequest(
                            "deterministic_check requires GitHub CI evidence (ci_url or ci_passed=true)".into(),
                        ));
                    }
                }
            }
            Some(GateKind::PrMerge { trigger, .. }) => {
                if input.verdict == VerdictDecision::Passed {
                    verify_pr_merge_trigger(
                        self,
                        project_id,
                        &run,
                        caller,
                        *trigger,
                        input.merged,
                        input.pr_url.as_deref(),
                    )?;
                }
            }
            None => {
                // Fallback if rule was removed after run creation; still enforce human-only on human_approval.
                if run.gate_kind == "human_approval"
                    && caller.principal_kind != PrincipalKind::Human
                {
                    return Err(ApiError::Forbidden(
                        "human_approval gate strictly requires a human principal".into(),
                    ));
                }
            }
        }

        // Record findings (idempotently spawning fix subtasks for critical/high findings).
        let (findings, spawned_subtask_ids) = if !input.findings.is_empty() {
            self.record_findings(
                storage,
                actor,
                project_id,
                &run,
                rule,
                &task,
                &input.findings,
            )?
        } else {
            (Vec::new(), Vec::new())
        };

        // Determine final run status.
        let target_status = if multi_approval_pending {
            GateRunStatus::Running
        } else {
            match input.verdict {
                VerdictDecision::Passed => GateRunStatus::Passed,
                VerdictDecision::Failed => GateRunStatus::Failed,
            }
        };

        // Atomic compare-and-swap update protecting against concurrent late verdicts.
        let now_ms = clock::now_ms();
        let updated_rows = self
            .conn
            .execute(
                "UPDATE gate_runs
                 SET status = ?1,
                     verdict_by = ?2,
                     verdict_note = ?3,
                     ci_url = COALESCE(?4, ci_url),
                     updated_at_ms = ?5
                 WHERE id = ?6
                   AND commit_sha = ?7
                   AND status IN ('pending', 'running')",
                params![
                    target_status.as_str(),
                    caller.principal_id.0,
                    input.note.as_deref(),
                    input.ci_url.as_deref(),
                    now_ms,
                    run.id,
                    run.commit_sha,
                ],
            )
            .map_err(sql_err)?;
        if updated_rows == 0 {
            return Err(ApiError::Conflict(format!(
                "gate run {} changed concurrently (already terminal or stale)",
                run.id
            )));
        }

        let updated_run = self
            .get_gate_run(&run.id)?
            .ok_or_else(|| ApiError::Internal("failed to reload gate run".into()))?;

        let mut auto_completed = false;
        let mut auto_complete_blocked_reason = None;
        let mut retry_cap_triggered = false;
        let mut stall_question = None;
        let mut blocking_human_alerts = Vec::new();
        let mut failed_cycles = self.get_failed_cycles(project_id, &task.id)?;

        if target_status == GateRunStatus::Passed {
            if updated_run.gate_kind == "human_approval" {
                cancel_human_approval_alert_for_rule(
                    storage,
                    project_id,
                    &task.id,
                    &updated_run.rule_id,
                    &updated_run.commit_sha,
                )?;
            }
            let (completed, blocked_reason, next_task) = self.maybe_auto_complete(
                storage,
                actor,
                project_id,
                &task,
                &updated_run.commit_sha,
                &compiled,
            )?;
            auto_completed = completed;
            auto_complete_blocked_reason = blocked_reason;
            task = next_task;
        } else if target_status == GateRunStatus::Failed {
            // 81.8: Track settled failed review cycles and enforce Max-Retry Loop Cap.
            let note_str = input.note.as_deref().unwrap_or("gate verdict failed");
            let failure_line = format!(
                "cycle {} ({}/{} @ {}): {}",
                updated_run.review_cycle,
                updated_run.rule_id,
                updated_run.gate_kind,
                updated_run.commit_sha,
                note_str
            );
            let (new_failed_cycles, crossed_cap) = self.record_failed_cycle(
                project_id,
                &task.id,
                updated_run.review_cycle,
                &failure_line,
                max_gate_retries,
                now_ms,
            )?;
            failed_cycles = new_failed_cycles;

            if crossed_cap {
                retry_cap_triggered = true;
                let summary = self
                    .get_failure_summary(project_id, &task.id)?
                    .unwrap_or_else(|| failure_line.clone());
                let q = storage.ask_question(
                    actor,
                    AskQuestionInput {
                        project_id: project_id.clone(),
                        task_id: Some(task.id.clone()),
                        epic_id: task.epic_id.clone(),
                        title: format!(
                            "Harness retry cap ({failed_cycles}/{max_gate_retries}) reached on {}",
                            task.code
                        ),
                        why: "Task hit max harness quality-gate retry cycles and was auto-stalled to prevent runaway loops.".into(),
                        body: format!(
                            "Task {} ({}) failed {} review cycles (cap = {}).\n\nRecent failures:\n{}",
                            task.code, task.title, failed_cycles, max_gate_retries, summary
                        ),
                        options: vec![
                            "Reset retry cap and resume".into(),
                            "Waive failing gate".into(),
                            "Split or re-scope task".into(),
                        ],
                        // The task is auto-stalled until a human decides: P0 pages them (D47).
                        priority: 0,
                        blocking: true,
                        pick: Some(("Reset retry cap and resume".into(), 60)),
                    },
                )?;
                task = storage.transition_task(
                    actor,
                    &task.id,
                    TaskTransition::Stall {
                        reason: format!(
                            "Max harness gate retry cap ({failed_cycles}/{max_gate_retries}) reached"
                        ),
                        question_id: Some(q.id.clone()),
                        stall_kind: Some("harness_retry_cap".into()),
                    },
                    None,
                )?;
                blocking_human_alerts = enqueue_retry_cap_alerts(
                    storage,
                    project_id,
                    &task,
                    &q,
                    failed_cycles,
                    max_gate_retries,
                )?;
                stall_question = Some(q);
            }
        }

        Ok(VerdictOutcome {
            gate_run: updated_run,
            findings,
            spawned_subtask_ids,
            auto_completed,
            auto_complete_blocked_reason,
            retry_cap_triggered,
            failed_cycles,
            max_gate_retries,
            stall_question,
            blocking_human_alerts,
            task,
        })
    }

    // -----------------------------------------------------------------------
    // Waive Gate (`project_admin` human only)
    // -----------------------------------------------------------------------

    pub fn waive_gate_run(
        &self,
        storage: &dyn Storage,
        actor: &ActorContext,
        project_id: &ProjectId,
        run_id: &str,
        reason: &str,
    ) -> ApiResult<WaiveOutcome> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(ApiError::BadRequest(
                "waiver reason must not be empty".into(),
            ));
        }

        let run = self
            .get_gate_run(run_id)?
            .ok_or_else(|| ApiError::NotFound(format!("gate run {run_id}")))?;
        if run.project_id != *project_id {
            return Err(ApiError::NotFound(format!(
                "gate run {run_id} not in project {}",
                project_id.0
            )));
        }
        if run.status == GateRunStatus::Stale {
            return Err(ApiError::Conflict(format!(
                "cannot waive stale gate run {run_id}"
            )));
        }

        let now_ms = clock::now_ms();
        let waiver_id = format!("hw_{}", ulid::Ulid::new());
        self.conn
            .execute(
                "INSERT INTO harness_waivers (id, project_id, task_id, gate_run_id, rule_id, waived_by, reason, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    waiver_id,
                    project_id.0,
                    run.task_id.0,
                    run.id,
                    run.rule_id,
                    actor.actor_principal_id.0,
                    reason,
                    now_ms,
                ],
            )
            .map_err(sql_err)?;

        self.conn
            .execute(
                "UPDATE gate_runs
                 SET status = 'waived', verdict_by = ?1, verdict_note = ?2, updated_at_ms = ?3
                 WHERE id = ?4",
                params![
                    actor.actor_principal_id.0,
                    format!("waived: {reason}"),
                    now_ms,
                    run.id,
                ],
            )
            .map_err(sql_err)?;

        let updated_run = self
            .get_gate_run(&run.id)?
            .ok_or_else(|| ApiError::Internal("failed to reload waived gate run".into()))?;
        let task = storage.get_task(&run.task_id)?;
        if updated_run.gate_kind == "human_approval" {
            cancel_human_approval_alert_for_rule(
                storage,
                project_id,
                &task.id,
                &updated_run.rule_id,
                &updated_run.commit_sha,
            )?;
        }

        let compiled = self.compile_project_harness(project_id)?;
        let (auto_completed, auto_complete_blocked_reason, next_task) = self.maybe_auto_complete(
            storage,
            actor,
            project_id,
            &task,
            &updated_run.commit_sha,
            &compiled,
        )?;

        Ok(WaiveOutcome {
            waiver: HarnessWaiverRecord {
                id: waiver_id,
                project_id: project_id.clone(),
                task_id: run.task_id,
                gate_run_id: run.id,
                rule_id: run.rule_id,
                waived_by: actor.actor_principal_id.clone(),
                reason: reason.to_string(),
                created_at_ms: now_ms,
            },
            gate_run: updated_run,
            auto_completed,
            auto_complete_blocked_reason,
            task: next_task,
        })
    }

    // -----------------------------------------------------------------------
    // 81.8: Reset Max-Retry Cap (human only)
    // -----------------------------------------------------------------------

    pub fn reset_retry_cap(
        &self,
        storage: &dyn Storage,
        actor: &ActorContext,
        project_id: &ProjectId,
        task_id: &TaskId,
    ) -> ApiResult<RetryResetOutcome> {
        let mut task = storage.get_task(task_id)?;
        if task.project_id != *project_id {
            return Err(ApiError::NotFound(format!(
                "task {} not in project {}",
                task_id.0, project_id.0
            )));
        }

        let previous_failed_cycles = self.get_failed_cycles(project_id, task_id)?;
        let now_ms = clock::now_ms();
        self.conn
            .execute(
                "INSERT INTO harness_retry_state
                     (project_id, task_id, failed_cycles, last_failed_cycle, last_failure_summary, reset_at_ms, reset_by, updated_at_ms)
                 VALUES (?1, ?2, 0, 0, NULL, ?3, ?4, ?3)
                 ON CONFLICT(project_id, task_id) DO UPDATE SET
                     failed_cycles = 0,
                     last_failure_summary = NULL,
                     reset_at_ms = excluded.reset_at_ms,
                     reset_by = excluded.reset_by,
                     updated_at_ms = excluded.updated_at_ms",
                params![project_id.0, task_id.0, now_ms, actor.actor_principal_id.0],
            )
            .map_err(sql_err)?;

        if task.status == TaskStatus::Stalled {
            task = storage.transition_task(
                actor,
                task_id,
                TaskTransition::Resume {
                    msg: Some("Harness retry cap reset by human".into()),
                },
                None,
            )?;
        }

        // Clear retry-cap blocking alerts for human project members.
        let dedupe = format!("harness:retry_cap:{}", task_id.0);
        for m in storage.list_memberships(project_id)? {
            let _ = storage.cancel_inbox_by_dedupe(&m.principal_id, &dedupe, now_ms);
        }

        Ok(RetryResetOutcome {
            task,
            previous_failed_cycles,
            failed_cycles: 0,
        })
    }

    // -----------------------------------------------------------------------
    // Internal Helpers
    // -----------------------------------------------------------------------

    fn record_failed_cycle(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
        review_cycle: u32,
        failure_line: &str,
        max_gate_retries: u32,
        now_ms: i64,
    ) -> ApiResult<(u32, bool)> {
        let existing: Option<(i64, i64, Option<String>)> = self
            .conn
            .query_row(
                "SELECT failed_cycles, last_failed_cycle, last_failure_summary
                 FROM harness_retry_state
                 WHERE project_id = ?1 AND task_id = ?2",
                params![project_id.0, task_id.0],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(sql_err)?;

        let (prev_count, prev_cycle, prev_summary) = existing.unwrap_or((0, 0, None));
        let prev_count = prev_count.max(0) as u32;
        let prev_cycle = prev_cycle.max(0) as u32;

        let (new_count, new_cycle) = if review_cycle > prev_cycle || prev_count == 0 {
            (prev_count + 1, review_cycle.max(prev_cycle))
        } else {
            (prev_count, prev_cycle)
        };
        let combined_summary = match prev_summary {
            Some(s) if !s.is_empty() => format!("{s}\n- {failure_line}"),
            _ => format!("- {failure_line}"),
        };

        self.conn
            .execute(
                "INSERT INTO harness_retry_state
                     (project_id, task_id, failed_cycles, last_failed_cycle, last_failure_summary, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(project_id, task_id) DO UPDATE SET
                     failed_cycles = excluded.failed_cycles,
                     last_failed_cycle = excluded.last_failed_cycle,
                     last_failure_summary = excluded.last_failure_summary,
                     updated_at_ms = excluded.updated_at_ms",
                params![
                    project_id.0,
                    task_id.0,
                    new_count as i64,
                    new_cycle as i64,
                    combined_summary,
                    now_ms,
                ],
            )
            .map_err(sql_err)?;

        let crossed_cap = new_count >= max_gate_retries && prev_count < max_gate_retries;
        Ok((new_count, crossed_cap))
    }

    fn get_failure_summary(
        &self,
        project_id: &ProjectId,
        task_id: &TaskId,
    ) -> ApiResult<Option<String>> {
        self.conn
            .query_row(
                "SELECT last_failure_summary FROM harness_retry_state WHERE project_id = ?1 AND task_id = ?2",
                params![project_id.0, task_id.0],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_err)
            .map(|o| o.flatten())
    }

    fn maybe_auto_complete(
        &self,
        storage: &dyn Storage,
        actor: &ActorContext,
        project_id: &ProjectId,
        task: &Task,
        commit_sha: &str,
        compiled: &CompiledHarness,
    ) -> ApiResult<(bool, Option<String>, Task)> {
        if !compiled.auto_complete_on_pass || task.status == TaskStatus::Done {
            return Ok((false, None, task.clone()));
        }

        let runs_for_sha = self.list_gate_runs(project_id, &task.id, Some(commit_sha))?;
        if runs_for_sha.is_empty() {
            return Ok((false, None, task.clone()));
        }

        // Check every required rule that produced runs on this commit_sha (plus any currently matching required rules).
        let files = storage
            .get_capsule(CapsuleEntityKind::Task, &task.id.0)?
            .map(|c| c.files_touched)
            .unwrap_or_default();
        let matching = match_rules_for_task(compiled, task, &files);
        let required_rule_ids: HashSet<&str> = compiled
            .rules
            .iter()
            .filter(|r| r.required)
            .map(|r| r.id.as_str())
            .collect();

        // Every run on this commit_sha belonging to a required rule must be satisfied.
        let active_required_runs_ok = runs_for_sha
            .iter()
            .filter(|r| required_rule_ids.contains(r.rule_id.as_str()))
            .all(|r| r.status.is_satisfied());
        if !active_required_runs_ok {
            return Ok((false, None, task.clone()));
        }

        // Also ensure every matching required rule actually has satisfied run(s).
        let required_matching: Vec<&HarnessRule> =
            matching.into_iter().filter(|r| r.required).collect();
        if !are_required_rules_satisfied(&required_matching, &runs_for_sha) {
            return Ok((false, None, task.clone()));
        }

        match storage.complete_task(
            actor,
            &task.id,
            Some(format!(
                "All required harness gates passed for commit {commit_sha}"
            )),
            false,
        ) {
            Ok(done_task) => Ok((true, None, done_task)),
            Err(StorageError::UnfinishedChildren(children)) => Ok((
                false,
                Some(format!("unfinished children: {}", children.join(", "))),
                task.clone(),
            )),
            Err(other) => Err(ApiError::from(other)),
        }
    }
}

// ---------------------------------------------------------------------------
// Gate Verification & Inbox Alert Helpers
// ---------------------------------------------------------------------------

fn effective_max_retries(compiled: &CompiledHarness, project_max_retries: u32) -> u32 {
    if compiled.applied_layers.is_empty() {
        project_max_retries.max(1)
    } else {
        compiled.max_gate_retries.max(1)
    }
}

fn are_required_rules_satisfied(required_rules: &[&HarnessRule], runs: &[GateRunRecord]) -> bool {
    for rule in required_rules {
        match &rule.gate {
            GateKind::SpecialistPipeline { specialists, .. } => {
                for spec in specialists {
                    let norm = spec.trim().to_ascii_lowercase();
                    let ok = runs.iter().any(|r| {
                        r.rule_id == rule.id
                            && r.specialist_role
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&norm))
                            && r.status.is_satisfied()
                    });
                    if !ok {
                        return false;
                    }
                }
            }
            _ => {
                let ok = runs
                    .iter()
                    .any(|r| r.rule_id == rule.id && r.status.is_satisfied());
                if !ok {
                    return false;
                }
            }
        }
    }
    true
}

#[derive(Clone, Debug)]
struct AuthorAttribution {
    principal_id: PrincipalId,
    owner_principal_id: PrincipalId,
    credential_id: Option<String>,
    session_id: Option<String>,
    tool: Option<String>,
}

fn collect_contributing_authors(
    storage: &dyn Storage,
    project_id: &ProjectId,
    task: &Task,
    run: &GateRunRecord,
) -> ApiResult<Vec<AuthorAttribution>> {
    let mut authors: Vec<AuthorAttribution> = Vec::new();
    let mut seen_principals: HashSet<String> = HashSet::new();

    #[allow(clippy::too_many_arguments)]
    fn push_principal(
        storage: &dyn Storage,
        project_id: &ProjectId,
        authors: &mut Vec<AuthorAttribution>,
        seen_principals: &mut HashSet<String>,
        pid: &PrincipalId,
        owner_hint: Option<&PrincipalId>,
        cred_hint: Option<&str>,
        sess_hint: Option<&str>,
        tool_hint: Option<&str>,
    ) -> ApiResult<()> {
        if !seen_principals.insert(pid.0.clone()) {
            return Ok(());
        }
        let mut owner = owner_hint.cloned();
        let mut sess = sess_hint.map(String::from);
        let mut tool = tool_hint.map(String::from);

        if let Ok(p) = storage.get_principal(pid)
            && owner.is_none()
        {
            owner = p.owner_principal_id;
        }
        if let Ok(Some(pa)) = storage.get_project_agent(project_id, pid) {
            if owner.is_none() {
                owner = pa.owner_principal_id;
            }
            if sess.is_none() {
                sess = pa.session_id;
            }
            if tool.is_none() {
                tool = pa.tool;
            }
        }

        authors.push(AuthorAttribution {
            principal_id: pid.clone(),
            owner_principal_id: owner.unwrap_or_else(|| pid.clone()),
            credential_id: cred_hint.map(String::from),
            session_id: sess,
            tool,
        });
        Ok(())
    }

    if let Some(ref sub_pid) = run.submitted_by_principal_id {
        push_principal(
            storage,
            project_id,
            &mut authors,
            &mut seen_principals,
            sub_pid,
            run.submitted_by_owner_id.as_ref(),
            run.submitted_by_credential_id.as_deref(),
            run.submitted_by_session_id.as_deref(),
            run.submitted_by_tool.as_deref(),
        )?;
    }
    if let Some(ref assignee) = task.assignee_principal_id {
        push_principal(
            storage,
            project_id,
            &mut authors,
            &mut seen_principals,
            assignee,
            None,
            None,
            None,
            None,
        )?;
    }
    if let Ok(Some(capsule)) = storage.get_capsule(CapsuleEntityKind::Task, &task.id.0)
        && let Some(ref cp_by) = capsule.checkpointed_by
    {
        push_principal(
            storage,
            project_id,
            &mut authors,
            &mut seen_principals,
            cp_by,
            None,
            None,
            None,
            None,
        )?;
    }
    if let Ok(leases) = storage.list_active_leases(project_id, clock::now_ms()) {
        for lease in leases {
            if lease.task_id == task.id {
                push_principal(
                    storage,
                    project_id,
                    &mut authors,
                    &mut seen_principals,
                    &lease.holder_principal_id,
                    None,
                    lease.credential_id.as_deref(),
                    None,
                    None,
                )?;
            }
        }
    }
    // Fall back to task creator only if no worker/submitter/checkpoint/lease attribution exists.
    if authors.is_empty()
        && let Some(ref creator) = task.created_by_principal_id
    {
        push_principal(
            storage,
            project_id,
            &mut authors,
            &mut seen_principals,
            creator,
            None,
            None,
            None,
            None,
        )?;
    }

    Ok(authors)
}

fn verify_reviewer_independence(
    storage: &dyn Storage,
    project_id: &ProjectId,
    task: &Task,
    run: &GateRunRecord,
    reviewer: &CallerIdentity,
    level: IndependenceLevel,
) -> ApiResult<()> {
    let authors = collect_contributing_authors(storage, project_id, task, run)?;
    let reviewer_owner = reviewer.effective_owner();

    for author in &authors {
        // DistinctSession (minimum bar for every independent review):
        // reviewer cannot be the same principal, credential, or session as any contributing author.
        if author.principal_id == reviewer.principal_id {
            return Err(ApiError::Forbidden(format!(
                "self-review rejected ({}): reviewer matches contributing author",
                level.as_str()
            )));
        }
        if let (Some(a_cred), Some(r_cred)) = (&author.credential_id, &reviewer.credential_id)
            && a_cred == r_cred
        {
            return Err(ApiError::Forbidden(format!(
                "self-review rejected ({}): reviewer credential matches author credential",
                level.as_str()
            )));
        }
        if let (Some(a_sess), Some(r_sess)) = (&author.session_id, &reviewer.session_id)
            && !a_sess.is_empty()
            && a_sess == r_sess
        {
            return Err(ApiError::Forbidden(format!(
                "self-review rejected ({}): reviewer session matches author session",
                level.as_str()
            )));
        }

        if level.rank() >= IndependenceLevel::DistinctTool.rank()
            && let (Some(a_tool), Some(r_tool)) = (&author.tool, &reviewer.tool)
            && !a_tool.is_empty()
            && a_tool.eq_ignore_ascii_case(r_tool)
        {
            return Err(ApiError::Forbidden(format!(
                "independence violation (distinct_tool): reviewer tool {r_tool:?} matches author tool {a_tool:?}"
            )));
        }

        if level.rank() >= IndependenceLevel::DistinctOwner.rank()
            && author.owner_principal_id == *reviewer_owner
        {
            return Err(ApiError::Forbidden(
                "independence violation (distinct_owner): reviewer shares owner with contributing author"
                    .into(),
            ));
        }
    }

    Ok(())
}

fn verify_pr_merge_trigger(
    store: &HarnessStore,
    project_id: &ProjectId,
    run: &GateRunRecord,
    caller: &CallerIdentity,
    trigger: MergeTrigger,
    merged: Option<bool>,
    pr_url: Option<&str>,
) -> ApiResult<()> {
    let sibling_runs = store.list_gate_runs(project_id, &run.task_id, Some(&run.commit_sha))?;

    match trigger {
        MergeTrigger::Manual => {
            let confirmed_merge =
                merged == Some(true) && pr_url.is_some_and(|u| !u.trim().is_empty());
            if caller.principal_kind != PrincipalKind::Human && !confirmed_merge {
                return Err(ApiError::Forbidden(
                    "pr_merge (trigger=manual) requires a human confirmation or merged=true with pr_url"
                        .into(),
                ));
            }
        }
        MergeTrigger::AutoAfterCi => {
            let ci_ok = sibling_runs
                .iter()
                .filter(|r| r.id != run.id && r.gate_kind == "deterministic_check")
                .all(|r| r.status.is_satisfied());
            if !ci_ok {
                return Err(ApiError::Conflict(
                    "pr_merge (auto_after_ci) waiting on deterministic_check pass".into(),
                ));
            }
        }
        MergeTrigger::AutoAfterPeerReview => {
            let prereqs_ok = sibling_runs
                .iter()
                .filter(|r| {
                    r.id != run.id
                        && matches!(
                            r.gate_kind.as_str(),
                            "deterministic_check" | "independent_review" | "specialist_pipeline"
                        )
                })
                .all(|r| r.status.is_satisfied());
            if !prereqs_ok {
                return Err(ApiError::Conflict(
                    "pr_merge (auto_after_peer_review) waiting on CI and peer review pass".into(),
                ));
            }
        }
        MergeTrigger::HumanApprovalThenAutoMerge => {
            let human_runs: Vec<&GateRunRecord> = sibling_runs
                .iter()
                .filter(|r| r.id != run.id && r.gate_kind == "human_approval")
                .collect();
            if human_runs.is_empty() {
                if caller.principal_kind != PrincipalKind::Human {
                    return Err(ApiError::Forbidden(
                        "pr_merge (human_approval_then_auto_merge) requires human approval".into(),
                    ));
                }
            } else if !human_runs.iter().all(|r| r.status.is_satisfied()) {
                return Err(ApiError::Conflict(
                    "pr_merge (human_approval_then_auto_merge) waiting on human_approval pass"
                        .into(),
                ));
            }
        }
    }
    Ok(())
}

fn enqueue_human_approval_alerts(
    storage: &dyn Storage,
    project_id: &ProjectId,
    task: &Task,
    rule: &HarnessRule,
    run_id: &str,
    commit_sha: &str,
    require_project_admin: bool,
) -> ApiResult<Vec<InboxItem>> {
    let memberships = storage.list_memberships(project_id)?;
    let dedupe_key = format!("harness:approval:{}:{}:{}", task.id.0, rule.id, commit_sha);
    let mut items = Vec::new();

    for m in memberships {
        let eligible_role = if require_project_admin {
            m.role == ProjectRole::ProjectAdmin
        } else {
            matches!(m.role, ProjectRole::ProjectAdmin | ProjectRole::Member)
        };
        if !eligible_role {
            continue;
        }
        let Ok(principal) = storage.get_principal(&m.principal_id) else {
            continue;
        };
        if principal.kind != PrincipalKind::Human || !principal.active {
            continue;
        }
        if let Some(item) = storage.enqueue_inbox_item(EnqueueInboxInput {
            project_id: project_id.clone(),
            recipient_principal_id: m.principal_id,
            tier: InboxTier::Blocking,
            kind: "harness.human_approval".into(),
            entity_kind: Some(EntityKind::Task),
            entity_id: Some(task.id.0.clone()),
            thread_id: None,
            message_id: None,
            payload: json!({
                "task_id": task.id.0,
                "task_code": task.code,
                "task_title": task.title,
                "rule_id": rule.id,
                "rule_name": rule.name,
                "gate_run_id": run_id,
                "commit_sha": commit_sha,
            }),
            dedupe_key: Some(dedupe_key.clone()),
        })? {
            items.push(item);
        }
    }
    Ok(items)
}

fn cancel_human_approval_alert_for_rule(
    storage: &dyn Storage,
    project_id: &ProjectId,
    task_id: &TaskId,
    rule_id: &str,
    commit_sha: &str,
) -> ApiResult<()> {
    let dedupe = format!("harness:approval:{}:{rule_id}:{commit_sha}", task_id.0);
    let now_ms = clock::now_ms();
    for m in storage.list_memberships(project_id)? {
        let _ = storage.cancel_inbox_by_dedupe(&m.principal_id, &dedupe, now_ms);
    }
    Ok(())
}

fn cancel_stale_human_approval_alerts(
    storage: &dyn Storage,
    project_id: &ProjectId,
    task_id: &TaskId,
    new_commit_sha: &str,
) -> ApiResult<()> {
    let now_ms = clock::now_ms();
    for m in storage.list_memberships(project_id)? {
        let items = storage.list_inbox_items(
            &m.principal_id,
            Some(project_id),
            Some(InboxTier::Blocking),
            false,
            100,
        )?;
        for item in items {
            if item.kind == "harness.human_approval"
                && item.entity_id.as_deref() == Some(task_id.0.as_str())
                && item
                    .payload
                    .get("commit_sha")
                    .and_then(|v| v.as_str())
                    .is_some_and(|sha| sha != new_commit_sha)
            {
                let _ = storage.ack_inbox_item(&m.principal_id, &item.id, now_ms);
            }
        }
    }
    Ok(())
}

fn enqueue_retry_cap_alerts(
    storage: &dyn Storage,
    project_id: &ProjectId,
    task: &Task,
    question: &Question,
    failed_cycles: u32,
    max_gate_retries: u32,
) -> ApiResult<Vec<InboxItem>> {
    let memberships = storage.list_memberships(project_id)?;
    let dedupe_key = format!("harness:retry_cap:{}", task.id.0);
    let mut items = Vec::new();
    for m in memberships {
        if !matches!(m.role, ProjectRole::ProjectAdmin | ProjectRole::Member) {
            continue;
        }
        let Ok(principal) = storage.get_principal(&m.principal_id) else {
            continue;
        };
        if principal.kind != PrincipalKind::Human || !principal.active {
            continue;
        }
        if let Some(item) = storage.enqueue_inbox_item(EnqueueInboxInput {
            project_id: project_id.clone(),
            recipient_principal_id: m.principal_id,
            tier: InboxTier::Blocking,
            kind: "harness.retry_cap_reached".into(),
            entity_kind: Some(EntityKind::Task),
            entity_id: Some(task.id.0.clone()),
            thread_id: None,
            message_id: None,
            payload: json!({
                "task_id": task.id.0,
                "task_code": task.code,
                "task_title": task.title,
                "question_id": question.id.0,
                "question_code": question.code(),
                "failed_cycles": failed_cycles,
                "max_gate_retries": max_gate_retries,
            }),
            dedupe_key: Some(dedupe_key.clone()),
        })? {
            items.push(item);
        }
    }
    Ok(items)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn sql_err(err: rusqlite::Error) -> ApiError {
    ApiError::Internal(format!("harness sqlite error: {err}"))
}

fn row_to_gate_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<GateRunRecord> {
    let status_s: String = r.get(7)?;
    let status = GateRunStatus::from_str(&status_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;
    Ok(GateRunRecord {
        id: r.get(0)?,
        project_id: ProjectId(r.get(1)?),
        task_id: TaskId(r.get(2)?),
        rule_id: r.get(3)?,
        gate_kind: r.get(4)?,
        commit_sha: r.get(5)?,
        review_cycle: r.get::<_, i64>(6)?.max(0) as u32,
        status,
        assigned_principal_id: r.get::<_, Option<String>>(8)?.map(PrincipalId),
        specialist_role: r.get(9)?,
        verdict_by: r.get::<_, Option<String>>(10)?.map(PrincipalId),
        verdict_note: r.get(11)?,
        ci_url: r.get(12)?,
        submitted_by_principal_id: r.get::<_, Option<String>>(13)?.map(PrincipalId),
        submitted_by_owner_id: r.get::<_, Option<String>>(14)?.map(PrincipalId),
        submitted_by_credential_id: r.get(15)?,
        submitted_by_session_id: r.get(16)?,
        submitted_by_tool: r.get(17)?,
        created_at_ms: r.get(18)?,
        updated_at_ms: r.get(19)?,
    })
}

fn row_to_finding(r: &rusqlite::Row<'_>) -> rusqlite::Result<GateFindingRecord> {
    let sev_s: String = r.get(5)?;
    let severity = FindingSeverity::from_str(&sev_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            5,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;
    Ok(GateFindingRecord {
        id: r.get(0)?,
        project_id: ProjectId(r.get(1)?),
        task_id: TaskId(r.get(2)?),
        gate_run_id: r.get(3)?,
        specialist: r.get(4)?,
        severity,
        file_path: r.get(6)?,
        line: r.get::<_, Option<i64>>(7)?.map(|l| l.max(0) as u32),
        summary: r.get(8)?,
        spawned_subtask_id: r.get::<_, Option<String>>(9)?.map(TaskId),
        created_at_ms: r.get(10)?,
    })
}
