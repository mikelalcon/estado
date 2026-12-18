//! SQLite Analyst 8-Suite Query Engine, Reports & Atomic 1-Click Promotion Store (Phase 4c / 82, v2 / 89).

use crate::error::{ApiError, ApiResult};
use estado_core::analyst::{
    ABANDONED_STALLED_AGE_MS, AgentToolEffectivenessMetrics, AnalystMetricsSnapshot,
    AreaBloatEntry, BlockedPriorityMetrics, DraftRecommendation, HIGH_BLOAT_AREA_OPEN_THRESHOLD,
    HarnessRejectionMetrics, HumanStarvationMetrics, InsightRecommendation, LoopThrashMetrics,
    PerformanceReport, PrincipalEffectiveness, RecommendationKind, RecommendationStatus,
    STALE_DEFINED_AGE_MS, ScopeCreepMetrics, SizeBucketAccuracy, SizingAccuracyMetrics,
    StaleTaskCandidate, SubtractionPruningMetrics, compute_sizing_drift_pct,
    is_meaningful_event_kind, percentile_i64,
};
use estado_core::domain::{ActorContext, DecisionStatus, TaskSize, TaskStatus};
use estado_core::ids::{ProjectId, TaskId};
use estado_core::storage::{CreateDecisionInput, CreateTaskInput, Storage, TaskTransition};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;
use ulid::Ulid;

fn map_sql(err: rusqlite::Error) -> ApiError {
    ApiError::Internal(format!("analyst sqlite error: {err}"))
}

fn severity_to_priority(severity: &str) -> u8 {
    match severity.to_ascii_lowercase().as_str() {
        "critical" | "p0" => 0,
        "high" | "p1" => 1,
        "medium" | "p2" => 2,
        _ => 3,
    }
}

/// Parameters for persisting a newly generated [`PerformanceReport`].
#[derive(Clone, Debug)]
pub struct SaveReportInput {
    pub project_id: String,
    pub trigger_kind: String,
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub last_event_seq: i64,
    pub summary_md: String,
    pub metrics: AnalystMetricsSnapshot,
    pub recommendations: Vec<DraftRecommendation>,
    pub created_by: String,
    pub created_at_ms: i64,
}

/// Outcome of an atomic 1-click recommendation promotion.
#[derive(Clone, Debug)]
pub struct PromoteRecommendationResult {
    pub recommendation: InsightRecommendation,
    pub promoted_entity_kind: String,
    pub promoted_entity_id: String,
}

/// SQLite WAL store for Analyst reports, recommendations, run checkpoints, and the 7 metric suites.
#[derive(Clone, Debug)]
pub struct AnalystStore {
    db_path: PathBuf,
}

impl AnalystStore {
    /// Open (and initialize schema if needed) against a concrete SQLite database path.
    pub fn open(db_path: &Path) -> ApiResult<Self> {
        let store = Self {
            db_path: db_path.to_path_buf(),
        };
        let conn = store.open_conn()?;
        ensure_schema(&conn)?;
        Ok(store)
    }

    /// Resolve the shared SQLite DB path from the server's canonical [`Storage`].
    pub fn from_storage(storage: &dyn Storage) -> ApiResult<Self> {
        let path = storage.db_path().ok_or_else(|| {
            ApiError::Internal("storage backend does not expose a SQLite db_path".into())
        })?;
        Self::open(path)
    }

    pub fn open_conn(&self) -> ApiResult<Connection> {
        let conn = Connection::open(&self.db_path).map_err(map_sql)?;
        conn.busy_timeout(Duration::from_millis(5000))
            .map_err(map_sql)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(map_sql)?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(map_sql)?;
        Ok(conn)
    }

    /// Return `(last_event_seq, last_run_at_ms)` for `project_id`, if an analyst run has completed.
    pub fn get_last_run(&self, project_id: &str) -> ApiResult<Option<(i64, i64)>> {
        let conn = self.open_conn()?;
        conn.query_row(
            "SELECT last_event_seq, last_run_at_ms FROM analyst_runs WHERE project_id = ?1",
            [project_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(map_sql)
    }

    /// Count meaningful work events since `last_seq` and return `(meaningful_count, latest_seq)`.
    pub fn count_meaningful_events_since(
        &self,
        project_id: &str,
        last_seq: i64,
    ) -> ApiResult<(usize, i64)> {
        let conn = self.open_conn()?;
        count_meaningful_events_since(&conn, project_id, last_seq)
    }

    /// Compute all 7 deterministic SQLite metric suites for `project_id`.
    pub fn compute_metrics_snapshot(
        &self,
        project_id: &str,
        window_start_ms: i64,
        window_end_ms: i64,
        now_ms: i64,
    ) -> ApiResult<AnalystMetricsSnapshot> {
        let conn = self.open_conn()?;
        compute_metrics_snapshot(&conn, project_id, window_start_ms, window_end_ms, now_ms)
    }

    /// Persist a performance report, its recommendations, and update `analyst_runs` atomically.
    pub fn save_report(&self, input: SaveReportInput) -> ApiResult<PerformanceReport> {
        let mut conn = self.open_conn()?;
        let tx = conn.transaction().map_err(map_sql)?;

        let report_id = format!("rpt_{}", Ulid::new());
        let metrics_json = serde_json::to_string(&input.metrics)
            .map_err(|e| ApiError::Internal(format!("serialize metrics: {e}")))?;

        tx.execute(
            "INSERT INTO performance_reports (
                id, project_id, trigger_kind, window_start_ms, window_end_ms,
                last_event_seq, summary_md, metrics_json, created_by, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                report_id,
                input.project_id,
                input.trigger_kind,
                input.window_start_ms,
                input.window_end_ms,
                input.last_event_seq,
                input.summary_md,
                metrics_json,
                input.created_by,
                input.created_at_ms,
            ],
        )
        .map_err(map_sql)?;

        let mut persisted_recs = Vec::with_capacity(input.recommendations.len());
        for draft in input.recommendations {
            let rec_id = format!("rec_{}", Ulid::new());
            tx.execute(
                "INSERT INTO insight_recommendations (
                    id, report_id, project_id, kind, title, rationale, severity,
                    status, target_entity_id, promoted_entity_kind, promoted_entity_id, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'open', ?8, NULL, NULL, ?9)",
                params![
                    rec_id,
                    report_id,
                    input.project_id,
                    draft.kind.as_str(),
                    draft.title,
                    draft.rationale,
                    draft.severity,
                    draft.target_entity_id,
                    input.created_at_ms,
                ],
            )
            .map_err(map_sql)?;

            persisted_recs.push(InsightRecommendation {
                id: rec_id,
                report_id: report_id.clone(),
                project_id: input.project_id.clone(),
                kind: draft.kind,
                title: draft.title,
                rationale: draft.rationale,
                severity: draft.severity,
                status: RecommendationStatus::Open,
                target_entity_id: draft.target_entity_id,
                promoted_entity_kind: None,
                promoted_entity_id: None,
                created_at_ms: input.created_at_ms,
            });
        }

        tx.execute(
            "INSERT INTO analyst_runs (project_id, last_event_seq, last_run_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET
                last_event_seq = MAX(analyst_runs.last_event_seq, excluded.last_event_seq),
                last_run_at_ms = excluded.last_run_at_ms",
            params![input.project_id, input.last_event_seq, input.created_at_ms],
        )
        .map_err(map_sql)?;

        tx.commit().map_err(map_sql)?;

        Ok(PerformanceReport {
            id: report_id,
            project_id: input.project_id,
            trigger_kind: input.trigger_kind,
            window_start_ms: input.window_start_ms,
            window_end_ms: input.window_end_ms,
            last_event_seq: input.last_event_seq,
            summary_md: input.summary_md,
            metrics: input.metrics,
            recommendations: persisted_recs,
            created_by: input.created_by,
            created_at_ms: input.created_at_ms,
        })
    }

    pub fn count_reports(&self, project_id: &str) -> ApiResult<usize> {
        let conn = self.open_conn()?;
        let cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM performance_reports WHERE project_id = ?1",
                [project_id],
                |r| r.get(0),
            )
            .map_err(map_sql)?;
        Ok(cnt.max(0) as usize)
    }

    pub fn list_reports(&self, project_id: &str) -> ApiResult<Vec<PerformanceReport>> {
        let conn = self.open_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, trigger_kind, window_start_ms, window_end_ms,
                        last_event_seq, summary_md, metrics_json, created_by, created_at_ms
                 FROM performance_reports
                 WHERE project_id = ?1
                 ORDER BY created_at_ms DESC, id DESC",
            )
            .map_err(map_sql)?;

        let mut reports = stmt
            .query_map([project_id], row_to_report_without_recs)
            .map_err(map_sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sql)?;

        for report in &mut reports {
            report.recommendations = load_report_recommendations(&conn, &report.id)?;
        }
        Ok(reports)
    }

    pub fn get_report(
        &self,
        project_id: &str,
        report_id: &str,
    ) -> ApiResult<Option<PerformanceReport>> {
        let conn = self.open_conn()?;
        let mut report = match conn
            .query_row(
                "SELECT id, project_id, trigger_kind, window_start_ms, window_end_ms,
                        last_event_seq, summary_md, metrics_json, created_by, created_at_ms
                 FROM performance_reports
                 WHERE project_id = ?1 AND id = ?2",
                params![project_id, report_id],
                row_to_report_without_recs,
            )
            .optional()
            .map_err(map_sql)?
        {
            Some(r) => r,
            None => return Ok(None),
        };
        report.recommendations = load_report_recommendations(&conn, &report.id)?;
        Ok(Some(report))
    }

    pub fn get_recommendation(
        &self,
        project_id: &str,
        rec_id: &str,
    ) -> ApiResult<Option<InsightRecommendation>> {
        let conn = self.open_conn()?;
        conn.query_row(
            "SELECT id, report_id, project_id, kind, title, rationale, severity,
                    status, target_entity_id, promoted_entity_kind, promoted_entity_id, created_at_ms
             FROM insight_recommendations
             WHERE project_id = ?1 AND id = ?2",
            params![project_id, rec_id],
            row_to_recommendation,
        )
        .optional()
        .map_err(map_sql)
    }

    /// Atomically promote an `open` recommendation into a canonical `Task`, `Decision`,
    /// `project_admin`-gated `[HarnessTweak]` `Decision`, or `Prune` (cancel target task / spawn cleanup task).
    ///
    /// Rejects duplicate promotion with `409 Conflict` and non-admin `HarnessTweak` promotion
    /// with `403 Forbidden`.
    pub fn promote_recommendation(
        &self,
        storage: &dyn Storage,
        actor: &ActorContext,
        is_project_admin: bool,
        project_id: &str,
        rec_id: &str,
    ) -> ApiResult<PromoteRecommendationResult> {
        // Step 1: Atomically claim `status = 'open' -> 'promoted'` inside a short IMMEDIATE tx
        // so concurrent promotions cannot race, and release the write lock before invoking `storage`.
        let rec = {
            let mut conn = self.open_conn()?;
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(map_sql)?;

            let Some(rec) = tx
                .query_row(
                    "SELECT id, report_id, project_id, kind, title, rationale, severity,
                            status, target_entity_id, promoted_entity_kind, promoted_entity_id, created_at_ms
                     FROM insight_recommendations
                     WHERE project_id = ?1 AND id = ?2",
                    params![project_id, rec_id],
                    row_to_recommendation,
                )
                .optional()
                .map_err(map_sql)?
            else {
                return Err(ApiError::NotFound(format!(
                    "recommendation {rec_id} not found"
                )));
            };

            if rec.kind == RecommendationKind::HarnessTweak && !is_project_admin {
                return Err(ApiError::Forbidden(
                    "promoting a harness_tweak recommendation requires project_admin role".into(),
                ));
            }

            if rec.status != RecommendationStatus::Open {
                return Err(ApiError::Conflict(format!(
                    "recommendation {rec_id} is already {}",
                    rec.status.as_str()
                )));
            }

            let changed = tx
                .execute(
                    "UPDATE insight_recommendations
                     SET status = 'promoted'
                     WHERE id = ?1 AND project_id = ?2 AND status = 'open'",
                    params![rec_id, project_id],
                )
                .map_err(map_sql)?;
            if changed != 1 {
                return Err(ApiError::Conflict(format!(
                    "recommendation {rec_id} was already promoted or dismissed"
                )));
            }
            tx.commit().map_err(map_sql)?;
            rec
        };

        // Step 2: Create the canonical entity in `Storage`. On error, roll back status to `open`.
        let pid = ProjectId(project_id.to_string());
        let created: ApiResult<(String, String)> = match rec.kind {
            RecommendationKind::Task => storage
                .create_task(
                    actor,
                    CreateTaskInput {
                        project_id: pid,
                        epic_id: None,
                        milestone_id: None,
                        title: rec.title.clone(),
                        description: rec.rationale.clone(),
                        priority: severity_to_priority(&rec.severity),
                        size: TaskSize::M,
                        area_tags: vec!["insight".into()],
                        assignee_principal_id: None,
                    },
                )
                .map(|t| ("task".to_string(), t.id.0))
                .map_err(ApiError::from),
            RecommendationKind::Decision => storage
                .create_decision(
                    actor,
                    CreateDecisionInput {
                        project_id: pid,
                        question_id: None,
                        task_id: None,
                        epic_id: None,
                        title: rec.title.clone(),
                        body: rec.rationale.clone(),
                        alternatives: Vec::new(),
                        status: DecisionStatus::Proposed,
                    },
                )
                .map(|d| ("decision".to_string(), d.id.0))
                .map_err(ApiError::from),
            RecommendationKind::HarnessTweak => {
                let title = if rec.title.starts_with("[HarnessTweak]") {
                    rec.title.clone()
                } else {
                    format!("[HarnessTweak] {}", rec.title)
                };
                storage
                    .create_decision(
                        actor,
                        CreateDecisionInput {
                            project_id: pid,
                            question_id: None,
                            task_id: None,
                            epic_id: None,
                            title,
                            body: rec.rationale.clone(),
                            alternatives: Vec::new(),
                            status: DecisionStatus::Proposed,
                        },
                    )
                    .map(|d| ("decision".to_string(), d.id.0))
                    .map_err(ApiError::from)
            }
            RecommendationKind::Prune => {
                if let Some(target_tid) = rec.target_entity_id.clone() {
                    let tid = TaskId(target_tid.clone());
                    let task = storage.get_task(&tid).map_err(ApiError::from)?;
                    if task.project_id.0 != project_id {
                        return Err(ApiError::BadRequest(format!(
                            "prune target task {target_tid} does not belong to project {project_id}"
                        )));
                    }
                    if task.deleted_at_ms.is_none()
                        && task.status != TaskStatus::Cancelled
                        && task.status != TaskStatus::Done
                    {
                        storage
                            .transition_task(
                                actor,
                                &tid,
                                TaskTransition::Cancel {
                                    reason: format!(
                                        "Pruned via analyst recommendation {}: {}",
                                        rec.id, rec.title
                                    ),
                                },
                                None,
                            )
                            .map_err(ApiError::from)?;
                    }
                    Ok(("task_cancelled".to_string(), target_tid))
                } else {
                    let title =
                        if rec.title.starts_with("[Prune]") || rec.title.starts_with("Prune") {
                            rec.title.clone()
                        } else {
                            format!("[Prune] {}", rec.title)
                        };
                    storage
                        .create_task(
                            actor,
                            CreateTaskInput {
                                project_id: pid,
                                epic_id: None,
                                milestone_id: None,
                                title,
                                description: rec.rationale.clone(),
                                priority: severity_to_priority(&rec.severity),
                                size: TaskSize::M,
                                area_tags: vec!["insight".into(), "prune".into()],
                                assignee_principal_id: None,
                            },
                        )
                        .map(|t| ("task".to_string(), t.id.0))
                        .map_err(ApiError::from)
                }
            }
        };

        let (entity_kind, entity_id) = match created {
            Ok(pair) => pair,
            Err(err) => {
                if let Ok(conn) = self.open_conn() {
                    let _ = conn.execute(
                        "UPDATE insight_recommendations
                         SET status = 'open'
                         WHERE id = ?1 AND project_id = ?2 AND promoted_entity_id IS NULL",
                        params![rec_id, project_id],
                    );
                }
                return Err(err);
            }
        };

        // Step 3: Record the promoted entity link on the recommendation row.
        let conn = self.open_conn()?;
        conn.execute(
            "UPDATE insight_recommendations
             SET promoted_entity_kind = ?3, promoted_entity_id = ?4
             WHERE id = ?1 AND project_id = ?2",
            params![rec_id, project_id, entity_kind, entity_id],
        )
        .map_err(map_sql)?;

        let updated = InsightRecommendation {
            status: RecommendationStatus::Promoted,
            promoted_entity_kind: Some(entity_kind.clone()),
            promoted_entity_id: Some(entity_id.clone()),
            ..rec
        };

        Ok(PromoteRecommendationResult {
            recommendation: updated,
            promoted_entity_kind: entity_kind,
            promoted_entity_id: entity_id,
        })
    }

    /// Mark an `open` recommendation as `dismissed`.
    pub fn dismiss_recommendation(
        &self,
        project_id: &str,
        rec_id: &str,
    ) -> ApiResult<InsightRecommendation> {
        let mut conn = self.open_conn()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(map_sql)?;

        let Some(mut rec) = tx
            .query_row(
                "SELECT id, report_id, project_id, kind, title, rationale, severity,
                        status, target_entity_id, promoted_entity_kind, promoted_entity_id, created_at_ms
                 FROM insight_recommendations
                 WHERE project_id = ?1 AND id = ?2",
                params![project_id, rec_id],
                row_to_recommendation,
            )
            .optional()
            .map_err(map_sql)?
        else {
            return Err(ApiError::NotFound(format!(
                "recommendation {rec_id} not found"
            )));
        };

        if rec.status == RecommendationStatus::Promoted {
            return Err(ApiError::Conflict(format!(
                "recommendation {rec_id} is already promoted and cannot be dismissed"
            )));
        }

        if rec.status == RecommendationStatus::Open {
            tx.execute(
                "UPDATE insight_recommendations SET status = 'dismissed'
                 WHERE id = ?1 AND project_id = ?2 AND status = 'open'",
                params![rec_id, project_id],
            )
            .map_err(map_sql)?;
            rec.status = RecommendationStatus::Dismissed;
        }
        tx.commit().map_err(map_sql)?;
        Ok(rec)
    }
}

// ---------------------------------------------------------------------------
// Schema & Row Mapping Helpers
// ---------------------------------------------------------------------------

pub fn ensure_schema(conn: &Connection) -> ApiResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS performance_reports (
            id              TEXT PRIMARY KEY,
            project_id      TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
            trigger_kind    TEXT NOT NULL,
            window_start_ms INTEGER NOT NULL,
            window_end_ms   INTEGER NOT NULL,
            last_event_seq  INTEGER NOT NULL,
            summary_md      TEXT NOT NULL,
            metrics_json    TEXT NOT NULL,
            created_by      TEXT NOT NULL,
            created_at_ms   INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_perf_reports_project
            ON performance_reports(project_id, created_at_ms DESC);

        CREATE TABLE IF NOT EXISTS insight_recommendations (
            id                   TEXT PRIMARY KEY,
            report_id            TEXT NOT NULL REFERENCES performance_reports(id) ON DELETE CASCADE,
            project_id           TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
            kind                 TEXT NOT NULL CHECK (kind IN ('task', 'decision', 'harness_tweak', 'prune')),
            title                TEXT NOT NULL,
            rationale            TEXT NOT NULL,
            severity             TEXT NOT NULL,
            status               TEXT NOT NULL DEFAULT 'open'
                                     CHECK (status IN ('open', 'promoted', 'dismissed')),
            target_entity_id     TEXT,
            promoted_entity_kind TEXT,
            promoted_entity_id   TEXT,
            created_at_ms        INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_insight_recs_report
            ON insight_recommendations(report_id);
        CREATE INDEX IF NOT EXISTS idx_insight_recs_project
            ON insight_recommendations(project_id, status);

        CREATE TABLE IF NOT EXISTS analyst_runs (
            project_id     TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
            last_event_seq INTEGER NOT NULL DEFAULT 0,
            last_run_at_ms INTEGER NOT NULL
        );",
    )
    .map_err(map_sql)?;

    // Safe migration for pre-existing databases whose `insight_recommendations` table
    // predates `kind = 'prune'` and the `target_entity_id` column.
    let existing_ddl: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'insight_recommendations'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql)?;

    if let Some(ddl) = existing_ddl
        && (!ddl.contains("'prune'") || !ddl.contains("target_entity_id"))
    {
        let select_target = if ddl.contains("target_entity_id") {
            "target_entity_id"
        } else {
            "NULL"
        };
        let migration_sql = format!(
            "SAVEPOINT migrate_insight_recs_v2;
             CREATE TABLE insight_recommendations_new (
                 id                   TEXT PRIMARY KEY,
                 report_id            TEXT NOT NULL REFERENCES performance_reports(id) ON DELETE CASCADE,
                 project_id           TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 kind                 TEXT NOT NULL CHECK (kind IN ('task', 'decision', 'harness_tweak', 'prune')),
                 title                TEXT NOT NULL,
                 rationale            TEXT NOT NULL,
                 severity             TEXT NOT NULL,
                 status               TEXT NOT NULL DEFAULT 'open'
                                          CHECK (status IN ('open', 'promoted', 'dismissed')),
                 target_entity_id     TEXT,
                 promoted_entity_kind TEXT,
                 promoted_entity_id   TEXT,
                 created_at_ms        INTEGER NOT NULL
             );
             INSERT INTO insight_recommendations_new (
                 id, report_id, project_id, kind, title, rationale, severity,
                 status, target_entity_id, promoted_entity_kind, promoted_entity_id, created_at_ms
             )
             SELECT id, report_id, project_id, kind, title, rationale, severity,
                    status, {select_target}, promoted_entity_kind, promoted_entity_id, created_at_ms
             FROM insight_recommendations;
             DROP TABLE insight_recommendations;
             ALTER TABLE insight_recommendations_new RENAME TO insight_recommendations;
             CREATE INDEX IF NOT EXISTS idx_insight_recs_report
                 ON insight_recommendations(report_id);
             CREATE INDEX IF NOT EXISTS idx_insight_recs_project
                 ON insight_recommendations(project_id, status);
             RELEASE SAVEPOINT migrate_insight_recs_v2;"
        );
        if let Err(err) = conn.execute_batch(&migration_sql) {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT migrate_insight_recs_v2;
                 RELEASE SAVEPOINT migrate_insight_recs_v2;",
            );
            return Err(map_sql(err));
        }
    }

    Ok(())
}

fn row_to_recommendation(r: &Row<'_>) -> rusqlite::Result<InsightRecommendation> {
    let kind_s: String = r.get("kind")?;
    let status_s: String = r.get("status")?;
    let kind = RecommendationKind::from_str(&kind_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::other(e)),
        )
    })?;
    let status = RecommendationStatus::from_str(&status_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::other(e)),
        )
    })?;
    Ok(InsightRecommendation {
        id: r.get("id")?,
        report_id: r.get("report_id")?,
        project_id: r.get("project_id")?,
        kind,
        title: r.get("title")?,
        rationale: r.get("rationale")?,
        severity: r.get("severity")?,
        status,
        target_entity_id: r.get("target_entity_id")?,
        promoted_entity_kind: r.get("promoted_entity_kind")?,
        promoted_entity_id: r.get("promoted_entity_id")?,
        created_at_ms: r.get("created_at_ms")?,
    })
}

fn row_to_report_without_recs(r: &Row<'_>) -> rusqlite::Result<PerformanceReport> {
    let metrics_json: String = r.get("metrics_json")?;
    let metrics: AnalystMetricsSnapshot = serde_json::from_str(&metrics_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(PerformanceReport {
        id: r.get("id")?,
        project_id: r.get("project_id")?,
        trigger_kind: r.get("trigger_kind")?,
        window_start_ms: r.get("window_start_ms")?,
        window_end_ms: r.get("window_end_ms")?,
        last_event_seq: r.get("last_event_seq")?,
        summary_md: r.get("summary_md")?,
        metrics,
        recommendations: Vec::new(),
        created_by: r.get("created_by")?,
        created_at_ms: r.get("created_at_ms")?,
    })
}

fn load_report_recommendations(
    conn: &Connection,
    report_id: &str,
) -> ApiResult<Vec<InsightRecommendation>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, report_id, project_id, kind, title, rationale, severity,
                    status, target_entity_id, promoted_entity_kind, promoted_entity_id, created_at_ms
             FROM insight_recommendations
             WHERE report_id = ?1
             ORDER BY created_at_ms ASC, id ASC",
        )
        .map_err(map_sql)?;
    let out = stmt
        .query_map([report_id], row_to_recommendation)
        .map_err(map_sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql)?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Meaningful Event Counter & All 7 Deterministic SQLite Query Suites
// ---------------------------------------------------------------------------

/// Count meaningful work events (`task.*`, `question.*`, `decision.*`, `approval.*`,
/// `milestone.*`, `epic.*`, `coordinator.*`, `capsule.*`, `gate.*`, `harness.*`) since `last_seq`.
pub fn count_meaningful_events_since(
    conn: &Connection,
    project_id: &str,
    last_seq: i64,
) -> ApiResult<(usize, i64)> {
    let mut stmt = conn
        .prepare(
            "SELECT seq, kind
             FROM events
             WHERE project_id = ?1 AND seq > ?2
             ORDER BY seq ASC",
        )
        .map_err(map_sql)?;

    let mut meaningful = 0usize;
    let mut latest_seq = last_seq;
    let rows = stmt
        .query_map(params![project_id, last_seq], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(map_sql)?;

    for row in rows {
        let (seq, kind) = row.map_err(map_sql)?;
        if seq > latest_seq {
            latest_seq = seq;
        }
        if is_meaningful_event_kind(&kind) {
            meaningful += 1;
        }
    }

    Ok((meaningful, latest_seq))
}

/// Run all 8 deterministic SQLite performance query suites against `conn`.
pub fn compute_metrics_snapshot(
    conn: &Connection,
    project_id: &str,
    window_start_ms: i64,
    window_end_ms: i64,
    now_ms: i64,
) -> ApiResult<AnalystMetricsSnapshot> {
    let human_starvation =
        query_human_starvation(conn, project_id, window_start_ms, window_end_ms, now_ms)?;
    let blocked_priority = query_blocked_priority(conn, project_id, now_ms)?;
    let loop_thrash = query_loop_thrash(conn, project_id, window_start_ms, window_end_ms)?;
    let harness_rejections =
        query_harness_rejections(conn, project_id, window_start_ms, window_end_ms)?;
    let sizing_accuracy = query_sizing_accuracy(conn, project_id, now_ms)?;
    let scope_creep = query_scope_creep(conn, project_id, window_start_ms, window_end_ms)?;
    let agent_effectiveness = query_agent_effectiveness(conn, project_id)?;
    let subtraction_pruning =
        query_subtraction_pruning(conn, project_id, window_start_ms, window_end_ms, now_ms)?;

    Ok(AnalystMetricsSnapshot {
        human_starvation,
        blocked_priority,
        loop_thrash,
        harness_rejections,
        sizing_accuracy,
        scope_creep,
        agent_effectiveness,
        subtraction_pruning,
    })
}

/// Suite 1: Human `Q#` response latency & true party idle-starvation ms via `questions` + `task_state_spans`.
fn query_human_starvation(
    conn: &Connection,
    project_id: &str,
    window_start_ms: i64,
    window_end_ms: i64,
    now_ms: i64,
) -> ApiResult<HumanStarvationMetrics> {
    // D47: a question is blocking when it is P0; the stored `blocking` column is legacy.
    let open_blocking_questions: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM questions
             WHERE project_id = ?1 AND state = 'open' AND priority = 0",
            [project_id],
            |r| r.get(0),
        )
        .map_err(map_sql)?;

    let mut q_stmt = conn
        .prepare(
            "SELECT state, priority, created_at_ms, resolved_at_ms
             FROM questions
             WHERE project_id = ?1
               AND created_at_ms <= ?3
               AND (resolved_at_ms IS NULL OR resolved_at_ms >= ?2)",
        )
        .map_err(map_sql)?;

    let mut latencies: Vec<i64> = Vec::new();
    let q_rows = q_stmt
        .query_map(params![project_id, window_start_ms, window_end_ms], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })
        .map_err(map_sql)?;

    for row in q_rows {
        let (state, priority, created_at_ms, resolved_at_ms) = row.map_err(map_sql)?;
        if let Some(res_ms) = resolved_at_ms {
            latencies.push((res_ms - created_at_ms).max(0));
        } else if state == "open" && priority == 0 {
            latencies.push((now_ms - created_at_ms).max(0));
        }
    }
    latencies.sort_unstable();

    let avg_question_latency_ms = if latencies.is_empty() {
        0
    } else {
        latencies.iter().copied().sum::<i64>() / (latencies.len() as i64)
    };
    let p90_question_latency_ms = percentile_i64(&latencies, 0.90);

    let mut span_stmt = conn
        .prepare(
            "SELECT task_id, started_at_ms, COALESCE(ended_at_ms, ?4) AS eff_end_ms
             FROM task_state_spans
             WHERE project_id = ?1
               AND status = 'stalled'
               AND stall_question_id IS NOT NULL
               AND started_at_ms <= ?3
               AND COALESCE(ended_at_ms, ?4) >= ?2",
        )
        .map_err(map_sql)?;

    let mut party_idle_starvation_ms: i64 = 0;
    let mut starved_tasks: HashSet<String> = HashSet::new();
    let span_rows = span_stmt
        .query_map(
            params![project_id, window_start_ms, window_end_ms, now_ms],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .map_err(map_sql)?;

    for row in span_rows {
        let (task_id, started_at_ms, eff_end_ms) = row.map_err(map_sql)?;
        let clamped_start = started_at_ms.max(window_start_ms);
        let clamped_end = eff_end_ms.min(window_end_ms.max(now_ms));
        let dur = (clamped_end - clamped_start).max(0);
        party_idle_starvation_ms = party_idle_starvation_ms.saturating_add(dur);
        starved_tasks.insert(task_id);
    }

    Ok(HumanStarvationMetrics {
        open_blocking_questions: open_blocking_questions.max(0) as usize,
        avg_question_latency_ms,
        p90_question_latency_ms,
        party_idle_starvation_ms,
        starved_task_count: starved_tasks.len(),
    })
}

/// Suite 2: High-priority (`P0` / `P1`) currently stalled/blocked tasks.
fn query_blocked_priority(
    conn: &Connection,
    project_id: &str,
    now_ms: i64,
) -> ApiResult<BlockedPriorityMetrics> {
    let mut stmt = conn
        .prepare(
            "SELECT t.id, t.priority, t.blocked_ms_accum, t.updated_at_ms,
                    (SELECT MIN(s.started_at_ms)
                     FROM task_state_spans s
                     WHERE s.task_id = t.id
                       AND s.status = 'stalled'
                       AND s.ended_at_ms IS NULL) AS open_stall_start
             FROM tasks t
             WHERE t.project_id = ?1
               AND t.deleted_at_ms IS NULL
               AND t.status = 'stalled'
               AND t.priority <= 1
             ORDER BY t.priority ASC, t.created_at_ms ASC",
        )
        .map_err(map_sql)?;

    let mut blocked_p0_count = 0usize;
    let mut blocked_p1_count = 0usize;
    let mut longest_blocked_ms = 0i64;
    let mut blocked_task_ids = Vec::new();

    let rows = stmt
        .query_map([project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })
        .map_err(map_sql)?;

    for row in rows {
        let (id, priority, blocked_accum, updated_at_ms, open_stall_start) =
            row.map_err(map_sql)?;
        if priority == 0 {
            blocked_p0_count += 1;
        } else if priority == 1 {
            blocked_p1_count += 1;
        }
        let open_dur = open_stall_start
            .map(|st| (now_ms - st).max(0))
            .unwrap_or_else(|| (now_ms - updated_at_ms).max(0));
        let total_blocked = blocked_accum.max(0).saturating_add(open_dur);
        longest_blocked_ms = longest_blocked_ms.max(total_blocked);
        blocked_task_ids.push(id);
    }

    Ok(BlockedPriorityMetrics {
        blocked_p0_count,
        blocked_p1_count,
        longest_blocked_ms,
        blocked_task_ids,
    })
}

/// Suite 3: Review oscillation (`review_cycle >= 2`, `harness_retry_count >= 2`, or repeated
/// `in_review` spans) and commit thrashing (`>= 4` task updates/checkpoints in window).
fn query_loop_thrash(
    conn: &Connection,
    project_id: &str,
    window_start_ms: i64,
    window_end_ms: i64,
) -> ApiResult<LoopThrashMetrics> {
    let mut stmt = conn
        .prepare(
            "SELECT t.id, t.review_cycle, t.harness_retry_count,
                    (SELECT COUNT(*)
                     FROM task_state_spans s
                     WHERE s.task_id = t.id AND s.status = 'in_review') AS review_spans
             FROM tasks t
             WHERE t.project_id = ?1
               AND t.deleted_at_ms IS NULL
             ORDER BY t.created_at_ms ASC",
        )
        .map_err(map_sql)?;

    let mut review_oscillation_tasks = Vec::new();
    let mut total_rework_cycles = 0u32;

    let rows = stmt
        .query_map([project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(map_sql)?;

    for row in rows {
        let (id, review_cycle, harness_retry, review_spans) = row.map_err(map_sql)?;
        let rc = review_cycle.max(0) as u32;
        let hr = harness_retry.max(0) as u32;
        let rs = review_spans.max(0) as u32;
        if rc >= 2 || hr >= 2 || rs >= 2 {
            review_oscillation_tasks.push(id);
            let cycles = rc.max(hr).max(rs.saturating_sub(1));
            total_rework_cycles = total_rework_cycles.saturating_add(cycles);
        }
    }

    let mut thrash_stmt = conn
        .prepare(
            "SELECT entity_id
             FROM events
             WHERE project_id = ?1
               AND entity_kind = 'task'
               AND entity_id IS NOT NULL
               AND kind IN ('task.updated', 'capsule.checkpointed')
               AND created_at_ms BETWEEN ?2 AND ?3
             GROUP BY entity_id
             HAVING COUNT(*) >= 4
             ORDER BY COUNT(*) DESC, entity_id ASC",
        )
        .map_err(map_sql)?;

    let commit_thrash_tasks = thrash_stmt
        .query_map(params![project_id, window_start_ms, window_end_ms], |r| {
            r.get::<_, String>(0)
        })
        .map_err(map_sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql)?;

    Ok(LoopThrashMetrics {
        review_oscillation_tasks,
        commit_thrash_tasks,
        total_rework_cycles,
    })
}

/// Suite 4: Harness & review rejection clusters and first-pass rate from `approvals` + `events`.
fn query_harness_rejections(
    conn: &Connection,
    project_id: &str,
    window_start_ms: i64,
    window_end_ms: i64,
) -> ApiResult<HarnessRejectionMetrics> {
    let mut stmt = conn
        .prepare(
            "SELECT a.entity_kind, a.entity_id, a.verdict, a.note,
                    COALESCE(t.review_cycle, 0) AS review_cycle,
                    COALESCE(t.harness_retry_count, 0) AS harness_retry_count
             FROM approvals a
             LEFT JOIN tasks t ON a.entity_kind = 'task' AND t.id = a.entity_id
             WHERE a.project_id = ?1
               AND a.verdict IN ('approved', 'changes_requested', 'rejected')
               AND a.updated_at_ms BETWEEN ?2 AND ?3",
        )
        .map_err(map_sql)?;

    let mut total_rejections = 0usize;
    let mut reason_counts: HashMap<String, usize> = HashMap::new();
    // Map (entity_kind, entity_id) -> (has_approved, has_rejected, review_cycle, harness_retry)
    let mut entity_status: HashMap<(String, String), (bool, bool, i64, i64)> = HashMap::new();

    let rows = stmt
        .query_map(params![project_id, window_start_ms, window_end_ms], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })
        .map_err(map_sql)?;

    for row in rows {
        let (ek, eid, verdict, note, review_cycle, harness_retry) = row.map_err(map_sql)?;
        let entry =
            entity_status
                .entry((ek, eid))
                .or_insert((false, false, review_cycle, harness_retry));
        entry.2 = entry.2.max(review_cycle);
        entry.3 = entry.3.max(harness_retry);

        if verdict == "approved" {
            entry.0 = true;
        } else {
            entry.1 = true;
            total_rejections += 1;
            let reason = note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unspecified")
                .to_string();
            *reason_counts.entry(reason).or_insert(0) += 1;
        }
    }

    // Also include explicit harness/gate failure events emitted by Phase 4b.
    let mut ev_stmt = conn
        .prepare(
            "SELECT entity_id, payload_json
             FROM events
             WHERE project_id = ?1
               AND kind IN ('gate.failed', 'harness.rejected')
               AND created_at_ms BETWEEN ?2 AND ?3",
        )
        .map_err(map_sql)?;

    let ev_rows = ev_stmt
        .query_map(params![project_id, window_start_ms, window_end_ms], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(map_sql)?;

    for row in ev_rows {
        let (entity_id, payload_json) = row.map_err(map_sql)?;
        total_rejections += 1;
        let reason = serde_json::from_str::<serde_json::Value>(&payload_json)
            .ok()
            .and_then(|v| {
                v.get("reason")
                    .or_else(|| v.get("summary"))
                    .or_else(|| v.get("gate"))
                    .and_then(|s| s.as_str())
                    .map(|s| s.trim().to_string())
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "harness_gate_failed".into());
        *reason_counts.entry(reason).or_insert(0) += 1;
        if let Some(eid) = entity_id {
            let entry = entity_status
                .entry(("task".into(), eid))
                .or_insert((false, false, 0, 1));
            entry.1 = true;
        }
    }

    let mut top_rejection_reasons: Vec<(String, usize)> = reason_counts.into_iter().collect();
    top_rejection_reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_rejection_reasons.truncate(10);

    let total_reviewed = entity_status.len();
    let first_pass_count = entity_status
        .values()
        .filter(|(has_app, has_rej, rc, hr)| *has_app && !*has_rej && *rc <= 1 && *hr == 0)
        .count();

    let first_pass_rate_pct = (first_pass_count * 100)
        .checked_div(total_reviewed)
        .map(|pct| pct.min(100) as u8);

    Ok(HarnessRejectionMetrics {
        total_rejections,
        top_rejection_reasons,
        first_pass_rate_pct,
    })
}

/// Suite 5: Active-time sizing calibration across `XS..XL` buckets from completed tasks + `in_progress` spans.
fn query_sizing_accuracy(
    conn: &Connection,
    project_id: &str,
    now_ms: i64,
) -> ApiResult<SizingAccuracyMetrics> {
    let mut stmt = conn
        .prepare(
            "SELECT t.size, t.active_ms_accum,
                    COALESCE((
                        SELECT SUM(MAX(0, COALESCE(s.ended_at_ms, t.completed_at_ms, ?2) - s.started_at_ms))
                        FROM task_state_spans s
                        WHERE s.task_id = t.id AND s.status = 'in_progress'
                    ), 0) AS span_active_ms
             FROM tasks t
             WHERE t.project_id = ?1
               AND t.deleted_at_ms IS NULL
               AND t.status = 'done'",
        )
        .map_err(map_sql)?;

    let mut grouped: BTreeMap<TaskSize, Vec<i64>> = BTreeMap::new();
    let rows = stmt
        .query_map(params![project_id, now_ms], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(map_sql)?;

    for row in rows {
        let (size_s, active_accum, span_active) = row.map_err(map_sql)?;
        let Ok(size) = TaskSize::from_str(&size_s) else {
            continue;
        };
        let active_ms = if span_active > 0 {
            span_active
        } else {
            active_accum.max(0)
        };
        grouped.entry(size).or_default().push(active_ms);
    }

    let mut stats: Vec<(TaskSize, usize, i64, i64)> = Vec::new();
    for (size, mut samples) in grouped {
        samples.sort_unstable();
        let p50 = percentile_i64(&samples, 0.50);
        let p85 = percentile_i64(&samples, 0.85);
        stats.push((size, samples.len(), p50, p85));
    }

    // Anchor baseline ms-per-weight to `M` when present with positive p50; otherwise median rate.
    let baseline_ms_per_weight = stats
        .iter()
        .find(|(sz, _, p50, _)| *sz == TaskSize::M && *p50 > 0)
        .map(|(sz, _, p50, _)| (*p50 as f64) / (sz.weight() as f64))
        .unwrap_or_else(|| {
            let mut rates: Vec<f64> = stats
                .iter()
                .filter(|(_, _, p50, _)| *p50 > 0)
                .map(|(sz, _, p50, _)| (*p50 as f64) / (sz.weight() as f64))
                .collect();
            rates.sort_by(|a, b| a.total_cmp(b));
            if rates.is_empty() {
                0.0
            } else {
                rates[rates.len() / 2]
            }
        });

    let buckets = stats
        .into_iter()
        .map(|(size, sample_count, p50_active_ms, p85_active_ms)| {
            let expected_ratio_drift_pct =
                compute_sizing_drift_pct(size, p50_active_ms, baseline_ms_per_weight);
            SizeBucketAccuracy {
                size,
                sample_count,
                p50_active_ms,
                p85_active_ms,
                expected_ratio_drift_pct,
            }
        })
        .collect();

    Ok(SizingAccuracyMetrics { buckets })
}

/// Suite 6: Scope-creep delta from `scope_ledger`.
fn query_scope_creep(
    conn: &Connection,
    project_id: &str,
    window_start_ms: i64,
    window_end_ms: i64,
) -> ApiResult<ScopeCreepMetrics> {
    let mut stmt = conn
        .prepare(
            "SELECT delta_total_weight, reason, created_at_ms
             FROM scope_ledger
             WHERE project_id = ?1
               AND created_at_ms <= ?2
             ORDER BY created_at_ms ASC, event_seq ASC",
        )
        .map_err(map_sql)?;

    let entries = stmt
        .query_map(params![project_id, window_end_ms], |r| {
            Ok((
                r.get::<_, i32>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(map_sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql)?;

    let has_pre_window = entries.iter().any(|(_, _, ts)| *ts < window_start_ms);

    let mut baseline_weight: i32 = 0;
    let mut added_weight: i32 = 0;
    let mut removed_weight: i32 = 0;

    if has_pre_window {
        for (delta, _reason, ts) in entries {
            if ts < window_start_ms {
                baseline_weight += delta;
            } else if delta > 0 {
                added_weight += delta;
            } else if delta < 0 {
                removed_weight += -delta;
            }
        }
    } else {
        for (delta, reason, _ts) in entries {
            if reason == "created" && delta > 0 {
                baseline_weight += delta;
            } else if delta > 0 {
                added_weight += delta;
            } else if delta < 0 {
                removed_weight += -delta;
            }
        }
    }

    baseline_weight = baseline_weight.max(0);
    let net_scope_delta_weight = added_weight - removed_weight;
    let scope_creep_pct = if baseline_weight > 0 {
        ((net_scope_delta_weight as f64 / baseline_weight as f64) * 100.0).round() as i32
    } else {
        0
    };

    Ok(ScopeCreepMetrics {
        baseline_weight,
        added_weight,
        removed_weight,
        net_scope_delta_weight,
        scope_creep_pct,
    })
}

/// Suite 7: Cross-agent and cross-tool first-pass approval effectiveness.
fn query_agent_effectiveness(
    conn: &Connection,
    project_id: &str,
) -> ApiResult<AgentToolEffectivenessMetrics> {
    // 1. Collect principals participating in project agents or assigned to tasks.
    let mut principals: HashMap<String, (String, Option<String>, bool)> = HashMap::new();

    {
        let mut stmt = conn
            .prepare(
                "SELECT pa.principal_id, p.handle, COALESCE(pa.tool, p.tool) AS tool, pa.role_profile
                 FROM project_agents pa
                 JOIN principals p ON p.id = pa.principal_id
                 WHERE pa.project_id = ?1",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([project_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(map_sql)?;
        for row in rows {
            let (pid, handle, tool, role) = row.map_err(map_sql)?;
            let include_if_idle = role != "analyst";
            principals.insert(pid, (handle, tool, include_if_idle));
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT t.assignee_principal_id, p.handle, p.tool
                 FROM tasks t
                 JOIN principals p ON p.id = t.assignee_principal_id
                 WHERE t.project_id = ?1
                   AND t.deleted_at_ms IS NULL
                   AND t.assignee_principal_id IS NOT NULL",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([project_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(map_sql)?;
        for row in rows {
            let (pid, handle, tool) = row.map_err(map_sql)?;
            principals.entry(pid).or_insert((handle, tool, false));
        }
    }

    // 2. Load task approvals grouped by task_id.
    let mut task_approvals: HashMap<String, (bool, usize)> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT entity_id, verdict
                 FROM approvals
                 WHERE project_id = ?1
                   AND entity_kind = 'task'
                   AND verdict IN ('approved', 'changes_requested', 'rejected')",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([project_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(map_sql)?;
        for row in rows {
            let (tid, verdict) = row.map_err(map_sql)?;
            let entry = task_approvals.entry(tid).or_insert((false, 0));
            if verdict == "approved" {
                entry.0 = true;
            } else {
                entry.1 += 1;
            }
        }
    }

    // 3. Aggregate per-principal counts over assigned tasks.
    #[derive(Default)]
    struct Acc {
        completed_tasks: usize,
        approved_first_pass: usize,
        changes_requested: usize,
        reviewed_tasks: usize,
    }
    let mut stats: HashMap<String, Acc> = HashMap::new();

    {
        let mut stmt = conn
            .prepare(
                "SELECT id, assignee_principal_id, status, review_cycle, harness_retry_count
                 FROM tasks
                 WHERE project_id = ?1
                   AND deleted_at_ms IS NULL
                   AND assignee_principal_id IS NOT NULL",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([project_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(map_sql)?;
        for row in rows {
            let (tid, assignee_id, status, review_cycle, harness_retry) = row.map_err(map_sql)?;
            let acc = stats.entry(assignee_id).or_default();
            if status == "done" {
                acc.completed_tasks += 1;
            }
            if let Some((has_approved, rej_count)) = task_approvals.get(&tid) {
                acc.changes_requested += *rej_count;
                if *has_approved || *rej_count > 0 {
                    acc.reviewed_tasks += 1;
                    if *has_approved && *rej_count == 0 && review_cycle <= 1 && harness_retry == 0 {
                        acc.approved_first_pass += 1;
                    }
                }
            }
        }
    }

    let mut rows = Vec::new();
    for (pid, (handle, tool, include_if_idle)) in principals {
        let acc = stats.remove(&pid).unwrap_or_default();
        if !include_if_idle
            && acc.completed_tasks == 0
            && acc.reviewed_tasks == 0
            && acc.changes_requested == 0
        {
            continue;
        }
        let first_pass_approval_pct = (acc.approved_first_pass * 100)
            .checked_div(acc.reviewed_tasks)
            .map(|pct| pct.min(100) as u8);
        rows.push(PrincipalEffectiveness {
            principal_id: pid,
            handle,
            tool,
            completed_tasks: acc.completed_tasks,
            approved_first_pass: acc.approved_first_pass,
            changes_requested: acc.changes_requested,
            first_pass_approval_pct,
        });
    }

    rows.sort_by(|a, b| {
        b.completed_tasks
            .cmp(&a.completed_tasks)
            .then_with(|| a.handle.cmp(&b.handle))
    });

    Ok(AgentToolEffectivenessMetrics { rows })
}

/// Suite 8: Subtraction & pruning signals (stale defined, abandoned stalled, superseded duplicates,
/// high-bloat area tags, and net subtracted tasks in window).
fn query_subtraction_pruning(
    conn: &Connection,
    project_id: &str,
    window_start_ms: i64,
    window_end_ms: i64,
    now_ms: i64,
) -> ApiResult<SubtractionPruningMetrics> {
    struct TaskRow {
        id: String,
        code: String,
        title: String,
        description: String,
        status: String,
        area_tags_json: String,
        review_cycle: i64,
        harness_retry_count: i64,
        stall_question_id: Option<String>,
        updated_at_ms: i64,
    }

    // 1. Load all non-deleted tasks in the project.
    let tasks: Vec<TaskRow> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, code, title, description, status, area_tags_json,
                        review_cycle, harness_retry_count, stall_question_id, updated_at_ms
                 FROM tasks
                 WHERE project_id = ?1
                   AND deleted_at_ms IS NULL",
            )
            .map_err(map_sql)?;
        stmt.query_map([project_id], |r| {
            Ok(TaskRow {
                id: r.get(0)?,
                code: r.get(1)?,
                title: r.get(2)?,
                description: r.get(3)?,
                status: r.get(4)?,
                area_tags_json: r.get(5)?,
                review_cycle: r.get(6)?,
                harness_retry_count: r.get(7)?,
                stall_question_id: r.get(8)?,
                updated_at_ms: r.get(9)?,
            })
        })
        .map_err(map_sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql)?
    };

    // 2. Load active task leases (`expires_at_ms > now_ms`).
    let active_leases: HashSet<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT task_id
                 FROM task_leases
                 WHERE project_id = ?1
                   AND expires_at_ms > ?2",
            )
            .map_err(map_sql)?;
        stmt.query_map(params![project_id, now_ms], |r| r.get::<_, String>(0))
            .map_err(map_sql)?
            .collect::<Result<HashSet<_>, _>>()
            .map_err(map_sql)?
    };

    // 3. Load open blocking (P0, D47) question IDs.
    let open_blocking_questions: HashSet<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT id
                 FROM questions
                 WHERE project_id = ?1
                   AND state = 'open'
                   AND priority = 0",
            )
            .map_err(map_sql)?;
        stmt.query_map([project_id], |r| r.get::<_, String>(0))
            .map_err(map_sql)?
            .collect::<Result<HashSet<_>, _>>()
            .map_err(map_sql)?
    };

    // 4. Build normalized title set of `done` tasks for superseded-duplicate detection.
    let mut done_titles: HashSet<String> = HashSet::new();
    for t in &tasks {
        if t.status == "done" {
            let norm = t.title.trim().to_ascii_lowercase();
            if !norm.is_empty() {
                done_titles.insert(norm);
            }
        }
    }

    // 5. Classify unleased prune candidates in mutually exclusive priority order:
    //    superseded_duplicate -> abandoned_stalled -> stale_defined.
    let mut stale_defined_count = 0usize;
    let mut abandoned_stalled_count = 0usize;
    let mut superseded_task_count = 0usize;
    let mut prune_candidates: Vec<StaleTaskCandidate> = Vec::new();
    let mut prune_candidate_ids: HashSet<String> = HashSet::new();

    for t in &tasks {
        if active_leases.contains(&t.id) {
            continue;
        }
        let age_ms = (now_ms - t.updated_at_ms).max(0);
        let reason: Option<&'static str> = if t.status == "defined" {
            let norm_title = t.title.trim().to_ascii_lowercase();
            let is_superseded = (!norm_title.is_empty() && done_titles.contains(&norm_title))
                || norm_title.contains("superseded")
                || t.description.to_ascii_lowercase().contains("superseded");
            if is_superseded {
                superseded_task_count += 1;
                Some("superseded_duplicate")
            } else if age_ms >= STALE_DEFINED_AGE_MS {
                stale_defined_count += 1;
                Some("stale_defined")
            } else {
                None
            }
        } else if t.status == "stalled"
            && age_ms >= ABANDONED_STALLED_AGE_MS
            && t.stall_question_id
                .as_deref()
                .is_none_or(|qid| !open_blocking_questions.contains(qid))
        {
            abandoned_stalled_count += 1;
            Some("abandoned_stalled")
        } else {
            None
        };

        if let Some(reason) = reason {
            prune_candidate_ids.insert(t.id.clone());
            prune_candidates.push(StaleTaskCandidate {
                task_id: t.id.clone(),
                code: t.code.clone(),
                title: t.title.clone(),
                status: t.status.clone(),
                age_ms,
                reason: reason.to_string(),
            });
        }
    }

    fn reason_rank(reason: &str) -> u8 {
        match reason {
            "superseded_duplicate" => 0,
            "abandoned_stalled" => 1,
            "stale_defined" => 2,
            _ => 3,
        }
    }

    prune_candidates.sort_by(|a, b| {
        reason_rank(&a.reason)
            .cmp(&reason_rank(&b.reason))
            .then_with(|| b.age_ms.cmp(&a.age_ms))
            .then_with(|| a.code.cmp(&b.code))
    });

    // 6. Compute high-bloat areas across open tasks (`status NOT IN ('done', 'cancelled')`).
    #[derive(Default)]
    struct AreaAcc {
        open_task_count: usize,
        stale_task_count: usize,
        rework_cycles: u32,
    }
    let mut area_stats: HashMap<String, AreaAcc> = HashMap::new();
    for t in &tasks {
        if t.status == "done" || t.status == "cancelled" {
            continue;
        }
        let tags: Vec<String> = serde_json::from_str(&t.area_tags_json).unwrap_or_default();
        let unique_tags: HashSet<String> = tags
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let is_stale = prune_candidate_ids.contains(&t.id);
        let rework =
            (t.review_cycle.max(0) as u32).saturating_add(t.harness_retry_count.max(0) as u32);
        for tag in unique_tags {
            let acc = area_stats.entry(tag).or_default();
            acc.open_task_count += 1;
            if is_stale {
                acc.stale_task_count += 1;
            }
            acc.rework_cycles = acc.rework_cycles.saturating_add(rework);
        }
    }

    let mut high_bloat_areas: Vec<AreaBloatEntry> = area_stats
        .into_iter()
        .filter(|(_, acc)| {
            acc.open_task_count >= HIGH_BLOAT_AREA_OPEN_THRESHOLD
                && (acc.stale_task_count >= 2 || acc.rework_cycles >= 3)
        })
        .map(|(area_tag, acc)| AreaBloatEntry {
            area_tag,
            open_task_count: acc.open_task_count,
            stale_task_count: acc.stale_task_count,
            rework_cycles: acc.rework_cycles,
        })
        .collect();

    high_bloat_areas.sort_by(|a, b| {
        b.open_task_count
            .cmp(&a.open_task_count)
            .then_with(|| a.area_tag.cmp(&b.area_tag))
    });

    // 7. Count net subtracted tasks (cancelled or soft-deleted within the review window).
    let net_subtracted_tasks: i64 = conn
        .query_row(
            "SELECT COUNT(*)
             FROM tasks
             WHERE project_id = ?1
               AND (
                   (status = 'cancelled' AND updated_at_ms BETWEEN ?2 AND ?3)
                   OR (deleted_at_ms IS NOT NULL AND deleted_at_ms BETWEEN ?2 AND ?3)
               )",
            params![project_id, window_start_ms, window_end_ms],
            |r| r.get(0),
        )
        .map_err(map_sql)?;

    Ok(SubtractionPruningMetrics {
        stale_defined_count,
        abandoned_stalled_count,
        superseded_task_count,
        prune_candidates,
        high_bloat_areas,
        net_subtracted_tasks: net_subtracted_tasks.max(0) as usize,
    })
}
