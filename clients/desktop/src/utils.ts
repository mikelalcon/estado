import type { TimeFormat } from "./settings";
import type {
  AgentView,
  DrawerSelection,
  MessageView,
  Presence,
  QuestionView,
  TaskStatus,
  TaskView,
} from "./types";

export function formatAgo(iso: string | null, nowMs = Date.now()): string {
  if (!iso) return "";
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return "";
  const secs = Math.max(0, Math.floor((nowMs - t) / 1000));
  if (secs < 60) return "just now";
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  const days = Math.floor(hrs / 24);
  return `${days}d ago`;
}

export function formatDurationSecs(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) {
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    return m === 0 ? `${h}h` : `${h}h ${m}m`;
  }
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  return h === 0 ? `${d}d` : `${d}d ${h}h`;
}

export function liveWorkingSecs(
  task: TaskView,
  fetchedAtMs: number,
  nowMs: number
): number {
  const base = task.working_secs ?? 0;
  if (task.status !== "in_progress") return base;
  const delta = Math.max(0, Math.floor((nowMs - fetchedAtMs) / 1000));
  return base + delta;
}

export function expectBadge(
  task: TaskView,
  liveWorkSecs: number,
  longMult = 1.5,
  overdueMult = 2.0
): {
  level: "overdue" | "long" | "ok" | "idle";
  label: string;
  title: string;
  cls: string;
} | null {
  const expect = task.expect_secs ?? null;
  if (!expect || expect <= 0) return null;
  const expStr = formatDurationSecs(expect);

  if (task.status !== "in_progress") {
    return {
      level: "idle",
      label: `~${expStr}`,
      title: `Expected duration: ${expStr}`,
      cls: "border-zinc-800 bg-zinc-900/90 text-zinc-500",
    };
  }

  const ratio = liveWorkSecs / expect;
  const workStr = formatDurationSecs(liveWorkSecs);
  if (ratio >= overdueMult) {
    return {
      level: "overdue",
      label: `${workStr} / ~${expStr} overdue`,
      title: `Running ${ratio.toFixed(1)}× expected (${expStr})`,
      cls: "border-rose-500/40 bg-rose-500/15 text-rose-300",
    };
  }
  if (ratio >= longMult) {
    return {
      level: "long",
      label: `${workStr} / ~${expStr} long`,
      title: `Running ${ratio.toFixed(1)}× expected (${expStr})`,
      cls: "border-amber-500/40 bg-amber-500/15 text-amber-300",
    };
  }
  return {
    level: "ok",
    label: `${workStr} / ~${expStr}`,
    title: `Working ${workStr} of ~${expStr} expected`,
    cls: "border-zinc-700/80 bg-zinc-800/80 text-zinc-300",
  };
}

export function formatTimestamp(
  iso: string | null,
  format: TimeFormat,
  nowMs = Date.now()
): string {
  return format === "clock" ? formatClock(iso) : formatAgo(iso, nowMs);
}

export function formatClock(iso: string | null): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  const now = new Date();
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  if (sameDay) {
    return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }
  return d.toLocaleDateString([], {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function presenceMeta(p: Presence | null | undefined): {
  label: string;
  shortLabel: string;
  dot: string;
  badge: string;
} {
  switch (p) {
    case "listening":
      return {
        label: "agent listening",
        shortLabel: "listening",
        dot: "bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.7)]",
        badge:
          "bg-emerald-500/10 text-emerald-300 border-emerald-500/25",
      };
    case "active":
      return {
        label: "agent active",
        shortLabel: "active",
        dot: "bg-sky-400",
        badge: "bg-sky-500/10 text-sky-300 border-sky-500/25",
      };
    default:
      return {
        label: "no agent",
        shortLabel: "offline",
        dot: "bg-zinc-600",
        badge: "bg-zinc-800/80 text-zinc-400 border-zinc-700/60",
      };
  }
}

export function priorityStyle(priority: number | null): {
  label: string;
  cls: string;
} {
  switch (priority) {
    case 0:
      return {
        label: "P0",
        cls: "bg-rose-500/20 text-rose-300 border-rose-500/40",
      };
    case 1:
      return {
        label: "P1",
        cls: "bg-amber-500/20 text-amber-300 border-amber-500/40",
      };
    case 2:
      return {
        label: "P2",
        cls: "bg-sky-500/15 text-sky-300 border-sky-500/30",
      };
    case 3:
      return {
        label: "P3",
        cls: "bg-zinc-800 text-zinc-400 border-zinc-700",
      };
    default:
      return {
        label: "Q",
        cls: "bg-zinc-800 text-zinc-400 border-zinc-700",
      };
  }
}

export function surenessStyle(sure: number | null): string {
  if (sure === null) return "text-zinc-400";
  if (sure >= 80) return "text-emerald-400";
  if (sure >= 50) return "text-amber-300";
  return "text-zinc-400";
}

export function statusMeta(status: TaskStatus): {
  label: string;
  pill: string;
  dot: string;
} {
  switch (status) {
    case "in_progress":
      return {
        label: "IN PROGRESS",
        pill: "bg-sky-500/15 text-sky-300 border-sky-500/30",
        dot: "bg-sky-400",
      };
    case "stalled":
      return {
        label: "STALLED",
        pill: "bg-amber-500/15 text-amber-300 border-amber-500/30",
        dot: "bg-amber-400",
      };
    case "done":
      return {
        label: "DONE",
        pill: "bg-emerald-500/15 text-emerald-300 border-emerald-500/25",
        dot: "bg-emerald-400",
      };
    case "failed":
      return {
        label: "FAILED",
        pill: "bg-rose-500/15 text-rose-300 border-rose-500/30",
        dot: "bg-rose-400",
      };
    case "cancelled":
      return {
        label: "CANCELLED",
        pill: "bg-zinc-800 text-zinc-500 border-zinc-700/60",
        dot: "bg-zinc-600",
      };
    default:
      return {
        label: "DEFINED",
        pill: "bg-zinc-800/80 text-zinc-300 border-zinc-700/80",
        dot: "bg-zinc-500",
      };
  }
}

export interface TaskNode {
  task: TaskView;
  children: TaskView[];
}

export function buildTaskTree(tasks: TaskView[]): TaskNode[] {
  const parents: TaskView[] = [];
  const childMap = new Map<string, TaskView[]>();
  for (const t of tasks) {
    if (!t.parent) {
      parents.push(t);
    } else {
      const list = childMap.get(t.parent) ?? [];
      list.push(t);
      childMap.set(t.parent, list);
    }
  }
  const nodes: TaskNode[] = parents.map((p) => ({
    task: p,
    children: childMap.get(p.id) ?? [],
  }));
  // Include any orphan subtasks whose parent isn't in visible_tasks.
  const parentIds = new Set(parents.map((p) => p.id));
  for (const [pid, children] of childMap.entries()) {
    if (!parentIds.has(pid)) {
      for (const c of children) {
        nodes.push({ task: c, children: [] });
      }
    }
  }
  return nodes;
}

export function sortQuestions(questions: QuestionView[]): QuestionView[] {
  return [...questions].sort((a, b) => {
    const pa = a.priority ?? 99;
    const pb = b.priority ?? 99;
    if (pa !== pb) return pa - pb;
    return a.q.localeCompare(b.q, undefined, { numeric: true });
  });
}

const LEGACY_TASK_PREFIX = /^\[Task\s+(\d+(?:\.\d+)?)\]\s*/;

/** Entity id (`9.1`, `Q3`, `D2`) a message belongs to, or null for general project messages. */
export function messageTarget(m: MessageView): string | null {
  if (m.target) return m.target;
  const match = LEGACY_TASK_PREFIX.exec(m.text);
  return match ? match[1] : null;
}

/** Message body with any legacy `[Task X]` prefix stripped. */
export function messageBody(m: MessageView): string {
  if (m.target) return m.text;
  return m.text.replace(LEGACY_TASK_PREFIX, "");
}

/** Label for an entity target pill (`Task 9.1`, `Q3`, `D2`). */
export function targetLabel(target: string): string {
  if (target.startsWith("Q") || target.startsWith("D")) return target;
  return `Task ${target}`;
}

/** Map an entity target string (`9.1`, `Q3`, `D2`) to a DetailDrawer selection. */
export function drawerForTarget(target: string): DrawerSelection {
  if (target.startsWith("Q")) return { kind: "question", q: target };
  if (target.startsWith("D")) return { kind: "decision", d: target };
  return { kind: "task", id: target };
}

/** Count messages + agent replies in a thread for each entity target. */
export function countThreadTurns(messages: MessageView[]): Map<string, number> {
  const counts = new Map<string, number>();
  for (const m of messages) {
    const t = messageTarget(m);
    if (!t) continue;
    counts.set(t, (counts.get(t) ?? 0) + 1 + m.replies.length);
  }
  return counts;
}

export interface AgentColorStyle {
  badge: string;
  text: string;
  dot: string;
  border: string;
}

/** Map persisted agent color tokens to Tailwind badge/text/dot/border classes. */
export function agentColorStyle(color?: string | null): AgentColorStyle {
  switch (color) {
    case "sky":
      return {
        badge: "border-sky-500/35 bg-sky-500/15 text-sky-300",
        text: "text-sky-300",
        dot: "bg-sky-400",
        border: "border-sky-500/25",
      };
    case "emerald":
      return {
        badge: "border-emerald-500/35 bg-emerald-500/15 text-emerald-300",
        text: "text-emerald-300",
        dot: "bg-emerald-400",
        border: "border-emerald-500/25",
      };
    case "amber":
      return {
        badge: "border-amber-500/35 bg-amber-500/15 text-amber-300",
        text: "text-amber-300",
        dot: "bg-amber-400",
        border: "border-amber-500/25",
      };
    case "violet":
      return {
        badge: "border-violet-500/35 bg-violet-500/15 text-violet-300",
        text: "text-violet-300",
        dot: "bg-violet-400",
        border: "border-violet-500/25",
      };
    case "rose":
      return {
        badge: "border-rose-500/35 bg-rose-500/15 text-rose-300",
        text: "text-rose-300",
        dot: "bg-rose-400",
        border: "border-rose-500/25",
      };
    case "cyan":
      return {
        badge: "border-cyan-500/35 bg-cyan-500/15 text-cyan-300",
        text: "text-cyan-300",
        dot: "bg-cyan-400",
        border: "border-cyan-500/25",
      };
    case "orange":
      return {
        badge: "border-orange-500/35 bg-orange-500/15 text-orange-300",
        text: "text-orange-300",
        dot: "bg-orange-400",
        border: "border-orange-500/25",
      };
    case "lime":
      return {
        badge: "border-lime-500/35 bg-lime-500/15 text-lime-300",
        text: "text-lime-300",
        dot: "bg-lime-400",
        border: "border-lime-500/25",
      };
    default:
      return {
        badge: "border-zinc-700/80 bg-zinc-800/80 text-zinc-300",
        text: "text-emerald-300",
        dot: "bg-zinc-400",
        border: "border-zinc-700/70",
      };
  }
}

/** Strip any leading `@` from an agent handle. */
export function normalizeHandle(handle: string): string {
  return handle.replace(/^@/, "");
}

/** Look up an agent record by handle (tolerates optional leading `@`). */
export function findAgent(
  agents: AgentView[] | undefined,
  handle: string | null | undefined
): AgentView | undefined {
  if (!agents || !handle) return undefined;
  const norm = normalizeHandle(handle);
  return agents.find((a) => a.handle === norm);
}

/** Compute confidence delta & revision info when a question's pick has been reevaluated. */
export function pickDeltaMeta(q: Pick<QuestionView, "pick" | "sure" | "pick_history">): {
  delta: number;
  deltaLabel: string | null;
  revised: boolean;
  prevSure: number;
} | null {
  const history = q.pick_history;
  if (!history || history.length < 2) return null;
  const prev = history[history.length - 2];
  const cur = history[history.length - 1];
  const sure = q.sure ?? cur.sure;
  const delta = sure - prev.sure;
  const deltaLabel = delta > 0 ? `+${delta}%` : delta < 0 ? `${delta}%` : null;
  const revised = (q.pick ?? cur.text) !== prev.text;
  if (!deltaLabel && !revised) return null;
  return { delta, deltaLabel, revised, prevSure: prev.sure };
}

/** Label an undelivered message's delivery status based on its resolved recipient agent. */
export function undeliveredStatusLabel(
  to: string | null | undefined,
  agents: AgentView[] | undefined,
  master: string | null | undefined
): string {
  if (!agents || agents.length === 0) return "waiting";
  const target = to
    ? findAgent(agents, to)
    : resolveRecipientAgent(agents, master, null);
  if (!target || !target.active) return "queued (offline)";
  if (target.mode === "pull") return "waiting (pull)";
  return "waiting";
}

/** Auto-grow a message composer textarea up to `maxPx` (~8 lines), scrolling past the cap. */
export function syncTextareaHeight(
  el: HTMLTextAreaElement | null,
  maxPx = 180
): void {
  if (!el) return;
  el.style.height = "auto";
  const next = Math.min(el.scrollHeight, maxPx);
  el.style.height = `${next}px`;
  el.style.overflowY = el.scrollHeight > maxPx ? "auto" : "hidden";
}

/** Return true when a keyboard event target is an editable form control or contentEditable region. */
export function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return (
    target.tagName === "INPUT" ||
    target.tagName === "TEXTAREA" ||
    target.tagName === "SELECT" ||
    target.isContentEditable
  );
}

/** Resolve the effective target agent given an explicit selection, agents list, and master. */
export function resolveRecipientAgent(
  agents: AgentView[] | undefined,
  master: string | null | undefined,
  selected: string | null | undefined,
  allowOfflineExplicit = true
): AgentView | undefined {
  if (!agents || agents.length === 0) return undefined;
  if (selected) {
    const explicit = findAgent(agents, selected);
    if (explicit && (allowOfflineExplicit || explicit.active)) return explicit;
  }
  const active = agents.filter((a) => a.active);
  if (active.length === 0) return undefined;
  if (master) {
    const m = active.find((a) => a.handle === normalizeHandle(master));
    if (m) return m;
  }
  return active.find((a) => a.is_master) ?? active[0];
}
