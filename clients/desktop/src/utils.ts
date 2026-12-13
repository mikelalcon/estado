import type { Presence, QuestionView, TaskStatus, TaskView } from "./types";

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
