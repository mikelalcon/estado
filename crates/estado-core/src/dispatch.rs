//! Hybrid BYOA task dispatch scoring & eligibility engine (Phase 2.6).

use crate::domain::Task;
use crate::identity::{
    AgentRoleProfile, AgentTelemetry, DeliveryMode, PoolMode, PresenceState, ProjectAgent,
    QuotaState,
};
use crate::ids::PrincipalId;
use serde::{Deserialize, Serialize};

/// Heartbeat age beyond which an agent's telemetry is considered stale (120 seconds).
pub const TELEMETRY_STALE_MS: i64 = 120_000;

/// Input candidate evaluated by the hybrid dispatch engine.
#[derive(Clone, Debug)]
pub struct DispatchCandidate {
    pub agent: ProjectAgent,
    pub telemetry: Option<AgentTelemetry>,
    pub active_lease_count: u32,
    pub same_epic_bonus: bool,
}

/// Eligible candidate with deterministic score and human-readable scoring breakdown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoredCandidate {
    pub principal_id: PrincipalId,
    pub handle: String,
    pub score: i32,
    pub reasons: Vec<String>,
}

/// Check whether `cand` is eligible for push/coordinator dispatch of `task`.
pub fn is_eligible(task: &Task, cand: &DispatchCandidate, now_ms: i64) -> Result<(), &'static str> {
    check_eligibility(task, cand, now_ms, false)
}

/// Check whether `cand` is eligible to pull `task` via pull-mode fallback (`POST /tasks/next`).
///
/// Identical to [`is_eligible`] except `PresenceState::PullOnly` is permitted.
pub fn is_eligible_for_pull(
    task: &Task,
    cand: &DispatchCandidate,
    now_ms: i64,
) -> Result<(), &'static str> {
    check_eligibility(task, cand, now_ms, true)
}

fn check_eligibility(
    task: &Task,
    cand: &DispatchCandidate,
    now_ms: i64,
    allow_pull_only: bool,
) -> Result<(), &'static str> {
    if !cand.agent.active {
        return Err("agent_inactive");
    }

    if !matches!(
        cand.agent.role_profile,
        AgentRoleProfile::Worker | AgentRoleProfile::Generalist
    ) {
        return Err("role_not_coding_worker");
    }

    let is_assigned_to_self =
        task.assignee_principal_id.as_ref() == Some(&cand.agent.principal_id);
    let is_assigned_to_owner = cand.agent.owner_principal_id.is_some()
        && task.assignee_principal_id == cand.agent.owner_principal_id;
    let is_unassigned_owner_task = task.assignee_principal_id.is_none()
        && cand.agent.owner_principal_id.is_some()
        && task.created_by_principal_id == cand.agent.owner_principal_id;

    match cand.agent.pool_mode {
        PoolMode::Manual => return Err("pool_manual"),
        PoolMode::OwnerPool => {
            if !(is_assigned_to_self || is_assigned_to_owner || is_unassigned_owner_task) {
                return Err("owner_pool_isolation");
            }
        }
        PoolMode::SharedPool => {
            let allowed = task.assignee_principal_id.is_none()
                || is_assigned_to_self
                || is_assigned_to_owner;
            if !allowed {
                return Err("assigned_to_other");
            }
        }
    }

    if cand.active_lease_count >= cand.agent.max_concurrent_tasks {
        return Err("concurrency_limit");
    }

    if let Some(tel) = &cand.telemetry {
        if tel.presence_state == PresenceState::Offline {
            return Err("agent_offline");
        }
        if tel.presence_state == PresenceState::AwaitingApproval {
            return Err("awaiting_approval");
        }
        if !allow_pull_only && tel.presence_state == PresenceState::PullOnly {
            return Err("pull_only_presence");
        }
        if now_ms.saturating_sub(tel.last_heartbeat_at_ms) > TELEMETRY_STALE_MS {
            return Err("telemetry_stale");
        }
        if tel.quota_state == QuotaState::Exhausted {
            return Err("quota_exhausted");
        }
        if let Some(min_q) = cand.agent.min_quota_pct
            && tel.short_term_pct.is_some_and(|p| p < min_q)
        {
            return Err("below_min_quota");
        }
    }

    Ok(())
}

/// Score a single already-eligible candidate for `task`.
pub fn score_candidate(task: &Task, cand: &DispatchCandidate) -> ScoredCandidate {
    let mut score: i32 = 0;
    let mut reasons: Vec<String> = Vec::new();

    // 1. Capability tag overlap with task.area_tags (+25 per matching tag).
    for tag in &task.area_tags {
        if cand
            .agent
            .capabilities
            .iter()
            .any(|cap| cap.eq_ignore_ascii_case(tag))
        {
            score += 25;
            reasons.push(format!("capability:{tag} (+25)"));
        }
    }

    // 2. Quota headroom (short_term_pct scaled 0..=+30; QuotaState::Low -20).
    if let Some(tel) = &cand.telemetry {
        if let Some(pct) = tel.short_term_pct {
            let clamped = i32::from(pct.min(100));
            let pts = (clamped * 30) / 100;
            score += pts;
            reasons.push(format!("quota:{clamped}% (+{pts})"));
        }
        if tel.quota_state == QuotaState::Low {
            score -= 20;
            reasons.push("quota_low (-20)".into());
        }
    }

    // 3. Presence & delivery responsiveness.
    let delivery = cand
        .telemetry
        .as_ref()
        .map(|t| t.delivery_mode)
        .unwrap_or(cand.agent.delivery_mode);
    let presence = cand.telemetry.as_ref().map(|t| t.presence_state);

    let (resp_pts, resp_label) = match (presence, delivery) {
        (Some(PresenceState::PullOnly), _) | (_, DeliveryMode::PullOnly) => (-5, "pull_only"),
        (Some(PresenceState::Listening), _) | (None, DeliveryMode::Push) => (20, "listening_push"),
        (Some(PresenceState::Active), _) | (None, DeliveryMode::Runner) => (10, "active_runner"),
        (None, DeliveryMode::Cron) => (5, "cron"),
        (Some(PresenceState::Offline), _) => (0, "offline"),
        (Some(PresenceState::AwaitingApproval), _) => (-10, "awaiting_approval"),
    };
    if resp_pts != 0 {
        score += resp_pts;
        let sign = if resp_pts > 0 { "+" } else { "" };
        reasons.push(format!("responsiveness:{resp_label} ({sign}{resp_pts})"));
    }

    // 4. Idle capacity ((max_concurrent - active_leases) * 10).
    let idle_slots = cand
        .agent
        .max_concurrent_tasks
        .saturating_sub(cand.active_lease_count) as i32;
    if idle_slots > 0 {
        let pts = idle_slots * 10;
        score += pts;
        reasons.push(format!("idle_capacity:{idle_slots} (+{pts})"));
    }

    // 5. Same-epic affinity (+15).
    if cand.same_epic_bonus {
        score += 15;
        reasons.push("same_epic (+15)".into());
    }

    // 6. Direct assignee match (+40).
    if task.assignee_principal_id.as_ref() == Some(&cand.agent.principal_id) {
        score += 40;
        reasons.push("direct_assignee (+40)".into());
    }

    ScoredCandidate {
        principal_id: cand.agent.principal_id.clone(),
        handle: cand.agent.handle.clone(),
        score,
        reasons,
    }
}

/// Filter eligible candidates and rank them descending by score (deterministic handle tie-breaker).
pub fn score_candidates(
    task: &Task,
    candidates: &[DispatchCandidate],
    now_ms: i64,
) -> Vec<ScoredCandidate> {
    let mut scored: Vec<ScoredCandidate> = candidates
        .iter()
        .filter(|cand| is_eligible(task, cand, now_ms).is_ok())
        .map(|cand| score_candidate(task, cand))
        .collect();

    scored.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.handle.cmp(&b.handle)));
    scored
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{TaskSize, TaskStatus};
    use crate::ids::{ProjectId, TaskId};

    fn mk_task(
        created_by: Option<PrincipalId>,
        assignee: Option<PrincipalId>,
        tags: Vec<&str>,
    ) -> Task {
        Task {
            id: TaskId::new(),
            project_id: ProjectId::from("prj_1"),
            epic_id: None,
            milestone_id: None,
            parent_task_id: None,
            task_num: 1,
            sub_num: None,
            code: "1".into(),
            title: "Task".into(),
            description: String::new(),
            status: TaskStatus::Defined,
            priority: 1,
            size: TaskSize::M,
            area_tags: tags.into_iter().map(String::from).collect(),
            pct: 0,
            status_msg: None,
            stall_reason: None,
            stall_question_id: None,
            assignee_principal_id: assignee,
            created_by_principal_id: created_by,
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
            updated_at_ms: 0,
        }
    }

    fn mk_agent(
        handle: &str,
        owner: Option<PrincipalId>,
        role: AgentRoleProfile,
        pool: PoolMode,
    ) -> ProjectAgent {
        ProjectAgent {
            project_id: ProjectId::from("prj_1"),
            principal_id: PrincipalId::new(),
            handle: handle.into(),
            display_name: handle.into(),
            owner_principal_id: owner,
            tool: Some("agy".into()),
            role_profile: role,
            is_coordinator: role == AgentRoleProfile::Coordinator,
            pool_mode: pool,
            max_concurrent_tasks: 2,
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

    fn mk_tel(
        pid: &PrincipalId,
        presence: PresenceState,
        delivery: DeliveryMode,
        short_pct: Option<u8>,
        heartbeat_ms: i64,
    ) -> AgentTelemetry {
        AgentTelemetry {
            principal_id: pid.clone(),
            project_id: ProjectId::from("prj_1"),
            presence_state: presence,
            delivery_mode: delivery,
            short_term_pct: short_pct,
            short_term_resets_at_ms: None,
            long_term_pct: None,
            long_term_resets_at_ms: None,
            quota_state: QuotaState::derive(short_pct, None),
            current_task_id: None,
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
            last_heartbeat_at_ms: heartbeat_ms,
            updated_at_ms: heartbeat_ms,
        }
    }

    #[test]
    fn manual_and_non_coding_roles_are_excluded() {
        let owner = PrincipalId::new();
        let task = mk_task(Some(owner.clone()), None, vec![]);

        let manual = DispatchCandidate {
            agent: mk_agent(
                "mikel/manual",
                Some(owner.clone()),
                AgentRoleProfile::Worker,
                PoolMode::Manual,
            ),
            telemetry: None,
            active_lease_count: 0,
            same_epic_bonus: false,
        };
        assert_eq!(is_eligible(&task, &manual, 1_000), Err("pool_manual"));

        for role in [
            AgentRoleProfile::Coordinator,
            AgentRoleProfile::Reviewer,
            AgentRoleProfile::Analyst,
        ] {
            let cand = DispatchCandidate {
                agent: mk_agent("mikel/other", Some(owner.clone()), role, PoolMode::SharedPool),
                telemetry: None,
                active_lease_count: 0,
                same_epic_bonus: false,
            };
            assert_eq!(is_eligible(&task, &cand, 1_000), Err("role_not_coding_worker"));
        }

        let generalist = DispatchCandidate {
            agent: mk_agent(
                "mikel/gen",
                Some(owner),
                AgentRoleProfile::Generalist,
                PoolMode::OwnerPool,
            ),
            telemetry: None,
            active_lease_count: 0,
            same_epic_bonus: false,
        };
        assert!(is_eligible(&task, &generalist, 1_000).is_ok());
    }

    #[test]
    fn owner_pool_isolates_foreign_tasks_while_shared_pool_accepts_unassigned() {
        let alice = PrincipalId::new();
        let bob = PrincipalId::new();
        let bobs_task = mk_task(Some(bob.clone()), None, vec![]);

        let alice_owner_pool = DispatchCandidate {
            agent: mk_agent(
                "alice/w1",
                Some(alice.clone()),
                AgentRoleProfile::Worker,
                PoolMode::OwnerPool,
            ),
            telemetry: None,
            active_lease_count: 0,
            same_epic_bonus: false,
        };
        assert_eq!(
            is_eligible(&bobs_task, &alice_owner_pool, 1_000),
            Err("owner_pool_isolation")
        );

        let alice_shared = DispatchCandidate {
            agent: mk_agent(
                "alice/w2",
                Some(alice.clone()),
                AgentRoleProfile::Worker,
                PoolMode::SharedPool,
            ),
            telemetry: None,
            active_lease_count: 0,
            same_epic_bonus: false,
        };
        assert!(is_eligible(&bobs_task, &alice_shared, 1_000).is_ok());

        // Assigned to Bob directly -> Alice's shared-pool agent should not steal it.
        let assigned_to_bob = mk_task(Some(bob.clone()), Some(bob), vec![]);
        assert_eq!(
            is_eligible(&assigned_to_bob, &alice_shared, 1_000),
            Err("assigned_to_other")
        );
    }

    #[test]
    fn quota_floor_concurrency_cap_and_telemetry_staleness_are_enforced() {
        let owner = PrincipalId::new();
        let task = mk_task(Some(owner.clone()), None, vec![]);
        let now = 500_000;

        // Quota floor violation (short_term_pct 25 < min_quota_pct 30)
        let mut agent_q = mk_agent(
            "mikel/lowq",
            Some(owner.clone()),
            AgentRoleProfile::Worker,
            PoolMode::OwnerPool,
        );
        agent_q.min_quota_pct = Some(30);
        let tel_q = mk_tel(
            &agent_q.principal_id,
            PresenceState::Listening,
            DeliveryMode::Push,
            Some(25),
            now - 5_000,
        );
        let cand_q = DispatchCandidate {
            agent: agent_q,
            telemetry: Some(tel_q),
            active_lease_count: 0,
            same_epic_bonus: false,
        };
        assert_eq!(is_eligible(&task, &cand_q, now), Err("below_min_quota"));

        // Concurrency cap reached
        let mut agent_c = mk_agent(
            "mikel/busy",
            Some(owner.clone()),
            AgentRoleProfile::Worker,
            PoolMode::OwnerPool,
        );
        agent_c.max_concurrent_tasks = 1;
        let cand_c = DispatchCandidate {
            agent: agent_c,
            telemetry: None,
            active_lease_count: 1,
            same_epic_bonus: false,
        };
        assert_eq!(is_eligible(&task, &cand_c, now), Err("concurrency_limit"));

        // Stale heartbeat (> 120s)
        let agent_s = mk_agent(
            "mikel/stale",
            Some(owner.clone()),
            AgentRoleProfile::Worker,
            PoolMode::OwnerPool,
        );
        let tel_s = mk_tel(
            &agent_s.principal_id,
            PresenceState::Listening,
            DeliveryMode::Push,
            Some(80),
            now - 121_000,
        );
        let cand_s = DispatchCandidate {
            agent: agent_s,
            telemetry: Some(tel_s),
            active_lease_count: 0,
            same_epic_bonus: false,
        };
        assert_eq!(is_eligible(&task, &cand_s, now), Err("telemetry_stale"));

        // PullOnly blocked on push dispatch, allowed on pull fallback
        let agent_p = mk_agent(
            "mikel/tui",
            Some(owner),
            AgentRoleProfile::Worker,
            PoolMode::OwnerPool,
        );
        let tel_p = mk_tel(
            &agent_p.principal_id,
            PresenceState::PullOnly,
            DeliveryMode::PullOnly,
            Some(80),
            now - 5_000,
        );
        let cand_p = DispatchCandidate {
            agent: agent_p,
            telemetry: Some(tel_p),
            active_lease_count: 0,
            same_epic_bonus: false,
        };
        assert_eq!(is_eligible(&task, &cand_p, now), Err("pull_only_presence"));
        assert!(is_eligible_for_pull(&task, &cand_p, now).is_ok());
    }

    #[test]
    fn capability_matching_and_deterministic_ranking() {
        let owner = PrincipalId::new();
        let now = 1_000_000;
        let task = mk_task(Some(owner.clone()), None, vec!["rust", "sqlite"]);

        let mut a_rust = mk_agent(
            "mikel/zebra",
            Some(owner.clone()),
            AgentRoleProfile::Worker,
            PoolMode::OwnerPool,
        );
        a_rust.capabilities = vec!["rust".into(), "sqlite".into()];
        let t_rust = mk_tel(
            &a_rust.principal_id,
            PresenceState::Listening,
            DeliveryMode::Push,
            Some(90),
            now - 1_000,
        );

        let a_tie1 = mk_agent(
            "mikel/beta",
            Some(owner.clone()),
            AgentRoleProfile::Worker,
            PoolMode::OwnerPool,
        );
        let a_tie2 = mk_agent(
            "mikel/alpha",
            Some(owner),
            AgentRoleProfile::Worker,
            PoolMode::OwnerPool,
        );

        let candidates = vec![
            DispatchCandidate {
                agent: a_tie1,
                telemetry: None,
                active_lease_count: 0,
                same_epic_bonus: false,
            },
            DispatchCandidate {
                agent: a_rust.clone(),
                telemetry: Some(t_rust),
                active_lease_count: 0,
                same_epic_bonus: true,
            },
            DispatchCandidate {
                agent: a_tie2,
                telemetry: None,
                active_lease_count: 0,
                same_epic_bonus: false,
            },
        ];

        let ranked = score_candidates(&task, &candidates, now);
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].handle, "mikel/zebra");
        assert!(ranked[0].score > ranked[1].score);
        // Tie-breaker: alpha before beta deterministically
        assert_eq!(ranked[1].score, ranked[2].score);
        assert_eq!(ranked[1].handle, "mikel/alpha");
        assert_eq!(ranked[2].handle, "mikel/beta");
    }
}
