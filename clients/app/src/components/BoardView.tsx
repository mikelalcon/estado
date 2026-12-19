import { useContext, useEffect, useMemo, useState } from "react";
import {
  AlertOctagon,
  AlertTriangle,
  ArrowUpDown,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Circle,
  Columns3,
  FileText,
  GitBranch,
  List,
  MessageSquare,
  Plus,
  ShieldCheck,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import { buildParticipantThemeMap, participantTheme } from "../lib/chatColors";
import {
  bucketTasks,
  formatRelativeTime,
  latestActivityMs,
  resolveActiveWorkingAgent,
  type BucketedTask,
  type TaskSortMode,
} from "../lib/workflow";
import { ApiHttpError, type EstadoTransport } from "../transport/types";
import { ARTIFACT_KIND_META } from "./ArtifactsView";
import { EntityChatPanel } from "./EntityChatPanel";
import { ArtifactLinkContext, MarkdownText } from "./MarkdownText";
import type {
  AgentRosterEntry,
  Artifact,
  Epic,
  Principal,
  Question,
  Task,
  TaskSize,
  TaskStatus,
} from "../types/estado";

interface BoardViewProps {
  transport: EstadoTransport;
  projectId: string;
  tasks: Task[];
  epics: Epic[];
  questions: Question[];
  artifacts?: Artifact[];
  agents: AgentRosterEntry[];
  currentPrincipal: Principal;
  liveTick?: number;
  selectedTaskId: string | null;
  onSelectTask: (taskId: string | null) => void;
  onRefresh: () => Promise<void>;
  onOpenSearch: () => void;
  onOpenEntityThread: (task: Task) => void;
}

const PRIORITY_STYLES: Record<number, { label: string; cls: string }> = {
  0: { label: "P0", cls: "border-rose-500/40 bg-rose-500/15 text-rose-300" },
  1: { label: "P1", cls: "border-amber-500/35 bg-amber-500/10 text-amber-300" },
  2: { label: "P2", cls: "border-zinc-700 bg-zinc-900 text-zinc-400" },
  3: { label: "P3", cls: "border-zinc-800 bg-zinc-950 text-zinc-500" },
};

const STATUS_BADGE: Record<TaskStatus, { label: string; cls: string }> = {
  defined: { label: "Pending", cls: "text-zinc-400 border-zinc-800 bg-zinc-900" },
  in_progress: {
    label: "In Progress",
    cls: "text-sky-300 border-sky-500/30 bg-sky-500/10",
  },
  in_review: {
    label: "In Review",
    cls: "text-violet-300 border-violet-500/40 bg-violet-500/15",
  },
  stalled: {
    label: "Stalled",
    cls: "text-rose-300 border-rose-500/40 bg-rose-500/15",
  },
  failed: {
    label: "Failed",
    cls: "text-rose-300 border-rose-500/40 bg-rose-500/15",
  },
  done: {
    label: "Done",
    cls: "text-emerald-300 border-emerald-500/30 bg-emerald-500/10",
  },
  cancelled: {
    label: "Cancelled",
    cls: "text-zinc-500 border-zinc-800 bg-zinc-950",
  },
};

export function BoardView({
  transport,
  projectId,
  tasks,
  epics,
  questions,
  artifacts = [],
  agents,
  currentPrincipal,
  liveTick = 0,
  selectedTaskId,
  onSelectTask,
  onRefresh,
  onOpenSearch,
  onOpenEntityThread,
}: BoardViewProps) {
  const onOpenArtifact = useContext(ArtifactLinkContext);
  const [layout, setLayout] = useState<"list" | "columns">("list");
  const [isWideDesktop, setIsWideDesktop] = useState(
    typeof window !== "undefined" ? window.innerWidth >= 1280 : false,
  );
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({
    in_progress: false,
    pending: false,
    done: false,
  });
  const [expandedParents, setExpandedParents] = useState<
    Record<string, boolean>
  >({});
  const [cursorTaskId, setCursorTaskId] = useState<string | null>(null);
  const [epicFilter, setEpicFilter] = useState<string>("all");
  const [sortMode, setSortMode] = useState<TaskSortMode>(() => {
    if (typeof window === "undefined") return "priority";
    const saved = window.localStorage.getItem("estado.board.sort");
    return saved === "updated" || saved === "num" || saved === "priority"
      ? saved
      : "priority";
  });

  const handleSortChange = (next: TaskSortMode) => {
    setSortMode(next);
    if (typeof window !== "undefined") {
      window.localStorage.setItem("estado.board.sort", next);
    }
  };

  // Quick create task
  const [newTaskTitle, setNewTaskTitle] = useState("");
  const [newTaskSize, setNewTaskSize] = useState<TaskSize>("M");
  const [creatingTask, setCreatingTask] = useState(false);

  // Task detail drawer state
  const [subtaskDraft, setSubtaskDraft] = useState("");
  const [editingStatusMsg, setEditingStatusMsg] = useState(false);
  const [statusMsgDraft, setStatusMsgDraft] = useState("");
  const [drawerBusy, setDrawerBusy] = useState(false);
  const [drawerError, setDrawerError] = useState<string | null>(null);
  const [forceClosePrompt, setForceClosePrompt] = useState<string | null>(null);

  useEffect(() => {
    setEditingStatusMsg(false);
    setStatusMsgDraft("");
  }, [selectedTaskId]);

  useEffect(() => {
    const onResize = () => setIsWideDesktop(window.innerWidth >= 1280);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  const filteredTasks = useMemo(() => {
    if (epicFilter === "all") return tasks;
    return tasks.filter((t) => t.epic_id === epicFilter);
  }, [tasks, epicFilter]);

  const board = useMemo(
    () => bucketTasks(filteredTasks, questions, sortMode),
    [filteredTasks, questions, sortMode],
  );

  const flatVisibleIds = useMemo(() => {
    const ids: string[] = [];
    if (!collapsed.in_progress) {
      ids.push(...board.in_progress.map((b) => b.task.id));
    }
    if (!collapsed.pending) {
      ids.push(...board.pending.map((b) => b.task.id));
    }
    if (!collapsed.done) {
      ids.push(...board.done.map((b) => b.task.id));
    }
    return ids;
  }, [board, collapsed]);

  // Keyboard navigation: j / k move selection, Enter open drawer, / search, c toggle columns
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const inInput =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable);
      if (inInput) return;
      // Never capture browser/OS modifier shortcuts (Cmd+C, Ctrl+C, Cmd+V, etc.).
      if (e.metaKey || e.ctrlKey || e.altKey) return;

      if (e.key === "/") {
        e.preventDefault();
        onOpenSearch();
        return;
      }
      if (e.key === "c" && isWideDesktop) {
        e.preventDefault();
        setLayout((prev) => (prev === "list" ? "columns" : "list"));
        return;
      }
      if (e.key === "j" || e.key === "ArrowDown") {
        e.preventDefault();
        if (flatVisibleIds.length === 0) return;
        const idx = cursorTaskId ? flatVisibleIds.indexOf(cursorTaskId) : -1;
        const nextIdx = Math.min(flatVisibleIds.length - 1, idx + 1);
        setCursorTaskId(flatVisibleIds[nextIdx]);
        return;
      }
      if (e.key === "k" || e.key === "ArrowUp") {
        e.preventDefault();
        if (flatVisibleIds.length === 0) return;
        const idx = cursorTaskId
          ? flatVisibleIds.indexOf(cursorTaskId)
          : flatVisibleIds.length;
        const prevIdx = Math.max(0, idx - 1);
        setCursorTaskId(flatVisibleIds[prevIdx]);
        return;
      }
      if (e.key === "Enter" && cursorTaskId) {
        e.preventDefault();
        onSelectTask(cursorTaskId);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    cursorTaskId,
    flatVisibleIds,
    isWideDesktop,
    onOpenSearch,
    onSelectTask,
    selectedTaskId,
  ]);

  const themeByPrincipalId = useMemo(
    () =>
      buildParticipantThemeMap(
        agents.map((a) => a.principal_id),
        currentPrincipal.id,
      ),
    [agents, currentPrincipal.id],
  );
  const epicById = useMemo(() => new Map(epics.map((e) => [e.id, e])), [epics]);

  const renderActiveAgentPill = (agent: AgentRosterEntry) => {
    const theme = participantTheme(
      agent.principal_id,
      currentPrincipal.id,
      themeByPrincipalId,
    );
    const shortHandle = agent.handle.split("/").pop() || agent.handle;
    return (
      <span
        title={`Actively worked by @${agent.handle}`}
        className={`inline-flex max-w-[136px] shrink-0 items-center gap-1 rounded-full border px-1.5 py-0.2 font-mono text-[10px] font-medium ${theme.chip}`}
      >
        <span className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-current" />
        <span className="truncate">@{shortHandle}</span>
      </span>
    );
  };

  const activeDetailTask = useMemo(
    () => tasks.find((t) => t.id === selectedTaskId) ?? null,
    [tasks, selectedTaskId],
  );
  useBackHandler(Boolean(activeDetailTask), () => onSelectTask(null));
  const activeDetailSubtasks = useMemo(
    () =>
      activeDetailTask
        ? tasks
            .filter(
              (t) =>
                t.parent_task_id === activeDetailTask.id &&
                t.deleted_at_ms === null,
            )
            .sort((a, b) => (a.sub_num ?? 0) - (b.sub_num ?? 0))
        : [],
    [activeDetailTask, tasks],
  );

  const handleQuickCreate = async (e: React.FormEvent) => {
    e.preventDefault();
    const title = newTaskTitle.trim();
    if (!title) return;
    setCreatingTask(true);
    try {
      await transport.createTask(projectId, {
        title,
        size: newTaskSize,
        epic_id: epicFilter !== "all" ? epicFilter : epics[0]?.id ?? null,
      });
      setNewTaskTitle("");
      await onRefresh();
    } finally {
      setCreatingTask(false);
    }
  };

  const handleTransition = async (taskId: string, status: TaskStatus) => {
    setDrawerBusy(true);
    setDrawerError(null);
    setForceClosePrompt(null);
    try {
      if (status === "done") {
        await transport.completeTask(projectId, taskId, false);
      } else {
        await transport.transitionTask(projectId, taskId, status);
      }
      await onRefresh();
    } catch (err) {
      if (err instanceof ApiHttpError && err.status === 409) {
        setForceClosePrompt(err.message);
      } else {
        setDrawerError(err instanceof Error ? err.message : "Transition failed");
      }
    } finally {
      setDrawerBusy(false);
    }
  };

  const handleForceComplete = async (taskId: string) => {
    setDrawerBusy(true);
    setDrawerError(null);
    try {
      await transport.completeTask(projectId, taskId, true);
      setForceClosePrompt(null);
      await onRefresh();
    } catch (err) {
      setDrawerError(err instanceof Error ? err.message : "Force close failed");
    } finally {
      setDrawerBusy(false);
    }
  };

  const handleCreateSubtask = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeDetailTask || !subtaskDraft.trim()) return;
    setDrawerBusy(true);
    setDrawerError(null);
    try {
      await transport.createSubtask(projectId, activeDetailTask.id, {
        title: subtaskDraft.trim(),
        size: "S",
      });
      setSubtaskDraft("");
      await onRefresh();
    } catch (err) {
      setDrawerError(err instanceof Error ? err.message : "Subtask creation failed");
    } finally {
      setDrawerBusy(false);
    }
  };

  const effectiveLayout = isWideDesktop ? layout : "list";

  const renderTaskRow = (item: BucketedTask) => {
    const { task, subtasks, rollup, isBlocker, hasInReview } = item;
    const isSelected =
      cursorTaskId === task.id || selectedTaskId === task.id;
    const pStyle = PRIORITY_STYLES[task.priority] ?? PRIORITY_STYLES[2];
    const sStyle = STATUS_BADGE[task.status];
    const activeAgent = resolveActiveWorkingAgent(task, agents);
    const epic = task.epic_id ? epicById.get(task.epic_id) : null;
    const isExpanded = Boolean(expandedParents[task.id]);

    return (
      <div
        key={task.id}
        className={`border-b border-zinc-800/70 transition ${
          isBlocker
            ? "border-l-2 border-l-rose-500/80 bg-rose-500/[0.03]"
            : hasInReview
              ? "border-l-2 border-l-violet-400/80 bg-violet-500/[0.03]"
              : ""
        } ${isSelected ? "bg-zinc-900/90" : "hover:bg-zinc-900/45"}`}
      >
        <div
          role="button"
          tabIndex={0}
          onClick={() => {
            setCursorTaskId(task.id);
            onSelectTask(task.id);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              setCursorTaskId(task.id);
              onSelectTask(task.id);
            }
          }}
          className="flex cursor-pointer items-center gap-2.5 px-3 py-2 text-xs"
        >
          {/* Subtask expand button */}
          {subtasks.length > 0 ? (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                setExpandedParents((prev) => ({
                  ...prev,
                  [task.id]: !prev[task.id],
                }));
              }}
              className="rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
            >
              {isExpanded ? (
                <ChevronDown className="h-3.5 w-3.5" />
              ) : (
                <ChevronRight className="h-3.5 w-3.5" />
              )}
            </button>
          ) : (
            <span className="inline-flex h-4 w-4 shrink-0 items-center justify-center">
              {task.status === "done" ? (
                <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400" />
              ) : isBlocker ? (
                <AlertOctagon className="h-3.5 w-3.5 text-rose-400" />
              ) : hasInReview ? (
                <ShieldCheck className="h-3.5 w-3.5 text-violet-400" />
              ) : (
                <Circle className="h-3 w-3 text-zinc-600" />
              )}
            </span>
          )}

          {/* Code */}
          <span className="w-10 shrink-0 font-mono text-[11px] text-zinc-500 tabular-nums">
            #{task.code}
          </span>

          {/* Priority */}
          <span
            className={`shrink-0 rounded border px-1 py-0.2 font-mono text-[10px] ${pStyle.cls}`}
          >
            {pStyle.label}
          </span>

          {/* Title & inline badges */}
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-1.5">
              <span
                className={`truncate font-medium ${
                  task.status === "done"
                    ? "text-zinc-500 line-through"
                    : "text-zinc-100"
                }`}
              >
                {task.title}
              </span>
              {effectiveLayout === "list" &&
                task.status_msg &&
                task.status !== "done" &&
                !(
                  task.status === "stalled" &&
                  task.stall_reason === task.status_msg
                ) && (
                  <span
                    title={task.status_msg}
                    className="min-w-0 max-w-[460px] truncate rounded border border-sky-500/20 bg-sky-500/10 px-1.5 py-0.2 text-[11px] font-normal text-sky-200/90"
                  >
                    {task.status_msg}
                  </span>
                )}
              {activeAgent && renderActiveAgentPill(activeAgent)}
              {isBlocker && (
                <span className="rounded border border-rose-500/40 bg-rose-500/15 px-1.5 py-0.2 text-[10px] font-medium text-rose-300">
                  Blocker
                </span>
              )}
              {hasInReview && (
                <span className="rounded border border-violet-500/40 bg-violet-500/15 px-1.5 py-0.2 text-[10px] font-medium text-violet-300">
                  In Review · Harness
                </span>
              )}
              {rollup.readyToClose && (
                <span className="rounded-full border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0.2 text-[10px] font-medium text-emerald-300">
                  Ready to close
                </span>
              )}
              {task.pace_drift_level > 0 && task.status !== "done" && (
                <span
                  title="Pace drift exceeded p85 threshold"
                  className="inline-flex items-center gap-0.5 rounded border border-amber-500/35 bg-amber-500/10 px-1 py-0.2 text-[10px] text-amber-300"
                >
                  <AlertTriangle className="h-2.5 w-2.5" />
                  drift
                </span>
              )}
            </div>
            {effectiveLayout === "columns" &&
              task.status_msg &&
              task.status !== "done" &&
              !(
                task.status === "stalled" &&
                task.stall_reason === task.status_msg
              ) && (
                <div
                  title={task.status_msg}
                  className="mt-0.5 truncate text-[11px] text-sky-300/85"
                >
                  {task.status_msg}
                </div>
              )}
            {task.stall_reason && task.status === "stalled" && (
              <div className="mt-0.5 truncate text-[11px] text-rose-300/80">
                {task.stall_reason}
              </div>
            )}
          </div>

          {/* Metadata right rail */}
          <div className="hidden shrink-0 items-center gap-2 sm:flex">
            {sortMode === "updated" && (
              <span
                title="Latest progress / update"
                className="font-mono text-[10px] text-zinc-500 tabular-nums"
              >
                {formatRelativeTime(latestActivityMs(item))}
              </span>
            )}
            {epic && effectiveLayout === "list" && (
              <span className="rounded border border-zinc-800/80 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-500">
                E{epic.num}
              </span>
            )}
            <span className="w-6 text-center font-mono text-[10px] text-zinc-500">
              {task.size}
            </span>
            {subtasks.length > 0 && (
              <span className="font-mono text-[10px] text-zinc-400 tabular-nums">
                {rollup.doneCount}/{rollup.totalCount}
              </span>
            )}
            <div className="flex w-16 items-center gap-1.5">
              <div className="h-1 flex-1 overflow-hidden rounded-full bg-zinc-800">
                <div
                  className={`h-full ${
                    rollup.pct === 100
                      ? "bg-emerald-400"
                      : isBlocker
                        ? "bg-rose-400"
                        : hasInReview
                          ? "bg-violet-400"
                          : "bg-sky-400"
                  }`}
                  style={{ width: `${rollup.pct}%` }}
                />
              </div>
              <span className="w-7 text-right font-mono text-[10px] text-zinc-400 tabular-nums">
                {rollup.pct}%
              </span>
            </div>
            {effectiveLayout === "list" && (
              <span
                className={`rounded border px-1.5 py-0.5 text-[10px] ${sStyle.cls}`}
              >
                {sStyle.label}
              </span>
            )}
          </div>
        </div>

        {/* Inline Subtasks */}
        {isExpanded && subtasks.length > 0 && (
          <div className="border-t border-zinc-800/60 bg-zinc-950/60 divide-y divide-zinc-900">
            {subtasks.map((sub) => {
              const subBadge = STATUS_BADGE[sub.status];
              const subAgent = resolveActiveWorkingAgent(sub, agents);
              return (
                <div
                  key={sub.id}
                  onClick={() => onSelectTask(sub.id)}
                  className="flex cursor-pointer items-center justify-between gap-2 py-1.5 pl-10 pr-3 text-[11px] hover:bg-zinc-900/50"
                >
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="font-mono text-[10px] text-zinc-500">
                      #{sub.code}
                    </span>
                    <span
                      className={`truncate ${
                        sub.status === "done"
                          ? "text-zinc-500 line-through"
                          : "text-zinc-200"
                      }`}
                    >
                      {sub.title}
                    </span>
                    {sub.status_msg && sub.status !== "done" && (
                      <span
                        title={sub.status_msg}
                        className="min-w-0 max-w-[320px] truncate rounded border border-sky-500/20 bg-sky-500/10 px-1.5 py-0.2 text-[10px] text-sky-200/85"
                      >
                        {sub.status_msg}
                      </span>
                    )}
                    {subAgent && renderActiveAgentPill(subAgent)}
                  </div>
                  <div className="flex shrink-0 items-center gap-2">
                    <span className="font-mono text-[10px] text-zinc-500">
                      {sub.size}
                    </span>
                    <span
                      className={`rounded border px-1.5 py-0.2 text-[10px] ${subBadge.cls}`}
                    >
                      {subBadge.label}
                    </span>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    );
  };

  const renderSection = (
    key: "in_progress" | "pending" | "done",
    title: string,
    items: BucketedTask[],
    accent: string,
  ) => {
    const isCollapsed = collapsed[key];
    return (
      <section
        key={key}
        className={`flex flex-col overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/20 ${
          effectiveLayout === "columns" ? "min-h-[380px]" : ""
        }`}
      >
        <button
          type="button"
          onClick={() =>
            setCollapsed((prev) => ({ ...prev, [key]: !prev[key] }))
          }
          className="flex items-center justify-between border-b border-zinc-800/80 bg-zinc-900/60 px-3 py-2 text-left"
        >
          <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
            {isCollapsed ? (
              <ChevronRight className="h-3.5 w-3.5 text-zinc-500" />
            ) : (
              <ChevronDown className="h-3.5 w-3.5 text-zinc-500" />
            )}
            <span className={`h-2 w-2 rounded-full ${accent}`} />
            <span>{title}</span>
            <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300 tabular-nums">
              {items.length}
            </span>
          </div>
          {key === "in_progress" && (
            <span className="text-[10px] text-zinc-500">
              {sortMode === "updated"
                ? "latest progress & updates first"
                : sortMode === "num"
                  ? "sorted by task #"
                  : "blockers & in review pinned first"}
            </span>
          )}
        </button>

        {!isCollapsed && (
          <div className="flex-1 overflow-y-auto">
            {items.length === 0 ? (
              <div className="px-4 py-5 text-xs text-zinc-600">
                No tasks in {title.toLowerCase()}.
              </div>
            ) : (
              items.map(renderTaskRow)
            )}
          </div>
        )}
      </section>
    );
  };

  return (
    <div className="relative flex h-full flex-col">
      {/* Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 bg-zinc-950/80 px-4 py-2.5">
        <div className="flex flex-wrap items-center gap-2">
          <select
            value={epicFilter}
            onChange={(e) => setEpicFilter(e.target.value)}
            className="rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1 text-xs text-zinc-200 focus:border-zinc-700 focus:outline-none"
          >
            <option value="all">All Epics ({tasks.filter((t) => !t.parent_task_id).length})</option>
            {epics.map((e) => (
              <option key={e.id} value={e.id}>
                E{e.num} · {e.title}
              </option>
            ))}
          </select>

          <div
            className="inline-flex items-center rounded-md border border-zinc-800 bg-zinc-900 p-0.5 text-[11px]"
            role="group"
            aria-label="Sort tasks"
          >
            <ArrowUpDown className="mx-1.5 h-3 w-3 text-zinc-500" />
            {(
              [
                { key: "priority", label: "Priority", title: "Sort by priority (P0..P3)" },
                { key: "updated", label: "Latest", title: "Sort by latest progress / update" },
                { key: "num", label: "#", title: "Sort by task number" },
              ] as const
            ).map((opt) => (
              <button
                key={opt.key}
                type="button"
                title={opt.title}
                onClick={() => handleSortChange(opt.key)}
                className={`rounded px-2 py-0.5 transition ${
                  sortMode === opt.key
                    ? "bg-zinc-800 font-medium text-zinc-100"
                    : "text-zinc-500 hover:text-zinc-300"
                }`}
              >
                {opt.label}
              </button>
            ))}
          </div>

          <form onSubmit={handleQuickCreate} className="flex items-center gap-1.5">
            <input
              type="text"
              value={newTaskTitle}
              onChange={(e) => setNewTaskTitle(e.target.value)}
              placeholder="+ Quick add task..."
              className="w-48 rounded-md border border-zinc-800 bg-zinc-900/70 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-500 focus:w-64 focus:border-zinc-600 focus:outline-none transition-all"
            />
            <select
              value={newTaskSize}
              onChange={(e) => setNewTaskSize(e.target.value as TaskSize)}
              className="rounded-md border border-zinc-800 bg-zinc-900 px-1.5 py-1 font-mono text-[11px] text-zinc-300 focus:outline-none"
            >
              {(["XS", "S", "M", "L", "XL"] as TaskSize[]).map((s) => (
                <option key={s} value={s}>
                  {s}
                </option>
              ))}
            </select>
            {newTaskTitle.trim() && (
              <button
                type="submit"
                disabled={creatingTask}
                className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-2.5 py-1 text-xs font-medium text-zinc-950 hover:bg-white"
              >
                <Plus className="h-3 w-3" />
                Add
              </button>
            )}
          </form>
        </div>

        <div className="flex items-center gap-3 text-[11px] text-zinc-500">
          <span className="hidden md:inline font-mono text-[10px]">
            <kbd className="rounded border border-zinc-800 bg-zinc-900 px-1 py-0.5 text-zinc-300">
              j
            </kbd>
            /
            <kbd className="rounded border border-zinc-800 bg-zinc-900 px-1 py-0.5 text-zinc-300">
              k
            </kbd>{" "}
            nav ·{" "}
            <kbd className="rounded border border-zinc-800 bg-zinc-900 px-1 py-0.5 text-zinc-300">
              Enter
            </kbd>{" "}
            open ·{" "}
            <kbd className="rounded border border-zinc-800 bg-zinc-900 px-1 py-0.5 text-zinc-300">
              /
            </kbd>{" "}
            search
          </span>

          {/* Wide-desktop (>= 1280px) 3-column toggle */}
          {isWideDesktop && (
            <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-900 p-0.5">
              <button
                type="button"
                onClick={() => setLayout("list")}
                title="List view (c)"
                className={`inline-flex items-center gap-1 rounded px-2 py-0.5 text-[11px] ${
                  layout === "list"
                    ? "bg-zinc-800 text-zinc-100"
                    : "text-zinc-500 hover:text-zinc-300"
                }`}
              >
                <List className="h-3 w-3" />
                List
              </button>
              <button
                type="button"
                onClick={() => setLayout("columns")}
                title="3-column workflow view (c)"
                className={`inline-flex items-center gap-1 rounded px-2 py-0.5 text-[11px] ${
                  layout === "columns"
                    ? "bg-zinc-800 text-zinc-100"
                    : "text-zinc-500 hover:text-zinc-300"
                }`}
              >
                <Columns3 className="h-3 w-3" />
                3 Columns
              </button>
            </div>
          )}
        </div>
      </div>

      {/* Main Board Body + Docked Right Task Inspector */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        <div className="min-w-0 flex-1 overflow-y-auto px-4 py-4">
          <div
            className={
              effectiveLayout === "columns"
                ? "grid grid-cols-3 gap-4 items-start"
                : "w-full space-y-4"
            }
          >
            {renderSection(
              "in_progress",
              "In Progress",
              board.in_progress,
              "bg-sky-400",
            )}
            {renderSection("pending", "Pending", board.pending, "bg-zinc-500")}
            {renderSection("done", "Done", board.done, "bg-emerald-400")}
          </div>
        </div>

        {/* DOCKED TASK INSPECTOR (Split Pane on lg+, Slide-Over on mobile) */}
        {activeDetailTask && (
          <div className="fixed inset-y-0 right-0 z-40 flex w-full max-w-md flex-col border-l border-zinc-800 bg-zinc-950 shadow-2xl lg:static lg:z-auto lg:w-[400px] lg:max-w-none lg:shrink-0 lg:shadow-none">
          <div className="flex items-center justify-between border-b border-zinc-800 px-4 py-3">
            <div className="flex items-center gap-2">
              <span className="font-mono text-xs text-zinc-400">
                #{activeDetailTask.code}
              </span>
              <span
                className={`rounded border px-1.5 py-0.5 text-[10px] ${STATUS_BADGE[activeDetailTask.status].cls}`}
              >
                {STATUS_BADGE[activeDetailTask.status].label}
              </span>
              <span className="font-mono text-[10px] text-zinc-500">
                {activeDetailTask.size} · P{activeDetailTask.priority}
              </span>
              {(() => {
                const detailAgent = resolveActiveWorkingAgent(
                  activeDetailTask,
                  agents,
                );
                return detailAgent ? renderActiveAgentPill(detailAgent) : null;
              })()}
            </div>
            <button
              type="button"
              onClick={() => onSelectTask(null)}
              className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          <div className="flex-1 space-y-4 overflow-y-auto px-4 py-4 text-xs">
            <div>
              <h2 className="text-sm font-medium text-zinc-100">
                {activeDetailTask.title}
              </h2>
              {activeDetailTask.description && (
                <MarkdownText
                  text={activeDetailTask.description}
                  className="mt-1.5 text-zinc-300"
                />
              )}
            </div>

            <div className="space-y-1.5 rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-3">
              <div className="flex items-center justify-between gap-2">
                <div className="text-[10px] font-medium uppercase tracking-wider text-zinc-500">
                  Live Status / Latest Note
                </div>
                {!editingStatusMsg && (
                  <button
                    type="button"
                    onClick={() => {
                      setStatusMsgDraft(activeDetailTask.status_msg ?? "");
                      setEditingStatusMsg(true);
                    }}
                    className="text-[10px] text-sky-400 transition hover:text-sky-300"
                  >
                    {activeDetailTask.status_msg ? "Edit" : "+ Set status"}
                  </button>
                )}
              </div>
              {editingStatusMsg ? (
                <form
                  onSubmit={async (e) => {
                    e.preventDefault();
                    setDrawerBusy(true);
                    setDrawerError(null);
                    try {
                      const trimmed = statusMsgDraft.trim();
                      await transport.updateTask(
                        projectId,
                        activeDetailTask.id,
                        { status_msg: trimmed.length > 0 ? trimmed : null },
                      );
                      setEditingStatusMsg(false);
                      await onRefresh();
                    } catch (err) {
                      setDrawerError(
                        err instanceof Error
                          ? err.message
                          : "Failed to update live status",
                      );
                    } finally {
                      setDrawerBusy(false);
                    }
                  }}
                  className="flex items-center gap-1.5"
                >
                  <input
                    type="text"
                    autoFocus
                    value={statusMsgDraft}
                    onChange={(e) => setStatusMsgDraft(e.target.value)}
                    placeholder="e.g. 808 of 1,466 passing overall (55.1%) on main"
                    className="min-w-0 flex-1 rounded border border-zinc-700 bg-zinc-950 px-2 py-1 text-xs text-zinc-100 placeholder-zinc-600 focus:border-sky-500/60 focus:outline-none"
                  />
                  <button
                    type="submit"
                    disabled={drawerBusy}
                    className="rounded bg-sky-500 px-2 py-1 text-[11px] font-medium text-zinc-950 hover:bg-sky-400 disabled:opacity-50"
                  >
                    Save
                  </button>
                  <button
                    type="button"
                    onClick={() => setEditingStatusMsg(false)}
                    className="rounded border border-zinc-700 px-2 py-1 text-[11px] text-zinc-400 hover:text-zinc-200"
                  >
                    Cancel
                  </button>
                </form>
              ) : activeDetailTask.status_msg ? (
                <MarkdownText
                  text={activeDetailTask.status_msg}
                  compact
                  className="text-zinc-200"
                />
              ) : (
                <div className="text-[11px] text-zinc-500">
                  No live status note yet. Use{" "}
                  <span className="font-mono text-zinc-400">
                    estado progress {activeDetailTask.code} &quot;...&quot;
                  </span>{" "}
                  or click Set status.
                </div>
              )}
              {activeDetailTask.stall_reason && (
                <MarkdownText
                  text={activeDetailTask.stall_reason}
                  compact
                  className="text-rose-300"
                />
              )}
            </div>

            {drawerError && (
              <div className="rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
                {drawerError}
              </div>
            )}

            {forceClosePrompt && (
              <div className="space-y-2 rounded-md border border-amber-500/35 bg-amber-500/10 p-3 text-xs text-amber-200">
                <div className="font-medium">Parent Closing Guard</div>
                <p className="text-[11px] text-amber-200/80">
                  {forceClosePrompt}
                </p>
                <div className="flex gap-2">
                  <button
                    type="button"
                    onClick={() => setForceClosePrompt(null)}
                    className="rounded border border-zinc-700 bg-zinc-950 px-2.5 py-1 text-[11px] text-zinc-300"
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    disabled={drawerBusy}
                    onClick={() => void handleForceComplete(activeDetailTask.id)}
                    className="rounded bg-amber-500 px-2.5 py-1 text-[11px] font-medium text-zinc-950"
                  >
                    Force Complete
                  </button>
                </div>
              </div>
            )}

            {/* Status Transitions */}
            <div className="space-y-1.5">
              <div className="text-[11px] font-medium text-zinc-400">
                Transition Status
              </div>
              <div className="flex flex-wrap gap-1.5">
                {(
                  [
                    "defined",
                    "in_progress",
                    "in_review",
                    "stalled",
                    "done",
                  ] as TaskStatus[]
                ).map((st) => (
                  <button
                    key={st}
                    type="button"
                    disabled={drawerBusy || activeDetailTask.status === st}
                    onClick={() => void handleTransition(activeDetailTask.id, st)}
                    className={`rounded-md border px-2 py-1 text-[11px] transition ${
                      activeDetailTask.status === st
                        ? "border-zinc-600 bg-zinc-800 text-zinc-100"
                        : "border-zinc-800 bg-zinc-900/50 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                    }`}
                  >
                    {STATUS_BADGE[st].label}
                  </button>
                ))}
              </div>
            </div>

            {/* Git / Code Mode info */}
            {(activeDetailTask.branch ||
              activeDetailTask.commit_sha ||
              activeDetailTask.pr_url) && (
              <div className="space-y-1 rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-3">
                <div className="flex items-center gap-1.5 text-[11px] font-medium text-zinc-300">
                  <GitBranch className="h-3.5 w-3.5 text-zinc-500" />
                  Code Context
                </div>
                {activeDetailTask.branch && (
                  <div className="font-mono text-[11px] text-zinc-300">
                    branch: {activeDetailTask.branch}
                  </div>
                )}
                {activeDetailTask.commit_sha && (
                  <div className="font-mono text-[11px] text-zinc-400">
                    commit: {activeDetailTask.commit_sha}
                  </div>
                )}
                {activeDetailTask.pr_url && (
                  <a
                    href={activeDetailTask.pr_url}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-block text-[11px] text-indigo-400 hover:underline"
                  >
                    {activeDetailTask.pr_url}
                  </a>
                )}
              </div>
            )}

            {/* Linked Artifacts Evidence Strip */}
            {(() => {
              const linkedArtifacts = artifacts
                .filter(
                  (a) =>
                    a.deleted_at_ms === null &&
                    a.entity_kind === "task" &&
                    a.entity_id === activeDetailTask.id,
                )
                .sort((a, b) => a.num - b.num);
              if (linkedArtifacts.length === 0) return null;
              return (
                <div className="space-y-1.5 rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-3">
                  <div className="flex items-center justify-between gap-2">
                    <span className="inline-flex items-center gap-1.5 text-[11px] font-medium text-zinc-300">
                      <FileText className="h-3.5 w-3.5 text-emerald-400" />
                      Artifacts ({linkedArtifacts.length})
                    </span>
                  </div>
                  <div className="flex flex-wrap gap-1.5">
                    {linkedArtifacts.map((art) => {
                      const kindMeta =
                        ARTIFACT_KIND_META[art.kind] ??
                        ARTIFACT_KIND_META.attachment;
                      return (
                        <button
                          key={art.id}
                          type="button"
                          onClick={() => onOpenArtifact?.(art.num)}
                          title={`${art.code}: ${art.title} (${art.status.replace(/_/g, " ")})`}
                          className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-950/90 px-2 py-1 text-[11px] text-zinc-200 transition hover:border-emerald-500/45 hover:bg-emerald-500/10"
                        >
                          <span
                            className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                              art.status === "in_review"
                                ? "bg-amber-400"
                                : art.status === "approved"
                                  ? "bg-emerald-400"
                                  : "bg-zinc-500"
                            }`}
                          />
                          <span className="text-zinc-300">{kindMeta.label}</span>
                          <span className="font-mono font-semibold text-emerald-300">
                            {art.code}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              );
            })()}

            {/* Subtasks (only for top-level tasks) */}
            {!activeDetailTask.parent_task_id && (
              <div className="space-y-2 border-t border-zinc-800/80 pt-3">
                <div className="flex items-center justify-between">
                  <span className="text-[11px] font-medium text-zinc-300">
                    Subtasks ({activeDetailSubtasks.length})
                  </span>
                </div>
                <div className="divide-y divide-zinc-900 rounded-lg border border-zinc-800/80 bg-zinc-900/30">
                  {activeDetailSubtasks.length === 0 ? (
                    <div className="px-3 py-2.5 text-[11px] text-zinc-500">
                      No subtasks yet.
                    </div>
                  ) : (
                    activeDetailSubtasks.map((sub) => {
                      const subAgent = resolveActiveWorkingAgent(sub, agents);
                      return (
                        <div
                          key={sub.id}
                          className="flex items-center justify-between gap-2 px-3 py-2"
                        >
                          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
                            <span className="font-mono text-[10px] text-zinc-500">
                              #{sub.code}
                            </span>
                            <span
                              className={
                                sub.status === "done"
                                  ? "text-zinc-500 line-through"
                                  : "text-zinc-200"
                              }
                            >
                              {sub.title}
                            </span>
                            {subAgent && renderActiveAgentPill(subAgent)}
                          </div>
                          <button
                            type="button"
                            disabled={drawerBusy}
                            onClick={() =>
                              void handleTransition(
                                sub.id,
                                sub.status === "done" ? "in_progress" : "done",
                              )
                            }
                            className="shrink-0 rounded border border-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-400 hover:text-zinc-100"
                          >
                            {sub.status === "done" ? "Reopen" : "Mark Done"}
                          </button>
                        </div>
                      );
                    })
                  )}
                </div>

                <form onSubmit={handleCreateSubtask} className="flex gap-1.5">
                  <input
                    type="text"
                    value={subtaskDraft}
                    onChange={(e) => setSubtaskDraft(e.target.value)}
                    placeholder="Add subtask..."
                    className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                  />
                  <button
                    type="submit"
                    disabled={drawerBusy || !subtaskDraft.trim()}
                    className="shrink-0 rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-200 hover:bg-zinc-800 disabled:opacity-40"
                  >
                    Add
                  </button>
                </form>
              </div>
            )}

            {/* Inline Task Entity Chat */}
            <div className="border-t border-zinc-800/80 pt-3 space-y-2">
              <EntityChatPanel
                transport={transport}
                projectId={projectId}
                entityKind="task"
                entityId={activeDetailTask.id}
                entityLabel={`Task #${activeDetailTask.code}`}
                currentPrincipal={currentPrincipal}
                agents={agents}
                liveTick={liveTick}
                onMessageSent={() => void onRefresh()}
              />
              <div className="flex items-center justify-between pt-1">
                <span className="text-[11px] text-zinc-500">
                  Updated {formatRelativeTime(activeDetailTask.updated_at_ms)}
                </span>
                <button
                  type="button"
                  onClick={() => onOpenEntityThread(activeDetailTask)}
                  className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900/60 px-2 py-1 text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                >
                  <MessageSquare className="h-3 w-3 text-indigo-400" />
                  Pop out to Rooms
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
      </div>
    </div>
  );
}
