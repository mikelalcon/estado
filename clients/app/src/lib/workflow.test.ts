import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  bucketTasks,
  buildMentionCandidates,
  computeWeightedRollup,
  effectiveTaskPct,
  formatDurationMs,
  sortInProgress,
} from "./workflow.ts";
import type { Question, Task, TaskSize, TaskStatus } from "../types/estado.ts";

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
      { handle: "mikel/agy-owl", role_profile: "coordinator", is_coordinator: true },
      { handle: "mikel/codex-fox", role_profile: "worker", is_coordinator: false },
    ]);
    assert.equal(cands.length, 1);
    assert.equal(cands[0].token, "@agy-owl");
  });
});
