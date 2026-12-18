// Pure workflow bucketing, blocker/in_review prioritization, strict <=99% rollups,
// and smart @mention shorthand helpers (Phase 3b / 79.1).

import type {
  AgentRosterEntry,
  Question,
  Task,
  TaskSize,
  TaskStatus,
  WorkflowBucket,
} from "../types/estado.ts";
import { isBlockingQuestion } from "./questionUrgency.ts";

export const SIZE_WEIGHTS: Record<TaskSize, number> = {
  XS: 1,
  S: 2,
  M: 4,
  L: 8,
  XL: 16,
};

export interface WeightedRollupChild {
  status: TaskStatus;
  size: TaskSize;
  pct: number;
  deleted_at_ms?: number | null;
}

export interface WeightedRollupResult {
  pct: number;
  doneCount: number;
  totalCount: number;
  doneWeight: number;
  totalWeight: number;
  readyToClose: boolean;
}

export interface BucketedTask {
  task: Task;
  subtasks: Task[];
  rollup: WeightedRollupResult;
  bucket: WorkflowBucket;
  isBlocker: boolean;
  hasInReview: boolean;
  openBlockingQuestionIds: string[];
}

export interface BucketedBoard {
  in_progress: BucketedTask[];
  pending: BucketedTask[];
  done: BucketedTask[];
}

export function isActiveWorkStatus(status: TaskStatus): boolean {
  return (
    status === "in_progress" ||
    status === "in_review" ||
    status === "stalled" ||
    status === "failed"
  );
}

export function statusToBucket(status: TaskStatus): WorkflowBucket {
  if (isActiveWorkStatus(status)) return "in_progress";
  if (status === "defined") return "pending";
  return "done";
}

/**
 * Strict <= 99% / 100% invariant for a single leaf task (mirrors `estado-core::domain::Task::effective_pct`).
 */
export function effectiveTaskPct(
  task: Pick<Task, "status" | "pct">,
): number {
  if (task.status === "defined") return 0;
  if (task.status === "done") return 100;
  const clamped = Math.max(0, Math.min(99, Math.floor(task.pct)));
  return clamped;
}

/**
 * Weighted rollup across child tasks/subtasks:
 * - Excludes `cancelled` and soft-deleted (`deleted_at_ms != null`) items.
 * - Open parent (`parentStatus !== "done"`) clamps strictly to `<= 99%`.
 * - Sets `readyToClose = true` when open parent has >= 1 active child and all are `done`.
 * - Returns `100%` ONLY when `parentStatus === "done"`.
 */
export function computeWeightedRollup(
  children: ReadonlyArray<WeightedRollupChild>,
  parentStatus: TaskStatus | "open" | "done" | "cancelled" = "in_progress",
): WeightedRollupResult {
  const active = children.filter(
    (c) =>
      (c.deleted_at_ms === undefined || c.deleted_at_ms === null) &&
      c.status !== "cancelled",
  );

  let doneCount = 0;
  let totalWeight = 0;
  let doneWeight = 0;
  let weightedPctSum = 0;

  for (const child of active) {
    const w = SIZE_WEIGHTS[child.size] ?? 4;
    const eff = effectiveTaskPct(child);
    totalWeight += w;
    weightedPctSum += w * eff;
    if (child.status === "done") {
      doneCount += 1;
      doneWeight += w;
    }
  }

  const totalCount = active.length;
  const readyToClose =
    parentStatus !== "done" && totalCount > 0 && doneCount === totalCount;

  const pct =
    parentStatus === "done"
      ? 100
      : totalWeight > 0
        ? Math.min(99, Math.floor(weightedPctSum / totalWeight))
        : 0;

  return {
    pct,
    doneCount,
    totalCount,
    doneWeight,
    totalWeight,
    readyToClose,
  };
}

export type TaskSortMode = "priority" | "updated" | "num";

export function latestActivityMs(item: BucketedTask): number {
  let latest = item.task.updated_at_ms;
  for (const s of item.subtasks) {
    if (s.updated_at_ms > latest) latest = s.updated_at_ms;
  }
  return latest;
}

/**
 * Classify top-level parent tasks into `in_progress` | `pending` | `done`,
 * deriving each parent's bucket from its active subtasks:
 * - A `defined` parent with ANY active subtask (`in_progress`, `in_review`, `stalled`, `failed`)
 *   lifts into `in_progress`!
 * - Each bucket is sorted according to `sortMode` (`priority` | `updated` | `num`).
 */
export function bucketTasks(
  tasks: ReadonlyArray<Task>,
  openQuestions: ReadonlyArray<Question> = [],
  sortMode: TaskSortMode = "priority",
): BucketedBoard {
  const live = tasks.filter((t) => t.deleted_at_ms === null);

  const subtasksByParent = new Map<string, Task[]>();
  const parents: Task[] = [];

  for (const t of live) {
    if (t.parent_task_id) {
      const arr = subtasksByParent.get(t.parent_task_id);
      if (arr) arr.push(t);
      else subtasksByParent.set(t.parent_task_id, [t]);
    } else {
      parents.push(t);
    }
  }

  // Index open blocking (P0, D47) questions by task_id
  const blockingQsByTask = new Map<string, string[]>();
  for (const q of openQuestions) {
    if (q.state === "open" && isBlockingQuestion(q) && q.task_id) {
      const list = blockingQsByTask.get(q.task_id) ?? [];
      list.push(q.id);
      blockingQsByTask.set(q.task_id, list);
    }
  }

  const inProgress: BucketedTask[] = [];
  const pending: BucketedTask[] = [];
  const done: BucketedTask[] = [];

  for (const parent of parents) {
    const subs = (subtasksByParent.get(parent.id) ?? []).sort(
      (a, b) => (a.sub_num ?? 0) - (b.sub_num ?? 0),
    );
    const activeSubs = subs.filter((s) => s.status !== "cancelled");

    const rollup =
      activeSubs.length > 0
        ? computeWeightedRollup(activeSubs, parent.status)
        : {
            pct: effectiveTaskPct(parent),
            doneCount: parent.status === "done" ? 1 : 0,
            totalCount: 0,
            doneWeight:
              parent.status === "done" ? (SIZE_WEIGHTS[parent.size] ?? 4) : 0,
            totalWeight: SIZE_WEIGHTS[parent.size] ?? 4,
            readyToClose: false,
          };

    // Derive parent bucket from active subtasks
    const anySubActive = activeSubs.some((s) => isActiveWorkStatus(s.status));
    const bucket: WorkflowBucket =
      isActiveWorkStatus(parent.status) || anySubActive
        ? "in_progress"
        : statusToBucket(parent.status);

    // Collect open blocking questions on parent or any subtask
    const openBlockingQuestionIds = new Set<string>(
      blockingQsByTask.get(parent.id) ?? [],
    );
    if (parent.stall_question_id) {
      const linkedOpen = openQuestions.find(
        (q) => q.id === parent.stall_question_id && q.state === "open",
      );
      if (linkedOpen) openBlockingQuestionIds.add(linkedOpen.id);
    }
    for (const s of activeSubs) {
      for (const qid of blockingQsByTask.get(s.id) ?? []) {
        openBlockingQuestionIds.add(qid);
      }
      if (s.stall_question_id) {
        const linkedOpen = openQuestions.find(
          (q) => q.id === s.stall_question_id && q.state === "open",
        );
        if (linkedOpen) openBlockingQuestionIds.add(linkedOpen.id);
      }
    }

    const isBlocker =
      parent.status === "stalled" ||
      parent.status === "failed" ||
      activeSubs.some((s) => s.status === "stalled" || s.status === "failed") ||
      openBlockingQuestionIds.size > 0;

    const hasInReview =
      parent.status === "in_review" ||
      activeSubs.some((s) => s.status === "in_review");

    const entry: BucketedTask = {
      task: parent,
      subtasks: subs,
      rollup,
      bucket,
      isBlocker,
      hasInReview,
      openBlockingQuestionIds: Array.from(openBlockingQuestionIds),
    };

    if (bucket === "in_progress") {
      inProgress.push(entry);
    } else if (bucket === "pending") {
      pending.push(entry);
    } else {
      done.push(entry);
    }
  }

  return {
    in_progress: sortBucketedTasks(inProgress, sortMode, "in_progress"),
    pending: sortBucketedTasks(pending, sortMode, "pending"),
    done: sortBucketedTasks(done, sortMode, "done"),
  };
}

export function sortBucketedTasks(
  items: ReadonlyArray<BucketedTask>,
  sortMode: TaskSortMode,
  bucket: WorkflowBucket,
): BucketedTask[] {
  if (sortMode === "num") {
    return [...items].sort((a, b) => a.task.task_num - b.task.task_num);
  }
  if (sortMode === "updated") {
    return [...items].sort((a, b) => {
      const aTs =
        bucket === "done"
          ? (a.task.completed_at_ms ?? latestActivityMs(a))
          : latestActivityMs(a);
      const bTs =
        bucket === "done"
          ? (b.task.completed_at_ms ?? latestActivityMs(b))
          : latestActivityMs(b);
      if (bTs !== aTs) return bTs - aTs;
      if (a.task.priority !== b.task.priority) {
        return a.task.priority - b.task.priority;
      }
      return a.task.task_num - b.task.task_num;
    });
  }
  // Default: "priority"
  if (bucket === "in_progress") {
    return sortInProgress(items);
  }
  if (bucket === "pending") {
    return [...items].sort(
      (a, b) =>
        a.task.priority - b.task.priority || a.task.task_num - b.task.task_num,
    );
  }
  return [...items].sort(
    (a, b) =>
      (b.task.completed_at_ms ?? b.task.updated_at_ms) -
      (a.task.completed_at_ms ?? a.task.updated_at_ms),
  );
}

/**
 * Sort `in_progress` items:
 * 1. Blockers (`stalled` / `failed` / open blocking `Q#`) pinned FIRST
 * 2. `in_review` (harness gates awaiting review) pinned SECOND
 * 3. Priority ascending (`P0` before `P1` before `P2` before `P3`)
 * 4. Most recently updated first (`updated_at_ms` descending)
 */
export function sortInProgress(
  items: ReadonlyArray<BucketedTask>,
): BucketedTask[] {
  return [...items].sort((a, b) => {
    const rankA = a.isBlocker ? 0 : a.hasInReview ? 1 : 2;
    const rankB = b.isBlocker ? 0 : b.hasInReview ? 1 : 2;
    if (rankA !== rankB) return rankA - rankB;
    if (a.task.priority !== b.task.priority) {
      return a.task.priority - b.task.priority;
    }
    if (b.task.updated_at_ms !== a.task.updated_at_ms) {
      return b.task.updated_at_ms - a.task.updated_at_ms;
    }
    return a.task.task_num - b.task.task_num;
  });
}

export function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms < 60_000) return "<1m";
  const totalMins = Math.round(ms / 60_000);
  if (totalMins < 1) return "<1m";
  if (totalMins < 60) return `${totalMins}m`;
  const hours = Math.floor(totalMins / 60);
  const mins = totalMins % 60;
  if (hours < 24) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  const days = Math.floor(hours / 24);
  const remHours = hours % 24;
  return remHours > 0 ? `${days}d ${remHours}h` : `${days}d`;
}

export function formatRelativeTime(ms: number, nowMs = Date.now()): string {
  const diff = Math.max(0, nowMs - ms);
  const secs = Math.floor(diff / 1000);
  if (secs < 45) return "just now";
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}

export interface MentionCandidate {
  token: string;
  label: string;
  detail: string;
  kind: "special" | "human" | "agent";
}

export function buildMentionCandidates(
  query: string,
  agents: ReadonlyArray<{ handle: string; role_profile: string; is_coordinator: boolean }>,
  humans: ReadonlyArray<{ handle: string; display_name: string }> = [],
): MentionCandidate[] {
  const q = query.trim().replace(/^@/, "").toLowerCase();
  const candidates: MentionCandidate[] = [
    {
      token: "@coordinator",
      label: "@coordinator",
      detail: "Current project coordinator",
      kind: "special",
    },
    {
      token: "@all",
      label: "@all",
      detail: "Human project members only (no agent firehose)",
      kind: "special",
    },
  ];

  // Count agent slug uniqueness to offer crisp shorthand like `@agy-owl`
  const slugCounts = new Map<string, number>();
  for (const a of agents) {
    const slug = a.handle.includes("/") ? a.handle.split("/")[1] : a.handle;
    slugCounts.set(slug, (slugCounts.get(slug) ?? 0) + 1);
  }

  for (const a of agents) {
    const slug = a.handle.includes("/") ? a.handle.split("/")[1] : a.handle;
    const shortUnique = (slugCounts.get(slug) ?? 0) === 1;
    candidates.push({
      token: shortUnique ? `@${slug}` : `@${a.handle}`,
      label: shortUnique ? `@${slug}` : `@${a.handle}`,
      detail: `${a.handle} · ${a.is_coordinator ? "coordinator" : a.role_profile}`,
      kind: "agent",
    });
  }

  for (const h of humans) {
    candidates.push({
      token: `@${h.handle}`,
      label: `@${h.handle}`,
      detail: h.display_name,
      kind: "human",
    });
  }

  if (!q) return candidates;
  return candidates.filter(
    (c) =>
      c.token.toLowerCase().includes(q) ||
      c.detail.toLowerCase().includes(q),
  );
}

const AGENT_ANIMALS = [
  "owl",
  "fox",
  "lynx",
  "hawk",
  "wolf",
  "bear",
  "crow",
  "hare",
  "puma",
  "ibex",
  "seal",
  "wren",
  "kite",
  "mink",
  "orca",
  "stag",
  "bison",
  "otter",
  "falcon",
  "gecko",
  "marten",
  "badger",
  "heron",
  "swift",
] as const;

/**
 * Generate a collision-free `<tool>-<animal>` BYOA agent slug (e.g. `claude-owl`).
 * Avoids any slug already in `existingHandles` (checking both full handle and `<owner>/<slug>` suffix).
 */
export function generateAgentSlug(
  tool: string,
  existingHandles: ReadonlyArray<string> = [],
): string {
  const prefix =
    tool
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, "-")
      .replace(/^-+|-+$/g, "") || "agent";

  const taken = new Set<string>();
  for (const h of existingHandles) {
    const clean = h.trim().toLowerCase().replace(/^@/, "");
    if (!clean) continue;
    taken.add(clean);
    const slash = clean.indexOf("/");
    if (slash >= 0) taken.add(clean.slice(slash + 1));
  }

  const available = AGENT_ANIMALS.map((a) => `${prefix}-${a}`).filter(
    (candidate) => !taken.has(candidate),
  );
  if (available.length > 0) {
    return available[Math.floor(Math.random() * available.length)];
  }
  let n = 2;
  while (taken.has(`${prefix}-${n}`)) n += 1;
  return `${prefix}-${n}`;
}

export function isAgentCurrentlyActive(agent: AgentRosterEntry): boolean {
  if (!agent.active) return false;
  if (agent.telemetry && agent.telemetry.presence_state === "offline") {
    return false;
  }
  return true;
}

/**
 * Resolve the agent actively working on a task or subtask (#121).
 *
 * Strictly returns an agent ONLY when `task.status === "in_progress"` and the
 * agent is currently active/online (auto-clearing on `defined`, `stalled`,
 * `in_review`, `done`, `failed`, `cancelled`, or when the agent leaves/goes offline).
 */
export function resolveActiveWorkingAgent(
  task: Pick<Task, "id" | "status" | "assignee_principal_id" | "deleted_at_ms">,
  agents: ReadonlyArray<AgentRosterEntry>,
): AgentRosterEntry | null {
  if (task.deleted_at_ms !== null) return null;
  if (task.status !== "in_progress") return null;

  if (task.assignee_principal_id) {
    const matched = agents.find(
      (a) => a.principal_id === task.assignee_principal_id,
    );
    if (matched) {
      return isAgentCurrentlyActive(matched) ? matched : null;
    }
  }

  const byTelemetry = agents.find(
    (a) =>
      isAgentCurrentlyActive(a) && a.telemetry?.current_task_id === task.id,
  );
  return byTelemetry ?? null;
}
