//! Pure Rust deterministic domain metrics:
//! - Strict `<= 99% / 100%` recursive weighted rollups (Subtask -> Task -> Epic -> Milestone)
//! - Deterministic Timekeeper (`p50–p85` ETA band, calibration, blocked detection, `pace_drift`)
//! - Burnup & scope-creep delta from `scope_ledger`
//! - DAG critical path & Next Playable Deliverable ranking

use crate::domain::{
    Epic, EpicStatus, Milestone, MilestoneStatus, Question, QuestionState, ScopeLedgerEntry,
    ScopeLedgerReason, Task, TaskDependency, TaskSize, TaskStatus, WorkflowBucket,
};
use crate::ids::{EpicId, MilestoneId, QuestionId, TaskId};
use crate::storage::CompletedSample;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

// ---------------------------------------------------------------------------
// 1. Strict <= 99% / 100% Weighted Rollups
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRollup {
    pub task_id: TaskId,
    pub pct: u8,
    pub done_subtasks: usize,
    pub total_subtasks: usize,
    pub ready_to_close: bool,
    pub bucket: WorkflowBucket,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpicRollup {
    pub epic_id: EpicId,
    pub code: String,
    pub title: String,
    pub outcome: String,
    pub pct: u8,
    pub done_tasks: usize,
    pub total_tasks: usize,
    pub in_progress: usize,
    pub in_review: usize,
    pub stalled: usize,
    pub open_questions: usize,
    pub remaining_weight: u32,
    pub ready_to_close: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneRollup {
    pub milestone_id: MilestoneId,
    pub code: String,
    pub title: String,
    pub pct: u8,
    pub done_tasks: usize,
    pub total_tasks: usize,
    pub done_weight: u32,
    pub total_weight: u32,
    pub ready_to_close: bool,
}

fn is_active_for_rollup(t: &Task) -> bool {
    t.deleted_at_ms.is_none() && t.status != TaskStatus::Cancelled
}

/// Compute rolled-up completion & workflow bucket for a single task given all project tasks.
pub fn compute_task_rollup(task: &Task, all_tasks: &[Task]) -> TaskRollup {
    let subs: Vec<&Task> = all_tasks
        .iter()
        .filter(|t| t.parent_task_id.as_ref() == Some(&task.id) && is_active_for_rollup(t))
        .collect();

    if subs.is_empty() {
        return TaskRollup {
            task_id: task.id.clone(),
            pct: task.effective_pct(),
            done_subtasks: 0,
            total_subtasks: 0,
            ready_to_close: false,
            bucket: task.status.bucket(),
        };
    }

    let total_subtasks = subs.len();
    let done_subtasks = subs.iter().filter(|s| s.status == TaskStatus::Done).count();
    let ready_to_close = task.status != TaskStatus::Done && done_subtasks == total_subtasks;

    let pct = if task.status == TaskStatus::Done {
        100
    } else {
        let mut weighted_sum: u64 = 0;
        let mut total_w: u64 = 0;
        for s in &subs {
            let w = u64::from(s.size.weight());
            weighted_sum += w * u64::from(s.effective_pct());
            total_w += w;
        }
        weighted_sum
            .checked_div(total_w)
            .map_or(0, |v| (v as u8).min(99))
    };

    let bucket = if task.status.is_active_work() || subs.iter().any(|s| s.status.is_active_work()) {
        WorkflowBucket::InProgress
    } else {
        task.status.bucket()
    };

    TaskRollup {
        task_id: task.id.clone(),
        pct,
        done_subtasks,
        total_subtasks,
        ready_to_close,
        bucket,
    }
}

pub fn compute_epic_rollup(epic: &Epic, all_tasks: &[Task], questions: &[Question]) -> EpicRollup {
    let top_tasks: Vec<&Task> = all_tasks
        .iter()
        .filter(|t| {
            t.parent_task_id.is_none()
                && t.epic_id.as_ref() == Some(&epic.id)
                && is_active_for_rollup(t)
        })
        .collect();

    let total_tasks = top_tasks.len();
    let mut done_tasks = 0usize;
    let mut in_progress = 0usize;
    let mut in_review = 0usize;
    let mut stalled = 0usize;
    let mut weighted_sum: u64 = 0;
    let mut total_w: u64 = 0;
    let mut remaining_weight: u32 = 0;

    for t in &top_tasks {
        let r = compute_task_rollup(t, all_tasks);
        let w = u64::from(t.size.weight());
        total_w += w;
        weighted_sum += w * u64::from(r.pct);
        match t.status {
            TaskStatus::Done => done_tasks += 1,
            TaskStatus::InProgress => in_progress += 1,
            TaskStatus::InReview => in_review += 1,
            TaskStatus::Stalled => stalled += 1,
            _ => {}
        }
        if t.status != TaskStatus::Done {
            remaining_weight += t.size.weight();
        }
    }

    let pct = if epic.status == EpicStatus::Done {
        100
    } else {
        weighted_sum
            .checked_div(total_w)
            .map_or(0, |v| (v as u8).min(99))
    };

    let task_ids: HashSet<&TaskId> = top_tasks.iter().map(|t| &t.id).collect();
    let open_questions = questions
        .iter()
        .filter(|q| {
            q.state == QuestionState::Open
                && (q.epic_id.as_ref() == Some(&epic.id)
                    || q.task_id.as_ref().is_some_and(|tid| task_ids.contains(tid)))
        })
        .count();

    let ready_to_close =
        epic.status != EpicStatus::Done && total_tasks > 0 && done_tasks == total_tasks;

    EpicRollup {
        epic_id: epic.id.clone(),
        code: epic.code(),
        title: epic.title.clone(),
        outcome: epic.outcome.clone(),
        pct,
        done_tasks,
        total_tasks,
        in_progress,
        in_review,
        stalled,
        open_questions,
        remaining_weight,
        ready_to_close,
    }
}

pub fn compute_milestone_rollup(
    ms: &Milestone,
    epics: &[Epic],
    all_tasks: &[Task],
) -> MilestoneRollup {
    let ms_epics: HashSet<&EpicId> = epics
        .iter()
        .filter(|e| e.milestone_id.as_ref() == Some(&ms.id) && e.status != EpicStatus::Cancelled)
        .map(|e| &e.id)
        .collect();

    let mut seen = HashSet::new();
    let mut top_tasks = Vec::new();
    for t in all_tasks {
        if t.parent_task_id.is_some() || !is_active_for_rollup(t) {
            continue;
        }
        let in_ms = t.milestone_id.as_ref() == Some(&ms.id)
            || t.epic_id.as_ref().is_some_and(|eid| ms_epics.contains(eid));
        if in_ms && seen.insert(&t.id) {
            top_tasks.push(t);
        }
    }

    let total_tasks = top_tasks.len();
    let mut done_tasks = 0usize;
    let mut weighted_sum: u64 = 0;
    let mut total_w: u64 = 0;
    let mut done_w: u32 = 0;

    for t in &top_tasks {
        let r = compute_task_rollup(t, all_tasks);
        let w = t.size.weight();
        total_w += u64::from(w);
        weighted_sum += u64::from(w) * u64::from(r.pct);
        if t.status == TaskStatus::Done {
            done_tasks += 1;
            done_w += w;
        }
    }

    let pct = if ms.status == MilestoneStatus::Done {
        100
    } else {
        weighted_sum
            .checked_div(total_w)
            .map_or(0, |v| (v as u8).min(99))
    };

    let ready_to_close =
        ms.status != MilestoneStatus::Done && total_tasks > 0 && done_tasks == total_tasks;

    MilestoneRollup {
        milestone_id: ms.id.clone(),
        code: ms.code(),
        title: ms.title.clone(),
        pct,
        done_tasks,
        total_tasks,
        done_weight: done_w,
        total_weight: total_w as u32,
        ready_to_close,
    }
}

// ---------------------------------------------------------------------------
// 2. Deterministic Timekeeper (`p50–p85` ETA Band + `pace_drift`)
// ---------------------------------------------------------------------------

pub const MIN_CALIBRATION_SAMPLES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketRate {
    pub p50_ms: i64,
    pub p85_ms: i64,
    pub samples: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimekeeperCalibration {
    pub total_samples: usize,
    pub norm_p50_ms_per_pt: i64,
    pub norm_p85_ms_per_pt: i64,
    pub buckets: HashMap<TaskSize, BucketRate>,
}

impl TimekeeperCalibration {
    pub fn from_samples(samples: &[CompletedSample]) -> Option<Self> {
        let valid: Vec<&CompletedSample> = samples.iter().filter(|s| s.active_ms > 0).collect();
        if valid.len() < MIN_CALIBRATION_SAMPLES {
            return None;
        }
        let mut norm_rates: Vec<f64> = valid
            .iter()
            .map(|s| s.active_ms as f64 / f64::from(s.size.weight()))
            .collect();
        norm_rates.sort_by(|a, b| a.total_cmp(b));
        let norm_p50 = percentile(&norm_rates, 0.50).round() as i64;
        let norm_p85 = percentile(&norm_rates, 0.85).round() as i64;

        let mut by_size: HashMap<TaskSize, Vec<f64>> = HashMap::new();
        for s in &valid {
            by_size.entry(s.size).or_default().push(s.active_ms as f64);
        }

        let mut buckets = HashMap::new();
        for size in [
            TaskSize::XS,
            TaskSize::S,
            TaskSize::M,
            TaskSize::L,
            TaskSize::XL,
        ] {
            if let Some(mut vals) = by_size.remove(&size)
                && vals.len() >= MIN_CALIBRATION_SAMPLES
            {
                vals.sort_by(|a, b| a.total_cmp(b));
                buckets.insert(
                    size,
                    BucketRate {
                        p50_ms: percentile(&vals, 0.50).round() as i64,
                        p85_ms: percentile(&vals, 0.85).round() as i64,
                        samples: vals.len(),
                    },
                );
                continue;
            }
            let w = i64::from(size.weight());
            buckets.insert(
                size,
                BucketRate {
                    p50_ms: (norm_p50 * w).max(1_000),
                    p85_ms: (norm_p85 * w).max(1_000),
                    samples: 0,
                },
            );
        }

        Some(Self {
            total_samples: valid.len(),
            norm_p50_ms_per_pt: norm_p50.max(1_000),
            norm_p85_ms_per_pt: norm_p85.max(1_000),
            buckets,
        })
    }

    pub fn bucket(&self, size: TaskSize) -> BucketRate {
        self.buckets.get(&size).cloned().unwrap_or(BucketRate {
            p50_ms: self.norm_p50_ms_per_pt * i64::from(size.weight()),
            p85_ms: self.norm_p85_ms_per_pt * i64::from(size.weight()),
            samples: 0,
        })
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EtaBand {
    Complete,
    Calibrating {
        samples: usize,
        min_required: usize,
    },
    Estimate {
        p50_ms: i64,
        p85_ms: i64,
        active_workers: usize,
    },
    Blocked {
        blocking_questions: Vec<QuestionId>,
        unblocked_p50_ms: Option<i64>,
        unblocked_p85_ms: Option<i64>,
    },
}

/// Evaluate exception-based pace drift level (`0` = ok, `1` = warn > 1.5× p85, `2` = alert > 2.0× p85).
pub fn evaluate_pace_drift(elapsed_ms: i64, size: TaskSize, cal: &TimekeeperCalibration) -> u8 {
    let p85 = cal.bucket(size).p85_ms as f64;
    if p85 <= 0.0 {
        return 0;
    }
    let ratio = elapsed_ms as f64 / p85;
    if ratio > 2.0 {
        2
    } else if ratio > 1.5 {
        1
    } else {
        0
    }
}

/// Compute deterministic ETA band combining concurrency throughput and DAG critical-path lower bound.
pub fn compute_eta(
    scope_tasks: &[&Task],
    deps: &[TaskDependency],
    open_questions: &[Question],
    active_workers: usize,
    samples: &[CompletedSample],
) -> EtaBand {
    let open_leaves: Vec<&Task> = scope_tasks
        .iter()
        .copied()
        .filter(|t| is_active_for_rollup(t) && t.status != TaskStatus::Done)
        .collect();
    if open_leaves.is_empty() {
        return EtaBand::Complete;
    }

    let cal = TimekeeperCalibration::from_samples(samples);

    // Check if open work is blocked by open blocking Q#s (either all open tasks stalled on Q#, or critical head stalled)
    let open_q_ids: HashSet<&QuestionId> = open_questions
        .iter()
        .filter(|q| q.state == QuestionState::Open)
        .map(|q| &q.id)
        .collect();
    let stalled_qs: Vec<QuestionId> = open_leaves
        .iter()
        .filter(|t| t.status == TaskStatus::Stalled)
        .filter_map(|t| t.stall_question_id.as_ref())
        .filter(|qid| open_q_ids.contains(qid))
        .cloned()
        .collect();
    let any_active_unblocked = open_leaves.iter().any(|t| {
        matches!(
            t.status,
            TaskStatus::InProgress | TaskStatus::InReview | TaskStatus::Defined
        )
    });

    let (p50_opt, p85_opt) = if let Some(ref c) = cal {
        let concurrency = active_workers.max(1) as f64;
        let mut sum_p50 = 0.0;
        let mut sum_p85 = 0.0;
        let mut rem_p50_map: HashMap<TaskId, f64> = HashMap::new();
        let mut rem_p85_map: HashMap<TaskId, f64> = HashMap::new();
        for t in &open_leaves {
            let b = c.bucket(t.size);
            let frac = f64::from(100 - t.effective_pct()) / 100.0;
            let r50 = b.p50_ms as f64 * frac;
            let r85 = b.p85_ms as f64 * frac;
            sum_p50 += r50;
            sum_p85 += r85;
            rem_p50_map.insert(t.id.clone(), r50);
            rem_p85_map.insert(t.id.clone(), r85);
        }
        let cp50 = dag_longest_path(&open_leaves, deps, &rem_p50_map).0;
        let cp85 = dag_longest_path(&open_leaves, deps, &rem_p85_map).0;
        let eta_p50 = cp50.max(sum_p50 / concurrency).round() as i64;
        let eta_p85 = cp85.max(sum_p85 / concurrency).round() as i64;
        (Some(eta_p50), Some(eta_p85))
    } else {
        (None, None)
    };

    if !stalled_qs.is_empty() && !any_active_unblocked {
        return EtaBand::Blocked {
            blocking_questions: stalled_qs,
            unblocked_p50_ms: p50_opt,
            unblocked_p85_ms: p85_opt,
        };
    }

    match (p50_opt, p85_opt) {
        (Some(p50_ms), Some(p85_ms)) => EtaBand::Estimate {
            p50_ms,
            p85_ms,
            active_workers: active_workers.max(1),
        },
        _ => EtaBand::Calibrating {
            samples: samples.iter().filter(|s| s.active_ms > 0).count(),
            min_required: MIN_CALIBRATION_SAMPLES,
        },
    }
}

// ---------------------------------------------------------------------------
// 3. Burnup & Scope-Creep Delta
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurnupPoint {
    pub bucket_ms: i64,
    pub total_scope_weight: i32,
    pub done_weight: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurnupSeries {
    pub points: Vec<BurnupPoint>,
    pub scope_added_weight: i32,
    pub total_weight: i32,
    pub done_weight: i32,
}

pub fn compute_burnup(entries: &[ScopeLedgerEntry], baseline_cutoff_ms: i64) -> BurnupSeries {
    if entries.is_empty() {
        return BurnupSeries {
            points: Vec::new(),
            scope_added_weight: 0,
            total_weight: 0,
            done_weight: 0,
        };
    }
    let min_ts = entries.iter().map(|e| e.created_at_ms).min().unwrap_or(0);
    let max_ts = entries.iter().map(|e| e.created_at_ms).max().unwrap_or(0);
    let three_days_ms: i64 = 3 * 24 * 3600 * 1000;
    let bucket_size_ms: i64 = if max_ts - min_ts > three_days_ms {
        24 * 3600 * 1000
    } else {
        3600 * 1000
    };

    let mut total = 0i32;
    let mut done = 0i32;
    let mut scope_added = 0i32;
    let mut points: Vec<BurnupPoint> = Vec::new();

    for e in entries {
        total += e.delta_total_weight;
        done += e.delta_done_weight;
        if e.created_at_ms > baseline_cutoff_ms
            && e.delta_total_weight > 0
            && matches!(
                e.reason,
                ScopeLedgerReason::Created
                    | ScopeLedgerReason::Resized
                    | ScopeLedgerReason::MovedScope
            )
        {
            scope_added += e.delta_total_weight;
        }
        let b = (e.created_at_ms / bucket_size_ms) * bucket_size_ms;
        if let Some(last) = points.last_mut()
            && last.bucket_ms == b
        {
            last.total_scope_weight = total.max(0);
            last.done_weight = done.max(0);
        } else {
            points.push(BurnupPoint {
                bucket_ms: b,
                total_scope_weight: total.max(0),
                done_weight: done.max(0),
            });
        }
    }

    BurnupSeries {
        points,
        scope_added_weight: scope_added,
        total_weight: total.max(0),
        done_weight: done.max(0),
    }
}

// ---------------------------------------------------------------------------
// 4. DAG Critical Path & Next Playable Deliverable
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticalPath {
    pub chain: Vec<TaskId>,
    pub bottleneck_head: Option<TaskId>,
}

fn dag_longest_path(
    open_tasks: &[&Task],
    deps: &[TaskDependency],
    weights: &HashMap<TaskId, f64>,
) -> (f64, Vec<TaskId>) {
    let ids: HashSet<TaskId> = open_tasks.iter().map(|t| t.id.clone()).collect();
    let mut adj: HashMap<TaskId, Vec<TaskId>> = HashMap::new();
    let mut indeg: HashMap<TaskId, usize> = ids.iter().map(|id| (id.clone(), 0)).collect();

    // Edge: depends_on -> task (execution order)
    for d in deps {
        if ids.contains(&d.task_id) && ids.contains(&d.depends_on_task_id) {
            adj.entry(d.depends_on_task_id.clone())
                .or_default()
                .push(d.task_id.clone());
            *indeg.entry(d.task_id.clone()).or_insert(0) += 1;
        }
    }

    let mut q: VecDeque<TaskId> = indeg
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut dist: HashMap<TaskId, f64> = HashMap::new();
    let mut prev: HashMap<TaskId, TaskId> = HashMap::new();

    for id in &ids {
        dist.insert(id.clone(), *weights.get(id).unwrap_or(&0.0));
    }

    while let Some(u) = q.pop_front() {
        let du = dist[&u];
        if let Some(neighbors) = adj.get(&u) {
            for v in neighbors {
                let wv = *weights.get(v).unwrap_or(&0.0);
                if du + wv > dist[v] {
                    dist.insert(v.clone(), du + wv);
                    prev.insert(v.clone(), u.clone());
                }
                let deg = indeg.get_mut(v).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    q.push_back(v.clone());
                }
            }
        }
    }

    let Some((best_end, &best_dist)) = dist.iter().max_by(|a, b| a.1.total_cmp(b.1)) else {
        return (0.0, Vec::new());
    };
    let mut chain = vec![best_end.clone()];
    let mut curr = best_end.clone();
    while let Some(p) = prev.get(&curr) {
        chain.push(p.clone());
        curr = p.clone();
    }
    chain.reverse();
    (best_dist, chain)
}

pub fn compute_critical_path(scope_tasks: &[&Task], deps: &[TaskDependency]) -> CriticalPath {
    let open: Vec<&Task> = scope_tasks
        .iter()
        .copied()
        .filter(|t| is_active_for_rollup(t) && t.status != TaskStatus::Done)
        .collect();
    let weights: HashMap<TaskId, f64> = open
        .iter()
        .map(|t| {
            let rem = f64::from(t.size.weight()) * (f64::from(100 - t.effective_pct()) / 100.0);
            (t.id.clone(), rem.max(0.1))
        })
        .collect();
    let (_, chain) = dag_longest_path(&open, deps, &weights);
    let bottleneck_head = chain.first().cloned();
    CriticalPath {
        chain,
        bottleneck_head,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextDeliverable {
    pub epic_id: EpicId,
    pub code: String,
    pub title: String,
    pub outcome: String,
    pub remaining_tasks: usize,
    pub remaining_weight: u32,
    pub pct: u8,
}

/// Pick the soonest open Epic closest to landing.
pub fn pick_next_deliverable(
    epics: &[Epic],
    all_tasks: &[Task],
    questions: &[Question],
) -> Option<NextDeliverable> {
    let mut candidates: Vec<(u8, NextDeliverable)> = Vec::new();
    for e in epics {
        if matches!(e.status, EpicStatus::Done | EpicStatus::Cancelled) {
            continue;
        }
        let r = compute_epic_rollup(e, all_tasks, questions);
        if r.total_tasks == 0 {
            continue;
        }
        let remaining_tasks = r.total_tasks.saturating_sub(r.done_tasks);
        candidates.push((
            e.priority,
            NextDeliverable {
                epic_id: r.epic_id,
                code: r.code,
                title: r.title,
                outcome: r.outcome,
                remaining_tasks,
                remaining_weight: r.remaining_weight,
                pct: r.pct,
            },
        ));
    }
    candidates.sort_by(|(p1, a), (p2, b)| {
        a.remaining_tasks
            .cmp(&b.remaining_tasks)
            .then_with(|| a.remaining_weight.cmp(&b.remaining_weight))
            .then_with(|| b.pct.cmp(&a.pct))
            .then_with(|| p1.cmp(p2))
    });
    candidates.into_iter().next().map(|(_, d)| d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ProjectId;

    fn mk_task(
        code: &str,
        parent: Option<TaskId>,
        status: TaskStatus,
        size: TaskSize,
        pct: u8,
    ) -> Task {
        Task {
            id: TaskId::new(),
            project_id: ProjectId::from("prj_1"),
            epic_id: None,
            milestone_id: None,
            parent_task_id: parent,
            task_num: 1,
            sub_num: None,
            code: code.into(),
            title: code.into(),
            description: String::new(),
            status,
            priority: 2,
            size,
            area_tags: vec![],
            pct,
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
            updated_at_ms: 0,
        }
    }

    #[test]
    fn open_parent_with_all_subtasks_done_clamps_to_99_and_flags_ready() {
        let parent = mk_task("1", None, TaskStatus::InProgress, TaskSize::L, 50);
        let sub1 = mk_task(
            "1.1",
            Some(parent.id.clone()),
            TaskStatus::Done,
            TaskSize::S,
            100,
        );
        let sub2 = mk_task(
            "1.2",
            Some(parent.id.clone()),
            TaskStatus::Done,
            TaskSize::M,
            100,
        );
        let all = vec![parent.clone(), sub1, sub2];

        let r = compute_task_rollup(&parent, &all);
        assert_eq!(r.pct, 99, "open parent must clamp at 99%");
        assert!(r.ready_to_close);
        assert_eq!(r.done_subtasks, 2);
        assert_eq!(r.total_subtasks, 2);
    }

    #[test]
    fn parent_with_stalled_subtask_lifts_into_in_progress_bucket() {
        let parent = mk_task("1", None, TaskStatus::Defined, TaskSize::M, 0);
        let sub = mk_task(
            "1.1",
            Some(parent.id.clone()),
            TaskStatus::Stalled,
            TaskSize::S,
            30,
        );
        let all = vec![parent.clone(), sub];
        let r = compute_task_rollup(&parent, &all);
        assert_eq!(r.bucket, WorkflowBucket::InProgress);
    }

    #[test]
    fn timekeeper_calibrates_respects_dag_lower_bound_and_detects_pace_drift() {
        let samples = vec![
            CompletedSample {
                task_id: TaskId::new(),
                size: TaskSize::M,
                active_ms: 600_000,
                completed_at_ms: 1,
            },
            CompletedSample {
                task_id: TaskId::new(),
                size: TaskSize::M,
                active_ms: 900_000,
                completed_at_ms: 2,
            },
            CompletedSample {
                task_id: TaskId::new(),
                size: TaskSize::M,
                active_ms: 1_200_000,
                completed_at_ms: 3,
            },
        ];
        let cal = TimekeeperCalibration::from_samples(&samples).unwrap();
        // p85 of [600k, 900k, 1200k] = 1,110,000 ms
        assert_eq!(evaluate_pace_drift(1_000_000, TaskSize::M, &cal), 0);
        assert_eq!(evaluate_pace_drift(1_800_000, TaskSize::M, &cal), 1);
        assert_eq!(evaluate_pace_drift(2_400_000, TaskSize::M, &cal), 2);

        // Two sequential M tasks: even with 4 active workers, DAG lower bound >= 2 * p50
        let a = mk_task("1", None, TaskStatus::Defined, TaskSize::M, 0);
        let b = mk_task("2", None, TaskStatus::Defined, TaskSize::M, 0);
        let dep = TaskDependency {
            project_id: ProjectId::from("prj_1"),
            task_id: b.id.clone(),
            depends_on_task_id: a.id.clone(),
            created_at_ms: 0,
        };
        let eta = compute_eta(&[&a, &b], &[dep], &[], 4, &samples);
        match eta {
            EtaBand::Estimate { p50_ms, p85_ms, .. } => {
                assert_eq!(p50_ms, 1_800_000);
                assert!(p85_ms >= p50_ms);
            }
            other => panic!("expected Estimate, got {other:?}"),
        }
    }

    #[test]
    fn timekeeper_returns_calibrating_when_too_few_samples() {
        let a = mk_task("1", None, TaskStatus::Defined, TaskSize::M, 0);
        let eta = compute_eta(&[&a], &[], &[], 1, &[]);
        assert_eq!(
            eta,
            EtaBand::Calibrating {
                samples: 0,
                min_required: 3
            }
        );
    }

    #[test]
    fn critical_path_finds_longest_dependency_chain() {
        let a = mk_task("1", None, TaskStatus::Defined, TaskSize::S, 0);
        let b = mk_task("2", None, TaskStatus::Defined, TaskSize::L, 0);
        let c = mk_task("3", None, TaskStatus::Defined, TaskSize::M, 0);
        let deps = vec![TaskDependency {
            project_id: ProjectId::from("prj_1"),
            task_id: b.id.clone(),
            depends_on_task_id: a.id.clone(),
            created_at_ms: 0,
        }];
        let cp = compute_critical_path(&[&a, &b, &c], &deps);
        assert_eq!(cp.chain, vec![a.id.clone(), b.id.clone()]);
        assert_eq!(cp.bottleneck_head, Some(a.id));
    }
}
