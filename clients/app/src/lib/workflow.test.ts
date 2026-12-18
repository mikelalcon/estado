import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  bucketTasks,
  buildMentionCandidates,
  computeWeightedRollup,
  effectiveTaskPct,
  formatDurationMs,
  generateAgentSlug,
  resolveActiveWorkingAgent,
  sortInProgress,
} from "./workflow.ts";
import { normalizeInsightReports } from "../transport/types.ts";
import type {
  AgentRosterEntry,
  Question,
  Task,
  TaskSize,
  TaskStatus,
} from "../types/estado.ts";

function mkTask(overrides: Partial<Task> & { id: string; code: string }): Task {
  return {
    project_id: "prj_1",
    epic_id: "epc_1",
    milestone_id: "ms_1",
    parent_task_id: null,
    task_num: 1,
    sub_num: null,
    title: overrides.code,
    description: "",
    status: "defined" as TaskStatus,
    priority: 2,
    size: "M" as TaskSize,
    area_tags: [],
    pct: 0,
    status_msg: null,
    stall_reason: null,
    stall_question_id: null,
    assignee_principal_id: null,
    created_by_principal_id: null,
    active_ms_accum: 0,
    blocked_ms_accum: 0,
    pace_drift_level: 0,
    branch: null,
    commit_sha: null,
    pr_url: null,
    no_commit: false,
    review_cycle: 0,
    harness_retry_count: 0,
    completed_at_ms: null,
    deleted_at_ms: null,
    version: 1,
    created_at_ms: 1_000,
    updated_at_ms: 1_000,
    ...overrides,
  };
}

function mkQuestion(overrides: Partial<Question> & { id: string; num: number }): Question {
  return {
    project_id: "prj_1",
    task_id: null,
    epic_id: null,
    title: `Question ${overrides.num}`,
    why: "",
    body: "",
    options: [],
    state: "open",
    priority: 1,
    blocking: true,
    current_pick: "Option A",
    current_pick_sure: 80,
    current_pick_by: null,
    answer_summary: null,
    answered_by: null,
    retire_reason: null,
    asked_by: null,
    version: 1,
    created_at_ms: 1_000,
    updated_at_ms: 1_000,
    resolved_at_ms: null,
    ...overrides,
  };
}

describe("computeWeightedRollup (<= 99% / 100% invariant)", () => {
  it("clamps an open parent with all subtasks done to 99% and sets readyToClose", () => {
    const res = computeWeightedRollup(
      [
        { status: "done", size: "S", pct: 100 },
        { status: "done", size: "M", pct: 100 },
      ],
      "in_progress",
    );
    assert.equal(res.pct, 99);
    assert.equal(res.readyToClose, true);
    assert.equal(res.doneCount, 2);
    assert.equal(res.totalCount, 2);
    assert.equal(res.doneWeight, 6);
    assert.equal(res.totalWeight, 6);
  });

  it("returns 100% only when parent status is done", () => {
    const res = computeWeightedRollup(
      [
        { status: "done", size: "S", pct: 100 },
        { status: "done", size: "L", pct: 100 },
      ],
      "done",
    );
    assert.equal(res.pct, 100);
    assert.equal(res.readyToClose, false);
  });

  it("excludes cancelled and soft-deleted children from weights and counts", () => {
    const res = computeWeightedRollup(
      [
        { status: "done", size: "S", pct: 100 }, // weight 2 -> 200
        { status: "in_progress", size: "S", pct: 50 }, // weight 2 -> 100
        { status: "cancelled", size: "XL", pct: 0 }, // excluded!
        { status: "defined", size: "XL", pct: 0, deleted_at_ms: 9999 }, // excluded!
      ],
      "in_progress",
    );
    assert.equal(res.totalCount, 2);
    assert.equal(res.doneCount, 1);
    assert.equal(res.totalWeight, 4);
    assert.equal(res.pct, 75);
    assert.equal(res.readyToClose, false);
  });

  it("enforces leaf effectiveTaskPct clamp at 99% for non-done statuses", () => {
    assert.equal(effectiveTaskPct({ status: "defined", pct: 40 }), 0);
    assert.equal(effectiveTaskPct({ status: "in_review", pct: 100 }), 99);
    assert.equal(effectiveTaskPct({ status: "done", pct: 80 }), 100);
  });
});

describe("bucketTasks & sortInProgress", () => {
  it("lifts a defined parent into in_progress when any subtask is active (in_progress/stalled/in_review)", () => {
    const parent = mkTask({ id: "t1", code: "1", task_num: 1, status: "defined" });
    const sub = mkTask({
      id: "t1_1",
      code: "1.1",
      parent_task_id: "t1",
      task_num: 1,
      sub_num: 1,
      status: "in_review",
      pct: 90,
    });
    const pendingParent = mkTask({
      id: "t2",
      code: "2",
      task_num: 2,
      status: "defined",
    });
    const doneParent = mkTask({
      id: "t3",
      code: "3",
      task_num: 3,
      status: "done",
      pct: 100,
    });

    const board = bucketTasks([parent, sub, pendingParent, doneParent]);
    assert.equal(board.in_progress.length, 1);
    assert.equal(board.in_progress[0].task.id, "t1");
    assert.equal(board.in_progress[0].hasInReview, true);
    assert.equal(board.pending.length, 1);
    assert.equal(board.pending[0].task.id, "t2");
    assert.equal(board.done.length, 1);
    assert.equal(board.done[0].task.id, "t3");
  });

  it("pins blockers first, then in_review, then priority P0..P3, then recent activity", () => {
    const normalP0 = mkTask({
      id: "t_normal_p0",
      code: "1",
      task_num: 1,
      status: "in_progress",
      priority: 0,
      updated_at_ms: 9_000,
    });
    const inReviewP2 = mkTask({
      id: "t_review_p2",
      code: "2",
      task_num: 2,
      status: "in_review",
      priority: 2,
      updated_at_ms: 5_000,
    });
    const stalledP3 = mkTask({
      id: "t_stalled_p3",
      code: "3",
      task_num: 3,
      status: "stalled",
      priority: 3,
      updated_at_ms: 2_000,
    });
    const blockedByQP1 = mkTask({
      id: "t_q_p1",
      code: "4",
      task_num: 4,
      status: "in_progress",
      priority: 1,
      updated_at_ms: 3_000,
    });
    const normalP0Older = mkTask({
      id: "t_normal_p0_old",
      code: "5",
      task_num: 5,
      status: "in_progress",
      priority: 0,
      updated_at_ms: 1_000,
    });

    const blockingQ = mkQuestion({
      id: "q_1",
      num: 1,
      task_id: "t_q_p1",
      priority: 0,
      blocking: true,
      state: "open",
    });

    const board = bucketTasks(
      [normalP0, inReviewP2, stalledP3, blockedByQP1, normalP0Older],
      [blockingQ],
    );
    const orderedIds = board.in_progress.map((b) => b.task.id);
    assert.deepEqual(orderedIds, [
      "t_q_p1", // Blocker P1
      "t_stalled_p3", // Blocker P3
      "t_review_p2", // In Review P2
      "t_normal_p0", // Active P0 (newer)
      "t_normal_p0_old", // Active P0 (older)
    ]);

    // Verify sortInProgress is non-mutating
    const reversed = [...board.in_progress].reverse();
    const resorted = sortInProgress(reversed);
    assert.deepEqual(
      resorted.map((b) => b.task.id),
      orderedIds,
    );
  });

  it("only P0 questions make a task a blocker, whatever the stored blocking flag says (D47)", () => {
    const task = mkTask({
      id: "t_quiet_q",
      code: "6",
      task_num: 6,
      status: "in_progress",
      priority: 2,
      updated_at_ms: 1_000,
    });
    const quietQ = mkQuestion({
      id: "q_quiet",
      num: 2,
      task_id: "t_quiet_q",
      priority: 1,
      blocking: true,
    });
    const quiet = bucketTasks([task], [quietQ]);
    assert.equal(quiet.in_progress[0].openBlockingQuestionIds.length, 0);

    const p0Q = { ...quietQ, priority: 0, blocking: false };
    const paged = bucketTasks([task], [p0Q]);
    assert.deepEqual(paged.in_progress[0].openBlockingQuestionIds, ["q_quiet"]);
  });

  it("supports sorting by task number and latest progress/update (including subtask updates)", () => {
    const t10 = mkTask({
      id: "t10",
      code: "10",
      task_num: 10,
      status: "in_progress",
      priority: 3,
      updated_at_ms: 1_000,
    });
    const t10Sub = mkTask({
      id: "t10_1",
      parent_task_id: "t10",
      code: "10.1",
      task_num: 10,
      sub_num: 1,
      status: "in_progress",
      priority: 3,
      updated_at_ms: 9_500,
    });
    const t2 = mkTask({
      id: "t2",
      code: "2",
      task_num: 2,
      status: "in_progress",
      priority: 0,
      updated_at_ms: 5_000,
    });
    const t7 = mkTask({
      id: "t7",
      code: "7",
      task_num: 7,
      status: "in_progress",
      priority: 1,
      updated_at_ms: 7_000,
    });

    const byNum = bucketTasks([t10, t10Sub, t2, t7], [], "num");
    assert.deepEqual(
      byNum.in_progress.map((b) => b.task.id),
      ["t2", "t7", "t10"],
    );

    const byUpdated = bucketTasks([t10, t10Sub, t2, t7], [], "updated");
    assert.deepEqual(
      byUpdated.in_progress.map((b) => b.task.id),
      ["t10", "t7", "t2"],
    );
  });
});

describe("formatting & mention autocomplete helpers", () => {
  it("formats durations cleanly", () => {
    assert.equal(formatDurationMs(30_000), "<1m");
    assert.equal(formatDurationMs(25 * 60_000), "25m");
    assert.equal(formatDurationMs(95 * 60_000), "1h 35m");
    assert.equal(formatDurationMs(26 * 3_600_000), "1d 2h");
  });

  it("resolves unambiguous agent shorthands and keeps special mentions", () => {
    const cands = buildMentionCandidates("owl", [
      { handle: "maya/agy-owl", role_profile: "coordinator", is_coordinator: true },
      { handle: "maya/codex-fox", role_profile: "worker", is_coordinator: false },
    ]);
    assert.equal(cands.length, 1);
    assert.equal(cands[0].token, "@agy-owl");
  });

  it("generates collision-free <tool>-<animal> agent slugs", () => {
    const slug = generateAgentSlug("claude", ["alice/claude-owl", "claude-fox"]);
    assert.match(slug, /^claude-[a-z0-9-]+$/);
    assert.notEqual(slug, "claude-owl");
    assert.notEqual(slug, "claude-fox");
  });
});

describe("normalizeInsightReports — Suite 8 subtraction_pruning & prune recommendations", () => {
  it("extracts Prune Candidates and Net Subtracted tiles and preserves prune recommendation fields", () => {
    const reports = normalizeInsightReports({
      count: 1,
      reports: [
        {
          id: "rpt_1",
          trigger_kind: "manual",
          summary_md: "## Agent Performance Review\n\n- **Subtraction & Pruning:** 2 stale defined",
          created_at_ms: 1_700_000_000_000,
          metrics: {
            human_starvation: { open_blocking_questions: 0 },
            blocked_priority: { blocked_p0_count: 0, blocked_p1_count: 0 },
            harness_rejections: { first_pass_rate_pct: 90 },
            scope_creep: { scope_creep_pct: 10 },
            subtraction_pruning: {
              stale_defined_count: 2,
              abandoned_stalled_count: 1,
              superseded_task_count: 0,
              prune_candidates: [
                { task_id: "tsk_1", code: "T1", title: "Old", status: "defined", age_ms: 1_500_000_000, reason: "stale_defined" },
                { task_id: "tsk_2", code: "T2", title: "Stuck", status: "stalled", age_ms: 900_000_000, reason: "abandoned_stalled" },
                { task_id: "tsk_3", code: "T3", title: "Old 2", status: "defined", age_ms: 1_300_000_000, reason: "stale_defined" },
              ],
              high_bloat_areas: [
                { area_tag: "legacy-sync", open_task_count: 6, stale_task_count: 3, rework_cycles: 2 },
              ],
              net_subtracted_tasks: 4,
            },
          },
          recommendations: [
            {
              id: "rec_cancel",
              kind: "prune",
              title: "Prune/cancel T1: Old",
              rationale: "Untouched for 17d",
              severity: "low",
              status: "open",
              target_entity_id: "tsk_1",
              promoted_entity_kind: null,
              promoted_entity_id: null,
            },
            {
              id: "rec_area",
              kind: "prune",
              title: "Prune & consolidate bloated area(s): legacy-sync",
              rationale: "6 open tasks, 3 stale",
              severity: "medium",
              status: "promoted",
              target_entity_id: null,
              promoted_entity_kind: "task",
              promoted_entity_id: "tsk_cleanup_1",
            },
            {
              id: "rec_cancelled_done",
              kind: "prune",
              title: "Prune/cancel T2: Stuck",
              rationale: "Abandoned stalled",
              severity: "medium",
              status: "promoted",
              target_entity_id: "tsk_2",
              promoted_entity_kind: "task_cancelled",
              promoted_entity_id: "tsk_2",
            },
            {
              id: "rec_dismissed",
              kind: "decision",
              title: "Trim scope",
              rationale: "High creep",
              severity: "medium",
              status: "dismissed",
              target_entity_id: null,
              promoted_entity_kind: null,
              promoted_entity_id: null,
            },
          ],
        },
      ],
    });

    assert.equal(reports.length, 1);
    const r = reports[0];
    assert.equal(r.id, "rpt_1");

    const pruneTile = r.metrics.find((m) => m.label === "Prune Candidates");
    assert.deepEqual(pruneTile, {
      label: "Prune Candidates",
      value: "3",
      tone: "warn",
    });
    const subtractedTile = r.metrics.find((m) => m.label === "Net Subtracted");
    assert.deepEqual(subtractedTile, {
      label: "Net Subtracted",
      value: "4",
      tone: "ok",
    });

    assert.equal(r.recommendations.length, 4);
    assert.equal(r.recommendations[0].kind, "prune");
    assert.equal(r.recommendations[0].severity, "low");
    assert.equal(r.recommendations[0].status, "open");
    assert.equal(r.recommendations[0].target_entity_id, "tsk_1");
    assert.equal(r.recommendations[0].promoted, false);

    assert.equal(r.recommendations[1].kind, "prune");
    assert.equal(r.recommendations[1].target_entity_id, null);
    assert.equal(r.recommendations[1].status, "promoted");
    assert.equal(r.recommendations[1].promoted, true);
    assert.equal(r.recommendations[1].promoted_entity_kind, "task");
    assert.equal(r.recommendations[1].promoted_entity_id, "tsk_cleanup_1");

    assert.equal(r.recommendations[2].kind, "prune");
    assert.equal(r.recommendations[2].promoted_entity_kind, "task_cancelled");
    assert.equal(r.recommendations[2].promoted_entity_id, "tsk_2");

    assert.equal(r.recommendations[3].kind, "decision");
    assert.equal(r.recommendations[3].status, "dismissed");
    assert.equal(r.recommendations[3].promoted, false);
  });

  it("shows ok tone when prune_candidates is empty and omits Net Subtracted when both zero", () => {
    const reports = normalizeInsightReports([
      {
        id: "rpt_clean",
        trigger_kind: "scheduled",
        summary_md: "## Clean Review",
        created_at_ms: 1_700_000_000_000,
        metrics: {
          subtraction_pruning: {
            stale_defined_count: 0,
            abandoned_stalled_count: 0,
            superseded_task_count: 0,
            prune_candidates: [],
            high_bloat_areas: [],
            net_subtracted_tasks: 0,
          },
        },
        recommendations: [],
      },
    ]);

    assert.equal(reports.length, 1);
    const pruneTile = reports[0].metrics.find((m) => m.label === "Prune Candidates");
    assert.deepEqual(pruneTile, {
      label: "Prune Candidates",
      value: "0",
      tone: "ok",
    });
    assert.equal(
      reports[0].metrics.find((m) => m.label === "Net Subtracted"),
      undefined,
    );
  });
});

function mkAgent(
  overrides: Partial<AgentRosterEntry> & { principal_id: string; handle: string },
): AgentRosterEntry {
  return {
    project_id: "prj_1",
    display_name: overrides.handle,
    owner_principal_id: "pr_owner",
    tool: "agy",
    role_profile: "worker",
    is_coordinator: false,
    pool_mode: "owner_pool",
    max_concurrent_tasks: 1,
    min_quota_pct: null,
    capabilities: ["agy"],
    delivery_mode: "push",
    session_id: "sess_1",
    worktree_path: null,
    active: true,
    joined_at_ms: 1_000,
    left_at_ms: null,
    telemetry: {
      principal_id: overrides.principal_id,
      project_id: "prj_1",
      presence_state: "active",
      delivery_mode: "push",
      short_term_pct: null,
      short_term_resets_at_ms: null,
      long_term_pct: null,
      long_term_resets_at_ms: null,
      quota_state: "ok",
      current_task_id: null,
      approval_summary: null,
      approval_since_ms: null,
      approval_source: null,
      last_heartbeat_at_ms: 1_000,
      updated_at_ms: 1_000,
    },
    active_lease_count: 1,
    ...overrides,
  };
}

describe("resolveActiveWorkingAgent (#121 active agent pill)", () => {
  it("returns active agent only when task/subtask is in_progress and agent is online", () => {
    const hare = mkAgent({
      principal_id: "pr_hare",
      handle: "maya/agy-hare",
    });
    const activeTask = mkTask({
      id: "t_121",
      code: "121",
      status: "in_progress",
      assignee_principal_id: "pr_hare",
    });
    assert.equal(resolveActiveWorkingAgent(activeTask, [hare])?.handle, "maya/agy-hare");

    // Works identically for subtasks
    const activeSub = mkTask({
      id: "t_121_1",
      code: "121.1",
      parent_task_id: "t_121",
      status: "in_progress",
      assignee_principal_id: "pr_hare",
    });
    assert.equal(resolveActiveWorkingAgent(activeSub, [hare])?.handle, "maya/agy-hare");

    // Hides badge on every non-in_progress status
    for (const status of [
      "defined",
      "stalled",
      "in_review",
      "done",
      "failed",
      "cancelled",
    ] as TaskStatus[]) {
      const nonActive = mkTask({
        id: `t_${status}`,
        code: "121",
        status,
        assignee_principal_id: "pr_hare",
      });
      assert.equal(resolveActiveWorkingAgent(nonActive, [hare]), null);
    }
  });

  it("hides badge when agent left or is offline, and supports telemetry current_task_id fallback", () => {
    const leftAgent = mkAgent({
      principal_id: "pr_left",
      handle: "maya/agy-left",
      active: false,
    });
    const offlineAgent = mkAgent({
      principal_id: "pr_off",
      handle: "maya/agy-off",
      telemetry: {
        principal_id: "pr_off",
        project_id: "prj_1",
        presence_state: "offline",
        delivery_mode: "push",
        short_term_pct: null,
        short_term_resets_at_ms: null,
        long_term_pct: null,
        long_term_resets_at_ms: null,
        quota_state: "unknown",
        current_task_id: "t_off",
        approval_summary: null,
        approval_since_ms: null,
        approval_source: null,
        last_heartbeat_at_ms: 1_000,
        updated_at_ms: 1_000,
      },
    });
    const telemetryAgent = mkAgent({
      principal_id: "pr_tel",
      handle: "maya/agy-fox",
      telemetry: {
        principal_id: "pr_tel",
        project_id: "prj_1",
        presence_state: "active",
        delivery_mode: "push",
        short_term_pct: null,
        short_term_resets_at_ms: null,
        long_term_pct: null,
        long_term_resets_at_ms: null,
        quota_state: "ok",
        current_task_id: "t_unassigned",
        approval_summary: null,
        approval_since_ms: null,
        approval_source: null,
        last_heartbeat_at_ms: 1_000,
        updated_at_ms: 1_000,
      },
    });

    assert.equal(
      resolveActiveWorkingAgent(
        mkTask({
          id: "t_left",
          code: "1",
          status: "in_progress",
          assignee_principal_id: "pr_left",
        }),
        [leftAgent],
      ),
      null,
    );

    assert.equal(
      resolveActiveWorkingAgent(
        mkTask({
          id: "t_off",
          code: "2",
          status: "in_progress",
          assignee_principal_id: "pr_off",
        }),
        [offlineAgent],
      ),
      null,
    );

    assert.equal(
      resolveActiveWorkingAgent(
        mkTask({
          id: "t_unassigned",
          code: "3",
          status: "in_progress",
          assignee_principal_id: null,
        }),
        [telemetryAgent],
      )?.handle,
      "maya/agy-fox",
    );
  });
});
