//! Coordinator Patrol anomaly detection & compact <= 2 KiB digest builder (Phase 2.8).

use crate::dispatch::{DispatchCandidate, is_eligible};
use crate::domain::{Project, Question, QuestionState, Task, TaskLease, TaskStatus};
use crate::identity::{AgentTelemetry, PresenceState, ProjectAgent, QuotaState};
use crate::ids::{PrincipalId, ProjectId, TaskId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Hard serialized JSON size ceiling for a `PatrolDigest` (2 KiB).
pub const MAX_PATROL_DIGEST_BYTES: usize = 2048;

/// Coordinator heartbeat staleness threshold (180 seconds).
pub const COORDINATOR_OFFLINE_MS: i64 = 180_000;

/// Tunable thresholds for Coordinator Patrol anomaly detection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatrolThresholds {
    pub stale_lease_warn_secs: i64,
    pub stalled_task_warn_secs: i64,
    pub unanswered_blocking_q_warn_secs: i64,
    pub low_quota_pct: u8,
    pub max_digest_bytes: usize,
}

impl Default for PatrolThresholds {
    fn default() -> Self {
        Self {
            stale_lease_warn_secs: 60,
            stalled_task_warn_secs: 1_800,
            unanswered_blocking_q_warn_secs: 1_800,
            low_quota_pct: 20,
            max_digest_bytes: MAX_PATROL_DIGEST_BYTES,
        }
    }
}

/// Single anomaly surfaced in a [`PatrolDigest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatrolFinding {
    pub kind: String,
    pub severity: String,
    pub entity_id: Option<String>,
    pub summary: String,
}

/// Compact patrol payload delivered to the project's active Coordinator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatrolDigest {
    pub project_id: ProjectId,
    pub seq: i64,
    pub checked_at_ms: i64,
    pub paused: bool,
    pub findings: Vec<PatrolFinding>,
    pub truncated_count: usize,
    pub summary_text: String,
}

fn severity_rank(sev: &str) -> u8 {
    match sev {
        "high" => 0,
        "warn" => 1,
        _ => 2,
    }
}

fn truncate_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    if max_bytes <= 3 {
        return ".".repeat(max_bytes);
    }
    let mut end = max_bytes - 3;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

fn build_summary_text(findings: &[PatrolFinding], truncated_count: usize) -> String {
    let total = findings.len() + truncated_count;
    let high = findings.iter().filter(|f| f.severity == "high").count();
    let warn = findings.iter().filter(|f| f.severity == "warn").count();
    if truncated_count > 0 {
        format!("Patrol: {total} findings ({high} high, {warn} warn; +{truncated_count} truncated)")
    } else {
        format!("Patrol: {total} findings ({high} high, {warn} warn)")
    }
}

/// Evaluate project state for Coordinator Patrol anomalies.
///
/// **Zero-token quiet-skip invariant:** returns `None` when the project is paused, OR when
/// `current_seq == last_patrol_seq` and no time/telemetry-based anomalies exist, OR when there
/// are no findings at all.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_patrol(
    project: &Project,
    current_seq: i64,
    last_patrol_seq: i64,
    tasks: &[Task],
    leases: &[TaskLease],
    agents: &[ProjectAgent],
    telemetry: &[AgentTelemetry],
    open_questions: &[Question],
    now_ms: i64,
    thresholds: &PatrolThresholds,
) -> Option<PatrolDigest> {
    if project.paused {
        return None;
    }

    let task_by_id: HashMap<&TaskId, &Task> = tasks.iter().map(|t| (&t.id, t)).collect();
    let tel_by_principal: HashMap<&PrincipalId, &AgentTelemetry> =
        telemetry.iter().map(|t| (&t.principal_id, t)).collect();

    let mut findings: Vec<PatrolFinding> = Vec::new();

    // 1. Expired or expiring leases
    let lease_warn_ms = thresholds
        .stale_lease_warn_secs
        .max(0)
        .saturating_mul(1_000);
    for lease in leases {
        let code = task_by_id
            .get(&lease.task_id)
            .map(|t| t.code.as_str())
            .unwrap_or(lease.task_id.0.as_str());
        if lease.expires_at_ms <= now_ms {
            findings.push(PatrolFinding {
                kind: "lease_expired".into(),
                severity: "high".into(),
                entity_id: Some(lease.task_id.0.clone()),
                summary: truncate_str(&format!("Lease expired on task {code}"), 120),
            });
        } else if lease.expires_at_ms <= now_ms.saturating_add(lease_warn_ms) {
            let rem_s = lease.expires_at_ms.saturating_sub(now_ms) / 1_000;
            findings.push(PatrolFinding {
                kind: "lease_expiring".into(),
                severity: "warn".into(),
                entity_id: Some(lease.task_id.0.clone()),
                summary: truncate_str(&format!("Lease expiring in {rem_s}s on task {code}"), 120),
            });
        }
    }

    // 2. Long-stalled tasks
    let stall_warn_ms = thresholds
        .stalled_task_warn_secs
        .max(0)
        .saturating_mul(1_000);
    for task in tasks {
        if task.deleted_at_ms.is_some() || task.status != TaskStatus::Stalled {
            continue;
        }
        let stalled_ms = now_ms.saturating_sub(task.updated_at_ms);
        if stalled_ms >= stall_warn_ms {
            let mins = stalled_ms / 60_000;
            let sev = if task.priority <= 1 { "high" } else { "warn" };
            findings.push(PatrolFinding {
                kind: "stalled_task".into(),
                severity: sev.into(),
                entity_id: Some(task.id.0.clone()),
                summary: truncate_str(
                    &format!("Task {} stalled {}m: {}", task.code, mins, task.title),
                    120,
                ),
            });
        }
    }

    // 3. Unanswered blocking (P0, D47) questions older than threshold
    let q_warn_ms = thresholds
        .unanswered_blocking_q_warn_secs
        .max(0)
        .saturating_mul(1_000);
    for q in open_questions {
        if q.state != QuestionState::Open || !q.is_blocking() {
            continue;
        }
        let age_ms = now_ms.saturating_sub(q.created_at_ms);
        if age_ms >= q_warn_ms {
            let mins = age_ms / 60_000;
            findings.push(PatrolFinding {
                kind: "blocking_question".into(),
                severity: "high".into(),
                entity_id: Some(q.id.0.clone()),
                summary: truncate_str(
                    &format!("Blocking Q{} unanswered ({mins}m): {}", q.num, q.title),
                    120,
                ),
            });
        }
    }

    // 4. Active coordinator low/exhausted quota or offline heartbeat (> 180s)
    if let Some(coord) = agents.iter().find(|a| a.active && a.is_coordinator)
        && let Some(tel) = tel_by_principal.get(&coord.principal_id)
    {
        if tel.presence_state == PresenceState::Offline
            || now_ms.saturating_sub(tel.last_heartbeat_at_ms) > COORDINATOR_OFFLINE_MS
        {
            findings.push(PatrolFinding {
                kind: "coordinator_offline".into(),
                severity: "high".into(),
                entity_id: Some(coord.principal_id.0.clone()),
                summary: truncate_str(
                    &format!("Coordinator @{} offline or stale heartbeat", coord.handle),
                    120,
                ),
            });
        }
        if tel.quota_state == QuotaState::Exhausted {
            findings.push(PatrolFinding {
                kind: "coordinator_quota_exhausted".into(),
                severity: "high".into(),
                entity_id: Some(coord.principal_id.0.clone()),
                summary: truncate_str(
                    &format!("Coordinator @{} quota exhausted", coord.handle),
                    120,
                ),
            });
        } else if tel.quota_state == QuotaState::Low
            || tel
                .short_term_pct
                .is_some_and(|p| p <= thresholds.low_quota_pct)
        {
            let pct_s = tel
                .short_term_pct
                .map(|p| format!(" ({p}%)"))
                .unwrap_or_default();
            findings.push(PatrolFinding {
                kind: "coordinator_quota_low".into(),
                severity: "warn".into(),
                entity_id: Some(coord.principal_id.0.clone()),
                summary: truncate_str(
                    &format!("Coordinator @{} quota low{pct_s}", coord.handle),
                    120,
                ),
            });
        }
    }

    // 5. Pace drift >= 1 on open InProgress tasks
    for task in tasks {
        if task.deleted_at_ms.is_some()
            || task.status != TaskStatus::InProgress
            || task.pace_drift_level < 1
        {
            continue;
        }
        let sev = if task.pace_drift_level >= 2 {
            "high"
        } else {
            "warn"
        };
        findings.push(PatrolFinding {
            kind: "pace_drift".into(),
            severity: sev.into(),
            entity_id: Some(task.id.0.clone()),
            summary: truncate_str(
                &format!("Task {} pace drift L{}", task.code, task.pace_drift_level),
                120,
            ),
        });
    }

    // 6. Unclaimed high-priority (priority <= 1) ready tasks when eligible agents are idle.
    // Only evaluated when project seq advanced since last patrol so quiet ticks stay at 0 tokens.
    if current_seq != last_patrol_seq {
        let mut active_lease_counts: HashMap<&PrincipalId, u32> = HashMap::new();
        let mut leased_tasks: HashSet<&TaskId> = HashSet::new();
        for lease in leases {
            if lease.expires_at_ms > now_ms {
                *active_lease_counts
                    .entry(&lease.holder_principal_id)
                    .or_insert(0) += 1;
                leased_tasks.insert(&lease.task_id);
            }
        }
        let candidates: Vec<DispatchCandidate> = agents
            .iter()
            .map(|a| DispatchCandidate {
                active_lease_count: *active_lease_counts.get(&a.principal_id).unwrap_or(&0),
                telemetry: tel_by_principal.get(&a.principal_id).copied().cloned(),
                agent: a.clone(),
                same_epic_bonus: false,
                peer_active_area_tags: Vec::new(),
            })
            .collect();

        for task in tasks {
            if task.deleted_at_ms.is_some()
                || task.status != TaskStatus::Defined
                || task.priority > 1
                || leased_tasks.contains(&task.id)
            {
                continue;
            }
            if candidates
                .iter()
                .any(|c| is_eligible(task, c, now_ms).is_ok())
            {
                let sev = if task.priority == 0 { "warn" } else { "info" };
                findings.push(PatrolFinding {
                    kind: "unclaimed_high_priority".into(),
                    severity: sev.into(),
                    entity_id: Some(task.id.0.clone()),
                    summary: truncate_str(
                        &format!(
                            "P{} task {} ready with idle eligible worker",
                            task.priority, task.code
                        ),
                        120,
                    ),
                });
            }
        }
    }

    // Zero-token quiet-skip invariant
    if findings.is_empty() {
        return None;
    }

    // Highest severity first so compaction drops lowest-priority items first.
    findings.sort_by(|a, b| {
        severity_rank(&a.severity)
            .cmp(&severity_rank(&b.severity))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.entity_id.cmp(&b.entity_id))
            .then_with(|| a.summary.cmp(&b.summary))
    });

    let max_bytes = thresholds.max_digest_bytes.min(MAX_PATROL_DIGEST_BYTES);
    let mut digest = PatrolDigest {
        project_id: project.id.clone(),
        seq: current_seq,
        checked_at_ms: now_ms,
        paused: project.paused,
        summary_text: build_summary_text(&findings, 0),
        findings,
        truncated_count: 0,
    };

    // Enforce hard <= max_bytes (<= 2048 bytes) serialized JSON ceiling.
    while serde_json::to_vec(&digest)
        .map(|b| b.len())
        .unwrap_or(usize::MAX)
        > max_bytes
    {
        if digest.findings.pop().is_some() {
            digest.truncated_count += 1;
            digest.summary_text = build_summary_text(&digest.findings, digest.truncated_count);
        } else if digest.summary_text.len() > 24 {
            let next_len = digest.summary_text.len() / 2;
            digest.summary_text = truncate_str(&digest.summary_text, next_len);
        } else {
            break;
        }
    }

    Some(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{CodeMode, InboundTrustPolicy, TaskSize};
    use crate::identity::{AgentRoleProfile, DeliveryMode, PoolMode};
    use crate::ids::QuestionId;

    fn mk_project(paused: bool) -> Project {
        Project {
            id: ProjectId::from("prj_1"),
            slug: "demo".into(),
            name: "Demo".into(),
            description: String::new(),
            root_path: None,
            git_remote: None,
            code_mode: CodeMode::LocalGit,
            paused,
            paused_reason: None,
            paused_at_ms: None,
            patrol_interval_secs: 30,
            inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            max_gate_retries: 3,
            version: 1,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    fn mk_task(code: &str, status: TaskStatus, updated_at_ms: i64) -> Task {
        Task {
            id: TaskId::new(),
            project_id: ProjectId::from("prj_1"),
            epic_id: None,
            milestone_id: None,
            parent_task_id: None,
            task_num: 1,
            sub_num: None,
            code: code.into(),
            title: format!("Task {code}"),
            description: String::new(),
            status,
            priority: 2,
            size: TaskSize::M,
            area_tags: vec![],
            pct: 0,
            status_msg: None,
            stall_reason: None,
            stall_question_id: None,
            assignee_principal_id: None,
            created_by_principal_id: None,
            active_ms_accum: 0,
            blocked_ms_accum: 0,
            pace_drift_level: 0,
            branch: None,
            commit_sha: None,
            pr_url: None,
            no_commit: false,
            review_cycle: 0,
            harness_retry_count: 0,
            completed_at_ms: None,
            deleted_at_ms: None,
            version: 1,
            created_at_ms: 0,
            updated_at_ms,
        }
    }

    fn mk_coord(pid: PrincipalId) -> ProjectAgent {
        ProjectAgent {
            project_id: ProjectId::from("prj_1"),
            principal_id: pid,
            handle: "maya/coord".into(),
            display_name: "Coord".into(),
            owner_principal_id: None,
            tool: Some("agy".into()),
            role_profile: AgentRoleProfile::Coordinator,
            is_coordinator: true,
            pool_mode: PoolMode::OwnerPool,
            max_concurrent_tasks: 1,
            min_quota_pct: None,
            capabilities: vec![],
            delivery_mode: DeliveryMode::Push,
            session_id: None,
            worktree_path: None,
            active: true,
            joined_at_ms: 0,
            left_at_ms: None,
        }
    }

    #[test]
    fn zero_token_quiet_skip_returns_none_when_clean_or_paused() {
        let proj = mk_project(false);
        let now = 5_000_000;
        let coord_id = PrincipalId::new();
        let coord = mk_coord(coord_id.clone());
        let tel = AgentTelemetry {
            principal_id: coord_id,
            project_id: proj.id.clone(),
            presence_state: PresenceState::Listening,
            delivery_mode: DeliveryMode::Push,
            short_term_pct: Some(80),
            short_term_resets_at_ms: None,
            long_term_pct: Some(90),
            long_term_resets_at_ms: None,
            quota_state: QuotaState::Ok,
            current_task_id: None,
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
            last_heartbeat_at_ms: now - 5_000,
            updated_at_ms: now - 5_000,
        };
        let t = mk_task("1", TaskStatus::InProgress, now - 60_000);

        let res = evaluate_patrol(
            &proj,
            10,
            10,
            &[t],
            &[],
            &[coord],
            &[tel],
            &[],
            now,
            &PatrolThresholds::default(),
        );
        assert!(
            res.is_none(),
            "clean project with unchanged seq must quiet-skip"
        );

        // Paused project always quiet-skips even with stalled tasks
        let paused_proj = mk_project(true);
        let stalled = mk_task("2", TaskStatus::Stalled, 0);
        let res_paused = evaluate_patrol(
            &paused_proj,
            12,
            10,
            &[stalled],
            &[],
            &[],
            &[],
            &[],
            now,
            &PatrolThresholds::default(),
        );
        assert!(res_paused.is_none());
    }

    #[test]
    fn detects_stalled_task_blocking_question_pace_drift_and_coord_low_quota() {
        let proj = mk_project(false);
        let now = 10_000_000;
        let coord_id = PrincipalId::new();
        let coord = mk_coord(coord_id.clone());
        let tel = AgentTelemetry {
            principal_id: coord_id,
            project_id: proj.id.clone(),
            presence_state: PresenceState::Listening,
            delivery_mode: DeliveryMode::Push,
            short_term_pct: Some(12),
            short_term_resets_at_ms: None,
            long_term_pct: Some(50),
            long_term_resets_at_ms: None,
            quota_state: QuotaState::Low,
            current_task_id: None,
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
            last_heartbeat_at_ms: now - 5_000,
            updated_at_ms: now - 5_000,
        };

        let stalled = mk_task("1", TaskStatus::Stalled, now - 3_600_000);
        let mut drifted = mk_task("2", TaskStatus::InProgress, now - 60_000);
        drifted.pace_drift_level = 2;

        let q = Question {
            id: QuestionId::new(),
            project_id: proj.id.clone(),
            num: 7,
            task_id: Some(stalled.id.clone()),
            epic_id: None,
            title: "Which schema migration?".into(),
            why: "Blocked".into(),
            body: String::new(),
            options: vec![],
            state: QuestionState::Open,
            // D47: urgency comes from priority alone; the stored flag is ignored.
            priority: 0,
            blocking: false,
            current_pick: None,
            current_pick_sure: None,
            current_pick_by: None,
            answer_summary: None,
            answered_by: None,
            retire_reason: None,
            asked_by: None,
            version: 1,
            created_at_ms: now - 3_600_000,
            updated_at_ms: now - 3_600_000,
            resolved_at_ms: None,
        };
        let quiet_q = Question {
            id: QuestionId::new(),
            num: 8,
            priority: 1,
            blocking: true,
            ..q.clone()
        };
        let p0_id = q.id.clone();

        let digest = evaluate_patrol(
            &proj,
            10,
            10,
            &[stalled, drifted],
            &[],
            &[coord],
            &[tel],
            &[q, quiet_q],
            now,
            &PatrolThresholds::default(),
        )
        .expect("anomalies should produce a digest even when seq is unchanged");

        let kinds: HashSet<&str> = digest.findings.iter().map(|f| f.kind.as_str()).collect();
        assert!(kinds.contains("stalled_task"));
        assert!(kinds.contains("blocking_question"));
        let blocking_q_ids: Vec<_> = digest
            .findings
            .iter()
            .filter(|f| f.kind == "blocking_question")
            .map(|f| f.entity_id.clone())
            .collect();
        assert_eq!(blocking_q_ids, vec![Some(p0_id.0.clone())]);
        assert!(kinds.contains("pace_drift"));
        assert!(kinds.contains("coordinator_quota_low"));
        assert!(serde_json::to_vec(&digest).unwrap().len() <= MAX_PATROL_DIGEST_BYTES);
    }

    #[test]
    fn hard_2048_byte_cap_holds_with_100_findings() {
        let proj = mk_project(false);
        let now = 20_000_000;
        let tasks: Vec<Task> = (0..100)
            .map(|i| {
                let mut t = mk_task(&format!("{i}"), TaskStatus::Stalled, now - 5_000_000);
                t.title = format!(
                    "Very verbose stalled task number {i} with plenty of diagnostic text to exceed 2 KiB"
                );
                t
            })
            .collect();

        let digest = evaluate_patrol(
            &proj,
            42,
            41,
            &tasks,
            &[],
            &[],
            &[],
            &[],
            now,
            &PatrolThresholds::default(),
        )
        .expect("100 stalled tasks must produce a compacted digest");

        let serialized = serde_json::to_vec(&digest).unwrap();
        assert!(
            serialized.len() <= MAX_PATROL_DIGEST_BYTES,
            "digest serialized to {} bytes (> {})",
            serialized.len(),
            MAX_PATROL_DIGEST_BYTES
        );
        assert!(digest.truncated_count > 0);
        assert_eq!(digest.findings.len() + digest.truncated_count, 100);
    }
}
