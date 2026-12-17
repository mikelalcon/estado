//! Optional `analyst` Role: 8 Deterministic Performance Suites, Quiet-Skip Trigger & Insights Types (Phase 4c / 82, v2 / 89).

use crate::domain::TaskSize;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Strictly read-only + insights scopes granted to an `analyst` agent credential.
pub const ANALYST_DEFAULT_SCOPES: &[&str] = &["project:read", "agent:observe", "insight:write"];

/// Age threshold (14 days) after which an untouched, unleased `defined` task is flagged as stale.
pub const STALE_DEFINED_AGE_MS: i64 = 14 * 86_400_000;

/// Age threshold (7 days) after which an unleased `stalled` task without an open blocking Q# is flagged as abandoned.
pub const ABANDONED_STALLED_AGE_MS: i64 = 7 * 86_400_000;

/// Minimum open-task count for an area tag to be evaluated as high bloat.
pub const HIGH_BLOAT_AREA_OPEN_THRESHOLD: usize = 5;

/// Event kind prefixes considered meaningful work activity for the 0-token quiet-skip policy.
/// Pure read/chatter/presence/roster events (such as `agent.*`, `message.*`, `thread.*`) do not
/// trigger scheduled analyst runs on their own.
const MEANINGFUL_EVENT_PREFIXES: &[&str] = &[
    "task.",
    "question.",
    "decision.",
    "approval.",
    "milestone.",
    "epic.",
    "coordinator.",
    "capsule.",
    "gate.",
    "harness.",
];

/// Returns `true` if `event_kind` represents meaningful project work activity.
pub fn is_meaningful_event_kind(event_kind: &str) -> bool {
    MEANINGFUL_EVENT_PREFIXES
        .iter()
        .any(|prefix| event_kind.starts_with(prefix))
}

// ---------------------------------------------------------------------------
// 7 Deterministic Performance Metric Suites
// ---------------------------------------------------------------------------

/// Suite 1: Human `Q#` response latency & true party idle-starvation duration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanStarvationMetrics {
    pub open_blocking_questions: usize,
    pub avg_question_latency_ms: i64,
    pub p90_question_latency_ms: i64,
    pub party_idle_starvation_ms: i64,
    pub starved_task_count: usize,
}

/// Suite 2: High-priority (`P0` / `P1`) stalled/blocked work items.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedPriorityMetrics {
    pub blocked_p0_count: usize,
    pub blocked_p1_count: usize,
    pub longest_blocked_ms: i64,
    pub blocked_task_ids: Vec<String>,
}

/// Suite 3: Review-oscillation & commit-thrashing rework loops.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopThrashMetrics {
    pub review_oscillation_tasks: Vec<String>,
    pub commit_thrash_tasks: Vec<String>,
    pub total_rework_cycles: u32,
}

/// Suite 4: Harness & review rejection clusters and first-pass approval rate.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessRejectionMetrics {
    pub total_rejections: usize,
    pub top_rejection_reasons: Vec<(String, usize)>,
    pub first_pass_rate_pct: Option<u8>,
}

/// Sizing calibration stats for a single T-shirt bucket (`XS..XL`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeBucketAccuracy {
    pub size: TaskSize,
    pub sample_count: usize,
    pub p50_active_ms: i64,
    pub p85_active_ms: i64,
    pub expected_ratio_drift_pct: i32,
}

/// Suite 5: Active-time sizing accuracy across `XS..XL` buckets.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizingAccuracyMetrics {
    pub buckets: Vec<SizeBucketAccuracy>,
}

/// Suite 6: Milestone / project scope-creep delta from `scope_ledger`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeCreepMetrics {
    pub baseline_weight: i32,
    pub added_weight: i32,
    pub removed_weight: i32,
    pub net_scope_delta_weight: i32,
    pub scope_creep_pct: i32,
}

/// Per-principal / tool completion and first-pass approval metrics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrincipalEffectiveness {
    pub principal_id: String,
    pub handle: String,
    pub tool: Option<String>,
    pub completed_tasks: usize,
    pub approved_first_pass: usize,
    pub changes_requested: usize,
    pub first_pass_approval_pct: Option<u8>,
}

/// Suite 7: Cross-agent and cross-tool first-pass effectiveness.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentToolEffectivenessMetrics {
    pub rows: Vec<PrincipalEffectiveness>,
}

/// Candidate stale, abandoned, or superseded task flagged for pruning/cancellation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleTaskCandidate {
    pub task_id: String,
    pub code: String,
    pub title: String,
    pub status: String,
    pub age_ms: i64,
    pub reason: String,
}

/// Area tag exhibiting high open-task density combined with staleness or rework churn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AreaBloatEntry {
    pub area_tag: String,
    pub open_task_count: usize,
    pub stale_task_count: usize,
    pub rework_cycles: u32,
}

/// Suite 8: Subtraction & pruning metrics (stale defined, abandoned stalled, superseded, area bloat, net subtracted).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtractionPruningMetrics {
    pub stale_defined_count: usize,
    pub abandoned_stalled_count: usize,
    pub superseded_task_count: usize,
    pub prune_candidates: Vec<StaleTaskCandidate>,
    pub high_bloat_areas: Vec<AreaBloatEntry>,
    pub net_subtracted_tasks: usize,
}

/// Combined snapshot across all 8 deterministic SQLite metric suites.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalystMetricsSnapshot {
    pub human_starvation: HumanStarvationMetrics,
    pub blocked_priority: BlockedPriorityMetrics,
    pub loop_thrash: LoopThrashMetrics,
    pub harness_rejections: HarnessRejectionMetrics,
    pub sizing_accuracy: SizingAccuracyMetrics,
    pub scope_creep: ScopeCreepMetrics,
    pub agent_effectiveness: AgentToolEffectivenessMetrics,
    #[serde(default)]
    pub subtraction_pruning: SubtractionPruningMetrics,
}

// ---------------------------------------------------------------------------
// Reports & Recommendations
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendationKind {
    Task,
    Decision,
    HarnessTweak,
    Prune,
}

impl RecommendationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Decision => "decision",
            Self::HarnessTweak => "harness_tweak",
            Self::Prune => "prune",
        }
    }
}

impl FromStr for RecommendationKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "task" => Ok(Self::Task),
            "decision" => Ok(Self::Decision),
            "harness_tweak" => Ok(Self::HarnessTweak),
            "prune" => Ok(Self::Prune),
            _ => Err(format!("invalid recommendation kind: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendationStatus {
    Open,
    Promoted,
    Dismissed,
}

impl RecommendationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Promoted => "promoted",
            Self::Dismissed => "dismissed",
        }
    }
}

impl FromStr for RecommendationStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(Self::Open),
            "promoted" => Ok(Self::Promoted),
            "dismissed" => Ok(Self::Dismissed),
            _ => Err(format!("invalid recommendation status: {s:?}")),
        }
    }
}

/// Unpersisted recommendation draft emitted by deterministic heuristics or an analyst agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecommendation {
    pub kind: RecommendationKind,
    pub title: String,
    pub rationale: String,
    pub severity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_entity_id: Option<String>,
}

/// Persisted recommendation attached to a [`PerformanceReport`] supporting 1-click promotion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsightRecommendation {
    pub id: String,
    pub report_id: String,
    pub project_id: String,
    pub kind: RecommendationKind,
    pub title: String,
    pub rationale: String,
    pub severity: String,
    pub status: RecommendationStatus,
    #[serde(default)]
    pub target_entity_id: Option<String>,
    pub promoted_entity_kind: Option<String>,
    pub promoted_entity_id: Option<String>,
    pub created_at_ms: i64,
}

/// Persisted Agent Performance Review report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerformanceReport {
    pub id: String,
    pub project_id: String,
    pub trigger_kind: String,
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub last_event_seq: i64,
    pub summary_md: String,
    pub metrics: AnalystMetricsSnapshot,
    pub recommendations: Vec<InsightRecommendation>,
    pub created_by: String,
    pub created_at_ms: i64,
}

// ---------------------------------------------------------------------------
// 0-Token Quiet-Skip Trigger Policy (82.4)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalystTriggerReason {
    Scheduled,
    MilestoneClosed(String),
    Manual,
}

impl AnalystTriggerReason {
    pub fn as_trigger_kind(&self) -> String {
        match self {
            Self::Scheduled => "scheduled".to_string(),
            Self::MilestoneClosed(ms_id) if !ms_id.is_empty() => {
                format!("milestone_closed:{ms_id}")
            }
            Self::MilestoneClosed(_) => "milestone_closed".to_string(),
            Self::Manual => "manual".to_string(),
        }
    }
}

/// Returns `false` for scheduled runs when `meaningful_events_since_last_run == 0`
/// (0-token quiet-skip), and `true` for milestone-close hooks, manual invocations,
/// or scheduled runs with new meaningful events.
pub fn should_trigger_analyst(
    trigger: &AnalystTriggerReason,
    meaningful_events_since_last_run: usize,
) -> bool {
    match trigger {
        AnalystTriggerReason::Scheduled => meaningful_events_since_last_run > 0,
        AnalystTriggerReason::MilestoneClosed(_) | AnalystTriggerReason::Manual => true,
    }
}

// ---------------------------------------------------------------------------
// Pure Math & Deterministic Recommendation Synthesis
// ---------------------------------------------------------------------------

/// Compute a nearest-rank percentile (`0.0..=1.0`) on a pre-sorted slice of non-negative durations.
pub fn percentile_i64(sorted: &[i64], pct: f64) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    let clamped = pct.clamp(0.0, 1.0);
    let idx = ((sorted.len() as f64) * clamped).ceil() as usize;
    let pos = idx.saturating_sub(1).min(sorted.len() - 1);
    sorted[pos]
}

/// Compute percentage drift between observed `p50_ms` and the expected duration derived from
/// `baseline_ms_per_weight * size.weight()`.
pub fn compute_sizing_drift_pct(size: TaskSize, p50_ms: i64, baseline_ms_per_weight: f64) -> i32 {
    let expected = baseline_ms_per_weight * (size.weight() as f64);
    if expected <= 0.0 {
        return 0;
    }
    (((p50_ms as f64 - expected) / expected) * 100.0).round() as i32
}

/// Deterministically synthesize concrete, actionable recommendations from threshold breaches
/// across all 8 metric suites so the engine produces high-signal insights with zero LLM tokens.
pub fn generate_deterministic_recommendations(
    snapshot: &AnalystMetricsSnapshot,
) -> Vec<DraftRecommendation> {
    let mut out = Vec::new();

    // 1. Human Q# starvation
    let hs = &snapshot.human_starvation;
    if hs.party_idle_starvation_ms >= 30 * 60_000
        || hs.open_blocking_questions >= 2
        || hs.p90_question_latency_ms >= 60 * 60_000
    {
        let severity =
            if hs.party_idle_starvation_ms >= 2 * 3_600_000 || hs.open_blocking_questions >= 3 {
                "high"
            } else {
                "medium"
            };
        let idle_mins = hs.party_idle_starvation_ms / 60_000;
        let p90_mins = hs.p90_question_latency_ms / 60_000;
        out.push(DraftRecommendation {
            kind: RecommendationKind::Decision,
            title: "Tighten blocking Q# response SLA & autonomous pick threshold".into(),
            rationale: format!(
                "{} open blocking Q# item(s) and {} starved task(s) caused {}m of party idle starvation (p90 Q# latency {}m). Agree on a faster triage SLA or higher-confidence provisional pick policy.",
                hs.open_blocking_questions, hs.starved_task_count, idle_mins, p90_mins
            ),
            severity: severity.into(),
            target_entity_id: None,
        });
    }

    // 2. Blocked P0 / P1 priorities
    let bp = &snapshot.blocked_priority;
    if bp.blocked_p0_count > 0 || bp.blocked_p1_count > 0 {
        let severity = if bp.blocked_p0_count > 0 {
            "high"
        } else {
            "medium"
        };
        let longest_mins = bp.longest_blocked_ms / 60_000;
        out.push(DraftRecommendation {
            kind: RecommendationKind::Task,
            title: format!(
                "Unblock {} P0 / {} P1 stalled work item(s)",
                bp.blocked_p0_count, bp.blocked_p1_count
            ),
            rationale: format!(
                "High-priority tasks ({}) are currently stalled (longest block {}m). Resolve upstream dependencies or answer linked Q# blockers immediately.",
                bp.blocked_task_ids.join(", "),
                longest_mins
            ),
            severity: severity.into(),
            target_entity_id: None,
        });
    }

    // 3. Review oscillation / commit thrashing loops
    let lt = &snapshot.loop_thrash;
    if !lt.review_oscillation_tasks.is_empty() || !lt.commit_thrash_tasks.is_empty() {
        let severity = if lt.total_rework_cycles >= 4 {
            "high"
        } else {
            "medium"
        };
        out.push(DraftRecommendation {
            kind: RecommendationKind::HarnessTweak,
            title: "Tighten pre-review deterministic checks to curb rework oscillation".into(),
            rationale: format!(
                "Detected {} review-oscillating task(s) and {} commit-thrashing task(s) totaling {} rework cycle(s). Add targeted local deterministic_check gates before entering review.",
                lt.review_oscillation_tasks.len(),
                lt.commit_thrash_tasks.len(),
                lt.total_rework_cycles
            ),
            severity: severity.into(),
            target_entity_id: None,
        });
    }

    // 4. Harness / review rejections
    let hr = &snapshot.harness_rejections;
    if hr.total_rejections >= 3 || hr.first_pass_rate_pct.is_some_and(|pct| pct < 60) {
        let top_reason = hr
            .top_rejection_reasons
            .first()
            .map(|(r, c)| format!("{r} ({c}x)"))
            .unwrap_or_else(|| "unspecified".into());
        let severity = if hr.first_pass_rate_pct.is_some_and(|pct| pct < 40) {
            "high"
        } else {
            "medium"
        };
        out.push(DraftRecommendation {
            kind: RecommendationKind::HarnessTweak,
            title: "Address top recurring harness/review rejection cause".into(),
            rationale: format!(
                "Recorded {} rejection(s) with first-pass rate {}%; top reason: {}. Update harness checks or acceptance criteria templates to catch this earlier.",
                hr.total_rejections,
                hr.first_pass_rate_pct
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "n/a".into()),
                top_reason
            ),
            severity: severity.into(),
            target_entity_id: None,
        });
    }

    // 5. Sizing calibration drift
    let drifted: Vec<&SizeBucketAccuracy> = snapshot
        .sizing_accuracy
        .buckets
        .iter()
        .filter(|b| b.sample_count >= 2 && b.expected_ratio_drift_pct.abs() >= 40)
        .collect();
    if !drifted.is_empty() {
        let details = drifted
            .iter()
            .map(|b| format!("{} ({:+}%)", b.size, b.expected_ratio_drift_pct))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(DraftRecommendation {
            kind: RecommendationKind::Decision,
            title: "Recalibrate T-shirt sizing anchors for drifted buckets".into(),
            rationale: format!(
                "Completed task active times drifted significantly from anchored size weights in bucket(s): {details}. Split oversized tasks or update sizing guidelines."
            ),
            severity: "low".into(),
            target_entity_id: None,
        });
    }

    // 6. Scope creep
    let sc = &snapshot.scope_creep;
    if sc.scope_creep_pct > 25 {
        let severity = if sc.scope_creep_pct > 50 {
            "high"
        } else {
            "medium"
        };
        out.push(DraftRecommendation {
            kind: RecommendationKind::Decision,
            title: format!("Trim or split scope (+{}% net scope creep)", sc.scope_creep_pct),
            rationale: format!(
                "Scope grew from baseline {} pts by +{} added / -{} removed (net {:+} pts, {}% creep). Defer non-essential epics to a follow-up milestone.",
                sc.baseline_weight,
                sc.added_weight,
                sc.removed_weight,
                sc.net_scope_delta_weight,
                sc.scope_creep_pct
            ),
            severity: severity.into(),
            target_entity_id: None,
        });
    }

    // 7. Cross-agent/tool effectiveness gap
    let struggling: Vec<&PrincipalEffectiveness> = snapshot
        .agent_effectiveness
        .rows
        .iter()
        .filter(|r| r.completed_tasks >= 2 && r.first_pass_approval_pct.is_some_and(|pct| pct < 50))
        .collect();
    if !struggling.is_empty() {
        let handles = struggling
            .iter()
            .map(|r| {
                format!(
                    "@{} ({}%)",
                    r.handle,
                    r.first_pass_approval_pct.unwrap_or(0)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push(DraftRecommendation {
            kind: RecommendationKind::HarnessTweak,
            title: "Tighten context capsule & pre-check harness for low first-pass agents".into(),
            rationale: format!(
                "Low first-pass approval rates observed for {handles}. Enrich task capsules or route high-risk areas through specialist review gates."
            ),
            severity: "medium".into(),
            target_entity_id: None,
        });
    }

    // 8. Subtraction & pruning candidates + high-bloat areas
    let sp = &snapshot.subtraction_pruning;
    for candidate in sp.prune_candidates.iter().take(5) {
        let age_days = (candidate.age_ms / 86_400_000).max(0);
        let (severity, rationale) = match candidate.reason.as_str() {
            "superseded_duplicate" => (
                "medium",
                format!(
                    "Task {} ('{}') appears superseded or duplicated by completed work (status {}, age {}d). Cancel to keep the backlog lean.",
                    candidate.code, candidate.title, candidate.status, age_days
                ),
            ),
            "abandoned_stalled" => (
                "medium",
                format!(
                    "Task {} has remained stalled for {}d with no active open blocking Q# or lease. Cancel to remove abandoned dead weight.",
                    candidate.code, age_days
                ),
            ),
            _ => (
                "low",
                format!(
                    "Task {} has been untouched in '{}' for {}d without an active lease. Cancel or prune if no longer needed.",
                    candidate.code, candidate.status, age_days
                ),
            ),
        };
        out.push(DraftRecommendation {
            kind: RecommendationKind::Prune,
            title: format!("Prune/cancel {}: {}", candidate.code, candidate.title),
            rationale,
            severity: severity.into(),
            target_entity_id: Some(candidate.task_id.clone()),
        });
    }

    if !sp.high_bloat_areas.is_empty() {
        let area_names = sp
            .high_bloat_areas
            .iter()
            .map(|a| a.area_tag.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let details = sp
            .high_bloat_areas
            .iter()
            .map(|a| {
                format!(
                    "{} ({} open, {} stale, {} rework)",
                    a.area_tag, a.open_task_count, a.stale_task_count, a.rework_cycles
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        out.push(DraftRecommendation {
            kind: RecommendationKind::Prune,
            title: format!("Prune & consolidate bloated area(s): {area_names}"),
            rationale: format!(
                "High open-task bloat with staleness/rework detected in: {details}. Audit and cancel obsolete items or consolidate overlapping work."
            ),
            severity: "medium".into(),
            target_entity_id: None,
        });
    }

    out
}

/// Render a deterministic Markdown summary of an [`AnalystMetricsSnapshot`].
pub fn render_deterministic_summary_md(
    snapshot: &AnalystMetricsSnapshot,
    recommendations: &[DraftRecommendation],
) -> String {
    let mut md = String::new();
    md.push_str("## Agent Performance Review\n\n");
    md.push_str(&format!(
        "- **Human Starvation:** {} open blocking Q#, avg {}m / p90 {}m latency, {}m party idle across {} starved task(s)\n",
        snapshot.human_starvation.open_blocking_questions,
        snapshot.human_starvation.avg_question_latency_ms / 60_000,
        snapshot.human_starvation.p90_question_latency_ms / 60_000,
        snapshot.human_starvation.party_idle_starvation_ms / 60_000,
        snapshot.human_starvation.starved_task_count,
    ));
    md.push_str(&format!(
        "- **Blocked P0/P1:** {} P0, {} P1 (longest {}m)\n",
        snapshot.blocked_priority.blocked_p0_count,
        snapshot.blocked_priority.blocked_p1_count,
        snapshot.blocked_priority.longest_blocked_ms / 60_000,
    ));
    md.push_str(&format!(
        "- **Rework & Thrash:** {} review-oscillating, {} commit-thrashing ({} rework cycles)\n",
        snapshot.loop_thrash.review_oscillation_tasks.len(),
        snapshot.loop_thrash.commit_thrash_tasks.len(),
        snapshot.loop_thrash.total_rework_cycles,
    ));
    md.push_str(&format!(
        "- **Harness Rejections:** {} total (first-pass rate: {})\n",
        snapshot.harness_rejections.total_rejections,
        snapshot
            .harness_rejections
            .first_pass_rate_pct
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "n/a".into()),
    ));
    md.push_str(&format!(
        "- **Scope Creep:** baseline {} pts, {:+} net ({}%)\n",
        snapshot.scope_creep.baseline_weight,
        snapshot.scope_creep.net_scope_delta_weight,
        snapshot.scope_creep.scope_creep_pct,
    ));
    md.push_str(&format!(
        "- **Subtraction & Pruning:** {} stale defined, {} abandoned stalled, {} superseded, {} bloated area(s), {} net subtracted\n",
        snapshot.subtraction_pruning.stale_defined_count,
        snapshot.subtraction_pruning.abandoned_stalled_count,
        snapshot.subtraction_pruning.superseded_task_count,
        snapshot.subtraction_pruning.high_bloat_areas.len(),
        snapshot.subtraction_pruning.net_subtracted_tasks,
    ));
    md.push_str(&format!(
        "- **Recommendations:** {} synthesized\n",
        recommendations.len()
    ));
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_skip_and_milestone_close_trigger_policy() {
        assert!(
            !should_trigger_analyst(&AnalystTriggerReason::Scheduled, 0),
            "scheduled run with 0 meaningful events must quiet-skip at 0 tokens"
        );
        assert!(should_trigger_analyst(&AnalystTriggerReason::Scheduled, 1));
        assert!(
            should_trigger_analyst(&AnalystTriggerReason::MilestoneClosed("ms_1".into()), 0),
            "milestone-close hook must run even with 0 new events"
        );
        assert!(should_trigger_analyst(&AnalystTriggerReason::Manual, 0));
    }

    #[test]
    fn meaningful_event_filter_excludes_chatter_and_roster_noise() {
        assert!(is_meaningful_event_kind("task.created"));
        assert!(is_meaningful_event_kind("question.asked"));
        assert!(is_meaningful_event_kind("decision.created"));
        assert!(is_meaningful_event_kind("approval.recorded"));
        assert!(is_meaningful_event_kind("milestone.completed"));
        assert!(is_meaningful_event_kind("epic.created"));
        assert!(is_meaningful_event_kind("coordinator.transferred"));

        assert!(!is_meaningful_event_kind("agent.joined"));
        assert!(!is_meaningful_event_kind("message.posted"));
        assert!(!is_meaningful_event_kind("thread.created"));
        assert!(!is_meaningful_event_kind("membership.updated"));
    }

    #[test]
    fn deterministic_recommendations_synthesize_from_threshold_breaches() {
        let snapshot = AnalystMetricsSnapshot {
            human_starvation: HumanStarvationMetrics {
                open_blocking_questions: 2,
                avg_question_latency_ms: 45 * 60_000,
                p90_question_latency_ms: 90 * 60_000,
                party_idle_starvation_ms: 150 * 60_000,
                starved_task_count: 2,
            },
            blocked_priority: BlockedPriorityMetrics {
                blocked_p0_count: 1,
                blocked_p1_count: 1,
                longest_blocked_ms: 75 * 60_000,
                blocked_task_ids: vec!["tsk_p0".into(), "tsk_p1".into()],
            },
            loop_thrash: LoopThrashMetrics {
                review_oscillation_tasks: vec!["tsk_loop".into()],
                commit_thrash_tasks: vec!["tsk_thrash".into()],
                total_rework_cycles: 5,
            },
            harness_rejections: HarnessRejectionMetrics {
                total_rejections: 4,
                top_rejection_reasons: vec![("missing unit tests".into(), 3)],
                first_pass_rate_pct: Some(33),
            },
            sizing_accuracy: SizingAccuracyMetrics {
                buckets: vec![
                    SizeBucketAccuracy {
                        size: TaskSize::M,
                        sample_count: 3,
                        p50_active_ms: 40_000,
                        p85_active_ms: 50_000,
                        expected_ratio_drift_pct: 0,
                    },
                    SizeBucketAccuracy {
                        size: TaskSize::L,
                        sample_count: 2,
                        p50_active_ms: 160_000,
                        p85_active_ms: 180_000,
                        expected_ratio_drift_pct: 100,
                    },
                ],
            },
            scope_creep: ScopeCreepMetrics {
                baseline_weight: 20,
                added_weight: 10,
                removed_weight: 2,
                net_scope_delta_weight: 8,
                scope_creep_pct: 40,
            },
            agent_effectiveness: AgentToolEffectivenessMetrics {
                rows: vec![PrincipalEffectiveness {
                    principal_id: "prn_1".into(),
                    handle: "maya/codex-fox".into(),
                    tool: Some("codex".into()),
                    completed_tasks: 3,
                    approved_first_pass: 1,
                    changes_requested: 2,
                    first_pass_approval_pct: Some(33),
                }],
            },
            subtraction_pruning: SubtractionPruningMetrics::default(),
        };

        let recs = generate_deterministic_recommendations(&snapshot);
        assert!(recs.iter().any(|r| r.kind == RecommendationKind::Task));
        assert!(recs.iter().any(|r| r.kind == RecommendationKind::Decision));
        assert!(
            recs.iter()
                .any(|r| r.kind == RecommendationKind::HarnessTweak)
        );
        assert_eq!(recs.len(), 7, "all 7 suites breached thresholds");
        assert!(recs.iter().all(|r| r.target_entity_id.is_none()));

        let md = render_deterministic_summary_md(&snapshot, &recs);
        assert!(md.contains("Agent Performance Review"));
        assert!(md.contains("Scope Creep"));
        assert!(md.contains("Subtraction & Pruning"));
    }

    #[test]
    fn clean_snapshot_produces_zero_recommendations() {
        let recs = generate_deterministic_recommendations(&AnalystMetricsSnapshot::default());
        assert!(recs.is_empty());
    }

    #[test]
    fn subtraction_pruning_synthesizes_capped_prune_recs_and_area_bloat() {
        assert_eq!(RecommendationKind::Prune.as_str(), "prune");
        assert_eq!(
            RecommendationKind::from_str("prune").unwrap(),
            RecommendationKind::Prune
        );

        let mut candidates = Vec::new();
        for i in 1..=6 {
            let reason = match i {
                1 => "superseded_duplicate",
                2 => "abandoned_stalled",
                _ => "stale_defined",
            };
            candidates.push(StaleTaskCandidate {
                task_id: format!("tsk_{i}"),
                code: format!("T{i}"),
                title: format!("Legacy item {i}"),
                status: if i == 2 { "stalled" } else { "defined" }.into(),
                age_ms: 20 * 86_400_000,
                reason: reason.into(),
            });
        }

        let snapshot = AnalystMetricsSnapshot {
            subtraction_pruning: SubtractionPruningMetrics {
                stale_defined_count: 4,
                abandoned_stalled_count: 1,
                superseded_task_count: 1,
                prune_candidates: candidates,
                high_bloat_areas: vec![AreaBloatEntry {
                    area_tag: "legacy-sync".into(),
                    open_task_count: 6,
                    stale_task_count: 3,
                    rework_cycles: 4,
                }],
                net_subtracted_tasks: 2,
            },
            ..Default::default()
        };

        let recs = generate_deterministic_recommendations(&snapshot);
        assert_eq!(
            recs.len(),
            6,
            "up to 5 per-task prune recs + 1 area bloat rec"
        );
        assert!(recs.iter().all(|r| r.kind == RecommendationKind::Prune));

        // First 5 are per-task with target_entity_id
        for (idx, rec) in recs[..5].iter().enumerate() {
            assert_eq!(
                rec.target_entity_id.as_deref(),
                Some(format!("tsk_{}", idx + 1).as_str())
            );
            assert!(rec.title.starts_with("Prune/cancel "));
        }
        assert_eq!(recs[0].severity, "medium", "superseded_duplicate -> medium");
        assert_eq!(recs[1].severity, "medium", "abandoned_stalled -> medium");
        assert_eq!(recs[2].severity, "low", "stale_defined -> low");

        // Last is high-bloat area rec with no target_entity_id
        assert_eq!(recs[5].target_entity_id, None);
        assert!(recs[5].title.contains("legacy-sync"));
        assert_eq!(recs[5].severity, "medium");

        let md = render_deterministic_summary_md(&snapshot, &recs);
        assert!(md.contains("Subtraction & Pruning:"));
        assert!(md.contains("4 stale defined"));
        assert!(md.contains("1 abandoned stalled"));
        assert!(md.contains("1 superseded"));
        assert!(md.contains("1 bloated area(s)"));
        assert!(md.contains("2 net subtracted"));
    }

    #[test]
    fn legacy_metrics_snapshot_json_deserializes_with_default_subtraction_pruning() {
        let legacy_json = r#"{
            "human_starvation": {"open_blocking_questions": 0, "avg_question_latency_ms": 0, "p90_question_latency_ms": 0, "party_idle_starvation_ms": 0, "starved_task_count": 0},
            "blocked_priority": {"blocked_p0_count": 0, "blocked_p1_count": 0, "longest_blocked_ms": 0, "blocked_task_ids": []},
            "loop_thrash": {"review_oscillation_tasks": [], "commit_thrash_tasks": [], "total_rework_cycles": 0},
            "harness_rejections": {"total_rejections": 0, "top_rejection_reasons": [], "first_pass_rate_pct": null},
            "sizing_accuracy": {"buckets": []},
            "scope_creep": {"baseline_weight": 0, "added_weight": 0, "removed_weight": 0, "net_scope_delta_weight": 0, "scope_creep_pct": 0},
            "agent_effectiveness": {"rows": []}
        }"#;
        let parsed: AnalystMetricsSnapshot = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(
            parsed.subtraction_pruning,
            SubtractionPruningMetrics::default()
        );

        let legacy_draft =
            r#"{"kind": "task", "title": "Do X", "rationale": "Why", "severity": "low"}"#;
        let draft: DraftRecommendation = serde_json::from_str(legacy_draft).unwrap();
        assert_eq!(draft.target_entity_id, None);
    }
}
